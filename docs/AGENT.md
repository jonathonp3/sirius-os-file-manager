# Agent support

Vela can expose its live file-manager state to agents over a local Unix
socket and through a stdio MCP server. Agents can inspect the current view,
tabs, selection, and bookmarks, change the current location, reveal local
paths, and run read-only file-name or content searches.

This first release is read/navigation-only. It adds no copy, move, trash,
rename, new-folder, compress, permissions, label, or index-mutation tools.

## Requirements

- A Vela window must be open for tool calls. The MCP server lists tools even
  when Vela is closed, but calls return a readable error until a window is
  running. The MCP bridge never launches Vela itself.
- The agent and Vela run as the same user.
- `open_location` for a network scheme can use Vela's normal mount/credential
  flow. That can show the same non-modal prompt the location entry would show,
  and the tool may return before the new location finishes loading.

## Single instance, windows, and socket selection

Vela uses `gio::ApplicationFlags::HANDLES_OPEN` and the application id
`org.siriusos.Vela`, so there is one Vela process per session. Multiple windows
can still be open in that process: a second activation, for example launching
Vela again, creates another window.

The agent service is started once by the primary process and listens on the
fixed path:

```text
$XDG_RUNTIME_DIR/sirius-vela.sock
```

The socket is created with mode `0600`. `SIRIUS_AGENT_SOCKET` overrides the
path for both Vela and the MCP process; set it when running an isolated test
instance. Keep an override path short enough for a Unix socket address (the
usual limit is about 100 bytes). Unlike Columba's `NON_UNIQUE` per-instance
sockets, Vela keeps its existing in-process window registry. One socket
reaches all Vela windows:

- Tools default to the active Vela window. If no window currently has focus,
  they use the most recently created window.
- `list_windows` lists windows with a 0-based `window` index, focus state,
  current location, tab count, and active tab.
- Any tool other than `list_windows` accepts an optional `window` argument to
  target one of those indexes. Window indexes are positional; they can change
  if a window closes, so call `list_windows` again before targeting by index.

A clean application shutdown removes the socket. If a previous process crashed
and left a stale socket, the next start removes it when no listener answers.

## MCP server

Run Vela in MCP mode instead of opening a window:

```bash
vela --mcp
```

The process speaks newline-delimited JSON-RPC 2.0 over standard input/output
using the Model Context Protocol stdio transport. It handles `--mcp` before GTK
initialization, so the bridge works without a display. Configure it as a stdio
MCP server using the Vela executable and the `--mcp` argument. For an AppImage
installation, the same command is:

```bash
/path/to/Vela-<version>.AppImage --mcp
```

The MCP server name is `vela`; tools therefore appear as
`mcp__vela__<tool>` in hosts that use that convention.

The bridge implements the classic MCP handshake:

- `initialize` echoes the requested `protocolVersion`, advertises the `tools`
  capability, and identifies the server as `vela`.
- `tools/list` returns `{ "tools": [...] }`. It does not need a running Vela.
- `tools/call` returns MCP text content containing JSON, with `isError: true`
  and a readable message on failures.
- `server/discover` is rejected promptly with JSON-RPC error `-32601`
  ("Method not found"), so clients such as DeepSeek Harness fall back to the
  classic handshake.
- Tool definitions do not include `outputSchema`.

The bridge connects to `SIRIUS_AGENT_SOCKET`, or to the fixed socket above. It
retries connection for about two seconds so a freshly started window has time
to accept calls. If no Vela window is reachable, the tool call returns an error
instead of starting Vela.

## Tools

All tools return JSON in MCP text content. Errors set `isError` to `true`.
Except for `list_windows`, every tool accepts the optional `window` argument
described above and defaults to the active window.

| Tool | Purpose |
| --- | --- |
| `list_windows` | List open Vela windows with index, focus state, location, tab count, and active tab. |
| `get_view` | Current location (path and URI), list/icon view mode, current UI search state, tab count/active tab, and a selection summary. |
| `get_selection` | Selected items with path, URI, name, kind, hidden state, size, modification time, image state, and labels. An empty selection is a normal result, not an error. |
| `list_tabs` | Tabs with index/id, title, URI, local path when available, active flag, and history position. |
| `activate_tab` | Activate a tab by 0-based `index` or `id` (the same value) and bring its window forward. |
| `open_location` | Navigate the current tab, or a new tab with `new_tab`, to an absolute local directory or a remote URI using Vela's normal navigation path. |
| `reveal_path` | Open the containing folder of an absolute local file or folder, and select that item using Vela's existing reveal path. |
| `search` | Read-only file-name or content search from the current folder or an explicit root. |
| `open_item` | Open a local folder in Vela or a local file in the default application. |
| `get_bookmarks` | Return the label/URI bookmarks loaded in the window. |

### View, selection, and tabs

`get_view` reports the current file as both `path` (null for remote locations)
and `uri`, the visible `list`/`icon` view mode, the tab summary, and a selection
summary. Its `search` field describes only the visible UI search state:
whether the search view is active, the query, mode, options, result count, and
whether a search or debounce is still running. Agent `search` calls do not
enter the search view, so they do not appear there.

`get_selection` reads the real selection from the current file view. Labels
come from the window's loaded label store and are read-only.

Tabs are identified by their 0-based position. `list_tabs` returns both
`index` and `id` with the same value. `activate_tab` requires `index` or `id`;
if both are provided they must match. Tab activation uses the same path as
clicking the tab and updates the real current view.

### Navigation and reveal

`open_location` accepts an absolute local directory path, a `file://` URI, or a
remote URI such as `sftp://`, `smb://`, or `trash:///`. It rejects local files
and missing directories. With `new_tab: true`, it creates a tab through Vela's
normal New Tab path and then navigates it. The window is brought forward.

Remote locations that Vela treats as network mounts use its existing mount
flow; the result reports `mount_started` when navigation will continue after
the mount completes. Other remote URIs use the normal directory loader.

`reveal_path` accepts an absolute local path or `file://` URI and selects the
requested file or folder inside its containing folder. Selection is applied
when the folder's asynchronous load finishes, so the immediate result reports
`selection_pending: true`; call `get_selection` after the load to observe it.
Hidden items cannot be selected while Vela's hidden-file setting is off; the
result includes a warning in that case. `reveal_path` does not support remote
URIs.

### Search

`search` runs Vela's existing file-name/content search without changing the
visible search view. It defaults to the current folder of the target window
and accepts `root` (or its alias `location`) for an explicit absolute local
directory or remote URI. `root` and `location` must agree when both are given.

Supported options:

| Option | Default | Meaning |
| --- | --- | --- |
| `case_sensitive` | `false` | Match case. |
| `whole_word` | `true` | Match whole words. Ignored for regular expressions. |
| `regex` | `false` | Treat the query as a regular expression. |
| `include_hidden` | `false` | Include hidden files and folders. Disables the index path. |
| `filename_only` | `false` | Search file names only. `filenames_only` is an accepted alias. |
| `use_index` | `false` | Query Vela's existing index read-only when the search shape is supported. |
| `file_type` | `all` | One of `all`, `text`, `documents`, `images`, `audio`, `video`, `archives`. |
| `limit` | `50` | Maximum returned results, from 1 to 500. |

Label filters, modified-date filters, size choices, and the UI's remote-search
opt-in are deliberately not exposed in this release. The agent's search is
itself an explicit read-only request, so remote roots use the existing remote
search path with its normal text/PDF/office extraction and size limit.

Each result contains:

- `path`: local path, or null for a remote result;
- `name`, `kind`: Vela's search-hit name and file kind;
- `line`, `page`: Vela's search-hit positions. `page` is meaningful for
  PDF/office results; plain text results report page 1. Filename-only hits
  report null for both;
- `excerpt`: the matching excerpt text;
- `uri`: the location URI.

The result also reports `query`, the search root, effective options,
`index_requested`, `index_used`, `returned`, `limit`, `scanned`, `truncated`,
`timed_out`, `warnings`, and `results`. Searches stop after about 15 seconds
and return partial results with a timeout warning; a timed-out call sets
`isError` and still includes the partial JSON in its content. Invalid regular
expressions, missing or non-directory local roots, unreadable local roots, and
other argument errors are tool errors (`isError: true`). An unreadable remote
root is also a tool error. Traversal/enumeration failures, extraction warnings,
and index falls back are included in `warnings` rather than hidden.

When `use_index` is requested:

- The existing SQLite/FTS index is opened read-only. It is never created,
  updated, or rebuilt by an agent search.
- Only whole-word, case-insensitive, non-regex, non-hidden content searches
  can use it. Other shapes fall back to the normal filesystem search and report
  an `only supports` warning.
- If the index is missing or cannot be read, the search falls back to the
  filesystem and reports an `index was unavailable` warning. It never creates
  or repairs the index.

### Open item and bookmarks

`open_item` accepts an absolute local path or `file://` URI. A directory opens
in Vela's current tab through the normal navigation path; a file is launched in
the default application through GIO, like Open in the file menu. It does not
show an application chooser or other dialog, and it does not accept remote
locations. The result reports the opened kind; a file launch can start an
external application.

`get_bookmarks` returns the label/URI pairs loaded in the target window. It
does not add, remove, or reorder bookmarks.

## Direct control protocol

The socket accepts newline-delimited JSON-RPC 2.0 with these methods:

| Method | Purpose |
| --- | --- |
| `system.hello` | Return app name, version, protocol number, and capabilities. |
| `agent.describe` | Return the server identity and the MCP tool definitions. |
| `agent.call` | Invoke a tool with `{ "name": "...", "arguments": { ... } }` and return an MCP `CallToolResult`. |

This direct protocol is intended for local tooling and tests. The MCP server is
the normal agent-facing interface.

## Safety and scope

- The socket is local to the user, is created with mode `0600`, and is not
  reachable over the network.
- UI reads and navigation are dispatched to the GTK main thread, so tabs,
  selection, and view state stay consistent.
- Long searches snapshot the target window, root, and options on the main
  thread, run on a worker with cancellation, a result cap, and a time limit,
  and wait without blocking the GTK main loop. Search never constructs GTK
  widgets or touches the visible search store from the worker.
- Search results do not enter the visible search view. `get_view` continues to
  report the user's actual UI search state.
- The release exposes no file mutation, label mutation, index mutation,
  clipboard, or undo tools. It does not alter file operations, the D-Bus
  `org.freedesktop.FileManager1` service, or Vela's window model.
- The tools do not open destructive dialogs. `open_location` may use Vela's
  normal network mount flow; `open_item` may launch another application.
- The MCP bridge does not launch Vela. A running Vela window is required for
  tool calls.
