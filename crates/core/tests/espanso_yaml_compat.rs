//! Espanso import results for YAML that parsers tend to disagree on: plain
//! scalars that look like numbers, booleans, octal, dates or null; block and
//! folded scalars with every chomping indicator; anchors, aliases and merge
//! keys; odd keys; directives and document markers; malformed input.
//!
//! The expected results are in `fixtures/espanso-yaml/expected.txt`. A YAML
//! library upgrade (serde-saphyr) must leave them unchanged, or the change
//! must be reviewed as a change to what users' imports produce. To
//! regenerate after such a review, run with `WAYEXPAND_BLESS=1`.

use std::fmt::Write as _;
use std::path::Path;
use wayexpand_core::{import_espanso_with_mode, EspansoImportMode, MigrationError};

fn render(path: &Path, mode: EspansoImportMode, out: &mut String) {
    let name = path.file_name().unwrap().to_string_lossy();
    writeln!(out, "=== {name} {mode:?}").unwrap();
    match import_espanso_with_mode(path, mode) {
        Ok(imported) => {
            for expansion in &imported.config.expansion {
                writeln!(
                    out,
                    "trigger={:?} aliases={:?} replacement={:?} description={:?} tags={:?} match_mode={:?} propagate_case={} enabled={} app_filter={:?}",
                    expansion.trigger,
                    expansion.aliases,
                    expansion.replacement,
                    expansion.description,
                    expansion.tags,
                    expansion.match_mode,
                    expansion.propagate_case,
                    expansion.enabled,
                    expansion.app_filter,
                )
                .unwrap();
            }
            let report = &imported.report;
            writeln!(
                out,
                "report fully_migrated={} with_warnings={} unsupported={}",
                report.fully_migrated, report.migrated_with_warnings, report.unsupported
            )
            .unwrap();
            for warning in &report.warnings {
                writeln!(out, "warning {warning:?}").unwrap();
            }
            for unsupported in &report.unsupported_matches {
                writeln!(out, "unsupported {unsupported:?}").unwrap();
            }
        }
        // A parse error's wording belongs to the YAML library; that the
        // input is rejected is what matters.
        Err(MigrationError::Parse(_)) => writeln!(out, "error: YAML parse error").unwrap(),
        Err(error) => writeln!(out, "error: {error}").unwrap(),
    }
}

#[test]
fn espanso_yaml_imports_are_unchanged() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/espanso-yaml");
    let mut fixtures: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "yml"))
        .collect();
    fixtures.sort();
    assert!(fixtures.len() >= 7);
    let mut actual = String::new();
    for fixture in &fixtures {
        for mode in [EspansoImportMode::Permissive, EspansoImportMode::Strict] {
            render(fixture, mode, &mut actual);
        }
    }
    let actual = actual.replace(&format!("{}/", dir.display()), "");
    let expected_path = dir.join("expected.txt");
    if std::env::var_os("WAYEXPAND_BLESS").is_some() {
        std::fs::write(&expected_path, &actual).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&expected_path).unwrap();
    if actual != expected {
        for (line, (actual, expected)) in actual.lines().zip(expected.lines()).enumerate() {
            if actual != expected {
                panic!(
                    "Espanso import changed at expected.txt line {}:\n  expected: {expected}\n  actual:   {actual}",
                    line + 1
                );
            }
        }
        panic!(
            "Espanso import changed: {} lines expected, {} produced",
            expected.lines().count(),
            actual.lines().count()
        );
    }
}
