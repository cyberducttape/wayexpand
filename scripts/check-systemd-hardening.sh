#!/bin/sh
# Enforce the security properties relied on by the user services. The
# systemd-analyze security score is useful context, but this explicit contract
# is what makes hardening regressions fail CI.
set -eu

units='systemd/wayexpand.service systemd/wayexpand-input-method.service systemd/wayexpand-evdev.service systemd/wayexpand-control.service'
broker_unit='systemd/wayexpand-action-broker.service'
required='NoNewPrivileges=yes UMask=0077 PrivateTmp=yes ProtectSystem=strict ProtectHome=read-only ProtectHostname=yes ProtectProc=invisible ProcSubset=pid SystemCallArchitectures=native ProtectKernelTunables=yes ProtectControlGroups=no Delegate=yes Environment=WAYEXPAND_PROCESS_CGROUP=required RestrictSUIDSGID=yes RestrictNamespaces=yes RestrictRealtime=yes LockPersonality=yes MemoryDenyWriteExecute=yes RestrictAddressFamilies=AF_UNIX MemoryMax=256M TasksMax=32 LimitNOFILE=64 LimitCORE=0'

for unit in $units; do
    [ -f "$unit" ] || { printf '%s\n' "missing unit: $unit" >&2; exit 1; }
    for expected in $required; do
        if ! grep -Fx "$expected" "$unit" >/dev/null; then
            printf '%s\n' "$unit: required hardening directive missing or changed: $expected" >&2
            exit 1
        fi
    done
done

control_unit='systemd/wayexpand-control.service'
for expected in PrivateMounts=yes 'ReadWritePaths=%t %h/.config/wayexpand' 'ExecStart=%h/.local/lib/wayexpand/current/bin/wayexpand-daemon --source=control --backend=libei'; do
    if ! grep -Fx "$expected" "$control_unit" >/dev/null; then
        printf '%s\n' "$control_unit: control-only runtime contract missing or changed: $expected" >&2
        exit 1
    fi
done

for expected in NoNewPrivileges=yes UMask=0077 PrivateTmp=yes ProtectSystem=strict ProtectHome=read-only ProtectHostname=yes ProtectProc=invisible ProcSubset=pid SystemCallArchitectures=native IPAddressDeny=any ProtectKernelTunables=yes ProtectControlGroups=no Delegate=yes Environment=WAYEXPAND_PROCESS_CGROUP=required RestrictSUIDSGID=yes RestrictNamespaces=yes RestrictRealtime=yes LockPersonality=yes MemoryDenyWriteExecute=yes RestrictAddressFamilies=AF_UNIX MemoryMax=256M TasksMax=32 LimitNOFILE=64 LimitCORE=0; do
    if ! grep -Fx "$expected" "$broker_unit" >/dev/null; then
        printf '%s\n' "$broker_unit: required hardening directive missing or changed: $expected" >&2
        exit 1
    fi
done

if ! grep -Fx 'SystemCallFilter=~@clock @cpu-emulation @debug @module @mount @obsolete @privileged @raw-io @reboot @resources @swap' "$broker_unit" >/dev/null; then
    printf '%s\n' "$broker_unit: required syscall filter missing or changed" >&2
    exit 1
fi

if ! grep -Fx 'ReadWritePaths=%t %h/.config/wayexpand %h/.local/state/wayexpand' "$broker_unit" >/dev/null; then
    printf '%s\n' "$broker_unit: audit state directory must be writable by the broker" >&2
    exit 1
fi

for unit in $units "$broker_unit"; do
    if ! grep -Fx 'ReadWritePaths=/sys/fs/cgroup' "$unit" >/dev/null; then
        printf '%s\n' "$unit: delegated process containment requires writable cgroup mount access" >&2
        exit 1
    fi
done

printf '%s\n' "systemd hardening contract passed for: $units $broker_unit"
