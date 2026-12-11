//! `wayexpand recovery`: copy or discard a snippet (or the erased trigger)
//! the daemon kept after refusing it or after output stopped part-way.
//!
//! The texts live only in the running daemon's memory. This command never
//! prints them: a copy goes to the clipboard, for the user to paste.

use super::Args;
use crate::errors::{classified_error, CliErrorKind};
use crate::*;

const USAGE: &str = "usage: wayexpand recovery status [--json] | copy-snippet [--id N] [--instance TOKEN] [--json] | copy-trigger [--id N] [--instance TOKEN] [--json] | discard (--id N | --all) [--instance TOKEN] [--json]";

/// Why a request that named a daemon run was refused.
const STALE_INSTANCE: &str = "the daemon restarted since that item list was read (its --instance no longer matches), so nothing was changed; run `wayexpand recovery status` again and use the new IDs and instance";

pub(crate) fn recovery_command(mut args: Args) -> Result<()> {
    let action = args.next().ok_or_else(|| usage_error(USAGE))?;
    let options = parse_options(args.collect())?;
    let request = match (action.as_str(), options.id, options.all) {
        ("status", None, false) if options.instance.is_none() => "recovery-status".to_owned(),
        ("copy-snippet", id, false) => copy_request("snippet", id),
        ("copy-trigger", id, false) => copy_request("trigger", id),
        ("discard", Some(id), false) => format!("recovery-discard {id}"),
        ("discard", None, true) => "recovery-discard".to_owned(),
        _ => usage_bail!("{USAGE}"),
    };
    if options.id.is_some() && options.instance.is_none() {
        // Still accepted, for existing scripts; a later major release may
        // require it.
        eprintln!(
            "warning: --id without --instance acts on whichever item has that ID now; IDs start again at 1 when the daemon restarts. Pass the `instance` from `wayexpand recovery status --json`."
        );
    }
    // Fences the request to the daemon run the IDs came from: IDs start
    // again at 1 after a restart.
    let request = match &options.instance {
        Some(instance) => format!("{request} instance={instance}"),
        None => request,
    };
    let response = wayexpand_core::DaemonClient::from_environment()
        .and_then(|client| client.request(&request))
        .map_err(|error| daemon_error(format!("the WayExpand daemon is not reachable: {error}")))?;
    let value: serde_json::Value = serde_json::from_str(response.trim()).map_err(|_| {
        daemon_error(
            "the running daemon does not support `wayexpand recovery`; restart it after upgrading",
        )
    })?;
    if value["error"] == "stale-instance" {
        if options.json {
            println!("{value}");
        }
        return Err(classified_error(CliErrorKind::Operational, STALE_INSTANCE));
    }
    if value.get("error").is_some() {
        return Err(daemon_error(
            "the running daemon rejected the recovery request; restart it after upgrading",
        ));
    }
    if options.json {
        println!("{value}");
    } else {
        print_human(action.as_str(), &value);
    }
    outcome(&value)
}

struct Options {
    id: Option<u64>,
    all: bool,
    json: bool,
    instance: Option<String>,
}

fn parse_options(args: Vec<String>) -> Result<Options> {
    let mut options = Options {
        id: None,
        all: false,
        json: false,
        instance: None,
    };
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--json" => options.json = true,
            "--all" => options.all = true,
            "--id" => {
                let id = args
                    .next()
                    .and_then(|value| value.parse::<u64>().ok())
                    .filter(|id| *id > 0)
                    .ok_or_else(|| usage_error(USAGE))?;
                options.id = Some(id);
            }
            "--instance" => {
                // The token `recovery status --json` reports as `instance`.
                let instance = args
                    .next()
                    .filter(|value| {
                        (1..=64).contains(&value.len())
                            && value.bytes().all(|byte| byte.is_ascii_alphanumeric())
                    })
                    .ok_or_else(|| usage_error(USAGE))?;
                options.instance = Some(instance);
            }
            _ => usage_bail!("{USAGE}"),
        }
    }
    if options.all && options.id.is_some() {
        usage_bail!("{USAGE}");
    }
    Ok(options)
}

fn copy_request(part: &str, id: Option<u64>) -> String {
    match id {
        Some(id) => format!("recovery-copy {part} {id}"),
        None => format!("recovery-copy {part}"),
    }
}

/// Copies that did not complete are failures for scripts; status and
/// discard always succeed once the daemon answered.
fn outcome(value: &serde_json::Value) -> Result<()> {
    match value["result"].as_str() {
        None | Some("copied") => Ok(()),
        Some("pending") => Err(classified_error(
            CliErrorKind::Operational,
            "the clipboard has not confirmed the copy yet; the daemon keeps waiting and removes the text once it confirms, or marks the copy failed (see `wayexpand recovery status`)",
        )),
        Some("unsupported") => Err(classified_error(
            CliErrorKind::Operational,
            format!(
                "this desktop does not let WayExpand put text on the clipboard ({}); GNOME's Mutter, for example, does not offer ext-data-control-v1. Snippet recovery is not available here",
                value["reason"].as_str().unwrap_or("unknown reason")
            ),
        )),
        Some("unavailable") => Err(classified_error(
            CliErrorKind::Operational,
            match value["error"].as_str() {
                Some("part-unavailable") => "that text is not available (a trigger is kept only when output stopped after erasing it, and a copied text is removed)",
                _ => "nothing to recover; run `wayexpand recovery status`",
            },
        )),
        Some(_) => Err(classified_error(
            CliErrorKind::Operational,
            format!(
                "copy failed: {}; the text is kept, so you can try again",
                value["reason"].as_str().unwrap_or("unknown reason")
            ),
        )),
    }
}

fn print_human(action: &str, value: &serde_json::Value) {
    match action {
        "status" => {
            let export = &value["clipboard_export"];
            let export_reason = export["reason"]
                .as_str()
                .unwrap_or("the clipboard cannot be used");
            match export["state"].as_str() {
                Some("temporarily-unavailable") => println!(
                    "The clipboard is not reachable right now ({export_reason}); copies may fail until it is. The texts are kept until they expire."
                ),
                Some("unsupported") => println!(
                    "Snippet recovery is not available on this desktop: {export_reason}. WayExpand keeps no text it cannot copy."
                ),
                _ => {}
            }
            let items = value["items"].as_array().cloned().unwrap_or_default();
            if items.is_empty() {
                println!("Nothing to recover.");
                return;
            }
            for item in items {
                let parts = [("snippet", "snippet"), ("trigger", "trigger")]
                    .iter()
                    .filter(|(key, _)| item[*key] == true)
                    .map(|(_, label)| *label)
                    .collect::<Vec<_>>()
                    .join(" + ");
                let copy = if [&item["snippet_copy"], &item["trigger_copy"]]
                    .iter()
                    .any(|state| *state == "pending")
                {
                    " · copy pending".to_owned()
                } else if let Some(reason) = item["copy_failure"].as_str().filter(|_| {
                    [&item["snippet_copy"], &item["trigger_copy"]]
                        .iter()
                        .any(|state| *state == "unconfirmed")
                }) {
                    format!(
                        " · copy not confirmed: {reason} (retrying or discarding stops it first)"
                    )
                } else if let Some(reason) = item["copy_failure"].as_str() {
                    format!(" · last copy failed: {reason}")
                } else {
                    String::new()
                };
                println!(
                    "#{} · {} · {} · expires in {} min{copy}",
                    item["id"],
                    reason_label(item["reason"].as_str().unwrap_or("")),
                    parts,
                    item["expires_in_seconds"]
                        .as_u64()
                        .unwrap_or(0)
                        .div_ceil(60)
                );
            }
            println!(
                "Copy with `wayexpand recovery copy-snippet` or `copy-trigger` (newest first, or --id N). Kept in memory only, never on disk."
            );
            if let Some(instance) = value["instance"].as_str() {
                println!(
                    "These IDs belong to this daemon run; add `--instance {instance}` so a copy or discard is refused if the daemon restarted since."
                );
            }
        }
        "discard" => {
            println!("Discarded {} item(s).", value["discarded"]);
            if let Some(withdrawn) = value["copies_withdrawn"].as_u64().filter(|n| *n > 0) {
                println!("Stopped {withdrawn} clipboard copy(ies) that had not finished.");
            }
            if let Some(unconfirmed) = value["copies_unconfirmed"].as_u64().filter(|n| *n > 0) {
                println!(
                    "{unconfirmed} clipboard copy(ies) could not be confirmed as stopped; check your clipboard."
                );
            }
            let offered = value["copies_already_offered"].as_u64().unwrap_or(0);
            let earlier = value["texts_offered_earlier"].as_u64().unwrap_or(0);
            if offered > 0 || earlier > 0 {
                println!(
                    "The text had already been offered on the clipboard (by a copy stopped now or one that ended earlier): a clipboard manager may have kept a copy, which WayExpand cannot erase."
                );
            }
        }
        _ => {
            if value["result"] == "copied" {
                println!(
                    "Copied the {} of #{} to the clipboard; paste it where you need it.",
                    value["part"].as_str().unwrap_or("text"),
                    value["id"]
                );
            }
        }
    }
}

fn reason_label(reason: &str) -> &'static str {
    match reason {
        "interrupted" => "output stopped after it started; the trigger may be gone",
        "too-long" => "refused: too long for this route",
        "character" => "refused: a character this layout cannot type",
        "cursor-move" => "refused: a cursor move this route cannot make",
        "layout-unsettled" => "refused: keyboard layout not settled",
        "too-slow" => "refused: too slow to type",
        "line-break" => "refused: contains a line break or tab",
        _ => "refused",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_require_an_explicit_discard_target() {
        let parse = |args: &[&str]| parse_options(args.iter().map(|arg| arg.to_string()).collect());
        assert!(parse(&["--id", "0"]).is_err());
        assert!(parse(&["--id", "x"]).is_err());
        assert!(parse(&["--id", "2", "--all"]).is_err());
        assert!(parse(&["--bogus"]).is_err());
        let options = parse(&["--id", "2", "--json"]).unwrap();
        assert_eq!(
            (options.id, options.all, options.json),
            (Some(2), false, true)
        );
        assert_eq!(copy_request("trigger", Some(2)), "recovery-copy trigger 2");
        assert_eq!(copy_request("snippet", None), "recovery-copy snippet");
    }

    // WE-1211-16: scripts can fence copy and discard to the daemon run
    // their IDs came from.
    #[test]
    fn instance_tokens_are_validated() {
        let parse = |args: &[&str]| parse_options(args.iter().map(|arg| arg.to_string()).collect());
        let options = parse(&["--id", "1", "--instance", "0a1b2c"]).unwrap();
        assert_eq!(options.instance.as_deref(), Some("0a1b2c"));
        assert!(parse(&["--instance"]).is_err());
        assert!(parse(&["--instance", ""]).is_err());
        assert!(parse(&["--instance", "a b"]).is_err());
        assert!(parse(&["--instance", "x=1"]).is_err());
        assert!(parse(&["--instance", &"a".repeat(65)]).is_err());
    }

    #[test]
    fn failed_copies_are_script_visible_failures() {
        assert!(outcome(&serde_json::json!({"result": "copied"})).is_ok());
        assert!(outcome(&serde_json::json!({"items": []})).is_ok());
        for result in ["pending", "failed", "unsupported", "unavailable"] {
            assert!(
                outcome(&serde_json::json!({"result": result})).is_err(),
                "{result}"
            );
        }
    }
}
