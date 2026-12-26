# Performance Tuning

WayExpand keeps matching bounded so typing latency does not grow with the
amount of text in the focused application. The matcher uses a trie and a
rolling input buffer; it does not scan the whole document or run every
snippet's command on each keystroke.

## What is bounded

The important limits are:

| Resource | Default | Allowed maximum | Why it matters |
| --- | ---: | ---: | --- |
| Rolling matcher buffer | 128 characters | 4096 characters | Bounds per-keystroke state and memory |
| Expansions | — | 10,000 | Prevents unbounded config/matcher growth |
| Replacement text | — | 1 MiB | Bounds injection and command output handling |
| Config file | — | 16 MiB | Prevents oversized reloads |
| Fleet source file | — | 16 MiB per source; 16 MiB aggregate pack ceiling | Bounds integrity scans and fleet parsing |

The matcher limit is measured in characters, not kilobytes. A 128-character
default is usually enough for short triggers; it is not a 1 KB replacement
limit. Raise it only when a trigger genuinely needs more preceding context.

## Choosing `max_buffer_chars`

Keep the default for ordinary snippets:

```toml
[settings]
max_buffer_chars = 128
```

Increase it when the longest trigger or the context required by a
`word-boundary` match is longer than the current window:

```toml
[settings]
max_buffer_chars = 512
```

The tradeoff is small but real: a larger window retains more recent input and
does more bounded work per event. If the buffer is too small, a
word-boundary match fails closed when the preceding context has been evicted;
it does not guess and expand unsafely.

Validation refuses a snippet whose trigger and aliases are all longer than
`max_buffer_chars`, because such a trigger could never be typed in full. The
error names the snippet and the smallest value that would work.

Trigger risk checks (`wayexpand validate` and `wayexpand stats`) also name
two softer cases: an individual alias or case variant (`propagate_case`) that
is longer than the buffer while another spelling fits, and a word-boundary
trigger exactly as long as the buffer. The character before such a trigger is
never kept, so the engine cannot confirm a word boundary and expands it only at
the start of input. Keep `max_buffer_chars` at least one character longer than
your longest word-boundary trigger.

After an apostrophe (`don't`, `l'été`) a word-boundary trigger needs one more
character: the one before the apostrophe, which tells a new word from a word
that continues. With `max_buffer_chars` exactly one longer than the trigger,
it expands normally but not right after an apostrophe. `wayexpand validate`
prints this as a `trigger note` (and lists it in `trigger_notes` with
`--json`); notes are informational and do not fail `--deny-risks`.

## Large snippet libraries

The supported ceiling is 10,000 expansions. For a large library:

1. Keep triggers distinctive. Very short common prefixes create more trie
   branches and more opportunities to inspect candidate matches.
2. Disable unused snippets with `enabled = false` rather than deleting them;
   disabled entries remain editable and are not added to the active matcher.
3. Use `wayexpand search` and tags to find stale entries, then remove or
   disable them in the TUI/GUI.
4. Split organizational content into fleet layers when appropriate so a
   machine loads only the snippets it needs.
5. Keep command-backed snippets for deliberate dynamic values. Commands are
   bounded, but process startup and output handling cost more than a literal
   replacement.

Measure the actual config instead of guessing:

```sh
wayexpand validate --json
wayexpand list --json | jq '{count, hotkey_count}'
```

`validate --json` reports `expansion_count` and `max_buffer_chars`. The
configuration is rejected above the documented limits, so a successful
validation is also a useful capacity check.

## If matching feels slow

First separate matching latency from backend latency:

```sh
time wayexpand test ';;hello'
wayexpand validate --json
wayexpand status --json
journalctl --user -u wayexpand-input-method.service -n 100 --no-pager
```

If the one-shot test is fast but live expansion is slow, inspect compositor,
portal, or injection reconnect messages. If validation is slow, check config
size and expansion count. Do not increase `max_buffer_chars` as a general
performance fix; it increases retained input and is only useful for longer
context requirements.

For reproducible engine measurements, contributors can use the matcher
benchmark in `crates/core/benches/matcher.rs`:

```sh
cargo bench --locked -p wayexpand-core --bench matcher
```

The benchmark measures matching itself; it does not certify a compositor or
input backend.

The editor's library search has its own benchmarks in
`crates/gui/benches/gui_edit.rs`:

```sh
cargo bench --locked -p wayexpand-gui --bench gui_edit -- gui_search
```

`gui_search_index_build` rebuilds the sidebar's search index, which happens on
load and after every save; `gui_search_keystroke` is one keystroke in the
search box with every search field enabled. One run on an AMD Ryzen 7 7735U
(2026-11-15, release build, median):

| Library | Index rebuild | Search keystroke |
|---|---|---|
| 100 snippets | 0.05 ms | 0.01 ms |
| 1,000 snippets | 0.5 ms | 0.1 ms |
| 10,000 snippets | 6.6 ms | 1.1 ms |
| 10,000 snippets, 1 kB replacements | 8.9 ms | — |

A keystroke stays well inside one 60 Hz frame (16.7 ms) at the 10,000-snippet
ceiling, and the rebuild runs once per save, not per frame. These are one
machine's numbers, not a guarantee; rerun the benchmark on yours.

Fleet integrity checks use bounded reads and the same 16 MiB per-source ceiling
as normal configuration loading. Large snippet libraries should be split into
validated layers rather than placed in one oversized source. Measure repeated
atomic saves with a representative library and record reload latency separately
from trigger-to-output latency.

To validate the shipped service limits with the isolated workload, run it inside
a transient user service:

```sh
systemd-run --user --wait --pipe --collect \
  --property=MemoryMax=256M --property=TasksMax=32 --property=LimitNOFILE=64 \
  env SOAK_SECONDS=300 SOAK_SAMPLE_INTERVAL_SECONDS=5 \
      SOAK_RESTART_INTERVAL_SECONDS=60 scripts/soak-daemon.sh
```

The run should include worker saturation, reloads, control requests, and
restarts while verifying that status remains responsive and resource failures
are reported explicitly.
