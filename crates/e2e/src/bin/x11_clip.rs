//! Own the X11 `CLIPBOARD` selection in the private X11 end-to-end harness.
//!
//! `wx-e2e-x11-clip serve <text> <seconds> [--incr <chunk-bytes>]` owns the
//! clipboard with `<text>` until the time runs out or another client takes
//! it. `<text>` may be `@repeat:<char>:<count>` for a long payload.
//! Never run it in a real desktop session.

use std::time::{Duration, Instant};

const USAGE: &str =
    "usage: wx-e2e-x11-clip serve <text|@repeat:<char>:<count>> <seconds> [--incr <chunk-bytes>]";

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let (text, seconds, incr) = match arguments.as_slice() {
        [mode, text, seconds] if mode == "serve" => (text, seconds, None),
        [mode, text, seconds, flag, chunk] if mode == "serve" && flag == "--incr" => {
            (text, seconds, Some(chunk))
        }
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    };
    let text = match text.strip_prefix("@repeat:") {
        Some(spec) => {
            let (character, count) = spec.split_once(':').unwrap_or_else(|| {
                eprintln!("{USAGE}");
                std::process::exit(2)
            });
            character.repeat(count.parse().unwrap_or(0))
        }
        None => text.clone(),
    };
    let seconds: u64 = seconds.parse().unwrap_or(0);
    let incr = incr.map(|chunk| chunk.parse().unwrap_or(4096));
    let deadline = Instant::now() + Duration::from_secs(seconds);
    if let Err(error) = wayexpand_backend_x11::serve_clipboard_for_tests(&text, deadline, incr) {
        eprintln!("wx-e2e-x11-clip: {error}");
        std::process::exit(1);
    }
}
