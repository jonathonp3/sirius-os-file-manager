# Vela content search design

## Goal

Content search should be a first-class Vela feature, not a separate command
wrapper: search file contents, show useful per-file results, and let the user
click or double-click a result to open the file. Match options should include
case-insensitive search, case-sensitive search, whole-word/partial matching, and
optional regular expressions.

## Current implementation

The search implementation currently provides:

- Recursive content search in the current folder, Home/Desktop/Documents/Downloads, or a custom folder
- File-name search mode for the same recursive scope
- Case-sensitive, whole-word/partial, and regular-expression toggles
- File-type, modified-date, and maximum-file-size filters
- Label filter backed by Vela's local label store
- Optional Vela-managed SQLite FTS5 index for whole-word, case-insensitive
  content searches; it updates changed files and falls back for unsupported
  modes
- Explicit opt-in remote content search for the current remote location; it
  supports text, PDF, and office files through GIO downloads and extraction
- Text, Markdown, HTML, PDF, ODT, DOCX, XLSX, and legacy DOC extraction
- Streamed result rows with file name, folder path, file type, and highlighted
  match excerpt
- Double-click opens a result in the default application
- Open Containing Folder (selects the file) and explicit Cancel controls
- Open in Sagitta for text-compatible results, passing file, line, query, and
  case/regex options to Sagitta 0.1.7+
- Open PDF results in GNOME Papers at the matching page
- Open office results at the matching page via LibreOffice-to-PDF conversion
- Multi-file label editing, with labels mirrored to LocalSearch desktop tags
  when available
- Labels shown in file rows and search results
- Background worker with progress, cancellation, size limits, binary skipping,
  hidden-file handling, and byte-safe highlighting
- Search helper failures are reported as status warnings

Not yet implemented: importing existing LocalSearch tags into Vela's label
store and viewer-specific match navigation outside PDF and office conversion
paths.

## DocSearchPro as a reference

DocSearchPro demonstrates the useful extraction coverage:

- plain text, Markdown, HTML, logs, config files, scripts, and extensionless text
- PDF through `pdftotext`
- ODT and DOCX through ZIP/XML extraction
- legacy DOC through `antiword`
- case-insensitive/whole-word/partial matching and a system-file mode

It is a good command-line reference, but Vela should not simply invoke it or
duplicate its shell pipeline.

### Gaps to close in Vela

- DocSearchPro prints matching paths; Vela needs structured results with file
  name, full folder path, file type, modified time, and match excerpts.
- Matching terms must be highlighted in the result list.
- Results must be clickable and open in the default application; “Open Containing
  Folder” must also be available.
- Searches need progress, cancellation, concurrency, and limits so the UI stays
  responsive.
- Missing extraction tools need clear fallback/error messages rather than
  silently skipping formats.
- `.xlsx` should be supported in the office-document phase even though
  DocSearchPro does not currently extract it.
- Ignore rules, binary detection, hidden-file handling, symlink policy, and
  remote/large-file opt-ins need to be explicit.

## Search model

### Scopes

- Current folder, recursive
- Selected folders
- Home or a configured search root
- Remote locations only when the user explicitly opts in

Filename search is always available and never waits for content indexing.
Content search is an explicit toggle/mode and defaults to local file systems.

### Matching

- Case-insensitive by default
- Case-sensitive toggle
- Whole-word by default, partial-match option
- Optional regular-expression mode with size/time guards
- Multiple matches per file, capped for display, with the first matches shown in
  the result excerpt

### Safety and limits

- Skip binary files and unreadable files; collect permission errors without
  aborting the whole search
- Skip files above a configurable size limit unless the user overrides it
- Respect hidden-file and ignore-rule preferences
- Do not follow symlinks outside the chosen search scope by default
- Cancellation must interrupt extraction and text scanning promptly
- Local content search only by default; remote content search must be opt-in

## Extraction adapters

| Format | Extraction |
| --- | --- |
| `.txt`, `.md`, `.html`, `.htm`, logs, configs, scripts, no-extension text | direct streaming text scan |
| `.pdf` | `pdftotext`/Poppler adapter, or an embedded PDF extraction crate |
| `.odt` | ZIP + `content.xml` text extraction |
| `.docx` | ZIP + `word/document.xml` text extraction |
| `.xlsx` | ZIP + shared strings and worksheet cell text extraction |
| `.doc` | `antiword` (or LibreOffice conversion) fallback |

Extraction adapters should return plain text plus optional line/offset
information. HTML should strip markup while preserving readable text. Missing
helper programs should be reported in the result/status UI, not treated as a
silent “no matches” result.

## Engine architecture

Search should live in a reusable Rust module (for example
`crates/vela-search`) with a request/event boundary:

```text
SearchRequest { roots, query, match_mode, filters, recursive, limits }
SearchEvent  { Started, FileMatch, Progress, Finished, Cancelled, Error }
```

Implementation guidance:

- Use Rust text-search crates such as `ignore`, `regex`, and
  `grep-searcher`/`grep-matcher` where practical instead of spawning one
  `grep` process per file.
- Run extraction and scanning in worker tasks; stream results back to the UI over
  a channel and throttle progress updates.
- Use a cancellation token and per-file time/size limits.
- Extract text to a bounded representation; never load arbitrarily large
  documents into memory.
- Search result rendering must escape text before applying match highlights with
  Pango markup.
- Keep the search core independent of the GTK widgets so it can be unit-tested
  with temporary directories and fixture files.

An index is optional for the first content-search release. On-demand search is
simpler and always current. Later, Vela can use the desktop local-search service
when available, or add an opt-in SQLite FTS5 index with the same extraction
adapters. Do not require a background indexer for filename search or basic
content search.

## Result UI

Each result row should show:

- File name
- Folder path
- File type
- Match excerpt with matched words highlighted
- Optional line number and multiple-match count for text files

Actions:

- Click/double-click to open in the default application
- Open containing folder
- Copy path
- For text/Markdown, optionally open Vela’s preview pane at the match
- Where a viewer supports it, jump to the match; otherwise open the file

Sagitta integration can later add an “open at line/offset” command-line or
single-instance action so a text result can jump precisely to the match.

## Acceptance criteria

- Searching a folder for a word returns text and Markdown files with highlighted
  excerpts and clickable results.
- Searching recursively finds `.docx`, `.odt`, `.xlsx`, and `.pdf` content when
  the corresponding extractors are available.
- Clicking a text result opens it in the default editor; Open Containing Folder
  selects the file’s directory.
- Cancellation stops a long recursive search promptly and leaves completed
  results usable.
- A missing PDF/DOC helper produces an explicit message rather than a false
  “nothing found” result.
