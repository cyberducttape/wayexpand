#!/bin/sh
# check-desktop-launcher.sh DESKTOP_FILE
#
# Fails unless every Exec line in DESKTOP_FILE (the main entry and each
# desktop action) names a program a launcher can start with the current PATH.
# The install tests run it with ~/.local/bin left off PATH, as in a graphical
# session that never read a shell profile. Exec values are unescaped and split
# as the Desktop Entry Specification describes.
set -eu

if [ "$#" -ne 1 ] || [ ! -f "$1" ]; then
    printf '%s\n' 'usage: check-desktop-launcher.sh DESKTOP_FILE' >&2
    exit 2
fi
python3 -I - "$1" <<'EOF'
import os
import shutil
import sys


def unescape_string(value):
    out, index = [], 0
    while index < len(value):
        char = value[index]
        if char == "\\" and index + 1 < len(value):
            following = value[index + 1]
            out.append({"s": " ", "n": "\n", "t": "\t", "r": "\r", "\\": "\\"}.get(following, "\\" + following))
            index += 2
            continue
        out.append(char)
        index += 1
    return "".join(out)


def split_exec(value):
    arguments, current, quoted, started, index = [], [], False, False, 0
    while index < len(value):
        char = value[index]
        if quoted:
            if char == "\\" and index + 1 < len(value) and value[index + 1] in '"`$\\':
                current.append(value[index + 1])
                index += 2
                continue
            if char == '"':
                quoted = False
            else:
                current.append(char)
        elif char == '"':
            quoted, started = True, True
        elif char == " ":
            if started:
                arguments.append("".join(current))
                current, started = [], False
        else:
            current.append(char)
            started = True
        index += 1
    if quoted:
        raise SystemExit("unterminated quote in Exec")
    if started:
        arguments.append("".join(current))
    return arguments


path = sys.argv[1]
group, checked = None, 0
with open(path, encoding="utf-8") as entry:
    for line in entry:
        line = line.rstrip("\n")
        if line.startswith("["):
            group = line
            continue
        if not line.startswith("Exec="):
            continue
        arguments = split_exec(unescape_string(line[len("Exec="):]))
        program = arguments[0].replace("%%", "%")
        resolved = program if os.path.isabs(program) else shutil.which(program)
        if not resolved or not os.path.isfile(resolved) or not os.access(resolved, os.X_OK):
            raise SystemExit(f"{group}: Exec program {program!r} is not executable from PATH={os.environ.get('PATH', '')}")
        checked += 1
if checked < 2:
    raise SystemExit(f"expected the main entry and the picker action, found {checked} Exec line(s)")
EOF
