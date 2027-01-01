# Vela feature checklist

This is the working feature list. Items marked **0.1** are part of the first
release target; later groups are intentionally after a reliable local/file-access
foundation.

## Nautilus essentials

### Window and navigation

- [ ] Simple default interface with location bar, sidebar, and uncluttered file view
- [x] GNOME Files-style header with home-icon breadcrumbs, editable/URI location entry, an icon path toggle, and Ctrl+L
- [x] Back, forward, up, and reload
- [x] Back and Up restore the folder you came from as the selected row
- [x] GNOME AdwTabBar tabs with new tab and close tab
- [ ] Move tab
- [ ] Open in new tab/window
- [ ] Keyboard-first navigation and focus order
- [ ] Clear empty-folder, loading, permission-denied, and offline states

### Views and sidebar

- [x] Icon view
- [x] Adjustable icon sizes in icon and list views with Ctrl+-, Ctrl+=, and Ctrl+0
- [x] Detailed list view with Name, Size, and Modified columns and a GNOME-style Sort menu
- [x] Sorting by name, size, and modified time with a Reverse order toggle
- [ ] Sorting by type and permissions
- [x] Sort folders before files by default, with an optional toggle
- [x] Double-click opens items; single-click selects; Enter opens the selection
- [x] Reveal a file from Firefox “Show in Folder” and other `org.freedesktop.FileManager1` callers by opening its folder and selecting it
- [x] Thumbnail previews with asynchronous generation and cache
- [ ] Folder item counts shown asynchronously in list/status where available
- [x] Short timestamp format: Today/Yesterday with time, recent weekday, or date
- [x] Show/hide hidden files
- [x] Sidebar: Home, Desktop, Documents, Downloads, Music, Pictures, Videos, and Trash
- [ ] Sidebar: Recent
- [x] Sidebar: Other Locations and Network
- [ ] Sidebar: bookmarks, mounted drives, and removable media
- [x] Global persisted view and search settings
- [x] Custom CSS theme file picker in Settings
- [x] Automatic Sweet and Space libadwaita color overlays matched to GNOME’s GTK theme and light/dark mode, with bundled variants and theme-directory overrides
- [x] Settings window and About dialog
- [ ] Per-folder view preferences

### File actions

- [x] Open
- [x] Open With
- [x] Set the chosen application as the default for a shared file type from Open With
- [x] Open with Pictor for selected media files or folders (folders resolve recursively to media files)
- [x] Copy, cut, paste, move, rename, and new folder (local)
- [x] Copy/Cut expose GNOME/portal file lists so Chromium-based chats can paste copied photos and files as attachments
- [x] Trash and permanent delete with confirmation
- [x] Restore from trashed files and folders with Ctrl+Z
- [x] Permanent-delete action with confirmation and Shift+Delete
- [ ] Permanent-delete default preference toggle
- [x] Multi-selection
- [ ] Select all and invert selection
- [x] Right-click context menu for file/folder actions
- [x] Empty-space context menu with new folder, New Document dialog with template selection, open with, open folder with Pictor, console, paste, and select all
- [x] Ctrl+Z undo for local copy, move, trash/restore, rename, new folder, new document, and compression
- [x] Compression dialog with archive name, TAR/ZIP/encrypted ZIP methods, and password confirmation
- [x] Right-click Extract Here for TAR (including `.tar.xz`) and ZIP archives; select and scroll to the extracted top-level folder
- [x] Drag files and folders onto folder rows to move them (Ctrl-drag copies; external drops copy; confirmation before the operation)
- [ ] Drag and drop onto sidebar locations, other tabs, and split panes
- [x] Copy Path
- [ ] Open Terminal Here
- [x] Basic Properties dialog with name, location, details, permissions, and URI
- [x] Editable permissions dialog with owner/group/other access, recursive enclosed-file updates, and security context
- [ ] Full ownership and extended metadata
- [ ] Thumbnails and previews for supported formats

### Reliability

- [x] Operation window with progress, cancellation, completion confirmation, and Open Destination for copy/move
- [x] Overwrite/skip/keep-both conflict handling
- [x] Cross-filesystem move handling
- [ ] Explicit symlink and permission policy
- [ ] Retry and clear error messages
- [x] File monitoring and safe refresh during external changes (visible folder, debounced, preserves selection and scroll, pauses during editing)
- [x] Async directory enumeration for large folders

### Search

- [x] Filename search in the current location with file-type and modified-date filters
- [x] Content search with case-sensitive, whole-word/partial, and regex options
- [x] Search toggle and Ctrl+F reveal a narrow header search entry; typing runs a debounced search automatically
- [x] Search progress and cancellation for long scans
- [x] Configurable maximum file size for content search
- [x] Search scope selector: current folder, Home, Desktop, Documents, Downloads
- [x] Custom search-folder picker
- [x] Optional Vela-managed local SQLite FTS5 content index
- [x] Explicit opt-in remote content search for the current remote location

### Devices and mounts

- [x] Mount, unmount, and eject drives
- [x] Unmounting a mounted drive leaves its file list and refreshes the sidebar
- [x] Mounted drives in sidebar with optional fstab-mount hiding
- [ ] Removable media handling
- [ ] MTP, camera, and iPhone/AFC devices when GVfs backends are installed

### Accessibility

- [ ] Keyboard access to every primary action
- [ ] Accessible names and descriptions
- [ ] High-contrast support and visible focus
- [ ] No interaction that depends only on color

## Network locations and Nautilus parity

- [x] Other Locations view
- [x] Network view with discovered servers and shares
- [x] Connect to Server for SFTP, SMB/CIFS, FTP, WebDAV/WebDAVS, and NFS
- [x] Saved connections in the sidebar
- [ ] Remote bookmarks and connection editing/removal
- [x] Automatic mount on connect
- [ ] Explicit unmount and reconnect behavior
- [x] Native credential prompts through GtkMountOperation
- [ ] Anonymous/domain/user options and explicit secret-service storage controls
- [ ] Remote indicators, offline state, timeout, and retry messages
- [x] Remote copy/move with progress and cancellation
- [ ] Remote rename, new folder, and delete
- [ ] MTP/camera/iPhone devices as sidebar locations
- [x] URI schemes handled through GIO/GVfs, not custom protocol stacks

See [NETWORKING.md](NETWORKING.md) for the protocol matrix and implementation
requirements.

## Power features

- [ ] Split view
- [ ] Folder tree panel
- [ ] Preview/info panel
- [ ] Batch rename with conflict handling
- [ ] Undo journal for supported file operations
- [ ] Custom context-menu actions, including Open Terminal Here
- [ ] Optional per-folder Git status indicators
- [ ] Configurable shortcuts
- [ ] Per-folder view preferences
- [ ] Optional Projects collection for Git repositories

## Projects / Git repository collection

- [ ] **Projects** sidebar category listing repositories sorted by name
- [ ] Detect repositories by `.git` directory or `.git` file (worktrees)
- [ ] Configurable project roots; optionally include direct children of Home
- [ ] GitHub-remote-only or all-Git-repositories mode
- [ ] Show repository name, full path, and optionally branch/remote without
      requiring network access
- [ ] “Group Git projects from Home” option so Home shows a Projects category
      instead of a flat, overwhelming folder list
- [ ] Real paths remain unchanged; grouping is display-only and all file
      operations still target the original location
- [ ] Refresh asynchronously and cache project metadata; detect new/removed
      repositories without blocking the file view

## Content search and labels

- [x] Search inside plain-text and Markdown files
- [x] Search inside office documents: `.docx`, `.odt`, `.xlsx`
- [x] Result rows with filename, folder path, file type, and highlighted excerpt
- [x] Open results in the default application
- [x] Open Containing Folder from a selected result and select the matching file
- [x] Jump to the match in Sagitta for text-compatible results
- [x] Open PDF results at the matching page in GNOME Papers
- [x] Open office results at the matching page via LibreOffice-to-PDF conversion
- [x] Built-in search engine; no shelling out to `find`/`grep` per query
- [x] User-defined labels, multi-file editing, and label search filtering
- [x] Labels mirrored to LocalSearch desktop tags when available
- [x] Labels shown in file rows and search results
- [x] Filter by file type and modified date
- [x] Scope selector for current folder, common XDG locations, and a custom folder
- [x] Label filter
- [x] Search progress and cancellation
- [x] Remote content search with text, PDF, and office extraction

Design note: prefer the host's local search index when it is available. A
self-contained fallback can use SQLite FTS5 with format-specific text extraction,
but that should not delay filename search.

See [SEARCH.md](SEARCH.md) for the DocSearchPro comparison, extraction adapters,
result model, and integration plan.

## Nextcloud

- [x] Connect to a Nextcloud server without desktop sync
- [x] Import a `.p12/.pfx` bundle or a plain CA file and trust its CA for private-CA Nextcloud servers
- [ ] Show the connection in the sidebar as a remote location
- [ ] Browse, download, upload, and basic remote file management (WebDAV first)
- [ ] Mark remote files and explain network/offline requirements
- [ ] Store credentials in the desktop secret service
- [x] Treat locally synced Nextcloud folders as ordinary local folders and list them in the sidebar
- [ ] Optional application-password/login-flow support later

## Explicit non-goals for the first release

- Content indexing and office-document extraction
- Nextcloud-specific APIs, sync, or conflict resolution
- Batch rename, Git integration, custom actions, and split view
- A new network protocol implementation
