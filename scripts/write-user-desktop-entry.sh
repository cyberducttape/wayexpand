#!/bin/sh
# write-user-desktop-entry.sh SOURCE DESTINATION GUI_EXECUTABLE
#
# Writes the per-user copy of desktop/wayexpand.desktop with every
# `Exec=wayexpand-gui ...` line pointing at GUI_EXECUTABLE, an absolute path.
# A graphical session's launcher does not necessarily have ~/.local/bin on
# its PATH (a shell profile does not set the session's environment), so the
# unchanged entry could show in the menu and then start nothing. System
# packages install the unchanged entry, whose program is on the default PATH.
#
# The path is quoted and escaped as the Desktop Entry Specification requires:
# inside the quotes `"`, `` ` ``, `$` and `\` take a backslash, the string
# escaping of the value doubles every backslash, and `%` is written `%%`.
set -eu

if [ "$#" -ne 3 ]; then
    printf '%s\n' 'usage: write-user-desktop-entry.sh SOURCE DESTINATION GUI_EXECUTABLE' >&2
    exit 2
fi
source_entry=$1
destination=$2
gui=$3

case "$gui" in
    /*) ;;
    *)
        printf '%s\n' "error: the GUI path must be absolute: $gui" >&2
        exit 1
        ;;
esac
# A newline or other control character cannot be written into a desktop
# entry value; refuse rather than produce a broken launcher.
if printf '%s' "$gui" | LC_ALL=C grep -q '[[:cntrl:]]'; then
    printf '%s\n' 'error: the GUI path contains a control character' >&2
    exit 1
fi

escaped=$(printf '%s' "$gui" | sed -e 's/\\/\\\\\\\\/g' -e 's/["`$]/\\\\&/g' -e 's/%/%%/g')
temporary="$destination.tmp.$$"
trap 'rm -f -- "$temporary"' EXIT
WAYEXPAND_GUI_EXEC="\"$escaped\"" awk '
    /^Exec=/ {
        if ($0 != "Exec=wayexpand-gui" && index($0, "Exec=wayexpand-gui ") != 1) {
            print "error: unexpected Exec line in the desktop entry: " $0 > "/dev/stderr"
            failed = 1
            exit 1
        }
        print "Exec=" ENVIRON["WAYEXPAND_GUI_EXEC"] substr($0, length("Exec=wayexpand-gui") + 1)
        rewritten++
        next
    }
    { print }
    END {
        if (!failed && rewritten == 0) {
            print "error: the desktop entry has no Exec line" > "/dev/stderr"
            exit 1
        }
    }
' "$source_entry" >"$temporary"
chmod 0644 "$temporary"
mv -f -- "$temporary" "$destination"
trap - EXIT
