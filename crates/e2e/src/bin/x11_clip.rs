//! Own the X11 `CLIPBOARD` selection in the private X11 end-to-end harness.
//!
//! `wx-e2e-x11-clip serve <text> <seconds> [options]` owns the clipboard with
//! `<text>` until the time runs out or another client takes it. `<text>` may
//! be `@repeat:<char>:<count>` for a long payload or `@hex:<bytes>` for raw
//! bytes (such as invalid UTF-8). Options make the owner fail the way real
//! ones can:
//!
//! - `--incr <chunk-bytes>`: answer with the ICCCM `INCR` protocol.
//! - `--refuse`: refuse the conversion.
//! - `--silent`: never answer.
//! - `--stall-after <chunks>`: stop sending `INCR` chunks after that many.
//! - `--exit-after <chunks>`: disconnect after that many `INCR` chunks.
//!
//! Never run it in a real desktop session.

use std::time::{Duration, Instant};

use wayexpand_backend_x11::TestClipboardOwner;

const USAGE: &str = "usage: wx-e2e-x11-clip serve <text|@repeat:<char>:<count>|@hex:<bytes>> <seconds> [--incr <chunk-bytes>] [--refuse] [--silent] [--stall-after <chunks>] [--exit-after <chunks>]";

fn usage() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2)
}

fn payload(text: &str) -> Vec<u8> {
    if let Some(spec) = text.strip_prefix("@repeat:") {
        let (character, count) = spec.split_once(':').unwrap_or_else(|| usage());
        return character
            .repeat(count.parse().unwrap_or_else(|_| usage()))
            .into_bytes();
    }
    if let Some(hex) = text.strip_prefix("@hex:") {
        if hex.len() % 2 != 0 {
            usage();
        }
        return (0..hex.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap_or_else(|_| usage()))
            .collect();
    }
    text.as_bytes().to_vec()
}

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [mode, text, seconds, options @ ..] = arguments.as_slice() else {
        usage();
    };
    if mode != "serve" {
        usage();
    }
    let seconds: u64 = seconds.parse().unwrap_or_else(|_| usage());
    let mut owner = TestClipboardOwner::default();
    let mut options = options.iter();
    let number = |value: Option<&String>| -> usize {
        value
            .and_then(|value| value.parse().ok())
            .unwrap_or_else(|| usage())
    };
    while let Some(option) = options.next() {
        match option.as_str() {
            "--incr" => owner.incr_chunk = Some(number(options.next())),
            "--refuse" => owner.refuse = true,
            "--silent" => owner.silent = true,
            "--stall-after" => owner.stall_after_chunks = Some(number(options.next())),
            "--exit-after" => owner.exit_after_chunks = Some(number(options.next())),
            _ => usage(),
        }
    }
    let deadline = Instant::now() + Duration::from_secs(seconds);
    if let Err(error) =
        wayexpand_backend_x11::serve_clipboard_for_tests(&payload(text), deadline, &owner)
    {
        eprintln!("wx-e2e-x11-clip: {error}");
        std::process::exit(1);
    }
}
