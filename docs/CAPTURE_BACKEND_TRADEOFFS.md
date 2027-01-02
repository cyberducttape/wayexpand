# Capture Backend Trade-Offs

**Audience:** system administrators, security teams, and advanced users
deciding how to deploy WayExpand.

WayExpand can learn what you type in three ways. They differ mainly in what
WayExpand can see and whether it knows that a password field has focus.

| Route | How it gets your typing | Where setup recommends it |
|---|---|---|
| **IBus engine** | The desktop's input-method framework hands it the keys for the focused text field | KDE Plasma, GNOME, X11 |
| **input-method-v2** | The Wayland compositor hands it the keyboard for the focused text field | Sway, Hyprland, COSMIC, niri, labwc, Wayfire |
| **evdev** | It reads every keyboard event from `/dev/input` | Nowhere: an explicit opt-in |

None of these routes is certified for production on any desktop. See
[SUPPORT_MATRIX.md](SUPPORT_MATRIX.md) for the evidence behind each one.

## Comparison

| Aspect | IBus / input-method-v2 | evdev |
|---|---|---|
| **Password fields** | Matching pauses when the application and desktop report one; not universally certified | Cannot be detected; WayExpand sees what you type there |
| **What it can observe** | Keys delivered to the focused text field | Every key on the keyboards it may open, in every application |
| **Committed Unicode** | Supported by the backend; test insertion in each application | Depends on the keyboard layout; test insertion in each application |
| **Active external preedit (CJK, Fcitx, Rime)** | Not supported: finish the composition before typing a trigger | Not supported |
| **Trigger check before erasing** | Compares the field's own text with the trigger where the field reports it, and otherwise does not expand ¹ | Cannot see the text, so typed expansions stay off until you set `compatibility_mode` |
| **Applications without input-method support** | No expansion | Can expand, without the checks above |
| **Permissions** | None beyond the session's own | Keyboard device access: an active-seat rule by default, or the broader `input` group |

¹ Two opt-in IBus settings never erase instead: they hold a possible trigger
at the cursor as preedit until it is complete. `ibus_terminal_preedit` does
this in terminals, and `ibus_preedit_without_surrounding` in every normal
field. See [BACKENDS.md](BACKENDS.md) for what each refuses. Even a confirmed
comparison does not prove that the application then replaced the text.

Two things are the same on every route:

- A snippet inserts text. It cannot press arrow, function or Escape keys for
  you.
- WayExpand leaves keys it does not use to the application. On
  input-method-v2 it has to pass them on itself, which is experimental; see
  the key pass-through row in [SUPPORT_MATRIX.md](SUPPORT_MATRIX.md).

## Which one to choose

**Start with what `wayexpand setup` recommends.** It picks between IBus and
input-method-v2 for your desktop and never turns on evdev by itself.

**Consider evdev only when all of these hold:**

- the recommended route does not work in an application you need;
- copying the snippet with the Quick Picker is not good enough;
- you accept that WayExpand sees every key you type, passwords included;
- you accept that the erase-and-retype step is not atomic, so fast typing can
  overlap it.

Then run `wayexpand setup --backend evdev`. To match only in chosen
applications, add `--evdev-apps`. That list, like `app_filter`, limits where
snippets *match*. It does not limit what evdev *observes*, so it does not keep
passwords out of WayExpand's view. evdev cannot run beside IBus.

## Enforcing a choice by policy

Routes are selected per user by `wayexpand setup`; there is no configuration
setting that names a capture source. An administrator can rule evdev out in
`/etc/wayexpand/policy.toml`:

```toml
[organization]
safe_mode = true                # enforce the policy instead of only logging
require_sensitive_focus = true  # refuse sources that cannot report password fields
```

`require_sensitive_focus` refuses evdev because it has no password-field
signal. `allowed_backends` can restrict the output side as well. Check the file
with `wayexpand policy check`, and see
[ORGANIZATION_POLICY.md](ORGANIZATION_POLICY.md) for every setting.

Do not install the evdev permission rule on machines that should not use it.
To remove it: `sudo ./scripts/install-evdev-permissions.sh --uninstall`.

## If the WayExpand process were compromised

- **IBus and input-method-v2:** an attacker could read what is typed into text
  fields while the route is active. The pause in password fields is
  WayExpand's own behavior, so it does not bind code that has taken the
  process over.
- **evdev:** an attacker could read every keystroke on the seat's keyboards.

[THREAT_MODEL.md](../THREAT_MODEL.md) and [SECURITY.md](../SECURITY.md)
describe the full boundary.

## Certification status

### IBus and input-method-v2

- **KDE Plasma:** experimental; no release certification published
- **GNOME:** experimental, through IBus only, because Mutter does not offer
  input-method-v2; no release certification published
- **Sway and Hyprland:** experimental; no release certification published
- **COSMIC, niri, labwc and Wayfire:** experimental, tested in nested
  sessions; no release certification published
- **Chinese, Japanese and Korean input:** active composition is not supported

### evdev

- Experimental on every desktop, with no release certification published
- Offered only where WayExpand can read the keyboard layout; see the
  desktop notes in [GETTING_STARTED.md](GETTING_STARTED.md)
- Password fields are always visible to it; this cannot be fixed
