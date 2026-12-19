use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

use regex::{Regex, RegexBuilder};
use walkdir::WalkDir;

#[derive(Clone, Debug)]
pub struct SearchOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
    pub include_hidden: bool,
    pub max_file_size: u64,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            case_sensitive: false,
            whole_word: true,
            regex: false,
            include_hidden: false,
            max_file_size: 8 * 1024 * 1024,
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
    std::thread::spawn(move || run_search(&root, &regex, options, cancel, sender));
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
        if entry.metadata().map(|metadata| metadata.len()).unwrap_or(0) > options.max_file_size {
            continue;
        }
        match extract_text(path) {
            Ok(Some(text)) => {
                if let Some((excerpt, excerpt_markup)) = find_match(&text, regex) {
                    hits += 1;
                    let name = path
                        .file_name()
                        .map(|name| name.to_string_lossy().to_string())
                        .unwrap_or_else(|| path.display().to_string());
                    let parent = path
                        .parent()
                        .map(|parent| parent.display().to_string())
                        .unwrap_or_default();
                    let kind = kind_for_path(path);
                    let _ = sender.send(SearchEvent::Hit(SearchHit {
                        path: path.to_path_buf(),
                        name,
                        parent,
                        kind,
                        excerpt,
                        excerpt_markup,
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

fn is_hidden(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with('.'))
}

fn kind_for_path(path: &Path) -> String {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| extension.to_ascii_lowercase())
        .unwrap_or_default();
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

fn extract_text(path: &Path) -> Result<Option<String>, String> {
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

fn find_match(text: &str, regex: &Regex) -> Option<(String, String)> {
    for line in text.lines() {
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
                continue;
            }
            return Some((snippet.to_string(), markup_for_matches(snippet, regex)));
        }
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
}
