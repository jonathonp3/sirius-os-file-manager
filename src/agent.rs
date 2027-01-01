use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use serde_json::{Value, json};

use crate::search::{self, FileTypeFilter, SearchHit, SearchOptions, SearchReport};
use crate::{AppState, file_from_text, needs_network_mount, window_states};

const APP_NAME: &str = "vela";
const JSON_RPC_VERSION: &str = "2.0";
const AGENT_PROTOCOL_VERSION: i64 = 1;
const SOCKET_NAME: &str = "sirius-vela.sock";
const DEFAULT_SEARCH_LIMIT: usize = 50;
const MAX_SEARCH_LIMIT: usize = 500;
const SEARCH_TIME_LIMIT: Duration = Duration::from_secs(15);
const SEARCH_WAIT_TIMEOUT: Duration = Duration::from_secs(25);
const DISPATCH_TIMEOUT: Duration = Duration::from_secs(40);
const AGENT_RESPONSE_TIMEOUT: Duration = Duration::from_secs(45);
const CONNECT_RETRY_TIMEOUT: Duration = Duration::from_secs(2);
const CONNECT_RETRY_INTERVAL: Duration = Duration::from_millis(100);

static SOCKET_OWNED: AtomicBool = AtomicBool::new(false);

fn runtime_directory() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

fn socket_path_in(runtime: &Path, override_path: Option<&Path>) -> PathBuf {
    if let Some(path) = override_path {
        return path.to_path_buf();
    }
    runtime.join(SOCKET_NAME)
}

pub fn socket_path() -> PathBuf {
    let override_path = std::env::var_os("SIRIUS_AGENT_SOCKET")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from);
    socket_path_in(&runtime_directory(), override_path.as_deref())
}

pub fn start() -> Result<(), String> {
    let path = socket_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            format!(
                "could not create agent socket directory {}: {error}",
                parent.display()
            )
        })?;
    }
    if path.exists() {
        if UnixStream::connect(&path).is_ok() {
            return Err(format!("agent socket already in use at {}", path.display()));
        }
        let _ = fs::remove_file(&path);
    }
    let listener = UnixListener::bind(&path)
        .map_err(|error| format!("could not bind agent socket {}: {error}", path.display()))?;
    if let Err(error) = fs::set_permissions(&path, fs::Permissions::from_mode(0o600)) {
        let _ = fs::remove_file(&path);
        return Err(format!(
            "could not secure agent socket {}: {error}",
            path.display()
        ));
    }
    let spawned = thread::Builder::new()
        .name("vela-agent".into())
        .spawn(move || {
            for stream in listener.incoming() {
                match stream {
                    Ok(stream) => {
                        let _ = thread::Builder::new()
                            .name("vela-agent-client".into())
                            .spawn(move || {
                                let _ = serve_connection(stream);
                            });
                    }
                    Err(error) => eprintln!("vela agent accept failed: {error}"),
                }
            }
        });
    if let Err(error) = spawned {
        let _ = fs::remove_file(&path);
        return Err(format!("could not start agent listener: {error}"));
    }
    SOCKET_OWNED.store(true, Ordering::SeqCst);
    Ok(())
}

pub fn shutdown() {
    if SOCKET_OWNED.swap(false, Ordering::SeqCst) {
        let _ = fs::remove_file(socket_path());
    }
}

fn serve_connection(stream: UnixStream) -> std::io::Result<()> {
    let reader = BufReader::new(stream.try_clone()?);
    let mut writer = stream;
    for line in reader.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let Some(response) = dispatch_on_main_thread(line) else {
            continue;
        };
        writer.write_all(response.as_bytes())?;
        writer.write_all(b"\n")?;
        writer.flush()?;
    }
    Ok(())
}

fn dispatch_on_main_thread(line: String) -> Option<String> {
    let (sender, receiver) = mpsc::sync_channel(1);
    glib::MainContext::default().invoke(move || {
        let _ = sender.send(handle_line(&line));
    });
    match receiver.recv_timeout(DISPATCH_TIMEOUT) {
        Ok(response) => response,
        Err(_) => Some(rpc_error(
            Value::Null,
            -32603,
            "Vela did not answer the agent request".into(),
        )),
    }
}

fn handle_line(line: &str) -> Option<String> {
    let request: Value = match serde_json::from_str(line) {
        Ok(request) => request,
        Err(error) => {
            return Some(rpc_error(
                Value::Null,
                -32700,
                format!("parse error: {error}"),
            ));
        }
    };
    let id = request.get("id").cloned()?;
    let method = request.get("method").and_then(Value::as_str);
    let params = request.get("params").cloned().unwrap_or(Value::Null);
    let result = match method {
        Some("system.hello") => Ok(json!({
            "app": APP_NAME,
            "version": env!("CARGO_PKG_VERSION"),
            "protocol": AGENT_PROTOCOL_VERSION,
            "capabilities": ["files", "view", "navigation", "search"],
        })),
        Some("agent.describe") => Ok(json!({
            "server": {
                "name": APP_NAME,
                "version": env!("CARGO_PKG_VERSION"),
            },
            "tools": tool_definitions(),
        })),
        Some("agent.call") => Ok(call_tool(&params)),
        Some(other) => Err((-32601, format!("unknown method `{other}`"))),
        None => Err((-32600, "missing method".into())),
    };
    Some(match result {
        Ok(result) => rpc_result(id, result),
        Err((code, message)) => rpc_error(id, code, message),
    })
}

fn rpc_result(id: Value, result: Value) -> String {
    json!({
        "jsonrpc": JSON_RPC_VERSION,
        "id": id,
        "result": result,
    })
    .to_string()
}

fn rpc_error(id: Value, code: i64, message: String) -> String {
    json!({
        "jsonrpc": JSON_RPC_VERSION,
        "id": id,
        "error": { "code": code, "message": message },
    })
    .to_string()
}

fn tool_result(value: Value) -> Value {
    let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".to_string());
    json!({
        "content": [{ "type": "text", "text": text }],
    })
}

fn tool_error(message: String) -> Value {
    json!({
        "content": [{ "type": "text", "text": message }],
        "isError": true,
    })
}

struct ToolError {
    message: String,
    data: Option<Value>,
}

impl ToolError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            data: None,
        }
    }

    fn with_data(message: impl Into<String>, data: Value) -> Self {
        Self {
            message: message.into(),
            data: Some(data),
        }
    }
}

fn tool_failure(error: ToolError) -> Value {
    let ToolError { message, data } = error;
    let Some(mut data) = data else {
        return tool_error(message);
    };
    if let Value::Object(map) = &mut data {
        map.entry("error".to_string())
            .or_insert_with(|| Value::String(message));
    }
    let text = serde_json::to_string_pretty(&data).unwrap_or_else(|_| "{}".to_string());
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": true,
    })
}

fn call_tool(params: &Value) -> Value {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return tool_error("agent.call requires a tool name".into());
    };
    let arguments = params
        .get("arguments")
        .filter(|arguments| !arguments.is_null())
        .cloned()
        .unwrap_or_else(|| json!({}));
    if !arguments.is_object() {
        return tool_error("tool arguments must be a JSON object".into());
    }
    if !is_known_tool(name) {
        return tool_error(format!("unknown tool `{name}`"));
    }
    let result = if name == "list_windows" {
        tool_list_windows().map_err(tool_failure)
    } else {
        resolve_window(&arguments)
            .and_then(|(index, state)| call_window_tool(&state, index, name, &arguments))
            .map_err(tool_failure)
    };
    match result {
        Ok(result) => tool_result(result),
        Err(failure) => failure,
    }
}

fn is_known_tool(name: &str) -> bool {
    matches!(
        name,
        "list_windows"
            | "get_view"
            | "get_selection"
            | "list_tabs"
            | "activate_tab"
            | "open_location"
            | "reveal_path"
            | "search"
            | "open_item"
            | "get_bookmarks"
    )
}

fn resolve_window(args: &Value) -> Result<(usize, Rc<AppState>), ToolError> {
    let windows = window_states();
    if windows.is_empty() {
        return Err(ToolError::new(
            "Vela has no open window yet. Open a Vela window before using its agent tools.",
        ));
    }
    let active = windows.iter().position(|state| state.window.is_active());
    let index = resolve_window_index(args, windows.len(), active).map_err(ToolError::new)?;
    let Some(state) = windows.get(index).cloned() else {
        return Err(ToolError::new(format!(
            "No Vela window with index {index} (open windows: {}).",
            windows.len()
        )));
    };
    Ok((index, state))
}

fn resolve_window_index(
    args: &Value,
    count: usize,
    active: Option<usize>,
) -> Result<usize, String> {
    if count == 0 {
        return Err("Vela has no open windows".to_string());
    }
    match args.get("window") {
        None | Some(Value::Null) => Ok(active.unwrap_or(count - 1)),
        Some(value) => {
            let index = value
                .as_u64()
                .and_then(|index| usize::try_from(index).ok())
                .ok_or_else(|| "`window` must be a non-negative integer".to_string())?;
            if index >= count {
                return Err(format!(
                    "No Vela window with index {index} (open windows: {count})."
                ));
            }
            Ok(index)
        }
    }
}

fn call_window_tool(
    state: &Rc<AppState>,
    window_index: usize,
    name: &str,
    args: &Value,
) -> Result<Value, ToolError> {
    match name {
        "get_view" => Ok(tool_get_view(state, window_index)),
        "get_selection" => Ok(tool_get_selection(state, window_index)),
        "list_tabs" => Ok(tool_list_tabs(state, window_index)),
        "activate_tab" => tool_activate_tab(state, window_index, args),
        "open_location" => tool_open_location(state, window_index, args),
        "reveal_path" => tool_reveal_path(state, window_index, args),
        "search" => tool_search(state, window_index, args),
        "open_item" => tool_open_item(state, window_index, args),
        "get_bookmarks" => Ok(tool_get_bookmarks(state, window_index)),
        other => Err(ToolError::new(format!("unknown tool `{other}`"))),
    }
}

fn window_snapshot(state: &AppState, index: usize) -> Value {
    json!({
        "index": index,
        "active": state.window.is_active(),
        "title": state.header_title.text().to_string(),
    })
}

fn location_snapshot(file: Option<&gio::File>) -> Value {
    match file {
        Some(file) => {
            let path = file.path();
            json!({
                "uri": file.uri().to_string(),
                "path": path.as_ref().map(|path| path.display().to_string()),
                "name": file.basename().map(|name| name.to_string_lossy().to_string()),
                "is_local": path.is_some(),
                "is_remote": path.is_none(),
            })
        }
        None => Value::Null,
    }
}

fn file_type_name(filter: FileTypeFilter) -> &'static str {
    match filter {
        FileTypeFilter::All => "all",
        FileTypeFilter::TextAndCode => "text",
        FileTypeFilter::Documents => "documents",
        FileTypeFilter::Images => "images",
        FileTypeFilter::Audio => "audio",
        FileTypeFilter::Video => "video",
        FileTypeFilter::Archives => "archives",
    }
}

fn search_options_snapshot(options: &SearchOptions) -> Value {
    json!({
        "case_sensitive": options.case_sensitive,
        "whole_word": options.whole_word,
        "regex": options.regex,
        "include_hidden": options.include_hidden,
        "filename_only": options.filenames_only,
        "use_index": options.use_index,
        "file_type": file_type_name(options.file_type),
        "max_file_size": options.max_file_size,
        "modified_within_secs": options.modified_within_secs,
    })
}

fn search_snapshot(state: &AppState) -> Value {
    let query = state.search_query.borrow().clone();
    let options = state.search_options.borrow().clone();
    let in_progress =
        state.search_rx.borrow().is_some() || state.search_debounce.borrow().is_some();
    let active = state.search_toggle.is_active()
        && state.stack.visible_child_name().as_deref() == Some("search");
    if query.is_none() && !state.search_toggle.is_active() && !in_progress {
        return Value::Null;
    }
    let mode = options
        .as_ref()
        .map(|options| {
            if options.filenames_only {
                "filename"
            } else {
                "content"
            }
        })
        .unwrap_or_else(|| {
            if state.search_mode.selected() == 1 {
                "filename"
            } else {
                "content"
            }
        });
    json!({
        "active": active,
        "query": query,
        "mode": mode,
        "in_progress": in_progress,
        "result_count": state.search_store.n_items(),
        "scope_index": state.search_scope.selected(),
        "options": options.as_ref().map(search_options_snapshot),
    })
}

fn selection_summary(count: usize, first_name: Option<&str>) -> String {
    match count {
        0 => "No items selected".to_string(),
        1 => match first_name {
            Some(name) if !name.is_empty() => format!("{name} selected"),
            _ => "1 item selected".to_string(),
        },
        count => format!("{count} items selected"),
    }
}

fn tool_get_view(state: &Rc<AppState>, window_index: usize) -> Value {
    let file = state.current_file.borrow().clone();
    let view_mode = match state.file_view_stack.visible_child_name().as_deref() {
        Some("grid") => "icon",
        _ => "list",
    };
    let selected = state.selected_file_entries();
    let first_name = selected.first().map(|entry| entry.name.clone());
    let selection_summary = selection_summary(selected.len(), first_name.as_deref());
    let tab_count = state.tabs.borrow().len();
    let active_tab = state.active_tab.get();
    json!({
        "window": window_snapshot(state, window_index),
        "location": location_snapshot(file.as_ref()),
        "view_mode": view_mode,
        "tabs": {
            "count": tab_count,
            "active_index": active_tab,
            "active_id": active_tab,
        },
        "selection": {
            "count": selected.len(),
            "summary": selection_summary,
        },
        "search": search_snapshot(state),
    })
}

fn tool_get_selection(state: &Rc<AppState>, window_index: usize) -> Value {
    let entries = state.selected_file_entries();
    let labels = state.labels.borrow();
    let items = entries
        .iter()
        .map(|entry| {
            let path = entry.file.path();
            let item_labels = path
                .as_deref()
                .map(|path| labels.labels_for(path))
                .unwrap_or_default();
            json!({
                "path": path.as_ref().map(|path| path.display().to_string()),
                "uri": entry.file.uri().to_string(),
                "name": entry.name,
                "kind": if entry.is_dir { "directory" } else { "file" },
                "is_hidden": entry.is_hidden,
                "size_bytes": entry.size_bytes,
                "modified_unix": entry.modified_unix,
                "is_image": entry.is_image,
                "labels": item_labels,
            })
        })
        .collect::<Vec<_>>();
    let first_name = entries.first().map(|entry| entry.name.as_str());
    json!({
        "window": window_snapshot(state, window_index),
        "selection": {
            "count": entries.len(),
            "summary": selection_summary(entries.len(), first_name),
            "items": items,
        },
    })
}

fn tool_list_tabs(state: &Rc<AppState>, window_index: usize) -> Value {
    state.sync_active_tab();
    let tabs = state.tabs.borrow().clone();
    let active = state.active_tab.get();
    let tabs_json = tabs
        .iter()
        .enumerate()
        .map(|(index, tab)| {
            let uri = tab.uri.clone();
            let path = gio::File::for_uri(&uri)
                .path()
                .map(|path| path.display().to_string());
            json!({
                "index": index,
                "id": index,
                "title": tab.title,
                "uri": uri,
                "path": path,
                "active": index == active,
                "history_index": tab.history_index,
                "history_length": tab.history.len(),
            })
        })
        .collect::<Vec<_>>();
    json!({
        "window": window_snapshot(state, window_index),
        "count": tabs.len(),
        "active_index": active,
        "active_id": active,
        "tabs": tabs_json,
    })
}

fn optional_tab_value(args: &Value, key: &str) -> Result<Option<usize>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
            .map(Some)
            .ok_or_else(|| format!("`{key}` must be a non-negative integer")),
    }
}

fn resolve_tab_index(args: &Value, count: usize) -> Result<usize, String> {
    if count == 0 {
        return Err("Vela has no tabs open".to_string());
    }
    let index = optional_tab_value(args, "index")?;
    let id = optional_tab_value(args, "id")?;
    let selector = match (index, id) {
        (Some(index), Some(id)) if index != id => {
            return Err("`index` and `id` refer to different tabs".to_string());
        }
        (Some(index), _) => index,
        (None, Some(id)) => id,
        (None, None) => return Err("Provide `index` or `id`".to_string()),
    };
    if selector >= count {
        return Err(format!(
            "No Vela tab with index {selector} (open tabs: {count})."
        ));
    }
    Ok(selector)
}

fn tool_activate_tab(
    state: &Rc<AppState>,
    window_index: usize,
    args: &Value,
) -> Result<Value, ToolError> {
    let count = state.tabs.borrow().len();
    let index = resolve_tab_index(args, count).map_err(ToolError::new)?;
    state.activate_tab(index);
    state.window.present();
    let mut result = tool_list_tabs(state, window_index);
    if let Value::Object(map) = &mut result {
        map.insert("activated".to_string(), json!(index));
    }
    Ok(result)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum AgentLocation {
    Local(PathBuf),
    Remote(String),
}

fn parse_location(text: &str) -> Result<AgentLocation, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("The location must not be empty".to_string());
    }
    let file = file_from_text(text).ok_or_else(|| "Could not parse the location".to_string())?;
    if let Some(path) = file.path() {
        Ok(AgentLocation::Local(path))
    } else {
        let uri = file.uri().to_string();
        if uri.is_empty() {
            Err("Could not parse the location".to_string())
        } else {
            Ok(AgentLocation::Remote(uri))
        }
    }
}

fn required_string(args: &Value, key: &str) -> Result<String, ToolError> {
    match args.get(key) {
        Some(Value::String(text)) if !text.trim().is_empty() => Ok(text.trim().to_string()),
        Some(Value::String(_)) => Err(ToolError::new(format!("`{key}` must not be empty"))),
        Some(_) => Err(ToolError::new(format!("`{key}` must be a string"))),
        None => Err(ToolError::new(format!("`{key}` is required"))),
    }
}

fn optional_bool(args: &Value, key: &str, default: bool) -> Result<bool, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(format!("`{key}` must be a boolean")),
    }
}

fn optional_string(args: &Value, key: &str) -> Result<Option<String>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(format!("`{key}` must be a string")),
    }
}

fn optional_bool_alias(
    args: &Value,
    primary: &str,
    alias: &str,
    default: bool,
) -> Result<bool, String> {
    let primary_value = match args.get(primary) {
        None | Some(Value::Null) => None,
        Some(Value::Bool(value)) => Some(*value),
        Some(_) => return Err(format!("`{primary}` must be a boolean")),
    };
    let alias_value = match args.get(alias) {
        None | Some(Value::Null) => None,
        Some(Value::Bool(value)) => Some(*value),
        Some(_) => return Err(format!("`{alias}` must be a boolean")),
    };
    match (primary_value, alias_value) {
        (Some(primary_value), Some(alias_value)) if primary_value != alias_value => Err(format!(
            "`{primary}` and `{alias}` must agree when both are provided"
        )),
        (Some(value), _) | (None, Some(value)) => Ok(value),
        (None, None) => Ok(default),
    }
}

fn parse_file_type(value: &str) -> Result<FileTypeFilter, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "all" => Ok(FileTypeFilter::All),
        "text" | "text_and_code" | "text-and-code" | "textandcode" => {
            Ok(FileTypeFilter::TextAndCode)
        }
        "documents" | "document" => Ok(FileTypeFilter::Documents),
        "images" | "image" => Ok(FileTypeFilter::Images),
        "audio" => Ok(FileTypeFilter::Audio),
        "video" | "videos" => Ok(FileTypeFilter::Video),
        "archives" | "archive" => Ok(FileTypeFilter::Archives),
        _ => Err(format!(
            "Unknown `file_type` `{value}`. Use all, text, documents, images, audio, video, or archives."
        )),
    }
}

#[derive(Debug)]
struct SearchArguments {
    query: String,
    root: Option<String>,
    filename_only: bool,
    case_sensitive: bool,
    whole_word: bool,
    regex: bool,
    include_hidden: bool,
    use_index: bool,
    file_type: FileTypeFilter,
    limit: usize,
}

fn parse_search_arguments(args: &Value) -> Result<SearchArguments, String> {
    let query = match args.get("query") {
        Some(Value::String(query)) => query.trim().to_string(),
        Some(_) => return Err("`query` must be a string".to_string()),
        None => return Err("`query` is required".to_string()),
    };
    if query.is_empty() {
        return Err("`query` must not be empty".to_string());
    }
    let root = optional_string(args, "root")?;
    let location = optional_string(args, "location")?;
    let root = match (root, location) {
        (Some(root), Some(location)) if root.trim() != location.trim() => {
            return Err(
                "`root` and `location` must refer to the same location when both are provided"
                    .to_string(),
            );
        }
        (Some(root), _) => Some(root),
        (None, Some(location)) => Some(location),
        (None, None) => None,
    };
    let root = match root {
        Some(root) => {
            let root = root.trim().to_string();
            if root.is_empty() {
                return Err("`root` must not be empty".to_string());
            }
            Some(root)
        }
        None => None,
    };
    let filename_only = optional_bool_alias(args, "filename_only", "filenames_only", false)?;
    let case_sensitive = optional_bool(args, "case_sensitive", false)?;
    let whole_word = optional_bool(args, "whole_word", true)?;
    let regex = optional_bool(args, "regex", false)?;
    let include_hidden = optional_bool(args, "include_hidden", false)?;
    let use_index = optional_bool(args, "use_index", false)?;
    let file_type = match optional_string(args, "file_type")? {
        Some(file_type) => parse_file_type(&file_type)?,
        None => FileTypeFilter::All,
    };
    let limit = match args.get("limit") {
        None | Some(Value::Null) => DEFAULT_SEARCH_LIMIT,
        Some(value) => value
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
            .ok_or_else(|| "`limit` must be a positive integer".to_string())?,
    };
    if limit == 0 || limit > MAX_SEARCH_LIMIT {
        return Err(format!("`limit` must be between 1 and {MAX_SEARCH_LIMIT}"));
    }
    Ok(SearchArguments {
        query,
        root,
        filename_only,
        case_sensitive,
        whole_word,
        regex,
        include_hidden,
        use_index,
        file_type,
        limit,
    })
}

fn search_options(arguments: &SearchArguments) -> SearchOptions {
    SearchOptions {
        case_sensitive: arguments.case_sensitive,
        whole_word: arguments.whole_word,
        regex: arguments.regex,
        include_hidden: arguments.include_hidden,
        filenames_only: arguments.filename_only,
        file_type: arguments.file_type,
        use_index: arguments.use_index,
        ..SearchOptions::default()
    }
}

fn search_hit_snapshot(hit: &SearchHit) -> Value {
    let remote = hit.uri.is_some();
    let uri = hit
        .uri
        .clone()
        .unwrap_or_else(|| gio::File::for_path(&hit.path).uri().to_string());
    json!({
        "path": (!remote).then(|| hit.path.display().to_string()),
        "name": hit.name,
        "kind": hit.kind,
        "line": hit.line,
        "page": hit.page,
        "excerpt": hit.excerpt,
        "uri": uri,
    })
}

fn search_result_snapshot(
    arguments: &SearchArguments,
    options: &SearchOptions,
    report: &SearchReport,
    root: &Option<PathBuf>,
    remote_uri: &Option<String>,
    scope: &str,
) -> Value {
    let results = report
        .hits
        .iter()
        .map(search_hit_snapshot)
        .collect::<Vec<_>>();
    let root_value = if let Some(path) = root {
        json!({
            "path": path.display().to_string(),
            "uri": gio::File::for_path(path).uri().to_string(),
            "remote": false,
            "scope": scope,
        })
    } else if let Some(uri) = remote_uri {
        json!({
            "path": null,
            "uri": uri,
            "remote": true,
            "scope": scope,
        })
    } else {
        Value::Null
    };
    json!({
        "query": &arguments.query,
        "root": root_value,
        "options": search_options_snapshot(options),
        "index_requested": options.use_index,
        "index_used": report.index_used,
        "returned": report.hits.len(),
        "limit": arguments.limit,
        "scanned": report.scanned,
        "truncated": report.truncated,
        "timed_out": report.timed_out,
        "warnings": &report.warnings,
        "results": results,
    })
}

fn run_agent_search(
    root: Option<PathBuf>,
    remote_uri: Option<String>,
    query: String,
    options: SearchOptions,
    limit: usize,
) -> Result<SearchReport, ToolError> {
    let slot: Arc<Mutex<Option<Result<SearchReport, String>>>> = Arc::new(Mutex::new(None));
    let worker_slot = slot.clone();
    thread::Builder::new()
        .name("vela-agent-search".into())
        .spawn(move || {
            let result =
                search::collect_search(root, remote_uri, &query, options, limit, SEARCH_TIME_LIMIT);
            if let Ok(mut slot) = worker_slot.lock() {
                *slot = Some(result);
            }
        })
        .map_err(|error| ToolError::new(format!("Could not start search worker: {error}")))?;
    let context = glib::MainContext::default();
    let main_loop = glib::MainLoop::new(Some(&context), false);
    let loop_handle = main_loop.clone();
    let poll_slot = slot.clone();
    let deadline = Instant::now() + SEARCH_WAIT_TIMEOUT;
    let source = glib::timeout_add_local(Duration::from_millis(10), move || {
        let ready = poll_slot.lock().map(|slot| slot.is_some()).unwrap_or(false);
        if ready || Instant::now() >= deadline {
            loop_handle.quit();
        }
        glib::ControlFlow::Continue
    });
    main_loop.run();
    source.remove();
    let result = slot.lock().ok().and_then(|mut slot| slot.take());
    match result {
        Some(result) => result.map_err(ToolError::new),
        None => Err(ToolError::new(format!(
            "Search did not finish within {} seconds",
            SEARCH_WAIT_TIMEOUT.as_secs()
        ))),
    }
}

fn tool_search(
    state: &Rc<AppState>,
    window_index: usize,
    args: &Value,
) -> Result<Value, ToolError> {
    let arguments = parse_search_arguments(args).map_err(ToolError::new)?;
    let (root, remote_uri, scope) = match &arguments.root {
        Some(text) => match parse_location(text).map_err(ToolError::new)? {
            AgentLocation::Local(path) => {
                if !path.is_absolute() {
                    return Err(ToolError::new(
                        "`root` must be an absolute local path or a URI.",
                    ));
                }
                if !path.is_dir() {
                    return Err(ToolError::new(format!(
                        "Search root {} is not a directory.",
                        path.display()
                    )));
                }
                (Some(path), None, "explicit")
            }
            AgentLocation::Remote(uri) => (None, Some(uri), "explicit"),
        },
        None => {
            let file = state
                .current_file
                .borrow()
                .clone()
                .ok_or_else(|| ToolError::new("Vela has no current location to search."))?;
            if let Some(path) = file.path() {
                (Some(path), None, "current_folder")
            } else {
                (None, Some(file.uri().to_string()), "current_folder")
            }
        }
    };
    let options = search_options(&arguments);
    let report = run_agent_search(
        root.clone(),
        remote_uri.clone(),
        arguments.query.clone(),
        options.clone(),
        arguments.limit,
    )?;
    let mut value =
        search_result_snapshot(&arguments, &options, &report, &root, &remote_uri, scope);
    if let Value::Object(map) = &mut value {
        map.insert("window".to_string(), window_snapshot(state, window_index));
    }
    if report.timed_out {
        let message = report
            .warnings
            .last()
            .cloned()
            .unwrap_or_else(|| "Search timed out".to_string());
        return Err(ToolError::with_data(message, value));
    }
    Ok(value)
}

fn tool_open_location(
    state: &Rc<AppState>,
    window_index: usize,
    args: &Value,
) -> Result<Value, ToolError> {
    let text = required_string(args, "location")?;
    let location = parse_location(&text).map_err(ToolError::new)?;
    let new_tab = optional_bool(args, "new_tab", false).map_err(ToolError::new)?;
    let file = match &location {
        AgentLocation::Local(path) => {
            if !path.is_absolute() {
                return Err(ToolError::new(
                    "`location` must be an absolute local path or a URI.",
                ));
            }
            if !path.is_dir() {
                return Err(ToolError::new(format!(
                    "`{}` is not a directory. Use `reveal_path` or `open_item` for files.",
                    path.display()
                )));
            }
            gio::File::for_path(path)
        }
        AgentLocation::Remote(uri) => gio::File::for_uri(uri),
    };
    if new_tab {
        state.new_tab();
    }
    let mount_started = needs_network_mount(file.uri().as_str());
    if mount_started {
        state.connect_to_location(file.uri().as_str(), None);
    } else {
        state.navigate_to(file.clone(), true);
    }
    state.window.present();
    Ok(json!({
        "window": window_snapshot(state, window_index),
        "location": location_snapshot(Some(&file)),
        "new_tab": new_tab,
        "mount_started": mount_started,
        "view": tool_get_view(state, window_index),
    }))
}

fn tool_reveal_path(
    state: &Rc<AppState>,
    window_index: usize,
    args: &Value,
) -> Result<Value, ToolError> {
    let text = required_string(args, "path")?;
    let location = parse_location(&text).map_err(ToolError::new)?;
    let AgentLocation::Local(path) = location else {
        return Err(ToolError::new(
            "`reveal_path` supports local files and folders only; use `open_location` for remote locations.",
        ));
    };
    if !path.is_absolute() {
        return Err(ToolError::new(
            "`path` must be an absolute local path or a file:// URI.",
        ));
    }
    if fs::symlink_metadata(&path).is_err() {
        return Err(ToolError::new(format!(
            "`{}` does not exist or cannot be inspected.",
            path.display()
        )));
    }
    let Some(parent) = path.parent() else {
        return Err(ToolError::new(
            "The requested path has no containing folder.",
        ));
    };
    let parent = parent.to_path_buf();
    state.navigate_to(gio::File::for_path(&parent), true);
    state.pending_extra_selection.borrow_mut().clear();
    state.pending_selection.replace(Some(path.clone()));
    state.window.present();
    let hidden = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with('.'));
    let selection_visible = !hidden || state.show_hidden.get();
    let warning = (!selection_visible).then_some(
        "The requested item is hidden and hidden files are currently disabled; the folder opens but the item may not be selected.",
    );
    Ok(json!({
        "window": window_snapshot(state, window_index),
        "revealed": path.display().to_string(),
        "folder": parent.display().to_string(),
        "selection_pending": true,
        "selection_visible": selection_visible,
        "warning": warning,
        "view": tool_get_view(state, window_index),
    }))
}

fn tool_open_item(
    state: &Rc<AppState>,
    window_index: usize,
    args: &Value,
) -> Result<Value, ToolError> {
    let text = required_string(args, "path")?;
    let location = parse_location(&text).map_err(ToolError::new)?;
    let AgentLocation::Local(path) = location else {
        return Err(ToolError::new(
            "`open_item` supports local files and folders only; use `open_location` for remote locations.",
        ));
    };
    if !path.is_absolute() {
        return Err(ToolError::new(
            "`path` must be an absolute local path or a file:// URI.",
        ));
    }
    let metadata = fs::metadata(&path).map_err(|error| {
        ToolError::new(format!(
            "`{}` does not exist or cannot be inspected: {error}",
            path.display()
        ))
    })?;
    let file = gio::File::for_path(&path);
    if metadata.is_dir() {
        state.navigate_to(file.clone(), true);
        state.window.present();
        Ok(json!({
            "window": window_snapshot(state, window_index),
            "opened": {
                "path": path.display().to_string(),
                "uri": file.uri().to_string(),
                "kind": "directory",
            },
            "view": tool_get_view(state, window_index),
        }))
    } else {
        gio::AppInfo::launch_default_for_uri(
            file.uri().as_str(),
            None::<&gio::AppLaunchContext>,
        )
        .map_err(|error| {
            ToolError::new(format!("Could not open {}: {error}", path.display()))
        })?;
        Ok(json!({
            "window": window_snapshot(state, window_index),
            "opened": {
                "path": path.display().to_string(),
                "uri": file.uri().to_string(),
                "kind": "file",
            },
        }))
    }
}

fn tool_get_bookmarks(state: &Rc<AppState>, window_index: usize) -> Value {
    let bookmarks = state.bookmarks.borrow();
    let items = bookmarks
        .bookmarks()
        .iter()
        .map(|bookmark| {
            json!({
                "label": bookmark.label,
                "uri": bookmark.uri,
            })
        })
        .collect::<Vec<_>>();
    json!({
        "window": window_snapshot(state, window_index),
        "count": items.len(),
        "bookmarks": items,
    })
}

fn tool_list_windows() -> Result<Value, ToolError> {
    let windows = window_states();
    let active_index = windows.iter().position(|state| state.window.is_active());
    let default_target = active_index.unwrap_or_else(|| windows.len().saturating_sub(1));
    let entries = windows
        .iter()
        .enumerate()
        .map(|(index, state)| {
            let file = state.current_file.borrow().clone();
            json!({
                "index": index,
                "active": Some(index) == active_index,
                "default_target": index == default_target,
                "title": state.header_title.text().to_string(),
                "location": location_snapshot(file.as_ref()),
                "tab_count": state.tabs.borrow().len(),
                "active_tab": state.active_tab.get(),
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({
        "count": windows.len(),
        "active_index": active_index,
        "windows": entries,
    }))
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "list_windows",
            "description": "List open Vela windows with their 0-based window index, active state, current location, tab count, and active tab. Tools default to the active window; pass `window` to target another window from this list.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "get_view",
            "description": "Inspect a Vela window: current location (path and URI), list/icon view mode, current UI search state, tab count and active tab, and a selection summary. Defaults to the active window.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "window": { "type": "integer", "minimum": 0, "description": "0-based window index from list_windows. Defaults to the active window." }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "get_selection",
            "description": "List the items selected in the current Vela view, with paths/URIs and readily available metadata (name, kind, hidden state, size, modification time, image state, and labels). Returns an empty list when nothing is selected.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "window": { "type": "integer", "minimum": 0, "description": "0-based window index from list_windows. Defaults to the active window." }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "list_tabs",
            "description": "List the tabs in a Vela window with each tab's index/id, title, URI, local path when available, active flag, and history position.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "window": { "type": "integer", "minimum": 0, "description": "0-based window index from list_windows. Defaults to the active window." }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "activate_tab",
            "description": "Activate one Vela tab by its 0-based index or id (they are the same value) and bring its window forward. Provide `index` or `id`; if both are supplied they must match.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "window": { "type": "integer", "minimum": 0, "description": "0-based window index from list_windows. Defaults to the active window." },
                    "index": { "type": "integer", "minimum": 0 },
                    "id": { "type": "integer", "minimum": 0 }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "open_location",
            "description": "Navigate the current tab, or a new tab with `new_tab`, to a local directory or remote URI using Vela's existing navigation path. Local paths must be absolute and must be directories. Network locations may use Vela's normal mount/credential flow, so the result can report `mount_started` before the view changes.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "location": { "type": "string", "description": "Absolute local directory path, file:// URI, or remote URI such as sftp://, smb://, or trash:///." },
                    "new_tab": { "type": "boolean", "description": "Open the location in a new tab. Defaults to false (current tab)." },
                    "window": { "type": "integer", "minimum": 0, "description": "0-based window index from list_windows. Defaults to the active window." }
                },
                "required": ["location"],
                "additionalProperties": false
            }
        },
        {
            "name": "reveal_path",
            "description": "Open or focus the containing folder of a local file or folder and select that item using Vela's existing reveal path. Selection is applied when the folder finishes loading, so it can be pending in the immediate result. Hidden items cannot be selected while hidden files are disabled.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Absolute local path or file:// URI of the file or folder to reveal." },
                    "window": { "type": "integer", "minimum": 0, "description": "0-based window index from list_windows. Defaults to the active window." }
                },
                "required": ["path"],
                "additionalProperties": false
            }
        },
        {
            "name": "search",
            "description": "Run a read-only file-name or content search from the current folder, or from an explicit local/remote root, using Vela's existing search machinery. Results are returned to the caller and do not enter the visible search view. The default content search is case-insensitive, whole-word, and content-oriented. `limit` defaults to 50 and is capped at 500. Search stops after about 15 seconds and reports `truncated`/`warnings`; `isError` marks invalid arguments, unreadable roots, and timed-out calls. The index is queried read-only when `use_index` is true and is never rebuilt by this tool.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search text or regular expression. Must not be empty." },
                    "root": { "type": "string", "description": "Absolute local directory or remote URI to search. Defaults to the current folder." },
                    "location": { "type": "string", "description": "Alias for `root`. If both are supplied they must match." },
                    "filename_only": { "type": "boolean", "description": "Search file names only instead of file contents. Defaults to false." },
                    "filenames_only": { "type": "boolean", "description": "Alias for `filename_only`. If both are supplied they must agree." },
                    "case_sensitive": { "type": "boolean", "description": "Match case. Defaults to false." },
                    "whole_word": { "type": "boolean", "description": "Match whole words. Defaults to true. Ignored for regular expressions." },
                    "regex": { "type": "boolean", "description": "Treat the query as a regular expression. Defaults to false." },
                    "include_hidden": { "type": "boolean", "description": "Include hidden files and folders. Defaults to false. Disables the index path." },
                    "use_index": { "type": "boolean", "description": "Use Vela's existing index read-only when the query is a whole-word, case-insensitive, non-regex, non-hidden content search. Defaults to false." },
                    "file_type": { "type": "string", "enum": ["all", "text", "documents", "images", "audio", "video", "archives"], "description": "Restrict results by file type. Defaults to all." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500, "description": "Maximum number of results to return. Defaults to 50." },
                    "window": { "type": "integer", "minimum": 0, "description": "0-based window index whose current folder is used when `root` is omitted. Defaults to the active window." }
                },
                "required": ["query"],
                "additionalProperties": false
            }
        },
        {
            "name": "open_item",
            "description": "Open a local folder in Vela's current tab, or open a local file in the default application, using Vela's normal open behavior. Does not show a chooser or dialog and does not accept remote locations.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Absolute local path or file:// URI." },
                    "window": { "type": "integer", "minimum": 0, "description": "0-based window index from list_windows. Defaults to the active window." }
                },
                "required": ["path"],
                "additionalProperties": false
            }
        },
        {
            "name": "get_bookmarks",
            "description": "Return the bookmarks loaded in a Vela window as label/URI pairs. Read-only; bookmarks are not modified.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "window": { "type": "integer", "minimum": 0, "description": "0-based window index from list_windows. Defaults to the active window." }
                },
                "additionalProperties": false
            }
        }
    ])
}

pub fn run_mcp() -> glib::ExitCode {
    let stdin = std::io::stdin();
    let mut input = BufReader::new(stdin.lock());
    let stdout = std::io::stdout();
    let mut output = stdout.lock();
    let mut line = String::new();
    loop {
        line.clear();
        match input.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) => {
                eprintln!("vela mcp: could not read stdin: {error}");
                return glib::ExitCode::FAILURE;
            }
        }
        if line.trim().is_empty() {
            continue;
        }
        let Some(response) = handle_mcp_line(&line) else {
            continue;
        };
        if writeln!(output, "{response}").is_err() || output.flush().is_err() {
            break;
        }
    }
    glib::ExitCode::SUCCESS
}

fn handle_mcp_line(line: &str) -> Option<String> {
    let request: Value = match serde_json::from_str(line) {
        Ok(request) => request,
        Err(error) => {
            return Some(rpc_error(
                Value::Null,
                -32700,
                format!("parse error: {error}"),
            ));
        }
    };
    let id = request.get("id").cloned()?;
    let method = request.get("method").and_then(Value::as_str);
    let params = request.get("params").cloned().unwrap_or(Value::Null);
    let result = match method {
        Some("initialize") => {
            let protocol_version = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2025-06-18")
                .to_string();
            Ok(json!({
                "protocolVersion": protocol_version,
                "capabilities": {
                    "tools": { "listChanged": false }
                },
                "serverInfo": {
                    "name": APP_NAME,
                    "version": env!("CARGO_PKG_VERSION")
                },
                "instructions": "Controls the live Vela file manager. Open a Vela window first; tools inspect the active window, navigate its tabs, reveal local paths, and run read-only searches. This release exposes no file mutation tools."
            }))
        }
        Some("ping") => Ok(json!({})),
        Some("tools/list") => Ok(json!({ "tools": tool_definitions() })),
        Some("tools/call") => Ok(mcp_call_tool(&params)),
        Some("server/discover") => Err((-32601, "Method not found".into())),
        Some(other) => Err((-32601, format!("unknown method `{other}`"))),
        None => Err((-32600, "missing method".into())),
    };
    Some(match result {
        Ok(result) => rpc_result(id, result),
        Err((code, message)) => rpc_error(id, code, message),
    })
}

fn mcp_call_tool(params: &Value) -> Value {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return tool_error("tools/call requires a tool name".into());
    };
    let arguments = params
        .get("arguments")
        .filter(|arguments| !arguments.is_null())
        .cloned()
        .unwrap_or_else(|| json!({}));
    match app_call(
        "agent.call",
        json!({ "name": name, "arguments": arguments }),
    ) {
        Ok(result) => result,
        Err(error) => tool_error(error),
    }
}

fn app_call(method: &str, params: Value) -> Result<Value, String> {
    let path = socket_path();
    let connect_deadline = Instant::now() + CONNECT_RETRY_TIMEOUT;
    let stream = loop {
        match UnixStream::connect(&path) {
            Ok(stream) => break stream,
            Err(_) => {
                if Instant::now() >= connect_deadline {
                    return Err(format!(
                        "Vela is not running. Open a Vela window before using its agent tools (looked for {}).",
                        path.display()
                    ));
                }
                thread::sleep(CONNECT_RETRY_INTERVAL);
            }
        }
    };
    stream
        .set_read_timeout(Some(AGENT_RESPONSE_TIMEOUT))
        .map_err(|error| format!("could not configure agent socket: {error}"))?;
    let mut reader = BufReader::new(
        stream
            .try_clone()
            .map_err(|error| format!("could not clone agent socket: {error}"))?,
    );
    let mut writer = stream;
    let request = json!({
        "jsonrpc": JSON_RPC_VERSION,
        "id": 1,
        "method": method,
        "params": params,
    });
    writeln!(writer, "{request}").map_err(|error| format!("could not write to Vela: {error}"))?;
    writer
        .flush()
        .map_err(|error| format!("could not flush Vela request: {error}"))?;
    loop {
        let mut line = String::new();
        let read = reader
            .read_line(&mut line)
            .map_err(|error| format!("could not read from Vela: {error}"))?;
        if read == 0 {
            return Err("Vela closed the agent connection".into());
        }
        let response: Value = serde_json::from_str(line.trim())
            .map_err(|error| format!("invalid response from Vela: {error}"))?;
        if let Some(error) = response.get("error") {
            return Err(error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Vela rejected the request")
                .to_string());
        }
        if response.get("id").and_then(Value::as_i64) == Some(1) {
            return response
                .get("result")
                .cloned()
                .ok_or_else(|| "Vela response had no result".to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rpc_response(response: Option<String>) -> Value {
        serde_json::from_str(&response.expect("a response")).expect("valid response JSON")
    }

    #[test]
    fn parses_local_and_remote_locations() {
        assert!(parse_location("   ").is_err());
        assert_eq!(
            parse_location("/tmp/vela").unwrap(),
            AgentLocation::Local(PathBuf::from("/tmp/vela"))
        );
        let home = glib::home_dir();
        assert_eq!(
            parse_location("~/Documents").unwrap(),
            AgentLocation::Local(home.join("Documents"))
        );
        assert_eq!(
            parse_location("file:///tmp/vela%20files").unwrap(),
            AgentLocation::Local(PathBuf::from("/tmp/vela files"))
        );
        match parse_location("sftp://user@host/home/user").unwrap() {
            AgentLocation::Remote(uri) => assert!(uri.starts_with("sftp://")),
            other => panic!("expected a remote location, got {other:?}"),
        }
    }

    #[test]
    fn search_arguments_default_to_content_whole_word() {
        let arguments = parse_search_arguments(&json!({ "query": "  needle  " })).unwrap();
        assert_eq!(arguments.query, "needle");
        assert!(arguments.root.is_none());
        assert!(!arguments.filename_only);
        assert!(!arguments.case_sensitive);
        assert!(arguments.whole_word);
        assert!(!arguments.regex);
        assert!(!arguments.include_hidden);
        assert!(!arguments.use_index);
        assert_eq!(arguments.file_type, FileTypeFilter::All);
        assert_eq!(arguments.limit, DEFAULT_SEARCH_LIMIT);
        let options = search_options(&arguments);
        assert!(options.whole_word);
        assert!(!options.use_index);
    }

    #[test]
    fn search_arguments_convert_options_and_aliases() {
        let arguments = parse_search_arguments(&json!({
            "query": "TODO",
            "root": "/tmp/root",
            "filename_only": true,
            "case_sensitive": true,
            "whole_word": false,
            "regex": true,
            "include_hidden": true,
            "use_index": true,
            "file_type": "Documents",
            "limit": 7
        }))
        .unwrap();
        assert_eq!(arguments.root.as_deref(), Some("/tmp/root"));
        assert!(arguments.filename_only);
        assert!(arguments.case_sensitive);
        assert!(!arguments.whole_word);
        assert!(arguments.regex);
        assert!(arguments.include_hidden);
        assert!(arguments.use_index);
        assert_eq!(arguments.file_type, FileTypeFilter::Documents);
        assert_eq!(arguments.limit, 7);
        let options = search_options(&arguments);
        assert!(options.filenames_only);
        assert!(options.case_sensitive);
        assert!(!options.whole_word);
        assert!(options.regex);
        assert!(options.include_hidden);
        assert!(options.use_index);
        assert_eq!(options.file_type, FileTypeFilter::Documents);

        let alias = parse_search_arguments(&json!({
            "query": "name",
            "location": "/tmp/root",
            "filenames_only": true
        }))
        .unwrap();
        assert_eq!(alias.root.as_deref(), Some("/tmp/root"));
        assert!(alias.filename_only);

        let matching_aliases = parse_search_arguments(&json!({
            "query": "name",
            "root": "/tmp/root",
            "location": "/tmp/root",
            "filename_only": true,
            "filenames_only": true
        }))
        .unwrap();
        assert_eq!(matching_aliases.root.as_deref(), Some("/tmp/root"));
        assert!(matching_aliases.filename_only);
    }

    #[test]
    fn search_arguments_reject_invalid_values() {
        assert!(parse_search_arguments(&json!({})).is_err());
        assert!(parse_search_arguments(&json!({ "query": "  " })).is_err());
        assert!(parse_search_arguments(&json!({ "query": "x", "limit": 0 })).is_err());
        assert!(parse_search_arguments(&json!({ "query": "x", "limit": 501 })).is_err());
        assert!(parse_search_arguments(&json!({ "query": "x", "limit": "10" })).is_err());
        assert!(parse_search_arguments(&json!({ "query": "x", "regex": "yes" })).is_err());
        assert!(parse_search_arguments(&json!({ "query": "x", "file_type": "ebooks" })).is_err());
        assert!(
            parse_search_arguments(&json!({
                "query": "x",
                "root": "/tmp",
                "location": "/var"
            }))
            .is_err()
        );
        assert!(
            parse_search_arguments(&json!({
                "query": "x",
                "filename_only": true,
                "filenames_only": false
            }))
            .is_err()
        );
    }

    #[test]
    fn tab_selection_requires_matching_index_or_id() {
        assert_eq!(resolve_tab_index(&json!({ "index": 2 }), 3).unwrap(), 2);
        assert_eq!(resolve_tab_index(&json!({ "id": 1 }), 3).unwrap(), 1);
        assert_eq!(
            resolve_tab_index(&json!({ "index": 1, "id": 1 }), 3).unwrap(),
            1
        );
        assert!(resolve_tab_index(&json!({ "index": 1, "id": 2 }), 3).is_err());
        assert!(resolve_tab_index(&json!({}), 3).is_err());
        assert!(resolve_tab_index(&json!({ "index": 3 }), 3).is_err());
        assert!(resolve_tab_index(&json!({ "index": 0 }), 0).is_err());
    }

    #[test]
    fn window_selection_defaults_to_active_then_last() {
        assert_eq!(resolve_window_index(&json!({}), 3, Some(1)).unwrap(), 1);
        assert_eq!(resolve_window_index(&json!({}), 3, None).unwrap(), 2);
        assert_eq!(
            resolve_window_index(&json!({ "window": 0 }), 3, Some(1)).unwrap(),
            0
        );
        assert!(resolve_window_index(&json!({ "window": 3 }), 3, Some(1)).is_err());
        assert!(resolve_window_index(&json!({ "window": -1 }), 3, Some(1)).is_err());
    }

    #[test]
    fn selection_summary_describes_counts() {
        assert_eq!(selection_summary(0, None), "No items selected");
        assert_eq!(
            selection_summary(1, Some("notes.txt")),
            "notes.txt selected"
        );
        assert_eq!(selection_summary(1, None), "1 item selected");
        assert_eq!(selection_summary(4, Some("notes.txt")), "4 items selected");
    }

    #[test]
    fn socket_path_is_fixed_in_the_runtime_directory() {
        assert_eq!(
            socket_path_in(Path::new("/run/user/1000"), None),
            PathBuf::from("/run/user/1000/sirius-vela.sock")
        );
        assert_eq!(
            socket_path_in(
                Path::new("/run/user/1000"),
                Some(Path::new("/tmp/custom-vela.sock"))
            ),
            PathBuf::from("/tmp/custom-vela.sock")
        );
    }

    #[test]
    fn mcp_initialize_echoes_protocol_and_advertises_tools() {
        let response = rpc_response(handle_mcp_line(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#,
        ));
        let result = &response["result"];
        assert_eq!(result["protocolVersion"], "2025-11-25");
        assert!(result["capabilities"]["tools"].is_object());
        assert_eq!(result["serverInfo"]["name"], APP_NAME);
        assert!(result["instructions"].as_str().is_some());
    }

    #[test]
    fn mcp_rejects_discover_and_unknown_methods() {
        let discover = rpc_response(handle_mcp_line(
            r#"{"jsonrpc":"2.0","id":2,"method":"server/discover"}"#,
        ));
        assert_eq!(discover["error"]["code"], -32601);
        assert_eq!(discover["error"]["message"], "Method not found");

        let unknown = rpc_response(handle_mcp_line(
            r#"{"jsonrpc":"2.0","id":3,"method":"resources/list"}"#,
        ));
        assert_eq!(unknown["error"]["code"], -32601);
    }

    #[test]
    fn mcp_tools_list_contains_required_tools() {
        let response = rpc_response(handle_mcp_line(
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/list"}"#,
        ));
        let tools = response["result"]["tools"].as_array().expect("tools array");
        let names = tools
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect::<Vec<_>>();
        for required in [
            "get_view",
            "get_selection",
            "list_tabs",
            "activate_tab",
            "open_location",
            "reveal_path",
            "search",
        ] {
            assert!(names.contains(&required), "missing tool {required}");
        }
        for tool in tools {
            assert!(tool.get("outputSchema").is_none());
        }
        assert!(!names.contains(&"trash"));
    }

    #[test]
    fn direct_protocol_hello_and_describe() {
        let hello = rpc_response(handle_line(
            r#"{"jsonrpc":"2.0","id":7,"method":"system.hello"}"#,
        ));
        assert_eq!(hello["result"]["app"], APP_NAME);
        assert_eq!(hello["result"]["protocol"], AGENT_PROTOCOL_VERSION);
        assert!(
            hello["result"]["capabilities"]
                .as_array()
                .is_some_and(|capabilities| capabilities.iter().any(|value| value == "search"))
        );

        let describe = rpc_response(handle_line(
            r#"{"jsonrpc":"2.0","id":8,"method":"agent.describe"}"#,
        ));
        assert_eq!(describe["result"]["server"]["name"], APP_NAME);
        assert!(describe["result"]["tools"].is_array());
    }

    #[test]
    fn direct_protocol_call_without_a_window_is_a_tool_error() {
        let response = rpc_response(handle_line(
            r#"{"jsonrpc":"2.0","id":9,"method":"agent.call","params":{"name":"get_view","arguments":{}}}"#,
        ));
        assert_eq!(response["result"]["isError"], true);
        assert!(
            response["result"]["content"][0]["text"]
                .as_str()
                .is_some_and(|text| text.contains("no open window"))
        );
    }
}
