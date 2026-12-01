#!/bin/sh
# Guided live certification of the IBus route in a real KDE Plasma or GNOME
# Wayland session. Thin compositor-specific entry points call this script.
#
#   scripts/kde-live-certification.sh --reviewed-by NAME --physical-keyboard MODEL
#   scripts/gnome-live-certification.sh --reviewed-by NAME --physical-keyboard MODEL
#       [--layout PROFILE] [--output-dir DIR]
#
# Run it from a clean checkout of the exact commit being certified, in your
# own supported desktop Wayland session, with that build installed and IBus active.
# It checks that the running IBus engine and CLI are that build, adds a few
# clearly marked test snippets to your library (your own snippets are not
# touched, and the file is restored when the session ends, even on Ctrl-C),
# then walks you through each cell a person can perform: a real GTK 3 or Qt 6
# window opens, you type what it asks on the physical keyboard, and the
# outcome comes from the text the toolkit received. Everything else in the
# matrix is recorded UNVERIFIED with its reason. The result is a
# compatibility-scope evidence file from scripts/certify-compositor.sh. It
# does not change the route's production-certification status.
set -eu

project_dir=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
compositor=${1:?internal usage: ibus-live-certification.sh kde|gnome [options]}
shift
reviewed_by=
physical_keyboard=
live_layout=us
output_dir=
cli=${WAYEXPAND_CLI:-wayexpand}

usage() {
    printf '%s\n' "usage: scripts/${compositor}-live-certification.sh --reviewed-by NAME --physical-keyboard MODEL [--layout PROFILE] [--output-dir DIR]"
}
case "$compositor" in
    kde|gnome) ;;
    *) printf '%s\n' 'error: expected kde or gnome' >&2; exit 2 ;;
esac
while [ "$#" -gt 0 ]; do
    case "$1" in
        --reviewed-by) reviewed_by=${2:?missing value for --reviewed-by}; shift 2 ;;
        --physical-keyboard) physical_keyboard=${2:?missing value for --physical-keyboard}; shift 2 ;;
        --layout) live_layout=${2:?missing value for --layout}; shift 2 ;;
        --output-dir) output_dir=${2:?missing value for --output-dir}; shift 2 ;;
        -h | --help) usage; exit 0 ;;
        *) usage >&2; exit 2 ;;
    esac
done
[ -n "$reviewed_by" ] && [ -n "$physical_keyboard" ] || { usage >&2; exit 2; }

fail() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

# ---- Preflight: the real session, exact build, and working IBus route ----
for tool in jq python3 timeout sha256sum git; do
    command -v "$tool" >/dev/null 2>&1 || fail "$tool is required"
done
[ "${XDG_SESSION_TYPE:-}" = wayland ] && [ -n "${WAYLAND_DISPLAY:-}" ] ||
    fail "run this in your $compositor Wayland session, not over SSH or in a virtual session"
case "$compositor:${XDG_CURRENT_DESKTOP:-}" in
    kde:*KDE*) compositor_name='KDE Plasma'; compositor_id=kde; compositor_version=$(kwin_wayland --version 2>/dev/null | awk '{print $2}') ;;
    gnome:*GNOME*) compositor_name=GNOME; compositor_id=gnome; compositor_version=$(gnome-shell --version 2>/dev/null | awk '{print $3}') ;;
    *) fail "this is a $compositor certification; XDG_CURRENT_DESKTOP is '${XDG_CURRENT_DESKTOP:-}'" ;;
esac
[ -n "$compositor_version" ] || fail "could not read the $compositor_name version"
[ -z "$(git -C "$project_dir" status --porcelain)" ] ||
    fail 'the checkout has uncommitted changes; certify a clean commit'
commit=$(git -C "$project_dir" rev-parse --short=12 HEAD)
cli_commit=$("$cli" --version 2>/dev/null | sed -n 's/.* (commit \([^)]*\))$/\1/p')
[ "$cli_commit" = "$commit" ] ||
    fail "the installed CLI is commit '${cli_commit:-unknown}', not $commit; install this build first"
ibus_json=$("$cli" ibus status --json 2>/dev/null) || fail "'wayexpand ibus status' failed"
printf '%s' "$ibus_json" | jq -e '.readiness.engine_running == true and .readiness.selected == true and .activity.live == true' >/dev/null ||
    fail "the WayExpand IBus engine is not running and selected; run 'wayexpand ibus status' for the fix"
engine_pid=$(printf '%s' "$ibus_json" | jq -r '.activity.pid')
engine_exe=$(readlink "/proc/$engine_pid/exe" 2>/dev/null) || fail 'could not identify the running IBus engine'
expected_engine=$(dirname -- "$(readlink -f -- "$(command -v "$cli")")")/wayexpand-ibus
[ "$engine_exe" = "$(readlink -f -- "$expected_engine")" ] ||
    fail "the running IBus engine is $engine_exe, not this build ($expected_engine); run \`wayexpand ibus restart\`"
if [ "$compositor" = gnome ]; then
    status_json=$("$cli" status --json 2>/dev/null) || fail "'wayexpand status --json' failed"
    printf '%s' "$status_json" | jq -e --arg commit "$commit" '.daemon_commit == $commit' >/dev/null ||
        fail "the running WayExpand daemon is not commit $commit; restart it with this build"
    printf '%s' "$status_json" | jq -e '.window_tracker_connected == true' >/dev/null ||
        fail "the GNOME Shell window tracker is not connected; run 'wayexpand doctor --gnome --json' for the fix"
    config=$(printf '%s' "$status_json" | jq -r '.config_active_path // empty')
    [ -n "$config" ] || fail 'the daemon did not report its active configuration path'
else
    config="${XDG_CONFIG_HOME:-$HOME/.config}/wayexpand/expansions.toml"
fi
python3 -c 'import gi; gi.require_version("Gtk", "3.0"); from gi.repository import Gtk' 2>/dev/null ||
    fail 'python3-gi with GTK 3 is required for the GTK readback client'
python3 -c 'import PyQt6.QtWidgets' 2>/dev/null ||
    fail 'python3-pyqt6 is required for the Qt readback client'

if [ -z "$output_dir" ]; then
    output_dir="$project_dir/target/live-certification-$compositor-$commit-$(date -u +%Y%m%dT%H%M%SZ)"
fi
mkdir -p "$output_dir"
chmod 0700 "$output_dir"
[ -f "$config" ] || fail "no configuration at $config"

# ---- Test snippets: appended in a marked block, removed on exit ----
"$cli" backup >/dev/null || fail 'could not back up the configuration first'
generation_before=$(printf '%s' "$ibus_json" | jq -r '.activity.config_generation')
snippets=$(cat <<'EOF'
# BEGIN wayexpand-live-certification (temporary; removed when the session ends)
[[expansion]]
id = "6f0a3b1e-0c11-4d6a-9f00-00000000c0a1"
trigger = ";wxa"
replacement = "alpha"

[[expansion]]
id = "6f0a3b1e-0c11-4d6a-9f00-00000000c0a2"
trigger = ";wxu"
replacement = "café ✓ naïve 日本語"

[[expansion]]
id = "6f0a3b1e-0c11-4d6a-9f00-00000000c0a3"
trigger = ";wxl"
replacement = "WayExpand live certification: the quick brown fox jumps over the lazy dog, then the lazy dog naps while the quick brown fox counts to twenty. WayExpand live certification: the quick brown fox jumps over the lazy dog, then the lazy dog naps while the quick brown fox counts to twenty. "
# END wayexpand-live-certification
EOF
)
edit_config() {
    python3 "$project_dir/scripts/live-certification-config.py" "$1" "$config" "$output_dir" "$snippets"
}
trap 'edit_config restore' EXIT
trap 'exit 130' INT TERM
edit_config add || fail 'could not add the test snippets'
"$cli" config validate "$config" >/dev/null 2>&1 ||
    fail 'the configuration is invalid with the test snippets (a trigger may collide with ;wxa, ;wxu or ;wxl)'
deadline=$(( $(date +%s) + 20 ))
until [ "$("$cli" ibus status --json 2>/dev/null | jq -r '.activity.config_generation')" != "$generation_before" ]; do
    [ "$(date +%s)" -lt "$deadline" ] || fail 'the IBus engine did not reload the configuration within 20 seconds'
    sleep 0.5
done

cat <<EOF

WayExpand live compatibility check — commit $commit, $compositor_name $compositor_version, layout $live_layout
Keyboard: $physical_keyboard   Reviewer: $reviewed_by

A test window opens for each cell. Click into it, type exactly what is shown
on the physical keyboard, then wait; it closes by itself. Type only the test
text. If you make a typing mistake the cell fails: finish, then rerun.
The temporary snippets are ;wxa, ;wxu and ;wxl.

EOF
printf '%s' 'Press Enter to begin (Ctrl-C to cancel)… '
read -r _

layouts=$(jq -r '.required_layout_profiles | join(",")' "$project_dir/tests/certification/compositor-matrix.json")
if [ "$compositor" = gnome ]; then
    apps=gtk3-textview,gtk4-textview,qt6-plaintextedit,password-field,terminal-gnome,browser-firefox,electron-vscode,gtk4-editor-gnome-text-editor
else
    apps=gtk3-textview,qt6-plaintextedit,password-field,terminal-konsole,browser-firefox,electron-vscode,qt6-editor-kate
fi
mkdir -p "$output_dir/state"
results="$output_dir/results.txt"
WAYEXPAND_LIVE_LAYOUT=$live_layout WAYEXPAND_LIVE_STATE_DIR="$output_dir/state" \
    sh "$project_dir/scripts/run-certification-driver.sh" \
    --driver "$project_dir/scripts/live-certification-driver.sh" \
    --compositor "$compositor_id" --version "$compositor_version" --backend ibus \
    --layout "$layouts" --target-apps "$apps" \
    --timeout 200 --deadline 7200 \
    --output "$results" --log-dir "$output_dir/logs" || true

printf '\n%s ' "Did you type every prompt on the physical keyboard ($physical_keyboard)? [y/N]"
read -r answer
physical_flag=
case "$answer" in
    y | Y | yes) physical_flag=--physical-input-confirmed ;;
esac

gtk_version=$(python3 -c 'import gi; gi.require_version("Gtk", "3.0"); from gi.repository import Gtk; print("%d.%d.%d" % (Gtk.get_major_version(), Gtk.get_minor_version(), Gtk.get_micro_version()))')
qt_version=$(python3 -c 'from PyQt6.QtCore import QT_VERSION_STR; print(QT_VERSION_STR)')
client_versions=$(jq -nc --arg gtk "$gtk_version" --arg qt "$qt_version" '
    {"application_version": "not-exercised-by-live-driver", "toolkit_name": "none", "toolkit_version": "none"} as $none |
    {
      "gtk3-textview": {"application_version": "certification gtk_client.py", "toolkit_name": "GTK", "toolkit_version": $gtk},
      "password-field": {"application_version": "certification gtk_client.py --password", "toolkit_name": "GTK", "toolkit_version": $gtk},
      "qt6-plaintextedit": {"application_version": "certification qt_client.py", "toolkit_name": "Qt", "toolkit_version": $qt},
      "terminal-konsole": $none, "terminal-gnome": $none, "browser-firefox": $none, "electron-vscode": $none,
      "qt6-editor-kate": $none, "gtk4-textview": $none, "gtk4-editor-gnome-text-editor": $none
    }')
evidence="$output_dir/$compositor_id-live-ibus-$commit.json"
# shellcheck disable=SC2086 # physical_flag is empty or one flag.
sh "$project_dir/scripts/certify-compositor.sh" \
    --compositor "$compositor_id" --version "$compositor_version" --backend ibus \
    --layout "$layouts" --target-apps "$apps" --client-versions "$client_versions" \
    --physical-keyboard "$physical_keyboard" --physical-evidence-ref "live-certification-$commit" \
    $physical_flag --reviewed-by "$reviewed_by" \
    --cli "$cli" --format json --output "$evidence" --results "$results" || true

printf '\n%s\n' "Results: $(cut -d= -f2 "$results" | sort | uniq -c | tr '\n' ' ')"
printf '%s\n' "Evidence: $evidence"
printf '%s\n' "Driver logs: $output_dir/logs"
printf '%s\n' 'Review the evidence, then copy it into docs/evidence/ in a pull request.'
