# Log Out missing after Nautilus removal

**Date:** 2026-12-28  
**Affected images:** Sirius OS and Wolf-OS  
**Status:** fixed and documented here because it is a related side effect of
removing Nautilus

## Symptom

The **Log Out** action disappeared from the GNOME system menu on both affected
images. This was noticed some time after Nautilus was removed and Vela became
the file manager.

## What was not the cause

The GNOME session itself was healthy:

- `gnome-shell` 51.2, `gnome-session` 51.0, and GDM were installed.
- `org.gnome.SessionManager` was running.
- `/usr/bin/gnome-session-quit` was present.
- `org.gnome.desktop.lockdown disable-log-out` was `false`.
- Only `/usr/share/wayland-sessions/gnome.desktop` was available;
  `/usr/share/xsessions` was empty.
- `always-show-log-out` was `false`.

So this was not a broken session manager, a lockdown policy, or a branding
change.

## Root cause

Removing Nautilus also removed `gnome-classic-session`, because that package
hard-depends on Nautilus. That left only the GNOME Wayland session.

GNOME Shell 51 hides the power-menu Log Out action when there is only one local
non-system user and only one available session type. With GNOME Classic gone,
that condition became true and the action was hidden.

This is why both the Wolf-OS and Sirius OS machines showed the same symptom:
both had the same Nautilus/GNOME Classic removal.

## Fix

Force the logout action to remain visible with:

```bash
gsettings set org.gnome.shell always-show-log-out true
```

Both images now install this as a system GSettings default:

- Sirius OS: `zz5-sirius-os-logout.gschema.override`
- Wolf-OS: `zz5-wolf-359-logout.gschema.override`

Each override sets:

```ini
[org.gnome.shell]
always-show-log-out=true
```

The image commits are `839b522` (Sirius OS) and `d2f9343` (Wolf-OS); both image
builds completed successfully.

## Verification

On the affected machines, the live setting was changed to `true` and confirmed:

```bash
gsettings get org.gnome.shell always-show-log-out
# true
```

If an active session does not refresh the menu immediately, log out once with:

```bash
gnome-session-quit --logout --no-prompt
```

and sign back in.

## Related

- [NAUTILUS-FILE-PICKER.md](NAUTILUS-FILE-PICKER.md) — the FileChooser portal
  regression also caused by the Nautilus removal
- `modules/remove-nautilus.yml` in each image repo, which removes
  `gnome-classic-session` and points at the corresponding logout override
- `org.gnome.shell` GSettings schema
