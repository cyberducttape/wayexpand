#!/bin/sh
# Run the exhaustive IBus/evdev ownership model (crates/core/src/ownership_model.rs).
#
# Ordinary `cargo test` runs only the quick scenarios. The exhaustive ones
# explore 1.7 to 3.8 million states each and need about 1 GB of memory
# apiece, so they are ignored by default. Run this when ownership code or
# docs/IBUS_EVDEV_OWNERSHIP.md changes, and on a schedule.
#
#   OWNERSHIP_MODEL_THREADS=N   scenarios to run at once (default 2)
set -eu

threads=${OWNERSHIP_MODEL_THREADS:-2}
case "$threads" in
    '' | *[!0-9]* | 0)
        printf 'OWNERSHIP_MODEL_THREADS must be a positive integer\n' >&2
        exit 2
        ;;
esac

project_dir=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$project_dir"
exec cargo test --locked --release -p wayexpand-core --lib ownership_model:: \
    -- --include-ignored --test-threads="$threads"
