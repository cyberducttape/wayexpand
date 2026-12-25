# Performance baselines

## User-visible latency priorities

The matcher benchmark is a regression check for the core, not WayExpand's
primary performance target. The expensive path is from a completed physical
trigger to a correct result in the focused application. Performance work must
not shorten safety deadlines, remove the non-atomic output interruption poll,
or promote an unverified output route just to improve a timing number.

| Measurement | Existing evidence | What it does not establish |
| --- | --- | --- |
| Physical key to recognized trigger, p50/p95/p99 | Not yet measured end to end. `matcher_latency_*` begins after the daemon receives an input event. | Device, compositor, scheduling, and capture delivery delay. |
| Trigger to output completion, by route and size | `injection_latency_profiles` reports rolling p50/p95/p99 by output mode and replacement-size bucket; `output_queue_latency_*` measures queue wait. | Application paint or proof that the target applied the replacement. IBus signals and synthetic key acknowledgments remain unverified without a real-client result check. |
| Physical interruption to backend return | The bounded recent-outcomes trace records `interrupt_to_backend_return_us`; `wayexpand status --json` also exposes rolling sample count and p50/p95/p99 in `output_interrupt_to_backend_return_*`. | Timing starts when the daemon observes input, not at the physical key. Backend return does not prove the compositor or client stopped rendering output. Physical-key-to-detection and target-text integrity still require a real input/output stress harness. |
| Compositor/portal acknowledgment wait | Included in output transaction timing when the backend call waits for completion; asynchronous queue wait is reported separately. | Client rendering after protocol completion. |
| Configuration reload at 1K/10K snippets | `crates/core/benches/config_edit.rs` measures reload/build costs; the IBus runtime profile measures multi-context reload separately. | Desktop input responsiveness during a live daemon reload. |
| Long-term RSS, file descriptors, threads | `scripts/soak-daemon.sh` samples these during a bounded synthetic workload. | A 72-hour physical-desktop soak; release guidance still requires that separately. |

Prioritize filling the missing physical-path measurements and running the
real-client integrity corpus before tuning matcher microseconds. Report p50,
p95, and p99 with the exact route, compositor, application, replacement size,
sample count, and whether the result was verified in the target. Do not combine
injector acknowledgment with target-visible completion under one label.

The checked-in matcher benchmark measures the cost of feeding a trigger one
character at a time through an initialized `ExpansionEngine` containing 100,
1,000, or 10,000 snippets. Configuration parsing and engine construction are
excluded from the timed section.

### Proposed reference-desktop targets

These are investigation targets from the performance review, not measured
results, current guarantees, or CI release gates. Establish them on named
reference hardware and sessions before using them to accept or reject a
change:

| Metric | Proposed target | Measurement boundary |
| --- | ---: | --- |
| Idle daemon CPU | < 0.1% average | Sample daemon process CPU over a defined idle interval; report interval and desktop session. |
| Idle daemon memory | < 40 MiB | Report RSS and, where available, PSS separately after startup settles. |
| Ordinary core matching | < 50 µs p99 | Existing core benchmark; keep matcher construction and backend delivery out of this number. |
| Quick Picker search | < 50 ms p95 | Changed-query ranking, by library size and query shape. |
| GUI opening | < 500 ms | User-visible invocation to first interactive frame, on reference hardware. |
| Reload with 10,000 snippets | < 300 ms | Parse, validate, and construct the live engine; separately report desktop scheduling impact. |
| Idle memory growth | No sustained growth | Long soak with sample duration, RSS/PSS, file descriptors, and worker counts. |
| Unexpected text corruption | Zero | Separate integrity gate, exercised with real clients and concurrent physical input; do not trade this for speed. |

Measure route and compositor combinations independently. A backend that
submits a transaction atomically and a route that types paced key events do
not share a meaningful delivery-latency population. Record physical-key
capture-to-matcher time, matcher time, queue wait, backend transaction time,
and target-observed completion as separate spans when the harness can observe
them. Current daemon timing starts after input event delivery and must not be
presented as physical-key-to-visible-text latency.

Run it with:

```sh
cargo bench --locked -p wayexpand-core --bench matcher
```

### Quick Picker changed-query scoring: 2026-11-28

`crates/gui/benches/gui_edit.rs` now benchmarks the same normalized scoring
function used by the Quick Picker. It compares a full scan for
`:snippet0000` with the existing incremental path after extending
`:snippet000` to that query, where the previous query's matching indices are
rescored. Fixtures contain synthetic lowercase triggers and descriptions at
100, 1,000, 5,000, and 10,000 entries. These times cover scoring and candidate
iteration only; they exclude GUI event processing, result selection, rendering,
and configuration construction.

Criterion's default sampling on an AMD Ryzen 7 7735U / Linux x86_64 with Rust
1.96.0 (100 samples, 3 s warmup, 5 s target measurement) measured:

| Entries | Full scan | Extended query candidates |
| ---: | ---: | ---: |
| 100 | 16.00 µs | 15.92 µs |
| 1,000 | 187.45 µs | 41.74 µs |
| 5,000 | 879.94 µs | 246.74 µs |
| 10,000 | 1.756 ms | 509.72 µs |

Criterion's reported 95% intervals were 15.76–16.44 µs / 15.87–15.98 µs
(100 entries), 179.96–197.00 µs / 41.19–42.42 µs (1,000), 876.68–884.09 µs /
246.18–247.45 µs (5,000), and 1.753–1.761 ms / 508.61–511.09 µs (10,000),
shown as full scan / extension. These are scorer-only results, not end-to-end
latency or p95 user-visible measurements. The 10,000-entry full scan remains
well below the proposed 50 ms search target in this fixture, and extension
filtering substantially narrows the later query. Current evidence does not
justify a debounce or a search database; repeat on representative libraries
and reference desktops before changing search behavior for performance.

Run it with:

```sh
cargo bench --locked -p wayexpand-gui --bench gui_edit -- quick_picker_query_ranking
```

## Regex triggers and keystroke cost: 2026-12-19

`crates/core/benches/matcher.rs` group `regex_keystroke` measures an engine
with 9,936 literal snippets and the maximum 64 regex triggers (shape
`:rNN(?P<n>[0-9]{1,6})(?P<u>kg|lb|km|mi)=`), its buffer already full of
prose. Regex triggers run as one `RegexSet` pass on every keystroke that
completes no literal trigger, so the ordinary keystroke below is what every
key costs a regex user.

```sh
cargo bench --locked -p wayexpand-core --bench matcher -- "regex_keystroke|matcher_latency|long_buffer_keystroke/type"
```

Intel Core i7-7820HQ (8 threads), rustc 1.96.0, release profile; criterion
medians:

| Measurement | Buffer 128 (default) | Buffer 4,096 (maximum) |
| --- | ---: | ---: |
| Ordinary keystroke, type + BackSpace pair, 64 regex triggers | 0.95 µs | 20.9 µs |
| Keystroke completing a regex trigger (captures and rendering) | 17.0 µs | 42.1 µs |
| Literal trigger typed in full, 100 / 1,000 / 10,000 snippets | 2.69 / 2.74 / 2.87 µs | — |
| Ordinary keystroke pair, ASCII / NFD prose, no regex | — | 0.14 / 40.1 µs |

All are far inside the audit's proposed targets (ordinary keystroke under
100 µs, literal match under 250 µs, regex match under 1 ms). The cost grows
with the buffer because the regex pass reads the whole buffer; at the
default size it is negligible. No change was made.

### Idle CPU of the running services

Measured on the developer's GNOME 50 desktop by sampling `utime + stime`
from `/proc` over 60 s with no typing in progress:

| Process | CPU | Notes |
| --- | ---: | --- |
| `wayexpand-daemon --source=control` (1.3.7-dev+240d78445501) | 0.65% | 0.69% averaged over its first 70 minutes; the GNOME keyboard-layout poll thread was the largest share |
| `wayexpand-ibus` | 0.07% | 30 s sample |

The control daemon polled the GNOME Shell extension for the keyboard layout
twice a second although it only types for quick insert and hotkeys. The poll
now stops after 30 s without a layout request and the first request after
that waits for a fresh read (see `GNOME_LAYOUT_IDLE_AFTER` in
`crates/daemon/src/evdev_layout.rs`). Remeasure after installing a build
with that change.

## Baseline: 2026-10-01

Captured on an AMD Ryzen 7 7735U (16 logical CPUs), Linux x86_64, with
`rustc 1.96.0` and Criterion 0.8.2. This is the benchmark recording
toolchain; the project MSRV is Rust 1.92 (see `Cargo.toml`):

| Snippets | Estimate | 95% interval |
| ---: | ---: | ---: |
| 100 | 2.8081 µs | 2.8062–2.8105 µs |
| 1,000 | 2.8166 µs | 2.8151–2.8180 µs |
| 10,000 | 2.8191 µs | 2.8183–2.8200 µs |

These are machine-specific reference values, not a release performance
guarantee. Compare like-for-like hardware and toolchain when investigating a
regression; Criterion's full reports are written to `target/criterion`.

### Scalar/reusable-result harness: 2026-10-30

The matcher latency case now feeds each trigger scalar through
`process_text_char_into` and reuses its result vector. This avoids measuring a
temporary `String` per typed scalar and lets result capacity be reused. An
empty returned `Vec` in the previous harness did not itself allocate heap
memory; actual match-result construction remains part of the timed event. The
benchmark measures the initialized core engine and emitted expansion result,
not backend decoding or insertion. This workload change means the numbers
below must not be compared directly with the 2026-10-01 baseline.

On the same AMD Ryzen 7 7735U / Linux 7.0.0-38-generic / Rust 1.96.0 host,
two short runs (10 samples, 1 s warmup, 2 s measurement) produced these
matcher estimates:

| Snippets | Run 1 | Run 2 |
| ---: | ---: | ---: |
| 100 | 5.45 µs | 6.77 µs |
| 1,000 | 4.22 µs | 4.67 µs |
| 10,000 | 4.37 µs | 4.35 µs |

The run-to-run spread at smaller library sizes is a reason to treat these as
directional measurements, not an SLO. The matcher benchmark's remaining
workloads measured 70 ns for buffered ASCII type/backspace, 50.6 µs for the
long NFD buffer case, and 73.4 µs for a grapheme spanning the full buffer.
Amplified matcher construction measured 30.3 / 68.2 / 165.4 ms at 1,000 /
5,000 / 10,000 snippets; parse, validation, and build measured 54.0 / 271.9 ms
at 1,000 / 10,000 snippets. Criterion warned that the 10-sample target was
extended for several construction cases.

## Input-path allocation probe

The isolated allocation probe warms the bounded engine buffer and caller-owned
result vector, then counts allocator requests while processing 100,000
nonmatching ASCII scalar events through each of the immediate and deferred
event APIs. It asserts zero warmed-path heap allocations for both:

```sh
cargo run --locked --release -p wayexpand-core --example input_path_allocations
```

This measures core event dispatch after input has already been decoded to
`char`. It does not include XKB lookup, backend protocol parsing, event
queueing, configuration reloads, output transactions, matching triggers, or
allocation when a result is actually produced. The ordinary single-scalar
XKB path now forwards a `TextChar`; multi-scalar text and composed commits
retain the owned string event. Use the probe as a narrow core regression
check, not as an end-to-end daemon allocation claim.

## Hotkey child-exit polling probe

The hotkey worker checks child completion with `waitid(WNOWAIT)` and sleeps
for 5 ms between checks. Run the focused probe with:

```sh
WAYEXPAND_PROCESS_CGROUP=disabled cargo test --locked -p wayexpand-core \
  benchmark_hotkey_polling_wait -- --ignored --nocapture
```

The probe measures only the wait interval after spawning `/bin/sleep 0.025`;
it does not include production cgroup setup, command setup, or output handling.
Two runs on this host (100 samples each) reported 7.96 and 7.97 `waitid`
polls per child, p50 36.25 / 36.23 ms, and p95 36.70 / 36.67 ms. An uncontained
blocking `Child::wait` reference measured p50 32.05 / 32.10 ms and p95 32.58 /
32.77 ms. That reference does not preserve descendant cleanup and is not a
drop-in replacement. The approximately 4 ms completion-detection overhead is
small beside the 25 ms command duration; the poll loop remains unchanged until
an event-driven alternative can wake promptly for both child exit and daemon
shutdown while retaining the process-group/cgroup cleanup guarantees.

## Evdev capture and translation benchmark

The evdev benchmark feeds press/release pairs through a synthetic file
descriptor and measures the full backend turn: descriptor polling, device
batch retrieval, XKB translation, and core event queuing. It does not require
keyboard permissions or a physical device. It does not model kernel driver
latency, compositor delivery, or a live layout switch.

```sh
cargo bench --locked -p wayexpand-backend-evdev --features benchmark --bench capture_translate
```

## IBus context runtime profile

Run the focused profile with:

```sh
WAYEXPAND_PROCESS_CGROUP=disabled cargo bench --locked -p wayexpand-backend-ibus --bench runtime-profile
```

It measures construction and reload of text-only and async-capable IBus engine
contexts, process thread count, Linux RSS/PSS, and p50/p95/p99 for a single
`ProcessKeyEvent` call. The typing timing excludes D-Bus transport and the
client application. RSS/PSS and thread counts come from `/proc`; other
platforms print `n/a` for those values. Worker counts reported by the adapter
are included alongside actual process threads to make per-context scaling
visible.
The final phase queues a 16-command `/usr/bin/sleep 0.02` burst per context
at 1, 4, and 16 contexts and reports per-context first and last completion
times. It is a local scheduling/fairness probe, not a production throughput
claim.

## IBus surrounding-text updates

Run the Unicode document-update benchmark with:

```sh
cargo bench --locked -p wayexpand-backend-ibus --bench surrounding-text
```

The harness applies an IBus-style cursor update and processes the next key on
an adapter using a multilingual text buffer. The adapter retains only the
Unicode scalars before the cursor that a match could need: the larger of
`max_buffer_chars` and the 128-scalar trigger limit, plus a boundary
character (129 at the default buffer, at most 4,097). The model reserves
exactly that many `char`s (4 bytes each: 516 B at the default buffer, about
16 KiB at the maximum). This bounds the per-context model without changing
the IBus scalar-offset contract. The measurements below used the default
buffer. Unit coverage includes Unicode cursor offsets, selections, invalid
positions, and local delete/commit updates.

On AMD Ryzen 7 7735U / Linux 7.0.0-42-generic / Rust 1.96.0, one 30-sample
run before the bounded window and one after measured:

| Document scalars | Previous update estimate | Bounded-window estimate |
| ---: | ---: | ---: |
| 126 | 664 ns | 379 ns |
| 4,095 | 13.49 µs | 8.34 µs |
| 65,535 | 130.96 µs | 129.47 µs |

These are short, machine-specific estimates. Large documents still require a
scan to translate IBus's scalar cursor offset; the bounded model primarily
reduces retained and allocated text. This benchmark does not measure D-Bus
delivery, application response, or event-to-expansion latency.

### Full update and next-key probe: 2026-11-08

The focused harness runs ASCII-only and mixed ASCII/multibyte Unicode
documents at approximately 128 B, 100 KiB, and 2 MiB. Each sample times
`SetSurroundingText` model construction plus the next adapter key event and
reset. It reports p50/p95/p99 across 2,000 samples and allocator-requested
bytes per update/key pair (including realloc request sizes; this is not peak
memory or RSS).

On an AMD Ryzen 7 7735U / Linux 7.0.0-42-generic / Rust 1.96.0 run:

| Input document | p50 | p95 | p99 | Allocated bytes/update + key |
| --- | ---: | ---: | ---: | ---: |
| ASCII / 128 B | 5.73 µs | 8.17 µs | 9.08 µs | 1,053 B |
| ASCII / 100 KiB | 129.98 µs | 154.49 µs | 290.26 µs | 645 B |
| ASCII / 2 MiB | 2.42 ms | 2.50 ms | 2.96 ms | 645 B |
| Mixed UTF-8 / 128 B | 5.73 µs | 6.29 µs | 7.19 µs | 1,053 B |
| Mixed UTF-8 / 100 KiB | 120.34 µs | 131.58 µs | 137.03 µs | 645 B |
| Mixed UTF-8 / 2 MiB | 2.22 ms | 2.27 ms | 2.36 ms | 645 B |
Allocation remains bounded for large documents, while latency scales with the
document because locating the IBus scalar cursor still scans from the start.
These are local microbenchmark observations, not end-to-end typing latency.
They exclude D-Bus transport, compositor scheduling, target application
rendering, and GUI stalls; the harness runs synchronously on its benchmark
thread.

### Recheck: 2026-11-11

Re-ran the same six cases on the same AMD Ryzen 7 7735U with Linux
7.0.0-43-generic and Rust 1.96.0:

| Input document | p50 | p95 | p99 | Allocated bytes/update + key |
| --- | ---: | ---: | ---: | ---: |
| ASCII / 128 B | 7.54 µs | 9.15 µs | 10.96 µs | 1,053 B |
| ASCII / 100 KiB | 90.72 µs | 197.10 µs | 245.70 µs | 645 B |
| ASCII / 2 MiB | 1.62 ms | 2.09 ms | 2.69 ms | 645 B |
| Mixed UTF-8 / 128 B | 5.80 µs | 6.29 µs | 7.05 µs | 1,053 B |
| Mixed UTF-8 / 100 KiB | 84.79 µs | 94.92 µs | 107.00 µs | 645 B |
| Mixed UTF-8 / 2 MiB | 1.56 ms | 1.71 ms | 1.82 ms | 645 B |

The large-document scan remains linear, but this run's 2 MiB p95 was about
1.7–2.1 ms with bounded allocations. This does not justify an algorithmic
rewrite by itself; keep the benchmark as a regression signal and measure on
actual large-document clients before changing cursor-location logic. Results
are machine-specific and do not include D-Bus or application response time.

### Window reservation: 2026-12-25

The model used to reserve twice its window. It never holds more than the
window (local edits drop old text before appending), so it now reserves the
window only. Same harness, before and after, on an Intel Core i7-7820HQ /
Linux 7.3.9 / Rust 1.96.0 at the default buffer:

| Input document | p50 before | p50 after | Allocated bytes before | Allocated bytes after |
| --- | ---: | ---: | ---: | ---: |
| ASCII / 128 B | 561 ns | 538 ns | 1,257 B | 741 B |
| ASCII / 100 KiB | 84.04 µs | 84.04 µs | 1,257 B | 741 B |
| ASCII / 2 MiB | 1.83 ms | 1.81 ms | 1,257 B | 741 B |
| Mixed UTF-8 / 128 B | 519 ns | 516 ns | 1,257 B | 741 B |
| Mixed UTF-8 / 100 KiB | 74.16 µs | 76.20 µs | 1,257 B | 741 B |
| Mixed UTF-8 / 2 MiB | 1.59 ms | 1.67 ms | 1,257 B | 741 B |

Allocation per update falls by exactly the 129 unused `char`s (516 B);
timings are unchanged within run-to-run noise. Both runs are single runs
on one machine.

### Same-day repeat on the current worktree

A repeat on the same host and toolchain produced:

| Input document | p50 | p95 | p99 | Allocated bytes/update + key |
| --- | ---: | ---: | ---: | ---: |
| ASCII / 128 B | 5.73 µs | 6.29 µs | 7.47 µs | 1,053 B |
| ASCII / 100 KiB | 91.63 µs | 102.88 µs | 127.11 µs | 645 B |
| ASCII / 2 MiB | 1.62 ms | 1.69 ms | 1.75 ms | 645 B |
| Mixed UTF-8 / 128 B | 5.80 µs | 6.29 µs | 7.26 µs | 1,053 B |
| Mixed UTF-8 / 100 KiB | 88.91 µs | 95.89 µs | 102.04 µs | 645 B |
| Mixed UTF-8 / 2 MiB | 1.56 ms | 1.65 ms | 1.75 ms | 645 B |

The results reinforce the scan's linear scaling while showing a relatively
stable large-document tail on this machine. This is still a backend-local
microbenchmark; it does not measure physical-key-to-trigger delay, D-Bus
delivery, compositor scheduling, or target-application updates.

### Baseline: 2026-11-07

Captured on AMD Ryzen 7 7735U (16 logical CPUs), Linux 7.0.0-42-generic,
x86_64, Rust 1.96.0. Text-only contexts start no asynchronous workers. An
async-capable context currently starts four command workers and one hotkey
worker of its own:

| Async contexts | Context construction median | Worker threads | Process threads | RSS | PSS |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 0.256 ms | 5 | 6 | 4,120 KiB | 2,048 KiB |
| 4 | 0.855 ms | 20 | 21 | 4,352 KiB | 2,280 KiB |
| 16 | 3.411 ms | 80 | 81 | 5,364 KiB | 3,292 KiB |

Command-capable configuration reload, measured as the time to reconfigure all
contexts in the row (25 samples):

| Contexts | p50 | p95 | p99 |
| ---: | ---: | ---: | ---: |
| 1 | 0.228 ms | 0.396 ms | 0.447 ms |
| 4 | 1.058 ms | 1.311 ms | 1.384 ms |
| 16 | 4.107 ms | 4.986 ms | 6.482 ms |

The per-key processing profile reported p50/p95/p99 of 3.771/3.911/4.400 µs
with no async contexts and 3.771/3.911/4.400 µs while 16 async contexts were
live. These values are a single-run baseline, not an end-to-end desktop latency
claim. The result motivates sharing a fixed-size worker pool across IBus
contexts; that refactor must keep context-specific cancellation, completion
routing, and independent command/hotkey queue limits intact.

The poll loop reuses thread-local descriptor and ready/lost-index buffers, so
the repeated benchmark iterations exercise the warmed path. Use a separate
real-session soak to measure process idle CPU and compositor layout-switch
latency; the synthetic benchmark cannot report those values.

### Recheck: 2026-11-11

Historical pre-shared-pool baseline: this profile was run on the same AMD
Ryzen 7 7735U, on Linux 7.0.0-43-generic with Rust 1.96.0, before the
process-wide pool was implemented. Text-only contexts started no async
workers; each async context allocated five workers. The following section
records the later shared-pool recheck on the same host.

| Async contexts | Context construction median | Worker threads | Process threads | RSS | PSS |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 0.382 ms | 5 | 6 | 4,176 KiB | 2,114 KiB |
| 4 | 0.949 ms | 20 | 21 | 4,400 KiB | 2,338 KiB |
| 16 | 4.800 ms | 80 | 81 | 5,412 KiB | 3,350 KiB |

Command-capable configuration reload (25 samples):

| Contexts | p50 | p95 | p99 |
| ---: | ---: | ---: | ---: |
| 1 | 0.255 ms | 0.739 ms | 0.772 ms |
| 4 | 1.039 ms | 1.198 ms | 1.227 ms |
| 16 | 4.290 ms | 4.740 ms | 4.940 ms |

Per-key processing p50/p95/p99 was 3.841/5.308/6.076 µs with no async
contexts and 3.841/4.260/4.749 µs while 16 async contexts were live. This
single rerun is consistent with the previous latency profile, but confirms the
resource concern: 16 IBus contexts create 80 worker threads waiting on their
bounded queues.
This historical profile is synthetic and does not measure service-wide
contention or IBus client delivery.

### Shared-pool recheck: 2026-11-11

After implementing a process-wide pool, re-ran the same profile on the same
host and toolchain. All asynchronous IBus contexts now share four command
workers and one hotkey worker. Text-only contexts still create none.

| Async contexts | Context construction median | Shared worker threads | Process threads | RSS | PSS |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 0.429 ms | 5 | 6 | 4,160 KiB | 2,097 KiB |
| 4 | 0.505 ms | 5 | 6 | 4,188 KiB | 2,125 KiB |
| 16 | 0.831 ms | 5 | 6 | 4,336 KiB | 2,273 KiB |

Configuration reload across all contexts (25 samples):

| Contexts | p50 | p95 | p99 |
| ---: | ---: | ---: | ---: |
| 1 | 0.049 ms | 0.079 ms | 0.110 ms |
| 4 | 0.118 ms | 0.277 ms | 0.301 ms |
| 16 | 0.472 ms | 0.760 ms | 0.768 ms |

Per-key processing p50/p95/p99 was 3.911/5.308/6.216 µs without async
contexts and 5.169/5.727/6.705 µs with 16 async contexts. After the last
async context is dropped, the pool retires and process threads return to the
one-thread baseline.

Concurrent command load queued 16 `/usr/bin/sleep 0.02` jobs per context and
recorded content-free completion latencies at a 1 ms reactor polling cadence.
The observed p50/p95/p99 were 109/148/148 ms (1 context), 332/590/591 ms (4),
and 1,222/2,261/2,369 ms (16). First completion ranged from 35.8 ms (1) to
35.7–39.2 ms (4) and 36.0–149.3 ms (16); last completion ranged from 148.2 ms,
589.6–590.7 ms, and 2.258–2.370 s, respectively. The 16-context results show
FIFO progress across contexts but also queueing delay for later contexts in
the burst. This is one local sample, not a fairness guarantee or production
load target. It does not measure IBus delivery or target-application latency.
A separate regression verifies that a full completion channel in one context
does not prevent another context from completing a short command. Longer-running
mixed workloads and command/hotkey isolation remain stress cases.

### Evdev capture/poll comparison: 2026-11-01

On the KDE Wayland host used for this run, Criterion measured the optimized
capture/translation path at 9.756 µs (95% interval 9.559–10.125 µs) and the
benchmark-only copy of the previous allocating path at 9.795 µs (9.744–9.849
µs), using 20 samples and a 5 s measurement. The intervals overlap; this change
does not show a detectable latency improvement. Its benefit is reusing the
descriptor, ready-index, and lost-index allocations on steady-state polls.

The same session's existing daemon was observed making 410 KWin layout method
calls in 5 s (82/s); a second 7 s capture observed 616 calls from that daemon
(88/s). During a separate 5.21 s run of the updated isolated provider, D-Bus
monitoring attributed 10 calls to its unique sender (1.92/s), a 97.7% reduction
against the 82/s sample. The old daemon stayed active during the new-provider
sample, so sender identity was used to separate their traffic.

This run did not switch the user's active layout, so compositor signal-to-XKB
refresh latency was not measured. The event path refreshes immediately on
`layoutChanged`; the one-second fallback bounds recovery when signals are
missed. `pidstat` sampled 3–5% CPU for the existing full daemon (4.17% mean)
and 0–1.98% for the isolated-provider test process (about 1.0% mean). Those
are not comparable workloads: the first is the full daemon, while the second
is a test harness. No production CPU reduction claim is made from them.

## Current-source KWin smoke report (2026-10-27)

The [preserved `doctor --certify` report](evidence/doctor-certify-dfec5c525.json)
was generated by commit `dfec5c52555a` in a private headless KWin 6.6.6
session. Twelve output/focus checks passed; keyboard capture, Unicode output,
and suspend/resume were not tested. The result is partial compatibility
evidence, not production certification. Input came from the stdin harness,
and the latency values exclude capture and client paint time.

With the production 12 ms libei keysym pacing, 20 injector transactions per
size bucket measured:

| Replacement size | p50 | p95 | p99 |
| --- | ---: | ---: | ---: |
| Small | 8.512 ms | 8.570 ms | 8.584 ms |
| Medium | 521.704 ms | 524.514 ms | 525.020 ms |
| Large | 2,093.778 ms | 2,099.291 ms | 2,099.619 ms |

The follow-up [2026-10-28 report](evidence/doctor-certify-1262b961d6f8.json)
tested clean commit `1262b961d6f8` in a private KWin 6.6.6 session. Eleven
insertion/focus/lifecycle checks passed with matching build identity. The
keysym fallback measured p50/p95/p99 of 12.553/12.680/12.952 ms for small,
781.925/784.181/784.190 ms for medium, and 3,137.501/3,142.713/3,143.523 ms
for large replacements. Capture used stdin simulation; the run did not test
physical keyboard capture, Unicode insertion, suspend/resume, or overlapping
triggers. It remains partial compatibility evidence.

## libei keysym fallback pacing: exploratory KWin 6.6.6 run (2026-10-27)

The private headless KWin 6.6.6 output harness measured the production
`ei_keyboard` fallback at its 12 ms default and experimental compile-time
intervals of 8, 6, 4, and 2 ms. Each interval ran the same output/focus/reload/
restart scenarios and timed 20 injector transactions in each of the small,
medium, and large size buckets. All 11 executable correctness checks passed
with no observed text loss at each interval. Keyboard capture, Unicode insertion,
and suspend/resume were not tested.

Measured injector p95 latency:

| Inter-key interval | Small | Medium | Large |
| ---: | ---: | ---: | ---: |
| 12 ms (default) | 12.555 ms | 781.033 ms | 3,132.945 ms |
| 8 ms | 8.586 ms | 522.425 ms | 2,098.751 ms |
| 6 ms | 6.581 ms | 395.760 ms | 1,583.192 ms |
| 4 ms | 4.545 ms | 264.345 ms | 1,064.951 ms |
| 2 ms | 2.498 ms | 136.870 ms | 546.543 ms |

The 12 ms row comes from the clean source smoke report. Experimental intervals
were tested in a separate worktree with only the pacing constant changed; the
harness therefore marked their build identity unverified. The measurements
exclude physical capture and client paint latency, and each interval was run
once. This is exploratory evidence for one private KWin version, not a safe
timing recommendation, compositor certification, or reliability guarantee.
The production default remains 12 ms until repeated real-session testing
establishes a supported compositor-specific value.

### Previous amplified construction baseline: 2026-10-04 (one alias)

Same machine and toolchain. The workload builds an `ExpansionEngine` from a
pre-parsed, pre-cloned configuration containing aliases, case propagation,
and decomposable Unicode triggers. At 1,000 snippets it used eight aliases
per snippet; at 5,000 and 10,000 it used one alias per snippet. This is a
historical, less-amplified workload; the current benchmark uses two aliases
at 5,000 and 10,000 snippets. This run used a 2 s warmup and 5 s measurement
with 20 samples:

| Snippets | Estimate | 95% interval |
| ---: | ---: | ---: |
| 1,000 | 38.706 ms | 38.199–39.192 ms |
| 5,000 | 57.176 ms | 56.914–57.472 ms |
| 10,000 | 122.88 ms | 122.36–123.47 ms |

The timed operation is engine construction; TOML parsing and config cloning
are outside the measurement. The full benchmark process peaked at 125,304 KiB
RSS under GNU `time -v`. This includes the benchmark harness and prepared
configuration, so it is process-level evidence rather than isolated matcher
memory. Reproduce the RSS observation by building the benchmark, then running
its executable directly with Criterion's `--bench` flag under `/usr/bin/time
-v`; do not time `cargo bench` if you want to exclude compiler memory.

### Current amplified construction baseline: 2026-10-05 (two aliases)

Same machine and toolchain. The current 10,000-snippet workload has two aliases
per snippet, case propagation enabled, and a decomposable Unicode trigger.
The measured operation excludes TOML parsing and configuration cloning. With
a 1 s warmup and 2 s measurement over 10 samples, matcher construction was
160.66 ms (95% interval 159.24–162.11 ms); `/usr/bin/time -v` reported
114,644 KiB maximum process RSS. This is not directly comparable to the
one-alias 2026-10-04 measurement because the workload is more amplified.

Reproduce the current 10,000-snippet measurement and process RSS with:

```sh
cargo bench --locked -p wayexpand-core --bench matcher --no-run
bench_binary=$(find target/release/deps -maxdepth 1 -type f -perm -111 \
  -name 'matcher-*' -printf '%T@ %p\n' | sort -nr | head -n1 | cut -d' ' -f2-)
/usr/bin/time -v "$bench_binary" --bench matcher_construction_amplified/10000 \
  --sample-size 10 --warm-up-time 1 --measurement-time 2
```

### Recheck: 2026-10-05, commit `1bd5ea9`

On the same host and toolchain, rerunning the 10,000-snippet case produced a
162.72 ms estimate (95% interval 160.64–165.09 ms), with a direct-process
maximum RSS of 135,336 KiB. A controlled run of the same benchmark from
`fe65d4b` in a separate worktree and target directory measured 163.31 ms
(160.92–166.14 ms) and 131,048 KiB RSS. Timing is statistically similar; the
current peak RSS is about 3.3% higher. Earlier rechecks on the current binary
reported 132,592 and 133,636 KiB, while the previous single baseline reported
114,644 KiB. This spread indicates the older RSS figure was not representative;
the controlled comparison does not show a large memory regression. Treat these
as process-level observations, not a memory guarantee. The runs used Linux
7.0.0-34-generic and Rust 1.96.0 on the same host.

### Arena matcher: 2026-10-05

The matcher's two tries changed from a `HashMap<char, Node>` per node to
flat arenas with character-sorted edge runs. Same host, Linux
7.0.0-38-generic, Rust 1.96.0. Criterion compared the change against a
baseline saved from the previous commit in the same session (`cargo bench
... -- --save-baseline before`, then `-- --baseline before`); absolute
timings on this host vary between sessions, so only the relative change is
meaningful:

| Benchmark | Before | After | Change |
| --- | ---: | ---: | ---: |
| `matcher_latency/10000` | 8.94 µs | 8.12 µs | −9.1% |
| `matcher_construction_amplified/1000` | 56.5 ms | 39.4 ms | −30.3% |
| `matcher_construction_amplified/5000` | 114.9 ms | 69.7 ms | −39.3% |
| `matcher_construction_amplified/10000` | 224.9 ms | 152.6 ms | −32.2% |

Isolated matcher heap, counted by a global allocator around `Matcher::try_new`
only (10,000 snippets; "amplified" adds two aliases, case propagation, and a
decomposable trigger; "unicode" uses CJK, Cyrillic, and accented Latin
triggers with the same amplification):

| Workload | Effective triggers | Heap before | Heap after | Build peak after |
| --- | ---: | ---: | ---: | ---: |
| plain | 10,000 | 28.4 MiB | 1.6 MiB | 8.9 MiB |
| amplified | 80,000 | 77.8 MiB | 3.8 MiB | 26.3 MiB |
| unicode | 90,000 | 101.7 MiB | 5.2 MiB | 37.1 MiB |

The build peak is the temporary insertion structure, released before
`Matcher::try_new` returns. Reproduce the heap figures with:

```sh
cargo run --locked --release -p wayexpand-core --example matcher_memory
```

### High-fanout trie construction: 2026-11-01

The builder was additionally tested with 10,000 snippets (the configured
per-configuration maximum), each sharing a leading `:` and branching on a
distinct Unicode scalar. This exercises a single high-fanout node in both the
forward and reverse tries. The measured operation is engine construction;
configuration parsing and cloning are outside the timed section. On the same
host, the sorted-`Vec` builder measured 44.80 ms (95% interval 44.72–44.86 ms).
After changing the temporary builder to hash edges and sort once while
freezing, it measured 33.59 ms (31.75–36.47 ms), about 25% faster. This is one
host and one workload, so it demonstrates the adversarial case rather than a
general construction speedup. The frozen matcher still stores contiguous,
sorted edge runs and uses binary search at runtime.

Reproduce with:

```sh
cargo bench --locked -p wayexpand-core --bench matcher --no-run
bench_binary=$(find target/release/deps -maxdepth 1 -type f -perm -111 \
  -name 'matcher-*' -printf '%T@ %p\n' | sort -nr | head -n1 | cut -d' ' -f2-)
"$bench_binary" --bench matcher_construction_amplified/high_fanout_10000 \
  --sample-size 10 --warm-up-time 1 --measurement-time 2
```

## Configuration editing

The GUI keeps in-progress edits in a small draft. On explicit save it clones
the whole configuration and validates the candidate before writing. The
`config_edit` benchmark measures those two costs separately at library sizes
up to the documented 10,000-snippet maximum:

```sh
cargo bench --locked -p wayexpand-core --bench config_edit
```

### Baseline: 2026-10-03

Same machine and toolchain as the matcher baseline above. Each snippet has a
trigger, a one-sentence replacement, a description, and two tags.

| Snippets | Clone | Validate |
| ---: | ---: | ---: |
| 100 | 18.2 µs | 25.9 µs |
| 1,000 | 208.7 µs | 306.1 µs |
| 10,000 | 2.14 ms | 3.32 ms |

At the maximum library size the standalone clone and validation together cost
about 5.5 ms. Draft keystrokes edit only a small `Draft`; they do not clone or
validate the library. The duplicate-trigger hint did scan the library on every
editor frame, so it now queries a prebuilt exact trigger/alias index. Complete
library validation remains required immediately before any save, but runs on
the background save worker instead of the UI thread.

The GUI-specific benchmark measures the per-frame trigger-conflict lookup,
the draft-edit plus live-preview computation, and the complete save path
(config clone, edit, full validation, TOML serialization/comment merge, and
revision-checked atomic write):

```sh
cargo bench --locked -p wayexpand-gui --bench gui_edit
```

### Reference run: 2026-10-30

Measured on an AMD Ryzen 7 7735U, Linux 7.0.0-38-generic, rustc 1.96.0,
using Criterion with 10 samples, a 1 s warmup, and a 2 s target measurement
time. Full-save cases exceeded the target time per sample, so Criterion
extended those measurements. This short run is directional, not release SLO
evidence.

| Snippets | Trigger-conflict lookup | Draft edit + preview | Full validated save pipeline |
| ---: | ---: | ---: | ---: |
| 100 | 27.8 ns | 14.7 µs | 3.19 ms |
| 1,000 | 28.3 ns | 15.0 µs | 30.3 ms |
| 5,000 | 28.1 ns | 15.1 µs | 175.9 ms |
| 10,000 | 27.8 ns | 15.0 µs | 375.4 ms |

Trigger-conflict lookup and preview stayed effectively flat with library size
in this run. Full save grows substantially, reaching about 375 ms at the
maximum size. The application performs validation, serialization, merge, and
persistence on its bounded background runtime worker, so this is save
completion latency rather than a measured UI-thread stall. Recheck on
supported release hardware with longer sampling before setting a save SLO.

## Configuration reload and engine build

The `config_reload` group in `config_edit` measures one secure validated file
read, a validated read followed by a secure exact-source revision check, and
file load plus `ExpansionEngine` construction. It covers 100, 1,000, 5,000,
and 10,000 snippets. The revision-check case models concurrent-edit
protection without parsing the same TOML twice. These core workloads exclude
snapshot publication, daemon filesystem watcher delivery, administrator
policy loading, and standard organization and pack layer discovery; those
need a private desktop/fleet fixture to measure without changing host
configuration.

Run it with:

```sh
cargo bench --locked -p wayexpand-core --bench config_edit \
  -- config_reload
```

Criterion stores reload results alongside the existing clone/validation and
matcher measurements in `target/criterion`. Compare them on the same host and
toolchain; these are local file-system and core construction benchmarks, not
an end-to-end daemon reload latency guarantee.

## Template rendering

The `template_render` benchmark covers built-in variable substitution (both
from source and from a template compiled once, which is what the engine does
per expansion since validation compiles every replacement),
eight-level static snippet inclusion (the supported include-depth limit),
rendering a 1 MiB output (the current output limit), and a 512-byte preview of
that same input. It is a core renderer benchmark; clipboard access, GUI work,
forms, and backend insertion are excluded.

```sh
cargo bench --locked -p wayexpand-core --bench template_render
```

Record the Criterion estimates with the CPU and Rust toolchain. The full
render and bounded-preview cases intentionally measure different output sizes;
the preview processes the same 1 MiB input but stops after producing 512
bytes.

### Baseline: 2026-10-28

AMD Ryzen 7 7735U, Linux 7.0.0-38-generic, `rustc 1.96.0`, Criterion 0.8.2.
The ordinary cases used 30 samples; near-limit cases used 10 samples. Values
are Criterion estimates and 95% confidence intervals:

| Workload | Estimate | 95% interval |
| --- | ---: | ---: |
| Built-in substitutions and local date/time | 5.243 µs | 4.871–5.715 µs |
| Eight-level static include | 521 ns | 495–559 ns |
| Full 1 MiB render | 1.035 ms | 1.034–1.037 ms |
| 512-byte preview from 1 MiB input | 316.88 µs | 313.48–319.76 µs |

On 2026-10-28, on the same host, an interleaved A/B run measured the
precompiled built-ins case at 3.75–3.91 µs against 4.22–4.27 µs for the
previous per-expansion render from source. The 1 MiB full render is dominated
by allocator page faults and varied between 0.78 and 1.49 ms on unchanged code
in the same session, so compare it only across interleaved runs.

This is a single-host baseline, not a p95/p99 event-latency measurement or a
release target. In particular, the preview still scans the large source up to
its first output limit; its result allocation is bounded, but its runtime is
not constant in the preview byte budget alone.

### Recheck: 2026-10-30

On the same host and toolchain, using 10 samples, 1 s warmup, and 2 s
measurement, estimates were 8.16 µs for built-ins rendered from source,
3.82 µs for the precompiled built-in path, 465 ns for eight-level includes,
953 µs for a full 1 MiB render, and 305 µs for the bounded 512-byte preview.
The precompiled estimate is consistent with the 2026-10-28 interleaved
3.75–3.91 µs run. The source-render estimate was substantially higher than
the earlier interleaved 4.22–4.27 µs result; this path recompiles the template
and is not the engine's steady-state path. Repeat an interleaved run before
attributing that difference to a code regression. These short measurements
include visible outliers and are directional only.

An exploratory before/after run on the AMD Ryzen 7 7735U / Rust 1.96.0 host
measured the 10,000-snippet stable check at 348.30 ms (95% interval
271.37–436.14 ms) when both reads parsed and validated TOML, and 93.89 ms
(88.07–100.65 ms) when the second secure read compared source bytes without
parsing again. The central estimate is 73% lower. This was measured while the
shared 16-thread host was heavily loaded, so the figures are evidence that the
second parse was costly, not a release performance baseline. Re-run on an idle
host before making a latency claim.

### GUI measurements: 2026-10-24

Captured on the same AMD Ryzen 7 7735U / Rust 1.96.0 host. The trigger lookup
is size-independent; short Criterion runs varied between roughly 28 and 55 ns
per lookup across sizes, with the spread dominated by host/sample noise. The
full save pipeline is asynchronous in the application, so its duration is
reported separately from typing responsiveness:

| Snippets | Trigger-conflict lookup | Full save pipeline |
| ---: | ---: | ---: |
| 100 | 28–55 ns | 3.17 ms |
| 1,000 | 29–32 ns | 28.81 ms |
| 5,000 | 28 ns | 169.10 ms |
| 10,000 | 28 ns | 354.60 ms |

These save times include the actual private atomic file replacement but
exclude setup-time loading of the starting revision and TOML document. The
measurements show that large saves take hundreds of milliseconds, but no
whole-library scan runs on each keystroke or GUI frame; save progress remains
asynchronous and the full correctness gate is preserved.

### GUI full-save follow-up: 2026-10-28

Re-ran only `gui_full_save` on the same AMD Ryzen 7 7735U / Rust 1.96.0 host
with 10 samples, a 0.5 s warmup, and a 1 s measurement window. Criterion's
central estimates were:

| Snippets | Full save pipeline |
| ---: | ---: |
| 100 | 3.064 ms |
| 1,000 | 29.844 ms |
| 5,000 | 166.86 ms |
| 10,000 | 358.97 ms |

Compared with the 2026-10-24 estimates, Criterion found the 1,000-snippet
case about 3.6% slower and statistically significant in this short run. The
100-snippet case improved; 5,000 and 10,000 showed no significant change.
This is a follow-up measurement, not evidence of a broad save regression. The
short run and shared-host noise make the isolated 1,000-snippet result worth
monitoring rather than treating it as a release-level performance change.

### Typing preview measurements: 2026-10-25

The `gui_typing_preview_edit` case models one replacement-field character edit
followed by the same draft-to-preview computation the GUI runs on repaint. It
prebuilds the shared snippet library outside the timed loop, so it measures
editing and preview work rather than reloading the library. This excludes egui
layout/painting, window-system event delivery, and physical keyboard latency;
it is a preview-computation measure, not an end-to-end keystroke SLO. Run only
these cases with:

```sh
cargo bench --locked -p wayexpand-gui --bench gui_edit -- \
  gui_typing_preview_edit --sample-size 10 --warm-up-time 1 --measurement-time 2
```

On the same AMD Ryzen 7 7735U / Rust 1.96.0 host, Criterion measured:

| Snippets | Estimate (95% interval) |
| ---: | ---: |
| 100 | 13.073 µs (13.015–13.113 µs) |
| 1,000 | 13.309 µs (13.163–13.412 µs) |
| 5,000 | 13.054 µs (13.002–13.145 µs) |
| 10,000 | 13.093 µs (13.061–13.155 µs) |

The preview computation stayed approximately constant with library size,
consistent with the GUI reusing its prebuilt snippet library and constructing
a one-expansion preview engine. Full saves remain size-dependent and
asynchronous as shown above.

### ASCII normalization fast path: 2026-10-25

`ExpansionEngine` tracks the number of non-ASCII scalars in its bounded input
buffer. When that count is zero, the buffer is necessarily NFC, so matching
skips the Unicode normalization quick-check scan. Non-ASCII input still uses
the existing Unicode-aware quick check and grapheme-normalization path. The
counter is updated as characters are appended, evicted, deleted, restored, or
cleared.

Before and after measurements used Criterion with 10 samples, a 1 s warmup,
and a 2 s measurement on the AMD Ryzen 7 7735U / Rust 1.96.0 host:

| Benchmark | Before | After |
| --- | ---: | ---: |
| 4,096-character ASCII buffer, type and backspace | 6.358 µs | 65.690 ns |
| Short trigger, 100 snippets | 8.096 µs | 7.148 µs |
| Short trigger, 1,000 snippets | 8.035 µs | 4.587 µs |
| Short trigger, 10,000 snippets | 4.911 µs | 4.751 µs |

Criterion reported statistically significant improvements for these cases
with this run's sample settings. A 4,096-character decomposed-accent buffer
measured 69.429 µs after the change; this remains on the Unicode normalization
path and is not a paired before/after comparison. These microbenchmarks are
host-specific and do not measure end-to-end keyboard-to-client latency.

## Current headless KWin injector measurements: 2026-10-29

The [preserved `doctor --certify` report](evidence/doctor-certify-6ef29b72b7.json)
records 20 verified libei keysym-fallback transactions in each size bucket on
private headless KWin 6.6.6. The report tested commit `6ef29b72b7ea`; all
measured values are injector-only:

| Replacement size | p50 | p95 | p99 |
| --- | ---: | ---: | ---: |
| Small | 12.423 ms | 14.598 ms | 18.158 ms |
| Medium | 779.206 ms | 806.913 ms | 812.945 ms |
| Large | 3,130.304 ms | 3,273.456 ms | 3,307.155 ms |

These measurements time the injector transaction only. Capture was simulated
through stdin, and the values exclude client paint latency. They are not an
end-to-end SLO or production certification.

## Current-source headless KWin injector measurements: 2026-10-30

The [preserved report](evidence/doctor-certify-6ef75d59633a.json) records 20
verified libei keysym-fallback transactions per size on private headless KWin
6.6.6, tested against clean commit `6ef75d59633a`:

| Replacement size | p50 | p95 | p99 |
| --- | ---: | ---: | ---: |
| Small | 12.521 ms | 12.616 ms | 12.655 ms |
| Medium | 777.127 ms | 778.394 ms | 778.806 ms |
| Large | 3,119.823 ms | 3,125.136 ms | 3,125.546 ms |

Capture was simulated through stdin. These timings cover injector transactions,
not physical capture or client paint, and do not satisfy an end-to-end latency
target or compositor certification.

The isolated `output-latency` scenario was rerun on clean source commit
`0a77cbb887d4`. Twenty transactions per bucket all produced the expected
client text (6,440 inserted characters; the sink's serialized text also
contains its terminating newline):

| Replacement size | p50 | p95 | p99 |
| --- | ---: | ---: | ---: |
| Small (1 character) | 12.817 ms | 12.997 ms | 13.019 ms |
| Medium (64 characters) | 780.354 ms | 782.969 ms | 782.999 ms |
| Large (257 characters) | 3,135.929 ms | 3,142.759 ms | 3,142.831 ms |

This scenario ran under private, headless KWin 6.6.6 with stdin-simulated
capture and the production 12 ms keysym pacing. It verifies final sink text for
this workload, but excludes physical capture, client paint latency, other
applications, and input arriving during the transaction. It is not desktop
certification or evidence to lower the default pacing interval.

## Reused Unicode normalization scratch: 2026-10-30

The non-NFC suffix matcher now retains its raw text, normalized scalar, and
source-offset buffers on `ExpansionEngine`, preserving grapheme-aware mapping
from a normalized match back to the exact raw trigger range. The targeted
Criterion case was `unicode_worst_case_keystroke/near_miss_trigger/zalgo`,
run with 15 samples, 1 s warmup, and 2 s measurement on the same AMD Ryzen 7
7735U / Linux 7.0.0-38-generic / Rust 1.96.0 host:

| State | Estimate | Criterion interval |
| --- | ---: | ---: |
| Before scratch reuse | 4.180 µs | 4.164–4.200 µs |
| After scratch reuse | 3.895 µs | 3.892–3.900 µs |

Criterion reported a 7.35% improvement for this targeted workload. This is a
single host-specific microbenchmark with a short sample run; it does not
establish a desktop-visible or general Unicode latency improvement. The
implementation also adds mutable scratch state to matching, so correctness is
covered by a regression that verifies decomposed-to-composed matching, raw
trigger offsets, and retained buffer capacity across repeated input.

## Current-source full-buffer Unicode remeasurement: 2026-11-29

I reran the long-buffer and adversarial Unicode cases on the AMD Ryzen 7
7735U / Linux 7.0.0-44-generic / Rust 1.96.0 host, using Criterion with 10
samples, a 1 s warmup, and a 2 s measurement. These figures are fresh local
measurements, not end-to-end typing latency or a stable cross-machine target.

| Maximum-buffer case | Type/backspace | Near-miss trigger |
| --- | ---: | ---: |
| ASCII prose (4,096 chars) | 4.73 µs | — |
| Decomposed accents (NFD, 4,096 chars) | 60.05 µs | — |
| Combining cluster spans the buffer | 66.64 µs (backspace) | — |
| Single combining cluster | 3.79 µs | 5.94 µs |
| Zalgo marks | 3.83 µs | 5.88 µs |
| ZWJ emoji | 3.78 µs | 5.89 µs |
| Regional indicators | 3.81 µs | 5.82 µs |
| Hangul jamo | 3.79 µs | 5.77 µs |

The decomposed-accent case is the only ordinary-looking workload near 60 µs,
but it deliberately fills the 4,096-character configured maximum. The default
buffer is 128 characters. The other adversarial grapheme cases stayed below
7 µs for the measured operations. This run does not show enough desktop-visible
benefit to justify changing grapheme-boundary handling; retain the current
exact fallback and compare these paths with physical-key-to-visible-text
measurements before considering incremental normalized suffix state.

## Current-source Quick Picker scorer remeasurement: 2026-11-29

I reran the Quick Picker scoring benchmark on the same host with 10 samples, a
1 s warmup, and a 2 s measurement. The fixture and scorer-only scope are the
same as the 2026-11-28 run above. Estimates were:

| Entries | Full scan | Extended query candidates |
| ---: | ---: | ---: |
| 100 | 16.93 µs | 17.16 µs |
| 1,000 | 174.68 µs | 41.68 µs |
| 5,000 | 959.44 µs | 272.12 µs |
| 10,000 | 1.941 ms | 583.27 µs |

These short samples include several high outliers, so treat them as a
directional repeat rather than a replacement for the longer run above. The
10,000-entry scorer remains around 2 ms for a full changed query and below
0.6 ms after query extension. This does not measure GUI event-to-render p95;
it gives no reason to add a debounce or search database without slower
reference-desktop measurements.
