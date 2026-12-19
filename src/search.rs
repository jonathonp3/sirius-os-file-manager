use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::{SystemTime, UNIX_EPOCH};

use gtk4::gio;
use gtk4::gio::prelude::*;
use regex::{Regex, RegexBuilder};

use crate::index::SearchIndex;
use walkdir::WalkDir;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileTypeFilter {
    All,
    TextAndCode,
    Documents,
    Images,
    Audio,
    Video,
    Archives,
}

impl Default for FileTypeFilter {
    fn default() -> Self {
        Self::All
    }
}

#[derive(Clone, Debug)]
pub struct SearchOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
    pub include_hidden: bool,
    pub max_file_size: u64,
    pub filenames_only: bool,
    pub file_type: FileTypeFilter,
    pub modified_within_secs: Option<u64>,
    pub required_label: Option<String>,
    pub file_labels: BTreeMap<PathBuf, Vec<String>>,
    pub use_index: bool,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            case_sensitive: false,
            whole_word: true,
            regex: false,
            include_hidden: false,
            max_file_size: 8 * 1024 * 1024,
            filenames_only: false,
            file_type: FileTypeFilter::All,
            modified_within_secs: None,
            required_label: None,
            file_labels: BTreeMap::new(),
            use_index: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct SearchHit {
    pub path: PathBuf,
    pub name: String,
    pub parent: String,
    pub kind: String,
    pub excerpt: String,
    pub excerpt_markup: String,
    pub line: Option<usize>,
    pub page: Option<usize>,
    pub labels: Vec<String>,
    pub uri: Option<String>,
}

#[derive(Debug)]
pub enum SearchEvent {
    Hit(SearchHit),
    Progress {
        scanned: usize,
        hits: usize,
    },
    Finished {
        scanned: usize,
        hits: usize,
        cancelled: bool,
        warnings: Vec<String>,
    },
}

pub fn spawn_search(
    root: PathBuf,
    query: String,
    options: SearchOptions,
    cancel: Arc<AtomicBool>,
    sender: Sender<SearchEvent>,
) -> Result<(), String> {
    let pattern = build_pattern(&query, &options);
    let regex = RegexBuilder::new(&pattern)
        .case_insensitive(!options.case_sensitive)
        .build()
        .map_err(|error| format!("Invalid search expression: {error}"))?;
    let index_mode = options.use_index
        && options.whole_word
        && !options.case_sensitive
        && !options.regex
        && !options.filenames_only
        && !options.include_hidden;
    let index_query = query.clone();
    std::thread::spawn(move || {
        if index_mode
            && run_indexed_search(
                &root,
                &regex,
                &index_query,
                &options,
                cancel.clone(),
                sender.clone(),
            )
            .is_ok()
        {
            return;
        }
        run_search(&root, &regex, options, cancel, sender);
    });
    Ok(())
}

fn build_pattern(query: &str, options: &SearchOptions) -> String {
    let pattern = if options.regex {
        query.to_string()
    } else {
        regex::escape(query)
    };
    if options.whole_word && !options.regex {
        format!(r"\b(?:{pattern})\b")
    } else {
        pattern
    }
}

fn run_search(
    root: &Path,
    regex: &Regex,
    options: SearchOptions,
    cancel: Arc<AtomicBool>,
    sender: Sender<SearchEvent>,
) {
    let mut scanned = 0usize;
    let mut hits = 0usize;
    let mut warnings = HashSet::new();

    let entries = WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| options.include_hidden || !is_hidden(entry.path()));

    for entry in entries.filter_map(Result::ok) {
        if cancel.load(Ordering::Relaxed) {
            let _ = sender.send(SearchEvent::Finished {
                scanned,
                hits,
                cancelled: true,
                warnings: warnings.into_iter().collect(),
            });
            return;
        }
        if !entry.file_type().is_file() {
            continue;
        }
        scanned += 1;
        if scanned % 100 == 0 {
            let _ = sender.send(SearchEvent::Progress { scanned, hits });
        }
        let path = entry.path();
        if let Some(required) = options.required_label.as_deref() {
            let labelled = options.file_labels.get(path).is_some_and(|labels| {
                labels
                    .iter()
                    .any(|label| label.eq_ignore_ascii_case(required))
            });
            if !labelled {
                continue;
            }
        }
        if !matches_type_filter(path, options.file_type) {
            continue;
        }
        let metadata = entry.metadata().ok();
        if let Some(limit) = options.modified_within_secs {
            let Some(modified) = metadata
                .as_ref()
                .and_then(|metadata| metadata.modified().ok())
            else {
                continue;
            };
            let Ok(age) = modified.elapsed() else {
                continue;
            };
            if age.as_secs() > limit {
                continue;
            }
        }
        let Some(name) = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
        else {
            continue;
        };
        let parent = path
            .parent()
            .map(|parent| parent.display().to_string())
            .unwrap_or_default();
        let kind = kind_for_path(path);
        let labels = options.file_labels.get(path).cloned().unwrap_or_default();
        if options.filenames_only {
            if regex.is_match(&name) {
                hits += 1;
                let _ = sender.send(SearchEvent::Hit(SearchHit {
                    path: path.to_path_buf(),
                    name: name.clone(),
                    parent,
                    kind,
                    excerpt: name.clone(),
                    excerpt_markup: markup_for_matches(&name, regex),
                    line: None,
                    page: None,
                    labels: labels.clone(),
                    uri: None,
                }));
            }
            continue;
        }
        if metadata.map(|metadata| metadata.len()).unwrap_or(0) > options.max_file_size {
            continue;
        }
        match extract_text(path) {
            Ok(Some(text)) => {
                if let Some((excerpt, excerpt_markup, line, page)) = find_match(&text, regex) {
                    hits += 1;
                    let _ = sender.send(SearchEvent::Hit(SearchHit {
                        path: path.to_path_buf(),
                        name,
                        parent,
                        kind,
                        excerpt,
                        excerpt_markup,
                        line: Some(line),
                        page: Some(page),
                        labels: labels.clone(),
                        uri: None,
                    }));
                }
            }
            Ok(None) => {}
            Err(warning) => {
                warnings.insert(warning);
            }
        }
    }

    let _ = sender.send(SearchEvent::Finished {
        scanned,
        hits,
        cancelled: false,
        warnings: warnings.into_iter().collect(),
    });
}

fn run_indexed_search(
    root: &Path,
    regex: &Regex,
    query: &str,
    options: &SearchOptions,
    cancel: Arc<AtomicBool>,
    sender: Sender<SearchEvent>,
) -> Result<(), String> {
    let mut index = SearchIndex::open()?;
    let mut index_progress = |scanned: usize| {
        let _ = sender.send(SearchEvent::Progress { scanned, hits: 0 });
    };
    index.update(root, options.max_file_size, &cancel, &mut index_progress)?;
    if cancel.load(Ordering::Relaxed) {
        let _ = sender.send(SearchEvent::Finished {
            scanned: 0,
            hits: 0,
            cancelled: true,
            warnings: Vec::new(),
        });
        return Ok(());
    }
    let documents = index.search(query)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let mut scanned = 0usize;
    let mut hits = 0usize;
    for document in documents {
        if cancel.load(Ordering::Relaxed) {
            let _ = sender.send(SearchEvent::Finished {
                scanned,
                hits,
                cancelled: true,
                warnings: Vec::new(),
            });
            return Ok(());
        }
        scanned += 1;
        if !document.path.starts_with(root) {
            continue;
        }
        if let Some(required) = options.required_label.as_deref() {
            let labelled = options
                .file_labels
                .get(&document.path)
                .is_some_and(|labels| {
                    labels
                        .iter()
                        .any(|label| label.eq_ignore_ascii_case(required))
                });
            if !labelled {
                continue;
            }
        }
        if !matches_type_filter(&document.path, options.file_type) {
            continue;
        }
        if document.size > options.max_file_size {
            continue;
        }
        if let Some(limit) = options.modified_within_secs {
            if now.saturating_sub(document.modified) > limit {
                continue;
            }
        }
        if let Some((excerpt, excerpt_markup, line, page)) = find_match(&document.content, regex) {
            hits += 1;
            let labels = options
                .file_labels
                .get(&document.path)
                .cloned()
                .unwrap_or_default();
            let _ = sender.send(SearchEvent::Hit(SearchHit {
                path: document.path,
                name: document.name,
                parent: document.parent,
                kind: document.kind,
                excerpt,
                excerpt_markup,
                line: Some(line),
                page: Some(page),
                labels,
                uri: None,
            }));
        }
    }
    let _ = sender.send(SearchEvent::Finished {
        scanned,
        hits,
        cancelled: false,
        warnings: Vec::new(),
    });
    Ok(())
}

pub(crate) fn find_page_in_pdf(
    path: &Path,
    query: &str,
    options: &SearchOptions,
) -> Result<usize, String> {
    let pattern = build_pattern(query, options);
    let regex = RegexBuilder::new(&pattern)
        .case_insensitive(!options.case_sensitive)
        .build()
        .map_err(|error| format!("Invalid search expression: {error}"))?;
    let text = extract_text(path)?
        .ok_or_else(|| "Could not extract text from the converted PDF".to_string())?;
    Ok(find_match(&text, &regex)
        .map(|(_, _, _, page)| page)
        .unwrap_or(1))
}

pub fn spawn_remote_search(
    root_uri: String,
    query: String,
    options: SearchOptions,
    cancel: Arc<AtomicBool>,
    sender: Sender<SearchEvent>,
) -> Result<(), String> {
    let pattern = build_pattern(&query, &options);
    let regex = RegexBuilder::new(&pattern)
        .case_insensitive(!options.case_sensitive)
        .build()
        .map_err(|error| format!("Invalid search expression: {error}"))?;
    std::thread::spawn(move || run_remote_search(&root_uri, &regex, &options, cancel, sender));
    Ok(())
}

fn run_remote_search(
    root_uri: &str,
    regex: &Regex,
    options: &SearchOptions,
    cancel: Arc<AtomicBool>,
    sender: Sender<SearchEvent>,
) {
    let root = gio::File::for_uri(root_uri);
    let mut directories = vec![root];
    let mut scanned = 0usize;
    let mut hits = 0usize;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let attributes = "standard::name,standard::display-name,standard::type,standard::is-hidden,standard::size,time::modified";

    while let Some(directory) = directories.pop() {
        if cancel.load(Ordering::Relaxed) {
            let _ = sender.send(SearchEvent::Finished {
                scanned,
                hits,
                cancelled: true,
                warnings: Vec::new(),
            });
            return;
        }
        let Ok(enumerator) = directory.enumerate_children(
            attributes,
            gio::FileQueryInfoFlags::NONE,
            gio::Cancellable::NONE,
        ) else {
            continue;
        };
        for info in enumerator {
            if cancel.load(Ordering::Relaxed) {
                let _ = sender.send(SearchEvent::Finished {
                    scanned,
                    hits,
                    cancelled: true,
                    warnings: Vec::new(),
                });
                return;
            }
            let Ok(info) = info else {
                continue;
            };
            if !options.include_hidden && info.is_hidden() {
                continue;
            }
            let child = directory.resolve_relative_path(info.name());
            if info.file_type() == gio::FileType::Directory {
                directories.push(child);
                continue;
            }
            scanned += 1;
            if scanned % 100 == 0 {
                let _ = sender.send(SearchEvent::Progress { scanned, hits });
            }
            let name = info.display_name().to_string();
            if let Some(required) = options.required_label.as_deref() {
                if !required.is_empty() {
                    continue;
                }
            }
            if !matches_type_filter(Path::new(&name), options.file_type) {
                continue;
            }
            if let Some(limit) = options.modified_within_secs {
                let Some(modified) = info
                    .modification_date_time()
                    .map(|date_time| date_time.to_unix())
                else {
                    continue;
                };
                if now.saturating_sub(modified) > limit as i64 {
                    continue;
                }
            }
            let kind = kind_for_path(Path::new(&name));
            let parent = directory.uri().to_string();
            let uri = child.uri().to_string();
            let labels = Vec::new();
            if options.filenames_only {
                if regex.is_match(&name) {
                    hits += 1;
                    let _ = sender.send(SearchEvent::Hit(SearchHit {
                        path: PathBuf::from(&uri),
                        name: name.clone(),
                        parent,
                        kind,
                        excerpt: name.clone(),
                        excerpt_markup: markup_for_matches(&name, regex),
                        line: None,
                        page: None,
                        labels,
                        uri: Some(uri),
                    }));
                }
                continue;
            }
            if info.size() < 0 || info.size() as u64 > options.max_file_size {
                continue;
            }
            let Some(text) = read_remote_text(&child, &name) else {
                continue;
            };
            if let Some((excerpt, excerpt_markup, line, page)) = find_match(&text, regex) {
                hits += 1;
                let _ = sender.send(SearchEvent::Hit(SearchHit {
                    path: PathBuf::from(&uri),
                    name,
                    parent,
                    kind,
                    excerpt,
                    excerpt_markup,
                    line: Some(line),
                    page: Some(page),
                    labels,
                    uri: Some(uri),
                }));
            }
        }
    }

    let _ = sender.send(SearchEvent::Finished {
        scanned,
        hits,
        cancelled: false,
        warnings: Vec::new(),
    });
}

fn read_remote_text(file: &gio::File, name: &str) -> Option<String> {
    let extension = Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| extension.to_ascii_lowercase())
        .unwrap_or_default();
    let is_html = matches!(extension.as_str(), "html" | "htm");
    let is_text = matches!(
        extension.as_str(),
        "txt"
            | "md"
            | "markdown"
            | "html"
            | "htm"
            | "json"
            | "yaml"
            | "yml"
            | "toml"
            | "ini"
            | "conf"
            | "cfg"
            | "log"
            | "sh"
            | "bash"
            | "zsh"
            | "py"
            | "rs"
            | "js"
            | "ts"
            | "tsx"
            | "jsx"
            | "css"
            | "xml"
            | ""
    );
    let is_document = matches!(extension.as_str(), "pdf" | "odt" | "docx" | "xlsx" | "doc");
    if !is_text && !is_document {
        return None;
    }
    let (contents, _) = file.load_contents(gio::Cancellable::NONE).ok()?;
    if is_document {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let directory =
            std::env::temp_dir().join(format!("vela-remote-{}-{timestamp}", std::process::id()));
        fs::create_dir_all(&directory).ok()?;
        let path = directory.join(format!("remote.{extension}"));
        if fs::write(&path, contents.as_ref()).is_err() {
            let _ = fs::remove_dir_all(&directory);
            return None;
        }
        let text = extract_text(&path).ok().flatten();
        let _ = fs::remove_dir_all(&directory);
        return text;
    }
    let bytes = contents.to_vec();
    if bytes.iter().take(8192).any(|byte| *byte == 0) {
        return None;
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Some(if is_html {
        strip_markup_text(&text)
    } else {
        text
    })
}

fn is_hidden(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with('.'))
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| extension.to_ascii_lowercase())
        .unwrap_or_default()
}

fn matches_type_filter(path: &Path, filter: FileTypeFilter) -> bool {
    if filter == FileTypeFilter::All {
        return true;
    }
    let extension = extension(path);
    match filter {
        FileTypeFilter::All => true,
        FileTypeFilter::TextAndCode => matches!(
            extension.as_str(),
            "txt"
                | "md"
                | "markdown"
                | "html"
                | "htm"
                | "json"
                | "yaml"
                | "yml"
                | "toml"
                | "ini"
                | "conf"
                | "cfg"
                | "log"
                | "sh"
                | "bash"
                | "zsh"
                | "py"
                | "rs"
                | "js"
                | "ts"
                | "tsx"
                | "jsx"
                | "css"
                | "xml"
                | ""
        ),
        FileTypeFilter::Documents => {
            matches!(extension.as_str(), "pdf" | "odt" | "docx" | "xlsx" | "doc")
        }
        FileTypeFilter::Images => matches!(
            extension.as_str(),
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tiff" | "svg" | "heic" | "avif"
        ),
        FileTypeFilter::Audio => matches!(
            extension.as_str(),
            "mp3" | "flac" | "ogg" | "opus" | "wav" | "m4a" | "aac"
        ),
        FileTypeFilter::Video => {
            matches!(
                extension.as_str(),
                "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v"
            )
        }
        FileTypeFilter::Archives => matches!(
            extension.as_str(),
            "zip" | "7z" | "tar" | "gz" | "xz" | "zst" | "rar" | "bz2"
        ),
    }
}

pub(crate) fn kind_for_path(path: &Path) -> String {
    let extension = extension(path);
    match extension.as_str() {
        "pdf" => "PDF document",
        "odt" => "ODT document",
        "docx" => "DOCX document",
        "xlsx" => "XLSX spreadsheet",
        "doc" => "DOC document",
        "md" | "markdown" => "Markdown document",
        "html" | "htm" => "HTML document",
        "txt" => "Text file",
        "" => "Text file",
        "json" => "JSON file",
        "yaml" | "yml" => "YAML file",
        "toml" => "TOML file",
        "rs" => "Rust source",
        "py" => "Python source",
        "sh" | "bash" | "zsh" => "Shell script",
        "js" => "JavaScript source",
        "ts" => "TypeScript source",
        "css" => "CSS stylesheet",
        "xml" => "XML file",
        "log" => "Log file",
        _ => "File",
    }
    .to_string()
}

pub(crate) fn extract_text(path: &Path) -> Result<Option<String>, String> {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| extension.to_ascii_lowercase())
        .unwrap_or_default();

    match extension.as_str() {
        "txt" | "md" | "markdown" | "json" | "yaml" | "yml" | "toml" | "ini" | "conf" | "cfg"
        | "log" | "sh" | "bash" | "zsh" | "py" | "rs" | "js" | "ts" | "tsx" | "jsx" | "css"
        | "xml" | "" => read_text_file(path, false),
        "html" | "htm" => read_text_file(path, true),
        "pdf" => extract_pdf(path).map(Some),
        "odt" => extract_zip_entry(path, "content.xml").map(Some),
        "docx" => extract_zip_entry(path, "word/document.xml").map(Some),
        "xlsx" => extract_xlsx(path).map(Some),
        "doc" => extract_doc(path).map(Some),
        _ => Ok(None),
    }
}

fn read_text_file(path: &Path, strip_markup: bool) -> Result<Option<String>, String> {
    let bytes = fs::read(path).map_err(|error| format!("could not read file: {error}"))?;
    if bytes.iter().take(8192).any(|byte| *byte == 0) {
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Ok(Some(if strip_markup {
        strip_markup_text(&text)
    } else {
        text
    }))
}

fn extract_pdf(path: &Path) -> Result<String, String> {
    let output = Command::new("pdftotext")
        .arg("-q")
        .arg("-enc")
        .arg("UTF-8")
        .arg(path)
        .arg("-")
        .output()
        .map_err(|error| format!("pdftotext unavailable: {error}"))?;
    if !output.status.success() {
        return Err("pdftotext failed".to_string());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn extract_doc(path: &Path) -> Result<String, String> {
    let output = Command::new("antiword")
        .arg(path)
        .output()
        .map_err(|error| format!("antiword unavailable: {error}"))?;
    if !output.status.success() {
        return Err("antiword failed".to_string());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn extract_zip_entry(path: &Path, entry: &str) -> Result<String, String> {
    let output = Command::new("unzip")
        .arg("-p")
        .arg(path)
        .arg(entry)
        .output()
        .map_err(|error| format!("unzip unavailable: {error}"))?;
    if !output.status.success() {
        return Err(format!("could not extract {entry} from archive"));
    }
    Ok(strip_markup_text(&String::from_utf8_lossy(&output.stdout)))
}

fn extract_xlsx(path: &Path) -> Result<String, String> {
    let listing = Command::new("unzip")
        .arg("-Z1")
        .arg(path)
        .output()
        .map_err(|error| format!("unzip unavailable: {error}"))?;
    if !listing.status.success() {
        return Err("could not inspect xlsx archive".to_string());
    }
    let names = String::from_utf8_lossy(&listing.stdout);
    let mut text = String::new();
    for name in names.lines() {
        if name == "xl/sharedStrings.xml" || name.starts_with("xl/worksheets/sheet") {
            let output = Command::new("unzip")
                .arg("-p")
                .arg(path)
                .arg(name)
                .output()
                .map_err(|error| format!("unzip unavailable: {error}"))?;
            if output.status.success() {
                text.push_str(&strip_markup_text(&String::from_utf8_lossy(&output.stdout)));
                text.push('\n');
            }
        }
    }
    Ok(text)
}

fn strip_markup_text(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut in_tag = false;
    for character in input.chars() {
        if character == '<' {
            in_tag = true;
        } else if character == '>' {
            in_tag = false;
            output.push(' ');
        } else if !in_tag {
            output.push(character);
        }
    }
    output
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
}

fn find_match(text: &str, regex: &Regex) -> Option<(String, String, usize, usize)> {
    let mut line_offset = 0usize;
    for (index, line) in text.lines().enumerate() {
        if let Some(matched) = regex.find(line) {
            let mut start = matched.start().saturating_sub(80);
            while !line.is_char_boundary(start) {
                start -= 1;
            }
            let mut end = (matched.end() + 160).min(line.len());
            while !line.is_char_boundary(end) {
                end += 1;
            }
            let snippet = line[start..end].trim();
            if snippet.is_empty() {
                line_offset += line.len() + 1;
                continue;
            }
            let page = 1 + text[..line_offset + matched.start()]
                .matches('\x0c')
                .count();
            return Some((
                snippet.to_string(),
                markup_for_matches(snippet, regex),
                index + 1,
                page,
            ));
        }
        line_offset += line.len() + 1;
    }
    None
}

fn markup_for_matches(snippet: &str, regex: &Regex) -> String {
    let mut output = String::new();
    let mut last = 0;
    for matched in regex.find_iter(snippet) {
        output.push_str(&escape_markup(&snippet[last..matched.start()]));
        output.push_str("<b>");
        output.push_str(&escape_markup(&snippet[matched.start()..matched.end()]));
        output.push_str("</b>");
        last = matched.end();
    }
    output.push_str(&escape_markup(&snippet[last..]));
    output
}

fn escape_markup(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    for character in input.chars() {
        match character {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            _ => output.push(character),
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_fixture() -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("vela-search-test-{}-{nonce}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn strips_html_markup_and_entities() {
        assert_eq!(
            strip_markup_text("<p>A &amp; B</p><p>next</p>"),
            " A & B  next "
        );
    }

    #[test]
    fn finds_a_text_match_with_highlight() {
        let root = temp_fixture();
        fs::write(root.join("notes.txt"), "The needle is here.\n").unwrap();
        let options = SearchOptions {
            whole_word: false,
            ..SearchOptions::default()
        };
        let pattern = build_pattern("needle", &options);
        let regex = RegexBuilder::new(&pattern)
            .case_insensitive(!options.case_sensitive)
            .build()
            .unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        run_search(
            &root,
            &regex,
            options,
            Arc::new(AtomicBool::new(false)),
            sender,
        );
        let mut hits = Vec::new();
        for event in receiver {
            if let SearchEvent::Hit(hit) = event {
                hits.push(hit);
            }
        }
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "notes.txt");
        assert!(hits[0].excerpt_markup.contains("<b>needle</b>"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cancellation_reports_cancelled() {
        let root = temp_fixture();
        let (sender, receiver) = std::sync::mpsc::channel();
        let regex = RegexBuilder::new("needle").build().unwrap();
        run_search(
            &root,
            &regex,
            SearchOptions::default(),
            Arc::new(AtomicBool::new(true)),
            sender,
        );
        let cancelled = receiver.into_iter().any(|event| {
            matches!(
                event,
                SearchEvent::Finished {
                    cancelled: true,
                    ..
                }
            )
        });
        assert!(cancelled);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn filename_search_matches_names_without_extracting_contents() {
        let root = temp_fixture();
        fs::write(root.join("needle.txt"), "unrelated contents\n").unwrap();
        fs::write(root.join("other.txt"), "needle in contents only\n").unwrap();
        let options = SearchOptions {
            whole_word: false,
            filenames_only: true,
            ..SearchOptions::default()
        };
        let pattern = build_pattern("needle", &options);
        let regex = RegexBuilder::new(&pattern)
            .case_insensitive(!options.case_sensitive)
            .build()
            .unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        run_search(
            &root,
            &regex,
            options,
            Arc::new(AtomicBool::new(false)),
            sender,
        );
        let hits: Vec<SearchHit> = receiver
            .into_iter()
            .filter_map(|event| match event {
                SearchEvent::Hit(hit) => Some(hit),
                _ => None,
            })
            .collect();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "needle.txt");
        assert!(hits[0].line.is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn file_type_filter_matches_expected_groups() {
        assert!(matches_type_filter(
            Path::new("notes.md"),
            FileTypeFilter::TextAndCode
        ));
        assert!(matches_type_filter(
            Path::new("report.docx"),
            FileTypeFilter::Documents
        ));
        assert!(!matches_type_filter(
            Path::new("song.mp3"),
            FileTypeFilter::Documents
        ));
        assert!(matches_type_filter(
            Path::new("archive.tar.gz"),
            FileTypeFilter::Archives
        ));
    }

    #[test]
    fn content_search_respects_the_size_limit() {
        let root = temp_fixture();
        fs::write(root.join("big.txt"), "needle plus more content\n").unwrap();
        let options = SearchOptions {
            whole_word: false,
            max_file_size: 4,
            ..SearchOptions::default()
        };
        let pattern = build_pattern("needle", &options);
        let regex = RegexBuilder::new(&pattern)
            .case_insensitive(!options.case_sensitive)
            .build()
            .unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        run_search(
            &root,
            &regex,
            options,
            Arc::new(AtomicBool::new(false)),
            sender,
        );
        assert!(
            !receiver
                .into_iter()
                .any(|event| matches!(event, SearchEvent::Hit(_)))
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn required_label_filters_search_results() {
        let root = temp_fixture();
        let labelled = root.join("labelled.txt");
        let unlabelled = root.join("unlabelled.txt");
        fs::write(&labelled, "needle here\n").unwrap();
        fs::write(&unlabelled, "needle here too\n").unwrap();
        let mut options = SearchOptions {
            whole_word: false,
            required_label: Some("work".to_string()),
            ..SearchOptions::default()
        };
        options
            .file_labels
            .insert(labelled.clone(), vec!["work".to_string()]);
        let pattern = build_pattern("needle", &options);
        let regex = RegexBuilder::new(&pattern)
            .case_insensitive(!options.case_sensitive)
            .build()
            .unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        run_search(
            &root,
            &regex,
            options,
            Arc::new(AtomicBool::new(false)),
            sender,
        );
        let hits: Vec<SearchHit> = receiver
            .into_iter()
            .filter_map(|event| match event {
                SearchEvent::Hit(hit) => Some(hit),
                _ => None,
            })
            .collect();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, labelled);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn remote_search_finds_text_in_file_uri() {
        let root = temp_fixture();
        fs::write(root.join("remote.txt"), "remote needle content\n").unwrap();
        let uri = gio::File::for_path(&root).uri().to_string();
        let options = SearchOptions {
            whole_word: false,
            ..SearchOptions::default()
        };
        let (sender, receiver) = std::sync::mpsc::channel();
        spawn_remote_search(
            uri,
            "needle".to_string(),
            options,
            Arc::new(AtomicBool::new(false)),
            sender,
        )
        .unwrap();
        let hits: Vec<SearchHit> = receiver
            .into_iter()
            .filter_map(|event| match event {
                SearchEvent::Hit(hit) => Some(hit),
                _ => None,
            })
            .collect();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].uri.is_some());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn finds_pdf_page_from_form_feed() {
        let text = "page one\n\x0cpage two needle\n";
        let regex = RegexBuilder::new("needle").build().unwrap();
        let (_, _, line, page) = find_match(text, &regex).unwrap();
        assert_eq!(line, 2);
        assert_eq!(page, 2);
    }
}
