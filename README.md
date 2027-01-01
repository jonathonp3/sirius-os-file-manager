# Vela

Vela is the native file manager for Sirius. It is a Rust + GTK4/libadwaita
application built on GIO/GVfs, so local files, mounted volumes, devices, and
remote network locations all use the same file model.

The name is a southern constellation, continuing the star and constellation
naming pattern used by Pictor, Sagitta, and the other Sirius applications.

- App name: **Vela**
- App ID: `org.siriusos.Vela`
- Binary: `vela`
- Repository: `sirius-os-file-manager`

**Download:** [Vela 0.1.71 AppImage](https://github.com/jonathonp3/sirius-os-file-manager/releases/download/latest/Vela-0.1.71.AppImage) · [Latest release](https://github.com/jonathonp3/sirius-os-file-manager/releases/tag/latest) · [COPR RPM](https://copr.fedorainfracloud.org/coprs/jonathonp3/sirius-os/)

## Status

Early development. The initial 0.1 foundation currently provides:

- Native GTK4/libadwaita window with sidebar and a GNOME Files-style header: home-icon breadcrumbs, editable path, icon-only path toggle, narrow search entry, search-options popover, and search toggle
- Async GIO/GVfs directory loading with back, forward, up, and reload
- The visible folder is watched with GFileMonitor; external creates, renames, and deletes refresh automatically after a debounce while preserving selection and scroll. Refreshes pause while Vela’s own operations or name-editing dialogs are active, and unsupported locations fall back to manual reload
- Back and Up restore the folder you came from as the selected row
- GNOME AdwTabBar tabs with per-tab navigate history, New Tab (Ctrl+T), and Close Tab (Ctrl+W)
- Detailed list and icon views sharing the same file model and multi-selection
- AppImage packaging and GitHub latest-release workflow for Gearlever
- Nautilus-style right-click file menu: Open, Open With, Open with Pictor, Extract Here for archives, Cut, Copy, Move to, Copy to, Rename, Compress, Email, Trash, Delete Permanently, Properties, and Permissions
- Open with Pictor resolves selected folders recursively into audio/video files before launching Pictor
- Nautilus-like row spacing in the list view
- Compact single-line file rows with Name, Size, and Modified columns and a GNOME-style Sort menu for Name, Size, Modified, and Reverse order
- Dense icon grid with 64px icons at the default zoom, about 19 folders across on a full-size screen
- Toggle icon view with `Ctrl+I`
- Icon-view and list-view zoom: `Ctrl+-` smaller, `Ctrl+=` larger, `Ctrl+0` reset; list icons go up to 96px
- Asynchronous, cached thumbnails for local images in list and icon views, with MIME-icon fallback
- Persistent scrollbars in the sidebar and main file/search views
- Empty-space right-click menu: New Folder, New Document name/format dialog with a Start from template dropdown, Open With, Open Folder with Pictor, Open in Console, Paste, and Select All
- Empty-space left-click clears the current file selection
- Ctrl+Z undo for local copy, move, trash/restore, rename, new-folder, new-document, and compress operations
- Settings window for persisted hidden-file, folder-first, icon-view, and search-index defaults
- About window with version, developer, website, and license information
- Automatic Sweet and Space color overlays for libadwaita, matched to GNOME’s current GTK theme and light/dark mode; bundled variants, optional per-user theme-directory overrides, and a manual CSS theme file picker override
- Folder-first sorting option, hidden-file toggle with Ctrl+H, short timestamps, file type/size details
- Delete moves selected files to Trash; Shift+Delete permanently deletes
- Deleting or moving items to Trash removes the rows in place and keeps the current scroll position
- Remembers window size across launches
- Double-click opens folders in Vela and files in the default application
- Reveal files from Firefox “Show in Folder” and other `org.freedesktop.FileManager1` callers: Vela opens the folder and selects the requested file; also handles file and folder URI arguments from desktop launches
- Open With can launch the chosen application for one or more files and set it as the default for their shared file type
- Home, common XDG folders, Other Locations, Network, Trash, and mounted-drive sidebar shortcuts
- Settings option to show or hide fstab-mounted internal drives while keeping removable USB drives visible
- Keyboard shortcuts reference in Settings and via Ctrl+?
- Settings option to set Vela as the default GNOME file manager (the folder-opening handler; file picker dialogs remain controlled by the desktop portal; see [docs/FILE-PICKERS.md](docs/FILE-PICKERS.md))
- Settings option to set Columba as the default PDF viewer
- Nextcloud connection help section in Settings
- Right-click mount entries to Open, Unmount, or Eject; a successful unmount leaves the mounted folder and refreshes the sidebar
- Connect to Server with protocol, server/IP, username, port, and path fields for SFTP, SMB/CIFS, FTP, WebDAV/WebDAVS, NFS, and Nextcloud
- Nextcloud Desktop sync folders listed in the sidebar
- Resizable sidebar with ellipsized labels when narrowed
- Ctrl+D or Add Bookmark bookmarks the current location; new bookmarks are inserted in natural label order and can be dragged to reorder them
- Right-click a bookmark to Open or Remove it
- Connect to Nextcloud over WebDAV with a username and app password without the desktop client
- Import a Nextcloud `.p12/.pfx` bundle or plain `.crt/.cer/.pem` CA file to trust its private CA for direct WebDAV
- Non-modal GVfs credential prompts for network mounts, so a password manager can be used while the prompt is open
- Optional saved connections in the sidebar; labels and URIs are stored without passwords
- Saved connections are written before mounting, and right-clicking a saved server offers Open and Remove Server
- Remote copy/move between local and GVfs locations, including SFTP upload/download
- Local file actions: New Folder, Rename, Copy, Cut, Paste, Trash, permanent delete, Copy Path
- Copy/Cut publish file references, GNOME/portal file lists, and plain paths for terminals, text editors, and browser/Electron chats; Copy Path puts a path on the clipboard as text
- Drag files and folders out of Vela into terminals and apps such as DeepSeek Harness, including plain-path data for terminal/text-editor targets
- Drag files and folders onto a folder row in list or icon view to move them; hold Ctrl to copy, and drops from other applications copy into the target folder. Vela asks for confirmation before starting the move or copy.
- Multi-selection with keyboard shortcuts for common file actions
- Queued copy/move operations in a Nautilus-style progress window with cancellation, completion confirmation, Open Destination, and skip/replace/keep-both conflict handling
- Context-menu Compress dialog with archive name, TAR (tar.xz) by default, ZIP, or encrypted ZIP, password confirmation, and a background status dialog
- Right-click Extract Here for TAR (including `.tar.xz`) and ZIP archives, with a progress dialog and error reporting; after extraction the single top-level folder is selected and scrolled into view
- Built-in recursive content search with case, whole-word/partial, and regex toggles
- Ctrl+F focuses search, and typing starts a debounced search automatically
- File-content or file-name search mode with file-type/date filters, preset/custom location scope, and size limit
- Clickable search results with file name, folder path, file type, and highlighted excerpts
- Search result controls for Open Containing Folder (selects the file) and explicit Cancel
- Multi-file local labels, label filtering, and LocalSearch desktop-tag mirroring
- Open in Sagitta for text results, jumping to the matching line and search term
  (Sagitta 0.1.7 or newer)
- Open PDF results in GNOME Papers at the matching page
- Open office results at the matching page via LibreOffice-to-PDF conversion
- Explicit opt-in remote content search for the current remote location (text, PDF, and office files)
- Optional Vela-managed SQLite FTS5 index for whole-word content searches
- Text/Markdown/HTML plus PDF, ODT, DOCX, XLSX, and legacy DOC extraction
- Live agent support through an MCP stdio server and a local control socket; agents can inspect the real view, tabs, selection, and bookmarks, navigate or reveal locations, and run read-only searches

Sidebar drop destinations, drag and drop between tabs or split panes, device mounts,
remote rename/new-folder/delete, and connection management are still planned.

## Agent support

Vela can expose its live file-manager state to agents through a local Unix
socket and a stdio MCP server:

```bash
vela --mcp
```

The MCP process lists tools even when Vela is closed; tool calls need a running
Vela window. Agents can inspect the current view, tabs, selection, and
bookmarks, navigate or reveal locations using Vela's normal paths, and run
read-only file-name/content searches. This first release adds no file, label,
or index mutation operations. External MCP hosts see the server as `vela`.

Vela remains single-instance with multiple windows. Tools default to the active
window; `list_windows` and the optional `window` argument can target another
window. `SIRIUS_AGENT_SOCKET` overrides the fixed runtime socket for isolated
instances. See [docs/AGENT.md](docs/AGENT.md) for the tool list, search
semantics, read-only index use, multi-window selection, and direct control
protocol.

## Product goals

- Keep the familiar GNOME Files/Nautilus flow: location bar, sidebar, clean file
  view, tabs, and keyboard-first navigation.
- Treat local and network locations fairly: remote files should feel like files,
  with clear mount state, progress, cancellation, and offline/error feedback.
- Stay native and fast: GIO/GVfs for file access, GTK4/libadwaita for UI, and no
  embedded browser runtime.
- Make the first release predictable and safe before adding large optional
  subsystems such as content indexing and Nextcloud.

## Release plan

### 0.1 — Nautilus essentials

- Location bar, sidebar, icon view, detailed-list view, sorting, and icon sizing
- Back, forward, up, reload, tabs, new tab/window, and open-with
- Home, common folders, bookmarks, recent, trash, drives, and network locations
- Open, copy, cut, paste, move, rename, new folder, trash, restore, and delete
- Drag and drop, multi-selection, hidden files, copy path, and “Open terminal here”
- Folders-before-files sorting by default, double-click activation, thumbnail
  previews, async folder item counts, and short readable timestamps
- File properties, previews, editable permissions, and metadata
- Permanent-delete preference; Trash remains the default and Shift+Delete confirms
  a permanent delete
- Filename search with location/type filters
- Mounted drives, removable media, MTP/camera devices, and basic Connect to Server
- Operation queue with progress, cancellation, conflict resolution, and readable errors
- Keyboard navigation, focus handling, screen-reader labels, and high-contrast support
- GVfs-backed SFTP, SMB/CIFS, FTP, WebDAV, and NFS locations where the host
  backends are installed

### 0.2 — Network parity

- Full **Other Locations** and **Network** views
- Network discovery through GVfs network/DNS-SD/WS-Discovery backends
- Connect to Server for SFTP, SMB, FTP, WebDAV/WebDAVS, and NFS
- Saved connections and bookmarks, mount/unmount/eject, and offline banners
- Credentials through the desktop secret service, never plain-text storage
- Remote copy/move/delete with progress, cancellation, retry, and conflict prompts
- Device support for MTP, cameras, and iPhone/AFC when the GVfs backends exist

### 0.3 — Power features

- Split view
- Optional folder tree and preview/info side panels
- Batch rename with conflict handling
- Undo journal for supported operations
- Custom context-menu actions
- Optional per-repository Git status
- Configurable shortcuts and per-folder view preferences
- Optional **Projects** collection for Git/GitHub repositories, sorted by name
  without moving or changing their real paths

### 0.4 — Search and labels

- Content search in plain text and Markdown, then office documents
- Search match options: case-insensitive default, case-sensitive,
  whole-word/partial, and optional regular expressions
- Match excerpts with highlighted terms and filename/path/type/date filters
- Search progress, cancellation, and indexed/local-only search by default
- User-defined file labels/tags and label filtering
- Office extraction through adapters, with clear handling for unsupported formats

### 0.5 — Optional Nextcloud

- Add Nextcloud as a remote location without a desktop sync client
- Browse, download, upload, and basic file management through WebDAV first
- Mark remote files and show offline/connection requirements
- Store Nextcloud credentials in the desktop secret service
- Treat folders synced by the official Nextcloud client as normal local folders

## Feature review

The proposed feature list is strong and closely matches what users expect from
Nautilus. The right change is mainly sequencing, not cutting features:

1. Ship reliable local file operations, conflict handling, cancellation, and
   GVfs mounting before split view, Git status, or content indexing.
2. Build the full network layer on GIO/GVfs instead of implementing SMB, SFTP,
   FTP, WebDAV, or NFS protocols in Vela itself.
3. Use the desktop search index where available for content search; otherwise
   add a local SQLite FTS index with extraction adapters. Do not block filename
   search waiting for content indexing.
4. Keep Nextcloud behind WebDAV first. OAuth/Nextcloud-specific APIs and local
   sync-folder detection can follow after remote file management is reliable.
5. Add explicit conflict handling for overwrite/skip/keep-both, cross-filesystem
   moves, symlink policy, and operation retry.
6. GitHub/Git project grouping should be a virtual collection, not a moved or
   copied directory. Keep the real path, scan configured project roots, and let
   Home optionally show project folders under **Projects** instead of the flat
   home list.

See [docs/FEATURES.md](docs/FEATURES.md) for the full checklist and
[docs/NETWORKING.md](docs/NETWORKING.md) for Nautilus-style network behavior
and [docs/SEARCH.md](docs/SEARCH.md) for the content-search design. See
[docs/NAUTILUS-FILE-PICKER.md](docs/NAUTILUS-FILE-PICKER.md) for the
Nautilus-removal/FileChooser regression record and
[docs/NAUTILUS-LOGOUT.md](docs/NAUTILUS-LOGOUT.md) for the related Log Out
regression.

## Theme matching

Vela keeps libadwaita’s layout and controls. For Sweet and Space color palettes, Vela can
apply a libadwaita-compatible CSS overlay based on GNOME’s current `gtk-theme`
and light/dark color scheme.

When **Settings → Appearance → Theme file** has no manual file selected:

1. Vela looks for an overlay at
   `<theme-name>/libadwaita/{light,dark}.css` in the user and system theme
   directories (`~/.local/share/themes`, `~/.themes`, and
   `/usr/share/themes`-style paths).
2. If none is found, Vela uses its bundled Sweet overlays for `Sweet`,
   `Sweet-Ambar`, `Sweet-Ambar-Blue`, `Sweet-Ambar-Blue-Dark`, `Sweet-Dark`,
   and `Sweet-mars`, plus the Space overlay for `Space-dark`.
3. Otherwise Vela uses libadwaita’s built-in colors.

Selecting a CSS file under **Theme file** overrides automatic matching. The
**Use Default** button returns to automatic matching. Changes to GNOME’s theme
or light/dark setting are picked up while Vela is open.

Selecting a supported theme with the Quick Theme Switcher extension—or
changing `gtk-theme` or `color-scheme` another way—triggers the same automatic
matching. There is no Vela-specific switch to enable while **Theme file** is
unset. See [App theme integration](https://github.com/jonathonp3/sirius-os-themes/blob/main/docs/app-theme-integration.md)
for the switch flow, bundled variants, and resolution order.

## Technical direction

- **UI:** GTK4 + libadwaita, `AdwToolbarView`, tabs, sidebar, `GtkColumnView` for
  detailed lists, `GtkGridView` for icon view, and model-based filtering/sorting.
- **File access:** `gio::File`, `GFileEnumerator`, `GFileInfo`, `GFileMonitor`,
  `GVolumeMonitor`, `GMountOperation`, and GIO volume/mount APIs.
- **Operations:** cancellable worker operations with conflict resolution,
  progress reporting, and an explicit operation queue; never block the UI thread.
- **Networking:** GVfs via GIO URI schemes; host-provided backends for remote
  protocols and credential handling.
- **Search:** filename search first; indexed content search later, ideally through
  the desktop local-search service with a fallback indexer.
- **Tags/preferences:** GVfs metadata where available and/or an app database
  keyed by URI so per-folder settings survive restarts.
- **Packaging:** AppImage for daily testing and fast updates, plus a COPR RPM
  built from the same source. Host GVfs/GTK libraries are runtime dependencies.

## Runtime dependencies (Fedora)

Expected host stack:

```text
gtk4
libadwaita
gvfs
gvfs-fuse
gvfs-smb
gvfs-mtp
gvfs-gphoto2
gvfs-afc
gvfs-nfs                # optional, for NFS locations
libsecret
poppler-utils           # optional, PDF content extraction
antiword                # optional, legacy DOC extraction
tar                     # context-menu TAR compression and extraction
xz                      # TAR.xz compression and extraction
unzip                   # optional, ODT/DOCX/XLSX extraction and ZIP extraction
zip                     # optional, context-menu ZIP compression
xdg-utils               # optional, context-menu email composer
```

GVfs protocol backends are used directly through GIO. Vela should not
reimplement remote protocols.

## License

MIT. See [LICENSE](LICENSE).

## Install

Vela is available as an AppImage and as a COPR RPM. The AppImage remains the
daily-testing channel; the RPM is available for systems that prefer packaged
installs.

### AppImage

Gearlever is the supported way to install and update the AppImage. See
[docs/gearlever-releases.md](docs/gearlever-releases.md) for the release
contract and update procedure.

For manual testing, download the latest AppImage from:

```text
https://github.com/jonathonp3/sirius-os-file-manager/releases/tag/latest
```

Each release publishes `Vela-<version>.AppImage`, its `.zsync`, and a SHA-256
checksum. Gearlever uses the release's `.zsync` file for updates.

The AppImage remains available as the fast-update testing channel until Vela
is stable.

### COPR RPM

Enable the COPR repository and install the RPM:

```bash
sudo dnf copr enable jonathonp3/sirius-os
sudo dnf install sirius-os-file-manager
```

On immutable Sirius OS/Wolf-OS images, layer the package instead:

```bash
sudo rpm-ostree install sirius-os-file-manager
```

The RPM package is named `sirius-os-file-manager`; the executable is `vela`.
The AppImage workflow and release assets are intentionally left in place.

## Build

Fedora build dependencies:

```bash
sudo dnf install gtk4-devel libadwaita-devel
cargo build
cargo run
```
