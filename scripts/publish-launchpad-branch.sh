#!/usr/bin/env bash
# Publish a self-contained, vendored Git branch for Launchpad's recipe builder.
#
# The recipe builds this branch as is, so it must carry both Cargo's vendored
# sources and the debian/ packaging that `git archive` leaves out
# (.gitattributes marks debian/ export-ignore for release tarballs).
#
# With --output DIR the tree is written to DIR and nothing is pushed.
set -euo pipefail

output_dir=
if [ "${1:-}" = --output ]; then
    output_dir=${2:?--output needs a directory}
    shift 2
fi
if [ "$#" -ne 0 ]; then
    printf '%s\n' 'usage: publish-launchpad-branch.sh [--output DIR]' >&2
    exit 2
fi

branch=${LAUNCHPAD_BRANCH:-launchpad-vendored}
remote=${LAUNCHPAD_REMOTE:-launchpad}
project_dir=$(pwd -P)
version=$(sed -n 's/^version = "\([0-9][^"]*\)"/\1/p' "$project_dir/Cargo.toml" | head -n1)
source_commit=$(git -C "$project_dir" rev-parse --short=12 HEAD)

if [ -z "$version" ]; then
    printf '%s\n' 'error: unable to read the workspace version' >&2
    exit 1
fi

tmpdir=$(mktemp -d "${TMPDIR:-/tmp}/wayexpand-launchpad-branch.XXXXXXXX")
# Cleanup never changes the result: a publication that succeeded stays a
# success, and a failure keeps its classified exit code. A leftover
# directory (a Git process that has not exited yet, say) is retried briefly
# and then reported on its own.
cleanup() {
    local status=$? attempt
    for attempt in 1 2 3 4 5; do
        if rm -rf "$tmpdir" 2>/dev/null; then
            break
        fi
        sleep "$attempt"
    done
    if [ -e "$tmpdir" ]; then
        printf '::warning title=Launchpad cleanup::could not remove %s; the publication result above is unaffected.\n' \
            "$tmpdir" >&2
    fi
    exit "$status"
}
trap cleanup EXIT

# Keep failures distinguishable in CI output. Exit codes are consumed by the
# workflow: 20 vendoring, 21 Launchpad authentication, 22 Git publication,
# and 75 retryable network timeouts/disconnects.
run_checked() {
    local stage=$1 timeout_seconds=$2 stdout_file=$3
    shift 3
    local stderr_file="$tmpdir/stderr.log" status category code
    : >"$stderr_file"
    if timeout --signal=TERM --kill-after=30s "${timeout_seconds}s" \
        "$@" >"$stdout_file" 2>"$stderr_file"; then
        cat "$stderr_file" >&2
        return 0
    else
        status=$?
    fi
    cat "$stderr_file" >&2
    if [ "$status" -eq 124 ] || [ "$status" -eq 137 ] \
        || grep -Eiq 'timed out|timeout expired|connection (reset|refused|closed|aborted)|could not connect|failed to connect|temporary failure|network is unreachable|network error|could not resolve|name or service not known|remote end hung up|unexpected disconnect|early eof' "$stderr_file"; then
        category='network timeout or transient Launchpad connection failure'
        code=75
    elif grep -Eiq 'permission denied|publickey|authentication failed|not authorized|repository not found' "$stderr_file"; then
        category='Launchpad authentication or authorization failure'
        code=21
    elif [ "$stage" = 'dependency vendoring' ]; then
        category='Cargo dependency vendoring failure'
        code=20
    else
        category='Git publication failure'
        code=22
    fi
    printf '::error title=Launchpad %s::%s failed (exit %s; classified as %s).\n' \
        "$stage" "$stage" "$status" "$category" >&2
    return "$code"
}

run_remote() {
    local stage=$1 timeout_seconds=$2 max_attempts=$3 stdout_file=$4 attempt=1 status
    shift 4
    while [ "$attempt" -le "$max_attempts" ]; do
        if run_checked "$stage" "$timeout_seconds" "$stdout_file" "$@"; then
            return 0
        else
            status=$?
        fi
        if [ "$status" -ne 75 ] || [ "$attempt" -eq "$max_attempts" ]; then
            return "$status"
        fi
        echo "Launchpad $stage transient failure; retry $((attempt + 1))/$max_attempts." >&2
        sleep $((attempt * 10))
        attempt=$((attempt + 1))
    done
}

source_dir=${output_dir:-$tmpdir/source}
if [ -n "$output_dir" ] && [ -e "$output_dir" ]; then
    printf 'error: %s already exists\n' "$output_dir" >&2
    exit 1
fi
mkdir -p "$source_dir"
git -C "$project_dir" archive HEAD | tar --extract --directory "$source_dir"
# git archive honours export-ignore even for a named path, so check debian/
# out of HEAD through a private index instead.
GIT_INDEX_FILE="$tmpdir/index" git -C "$project_dir" read-tree HEAD
git -C "$project_dir" ls-tree -r -z --name-only HEAD -- debian \
    | GIT_INDEX_FILE="$tmpdir/index" git -C "$project_dir" checkout-index \
        -z --stdin --prefix="$source_dir/"
# Launchpad builds the published source tree without the originating Git
# metadata. Preserve the actual application revision for build-info rather
# than allowing packaged binaries to report an unverifiable "unknown".
printf '%s\n' "$source_commit" > "$source_dir/debian/wayexpand-build-sha"
sed -i '/^debian\/ export-ignore$/d' "$source_dir/.gitattributes"
for required in debian/control debian/rules debian/changelog debian/source/format; do
    if [ ! -f "$source_dir/$required" ]; then
        printf 'error: the build branch is missing %s\n' "$required" >&2
        exit 1
    fi
done
(
    cd "$source_dir"
    mkdir -p .cargo
    run_remote 'dependency vendoring' 900 2 .cargo/config.toml \
        cargo vendor --locked vendor/ || exit $?
)
if [ -n "$output_dir" ]; then
    printf 'Wrote the Launchpad build tree to %s\n' "$output_dir"
    exit 0
fi

if run_checked 'resolve Launchpad remote' 30 "$tmpdir/remote-url.txt" \
    git -C "$project_dir" remote get-url "$remote"; then
    :
else
    exit $?
fi
remote_url=$(cat "$tmpdir/remote-url.txt")
remote_ref="refs/heads/$branch"
ssh_command=${GIT_SSH_COMMAND:-ssh -F /dev/null}
remote_output="$tmpdir/remote-ref.txt"
if run_remote 'remote branch lookup' 120 3 "$remote_output" \
    env GIT_SSH_COMMAND="$ssh_command" git -C "$project_dir" ls-remote "$remote_url" "$remote_ref"; then
    :
else
    exit $?
fi
remote_commit=$(awk -v ref="$remote_ref" '$2 == ref { print $1; exit }' "$remote_output")
(
    run_checked 'prepare local build branch' 60 "$tmpdir/git-init.stdout" \
        git -C "$source_dir" init --quiet || exit $?
    # No background maintenance in a repository that is deleted when this
    # script exits: an auto-gc still running would keep files open in it.
    for setting in 'gc.auto 0' 'gc.autoDetach false' 'maintenance.auto false' \
        'fetch.writeCommitGraph false'; do
        # shellcheck disable=SC2086 # each setting is a key and a value
        run_checked 'prepare local build branch' 60 "$tmpdir/git-config.stdout" \
            git -C "$source_dir" config $setting || exit $?
    done
    run_checked 'prepare local build branch' 60 "$tmpdir/git-config-name.stdout" \
        git -C "$source_dir" config user.name 'Stephan Loesevitz' || exit $?
    run_checked 'prepare local build branch' 60 "$tmpdir/git-config-email.stdout" \
        git -C "$source_dir" config user.email 'stephan.loesevitz@gmail.com' || exit $?
    run_checked 'prepare local build branch' 60 "$tmpdir/git-add.stdout" \
        git -C "$source_dir" add -A || exit $?
    run_checked 'prepare local build branch' 60 "$tmpdir/git-add-vendor.stdout" \
        git -C "$source_dir" add -f .cargo/config.toml vendor || exit $?
    run_checked 'prepare local build branch' 60 "$tmpdir/git-commit.stdout" \
        git -C "$source_dir" commit --quiet -m "Publish vendored Launchpad source for ${version}" || exit $?
    if [ -n "$remote_commit" ]; then
        # Fetch the published tip so the push sends only changed objects
        # rather than the whole vendor tree, and skip an unchanged tree.
        run_remote 'fetch published build branch' 300 2 "$tmpdir/fetch.stdout" \
            env GIT_SSH_COMMAND="$ssh_command" \
            git -C "$source_dir" fetch --quiet --depth=1 "$remote_url" "$remote_ref" || exit $?
        if [ "$(git -C "$source_dir" rev-parse 'FETCH_HEAD^{tree}')" = "$(git -C "$source_dir" rev-parse 'HEAD^{tree}')" ]; then
            printf '%s is current with GitHub source %s; nothing to publish\n' \
                "$branch" "$(git -C "$project_dir" rev-parse --short=12 HEAD)"
            exit 0
        fi
    fi
    # Every Git command here must name the publication tree: run in the
    # project checkout, `HEAD` is GitHub main without vendor/ or the revision
    # stamp, which Launchpad cannot build.
    lease="--force-with-lease=${remote_ref}:${remote_commit}"
    run_remote 'push vendored build branch' 300 2 "$tmpdir/push.stdout" \
        env GIT_SSH_COMMAND="$ssh_command" \
        git -C "$source_dir" push "$lease" "$remote_url" "HEAD:$remote_ref" || exit $?
)

printf 'Published %s to %s for GitHub source %s\n' \
    "$branch" "$remote_url" "$(git -C "$project_dir" rev-parse --short=12 HEAD)"
