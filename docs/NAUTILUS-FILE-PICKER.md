# Nautilus removal broke FileChooser portals

**Date:** 2026-12-28  
**Affected images:** Sirius OS and Wolf-OS  
**Status:** fixed in the images and verified with a controlled portal request

## Symptom

After removing Nautilus and relying on Vela as the file manager, Firefox's
**Save Image** action (and any other application using
`org.freedesktop.portal.FileChooser`) did not open a file picker. The
application appeared to do nothing.

The user journal contained:

```text
xdg-desktop-portal-gnome[...]: Delegated FileChooser call failed: The name is not activatable
```

Vela was not involved. Vela's "Set as Default" setting only handles
`inode/directory`; it does not implement a desktop portal backend. The issue
was caused by removing the backend that the GNOME portal delegates to.

## Root cause

Starting with GNOME 47, `xdg-desktop-portal-gnome` delegates the
`org.freedesktop.impl.portal.FileChooser` interface to Nautilus over D-Bus.
On the affected system:

- `xdg-desktop-portal-gnome` was installed and running.
- `nautilus` was not installed.
- No `org.gnome.Nautilus` D-Bus service was available to activate.

The GNOME portal therefore failed the delegated call. Replacing Nautilus as
the default file manager does not provide the file-chooser portal service.

## Fix

Route only the FileChooser interface to the already-installed GTK portal
backend (`xdg-desktop-portal-gtk`). This keeps Nautilus uninstalled.

Configuration used:

```ini
[preferred]
default=gnome;gtk;
org.freedesktop.impl.portal.FileChooser=gtk;
org.freedesktop.impl.portal.Secret=oo7-portal;gnome-keyring;
```

Keep the `Secret` line. It preserves the secret/keyring portal routing from
Fedora's `/usr/share/xdg-desktop-portal/gnome-portals.conf`.

The file is installed at:

```text
/etc/xdg/xdg-desktop-portal/gnome-portals.conf
```

For an immediate recovery on an already-running system, the same file can be
placed at:

```text
~/.config/xdg-desktop-portal/gnome-portals.conf
```

After creating or changing it, restart the portal service and recheck:

```bash
systemctl --user restart xdg-desktop-portal.service
systemctl --user is-active xdg-desktop-portal.service \
  xdg-desktop-portal-gnome.service xdg-desktop-portal-gtk.service
journalctl --user -b --no-pager | grep -i 'Delegated FileChooser'
```

The `Delegated FileChooser call failed` line should no longer appear for new
requests. A controlled request to
`org.freedesktop.portal.FileChooser.OpenFile` should return a request handle,
and the GTK file picker should appear.

## Image changes

Both images carry the same fix:

- **Sirius OS:** `files/usr/etc/xdg/xdg-desktop-portal/gnome-portals.conf`,
  `modules/portal-filechooser.yml`, and `xdg-desktop-portal-gtk` in
  `modules/packages.yml`; commit `6e7bd04`
- **Wolf-OS:** the same files and package; commit `13a5301`

Both BlueBuild image runs completed successfully after the change.

## Tradeoff

File pickers now use the GTK portal backend instead of Nautilus's picker. The
dialog is functional but visually different from the Nautilus-based GNOME
picker. Other GNOME portal interfaces continue to use
`xdg-desktop-portal-gnome`.

## Alternatives

- Reinstall Nautilus. This restores the native GNOME picker but brings back the
  file manager that was intentionally removed.
- Have Vela implement `org.freedesktop.impl.portal.FileChooser` itself. That is
  a separate feature (OpenFile/SaveFile, parent-window tokens, filters, and
  request lifetime handling) and is not required to use Vela as the normal
  file manager.

## Related side effect: Log Out hidden

Removing Nautilus also removed `gnome-classic-session`, which hard-depends on
Nautilus. That left only the GNOME Wayland session on the affected images.
GNOME Shell 51 hides **Log Out** in the system menu when there is only one local
user and only one available session type, so the menu item disappeared.

The images now set:

```ini
[org.gnome.shell]
always-show-log-out=true
```

This is installed by `zz5-sirius-os-logout.gschema.override` in Sirius OS and
`zz5-wolf-359-logout.gschema.override` in Wolf-OS. For an existing user, the
equivalent live fix is:

```bash
gsettings set org.gnome.shell always-show-log-out true
```

## Related

See [FILE-PICKERS.md](FILE-PICKERS.md) for the distinction between Vela's
default-folder association and desktop file-picker portals.
