# Default file manager and file pickers

Vela's **Set as Default** button changes the handler for `inode/directory`, the
association used by GIO, `xdg-open`, and applications that ask the desktop to
open a folder. It does not replace the chooser used by **File → Open** or
**Attach** dialogs in other applications.

On GNOME, those dialogs are provided by the `org.freedesktop.portal.FileChooser`
interface. GNOME's portal backend (`xdg-desktop-portal-gnome`) delegates that
interface to Nautilus. Because the Sirius OS and Wolf-OS images removed
Nautilus, both now route `FileChooser` to the GTK portal backend
(`xdg-desktop-portal-gtk`) instead; see
[NAUTILUS-FILE-PICKER.md](NAUTILUS-FILE-PICKER.md). That chooser is independent
of the `inode/directory` association, so setting Vela as the default file
manager cannot make other apps' pickers use Vela.

Making Vela the system file picker would require:

1. Implementing the `org.freedesktop.impl.portal.FileChooser` portal backend
   (including `OpenFile` and `SaveFile`, parent-window tokens, filters, and
   modal UI).
2. Registering Vela as the preferred backend for `FileChooser` in the portal
   configuration used by the image.
3. Keeping the portal request lifetime and response handling correct for every
   calling application.

That is a separate feature, not a change to the file-manager default. As of
Vela 0.1.58, folder opening uses Vela when it is set as default, while
other-app file pickers remain controlled by the desktop portal.
