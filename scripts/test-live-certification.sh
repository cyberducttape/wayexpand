#!/bin/sh
# Check the live certification driver and its configuration editor
# without a desktop: scripted stand-ins for the readback clients write the
# state a real client would, so the outcome rules, unverified reasons and
# configuration restore are tested exactly as the live session uses them.
set -eu

project_dir=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
driver="$project_dir/scripts/live-certification-driver.sh"
editor="$project_dir/scripts/live-certification-config.py"
test_dir=$(mktemp -d)
trap 'rm -rf -- "$test_dir"' EXIT INT TERM

# Compositor-specific wrappers must reject the wrong real desktop before
# inspecting the installed engine or mutating the user's configuration.
for wrapper in kde gnome; do
    output=$("$project_dir/scripts/${wrapper}-live-certification.sh" --help)
    printf '%s' "$output" | grep -F "${wrapper}-live-certification.sh" >/dev/null || {
        printf 'error: %s live-certification help is missing its entry point\n' "$wrapper" >&2
        exit 1
    }
done
if output=$(XDG_SESSION_TYPE=wayland WAYLAND_DISPLAY=wayland-test XDG_CURRENT_DESKTOP=KDE \
    "$project_dir/scripts/gnome-live-certification.sh" --reviewed-by test --physical-keyboard test 2>&1); then
    echo 'error: GNOME live certification accepted a KDE session' >&2
    exit 1
fi
printf '%s' "$output" | grep -F 'this is a gnome certification' >/dev/null || {
    printf 'error: GNOME preflight failed for an unexpected reason: %s\n' "$output" >&2
    exit 1
}
if output=$(XDG_SESSION_TYPE=wayland WAYLAND_DISPLAY=wayland-test XDG_CURRENT_DESKTOP=GNOME \
    "$project_dir/scripts/kde-live-certification.sh" --reviewed-by test --physical-keyboard test 2>&1); then
    echo 'error: KDE live certification accepted a GNOME session' >&2
    exit 1
fi
printf '%s' "$output" | grep -F 'this is a kde certification' >/dev/null || {
    printf 'error: KDE preflight failed for an unexpected reason: %s\n' "$output" >&2
    exit 1
}
fake="$test_dir/clients"
mkdir -p "$fake" "$test_dir/state"

# A stand-in client: focus at once, then deliver $FAKE_TEXT as the toolkit
# would. Argument order matches gtk_client.py and qt_client.py.
cat >"$fake/gtk_client.py" <<'PY'
import json, os, sys, time
state = sys.argv[2]
def write(text, focused=True):
    tmp = state + ".tmp"
    with open(tmp, "w", encoding="utf-8") as handle:
        json.dump({"app_id": sys.argv[1], "focused": focused, "text": text, "cursor": len(text)}, handle)
    os.replace(tmp, state)
write("", False)
time.sleep(0.3)
write("")
time.sleep(0.3)
write(os.environ.get("FAKE_TEXT", ""))
time.sleep(30)
PY
cp "$fake/gtk_client.py" "$fake/qt_client.py"
cat >"$fake/terminal_client.py" <<'PY'
import json, os, sys, time
state = sys.argv[3]
text = os.environ.get("FAKE_TEXT", "")
tmp = state + ".tmp"
with open(tmp, "w", encoding="utf-8") as handle:
    json.dump({"app_id": sys.argv[1], "focused": None, "text": text, "cursor": len(text), "bytes": text.encode().hex()}, handle)
os.replace(tmp, state)
time.sleep(30)
PY
cat >"$fake/application_atspi_client.py" <<'PY'
import json, os, sys, time
state = sys.argv[4]
text = os.environ.get("FAKE_TEXT", "")
tmp = state + ".tmp"
with open(tmp, "w", encoding="utf-8") as handle:
    json.dump({"app_id": sys.argv[2], "focused": True, "text": text, "cursor": len(text)}, handle)
os.replace(tmp, state)
time.sleep(30)
PY
cat >"$fake/cli" <<'SH'
#!/bin/sh
[ "$1" = debug ] && [ "$2" = --focused-app-id ] && [ "$3" = --json ] || exit 2
printf '{"focused_app_id":"%s"}\n' "${FAKE_FOCUSED_APP_ID:-foot}"
SH
chmod +x "$fake/cli"

run_cell() {
    # run_cell EXPECTED_EXIT SCENARIO APP [BACKEND] [LAYOUT]
    expected=$1 scenario=$2 app=$3 backend=${4:-ibus} layout=${5:-us}
    export FAKE_TEXT="${FAKE_TEXT:-}"
    set +e
    output=$(WAYEXPAND_CERTIFICATION_TARGET_APP=$app WAYEXPAND_CERTIFICATION_LAYOUT=$layout \
        WAYEXPAND_CERTIFICATION_BACKEND=$backend WAYEXPAND_LIVE_LAYOUT=us \
        WAYEXPAND_LIVE_STATE_DIR="$test_dir/state" WAYEXPAND_LIVE_CLIENTS="$fake" \
        WAYEXPAND_LIVE_CLI="$fake/cli" \
        sh "$driver" "$scenario" 2>/dev/null </dev/null)
    status=$?
    set -e
    if [ "$status" -ne "$expected" ]; then
        printf 'error: %s/%s/%s/%s exited %s, expected %s: %s\n' \
            "$scenario" "$app" "$backend" "$layout" "$status" "$expected" "$output" >&2
        exit 1
    fi
}

# Cells nobody can perform here are unverified, without opening a window.
run_cell 2 printable-press-release gtk3-textview evdev+libei
run_cell 2 printable-press-release gtk3-textview ibus de
run_cell 2 printable-press-release browser-firefox evdev+libei
run_cell 2 keyboard-hotplug gtk3-textview
run_cell 2 focus-change-during-expansion gtk3-textview
run_cell 2 backspace password-field
run_cell 2 printable-press-release gtk3-textview evdev+wlroots

# The outcome is the exact text the client received.
FAKE_TEXT=alpha run_cell 0 printable-press-release gtk3-textview
FAKE_TEXT=alpha run_cell 0 backspace qt6-plaintextedit
FAKE_TEXT='go alpha now' run_cell 0 fast-typing gtk3-textview
FAKE_TEXT='café ✓ naïve 日本語' run_cell 0 unicode-combining qt6-plaintextedit
FAKE_TEXT=alpha run_cell 0 printable-press-release browser-firefox input-method-v2
FAKE_TEXT=alpha run_cell 0 printable-press-release gtk4-editor-gnome-text-editor input-method-v2
FAKE_TEXT=alpha run_cell 0 printable-press-release terminal-foot input-method-v2
FAKE_TEXT=';wxa' run_cell 0 printable-press-release password-field
FAKE_TEXT=alpha run_cell 1 printable-press-release password-field
FAKE_TEXT=alphaalpha run_cell 1 printable-press-release gtk3-textview
FAKE_TEXT=';wxa' run_cell 1 printable-press-release gtk3-textview
long='WayExpand live certification: the quick brown fox jumps over the lazy dog, then the lazy dog naps while the quick brown fox counts to twenty. '
FAKE_TEXT="$long${long}alpha" run_cell 0 second-trigger-during-nonatomic-replacement gtk3-textview
FAKE_TEXT="$long${long}lpha" run_cell 1 second-trigger-during-nonatomic-replacement gtk3-textview
FAKE_TEXT="$long${long}Z" run_cell 0 modifier-during-nonatomic-replacement qt6-plaintextedit

# The input-method-v2 route (Sway, Hyprland) uses the same outcome rules.
FAKE_TEXT=alpha run_cell 0 printable-press-release gtk3-textview input-method-v2
FAKE_TEXT=';wxa' run_cell 0 printable-press-release password-field input-method-v2
FAKE_TEXT=alpha run_cell 1 printable-press-release password-field input-method-v2
run_cell 2 focus-change-during-expansion qt6-plaintextedit input-method-v2

# The configuration editor restores exact bytes, or removes only its block.
config="$test_dir/expansions.toml"
block='# BEGIN wayexpand-live-certification (temporary)
[[expansion]]
trigger = ";wxa"
replacement = "alpha"
# END wayexpand-live-certification'
original='# my comment
[[expansion]]
trigger   = ":mine"
replacement = "kept"
'
printf '%s' "$original" >"$config"
chmod 0640 "$config"
out="$test_dir/run1"
mkdir -m 0700 "$out"
python3 "$editor" add "$config" "$out" "$block"
grep -F ';wxa' "$config" >/dev/null
[ "$(stat -c %a "$config")" = 600 ]
python3 "$editor" restore "$config" "$out" "$block" >/dev/null
[ "$(cat "$config")" = "$(printf '%s' "$original")" ] || { echo 'error: restore was not exact' >&2; exit 1; }
[ "$(stat -c %a "$config")" = 640 ] || { echo 'error: restore did not preserve config permissions' >&2; exit 1; }

# Never replace a symlink instead of the active configuration it references.
symlink_target="$test_dir/symlink-target.toml"
cp "$config" "$symlink_target"
ln -s "$symlink_target" "$test_dir/symlink-config.toml"
out="$test_dir/symlink-run"
mkdir -m 0700 "$out"
if python3 "$editor" add "$test_dir/symlink-config.toml" "$out" "$block" 2>/dev/null; then
    echo 'error: configuration editor accepted a symlink' >&2
    exit 1
fi
[ -L "$test_dir/symlink-config.toml" ] || { echo 'error: symlink was replaced' >&2; exit 1; }
[ "$(cat "$symlink_target")" = "$(printf '%s' "$original")" ] || { echo 'error: symlink target changed' >&2; exit 1; }

# Cleanup after an interrupted add that saved its backup but had not touched
# the live configuration must be a harmless no-op.
out="$test_dir/interrupted-add"
mkdir -m 0700 "$out"
cp "$config" "$out/original-configuration.toml"
python3 "$editor" restore "$config" "$out" "$block" >/dev/null
[ "$(cat "$config")" = "$(printf '%s' "$original")" ] || { echo 'error: interrupted add changed the configuration' >&2; exit 1; }

out="$test_dir/run2"
mkdir -m 0700 "$out"
python3 "$editor" add "$config" "$out" "$block"
printf '%s\n' '[[expansion]]' 'trigger = ":during"' 'replacement = "edited meanwhile"' >>"$config"
python3 - "$config" "$test_dir/expected-restored" <<'PY'
import sys
data = open(sys.argv[1], "rb").read()
start = data.index(b"# BEGIN wayexpand-live-certification")
marker = b"# END wayexpand-live-certification"
end = data.index(marker) + len(marker)
newline = data.find(b"\n", end)
end = newline + 1 if newline >= 0 else len(data)
with open(sys.argv[2], "wb") as handle:
    handle.write(data[:start] + data[end:])
PY
python3 "$editor" restore "$config" "$out" "$block" >/dev/null
if grep -F ';wxa' "$config" >/dev/null; then echo 'error: test block left behind' >&2; exit 1; fi
grep -F ':during' "$config" >/dev/null || { echo 'error: concurrent edit lost' >&2; exit 1; }
grep -F ':mine' "$config" >/dev/null || { echo 'error: user snippet lost' >&2; exit 1; }
cmp "$config" "$test_dir/expected-restored" || {
    echo 'error: concurrent restore changed bytes outside the marked block' >&2
    exit 1
}

printf '%s\n' 'live certification driver test passed'
