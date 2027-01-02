# Sensitive Field Detection by Backend

This document describes password-field and sensitive-field protection capabilities across WayExpand backends.

## Overview

Sensitive-field detection suspends text matching in password fields and other sensitive inputs when the application and the desktop report them as such. A field that is not reported is treated like any other, and some routes cannot report any (see below). This is a security feature that prevents credentials and private data from being accidentally expanded.

**Important:** Not all backends support this. Choose your backend knowing which protections are available.

## Backend Comparison

| Backend | Sensitive Detection | How It Works | When It Applies |
|---------|-------------------|--------------|-----------------|
| **IBus** | ⚠️ Implemented, application-dependent | The application reports the field's purpose through IBus | Password and PIN purposes when reported |
| **input-method-v2** | ⚠️ Implemented, compositor-dependent | Compositor sends content-type signal; unknown state fails closed | Password and PIN purposes, hidden-text, sensitive-data fields when reported |
| **evdev** | ❌ No | Raw kernel input (no field signals) | Never — no way to detect |
| **libei** | ❌ No | Output-only (doesn't see input type) | Never — not an input source |
| **wlroots** | ❌ No | Output-only (doesn't see input type) | Never — not an input source |

## Input-Method-V2 (Compositor-dependent)

**Detection Status:** Implemented, not universally certified

When using `--source=input-method`:

- WayExpand receives content-type signals from the input method protocol
- These signals indicate the semantic purpose of the focused field:
  - `password` — Password input
  - `pin` — Numeric password input, treated as sensitive even if the client
    omits the sensitive-data hint
  - `hidden-text` — Hidden text (PINs, tokens, etc.)
  - `sensitive-data` — Generic sensitive data
  - `unknown` — Treated as sensitive for safety
  - Other types — Allow expansion

- **Result:** Text matching is automatically suspended when the compositor
  supplies a sensitive content purpose. Activation and unknown-purpose states
  fail closed until that information arrives.
- **User experience:** Typing in a password field works normally; expansion never occurs

This behavior is a source capability, not a compositor certification claim.
The desktop must be validated empirically for each compositor and client in
the [certification matrix](CERTIFICATION_MATRIX.md) before password or PIN
field protection is described as a deployment guarantee.

**Tradeoff:** 
- ⚠️ Password protection is automatic only when the compositor supplies the
  content-purpose signal; this remains uncertified per compositor/client
- ⚠️ Key pass-through is experimental. Unsupported keys and shortcuts are passed
  on through libei, or through the input method's own virtual keyboard where
  the compositor has no EIS server; failures should surface and reconnect, but this is not
  yet certified as lossless across desktops.

## evdev (KDE Plasma, Sway, Hyprland)

**Detection Status:** ❌ Not Supported

When using `--source=evdev --allow-evdev-sensitive-fields`:

- WayExpand reads keyboard events directly from `/dev/input/event*`
- These are raw kernel events with no semantic information
- There is **no way to detect which field has focus**
- The compositor provides no sensitive-field signal to the evdev reader

- **Result:** Text matching is NEVER suspended, even in password fields
- **User experience:** A typo in a password field could trigger an expansion

IBus and its app-scoped evdev companion are not currently enabled together:
runtime ownership handoff is not atomic. Use IBus alone, or explicitly configure
a standalone evdev route with `wayexpand setup --backend evdev --evdev-apps
--apply`. The standalone route requires the evdev consent marker and explicit
setup apply.

**Security implications:**

This is the documented tradeoff for using evdev. Before enabling evdev, you must:

1. Read [THREAT_MODEL.md](../THREAT_MODEL.md) and [SECURITY.md](../SECURITY.md)
2. Understand that you're granting explicit raw input-event access. WayExpand's
   active-seat rule targets keyboard-class event nodes; the legacy `input`
   group mode may grant broader raw input-event access depending on your
   distribution's policy.
3. Accept that password fields are not protected

**When to use evdev despite this limitation:**

- The route setup recommends (IBus on KDE Plasma, GNOME and X11,
  input-method-v2 elsewhere) does not work in an application you need
- You accept best-effort replacement timing; non-exclusive evdev cannot make
  rapid trigger replacement atomic
- You trust your system and understand the security model
- You manually manage which applications you run (not a shared system)

**Mitigations:**

- Be cautious with trigger prefixes (`:` is safer than `;` for rare accidental matches)
- Use word-boundary matching to reduce false positives
- Don't store sensitive data (credentials, API keys) in expansion snippets
- Keep your snippet library security-reviewed
- Consider using a password manager instead of text expansions for credentials

## libei / EIS (Output Only)

**Detection Status:** ❌ Not Supported

libei and wlroots virtual-keyboard are output-only backends. They:

- Inject text into the active window
- Have no way to read which field is focused
- Cannot receive sensitive-field signals from the input method

**Result:** Rely entirely on your input source (IBus, input-method-v2 or evdev) for protection.

If using `--source=evdev --backend=libei`:
- No sensitive-field detection available (see evdev limitations above)

If using `--source=input-method --backend=libei`:
- Sensitive-field detection DOES work (input-method-v2 handles it)
- libei is just the injection mechanism

## Choosing Based on Your Needs

### "I need password protection"

Use the route `wayexpand setup` recommends: IBus on KDE Plasma, GNOME and X11,
input-method-v2 on compositors that offer it. Neither needs keyboard device
access.

```bash
wayexpand setup
```

**Trade-off:** Some keys may not pass through; see [SUPPORT_MATRIX.md](SUPPORT_MATRIX.md).

### "The recommended route does not work in my application"

Use evdev only as an explicitly approved exception. WayExpand never enables
raw keyboard capture by default. The setup command can record the explicit
consent after you accept its warning; the GUI provides the same confirmation.
The marker is always
`~/.config/wayexpand/evdev-sensitive-fields-ack`, even with a custom
`XDG_CONFIG_HOME`, because systemd evaluates the unit's condition before any
XDG environment applies; the installers, setup and doctor check the same
path:

```bash
wayexpand setup --mode maximum --apply --accept-raw-capture
sudo ./scripts/install-evdev-permissions.sh --access=active-seat
```

Setup does not grant device permissions. It reports the next step if access
to the active-seat keyboard has not been configured.

The unit still requires `--allow-evdev-sensitive-fields` and therefore records
the limitation in the service definition and journal. Accept that password
fields are not protected before creating the marker; remove the marker and
disable the unit to revoke the exception.

Before enabling, read [SECURITY.md](../SECURITY.md) carefully. The default
active-seat mode limits access to the active local seat; use the explicit
`--access=input-group` fallback only when its broader visibility is accepted.

### "I'm configuring for a team"

1. Document which backend each team member uses
2. Include security training about sensitive-field limitations
3. For sensitive systems, disable evdev by policy
4. Where evdev is approved, accept that there is no password protection

## Testing Your Setup

To verify your backend's sensitive-field capability:

```bash
wayexpand doctor
```

With the daemon running, look for one of these lines:
- `Sensitive-field detection: available on the active capture route`
- `Sensitive-field detection: through IBus content types; …`
- `Sensitive-field warning: the active capture route cannot identify password
  fields` (plan accordingly)

The GUI toolbar also shows the active route's live sensitive-field signal
alongside replacement atomicity and desktop-certification state. It reports
`verified`, `unavailable`, or `unknown` from the connected daemon status; a
connected keyboard capture route alone is not treated as privacy protection.
For evdev the status remains unavailable even when the local machine's
consent marker and service are enabled.

## Future Improvements

- [ ] Heuristic password-field detection based on field label/class (evdev)
- [ ] User-configurable sensitive-field indicators
- [ ] Per-snippet sensitive-field override
- [ ] Integration with system credential managers (read-only access)

---

**Summary:** Sensitive-field detection is implemented on IBus and
input-method-v2 when the application and desktop supply reliable
content-purpose information, and absent on evdev. The capability is not universally certified; choose your backend
knowing this tradeoff. Don't put credentials in snippets if using evdev.
