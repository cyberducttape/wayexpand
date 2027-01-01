# Migrating from AutoKey

WayExpand can import AutoKey's static phrase files. Phrase text is stored in a
`.txt` file with a sibling JSON settings file. Both `greeting.txt` with
`.greeting.json` and `greeting.txt` with `greeting.json` are accepted. On
duplicate triggers, permissive mode keeps the first sorted phrase and reports
later conflicts as unsupported; strict mode rejects the import. macOS
AppleDouble files (`._*`) are ignored during directory imports. Import writes
TOML to standard output and does not modify the source tree.

```sh
wayexpand import autokey "$HOME/.config/autokey/data/My Phrases" \
  --report-json > imported.toml 2> import-report.json
wayexpand validate imported.toml
```

To merge the imported phrases into the active library, test each added
trigger and alias, and save with an automatic backup:

```sh
wayexpand import autokey "$HOME/.config/autokey/data/My Phrases" \
  --add --report-json
```

The smoke test exercises matching and template rendering without inserting
text into applications. Interactive forms are only checked for trigger
recognition; command-backed snippets are never executed, and application
filters require a live target application to verify.

For one phrase pair, pass its `.txt` file instead of the directory.

The importer supports abbreviations and aliases, immediate versus
delimiter-confirmed triggers, case propagation, descriptions, folder
categories, and AutoKey's `<cursor>` marker. It omits Python scripts, hotkeys,
window filters, case-insensitive and inside-word matching, prompted phrases,
custom abbreviation boundary rules, mixed trigger modes, phrases that press
keys (`<tab>`, `<enter>`, `<ctrl>+v`) unless AutoKey pastes them, and dynamic
macros that WayExpand cannot faithfully or safely translate.
Permissive mode reports omitted entries; `--strict` stops at the first one.
Review the report before replacing an existing library.

Macros such as `<script>`, `<system>`, `<file>`, and `<date>` are never run
during import. Convert their behavior explicitly after import, then validate
and preview the new snippets.

See the [AutoKey introduction](https://autokey.github.io/intro.html) and
[phrase macro guide](https://github.com/autokey/autokey/wiki/Phrases) for the
source file format and macro behavior.
