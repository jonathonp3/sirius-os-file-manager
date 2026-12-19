# Vela networking design

Vela should get Nautilus-style network locations through **GIO/GVfs**, not by
implementing SMB, SFTP, FTP, WebDAV, or NFS itself. This keeps local and remote
files behind one `gio::File` API and makes mount/credential behavior match the
desktop.

## User-facing behavior

### Locations

- Sidebar: **Other Locations** includes computer, network, mounted drives, and
  removable devices.
- Sidebar: **Network** browses GVfs network locations.
- Bookmarks and saved connections can point at local paths or remote URIs.
- Remote locations show a network/remote indicator and their mount state.
- Disconnected/offline locations show a clear message and a reconnect action.

### Connect to Server

The connection dialog accepts separate protocol, server/IP, username, port, and
path fields, and also accepts a full URI. Supported schemes:

```text
sftp://[user@]host[:port]/path
smb://[domain;][user@]host/share
ftp://[user@]host/path
dav://[user@]host/path
davs://[user@]host/path
nfs://host:/path
```

The available schemes depend on installed GVfs backends. Credentials are
requested through `GMountOperation`; saved credentials use the desktop secret
service and must never be written to Vela's settings in plain text.

## Protocol and device matrix

| Location type | URI / API | Host provider |
| --- | --- | --- |
| SSH/SFTP | `sftp://` | `gvfs` |
| SMB/CIFS | `smb://` | `gvfs-smb` |
| FTP | `ftp://` | `gvfs` |
| WebDAV | `dav://`, `davs://` | `gvfs` |
| HTTP/HTTPS | `http://`, `https://` | `gvfs` (read-only browsing where supported) |
| NFS | `nfs://` | `gvfs-nfs` (optional package) |
| Network discovery | `network:///` | `gvfs` network/dnssd/wsdd/smb-browse backends |
| MTP devices | device URI | `gvfs-mtp` |
| Cameras | device URI | `gvfs-gphoto2` |
| iPhone/AFC | device URI | `gvfs-afc` |

The UI must detect which backends are actually installed and disable unsupported
connection types instead of failing after the user has entered credentials.

## Implementation requirements

- Use `gio::File` for every local and remote path. Do not branch the file model
  on whether a location is local unless an operation needs a specific capability.
- Use `GFile::mount_enclosing_volume()` with `GMountOperation` for network mounts.
  Connect the operation's username/password/domain/anonymous handlers and show a
  native authentication dialog.
- Use `GVolumeMonitor` for drive, mount, and device changes; keep the sidebar and
  file views updated from its signals.
- Use `GFileMonitor` for local and mounted-location refreshes.
- Use `GFileEnumerator` and `GFileInfo` attributes for directory listings; keep
  expensive metadata queries lazy.
- Use `GFile::copy`, `GFile::move`, `GFile::delete`, and trash APIs from a worker
  operation with cancellation and progress.
- Show remote operations distinctly: network speed/activity, cancellation,
  timeout, retry, offline state, and partial-completion summaries.
- For mountable locations, offer mount, unmount, eject, and reconnect actions.
  Never hide a disconnected location without explaining how to reconnect it.
- Use GVfs/secret-service credential handling. Never log passwords, tokens, or
  full connection URLs with embedded credentials.
- For WebDAV/Nextcloud URLs, validate that TLS is enabled by default. Do not add
  an insecure certificate bypass to the first release.

## Nextcloud

Vela lists the local sync folders configured by Nextcloud Desktop, and also
provides a **Connect to Nextcloud** flow for using WebDAV without the desktop
client.

The first Nextcloud implementation should be a **WebDAV remote location**:

```text
davs://cloud.example/remote.php/dav/files/USER/
```

That provides browse, download, upload, rename, delete, and basic folder
management without a desktop sync client. Use an app password or a later
login-flow token stored in the secret service. GVfs credential prompts are
non-modal so the user can switch to a password manager while entering them.

For servers using a private CA, **Connect to Server → Nextcloud** can import a
`.p12`/`.pfx` bundle or a plain CA `.crt`/`.cer`/`.pem`. Vela extracts the CA
certificate when needed and adds it to the system trust store through PolicyKit;
this requires administrator authentication. GVfs does not use the bundle's
client certificate, but the imported CA lets GVfs validate the server
certificate for the direct WebDAV connection.

Nextcloud-specific OAuth, OCS API features, shares/comments, and sync conflict
logic should come after WebDAV file management is reliable. Folders already
synced by the official Nextcloud client remain normal local folders; Vela should
not parse or synchronize the client's internal state.

## Acceptance scenarios

1. Connect to an SFTP server with password authentication; authenticate through
   the mount dialog; the mount appears in Other Locations; browse and copy a file
   with visible progress and cancellation.
2. Discover an SMB share on the local network; authenticate with domain/user
   credentials; mount, browse, unmount, and reconnect after restart.
3. Mount WebDAV over HTTPS; verify remote indicator, offline error, and retry.
4. Connect to a Nextcloud WebDAV root using an app password; browse, download,
   upload, rename, and delete a file.
5. Restart Vela with a saved network bookmark; it should not expose credentials
   in settings and should reconnect only when needed.
6. Attach an MTP device; it appears in the sidebar, can be browsed, and can be
   unmounted without touching unrelated mounts.
