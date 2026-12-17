# Compositor route audit — 2026-12-16

This audit used WayExpand 1.3.7 on the source tree after the niri focus-snapshot and test-harness fixes. All compositor sessions were isolated; no physical keyboard or production desktop certification was performed. The declared targets remain experimental. A passing row below means only that the named scenarios passed in the named environment.

| Compositor | Isolated result | Remaining gap |
| --- | --- | --- |
| GNOME/Mutter | Existing CI runs GNOME/IBus compatibility tests; this audit checked the live GNOME profile on Fedora 44, which recommended IBus. | Physical GTK, Qt, browser and sensitive-field certification remains absent. |
| KDE/KWin | Fedora 44 KWin 6.8.4 headless, stdin capture plus libei output: 12 selected expansion, focus, Unicode refusal and lifecycle scenarios passed. | Physical capture and application certification remain absent. |
| Sway | Fedora 44 Sway 1.11 headless, input-method-v2: 16/16 scenarios passed. | Physical keyboard and desktop certification remain absent. |
| Hyprland | Existing developer-run nested evidence covers 0.53.3; no Hyprland executable was available in the isolated Fedora image. | Rerun against a current Hyprland build and physical session. |
| COSMIC | Fedora 44 cosmic-comp nested, input-method-v2: 15/15 scenarios passed. The tracker intentionally withholds app identity because activated toplevel does not prove keyboard focus. | App-scoped snippets remain unavailable; physical certification absent. |
| niri | Fedora 44 niri 26.04 headless in Sway, keys arriving as hardware input: input-method-v2 16/16, output 20/20. With a virtual keyboard inside niri, capture received nothing: this release's smithay sends virtual-keyboard keys past the input-method grab. | On-screen and remote-desktop virtual keyboards cannot trigger expansions on this release; physical certification absent. |
| labwc | Fedora 44 labwc 0.9.6 headless, input-method-v2: 14/14 scenarios passed. | Layer-shell keyboard focus cannot be distinguished from an activated window; physical certification absent. |
| Wayfire | Fedora 44 Wayfire 0.10.1 nested, input-method-v2 enabled and `keep_last_toplevel_activated=false`: 16/16 scenarios passed. | These settings are needed for the tested route; physical certification absent. |
| river | No production tracker or compositor-specific runtime harness in WayExpand. | Implement a trustworthy focus bridge and run an input-method and client matrix. |
| Mir/miracle-wm | Prior nested Mir evidence shows its input-method grab consumes synthetic pass-through keys; no safe route is selected. | Requires a compositor-supported pass-through route and a layout/focus contract. |
| Weston | No declared target or runtime harness. | Establish protocol and focus capabilities before declaring a route. |

The key code change makes niri's final focus check read one complete event-stream snapshot, including overview state. The old check made separate requests that niri processes at different times. The harness now waits for text-input activation and the tracker's first focused-window update before typing. This removed false failures caused by test input racing focus setup on COSMIC and Wayfire. A prebuilt-binary mode and a private headless labwc mode make these checks runnable in a disposable compositor image.

niri's first run failed because of how the test typed, not because of capture; `E2E_HEADLESS=1 scripts/test-niri-e2e.sh` now types into the compositor hosting niri, the path hardware keys take.

The backend unit suites, daemon tests, and certification matrix check passed. The isolated runs are compatibility evidence only. None can set `certification_scope: production` or promote a route to Supported.
