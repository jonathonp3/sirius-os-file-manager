use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};

use glib::BoxedAnyObject;
use glib::ControlFlow;
use glib::variant::ToVariant;
use gtk4 as gtk;
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use walkdir::WalkDir;

const APP_ID: &str = "org.siriusos.Vela";
const FILE_MANAGER1_NAME: &str = "org.freedesktop.FileManager1";
const FILE_MANAGER1_PATH: &str = "/org/freedesktop/FileManager1";
const FILE_MANAGER1_SERVICE_FILE: &str = "org.freedesktop.FileManager1.service";
const FILE_MANAGER1_XML: &str = r#"
<node>
  <interface name="org.freedesktop.FileManager1">
    <method name="ShowItems">
      <arg type="as" name="uris" direction="in"/>
      <arg type="s" name="startup_id" direction="in"/>
    </method>
    <method name="ShowFolders">
      <arg type="as" name="uris" direction="in"/>
      <arg type="s" name="startup_id" direction="in"/>
    </method>
    <method name="ShowItemProperties">
      <arg type="as" name="uris" direction="in"/>
      <arg type="s" name="startup_id" direction="in"/>
    </method>
  </interface>
</node>
"#;
const FILE_ATTRIBUTES: &str = "standard::name,standard::display-name,standard::type,standard::icon,standard::content-type,standard::is-hidden,standard::size,time::modified";
const ICON_ZOOM_LEVELS: &[(i32, u32, i32)] = &[
    (32, 56, 10),
    (40, 68, 10),
    (48, 80, 10),
    (64, 100, 12),
    (96, 132, 16),
];
const DEFAULT_ICON_ZOOM: usize = 3;
const LIST_ZOOM_LEVELS: &[i32] = &[16, 20, 24, 32, 48, 64, 96];
const DEFAULT_LIST_ZOOM: usize = 2;
const THUMBNAIL_SIZE: i32 = 128;
const THUMBNAIL_CACHE_LIMIT: usize = 512;

mod search;
use search::{FileTypeFilter, SearchEvent, SearchHit, SearchOptions};

mod agent;
mod labels;
use labels::{Labels, parse_label_text};
mod bookmarks;
mod connections;
mod index;
mod nextcloud;
mod settings;
use bookmarks::BookmarkStore;
use connections::ConnectionStore;
use settings::Settings;

thread_local! {
    static WINDOW_STATES: RefCell<Vec<Rc<AppState>>> = RefCell::new(Vec::new());
    static SHARED_SETTINGS: RefCell<Option<Rc<RefCell<Settings>>>> = const { RefCell::new(None) };
    static THEME_PROVIDER: RefCell<Option<gtk::CssProvider>> = const { RefCell::new(None) };
    static THEME_PROVIDER_ATTACHED: Cell<bool> = const { Cell::new(false) };
    static THUMBNAIL_CACHE: RefCell<HashMap<ThumbnailKey, ThumbnailState>> =
        RefCell::new(HashMap::new());
    static THUMBNAIL_WAITERS: RefCell<Vec<ThumbnailWaiter>> = const { RefCell::new(Vec::new()) };
    static FILE_MANAGER_SERVICE_STARTED: Cell<bool> = const { Cell::new(false) };
    static FILE_MANAGER_SERVICE_CONNECTION: RefCell<Option<gio::DBusConnection>> =
        const { RefCell::new(None) };
    static FILE_MANAGER_SERVICE_NODE: RefCell<Option<gio::DBusNodeInfo>> =
        const { RefCell::new(None) };
}

fn shared_settings() -> Rc<RefCell<Settings>> {
    SHARED_SETTINGS.with(|slot| {
        slot.borrow_mut()
            .get_or_insert_with(|| Rc::new(RefCell::new(Settings::load())))
            .clone()
    })
}

fn shared_theme_provider() -> gtk::CssProvider {
    THEME_PROVIDER.with(|slot| {
        slot.borrow_mut()
            .get_or_insert_with(|| {
                let provider = gtk::CssProvider::new();
                provider.load_from_string("");
                provider
            })
            .clone()
    })
}

struct BundledTheme {
    name: &'static str,
    light: Option<&'static str>,
    dark: &'static str,
}

const BUNDLED_THEMES: &[BundledTheme] = &[
    BundledTheme {
        name: "Sweet",
        light: Some(include_str!("../themes/libadwaita/Sweet/light.css")),
        dark: include_str!("../themes/libadwaita/Sweet/dark.css"),
    },
    BundledTheme {
        name: "Sweet-Ambar",
        light: Some(include_str!("../themes/libadwaita/Sweet-Ambar/light.css")),
        dark: include_str!("../themes/libadwaita/Sweet-Ambar/dark.css"),
    },
    BundledTheme {
        name: "Sweet-Ambar-Blue",
        light: Some(include_str!(
            "../themes/libadwaita/Sweet-Ambar-Blue/light.css"
        )),
        dark: include_str!("../themes/libadwaita/Sweet-Ambar-Blue/dark.css"),
    },
    BundledTheme {
        name: "Sweet-Ambar-Blue-Dark",
        light: None,
        dark: include_str!("../themes/libadwaita/Sweet-Ambar-Blue-Dark/dark.css"),
    },
    BundledTheme {
        name: "Sweet-Dark",
        light: None,
        dark: include_str!("../themes/libadwaita/Sweet-Dark/dark.css"),
    },
    BundledTheme {
        name: "Sweet-mars",
        light: None,
        dark: include_str!("../themes/libadwaita/Sweet-mars/dark.css"),
    },
    BundledTheme {
        name: "Space-dark",
        light: Some(include_str!("../themes/libadwaita/Space-dark/light.css")),
        dark: include_str!("../themes/libadwaita/Space-dark/dark.css"),
    },
];

enum ThemeCss {
    File(PathBuf),
    Text(&'static str),
}

struct ResolvedTheme {
    css: Option<ThemeCss>,
    status: String,
}

fn theme_overlay_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![
        glib::user_data_dir().join("themes"),
        glib::home_dir().join(".themes"),
    ];
    dirs.extend(
        glib::system_data_dirs()
            .into_iter()
            .map(|directory| directory.join("themes")),
    );
    dirs
}

fn safe_theme_name(theme_name: &str) -> bool {
    !theme_name.is_empty() && theme_name != "." && theme_name != ".." && !theme_name.contains('/')
}

fn find_theme_directory_overlay_in(
    theme_dirs: &[PathBuf],
    theme_name: &str,
    dark: bool,
) -> Option<(PathBuf, bool)> {
    if !safe_theme_name(theme_name) {
        return None;
    }
    let preferred = if dark { "dark.css" } else { "light.css" };
    let fallback = if dark { "light.css" } else { "dark.css" };
    for theme_root in theme_dirs {
        let overlay_dir = theme_root.join(theme_name).join("libadwaita");
        let candidates = [(preferred, dark), (fallback, !dark)];
        for (filename, used_dark) in candidates {
            let path = overlay_dir.join(filename);
            if path.is_file() {
                return Some((path, used_dark));
            }
        }
    }
    None
}

fn bundled_theme(theme_name: &str, dark: bool) -> Option<(&'static str, bool)> {
    let theme = BUNDLED_THEMES
        .iter()
        .find(|theme| theme.name == theme_name)?;
    if dark {
        Some((theme.dark, true))
    } else if let Some(light) = theme.light {
        Some((light, false))
    } else {
        Some((theme.dark, true))
    }
}

fn auto_theme_status(theme_name: &str, dark: bool, source: &str) -> String {
    let mode = if dark { "dark" } else { "light" };
    format!("Automatic — {theme_name} ({mode}, {source})")
}

fn resolve_theme(settings: &Settings, theme_name: &str, dark: bool) -> ResolvedTheme {
    if let Some(path) = settings.theme_path.as_deref() {
        let path = PathBuf::from(path);
        let css = path.is_file().then(|| ThemeCss::File(path.clone()));
        return ResolvedTheme {
            css,
            status: path.display().to_string(),
        };
    }

    if let Some((path, used_dark)) =
        find_theme_directory_overlay_in(&theme_overlay_dirs(), theme_name, dark)
    {
        return ResolvedTheme {
            css: Some(ThemeCss::File(path)),
            status: auto_theme_status(theme_name, used_dark, "theme directory"),
        };
    }

    if let Some((css, used_dark)) = bundled_theme(theme_name, dark) {
        return ResolvedTheme {
            css: Some(ThemeCss::Text(css)),
            status: auto_theme_status(theme_name, used_dark, "built-in"),
        };
    }

    ResolvedTheme {
        css: None,
        status: "Using the system theme".to_string(),
    }
}

fn apply_theme_resolution(provider: &gtk::CssProvider, resolution: &ResolvedTheme) {
    match &resolution.css {
        Some(ThemeCss::File(path)) => provider.load_from_path(path),
        Some(ThemeCss::Text(css)) => provider.load_from_string(css),
        None => provider.load_from_string(""),
    }
}

fn current_theme_resolution(
    settings: &Settings,
    interface_settings: &gio::Settings,
    dark: bool,
) -> ResolvedTheme {
    resolve_theme(settings, &interface_settings.string("gtk-theme"), dark)
}

#[derive(Clone)]
struct Place {
    label: String,
    icon: String,
    file: Option<gio::File>,
    uri: String,
    mount: Option<gio::Mount>,
    bookmark_uri: Option<String>,
    connection_uri: Option<String>,
}

impl Place {
    fn file(&self) -> gio::File {
        self.file
            .clone()
            .unwrap_or_else(|| gio::File::for_uri(&self.uri))
    }

    fn path(&self) -> Option<PathBuf> {
        self.file.as_ref().and_then(|file| file.path())
    }
}

#[derive(Clone)]
struct FileEntry {
    file: gio::File,
    name: String,
    is_dir: bool,
    is_hidden: bool,
    detail: String,
    size: String,
    modified: String,
    size_bytes: u64,
    modified_unix: i64,
    icon: Option<gio::Icon>,
    is_image: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileClipboard {
    items: Vec<String>,
    cut: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ThumbnailKey {
    path: PathBuf,
    modified_unix: i64,
    size_bytes: u64,
}

enum ThumbnailState {
    Loading,
    Ready(gtk::gdk::Texture),
    Failed,
}

struct ThumbnailWaiter {
    key: ThumbnailKey,
    list_item: glib::WeakRef<gtk::ListItem>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConflictPolicy {
    Replace,
    Skip,
    KeepBoth,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SortColumn {
    Name,
    Size,
    Modified,
}

#[derive(Clone)]
struct OperationRequest {
    sources: Vec<PathBuf>,
    destination: PathBuf,
    cut: bool,
    consume_clipboard: bool,
    policy: ConflictPolicy,
}

#[derive(Clone)]
struct RemoteOperationRequest {
    sources: Vec<String>,
    destination: String,
    cut: bool,
    consume_clipboard: bool,
    policy: ConflictPolicy,
}

#[derive(Clone)]
enum OperationJob {
    Local(OperationRequest),
    Remote(RemoteOperationRequest),
}

#[derive(Debug)]
enum OperationEvent {
    Progress {
        completed: usize,
        total: usize,
        current: String,
    },
    Finished {
        copied: usize,
        moved: usize,
        skipped: usize,
        errors: Vec<String>,
        cancelled: bool,
        undo: Option<UndoEntry>,
    },
}

#[derive(Clone)]
struct BrowserTab {
    uri: String,
    title: String,
    history: Vec<String>,
    history_index: usize,
    page: adw::TabPage,
    body: gtk::Box,
}

#[derive(Clone, Copy)]
enum CompressionMethod {
    TarXz,
    Zip,
    EncryptedZip,
}

impl CompressionMethod {
    fn extension(self) -> &'static str {
        match self {
            CompressionMethod::TarXz => ".tar.xz",
            CompressionMethod::Zip | CompressionMethod::EncryptedZip => ".zip",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArchiveKind {
    Tar,
    Zip,
}

#[derive(Clone, Copy)]
enum NewDocumentFormat {
    None,
    Text,
    Markdown,
    Shell,
    Odt,
    Ods,
    Odp,
}

impl NewDocumentFormat {
    fn extension(self) -> Option<&'static str> {
        match self {
            NewDocumentFormat::None => None,
            NewDocumentFormat::Text => Some(".txt"),
            NewDocumentFormat::Markdown => Some(".md"),
            NewDocumentFormat::Shell => Some(".sh"),
            NewDocumentFormat::Odt => Some(".odt"),
            NewDocumentFormat::Ods => Some(".ods"),
            NewDocumentFormat::Odp => Some(".odp"),
        }
    }
}

#[derive(Clone, Debug)]
enum UndoEntry {
    Copy { paths: Vec<PathBuf> },
    Move { pairs: Vec<(PathBuf, PathBuf)> },
    Trash { paths: Vec<PathBuf> },
    Rename { from: PathBuf, to: PathBuf },
    NewFolder { path: PathBuf },
    NewFile { path: PathBuf },
    Compress { path: PathBuf },
}

struct AppState {
    window: adw::ApplicationWindow,
    header_title: gtk::Label,
    location_entry: gtk::Entry,
    location_stack: gtk::Stack,
    location_toggle: gtk::ToggleButton,
    breadcrumb_box: gtk::Box,
    back_button: gtk::Button,
    forward_button: gtk::Button,
    up_button: gtk::Button,
    places: RefCell<Vec<Place>>,
    store: gio::ListStore,
    file_selection: gtk::MultiSelection,
    file_list_view: gtk::ListView,
    file_view_stack: gtk::Stack,
    list_scroll: gtk::ScrolledWindow,
    grid_scroll: gtk::ScrolledWindow,
    current_file: RefCell<Option<gio::File>>,
    directory_monitor: RefCell<Option<gio::FileMonitor>>,
    monitor_debounce: RefCell<Option<glib::SourceId>>,
    monitor_suppressed: Cell<u32>,
    pending_selection: RefCell<Option<PathBuf>>,
    pending_extra_selection: RefCell<Vec<PathBuf>>,
    history: RefCell<Vec<String>>,
    history_index: Cell<usize>,
    show_hidden: Cell<bool>,
    folders_first: Cell<bool>,
    sort_column: Cell<SortColumn>,
    sort_reverse: Cell<bool>,
    status: gtk::Label,
    generation: Cell<u64>,
    stack: gtk::Stack,
    search_entry: gtk::SearchEntry,
    search_toggle: gtk::ToggleButton,
    search_store: gio::ListStore,
    search_selection: gtk::SingleSelection,
    search_open_folder_button: gtk::Button,
    search_open_sagitta_button: gtk::Button,
    search_open_pdf_button: gtk::Button,
    search_open_office_button: gtk::Button,
    search_cancel_button: gtk::Button,
    search_mode: gtk::DropDown,
    search_type: gtk::DropDown,
    search_date: gtk::DropDown,
    search_size: gtk::DropDown,
    search_scope: gtk::DropDown,
    search_custom_root: RefCell<Option<PathBuf>>,
    search_label: gtk::Entry,
    search_use_index: gtk::CheckButton,
    search_remote: gtk::CheckButton,
    search_query: RefCell<Option<String>>,
    search_options: RefCell<Option<SearchOptions>>,
    labels: RefCell<Labels>,
    file_clipboard: RefCell<Option<FileClipboard>>,
    file_drag_active: Cell<bool>,
    operation_queue: RefCell<VecDeque<OperationJob>>,
    operation_rx: RefCell<Option<Receiver<OperationEvent>>>,
    operation_cancel: RefCell<Option<Arc<AtomicBool>>>,
    operation_gio_cancel: RefCell<Option<gio::Cancellable>>,
    operation_active: Cell<bool>,
    operation_window: adw::Window,
    operation_heading: gtk::Label,
    operation_detail: gtk::Label,
    operation_progress: gtk::ProgressBar,
    operation_cancel_button: gtk::Button,
    operation_done_button: gtk::Button,
    operation_open_button: gtk::Button,
    operation_destination: RefCell<Option<gio::File>>,
    operation_cut: Cell<bool>,
    tabs: RefCell<Vec<BrowserTab>>,
    active_tab: Cell<usize>,
    tab_view: adw::TabView,
    selecting_tab: Cell<bool>,
    sidebar: gtk::ListBox,
    volume_monitor: gio::VolumeMonitor,
    bookmarks: RefCell<BookmarkStore>,
    connections: RefCell<ConnectionStore>,
    settings: Rc<RefCell<Settings>>,
    interface_settings: gio::Settings,
    settings_dialog: RefCell<Option<adw::PreferencesDialog>>,
    icon_zoom: Cell<usize>,
    list_zoom: Cell<usize>,
    undo_stack: RefCell<Vec<UndoEntry>>,
    theme_provider: gtk::CssProvider,
    theme_status: RefCell<String>,
    theme_row: RefCell<Option<adw::ActionRow>>,
    hidden_toggle: gtk::CheckButton,
    folders_toggle: gtk::CheckButton,
    icons_toggle: gtk::CheckButton,
    search_rx: RefCell<Option<Receiver<SearchEvent>>>,
    search_cancel: RefCell<Option<Arc<AtomicBool>>>,
    search_debounce: RefCell<Option<glib::SourceId>>,
}

fn register_window_state(state: &Rc<AppState>) {
    WINDOW_STATES.with(|states| states.borrow_mut().push(state.clone()));
}

fn state_for_window<W: IsA<gtk::Window>>(window: &W) -> Option<Rc<AppState>> {
    let window = window.upcast_ref::<gtk::Window>();
    WINDOW_STATES.with(|states| {
        states
            .borrow()
            .iter()
            .find(|state| state.window.upcast_ref::<gtk::Window>() == window)
            .cloned()
    })
}

fn state_for_widget<W: IsA<gtk::Widget>>(widget: &W) -> Option<Rc<AppState>> {
    let root = widget.root()?;
    let window = root.downcast::<gtk::Window>().ok()?;
    state_for_window(&window)
}

fn active_window_state() -> Option<Rc<AppState>> {
    WINDOW_STATES.with(|states| {
        let states = states.borrow();
        states
            .iter()
            .find(|state| state.window.is_active())
            .cloned()
            .or_else(|| states.last().cloned())
    })
}

fn window_states() -> Vec<Rc<AppState>> {
    WINDOW_STATES.with(|states| states.borrow().clone())
}

fn remove_window_state<W: IsA<gtk::Window>>(window: &W) -> usize {
    let window = window.upcast_ref::<gtk::Window>();
    WINDOW_STATES.with(|states| {
        let mut states = states.borrow_mut();
        states.retain(|state| state.window.upcast_ref::<gtk::Window>() != window);
        states.len()
    })
}

fn main() -> glib::ExitCode {
    if std::env::args().skip(1).any(|argument| argument == "--mcp") {
        return agent::run_mcp();
    }
    if std::env::args().any(|argument| argument == "--version") {
        println!("vela {}", env!("CARGO_PKG_VERSION"));
        return glib::ExitCode::SUCCESS;
    }

    let application = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_OPEN)
        .build();
    application.connect_startup(|_| {
        if let Err(error) = agent::start() {
            eprintln!("vela: agent socket unavailable: {error}");
        }
    });
    application.connect_shutdown(|_| agent::shutdown());
    application.connect_activate(build_ui);
    application.connect_open(|application, files, _| {
        if active_window_state().is_none() {
            build_ui(application);
        }
        if let Some(state) = active_window_state() {
            state.open_external_files(files);
        }
    });
    application.run()
}

fn build_ui(application: &adw::Application) {
    let settings_state = shared_settings();
    let settings = settings_state.borrow().clone();
    let interface_settings = gio::Settings::new("org.gnome.desktop.interface");
    let window = adw::ApplicationWindow::builder()
        .application(application)
        .title("Vela")
        .default_width(settings.window_width.unwrap_or(1100))
        .default_height(settings.window_height.unwrap_or(720))
        .build();
    let theme_provider = shared_theme_provider();
    let theme_resolution = current_theme_resolution(
        &settings,
        &interface_settings,
        adw::StyleManager::default().is_dark(),
    );
    apply_theme_resolution(&theme_provider, &theme_resolution);
    let theme_status = theme_resolution.status;
    if let Some(display) = gtk::gdk::Display::default() {
        if !THEME_PROVIDER_ATTACHED.with(|attached| attached.replace(true)) {
            let layout_provider = gtk::CssProvider::new();
            layout_provider.load_from_string(
                "listview.vela-file-list > row { margin: 1px 6px; border-radius: 6px; }\n.vela-file-row.drop-target { background-color: alpha(@accent_bg_color, 0.18); border-radius: 6px; }",
            );
            gtk::style_context_add_provider_for_display(
                &display,
                &layout_provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
            gtk::style_context_add_provider_for_display(
                &display,
                &theme_provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
    }

    let header = adw::HeaderBar::new();
    let back_button = gtk::Button::from_icon_name("go-previous-symbolic");
    back_button.set_tooltip_text(Some("Back"));
    let forward_button = gtk::Button::from_icon_name("go-next-symbolic");
    forward_button.set_tooltip_text(Some("Forward"));
    let up_button = gtk::Button::from_icon_name("go-up-symbolic");
    up_button.set_tooltip_text(Some("Up"));
    let reload_button = gtk::Button::from_icon_name("view-refresh-symbolic");
    reload_button.set_tooltip_text(Some("Reload"));
    let header_title = gtk::Label::new(Some("Vela"));
    header_title.add_css_class("title");
    header_title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    header_title.set_max_width_chars(32);
    header.pack_start(&back_button);
    header.pack_start(&forward_button);
    header.pack_start(&up_button);
    header.pack_start(&reload_button);

    let hidden_toggle = gtk::CheckButton::with_label("Show hidden files");
    hidden_toggle.set_tooltip_text(Some("Show hidden files (Ctrl+H)"));
    hidden_toggle.set_active(settings.show_hidden);
    let folders_toggle = gtk::CheckButton::with_label("Folders before files");
    folders_toggle.set_active(settings.folders_first);
    let options_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    options_box.set_margin_top(10);
    options_box.set_margin_bottom(10);
    options_box.set_margin_start(10);
    options_box.set_margin_end(10);
    options_box.append(&hidden_toggle);
    options_box.append(&folders_toggle);
    let icons_toggle = gtk::CheckButton::with_label("Icon view");
    icons_toggle.set_tooltip_text(Some("Show files as a grid of icons (Ctrl+I)"));
    icons_toggle.set_active(settings.icon_view);
    options_box.append(&icons_toggle);
    let zoom_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    let zoom_out_button = gtk::Button::from_icon_name("zoom-out-symbolic");
    zoom_out_button.set_tooltip_text(Some("Smaller icons (Ctrl+-)"));
    let zoom_in_button = gtk::Button::from_icon_name("zoom-in-symbolic");
    zoom_in_button.set_tooltip_text(Some("Larger icons (Ctrl+=)"));
    let zoom_reset_button = gtk::Button::with_label("Reset");
    zoom_reset_button.set_tooltip_text(Some("Reset icon size (Ctrl+0)"));
    zoom_box.append(&zoom_out_button);
    zoom_box.append(&zoom_in_button);
    zoom_box.append(&zoom_reset_button);
    options_box.append(&zoom_box);
    let labels_button = gtk::Button::with_label("Labels…");
    labels_button.set_tooltip_text(Some("Edit labels for the selected item"));
    options_box.append(&labels_button);
    let options_popover = gtk::Popover::new();
    options_popover.set_child(Some(&options_box));
    let options_button = gtk::MenuButton::new();
    options_button.set_icon_name("preferences-system-symbolic");
    options_button.set_tooltip_text(Some("View options"));
    options_button.set_popover(Some(&options_popover));
    header.pack_end(&options_button);

    let sort_by_section = gio::Menu::new();
    for (label, value) in [("Name", "name"), ("Size", "size"), ("Modified", "modified")] {
        let item = gio::MenuItem::new(Some(label), None);
        let target = value.to_variant();
        item.set_action_and_target_value(Some("win.sort-by"), Some(&target));
        sort_by_section.append_item(&item);
    }
    let sort_order_section = gio::Menu::new();
    sort_order_section.append(Some("Reverse order"), Some("win.sort-reverse"));
    let sort_menu = gio::Menu::new();
    sort_menu.append_section(None, &sort_by_section);
    sort_menu.append_section(None, &sort_order_section);
    let sort_button = gtk::MenuButton::new();
    sort_button.set_icon_name("view-sort-ascending-symbolic");
    sort_button.set_tooltip_text(Some("Sort"));
    sort_button.set_menu_model(Some(&sort_menu));
    sort_button.add_css_class("flat");
    header.pack_end(&sort_button);

    let file_menu = gio::Menu::new();
    file_menu.append(Some("Undo"), Some("win.undo"));
    file_menu.append(Some("New Tab"), Some("win.new-tab"));
    file_menu.append(Some("Close Tab"), Some("win.close-tab"));
    file_menu.append(Some("New Folder"), Some("win.new-folder"));
    file_menu.append(Some("Rename…"), Some("win.rename"));
    file_menu.append(Some("Copy"), Some("win.copy"));
    file_menu.append(Some("Cut"), Some("win.cut"));
    file_menu.append(Some("Paste"), Some("win.paste"));
    file_menu.append(Some("Move to Trash"), Some("win.trash"));
    file_menu.append(Some("Delete Permanently"), Some("win.delete-permanently"));
    file_menu.append(Some("Copy Path"), Some("win.copy-path"));
    file_menu.append(Some("Add Bookmark"), Some("win.bookmark"));
    file_menu.append(Some("Connect to Server…"), Some("win.connect-server"));
    file_menu.append(Some("Connect to Nextcloud…"), Some("win.connect-nextcloud"));
    file_menu.append(Some("Settings…"), Some("win.settings"));
    file_menu.append(Some("About Vela"), Some("win.about"));
    let file_menu_button = gtk::MenuButton::new();
    file_menu_button.set_icon_name("open-menu-symbolic");
    file_menu_button.set_tooltip_text(Some("File actions"));
    file_menu_button.set_menu_model(Some(&file_menu));
    header.pack_end(&file_menu_button);

    let location_entry = gtk::Entry::new();
    location_entry.set_placeholder_text(Some("Enter a path or URI"));
    location_entry.set_hexpand(true);
    let breadcrumb_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    breadcrumb_box.set_hexpand(true);
    breadcrumb_box.set_valign(gtk::Align::Center);
    let breadcrumb_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Automatic)
        .vscrollbar_policy(gtk::PolicyType::Never)
        .hexpand(true)
        .child(&breadcrumb_box)
        .build();
    let location_stack = gtk::Stack::new();
    location_stack.set_hexpand(true);
    location_stack.add_named(&breadcrumb_scroll, Some("breadcrumbs"));
    location_stack.add_named(&location_entry, Some("path"));
    location_stack.set_visible_child_name("breadcrumbs");
    let location_toggle = gtk::ToggleButton::new();
    location_toggle.set_icon_name("document-edit-symbolic");
    location_toggle.set_tooltip_text(Some("Edit location (Ctrl+L)"));
    location_toggle.add_css_class("flat");
    let search_entry = gtk::SearchEntry::new();
    search_entry.set_placeholder_text(Some("Search"));
    search_entry.set_width_chars(20);
    search_entry.set_tooltip_text(Some("Search file contents recursively in this folder"));
    let case_button = gtk::CheckButton::with_label("Match case");
    case_button.set_tooltip_text(Some("Match case"));
    let whole_button = gtk::CheckButton::with_label("Whole word");
    whole_button.set_tooltip_text(Some("Whole word"));
    whole_button.set_active(true);
    let regex_button = gtk::CheckButton::with_label("Regular expression");
    regex_button.set_tooltip_text(Some("Regular expression"));
    let search_options_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    search_options_box.set_margin_top(10);
    search_options_box.set_margin_bottom(10);
    search_options_box.set_margin_start(10);
    search_options_box.set_margin_end(10);
    search_options_box.append(&case_button);
    search_options_box.append(&whole_button);
    search_options_box.append(&regex_button);
    let search_options_popover = gtk::Popover::new();
    search_options_popover.set_child(Some(&search_options_box));
    let search_options_button = gtk::MenuButton::new();
    search_options_button.set_icon_name("emblem-system-symbolic");
    search_options_button.set_tooltip_text(Some("Search options"));
    search_options_button.set_direction(gtk::ArrowType::Up);
    search_options_button.set_popover(Some(&search_options_popover));
    search_options_button.add_css_class("flat");
    let search_toggle = gtk::ToggleButton::new();
    search_toggle.set_icon_name("system-search-symbolic");
    search_toggle.set_tooltip_text(Some("Search files (Ctrl+F)"));
    search_toggle.add_css_class("flat");
    let search_title_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    search_title_box.set_halign(gtk::Align::Center);
    search_title_box.append(&search_entry);
    search_title_box.append(&search_options_button);
    location_stack.add_named(&search_title_box, Some("search"));
    let title_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    title_box.set_hexpand(true);
    title_box.append(&location_stack);
    title_box.append(&location_toggle);
    title_box.append(&search_toggle);
    header.set_title_widget(Some(&title_box));

    let sidebar = gtk::ListBox::new();
    sidebar.add_css_class("navigation-sidebar");
    sidebar.set_selection_mode(gtk::SelectionMode::Single);
    let connections = ConnectionStore::load();
    let bookmarks = BookmarkStore::load();
    let mut places = build_places(settings.show_fstab_mounts, &bookmarks);
    append_saved_places(&mut places, &connections);
    for place in &places {
        sidebar.append(&place_row(place));
    }
    let sidebar_scroll = gtk::ScrolledWindow::new();
    sidebar_scroll.set_overlay_scrolling(false);
    sidebar_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Always);
    sidebar_scroll.set_child(Some(&sidebar));
    sidebar_scroll.set_size_request(120, -1);

    let store = gio::ListStore::new::<BoxedAnyObject>();
    let selection = gtk::MultiSelection::new(Some(store.clone()));
    let list_view = gtk::ListView::new(Some(selection.clone()), Some(file_list_factory()));
    list_view.set_single_click_activate(false);
    list_view.set_show_separators(false);
    list_view.add_css_class("vela-file-list");
    list_view.set_vexpand(true);
    list_view.set_hexpand(true);
    let list_scroll = gtk::ScrolledWindow::new();
    list_scroll.set_overlay_scrolling(false);
    list_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Always);
    list_scroll.set_child(Some(&list_view));
    list_scroll.set_hexpand(true);
    list_scroll.set_vexpand(true);
    let list_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
    list_page.set_hexpand(true);
    list_page.set_vexpand(true);
    list_page.append(&list_scroll);
    let grid_view = gtk::GridView::new(Some(selection.clone()), Some(icon_grid_factory()));
    grid_view.set_single_click_activate(false);
    grid_view.set_min_columns(1);
    grid_view.set_max_columns(64);
    grid_view.set_hexpand(true);
    grid_view.set_vexpand(true);
    attach_empty_space_context_menu(&list_view);
    attach_empty_space_context_menu(&grid_view);
    let grid_scroll = gtk::ScrolledWindow::new();
    grid_scroll.set_overlay_scrolling(false);
    grid_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Always);
    grid_scroll.set_child(Some(&grid_view));
    grid_scroll.set_hexpand(true);
    grid_scroll.set_vexpand(true);
    let file_view_stack = gtk::Stack::new();
    file_view_stack.add_named(&list_page, Some("list"));
    file_view_stack.add_named(&grid_scroll, Some("grid"));
    file_view_stack.set_visible_child_name(if settings.icon_view { "grid" } else { "list" });
    file_view_stack.set_hexpand(true);
    file_view_stack.set_vexpand(true);

    let search_store = gio::ListStore::new::<BoxedAnyObject>();
    let search_selection = gtk::SingleSelection::new(Some(search_store.clone()));
    search_selection.set_autoselect(false);
    search_selection.set_can_unselect(true);
    let search_view = gtk::ListView::new(
        Some(search_selection.clone()),
        Some(search_result_factory()),
    );
    search_view.set_single_click_activate(false);
    search_view.set_show_separators(true);
    search_view.set_vexpand(true);
    search_view.set_hexpand(true);
    let search_scroll = gtk::ScrolledWindow::new();
    search_scroll.set_overlay_scrolling(false);
    search_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Always);
    search_scroll.set_child(Some(&search_view));
    search_scroll.set_hexpand(true);
    search_scroll.set_vexpand(true);
    let search_open_folder_button = gtk::Button::with_label("Open Containing Folder");
    search_open_folder_button.set_sensitive(false);
    let search_open_sagitta_button = gtk::Button::with_label("Open in Sagitta");
    search_open_sagitta_button.set_tooltip_text(Some(
        "Open the selected text result in Sagitta at the matching line",
    ));
    search_open_sagitta_button.set_sensitive(false);
    let search_open_pdf_button = gtk::Button::with_label("Open PDF at Match");
    search_open_pdf_button
        .set_tooltip_text(Some("Open the selected PDF result at the matching page"));
    search_open_pdf_button.set_sensitive(false);
    let search_open_office_button = gtk::Button::with_label("Open Office at Match");
    search_open_office_button.set_tooltip_text(Some(
        "Convert the selected office result to PDF and open the matching page",
    ));
    search_open_office_button.set_sensitive(false);
    let search_cancel_button = gtk::Button::with_label("Cancel");
    search_cancel_button.set_sensitive(false);
    let search_scope = gtk::DropDown::from_strings(&[
        "Current folder",
        "Home",
        "Desktop",
        "Documents",
        "Downloads",
        "Custom folder…",
    ]);
    search_scope.set_tooltip_text(Some("Search location"));
    let search_mode = gtk::DropDown::from_strings(&["Contents", "File names"]);
    search_mode.set_tooltip_text(Some("Search file contents or file names"));
    let search_type = gtk::DropDown::from_strings(&[
        "All types",
        "Text & code",
        "Documents",
        "Images",
        "Audio",
        "Video",
        "Archives",
    ]);
    search_type.set_tooltip_text(Some("File type filter"));
    let search_date =
        gtk::DropDown::from_strings(&["Any time", "Last 24 hours", "Last 7 days", "Last 30 days"]);
    search_date.set_tooltip_text(Some("Modified date filter"));
    let search_size = gtk::DropDown::from_strings(&[
        "Up to 1 MB",
        "Up to 8 MB",
        "Up to 32 MB",
        "Up to 128 MB",
        "No size limit",
    ]);
    search_size.set_selected(1);
    search_size.set_tooltip_text(Some("Maximum file size for content search"));
    let search_label = gtk::Entry::new();
    search_label.set_placeholder_text(Some("Label"));
    search_label.set_width_chars(10);
    search_label.set_tooltip_text(Some("Only include files with this label"));
    let search_use_index = gtk::CheckButton::with_label("Use index");
    search_use_index.set_active(settings.use_search_index);
    search_use_index.set_tooltip_text(Some(
        "Use Vela's local index for whole-word, case-insensitive content searches",
    ));
    let search_remote = gtk::CheckButton::with_label("Remote");
    search_remote.set_tooltip_text(Some(
        "Explicitly allow content search in a remote current location",
    ));
    let search_filters = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    search_filters.set_margin_top(6);
    search_filters.set_margin_start(8);
    search_filters.set_margin_end(8);
    search_filters.append(&search_scope);
    search_filters.append(&search_mode);
    search_filters.append(&search_type);
    search_filters.append(&search_date);
    search_filters.append(&search_size);
    search_filters.append(&search_label);
    let search_actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    search_actions.set_margin_bottom(6);
    search_actions.set_margin_start(8);
    search_actions.set_margin_end(8);
    search_actions.append(&search_use_index);
    search_actions.append(&search_remote);
    search_actions.append(&search_open_sagitta_button);
    search_actions.append(&search_open_pdf_button);
    search_actions.append(&search_open_office_button);
    search_actions.append(&search_open_folder_button);
    search_actions.append(&search_cancel_button);
    let search_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
    search_page.append(&search_filters);
    search_page.append(&search_actions);
    search_page.append(&search_scroll);

    let stack = gtk::Stack::new();
    stack.add_named(&file_view_stack, Some("files"));
    stack.add_named(&search_page, Some("search"));
    stack.set_visible_child_name("files");
    stack.set_hexpand(true);
    stack.set_vexpand(true);

    let tab_view = adw::TabView::new();
    tab_view.set_hexpand(true);
    tab_view.set_vexpand(true);
    let tab_bar = adw::TabBar::new();
    tab_bar.set_view(Some(&tab_view));
    let new_tab_button = gtk::Button::from_icon_name("list-add-symbolic");
    new_tab_button.add_css_class("flat");
    new_tab_button.set_tooltip_text(Some("New tab"));
    tab_bar.set_end_action_widget(Some(&new_tab_button));

    let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    paned.set_start_child(Some(&sidebar_scroll));
    paned.set_end_child(Some(&tab_view));
    paned.set_position(220);
    paned.set_resize_start_child(true);
    paned.set_shrink_start_child(true);
    paned.set_vexpand(true);

    let status = gtk::Label::new(Some("Ready"));
    status.set_xalign(0.0);
    status.set_margin_top(4);
    status.set_margin_bottom(6);
    status.set_margin_start(10);
    status.set_margin_end(10);
    status.add_css_class("dim-label");

    let operation_window = adw::Window::builder()
        .application(application)
        .title("File Operations")
        .transient_for(&window)
        .modal(false)
        .default_width(460)
        .build();
    let operation_heading = gtk::Label::new(None);
    operation_heading.set_xalign(0.0);
    operation_heading.add_css_class("title");
    let operation_detail = gtk::Label::new(None);
    operation_detail.set_xalign(0.0);
    operation_detail.set_wrap(true);
    operation_detail.add_css_class("dim-label");
    let operation_progress = gtk::ProgressBar::new();
    operation_progress.set_hexpand(true);
    let operation_cancel_button = gtk::Button::with_label("Cancel");
    let operation_done_button = gtk::Button::with_label("Done");
    operation_done_button.add_css_class("suggested-action");
    operation_done_button.set_visible(false);
    let operation_open_button = gtk::Button::with_label("Open Destination");
    operation_open_button.set_visible(false);
    let operation_buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    operation_buttons.set_halign(gtk::Align::End);
    operation_buttons.append(&operation_cancel_button);
    operation_buttons.append(&operation_open_button);
    operation_buttons.append(&operation_done_button);
    let operation_content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    operation_content.set_margin_top(18);
    operation_content.set_margin_bottom(18);
    operation_content.set_margin_start(18);
    operation_content.set_margin_end(18);
    operation_content.append(&operation_heading);
    operation_content.append(&operation_detail);
    operation_content.append(&operation_progress);
    operation_content.append(&operation_buttons);
    let operation_header = adw::HeaderBar::new();
    let operation_toolbar = adw::ToolbarView::new();
    operation_toolbar.add_top_bar(&operation_header);
    operation_toolbar.set_content(Some(&operation_content));
    operation_window.set_content(Some(&operation_toolbar));

    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&paned);
    content.append(&status);

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.add_top_bar(&tab_bar);
    toolbar.set_content(Some(&content));
    window.set_content(Some(&toolbar));

    let home_file = gio::File::for_path(glib::home_dir());
    let initial_body = gtk::Box::new(gtk::Orientation::Vertical, 0);
    initial_body.set_hexpand(true);
    initial_body.set_vexpand(true);
    initial_body.append(&stack);
    let initial_page = tab_view.append(&initial_body);
    initial_page.set_title("Home");
    initial_page.set_tooltip(&home_file.uri());
    initial_page.set_icon(Some(&gio::ThemedIcon::new("go-home-symbolic")));
    tab_view.set_selected_page(&initial_page);
    let initial_tabs = vec![BrowserTab {
        uri: home_file.uri().to_string(),
        title: "Home".to_string(),
        history: Vec::new(),
        history_index: 0,
        page: initial_page,
        body: initial_body,
    }];
    let initial_icon_zoom = settings
        .icon_zoom
        .min(ICON_ZOOM_LEVELS.len().saturating_sub(1));
    let initial_list_zoom = settings
        .list_zoom
        .min(LIST_ZOOM_LEVELS.len().saturating_sub(1));
    let state = Rc::new(AppState {
        window: window.clone(),
        header_title: header_title.clone(),
        location_entry: location_entry.clone(),
        location_stack: location_stack.clone(),
        location_toggle: location_toggle.clone(),
        breadcrumb_box: breadcrumb_box.clone(),
        back_button: back_button.clone(),
        forward_button: forward_button.clone(),
        up_button: up_button.clone(),
        places: RefCell::new(places),
        store,
        file_selection: selection.clone(),
        file_list_view: list_view.clone(),
        file_view_stack: file_view_stack.clone(),
        list_scroll: list_scroll.clone(),
        grid_scroll: grid_scroll.clone(),
        current_file: RefCell::new(None),
        directory_monitor: RefCell::new(None),
        monitor_debounce: RefCell::new(None),
        monitor_suppressed: Cell::new(0),
        pending_selection: RefCell::new(None),
        pending_extra_selection: RefCell::new(Vec::new()),
        history: RefCell::new(Vec::new()),
        history_index: Cell::new(0),
        show_hidden: Cell::new(settings.show_hidden),
        folders_first: Cell::new(settings.folders_first),
        sort_column: Cell::new(SortColumn::Name),
        sort_reverse: Cell::new(false),
        status: status.clone(),
        generation: Cell::new(0),
        stack: stack.clone(),
        search_entry: search_entry.clone(),
        search_toggle: search_toggle.clone(),
        search_store,
        search_selection,
        search_open_folder_button,
        search_open_sagitta_button,
        search_open_pdf_button,
        search_open_office_button,
        search_cancel_button,
        search_mode,
        search_type,
        search_date,
        search_size,
        search_scope,
        search_custom_root: RefCell::new(None),
        search_label: search_label.clone(),
        search_use_index: search_use_index.clone(),
        search_remote,
        search_query: RefCell::new(None),
        search_options: RefCell::new(None),
        labels: RefCell::new(Labels::load()),
        file_clipboard: RefCell::new(None),
        file_drag_active: Cell::new(false),
        operation_queue: RefCell::new(VecDeque::new()),
        operation_rx: RefCell::new(None),
        operation_cancel: RefCell::new(None),
        operation_gio_cancel: RefCell::new(None),
        operation_active: Cell::new(false),
        operation_window: operation_window.clone(),
        operation_heading: operation_heading.clone(),
        operation_detail: operation_detail.clone(),
        operation_progress: operation_progress.clone(),
        operation_cancel_button: operation_cancel_button.clone(),
        operation_done_button: operation_done_button.clone(),
        operation_open_button: operation_open_button.clone(),
        operation_destination: RefCell::new(None),
        operation_cut: Cell::new(false),
        tabs: RefCell::new(initial_tabs),
        active_tab: Cell::new(0),
        tab_view: tab_view.clone(),
        selecting_tab: Cell::new(false),
        sidebar: sidebar.clone(),
        volume_monitor: gio::VolumeMonitor::get(),
        bookmarks: RefCell::new(bookmarks),
        connections: RefCell::new(connections),
        settings: settings_state,
        interface_settings,
        settings_dialog: RefCell::new(None),
        icon_zoom: Cell::new(initial_icon_zoom),
        list_zoom: Cell::new(initial_list_zoom),
        undo_stack: RefCell::new(Vec::new()),
        theme_provider: theme_provider.clone(),
        theme_status: RefCell::new(theme_status),
        theme_row: RefCell::new(None),
        hidden_toggle: hidden_toggle.clone(),
        folders_toggle: folders_toggle.clone(),
        icons_toggle: icons_toggle.clone(),
        search_rx: RefCell::new(None),
        search_cancel: RefCell::new(None),
        search_debounce: RefCell::new(None),
    });
    let weak = Rc::downgrade(&state);
    new_tab_button.connect_clicked(move |_| {
        if let Some(state) = weak.upgrade() {
            state.new_tab();
        }
    });
    let weak = Rc::downgrade(&state);
    state.tab_view.connect_selected_page_notify(move |_| {
        if let Some(state) = weak.upgrade() {
            state.on_selected_page_changed();
        }
    });
    let weak = Rc::downgrade(&state);
    state.tab_view.connect_close_page(move |view, page| {
        if let Some(state) = weak.upgrade() {
            state.handle_close_page(view, page)
        } else {
            glib::Propagation::Stop
        }
    });
    let weak = Rc::downgrade(&state);
    state.tab_view.connect_page_reordered(move |_, _, _| {
        if let Some(state) = weak.upgrade() {
            state.sync_tab_order();
        }
    });
    add_sort_actions(&window, &state, &sort_button);

    add_state_action(&window, "new-tab", &state, |state| state.new_tab());
    add_state_action(&window, "close-tab", &state, |state| {
        state.close_tab(state.active_tab.get())
    });
    add_state_action(&window, "new-folder", &state, |state| state.new_folder());
    add_state_action(&window, "rename", &state, |state| state.rename_selected());
    add_state_action(&window, "copy", &state, |state| {
        state.copy_selected_to_clipboard()
    });
    add_state_action(&window, "cut", &state, |state| {
        state.cut_selected_to_clipboard()
    });
    add_state_action(&window, "paste", &state, |state| state.paste_clipboard());
    add_state_action(&window, "trash", &state, |state| state.trash_selected());
    add_state_action(&window, "delete-permanently", &state, |state| {
        state.delete_selected_permanently()
    });
    add_state_action(&window, "copy-path", &state, |state| {
        state.copy_selected_paths()
    });
    add_state_action(&window, "bookmark", &state, |state| {
        state.bookmark_current()
    });
    add_state_action(&window, "connect-server", &state, |state| {
        state.connect_to_server_dialog(0)
    });
    add_state_action(&window, "connect-nextcloud", &state, |state| {
        state.connect_to_server_dialog(6)
    });
    add_state_action(&window, "settings", &state, |state| state.show_settings());
    add_state_action(&window, "about", &state, |state| state.show_about());
    add_state_action(&window, "open", &state, |state| state.open_selected());
    add_state_action(&window, "open-console", &state, |state| {
        state.open_in_console()
    });
    add_state_action(&window, "select-all", &state, |state| state.select_all());
    add_state_action(&window, "move-to", &state, |state| {
        state.choose_transfer_destination(true)
    });
    add_state_action(&window, "copy-to", &state, |state| {
        state.choose_transfer_destination(false)
    });
    let weak = Rc::downgrade(&state);
    state.volume_monitor.connect_mount_added(move |_, _| {
        if let Some(state) = weak.upgrade() {
            state.refresh_sidebar();
        }
    });
    let weak = Rc::downgrade(&state);
    state.volume_monitor.connect_mount_removed(move |_, _| {
        if let Some(state) = weak.upgrade() {
            state.refresh_sidebar();
        }
    });
    let weak = Rc::downgrade(&state);
    state.volume_monitor.connect_mount_changed(move |_, _| {
        if let Some(state) = weak.upgrade() {
            state.refresh_sidebar();
        }
    });
    add_state_action(&window, "undo", &state, |state| state.undo_last());
    add_state_action(&window, "compress-zip", &state, |state| {
        state.compress_selected()
    });
    add_state_action(&window, "email", &state, |state| state.email_selected());
    add_state_action(&window, "properties", &state, |state| {
        state.show_selected_properties()
    });
    application.set_accels_for_action("win.undo", &["<Control>z"]);
    application.set_accels_for_action("win.new-tab", &["<Control>t"]);
    application.set_accels_for_action("win.close-tab", &["<Control>w"]);
    application.set_accels_for_action("win.new-folder", &["<Control><Shift>n"]);
    application.set_accels_for_action("win.rename", &["F2"]);
    application.set_accels_for_action("win.copy", &["<Control>c"]);
    application.set_accels_for_action("win.cut", &["<Control>x"]);
    application.set_accels_for_action("win.paste", &["<Control>v"]);
    application.set_accels_for_action("win.trash", &["Delete"]);
    application.set_accels_for_action("win.delete-permanently", &["<Shift>Delete"]);
    application.set_accels_for_action("win.copy-path", &["<Control><Shift>c"]);
    application.set_accels_for_action("win.open-console", &["<Control><Alt>t"]);
    application.set_accels_for_action("win.select-all", &["<Control>a"]);
    application.set_accels_for_action("win.settings", &["<Control>comma"]);

    let weak = Rc::downgrade(&state);
    icons_toggle.connect_toggled(move |button| {
        if let Some(state) = weak.upgrade() {
            let active = button.is_active();
            state
                .file_view_stack
                .set_visible_child_name(if active { "grid" } else { "list" });
            state.settings.borrow_mut().icon_view = active;
            state.save_settings();
        }
    });
    let weak = Rc::downgrade(&state);
    zoom_out_button.connect_clicked(move |_| {
        if let Some(state) = weak.upgrade() {
            state.zoom_out();
        }
    });
    let weak = Rc::downgrade(&state);
    zoom_in_button.connect_clicked(move |_| {
        if let Some(state) = weak.upgrade() {
            state.zoom_in();
        }
    });
    let weak = Rc::downgrade(&state);
    zoom_reset_button.connect_clicked(move |_| {
        if let Some(state) = weak.upgrade() {
            state.zoom_reset();
        }
    });
    let weak = Rc::downgrade(&state);
    search_use_index.connect_toggled(move |button| {
        if let Some(state) = weak.upgrade() {
            state.settings.borrow_mut().use_search_index = button.is_active();
            state.save_settings();
        }
    });
    let weak = Rc::downgrade(&state);
    labels_button.connect_clicked(move |_| {
        if let Some(state) = weak.upgrade() {
            state.edit_labels_for_selection();
        }
    });
    let weak = Rc::downgrade(&state);
    operation_cancel_button.connect_clicked(move |_| {
        if let Some(state) = weak.upgrade() {
            state.request_operation_cancel();
        }
    });
    let weak = Rc::downgrade(&state);
    operation_done_button.connect_clicked(move |_| {
        if let Some(state) = weak.upgrade() {
            state.hide_operation_window();
        }
    });
    let weak = Rc::downgrade(&state);
    operation_open_button.connect_clicked(move |_| {
        if let Some(state) = weak.upgrade() {
            if let Some(destination) = state.operation_destination.borrow().clone() {
                state.hide_operation_window();
                state.navigate_to(destination, true);
            }
        }
    });
    let weak = Rc::downgrade(&state);
    operation_window.connect_close_request(move |_| {
        if let Some(state) = weak.upgrade() {
            state.hide_operation_window();
        }
        glib::Propagation::Stop
    });
    let weak = Rc::downgrade(&state);
    glib::timeout_add_local(std::time::Duration::from_millis(50), move || {
        if let Some(state) = weak.upgrade() {
            let events = state
                .operation_rx
                .borrow()
                .as_ref()
                .map(|receiver| receiver.try_iter().collect::<Vec<_>>())
                .unwrap_or_default();
            for event in events {
                state.handle_operation_event(event);
            }
        }
        ControlFlow::Continue
    });
    let weak = Rc::downgrade(&state);
    back_button.connect_clicked(move |_| {
        if let Some(state) = weak.upgrade() {
            state.go_back();
        }
    });
    let weak = Rc::downgrade(&state);
    forward_button.connect_clicked(move |_| {
        if let Some(state) = weak.upgrade() {
            state.go_forward();
        }
    });
    let weak = Rc::downgrade(&state);
    up_button.connect_clicked(move |_| {
        if let Some(state) = weak.upgrade() {
            state.go_up();
        }
    });
    let weak = Rc::downgrade(&state);
    reload_button.connect_clicked(move |_| {
        if let Some(state) = weak.upgrade() {
            state.reload_current();
        }
    });
    let weak = Rc::downgrade(&state);
    location_entry.connect_activate(move |entry| {
        if let Some(state) = weak.upgrade() {
            state.navigate_from_text(&entry.text());
        }
    });
    let weak = Rc::downgrade(&state);
    location_toggle.connect_toggled(move |button| {
        if let Some(state) = weak.upgrade() {
            if button.is_active() {
                if state.search_toggle.is_active() {
                    state.search_toggle.set_active(false);
                }
                state.focus_location_entry();
            } else if !state.search_toggle.is_active() {
                state.location_stack.set_visible_child_name("breadcrumbs");
            }
        }
    });
    let weak = Rc::downgrade(&state);
    search_toggle.connect_toggled(move |button| {
        if let Some(state) = weak.upgrade() {
            if button.is_active() {
                if state.location_toggle.is_active() {
                    state.location_toggle.set_active(false);
                }
                state.location_stack.set_visible_child_name("search");
                state.search_entry.grab_focus();
            } else {
                state.cancel_search_debounce();
                state.cancel_search();
                if !state.search_entry.text().is_empty() {
                    state.search_entry.set_text("");
                }
                state.show_file_view();
                let page = if state.location_toggle.is_active() {
                    "path"
                } else {
                    "breadcrumbs"
                };
                state.location_stack.set_visible_child_name(page);
            }
        }
    });
    let weak = Rc::downgrade(&state);
    let location_keys = gtk::EventControllerKey::new();
    location_keys.connect_key_pressed(move |_, key, _, _| {
        if key == gtk::gdk::Key::Escape {
            if let Some(state) = weak.upgrade() {
                state.location_toggle.set_active(false);
            }
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    location_entry.add_controller(location_keys);
    let weak = Rc::downgrade(&state);
    sidebar.connect_row_activated(move |_, row| {
        if let Some(state) = weak.upgrade() {
            if let Some(place) = state.places.borrow().get(row.index() as usize) {
                let uri = place.uri.clone();
                if needs_network_mount(&uri) {
                    state.connect_to_location(&uri, None);
                } else {
                    state.navigate_to(place.file(), true);
                }
            }
        }
    });
    let weak = Rc::downgrade(&state);
    hidden_toggle.connect_toggled(move |button| {
        if let Some(state) = weak.upgrade() {
            state.show_hidden.set(button.is_active());
            state.settings.borrow_mut().show_hidden = button.is_active();
            state.save_settings();
            state.reload_current();
        }
    });
    let weak = Rc::downgrade(&state);
    folders_toggle.connect_toggled(move |button| {
        if let Some(state) = weak.upgrade() {
            state.folders_first.set(button.is_active());
            state.settings.borrow_mut().folders_first = button.is_active();
            state.save_settings();
            state.reload_current();
        }
    });
    let weak = Rc::downgrade(&state);
    list_view.connect_activate(move |_, position| {
        if let Some(state) = weak.upgrade() {
            if let Some(object) = state.store.item(position) {
                if let Some(entry) = object.downcast::<BoxedAnyObject>().ok() {
                    let entry = entry.borrow::<FileEntry>().clone();
                    state.open_entry(entry);
                }
            }
        }
    });
    let weak = Rc::downgrade(&state);
    grid_view.connect_activate(move |_, position| {
        if let Some(state) = weak.upgrade() {
            if let Some(object) = state.store.item(position) {
                if let Some(entry) = object.downcast::<BoxedAnyObject>().ok() {
                    let entry = entry.borrow::<FileEntry>().clone();
                    state.open_entry(entry);
                }
            }
        }
    });
    let weak = Rc::downgrade(&state);
    let search_case = case_button.clone();
    let search_whole = whole_button.clone();
    let search_regex = regex_button.clone();
    search_entry.connect_activate(move |entry| {
        if let Some(state) = weak.upgrade() {
            state.start_search(
                entry.text().as_str(),
                state.search_options(
                    search_case.is_active(),
                    search_whole.is_active(),
                    search_regex.is_active(),
                ),
            );
        }
    });
    let weak = Rc::downgrade(&state);
    state.search_scope.connect_selected_notify(move |scope| {
        if scope.selected() == 5 {
            if let Some(state) = weak.upgrade() {
                state.choose_search_folder();
            }
        }
    });
    let weak = Rc::downgrade(&state);
    let changed_case = case_button.clone();
    let changed_whole = whole_button.clone();
    let changed_regex = regex_button.clone();
    search_entry.connect_search_changed(move |entry| {
        if let Some(state) = weak.upgrade() {
            let query = entry.text().to_string();
            if query.trim().is_empty() {
                state.cancel_search_debounce();
                state.show_file_view();
            } else {
                let options = state.search_options(
                    changed_case.is_active(),
                    changed_whole.is_active(),
                    changed_regex.is_active(),
                );
                state.schedule_search(&query, options);
            }
        }
    });
    let weak = Rc::downgrade(&state);
    search_entry.connect_stop_search(move |_| {
        if let Some(state) = weak.upgrade() {
            state.search_toggle.set_active(false);
        }
    });
    let weak = Rc::downgrade(&state);
    search_view.connect_activate(move |_, position| {
        if let Some(state) = weak.upgrade() {
            if let Some(object) = state.search_store.item(position) {
                if let Some(hit) = object.downcast::<BoxedAnyObject>().ok() {
                    let hit = hit.borrow::<SearchHit>().clone();
                    state.open_file(file_for_hit(&hit), &hit.name);
                }
            }
        }
    });
    let open_button = state.search_open_folder_button.clone();
    let open_sagitta_button = state.search_open_sagitta_button.clone();
    let open_pdf_button = state.search_open_pdf_button.clone();
    let open_office_button = state.search_open_office_button.clone();
    state
        .search_selection
        .connect_selected_item_notify(move |selection| {
            let selected = selection.selected_item();
            open_button.set_sensitive(selected.is_some());
            let (can_jump, is_pdf, is_office) = selected
                .and_then(|item| item.downcast::<BoxedAnyObject>().ok())
                .map(|hit| {
                    let hit = hit.borrow::<SearchHit>();
                    let local = hit.uri.is_none();
                    (
                        local && hit.line.is_some() && is_sagitta_kind(&hit.kind),
                        local && hit.kind == "PDF document" && hit.page.is_some(),
                        local && hit.line.is_some() && is_office_kind(&hit.kind),
                    )
                })
                .unwrap_or((false, false, false));
            open_sagitta_button.set_sensitive(can_jump);
            open_pdf_button.set_sensitive(is_pdf);
            open_office_button.set_sensitive(is_office);
        });
    let weak = Rc::downgrade(&state);
    let selection_for_open = state.search_selection.clone();
    state
        .search_open_folder_button
        .clone()
        .connect_clicked(move |_| {
            if let Some(state) = weak.upgrade() {
                if let Some(item) = selection_for_open.selected_item() {
                    if let Some(hit) = item.downcast::<BoxedAnyObject>().ok() {
                        let hit = hit.borrow::<SearchHit>().clone();
                        let file = file_for_hit(&hit);
                        if let Some(parent) = file.parent() {
                            state.navigate_to(parent, true);
                            if hit.uri.is_none() {
                                state.pending_selection.replace(Some(hit.path));
                            }
                        }
                    }
                }
            }
        });
    let weak = Rc::downgrade(&state);
    let selection_for_sagitta = state.search_selection.clone();
    state
        .search_open_sagitta_button
        .clone()
        .connect_clicked(move |_| {
            if let Some(state) = weak.upgrade() {
                if let Some(item) = selection_for_sagitta.selected_item() {
                    if let Some(hit) = item.downcast::<BoxedAnyObject>().ok() {
                        let hit = hit.borrow::<SearchHit>().clone();
                        state.open_in_sagitta(&hit);
                    }
                }
            }
        });
    let weak = Rc::downgrade(&state);
    let selection_for_pdf = state.search_selection.clone();
    state
        .search_open_pdf_button
        .clone()
        .connect_clicked(move |_| {
            if let Some(state) = weak.upgrade() {
                if let Some(item) = selection_for_pdf.selected_item() {
                    if let Some(hit) = item.downcast::<BoxedAnyObject>().ok() {
                        let hit = hit.borrow::<SearchHit>().clone();
                        state.open_pdf_at_match(&hit);
                    }
                }
            }
        });
    let weak = Rc::downgrade(&state);
    let selection_for_office = state.search_selection.clone();
    state
        .search_open_office_button
        .clone()
        .connect_clicked(move |_| {
            if let Some(state) = weak.upgrade() {
                if let Some(item) = selection_for_office.selected_item() {
                    if let Some(hit) = item.downcast::<BoxedAnyObject>().ok() {
                        let hit = hit.borrow::<SearchHit>().clone();
                        state.open_office_at_match(&hit);
                    }
                }
            }
        });
    let weak = Rc::downgrade(&state);
    state
        .search_cancel_button
        .clone()
        .connect_clicked(move |_| {
            if let Some(state) = weak.upgrade() {
                state.request_search_cancel();
            }
        });
    let weak = Rc::downgrade(&state);
    glib::timeout_add_local(std::time::Duration::from_millis(50), move || {
        if let Some(state) = weak.upgrade() {
            let events = state
                .search_rx
                .borrow()
                .as_ref()
                .map(|receiver| receiver.try_iter().collect::<Vec<_>>())
                .unwrap_or_default();
            for event in events {
                state.handle_search_event(event);
            }
        }
        ControlFlow::Continue
    });

    let key_controller = gtk::EventControllerKey::new();
    key_controller.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak = Rc::downgrade(&state);
    key_controller.connect_key_pressed(move |_, key, _, modifiers| {
        if !modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK)
            && (key == gtk::gdk::Key::Delete || key == gtk::gdk::Key::KP_Delete)
        {
            if let Some(state) = weak.upgrade() {
                let text_focused =
                    gtk::prelude::GtkWindowExt::focus(&state.window).is_some_and(|focus| {
                        focus.is::<gtk::Entry>()
                            || focus.is::<gtk::SearchEntry>()
                            || focus.is::<gtk::Text>()
                    });
                if !text_focused {
                    if modifiers.contains(gtk::gdk::ModifierType::SHIFT_MASK) {
                        state.delete_selected_permanently();
                    } else {
                        state.trash_selected();
                    }
                    return glib::Propagation::Stop;
                }
            }
        }
        if !modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK) {
            return glib::Propagation::Proceed;
        }
        let handled = match key {
            gtk::gdk::Key::question | gtk::gdk::Key::slash => {
                if let Some(state) = weak.upgrade() {
                    state.show_shortcuts();
                }
                true
            }
            gtk::gdk::Key::d | gtk::gdk::Key::D => {
                if let Some(state) = weak.upgrade() {
                    state.bookmark_current();
                }
                true
            }
            gtk::gdk::Key::i | gtk::gdk::Key::I => {
                if let Some(state) = weak.upgrade() {
                    let active = !state.icons_toggle.is_active();
                    state.icons_toggle.set_active(active);
                }
                true
            }
            gtk::gdk::Key::h | gtk::gdk::Key::H => {
                if let Some(state) = weak.upgrade() {
                    let active = !state.hidden_toggle.is_active();
                    state.hidden_toggle.set_active(active);
                }
                true
            }
            gtk::gdk::Key::l | gtk::gdk::Key::L => {
                if let Some(state) = weak.upgrade() {
                    state.edit_location();
                }
                true
            }
            gtk::gdk::Key::f | gtk::gdk::Key::F => {
                if let Some(state) = weak.upgrade() {
                    state.focus_search_entry();
                }
                true
            }
            gtk::gdk::Key::minus | gtk::gdk::Key::KP_Subtract => {
                if let Some(state) = weak.upgrade() {
                    state.zoom_out();
                }
                true
            }
            gtk::gdk::Key::plus | gtk::gdk::Key::equal | gtk::gdk::Key::KP_Add => {
                if let Some(state) = weak.upgrade() {
                    state.zoom_in();
                }
                true
            }
            gtk::gdk::Key::_0 | gtk::gdk::Key::KP_0 => {
                if let Some(state) = weak.upgrade() {
                    state.zoom_reset();
                }
                true
            }
            _ => false,
        };
        if handled {
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    window.add_controller(key_controller);

    let weak = Rc::downgrade(&state);
    window.connect_close_request(move |window| {
        if let Some(state) = weak.upgrade() {
            let width = window.width();
            let height = window.height();
            if width > 0 && height > 0 {
                let mut settings = state.settings.borrow_mut();
                settings.window_width = Some(width);
                settings.window_height = Some(height);
                drop(settings);
                state.save_settings();
            }
        }
        if remove_window_state(window) == 0 {
            if let Some(application) = window.application() {
                application.quit();
            }
        }
        glib::Propagation::Proceed
    });

    if let Some(display) = gtk::gdk::Display::default() {
        let clipboard = display.clipboard();
        let weak = Rc::downgrade(&state);
        clipboard.connect_changed(move |clipboard| {
            if let Some(state) = weak.upgrade() {
                if !clipboard.is_local() || !clipboard_has_file_data(clipboard) {
                    state.file_clipboard.borrow_mut().take();
                }
            }
        });
    }

    let weak = Rc::downgrade(&state);
    state
        .interface_settings
        .connect_changed(Some("gtk-theme"), move |_, _| {
            if let Some(state) = weak.upgrade() {
                if state.settings.borrow().theme_path.is_none() {
                    state.apply_theme();
                }
            }
        });
    let weak = Rc::downgrade(&state);
    adw::StyleManager::default().connect_dark_notify(move |_| {
        if let Some(state) = weak.upgrade() {
            if state.settings.borrow().theme_path.is_none() {
                state.apply_theme();
            }
        }
    });

    register_window_state(&state);
    window.present();
    state.navigate_to(gio::File::for_path(glib::home_dir()), true);
    let _ = ensure_file_manager_activation_file();
    start_file_manager_service();
}

impl AppState {
    fn search_options(&self, case_sensitive: bool, whole_word: bool, regex: bool) -> SearchOptions {
        SearchOptions {
            case_sensitive,
            whole_word,
            regex,
            include_hidden: self.show_hidden.get(),
            filenames_only: self.search_mode.selected() == 1,
            file_type: file_type_from_index(self.search_type.selected()),
            modified_within_secs: date_limit_from_index(self.search_date.selected()),
            max_file_size: max_file_size_from_index(self.search_size.selected()),
            required_label: {
                let label = self.search_label.text();
                let label = label.trim();
                (!label.is_empty()).then(|| label.to_string())
            },
            file_labels: self.labels.borrow().search_map(),
            use_index: self.search_use_index.is_active(),
            ..SearchOptions::default()
        }
    }

    fn search_root(&self) -> Option<PathBuf> {
        match self.search_scope.selected() {
            0 => self
                .current_file
                .borrow()
                .as_ref()
                .and_then(|file| file.path()),
            1 => Some(glib::home_dir()),
            2 => glib::user_special_dir(glib::UserDirectory::Desktop).filter(|path| path.is_dir()),
            3 => {
                glib::user_special_dir(glib::UserDirectory::Documents).filter(|path| path.is_dir())
            }
            4 => {
                glib::user_special_dir(glib::UserDirectory::Downloads).filter(|path| path.is_dir())
            }
            5 => self
                .search_custom_root
                .borrow()
                .clone()
                .filter(|path| path.is_dir()),
            _ => None,
        }
    }

    fn choose_search_folder(self: &Rc<Self>) {
        let dialog = gtk::FileDialog::new();
        dialog.set_title("Choose search folder");
        if let Some(current) = self.search_root() {
            let initial = gio::File::for_path(current);
            dialog.set_initial_folder(Some(&initial));
        }
        let weak = Rc::downgrade(self);
        dialog.select_folder(Some(&self.window), gio::Cancellable::NONE, move |result| {
            let Some(state) = weak.upgrade() else {
                return;
            };
            match result {
                Ok(file) => {
                    if let Some(path) = file.path() {
                        state.search_scope.set_tooltip_text(Some(&format!(
                            "Search location: {}",
                            path.display()
                        )));
                        state.search_custom_root.replace(Some(path));
                    } else {
                        state.search_scope.set_selected(0);
                    }
                }
                Err(_) => {
                    state.search_scope.set_selected(0);
                }
            }
        });
    }

    fn sync_active_tab(&self) {
        let Some(file) = self.current_file.borrow().clone() else {
            return;
        };
        let uri = file.uri().to_string();
        let title = self.header_title.text().to_string();
        let history = self.history.borrow().clone();
        let history_index = self.history_index.get();
        let mut tabs = self.tabs.borrow_mut();
        if tabs.is_empty() {
            return;
        }
        let index = self.active_tab.get().min(tabs.len().saturating_sub(1));
        self.active_tab.set(index);
        let tab = &mut tabs[index];
        tab.uri = uri;
        tab.title = title;
        tab.history = history;
        tab.history_index = history_index;
    }

    fn refresh_tab_bar(self: &Rc<Self>) {
        let tabs = self.tabs.borrow().clone();
        let active = self.active_tab.get().min(tabs.len().saturating_sub(1));
        let home_uri = gio::File::for_path(glib::home_dir()).uri().to_string();
        for tab in &tabs {
            tab.page.set_title(&tab.title);
            tab.page.set_tooltip(&tab.uri);
            let icon = if tab.uri == home_uri {
                "go-home-symbolic"
            } else {
                "folder-symbolic"
            };
            tab.page.set_icon(Some(&gio::ThemedIcon::new(icon)));
        }
        if let Some(tab) = tabs.get(active) {
            self.selecting_tab.set(true);
            self.tab_view.set_selected_page(&tab.page);
            self.selecting_tab.set(false);
        }
    }

    fn attach_tab_content(&self, body: &gtk::Box) {
        self.stack.unparent();
        body.append(&self.stack);
    }

    fn on_selected_page_changed(self: &Rc<Self>) {
        if self.selecting_tab.get() {
            return;
        }
        let Some(page) = self.tab_view.selected_page() else {
            return;
        };
        let index = {
            let tabs = self.tabs.borrow();
            tabs.iter().position(|tab| tab.page == page)
        };
        if let Some(index) = index {
            if index != self.active_tab.get() {
                self.activate_tab(index);
            }
        }
    }

    fn sync_tab_order(self: &Rc<Self>) {
        let selected = self.tab_view.selected_page();
        let mut tabs = self.tabs.borrow_mut();
        tabs.sort_by_key(|tab| self.tab_view.page_position(&tab.page));
        if let Some(selected) = selected {
            if let Some(index) = tabs.iter().position(|tab| tab.page == selected) {
                self.active_tab.set(index);
            }
        }
    }

    fn activate_tab(self: &Rc<Self>, index: usize) {
        if index >= self.tabs.borrow().len() {
            return;
        }
        if index == self.active_tab.get() {
            self.refresh_tab_bar();
            return;
        }
        self.sync_active_tab();
        self.active_tab.set(index);
        let tab = self.tabs.borrow()[index].clone();
        self.selecting_tab.set(true);
        self.tab_view.set_selected_page(&tab.page);
        self.selecting_tab.set(false);
        self.attach_tab_content(&tab.body);
        *self.history.borrow_mut() = tab.history;
        self.history_index.set(tab.history_index);
        let file = gio::File::for_uri(&tab.uri);
        self.navigate_to(file, false);
    }

    fn new_tab(self: &Rc<Self>) {
        self.sync_active_tab();
        let uri = self
            .current_file
            .borrow()
            .as_ref()
            .map(|file| file.uri().to_string())
            .unwrap_or_else(|| gio::File::for_path(glib::home_dir()).uri().to_string());
        let title = self.header_title.text().to_string();
        let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        body.set_hexpand(true);
        body.set_vexpand(true);
        let page = self.tab_view.append(&body);
        page.set_title(&title);
        page.set_tooltip(&uri);
        let mut tabs = self.tabs.borrow_mut();
        tabs.push(BrowserTab {
            uri: uri.clone(),
            title,
            history: vec![uri.clone()],
            history_index: 0,
            page: page.clone(),
            body: body.clone(),
        });
        let index = tabs.len() - 1;
        drop(tabs);
        self.active_tab.set(index);
        self.selecting_tab.set(true);
        self.tab_view.set_selected_page(&page);
        self.selecting_tab.set(false);
        self.attach_tab_content(&body);
        *self.history.borrow_mut() = vec![uri.clone()];
        self.history_index.set(0);
        let file = gio::File::for_uri(&uri);
        self.navigate_to(file, false);
    }

    fn close_tab(self: &Rc<Self>, index: usize) {
        let page = {
            let tabs = self.tabs.borrow();
            tabs.get(index).map(|tab| tab.page.clone())
        };
        if let Some(page) = page {
            self.tab_view.close_page(&page);
        }
    }

    fn handle_close_page(
        self: &Rc<Self>,
        view: &adw::TabView,
        page: &adw::TabPage,
    ) -> glib::Propagation {
        let tabs_len = {
            let tabs = self.tabs.borrow();
            tabs.len()
        };
        if tabs_len <= 1 {
            self.status.set_text("Cannot close the last tab");
            view.close_page_finish(page, false);
            return glib::Propagation::Stop;
        }
        let index = {
            let tabs = self.tabs.borrow();
            tabs.iter().position(|tab| tab.page == *page)
        };
        let Some(index) = index else {
            view.close_page_finish(page, false);
            return glib::Propagation::Stop;
        };
        let active = self.active_tab.get();
        self.sync_active_tab();
        let closing_active = index == active;
        let new_active = if closing_active {
            active.min(tabs_len - 2)
        } else if index < active {
            active - 1
        } else {
            active
        };
        let next_tab = {
            let mut tabs = self.tabs.borrow_mut();
            tabs.remove(index);
            if closing_active {
                tabs.get(new_active).cloned()
            } else {
                None
            }
        };
        self.active_tab.set(new_active);
        if let Some(tab) = next_tab {
            self.selecting_tab.set(true);
            view.set_selected_page(&tab.page);
            self.selecting_tab.set(false);
            self.attach_tab_content(&tab.body);
            *self.history.borrow_mut() = tab.history.clone();
            self.history_index.set(tab.history_index);
        }
        view.close_page_finish(page, true);
        if closing_active {
            let target = {
                let tabs = self.tabs.borrow();
                tabs.get(new_active).cloned()
            };
            if let Some(tab) = target {
                let file = gio::File::for_uri(&tab.uri);
                self.navigate_to(file, false);
            }
        } else {
            self.refresh_tab_bar();
        }
        glib::Propagation::Stop
    }

    fn navigate_from_text(self: &Rc<Self>, text: &str) {
        let Some(file) = file_from_text(text) else {
            self.status.set_text("Enter a path or URI");
            return;
        };
        if needs_network_mount(&file.uri()) {
            self.connect_to_location(&file.uri(), None);
        } else {
            self.navigate_to(file, true);
        }
    }

    fn navigate_to(self: &Rc<Self>, file: gio::File, record: bool) {
        if self.search_toggle.is_active() {
            self.search_toggle.set_active(false);
        }
        self.cancel_search();
        self.pending_selection.borrow_mut().take();
        self.pending_extra_selection.borrow_mut().clear();
        if !self.search_entry.text().is_empty() {
            self.search_entry.set_text("");
        }
        self.stack.set_visible_child_name("files");
        let uri = file.uri().to_string();
        if record {
            let mut history = self.history.borrow_mut();
            let index = self.history_index.get();
            history.truncate(index + 1);
            if history.get(index).map(String::as_str) != Some(uri.as_str()) {
                history.push(uri);
                self.history_index.set(history.len() - 1);
            }
        }
        self.current_file.replace(Some(file.clone()));
        self.start_directory_monitor(&file);
        self.update_location(&file);
        self.location_toggle.set_active(false);
        self.load_directory(file);
    }

    fn reload_current(self: &Rc<Self>) {
        if let Some(file) = self.current_file.borrow().clone() {
            self.load_directory_preserving_view(file);
        }
    }

    fn go_back(self: &Rc<Self>) {
        let index = self.history_index.get();
        if index == 0 {
            return;
        }
        let target = self.history.borrow()[index - 1].clone();
        let selection = self
            .current_file
            .borrow()
            .as_ref()
            .and_then(gio::File::path);
        self.history_index.set(index - 1);
        self.navigate_to(gio::File::for_uri(&target), false);
        if let Some(path) = selection {
            self.pending_selection.replace(Some(path));
        }
    }

    fn go_forward(self: &Rc<Self>) {
        let index = self.history_index.get();
        let Some(target) = self.history.borrow().get(index + 1).cloned() else {
            return;
        };
        self.history_index.set(index + 1);
        self.navigate_to(gio::File::for_uri(&target), false);
    }

    fn go_up(self: &Rc<Self>) {
        if let Some(file) = self.current_file.borrow().clone() {
            let selection = file.path();
            if let Some(parent) = file.parent() {
                self.navigate_to(parent, true);
                if let Some(path) = selection {
                    self.pending_selection.replace(Some(path));
                }
            }
        }
    }

    fn push_undo(&self, entry: UndoEntry) {
        let mut stack = self.undo_stack.borrow_mut();
        if stack.len() >= 20 {
            stack.remove(0);
        }
        stack.push(entry);
    }

    fn undo_last(self: &Rc<Self>) {
        let Some(entry) = self.undo_stack.borrow_mut().pop() else {
            self.status.set_text("Nothing to undo");
            return;
        };
        let label = match entry {
            UndoEntry::Copy { paths } => {
                let mut errors = Vec::new();
                for path in &paths {
                    if path.exists() {
                        if let Err(error) = remove_path(path) {
                            errors.push(format!("{}: {error}", path.display()));
                        }
                    }
                }
                if errors.is_empty() {
                    "Undid copy".to_string()
                } else {
                    format!(
                        "Undo completed with {} problem(s): {}",
                        errors.len(),
                        errors[0]
                    )
                }
            }
            UndoEntry::Move { pairs } => {
                let mut errors = Vec::new();
                for (original, current) in pairs.iter().rev() {
                    if !current.exists() {
                        errors.push(format!("{} is missing", current.display()));
                        continue;
                    }
                    if original.exists() {
                        errors.push(format!("{} already exists", original.display()));
                        continue;
                    }
                    if let Some(parent) = original.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    if std::fs::rename(current, original).is_err() {
                        if let Err(error) =
                            copy_recursive(current, original).and_then(|_| remove_path(current))
                        {
                            errors.push(format!("{}: {error}", current.display()));
                        }
                    }
                }
                if errors.is_empty() {
                    "Undid move".to_string()
                } else {
                    format!(
                        "Undo completed with {} problem(s): {}",
                        errors.len(),
                        errors[0]
                    )
                }
            }
            UndoEntry::Trash { paths } => {
                let mut errors = Vec::new();
                let mut restored = Vec::new();
                for path in paths.iter().rev() {
                    match restore_from_trash(path) {
                        Ok(()) => restored.push(path.clone()),
                        Err(error) => errors.push(format!("{}: {error}", path.display())),
                    }
                }
                if let Some(path) = restored.last().cloned() {
                    self.pending_selection.replace(Some(path));
                }
                if errors.is_empty() {
                    format!(
                        "Restored {} item{} from Trash",
                        restored.len(),
                        if restored.len() == 1 { "" } else { "s" }
                    )
                } else if restored.is_empty() {
                    format!("Could not restore from Trash: {}", errors[0])
                } else {
                    format!(
                        "Restored {} item(s); {} failed: {}",
                        restored.len(),
                        errors.len(),
                        errors[0]
                    )
                }
            }
            UndoEntry::Rename { from, to } => {
                if !to.exists() {
                    "Rename target no longer exists".to_string()
                } else if from.exists() {
                    "Original name already exists".to_string()
                } else {
                    match std::fs::rename(&to, &from) {
                        Ok(()) => {
                            self.pending_selection.replace(Some(from));
                            "Undid rename".to_string()
                        }
                        Err(error) => format!("Could not undo rename: {error}"),
                    }
                }
            }
            UndoEntry::NewFolder { path } => match std::fs::remove_dir(&path) {
                Ok(()) => "Removed created folder".to_string(),
                Err(error) => format!("Could not undo new folder: {error}"),
            },
            UndoEntry::NewFile { path } => match remove_path(&path) {
                Ok(()) => "Removed created document".to_string(),
                Err(error) => format!("Could not undo new document: {error}"),
            },
            UndoEntry::Compress { path } => match remove_path(&path) {
                Ok(()) => "Removed created archive".to_string(),
                Err(error) => format!("Could not undo archive: {error}"),
            },
        };
        self.status.set_text(&label);
        self.reload_current();
    }

    fn save_settings(&self) {
        let _ = self.settings.borrow().save();
    }

    fn apply_theme(&self) {
        let resolution = current_theme_resolution(
            &self.settings.borrow(),
            &self.interface_settings,
            adw::StyleManager::default().is_dark(),
        );
        apply_theme_resolution(&self.theme_provider, &resolution);
        *self.theme_status.borrow_mut() = resolution.status.clone();
        if let Some(row) = self.theme_row.borrow().as_ref() {
            row.set_subtitle(&resolution.status);
        }
    }

    fn reset_theme(self: &Rc<Self>) {
        self.settings.borrow_mut().theme_path = None;
        self.save_settings();
        self.apply_theme();
    }

    fn choose_theme_file(self: &Rc<Self>) {
        let dialog = gtk::FileDialog::new();
        dialog.set_title("Choose Theme CSS File");
        dialog.set_modal(true);
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("CSS theme files"));
        filter.add_suffix("css");
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        dialog.set_filters(Some(&filters));
        let initial_directory = self
            .settings
            .borrow()
            .theme_directory
            .clone()
            .filter(|directory| std::path::Path::new(directory).is_dir())
            .or_else(|| {
                self.settings
                    .borrow()
                    .theme_path
                    .as_deref()
                    .and_then(|path| std::path::Path::new(path).parent())
                    .filter(|directory| directory.is_dir())
                    .map(|directory| directory.display().to_string())
            });
        if let Some(directory) = initial_directory {
            let initial = gio::File::for_path(directory);
            dialog.set_initial_folder(Some(&initial));
        }
        let parent = self.window.clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            if let Ok(file) = dialog.open_future(Some(&parent)).await {
                if let Some(path) = file.path() {
                    let path_string = path.display().to_string();
                    if let Some(state) = weak.upgrade() {
                        if let Some(directory) = path.parent() {
                            state.settings.borrow_mut().theme_directory =
                                Some(directory.display().to_string());
                        }
                        state.settings.borrow_mut().theme_path = Some(path_string.clone());
                        state.save_settings();
                        state.apply_theme();
                    }
                }
            }
        });
    }

    fn show_settings(self: &Rc<Self>) {
        if let Some(preferences) = self.settings_dialog.borrow().clone() {
            preferences.present(Some(&self.window));
            return;
        }
        // AdwPreferencesWindow is a GtkWindow, and GTK modal windows block every
        // window in the application. AdwPreferencesDialog is modal only within
        // the window it is presented in, so each Vela window can show Settings
        // independently.
        let preferences = adw::PreferencesDialog::new();
        preferences.set_title("Settings");

        let page = adw::PreferencesPage::new();
        page.set_title("General");
        page.set_icon_name(Some("preferences-system-symbolic"));

        let view_group = adw::PreferencesGroup::new();
        view_group.set_title("View");
        let hidden_row = adw::SwitchRow::new();
        hidden_row.set_title("Show hidden files");
        hidden_row.set_subtitle("Display dotfiles and hidden folders");
        hidden_row.set_active(self.settings.borrow().show_hidden);
        let weak = Rc::downgrade(self);
        hidden_row.connect_active_notify(move |row| {
            if let Some(state) = weak.upgrade() {
                if state.hidden_toggle.is_active() != row.is_active() {
                    state.hidden_toggle.set_active(row.is_active());
                }
            }
        });
        let folders_row = adw::SwitchRow::new();
        folders_row.set_title("Folders before files");
        folders_row.set_subtitle("Keep directories at the top of the list");
        folders_row.set_active(self.settings.borrow().folders_first);
        let weak = Rc::downgrade(self);
        folders_row.connect_active_notify(move |row| {
            if let Some(state) = weak.upgrade() {
                if state.folders_toggle.is_active() != row.is_active() {
                    state.folders_toggle.set_active(row.is_active());
                }
            }
        });
        let icons_row = adw::SwitchRow::new();
        icons_row.set_title("Icon view");
        icons_row.set_subtitle("Show files as a grid of icons");
        icons_row.set_active(self.settings.borrow().icon_view);
        let weak = Rc::downgrade(self);
        icons_row.connect_active_notify(move |row| {
            if let Some(state) = weak.upgrade() {
                if state.icons_toggle.is_active() != row.is_active() {
                    state.icons_toggle.set_active(row.is_active());
                }
            }
        });
        let fstab_row = adw::SwitchRow::new();
        fstab_row.set_title("Show fstab-mounted drives");
        fstab_row.set_subtitle(
            "Show fixed/internal drives from fstab; removable USB drives always appear",
        );
        fstab_row.set_active(self.settings.borrow().show_fstab_mounts);
        let weak = Rc::downgrade(self);
        fstab_row.connect_active_notify(move |row| {
            if let Some(state) = weak.upgrade() {
                if state.settings.borrow().show_fstab_mounts != row.is_active() {
                    state.settings.borrow_mut().show_fstab_mounts = row.is_active();
                    state.save_settings();
                    state.refresh_sidebar();
                }
            }
        });
        view_group.add(&hidden_row);
        view_group.add(&folders_row);
        view_group.add(&icons_row);
        view_group.add(&fstab_row);

        let appearance_group = adw::PreferencesGroup::new();
        appearance_group.set_title("Appearance");
        let theme_row = adw::ActionRow::new();
        theme_row.set_title("Theme file");
        let theme_subtitle = self.theme_status.borrow().clone();
        theme_row.set_subtitle(&theme_subtitle);
        let choose_theme = gtk::Button::with_label("Choose…");
        choose_theme.set_tooltip_text(Some("Choose a CSS theme file"));
        let reset_theme = gtk::Button::with_label("Use Default");
        reset_theme.set_tooltip_text(Some("Follow the system theme automatically"));
        theme_row.add_suffix(&choose_theme);
        theme_row.add_suffix(&reset_theme);
        let weak = Rc::downgrade(self);
        choose_theme.connect_clicked(move |_| {
            if let Some(state) = weak.upgrade() {
                state.choose_theme_file();
            }
        });
        let weak = Rc::downgrade(self);
        reset_theme.connect_clicked(move |_| {
            if let Some(state) = weak.upgrade() {
                state.reset_theme();
            }
        });
        appearance_group.add(&theme_row);
        *self.theme_row.borrow_mut() = Some(theme_row);

        let search_group = adw::PreferencesGroup::new();
        search_group.set_title("Search");
        let index_row = adw::SwitchRow::new();
        index_row.set_title("Use search index");
        index_row.set_subtitle("Use Vela's local index for whole-word content searches");
        index_row.set_active(self.settings.borrow().use_search_index);
        let weak = Rc::downgrade(self);
        index_row.connect_active_notify(move |row| {
            if let Some(state) = weak.upgrade() {
                if state.search_use_index.is_active() != row.is_active() {
                    state.search_use_index.set_active(row.is_active());
                }
            }
        });
        search_group.add(&index_row);

        let help_group = adw::PreferencesGroup::new();
        help_group.set_title("Help");
        let shortcuts_row = adw::ActionRow::new();
        shortcuts_row.set_title("Keyboard shortcuts");
        shortcuts_row.set_subtitle("Show all Vela keyboard shortcuts");
        let show_shortcuts_button = gtk::Button::with_label("Show");
        shortcuts_row.add_suffix(&show_shortcuts_button);
        let weak = Rc::downgrade(self);
        show_shortcuts_button.connect_clicked(move |_| {
            if let Some(state) = weak.upgrade() {
                state.show_shortcuts();
            }
        });
        help_group.add(&shortcuts_row);
        let nextcloud_help_row = adw::ActionRow::new();
        nextcloud_help_row.set_title("Nextcloud connection");
        nextcloud_help_row.set_subtitle("Remote path, certificate, and credential help");
        let show_nextcloud_help_button = gtk::Button::with_label("Show");
        nextcloud_help_row.add_suffix(&show_nextcloud_help_button);
        let weak = Rc::downgrade(self);
        show_nextcloud_help_button.connect_clicked(move |_| {
            if let Some(state) = weak.upgrade() {
                state.show_nextcloud_help();
            }
        });
        help_group.add(&nextcloud_help_row);

        let defaults_group = adw::PreferencesGroup::new();
        defaults_group.set_title("Default applications");
        let file_manager_row = adw::ActionRow::new();
        file_manager_row.set_title("Default file manager");
        file_manager_row.set_subtitle(&file_manager_default_subtitle());
        let make_default_button = gtk::Button::with_label("Set as Default");
        make_default_button.set_tooltip_text(Some(
            "Sets Vela as the handler for opening folders. File picker dialogs are provided by the system desktop portal.",
        ));
        file_manager_row.add_suffix(&make_default_button);
        let weak = Rc::downgrade(self);
        let file_manager_row_for_button = file_manager_row.clone();
        make_default_button.connect_clicked(move |_| {
            if let Some(state) = weak.upgrade() {
                match set_vela_as_default_file_manager() {
                    Ok(desktop_id) => {
                        file_manager_row_for_button.set_subtitle("Currently: Vela");
                        state.status.set_text(&format!(
                            "Vela set as the default file manager ({desktop_id})"
                        ));
                    }
                    Err(error) => {
                        file_manager_row_for_button
                            .set_subtitle(&format!("Could not set default: {error}"));
                        state.status.set_text(&format!(
                            "Could not set Vela as the default file manager: {error}"
                        ));
                    }
                }
            }
        });
        defaults_group.add(&file_manager_row);

        let pdf_viewer_row = adw::ActionRow::new();
        pdf_viewer_row.set_title("Default PDF viewer");
        pdf_viewer_row.set_subtitle(&pdf_viewer_default_subtitle());
        let make_pdf_default_button = gtk::Button::with_label("Set as Default");
        make_pdf_default_button.set_valign(gtk::Align::Center);
        pdf_viewer_row.add_suffix(&make_pdf_default_button);
        let weak = Rc::downgrade(self);
        let pdf_viewer_row_for_button = pdf_viewer_row.clone();
        make_pdf_default_button.connect_clicked(move |_| {
            if let Some(state) = weak.upgrade() {
                match set_columba_as_default_pdf_viewer() {
                    Ok(desktop_id) => {
                        pdf_viewer_row_for_button.set_subtitle("Currently: Columba");
                        state.status.set_text(&format!(
                            "Columba set as the default PDF viewer ({desktop_id})"
                        ));
                    }
                    Err(error) => {
                        pdf_viewer_row_for_button
                            .set_subtitle(&format!("Could not set default: {error}"));
                        state.status.set_text(&format!(
                            "Could not set Columba as the default PDF viewer: {error}"
                        ));
                    }
                }
            }
        });
        defaults_group.add(&pdf_viewer_row);

        page.add(&view_group);
        page.add(&appearance_group);
        page.add(&search_group);
        page.add(&defaults_group);
        page.add(&help_group);
        preferences.add(&page);
        let weak = Rc::downgrade(self);
        preferences.connect_closed(move |_| {
            if let Some(state) = weak.upgrade() {
                state.settings_dialog.replace(None);
                state.theme_row.replace(None);
            }
        });
        self.settings_dialog.replace(Some(preferences.clone()));
        preferences.present(Some(&self.window));
    }

    fn show_nextcloud_help(self: &Rc<Self>) {
        let dialog = adw::MessageDialog::new(
            Some(&self.window),
            Some("Nextcloud Connection Help"),
            Some(
                "Open Connect to Server… and choose Nextcloud.\n\n\
                 Server: hostname or URL, for example nextcloud.local\n\
                 Port: for example 8090\n\
                 Username: your Nextcloud username or email\n\
                 Path: optional folder inside your Nextcloud account\n\n\
                 Leave Path blank to mount the whole Nextcloud root. Enter Documents to mount only that remote folder. The folder must already exist on Nextcloud; a same-named local folder is not enough.\n\n\
                 Tick Save connection to sidebar to keep the server. The entry is saved before the mount attempt, even if the connection fails. Right-click a saved server and choose Remove Server to delete it.\n\n\
                 Private CA certificate: if the server uses a private CA, choose Certificate / CA file. A .p12 or .pfx bundle needs its bundle password; a plain .crt, .cer, or .pem CA file does not. Vela adds the CA to the system trust store through PolicyKit, so administrator authentication is required once.\n\n\
                 GVfs does not use the client certificate from a .p12 bundle; for servers that do not require client certificates, trusting the bundle's CA is enough.\n\n\
                 Credentials are requested by GVfs when the connection is opened. The prompt is non-modal, so you can switch to a password manager while it is open. Saved connections store the label and URI; GVfs may store the password in the desktop keyring if you choose Remember password.\n\n\
                 Nextcloud Desktop sync folders appear in the sidebar automatically. A direct Nextcloud WebDAV connection is separate from those local sync folders.",
            ),
        );
        dialog.add_response("close", "Close");
        dialog.set_default_response(Some("close"));
        dialog.set_close_response("close");
        dialog.present();
    }

    fn show_shortcuts(self: &Rc<Self>) {
        let dialog = adw::MessageDialog::new(
            Some(&self.window),
            Some("Keyboard Shortcuts"),
            Some(
                "Ctrl+T — New tab\n\
                 Ctrl+W — Close tab\n\
                 Ctrl+Shift+N — New folder\n\
                 Ctrl+D — Add bookmark\n\
                 Ctrl+L — Edit location path\n\
                 Ctrl+F — Search files\n\
                 Ctrl+Z — Undo\n\
                 Ctrl+H — Show hidden files\n\
                 Ctrl+I — Toggle icon view\n\
                 Ctrl+A — Select all\n\
                 Ctrl+C / Ctrl+X / Ctrl+V — Copy / cut / paste\n\
                 F2 — Rename\n\
                 Delete — Move to Trash\n\
                 Shift+Delete — Delete permanently\n\
                 Ctrl+Shift+C — Copy path\n\
                 Ctrl+Alt+T — Open in Console\n\
                 Ctrl+, — Settings\n\
                 Ctrl+- / Ctrl+= / Ctrl+0 — Change icon size / reset\n\
                 Ctrl+? — Show this shortcut reference",
            ),
        );
        dialog.add_response("close", "Close");
        dialog.set_default_response(Some("close"));
        dialog.set_close_response("close");
        dialog.present();
    }

    fn show_about(self: &Rc<Self>) {
        let about = adw::AboutWindow::new();
        about.set_application_icon("org.siriusos.Vela");
        about.set_application_name("Vela");
        about.set_developer_name("Sirius");
        about.set_version(env!("CARGO_PKG_VERSION"));
        about.set_comments("Native file manager for Sirius");
        about.set_website("https://github.com/jonathonp3/sirius-os-file-manager");
        about.set_license_type(gtk::License::MitX11);
        about.set_transient_for(Some(&self.window));
        if let Some(application) = self.window.application() {
            about.set_application(Some(&application));
        }
        about.present();
    }

    fn connect_to_server_dialog(self: &Rc<Self>, initial_scheme: u32) {
        let dialog = adw::MessageDialog::new(
            Some(&self.window),
            Some("Connect to Server"),
            Some("Enter the server details. Credentials are requested when needed."),
        );
        let scheme = gtk::DropDown::from_strings(&[
            "SFTP",
            "SMB/CIFS",
            "FTP",
            "WebDAV",
            "WebDAV (TLS)",
            "NFS",
            "Nextcloud",
        ]);
        scheme.set_selected(initial_scheme);
        let server = gtk::Entry::new();
        server.set_placeholder_text(Some("IP address or hostname, e.g. 192.168.1.20"));
        server.set_activates_default(true);
        let username = gtk::Entry::new();
        username.set_placeholder_text(Some("Username (optional), e.g. jonathon"));
        let port = gtk::Entry::new();
        port.set_placeholder_text(Some("Port (optional), e.g. 22"));
        let path = gtk::Entry::new();
        path.set_placeholder_text(Some("Path (optional), e.g. /home/jonathon"));
        let name_entry = gtk::Entry::new();
        name_entry.set_placeholder_text(Some("Connection name (optional)"));
        let save_connection = gtk::CheckButton::with_label("Save connection to sidebar");
        let certificate_path: Rc<RefCell<Option<PathBuf>>> = Rc::new(RefCell::new(None));
        let certificate_label = gtk::Label::new(Some("No certificate or CA file selected"));
        certificate_label.set_xalign(0.0);
        certificate_label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        certificate_label.set_hexpand(true);
        let certificate_button = gtk::Button::with_label("Choose…");
        let certificate_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        certificate_box.append(&certificate_label);
        certificate_box.append(&certificate_button);
        let certificate_password = gtk::Entry::new();
        certificate_password.set_visibility(false);
        certificate_password
            .set_placeholder_text(Some("Password for .p12/.pfx (not needed for CA files)"));
        let certificate_hint = gtk::Label::new(Some(
            "Adds the CA certificate to the system trust store (requires authentication).",
        ));
        certificate_hint.set_xalign(0.0);
        certificate_hint.set_wrap(true);
        certificate_hint.add_css_class("dim-label");

        let grid = gtk::Grid::new();
        grid.set_column_spacing(8);
        grid.set_row_spacing(6);
        let add_row = |row: i32, label: &str, widget: &gtk::Entry| {
            let label = gtk::Label::new(Some(label));
            label.set_xalign(0.0);
            grid.attach(&label, 0, row, 1, 1);
            widget.set_hexpand(true);
            grid.attach(widget, 1, row, 1, 1);
        };
        let protocol_label = gtk::Label::new(Some("Protocol"));
        protocol_label.set_xalign(0.0);
        grid.attach(&protocol_label, 0, 0, 1, 1);
        grid.attach(&scheme, 1, 0, 1, 1);
        add_row(1, "Server", &server);
        add_row(2, "Username", &username);
        add_row(3, "Port", &port);
        add_row(4, "Path", &path);
        add_row(5, "Name", &name_entry);
        grid.attach(&save_connection, 0, 6, 2, 1);
        let certificate_row_label = gtk::Label::new(Some("Certificate / CA file"));
        certificate_row_label.set_xalign(0.0);
        grid.attach(&certificate_row_label, 0, 7, 1, 1);
        grid.attach(&certificate_box, 1, 7, 1, 1);
        let certificate_password_label = gtk::Label::new(Some("Bundle password"));
        certificate_password_label.set_xalign(0.0);
        grid.attach(&certificate_password_label, 0, 8, 1, 1);
        certificate_password.set_hexpand(true);
        grid.attach(&certificate_password, 1, 8, 1, 1);
        grid.attach(&certificate_hint, 0, 9, 2, 1);
        let certificate_visible = initial_scheme == 6;
        certificate_row_label.set_visible(certificate_visible);
        certificate_box.set_visible(certificate_visible);
        certificate_password_label.set_visible(certificate_visible);
        certificate_password.set_visible(certificate_visible);
        certificate_hint.set_visible(certificate_visible);
        let scheme_for_certificate = scheme.clone();
        let certificate_row_label_for_scheme = certificate_row_label.clone();
        let certificate_box_for_scheme = certificate_box.clone();
        let certificate_password_label_for_scheme = certificate_password_label.clone();
        let certificate_password_for_scheme = certificate_password.clone();
        let certificate_hint_for_scheme = certificate_hint.clone();
        scheme.connect_selected_notify(move |_| {
            let visible = scheme_for_certificate.selected() == 6;
            certificate_row_label_for_scheme.set_visible(visible);
            certificate_box_for_scheme.set_visible(visible);
            certificate_password_label_for_scheme.set_visible(visible);
            certificate_password_for_scheme.set_visible(visible);
            certificate_hint_for_scheme.set_visible(visible);
        });
        let certificate_path_for_button = certificate_path.clone();
        let certificate_label_for_button = certificate_label.clone();
        let window_for_certificate = self.window.clone();
        certificate_button.connect_clicked(move |_| {
            let dialog = gtk::FileDialog::new();
            dialog.set_title("Choose Nextcloud Certificate or CA File");
            dialog.set_modal(true);
            let filter = gtk::FileFilter::new();
            filter.set_name(Some("Certificates and PKCS#12 bundles"));
            for suffix in ["p12", "pfx", "crt", "cer", "pem"] {
                filter.add_suffix(suffix);
            }
            let filters = gio::ListStore::new::<gtk::FileFilter>();
            filters.append(&filter);
            dialog.set_filters(Some(&filters));
            let certificate_path = certificate_path_for_button.clone();
            let certificate_label = certificate_label_for_button.clone();
            let window = window_for_certificate.clone();
            glib::spawn_future_local(async move {
                if let Ok(file) = dialog.open_future(Some(&window)).await {
                    if let Some(path) = file.path() {
                        *certificate_path.borrow_mut() = Some(path.clone());
                        certificate_label.set_text(&path.display().to_string());
                    }
                }
            });
        });
        dialog.set_extra_child(Some(&grid));
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("connect", "Connect");
        dialog.set_default_response(Some("connect"));
        dialog.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |dialog: &adw::MessageDialog, response| {
            if response == "connect" {
                if let Some(state) = weak.upgrade() {
                    let server_text = server.text().trim().to_string();
                    if server_text.is_empty() {
                        state.status.set_text("Enter a server or IP address");
                    } else {
                        let selected_scheme = scheme.selected();
                        let username_text = username.text().trim().to_string();
                        let port_text = port.text().trim().to_string();
                        let path_text = path.text().trim().to_string();
                        let selected_scheme = match selected_scheme {
                            0 => "sftp",
                            1 => "smb",
                            2 => "ftp",
                            3 => "dav",
                            4 => "davs",
                            5 => "nfs",
                            6 => "nextcloud",
                            _ => "sftp",
                        };
                        if selected_scheme == "nextcloud" && username_text.is_empty() {
                            state.status.set_text("Enter a Nextcloud username or email");
                            dialog.close();
                            return;
                        }
                        let uri = if selected_scheme == "nextcloud" {
                            build_nextcloud_uri(
                                &server_text,
                                &username_text,
                                &port_text,
                                &path_text,
                            )
                        } else {
                            build_connection_uri(
                                selected_scheme,
                                &server_text,
                                &username_text,
                                &port_text,
                                &path_text,
                            )
                        };
                        let save_label = save_connection.is_active().then(|| {
                            let name = name_entry.text().trim().to_string();
                            if !name.is_empty() {
                                name
                            } else if server_text.contains("://") {
                                connections::sanitize_uri(&uri)
                            } else if !username_text.is_empty() {
                                format!("{username_text}@{server_text}")
                            } else {
                                server_text.clone()
                            }
                        });
                        let certificate = certificate_path.borrow().clone();
                        let certificate_password_text = certificate_password.text().to_string();
                        if selected_scheme == "nextcloud" && certificate.is_some() {
                            if let Some(bundle) = certificate {
                                state.import_nextcloud_ca_and_connect(
                                    bundle,
                                    certificate_password_text,
                                    server_text.clone(),
                                    uri,
                                    save_label,
                                );
                            }
                        } else {
                            state.connect_to_location(&uri, save_label);
                        }
                    }
                }
            }
            dialog.close();
        });
        dialog.present();
    }

    fn import_nextcloud_ca_and_connect(
        self: &Rc<Self>,
        bundle: PathBuf,
        password: String,
        server: String,
        uri: String,
        save_label: Option<String>,
    ) {
        self.status.set_text("Trusting Nextcloud CA certificate…");
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(import_nextcloud_ca(&bundle, &password, &server));
        });
        let weak = Rc::downgrade(self);
        glib::timeout_add_local(
            std::time::Duration::from_millis(100),
            move || match receiver.try_recv() {
                Ok(Ok(())) => {
                    if let Some(state) = weak.upgrade() {
                        state.connect_to_location(&uri, save_label.clone());
                    }
                    ControlFlow::Break
                }
                Ok(Err(error)) => {
                    if let Some(state) = weak.upgrade() {
                        state
                            .status
                            .set_text(&format!("Could not trust Nextcloud CA: {error}"));
                    }
                    ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => ControlFlow::Continue,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    if let Some(state) = weak.upgrade() {
                        state
                            .status
                            .set_text("Could not read the Nextcloud certificate bundle");
                    }
                    ControlFlow::Break
                }
            },
        );
    }

    fn connect_to_location(self: &Rc<Self>, uri: &str, save_label: Option<String>) {
        let file = gio::File::for_uri(uri);
        if !needs_network_mount(uri) {
            self.navigate_to(file, true);
            return;
        }
        if let Some(label) = save_label {
            let save_result = self.connections.borrow_mut().add(label, uri.to_string());
            match save_result {
                Ok(()) => self.refresh_sidebar(),
                Err(error) => {
                    self.status
                        .set_text(&format!("Could not save connection: {error}"));
                }
            }
        }
        self.status.set_text(&format!("Connecting to {uri}…"));
        let operation = gtk::MountOperation::new(None::<&gtk::Window>);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = file
                .mount_enclosing_volume_future(gio::MountMountFlags::NONE, Some(&operation))
                .await;
            let Some(state) = weak.upgrade() else {
                return;
            };
            match result {
                Ok(()) => {
                    state.navigate_to(file, true);
                }
                Err(error) => {
                    state
                        .status
                        .set_text(&format!("Could not connect to server: {error}"));
                }
            }
        });
    }

    fn refresh_sidebar(self: &Rc<Self>) {
        let mut places = {
            let bookmarks = self.bookmarks.borrow();
            build_places(self.settings.borrow().show_fstab_mounts, &bookmarks)
        };
        {
            let connections = self.connections.borrow();
            append_saved_places(&mut places, &connections);
        }
        *self.places.borrow_mut() = places.clone();
        while let Some(child) = self.sidebar.first_child() {
            self.sidebar.remove(&child);
        }
        for place in &places {
            self.sidebar.append(&place_row(place));
        }
    }

    fn focus_location_entry(&self) {
        if self.search_toggle.is_active() {
            self.search_toggle.set_active(false);
        }
        self.location_stack.set_visible_child_name("path");
        self.location_entry.grab_focus();
        let length = self.location_entry.text().chars().count() as i32;
        self.location_entry.select_region(0, length);
    }

    fn edit_location(self: &Rc<Self>) {
        if self.location_toggle.is_active() {
            self.focus_location_entry();
        } else {
            self.location_toggle.set_active(true);
        }
    }

    fn refresh_breadcrumbs(self: &Rc<Self>, file: &gio::File, title: &str) {
        while let Some(child) = self.breadcrumb_box.first_child() {
            self.breadcrumb_box.remove(&child);
        }
        let mut crumbs: Vec<(String, gio::File)> = Vec::new();
        if let Some(path) = file.path() {
            for (label, target) in breadcrumb_targets(&path, &glib::home_dir()) {
                crumbs.push((label, gio::File::for_path(target)));
            }
        } else {
            crumbs.push((title.to_string(), file.clone()));
        }
        for (index, (label, target)) in crumbs.into_iter().enumerate() {
            if index > 0 {
                let separator = gtk::Image::from_icon_name("go-next-symbolic");
                separator.add_css_class("dim-label");
                separator.set_pixel_size(12);
                separator.set_margin_start(2);
                separator.set_margin_end(2);
                self.breadcrumb_box.append(&separator);
            }
            let button = gtk::Button::new();
            button.add_css_class("flat");
            if label == "Home" {
                let content = gtk::Box::new(gtk::Orientation::Horizontal, 4);
                let icon = gtk::Image::from_icon_name("go-home-symbolic");
                icon.set_pixel_size(14);
                content.append(&icon);
                content.append(&gtk::Label::new(Some("Home")));
                button.set_child(Some(&content));
                button.set_tooltip_text(Some("Home"));
            } else {
                button.set_label(&label);
                button.set_tooltip_text(Some(&target.uri()));
            }
            let weak = Rc::downgrade(self);
            button.connect_clicked(move |_| {
                if let Some(state) = weak.upgrade() {
                    if needs_network_mount(&target.uri()) {
                        state.connect_to_location(&target.uri(), None);
                    } else {
                        state.navigate_to(target.clone(), true);
                    }
                }
            });
            self.breadcrumb_box.append(&button);
        }
    }

    fn update_location(self: &Rc<Self>, file: &gio::File) {
        let uri = file.uri().to_string();
        let display = file
            .path()
            .map(|path| path.display().to_string())
            .unwrap_or(uri);
        self.location_entry.set_text(&display);
        let home = glib::home_dir();
        let title = match file.uri().as_str() {
            "computer:///" => "Other Locations".to_string(),
            "network:///" => "Network".to_string(),
            "trash:///" => "Trash".to_string(),
            _ if file.path().as_deref() == Some(home.as_path()) => "Home".to_string(),
            _ => file
                .basename()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| "File System".to_string()),
        };
        self.refresh_breadcrumbs(file, &title);
        self.header_title.set_text(&title);
        self.window.set_title(Some(&format!("{title} — Vela")));
        self.up_button.set_sensitive(file.parent().is_some());
        let history = self.history.borrow();
        let index = self.history_index.get();
        self.back_button.set_sensitive(index > 0);
        self.forward_button.set_sensitive(index + 1 < history.len());
        drop(history);
        self.sync_active_tab();
        self.refresh_tab_bar();
    }

    fn suppress_automatic_refresh(&self) {
        self.monitor_suppressed
            .set(self.monitor_suppressed.get().saturating_add(1));
    }

    fn release_automatic_refresh(&self) {
        self.monitor_suppressed
            .set(self.monitor_suppressed.get().saturating_sub(1));
    }

    fn current_view_scroll(&self) -> f64 {
        if self
            .file_view_stack
            .visible_child_name()
            .is_some_and(|name| name.as_str() == "grid")
        {
            self.grid_scroll.vadjustment().value()
        } else {
            self.list_scroll.vadjustment().value()
        }
    }

    fn restore_current_view_scroll(&self, value: f64) {
        let adjustment = if self
            .file_view_stack
            .visible_child_name()
            .is_some_and(|name| name.as_str() == "grid")
        {
            self.grid_scroll.vadjustment()
        } else {
            self.list_scroll.vadjustment()
        };
        adjustment.set_value(value);
    }

    fn start_directory_monitor(self: &Rc<Self>, file: &gio::File) {
        if let Some(source) = self.monitor_debounce.borrow_mut().take() {
            source.remove();
        }
        let monitor = file
            .monitor_directory(
                gio::FileMonitorFlags::WATCH_MOVES,
                None::<&gio::Cancellable>,
            )
            .or_else(|_| {
                file.monitor_directory(gio::FileMonitorFlags::NONE, None::<&gio::Cancellable>)
            });
        let Ok(monitor) = monitor else {
            self.directory_monitor.replace(None);
            return;
        };
        let weak = Rc::downgrade(self);
        monitor.connect_changed(move |_, _, _, _| {
            if let Some(state) = weak.upgrade() {
                state.schedule_monitor_refresh();
            }
        });
        self.directory_monitor.replace(Some(monitor));
    }

    fn schedule_monitor_refresh(self: &Rc<Self>) {
        if let Some(source) = self.monitor_debounce.borrow_mut().take() {
            source.remove();
        }
        let expected = self
            .current_file
            .borrow()
            .as_ref()
            .map(|file| file.uri().to_string());
        if expected.is_none() {
            return;
        }
        let weak = Rc::downgrade(self);
        let source = glib::timeout_add_local(std::time::Duration::from_millis(400), move || {
            let Some(state) = weak.upgrade() else {
                return ControlFlow::Break;
            };
            *state.monitor_debounce.borrow_mut() = None;
            let current = state
                .current_file
                .borrow()
                .as_ref()
                .map(|file| file.uri().to_string());
            if current != expected {
                return ControlFlow::Break;
            }
            if state.operation_active.get()
                || state.file_drag_active.get()
                || state.monitor_suppressed.get() > 0
            {
                state.schedule_monitor_refresh();
                return ControlFlow::Break;
            }
            if let Some(file) = state.current_file.borrow().clone() {
                state.load_directory_preserving_view(file);
            }
            ControlFlow::Break
        });
        *self.monitor_debounce.borrow_mut() = Some(source);
    }

    fn load_directory(self: &Rc<Self>, file: gio::File) {
        self.load_directory_inner(file, false);
    }

    fn load_directory_preserving_view(self: &Rc<Self>, file: gio::File) {
        self.load_directory_inner(file, true);
    }

    fn load_directory_inner(self: &Rc<Self>, file: gio::File, preserve_view: bool) {
        if let Some(source) = self.monitor_debounce.borrow_mut().take() {
            source.remove();
        }
        let generation = self.generation.get().wrapping_add(1);
        self.generation.set(generation);
        if !preserve_view {
            self.status.set_text("Loading…");
        }
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = async {
                let enumerator = file
                    .enumerate_children_future(
                        FILE_ATTRIBUTES,
                        gio::FileQueryInfoFlags::NONE,
                        glib::Priority::DEFAULT,
                    )
                    .await?;
                let mut infos = Vec::new();
                loop {
                    let batch = enumerator
                        .next_files_future(100, glib::Priority::DEFAULT)
                        .await?;
                    if batch.is_empty() {
                        break;
                    }
                    infos.extend(batch);
                }
                Ok::<_, glib::Error>(infos)
            }
            .await;

            let Some(state) = weak.upgrade() else {
                return;
            };
            if state.generation.get() != generation {
                return;
            }
            match result {
                Ok(infos) => {
                    let preserved_selection = if preserve_view {
                        state.selected_uris()
                    } else {
                        Vec::new()
                    };
                    let preserved_scroll = preserve_view.then(|| state.current_view_scroll());
                    let had_pending = state.pending_selection.borrow().is_some()
                        || !state.pending_extra_selection.borrow().is_empty();
                    let mut entries: Vec<FileEntry> = infos
                        .into_iter()
                        .filter(|info| state.show_hidden.get() || !info.is_hidden())
                        .map(|info| {
                            let child = file.resolve_relative_path(info.name());
                            file_entry(child, info)
                        })
                        .collect();
                    {
                        let labels = state.labels.borrow();
                        for entry in &mut entries {
                            if let Some(path) = entry.file.path() {
                                let labels = labels.labels_for(&path);
                                if !labels.is_empty() {
                                    entry
                                        .detail
                                        .push_str(&format!(" · Labels: {}", labels.join(", ")));
                                }
                            }
                        }
                    }
                    sort_entries(
                        &mut entries,
                        state.folders_first.get(),
                        state.sort_column.get(),
                        state.sort_reverse.get(),
                    );
                    state.store.remove_all();
                    for entry in entries {
                        state.store.append(&BoxedAnyObject::new(entry));
                    }
                    state
                        .status
                        .set_text(&format!("{} items", state.store.n_items()));
                    if let Some(path) = state.pending_selection.borrow_mut().take() {
                        for index in 0..state.store.n_items() {
                            let Some(object) = state.store.item(index) else {
                                continue;
                            };
                            let Some(object) = object.downcast::<BoxedAnyObject>().ok() else {
                                continue;
                            };
                            if object.borrow::<FileEntry>().file.path().as_deref()
                                == Some(path.as_path())
                            {
                                state.file_selection.select_item(index, true);
                                state.file_list_view.scroll_to(
                                    index,
                                    gtk::ListScrollFlags::FOCUS | gtk::ListScrollFlags::SELECT,
                                    None,
                                );
                                break;
                            }
                        }
                    }
                    let extra_selections: Vec<PathBuf> = state
                        .pending_extra_selection
                        .borrow_mut()
                        .drain(..)
                        .collect();
                    for path in extra_selections {
                        for index in 0..state.store.n_items() {
                            let Some(object) = state.store.item(index) else {
                                continue;
                            };
                            let Some(object) = object.downcast::<BoxedAnyObject>().ok() else {
                                continue;
                            };
                            if object.borrow::<FileEntry>().file.path().as_deref()
                                == Some(path.as_path())
                            {
                                state.file_selection.select_item(index, false);
                                break;
                            }
                        }
                    }
                    if preserve_view && !had_pending {
                        for uri in preserved_selection {
                            for index in 0..state.store.n_items() {
                                let Some(object) = state.store.item(index) else {
                                    continue;
                                };
                                let Some(object) = object.downcast::<BoxedAnyObject>().ok() else {
                                    continue;
                                };
                                if object.borrow::<FileEntry>().file.uri().as_str() == uri.as_str()
                                {
                                    state.file_selection.select_item(index, false);
                                    break;
                                }
                            }
                        }
                        if let Some(scroll) = preserved_scroll {
                            state.restore_current_view_scroll(scroll);
                        }
                    }
                }
                Err(error) => {
                    state.store.remove_all();
                    state
                        .status
                        .set_text(&format!("Could not open folder: {error}"));
                }
            }
        });
    }

    fn resort_store(self: &Rc<Self>) {
        let mut entries: Vec<FileEntry> = (0..self.store.n_items())
            .filter_map(|index| self.store.item(index))
            .filter_map(|object| object.downcast::<BoxedAnyObject>().ok())
            .map(|object| object.borrow::<FileEntry>().clone())
            .collect();
        sort_entries(
            &mut entries,
            self.folders_first.get(),
            self.sort_column.get(),
            self.sort_reverse.get(),
        );
        self.store.remove_all();
        for entry in entries {
            self.store.append(&BoxedAnyObject::new(entry));
        }
        self.status
            .set_text(&format!("{} items", self.store.n_items()));
    }

    fn cancel_search_debounce(&self) {
        if let Some(source) = self.search_debounce.borrow_mut().take() {
            source.remove();
        }
    }

    fn schedule_search(self: &Rc<Self>, query: &str, options: SearchOptions) {
        self.cancel_search_debounce();
        let query = query.trim().to_string();
        if query.is_empty() {
            self.show_file_view();
            return;
        }
        let weak = Rc::downgrade(self);
        let source = glib::timeout_add_local(std::time::Duration::from_millis(250), move || {
            if let Some(state) = weak.upgrade() {
                *state.search_debounce.borrow_mut() = None;
                state.start_search(&query, options.clone());
            }
            ControlFlow::Break
        });
        *self.search_debounce.borrow_mut() = Some(source);
    }

    fn focus_search_entry(&self) {
        if !self.search_toggle.is_active() {
            self.search_toggle.set_active(true);
        } else {
            self.location_stack.set_visible_child_name("search");
        }
        self.search_entry.grab_focus();
        let length = self.search_entry.text().chars().count() as i32;
        self.search_entry.select_region(0, length);
    }

    fn start_search(self: &Rc<Self>, query: &str, options: SearchOptions) {
        self.cancel_search_debounce();
        let query = query.trim();
        if query.is_empty() {
            self.show_file_view();
            return;
        }
        let current_file = self.current_file.borrow().clone();
        let current_remote = self.search_scope.selected() == 0
            && current_file
                .as_ref()
                .is_some_and(|file| file.path().is_none());
        if current_remote && !self.search_remote.is_active() {
            self.status
                .set_text("Remote content search is opt-in; enable Remote to search this location");
            return;
        }
        let remote_uri = if current_remote {
            current_file.as_ref().map(|file| file.uri().to_string())
        } else {
            None
        };
        let root = if remote_uri.is_some() {
            None
        } else {
            let Some(root) = self.search_root() else {
                self.status
                    .set_text("The selected search location is not available");
                return;
            };
            Some(root)
        };
        self.cancel_search();
        *self.search_query.borrow_mut() = Some(query.to_string());
        *self.search_options.borrow_mut() = Some(options.clone());
        let cancel = Arc::new(AtomicBool::new(false));
        *self.search_cancel.borrow_mut() = Some(cancel.clone());
        let (sender, receiver) = mpsc::channel();
        *self.search_rx.borrow_mut() = Some(receiver);
        self.search_store.remove_all();
        self.stack.set_visible_child_name("search");
        self.search_cancel_button.set_sensitive(true);
        self.search_open_folder_button.set_sensitive(false);
        self.search_open_sagitta_button.set_sensitive(false);
        self.search_open_pdf_button.set_sensitive(false);
        self.search_open_office_button.set_sensitive(false);
        self.status.set_text("Searching…");
        let result = if let Some(uri) = remote_uri {
            search::spawn_remote_search(uri, query.to_string(), options, cancel, sender)
        } else {
            let Some(root) = root else {
                return;
            };
            search::spawn_search(root, query.to_string(), options, cancel, sender)
        };
        if let Err(error) = result {
            self.search_rx.borrow_mut().take();
            self.search_cancel.borrow_mut().take();
            self.stack.set_visible_child_name("files");
            self.status.set_text(&error);
        }
    }

    fn cancel_search(&self) {
        if let Some(cancel) = self.search_cancel.borrow_mut().take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.search_rx.borrow_mut().take();
        self.search_cancel_button.set_sensitive(false);
    }

    fn request_search_cancel(&self) {
        if let Some(cancel) = self.search_cancel.borrow().as_ref() {
            cancel.store(true, Ordering::Relaxed);
            self.search_cancel_button.set_sensitive(false);
            self.status.set_text("Cancelling search…");
        }
    }

    fn show_file_view(&self) {
        self.cancel_search_debounce();
        self.cancel_search();
        self.stack.set_visible_child_name("files");
        self.search_open_folder_button.set_sensitive(false);
        self.search_open_sagitta_button.set_sensitive(false);
        self.search_open_pdf_button.set_sensitive(false);
        self.search_open_office_button.set_sensitive(false);
        self.status
            .set_text(&format!("{} items", self.store.n_items()));
    }

    fn handle_search_event(self: &Rc<Self>, event: SearchEvent) {
        match event {
            SearchEvent::Hit(hit) => {
                self.search_store.append(&BoxedAnyObject::new(hit));
            }
            SearchEvent::Progress { scanned, hits } => {
                self.status.set_text(&format!(
                    "Searching… {scanned} files scanned, {hits} matches"
                ));
            }
            SearchEvent::Finished {
                scanned,
                hits,
                cancelled,
                warnings,
            } => {
                self.search_rx.borrow_mut().take();
                self.search_cancel.borrow_mut().take();
                self.search_cancel_button.set_sensitive(false);
                let mut text = if cancelled {
                    format!("Search cancelled · {hits} matches · {scanned} files scanned")
                } else {
                    format!("{hits} matches · {scanned} files scanned")
                };
                if !warnings.is_empty() {
                    text.push_str(&format!(" · {} helper warnings", warnings.len()));
                }
                self.status.set_text(&text);
            }
        }
    }

    fn selected_file_entries(&self) -> Vec<FileEntry> {
        let mut entries = Vec::new();
        for index in 0..self.store.n_items() {
            if !self.file_selection.is_selected(index) {
                continue;
            }
            let Some(item) = self.store.item(index) else {
                continue;
            };
            let Some(object) = item.downcast::<BoxedAnyObject>().ok() else {
                continue;
            };
            entries.push(object.borrow::<FileEntry>().clone());
        }
        entries
    }

    fn remove_store_uris(&self, uris: &[String]) {
        for index in (0..self.store.n_items()).rev() {
            let Some(item) = self.store.item(index) else {
                continue;
            };
            let Some(object) = item.downcast::<BoxedAnyObject>().ok() else {
                continue;
            };
            let remove = {
                let entry = object.borrow::<FileEntry>();
                let uri = entry.file.uri();
                uris.iter().any(|item| item == uri.as_str())
            };
            if remove {
                self.store.remove(index);
            }
        }
    }

    fn edit_labels_for_selection(self: &Rc<Self>) {
        let selected = self.selected_file_entries();
        if selected.is_empty() {
            self.status
                .set_text("Select one or more files to edit their labels");
            return;
        }
        let paths: Vec<PathBuf> = selected
            .iter()
            .filter_map(|entry| entry.file.path())
            .collect();
        if paths.is_empty() {
            self.status
                .set_text("Labels are available for local files only");
            return;
        }
        let labels = self.labels.borrow();
        let current = if paths.len() == 1 {
            labels.labels_for(&paths[0])
        } else {
            let first = labels.labels_for(&paths[0]);
            if paths.iter().all(|path| labels.labels_for(path) == first) {
                first
            } else {
                Vec::new()
            }
        };
        drop(labels);
        let body = if selected.len() == 1 {
            format!("Comma-separated labels for {}", selected[0].name)
        } else {
            format!(
                "Comma-separated labels for {} selected items; saving replaces their labels",
                selected.len()
            )
        };
        self.suppress_automatic_refresh();
        let dialog = adw::MessageDialog::new(Some(&self.window), Some("Labels"), Some(&body));
        let label_entry = gtk::Entry::new();
        label_entry.set_placeholder_text(Some("work, urgent"));
        label_entry.set_text(&current.join(", "));
        label_entry.set_activates_default(true);
        dialog.set_extra_child(Some(&label_entry));
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("save", "Save");
        dialog.set_default_response(Some("save"));
        dialog.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |dialog: &adw::MessageDialog, response| {
            if let Some(state) = weak.upgrade() {
                state.release_automatic_refresh();
            }
            if response == "save" {
                let labels = parse_label_text(&label_entry.text());
                if let Some(state) = weak.upgrade() {
                    let updates: Vec<(PathBuf, Vec<String>)> = paths
                        .iter()
                        .map(|path| (path.clone(), labels.clone()))
                        .collect();
                    match state.labels.borrow_mut().set_labels_many(&updates) {
                        Ok(()) => state.status.set_text("Labels updated"),
                        Err(error) => state.status.set_text(&error),
                    }
                }
            }
            dialog.close();
        });
        dialog.present();
    }

    fn new_folder(self: &Rc<Self>) {
        let Some(parent) = self
            .current_file
            .borrow()
            .as_ref()
            .and_then(|file| file.path())
        else {
            self.status
                .set_text("New Folder is available for local folders only");
            return;
        };
        self.suppress_automatic_refresh();
        let dialog =
            adw::MessageDialog::new(Some(&self.window), Some("New Folder"), Some("Folder name"));
        let name_entry = gtk::Entry::new();
        name_entry.set_placeholder_text(Some("Folder name"));
        name_entry.set_activates_default(true);
        dialog.set_extra_child(Some(&name_entry));
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("create", "Create");
        dialog.set_default_response(Some("create"));
        dialog.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |dialog: &adw::MessageDialog, response| {
            if let Some(state) = weak.upgrade() {
                state.release_automatic_refresh();
            }
            if response == "create" {
                if let Some(state) = weak.upgrade() {
                    let name = name_entry.text().trim().to_string();
                    if name.is_empty() || name == "." || name == ".." || name.contains('/') {
                        state.status.set_text("Enter a valid folder name");
                    } else {
                        let path = parent.join(&name);
                        match std::fs::create_dir(&path) {
                            Ok(()) => {
                                state.push_undo(UndoEntry::NewFolder { path: path.clone() });
                                state.pending_selection.replace(Some(path));
                                state.reload_current();
                                state.status.set_text("Folder created");
                            }
                            Err(error) => {
                                state
                                    .status
                                    .set_text(&format!("Could not create folder: {error}"));
                            }
                        }
                    }
                }
            }
            dialog.close();
        });
        dialog.present();
    }

    fn rename_selected(self: &Rc<Self>) {
        let selected = self.selected_file_entries();
        if selected.len() != 1 {
            self.status.set_text("Select one item to rename");
            return;
        }
        let Some(path) = selected[0].file.path() else {
            self.status
                .set_text("Rename is available for local items only");
            return;
        };
        let Some(parent) = path.parent().map(|parent| parent.to_path_buf()) else {
            return;
        };
        let current_name = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        self.suppress_automatic_refresh();
        let dialog = adw::MessageDialog::new(Some(&self.window), Some("Rename"), Some("New name"));
        let name_entry = gtk::Entry::new();
        name_entry.set_text(&current_name);
        name_entry.set_activates_default(true);
        dialog.set_extra_child(Some(&name_entry));
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("rename", "Rename");
        dialog.set_default_response(Some("rename"));
        dialog.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |dialog: &adw::MessageDialog, response| {
            if let Some(state) = weak.upgrade() {
                state.release_automatic_refresh();
            }
            if response == "rename" {
                if let Some(state) = weak.upgrade() {
                    let name = name_entry.text().trim().to_string();
                    if name.is_empty() || name == "." || name == ".." || name.contains('/') {
                        state.status.set_text("Enter a valid file name");
                    } else {
                        let destination = parent.join(&name);
                        if destination == path {
                            dialog.close();
                            return;
                        }
                        if destination.exists() {
                            state
                                .status
                                .set_text("A file with that name already exists");
                        } else {
                            match std::fs::rename(&path, &destination) {
                                Ok(()) => {
                                    state.push_undo(UndoEntry::Rename {
                                        from: path.clone(),
                                        to: destination.clone(),
                                    });
                                    state.pending_selection.replace(Some(destination));
                                    state.reload_current();
                                    state.status.set_text("Renamed");
                                }
                                Err(error) => {
                                    state.status.set_text(&format!("Could not rename: {error}"));
                                }
                            }
                        }
                    }
                }
            }
            dialog.close();
        });
        dialog.present();
    }

    fn selected_local_paths(&self) -> Vec<PathBuf> {
        self.selected_file_entries()
            .into_iter()
            .filter_map(|entry| entry.file.path())
            .collect()
    }

    fn selected_uris(&self) -> Vec<String> {
        self.selected_file_entries()
            .into_iter()
            .map(|entry| entry.file.uri().to_string())
            .collect()
    }

    fn copy_selected_to_clipboard(&self) {
        let items = self.selected_uris();
        if items.is_empty() {
            self.status.set_text("Select items to copy");
            return;
        }
        let count = items.len();
        let clipboard_result = self.set_system_file_clipboard(&items, false);
        *self.file_clipboard.borrow_mut() = Some(FileClipboard { items, cut: false });
        if let Err(error) = clipboard_result {
            self.status.set_text(&format!(
                "Copied {count} item{}; system clipboard unavailable: {error}",
                if count == 1 { "" } else { "s" }
            ));
        } else {
            self.status.set_text(&format!(
                "Copied {count} item{}",
                if count == 1 { "" } else { "s" }
            ));
        }
    }

    fn cut_selected_to_clipboard(&self) {
        let items = self.selected_uris();
        if items.is_empty() {
            self.status.set_text("Select items to cut");
            return;
        }
        let count = items.len();
        let clipboard_result = self.set_system_file_clipboard(&items, true);
        *self.file_clipboard.borrow_mut() = Some(FileClipboard { items, cut: true });
        if let Err(error) = clipboard_result {
            self.status.set_text(&format!(
                "Cut {count} item{}; system clipboard unavailable: {error}",
                if count == 1 { "" } else { "s" }
            ));
        } else {
            self.status.set_text(&format!(
                "Cut {count} item{}",
                if count == 1 { "" } else { "s" }
            ));
        }
    }

    fn set_system_file_clipboard(&self, items: &[String], cut: bool) -> Result<(), String> {
        let Some(display) = gtk::gdk::Display::default() else {
            return Err("no display clipboard".to_string());
        };
        let clipboard = display.clipboard();
        let uri_list = file_uri_list_payload(items);
        let plain_paths = plain_paths_payload(items);
        let gnome_files = gnome_copied_files_payload(items, cut);
        let file_provider =
            file_list_content_provider(items).ok_or_else(|| "no files to copy".to_string())?;
        let providers = [
            // Publish a real file list, not just path text. Browser/Electron
            // chats use this (and the portal formats GDK derives from it) to
            // paste copied photos as attachments instead of plain paths.
            file_provider,
            gtk::gdk::ContentProvider::for_bytes(
                "text/plain",
                &glib::Bytes::from(plain_paths.as_bytes()),
            ),
            gtk::gdk::ContentProvider::for_bytes(
                "text/uri-list",
                &glib::Bytes::from(uri_list.as_bytes()),
            ),
            gtk::gdk::ContentProvider::for_bytes(
                "x-special/gnome-copied-files",
                &glib::Bytes::from(gnome_files.as_bytes()),
            ),
        ];
        let provider = gtk::gdk::ContentProvider::new_union(&providers);
        clipboard
            .set_content(Some(&provider))
            .map_err(|error| error.to_string())
    }

    fn clear_system_file_clipboard(&self) {
        let Some(display) = gtk::gdk::Display::default() else {
            return;
        };
        let _ = display
            .clipboard()
            .set_content(None::<&gtk::gdk::ContentProvider>);
    }

    fn open_selected(self: &Rc<Self>) {
        let entries = self.selected_file_entries();
        if entries.is_empty() {
            self.status.set_text("Select items to open");
            return;
        }
        for entry in entries {
            self.open_entry(entry);
        }
    }

    fn open_external_files(self: &Rc<Self>, files: &[gio::File]) {
        let Some(first) = files.first() else {
            return;
        };
        if first.path().is_some_and(|path| path.is_dir()) {
            self.navigate_to(first.clone(), true);
            self.window.present();
            return;
        }
        self.reveal_external_files(files);
    }

    fn reveal_external_files(self: &Rc<Self>, files: &[gio::File]) {
        let paths: Vec<PathBuf> = files.iter().filter_map(|file| file.path()).collect();
        let Some(first) = paths.first().cloned() else {
            if let Some(first) = files.first() {
                if let Some(parent) = first.parent() {
                    self.navigate_to(parent, true);
                    self.window.present();
                }
            }
            return;
        };
        let parent = first
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("/"));
        let selections: Vec<PathBuf> = paths
            .into_iter()
            .filter(|path| path.parent() == Some(parent.as_path()))
            .collect();
        self.navigate_to(gio::File::for_path(&parent), true);
        if let Some(first) = selections.first() {
            self.pending_selection.replace(Some(first.clone()));
        }
        self.pending_extra_selection.borrow_mut().clear();
        self.pending_extra_selection
            .borrow_mut()
            .extend(selections.into_iter().skip(1));
        self.window.present();
    }

    fn open_external_folders(self: &Rc<Self>, files: &[gio::File]) {
        let Some(first) = files.first() else {
            return;
        };
        if let Some(path) = first.path() {
            let folder = if path.is_dir() {
                path
            } else {
                path.parent().map(Path::to_path_buf).unwrap_or(path)
            };
            self.navigate_to(gio::File::for_path(folder), true);
        } else {
            self.navigate_to(first.clone(), true);
        }
        self.window.present();
    }

    fn set_list_zoom(self: &Rc<Self>, index: usize) {
        let index = index.min(LIST_ZOOM_LEVELS.len().saturating_sub(1));
        if self.list_zoom.get() == index {
            self.status.set_text(&format!(
                "List icon size is already {}px",
                LIST_ZOOM_LEVELS[index]
            ));
            return;
        }
        self.list_zoom.set(index);
        self.settings.borrow_mut().list_zoom = index;
        self.save_settings();
        self.reload_current();
        self.status
            .set_text(&format!("List icon size: {}px", LIST_ZOOM_LEVELS[index]));
    }

    fn set_icon_zoom(self: &Rc<Self>, index: usize) {
        let index = index.min(ICON_ZOOM_LEVELS.len().saturating_sub(1));
        if self.icon_zoom.get() == index {
            self.status.set_text(&format!(
                "Icon size is already {}px",
                ICON_ZOOM_LEVELS[index].0
            ));
            return;
        }
        self.icon_zoom.set(index);
        self.settings.borrow_mut().icon_zoom = index;
        self.save_settings();
        self.reload_current();
        self.status
            .set_text(&format!("Icon size: {}px", ICON_ZOOM_LEVELS[index].0));
    }

    fn zoom_in(self: &Rc<Self>) {
        if self.icons_toggle.is_active() {
            self.set_icon_zoom(self.icon_zoom.get() + 1);
        } else {
            self.set_list_zoom(self.list_zoom.get() + 1);
        }
    }

    fn zoom_out(self: &Rc<Self>) {
        if self.icons_toggle.is_active() {
            self.set_icon_zoom(self.icon_zoom.get().saturating_sub(1));
        } else {
            self.set_list_zoom(self.list_zoom.get().saturating_sub(1));
        }
    }

    fn zoom_reset(self: &Rc<Self>) {
        if self.icons_toggle.is_active() {
            self.set_icon_zoom(DEFAULT_ICON_ZOOM);
        } else {
            self.set_list_zoom(DEFAULT_LIST_ZOOM);
        }
    }

    fn select_all(&self) {
        self.file_selection.select_all();
        self.status.set_text("Selected all items");
    }

    fn open_in_console(self: &Rc<Self>) {
        let Some(folder) = self
            .current_file
            .borrow()
            .as_ref()
            .and_then(|file| file.path())
        else {
            self.status
                .set_text("Open in Console is available for local folders only");
            return;
        };
        for program in ["ptyxis", "gnome-terminal", "kgx", "konsole", "xterm"] {
            let Some(executable) = find_in_path(program) else {
                continue;
            };
            let mut command = std::process::Command::new(executable);
            command.current_dir(&folder);
            match program {
                "ptyxis" => {
                    command
                        .arg("--new-window")
                        .arg(format!("--working-directory={}", folder.display()));
                }
                "gnome-terminal" | "kgx" => {
                    command.arg(format!("--working-directory={}", folder.display()));
                }
                "konsole" => {
                    command.arg("--workdir").arg(&folder);
                }
                _ => {}
            }
            match command.spawn() {
                Ok(_) => {
                    self.status.set_text("Opened folder in console");
                    return;
                }
                Err(error) => {
                    self.status
                        .set_text(&format!("Could not open console: {error}"));
                    return;
                }
            }
        }
        self.status.set_text("No terminal application was found");
    }

    #[allow(deprecated)]
    fn open_current_with(self: &Rc<Self>) {
        let Some(file) = self.current_file.borrow().clone() else {
            return;
        };
        self.open_files_with_dialog(vec![file]);
    }

    fn open_selected_with(self: &Rc<Self>) {
        let entries = self.selected_file_entries();
        if entries.is_empty() {
            self.status.set_text("Select items to open");
            return;
        }
        self.open_files_with_dialog(
            entries
                .into_iter()
                .map(|entry| entry.file)
                .collect::<Vec<_>>(),
        );
    }

    fn open_selected_with_pictor(self: &Rc<Self>) {
        let paths: Vec<PathBuf> = self
            .selected_file_entries()
            .into_iter()
            .filter_map(|entry| entry.file.path())
            .collect();
        if paths.is_empty() {
            self.status
                .set_text("Open with Pictor is available for local files and folders only");
            return;
        }
        self.open_paths_with_pictor(paths);
    }

    fn open_current_folder_with_pictor(self: &Rc<Self>) {
        let Some(path) = self
            .current_file
            .borrow()
            .as_ref()
            .and_then(|file| file.path())
        else {
            self.status
                .set_text("Open Folder with Pictor is available for local folders only");
            return;
        };
        self.open_paths_with_pictor(vec![path]);
    }

    fn open_paths_with_pictor(self: &Rc<Self>, paths: Vec<PathBuf>) {
        let media = collect_media_files(&paths);
        if media.is_empty() {
            self.status
                .set_text("No audio or video files were found in the selection");
            return;
        }
        match launch_pictor_with_files(&media) {
            Ok(()) => self
                .status
                .set_text(&format!("Opened {} media file(s) in Pictor", media.len())),
            Err(error) => self.status.set_text(&error),
        }
    }

    #[allow(deprecated)]
    fn open_files_with_dialog(self: &Rc<Self>, files: Vec<gio::File>) {
        let Some(file) = files.first().cloned() else {
            return;
        };
        let shared_content_type = shared_file_content_type(&files)
            .filter(|content_type| content_type != "inode/directory");
        let dialog = gtk::AppChooserDialog::new(Some(&self.window), gtk::DialogFlags::MODAL, &file);
        dialog.set_heading("Open With");
        dialog.set_title(Some("Open With"));
        dialog.set_default_response(gtk::ResponseType::Ok);
        let set_default = shared_content_type.map(|content_type| {
            let description = gio::content_type_get_description(&content_type);
            let check = gtk::CheckButton::with_label(&format!("Set as default for {description}"));
            check.set_margin_top(12);
            check.set_margin_bottom(6);
            check.set_margin_start(12);
            check.set_margin_end(12);
            check.set_tooltip_text(Some(
                "Make the selected application the default for this file type",
            ));
            dialog.content_area().append(&check);
            (check, content_type, description)
        });
        let weak = Rc::downgrade(self);
        let launch_files = files;
        dialog.connect_response(move |dialog, response| {
            if app_chooser_accepted(response)
                && let Some(app_info) = dialog.app_info()
            {
                let app_name = app_info.name();
                let result = app_info.launch(&launch_files, None::<&gio::AppLaunchContext>);
                let mut message = match result {
                    Ok(()) => format!("Opened with {app_name}"),
                    Err(error) => format!("Could not open with application: {error}"),
                };
                if let Some((check, content_type, description)) = set_default.as_ref()
                    && check.is_active()
                {
                    match app_info.set_as_default_for_type(content_type) {
                        Ok(()) => {
                            message.push_str(&format!(
                                "; set {app_name} as default for {description}"
                            ));
                        }
                        Err(error) => {
                            message.push_str(&format!("; could not set default: {error}"));
                        }
                    }
                }
                if let Some(state) = weak.upgrade() {
                    state.status.set_text(&message);
                }
            }
            dialog.close();
        });
        dialog.present();
    }

    fn bookmark_current(self: &Rc<Self>) {
        let Some(file) = self.current_file.borrow().clone() else {
            self.status.set_text("No current location to bookmark");
            return;
        };
        let uri = connections::sanitize_uri(&file.uri());
        let label = self.header_title.text().to_string();
        let result = self.bookmarks.borrow_mut().add(label, uri);
        match result {
            Ok(true) => {
                self.refresh_sidebar();
                self.status.set_text("Bookmark added");
            }
            Ok(false) => self.status.set_text("Already bookmarked"),
            Err(error) => self
                .status
                .set_text(&format!("Could not save bookmark: {error}")),
        }
    }

    fn reorder_bookmark(self: &Rc<Self>, source_uri: &str, target_uri: &str, after: bool) {
        let result = self
            .bookmarks
            .borrow_mut()
            .reorder(source_uri, target_uri, after);
        if matches!(result, Ok(true)) {
            self.refresh_sidebar();
        }
    }

    fn remove_bookmark(self: &Rc<Self>, uri: &str) {
        let result = self.bookmarks.borrow_mut().remove(uri);
        match result {
            Ok(true) => {
                self.refresh_sidebar();
                self.status.set_text("Bookmark removed");
            }
            Ok(false) => self.status.set_text("Bookmark not found"),
            Err(error) => self
                .status
                .set_text(&format!("Could not remove bookmark: {error}")),
        }
    }

    fn remove_connection(self: &Rc<Self>, uri: &str) {
        let result = self.connections.borrow_mut().remove(uri);
        match result {
            Ok(true) => {
                self.refresh_sidebar();
                self.status.set_text("Server removed");
            }
            Ok(false) => self.status.set_text("Saved server not found"),
            Err(error) => self
                .status
                .set_text(&format!("Could not remove server: {error}")),
        }
    }

    fn show_connection_context_menu(
        self: &Rc<Self>,
        uri: String,
        parent: &gtk::Widget,
        x: f64,
        y: f64,
    ) {
        let popover = gtk::Popover::new();
        popover.set_has_arrow(false);
        let menu = gtk::Box::new(gtk::Orientation::Vertical, 0);
        menu.set_margin_top(6);
        menu.set_margin_bottom(6);
        menu.set_margin_start(6);
        menu.set_margin_end(6);
        menu.set_size_request(190, -1);
        let weak = Rc::downgrade(self);
        let open_uri = uri.clone();
        menu.append(&context_menu_button(
            "Open",
            weak.clone(),
            &popover,
            move |state| {
                if needs_network_mount(&open_uri) {
                    state.connect_to_location(&open_uri, None);
                } else {
                    state.navigate_to(gio::File::for_uri(&open_uri), true);
                }
            },
        ));
        let remove_uri = uri;
        menu.append(&context_menu_button(
            "Remove Server",
            weak,
            &popover,
            move |state| state.remove_connection(&remove_uri),
        ));
        popover.set_child(Some(&menu));
        popover.set_parent(parent);
        popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        popover.connect_closed(|popover| {
            popover.unparent();
        });
        popover.popup();
    }

    fn show_bookmark_context_menu(
        self: &Rc<Self>,
        uri: String,
        parent: &gtk::Widget,
        x: f64,
        y: f64,
    ) {
        let popover = gtk::Popover::new();
        popover.set_has_arrow(false);
        let menu = gtk::Box::new(gtk::Orientation::Vertical, 0);
        menu.set_margin_top(6);
        menu.set_margin_bottom(6);
        menu.set_margin_start(6);
        menu.set_margin_end(6);
        menu.set_size_request(190, -1);
        let weak = Rc::downgrade(self);
        let open_uri = uri.clone();
        menu.append(&context_menu_button(
            "Open",
            weak.clone(),
            &popover,
            move |state| {
                let file = gio::File::for_uri(&open_uri);
                if needs_network_mount(&file.uri()) {
                    state.connect_to_location(&file.uri(), None);
                } else {
                    state.navigate_to(file, true);
                }
            },
        ));
        let remove_uri = uri;
        menu.append(&context_menu_button(
            "Remove Bookmark",
            weak,
            &popover,
            move |state| state.remove_bookmark(&remove_uri),
        ));
        popover.set_child(Some(&menu));
        popover.set_parent(parent);
        popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        popover.connect_closed(|popover| {
            popover.unparent();
        });
        popover.popup();
    }

    fn show_mount_context_menu(
        self: &Rc<Self>,
        mount: gio::Mount,
        parent: &gtk::Widget,
        x: f64,
        y: f64,
    ) {
        let popover = gtk::Popover::new();
        popover.set_has_arrow(false);
        let menu = gtk::Box::new(gtk::Orientation::Vertical, 0);
        menu.set_margin_top(6);
        menu.set_margin_bottom(6);
        menu.set_margin_start(6);
        menu.set_margin_end(6);
        menu.set_size_request(190, -1);
        let weak = Rc::downgrade(self);
        let root = mount.root();
        menu.append(&context_menu_button(
            "Open",
            weak.clone(),
            &popover,
            move |state| state.navigate_to(root.clone(), true),
        ));
        if mount.can_unmount() {
            let mount_for_action = mount.clone();
            menu.append(&context_menu_button(
                "Unmount",
                weak.clone(),
                &popover,
                move |state| state.unmount_mount(&mount_for_action, false),
            ));
        }
        if mount.can_eject() {
            let mount_for_action = mount.clone();
            menu.append(&context_menu_button(
                "Eject",
                weak,
                &popover,
                move |state| state.unmount_mount(&mount_for_action, true),
            ));
        }
        popover.set_child(Some(&menu));
        popover.set_parent(parent);
        popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        popover.connect_closed(|popover| {
            popover.unparent();
        });
        popover.popup();
    }

    fn unmount_mount(self: &Rc<Self>, mount: &gio::Mount, eject: bool) {
        let operation = gtk::MountOperation::new(Some(&self.window));
        let mount = mount.clone();
        let root = mount.root();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = if eject {
                mount
                    .eject_with_operation_future(gio::MountUnmountFlags::NONE, Some(&operation))
                    .await
            } else {
                mount
                    .unmount_with_operation_future(gio::MountUnmountFlags::NONE, Some(&operation))
                    .await
            };
            if let Some(state) = weak.upgrade() {
                match result {
                    Ok(()) => {
                        state.status.set_text(if eject {
                            "Ejected drive"
                        } else {
                            "Unmounted drive"
                        });
                        state.refresh_sidebar();
                        let current = state.current_file.borrow().clone();
                        let on_mount = current.as_ref().is_some_and(|current| {
                            match (current.path(), root.path()) {
                                (Some(current), Some(root)) => {
                                    current == root || current.starts_with(root)
                                }
                                _ => current.uri().as_str().starts_with(root.uri().as_str()),
                            }
                        });
                        if on_mount {
                            state.navigate_to(gio::File::for_path(glib::home_dir()), true);
                        }
                    }
                    Err(error) => state.status.set_text(&format!(
                        "Could not {} drive: {error}",
                        if eject { "eject" } else { "unmount" }
                    )),
                }
            }
        });
    }

    fn new_document_dialog(self: &Rc<Self>) {
        let Some(current_folder) = self
            .current_file
            .borrow()
            .as_ref()
            .and_then(|file| file.path())
        else {
            self.status
                .set_text("New documents are available for local folders only");
            return;
        };
        self.suppress_automatic_refresh();
        let templates = template_files();
        let dialog = adw::MessageDialog::new(
            Some(&self.window),
            Some("New Document"),
            Some("Enter a name and choose a blank format or a template."),
        );
        let name_entry = gtk::Entry::new();
        name_entry.set_placeholder_text(Some("foo"));
        name_entry.set_activates_default(true);
        let mut start_labels = vec!["Blank document".to_string()];
        for template in &templates {
            start_labels.push(
                template
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_else(|| "Template".to_string()),
            );
        }
        let start_label_refs: Vec<&str> = start_labels.iter().map(String::as_str).collect();
        let start_from = gtk::DropDown::from_strings(&start_label_refs);
        let format = gtk::DropDown::from_strings(&[
            "No extension",
            "Text (.txt)",
            "Markdown (.md)",
            "Shell script (.sh)",
            "OpenDocument Text (.odt)",
            "OpenDocument Spreadsheet (.ods)",
            "OpenDocument Presentation (.odp)",
        ]);
        format.set_selected(1);
        let grid = gtk::Grid::new();
        grid.set_column_spacing(10);
        grid.set_row_spacing(8);
        let name_label = gtk::Label::new(Some("Name"));
        name_label.set_xalign(0.0);
        grid.attach(&name_label, 0, 0, 1, 1);
        name_entry.set_hexpand(true);
        grid.attach(&name_entry, 1, 0, 1, 1);
        let start_from_label = gtk::Label::new(Some("Start from"));
        start_from_label.set_xalign(0.0);
        grid.attach(&start_from_label, 0, 1, 1, 1);
        start_from.set_hexpand(true);
        grid.attach(&start_from, 1, 1, 1, 1);
        if templates.is_empty() {
            start_from_label.set_visible(false);
            start_from.set_visible(false);
        }
        let format_label = gtk::Label::new(Some("Format"));
        format_label.set_xalign(0.0);
        grid.attach(&format_label, 0, 2, 1, 1);
        format.set_hexpand(true);
        grid.attach(&format, 1, 2, 1, 1);
        let error = gtk::Label::new(None);
        error.add_css_class("error");
        error.set_xalign(0.0);
        error.set_visible(false);
        grid.attach(&error, 0, 3, 2, 1);

        let templates_for_selection = templates.clone();
        let name_for_selection = name_entry.clone();
        let format_for_selection = format.clone();
        start_from.connect_selected_notify(move |dropdown| {
            let selected = dropdown.selected() as usize;
            if selected == 0 {
                format_for_selection.set_sensitive(true);
            } else {
                format_for_selection.set_sensitive(false);
                if let Some(template) = templates_for_selection.get(selected - 1) {
                    if let Some(name) = template.file_name() {
                        name_for_selection.set_text(&name.to_string_lossy());
                    }
                }
            }
        });

        dialog.set_extra_child(Some(&grid));
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("create", "Create");
        dialog.set_default_response(Some("create"));
        dialog.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |dialog: &adw::MessageDialog, response| {
            if response != "create" {
                if let Some(state) = weak.upgrade() {
                    state.release_automatic_refresh();
                }
                dialog.close();
                return;
            }
            let Some(state) = weak.upgrade() else {
                dialog.close();
                return;
            };
            let name = name_entry.text().trim().to_string();
            if name.is_empty() || name == "." || name == ".." || name.contains('/') {
                error.set_text("Enter a valid file name");
                error.set_visible(true);
                return;
            }
            let selected_template = if start_from.selected() > 0 {
                templates.get((start_from.selected() - 1) as usize).cloned()
            } else {
                None
            };
            let (destination, create_result) = if let Some(template) = selected_template {
                let file_name = template_document_file_name(&name, &template);
                let destination = unique_named_destination(&current_folder, &file_name);
                let result = copy_template_document(&template, &destination);
                (destination, result)
            } else {
                let selected_format = match format.selected() {
                    0 => NewDocumentFormat::None,
                    1 => NewDocumentFormat::Text,
                    2 => NewDocumentFormat::Markdown,
                    3 => NewDocumentFormat::Shell,
                    4 => NewDocumentFormat::Odt,
                    5 => NewDocumentFormat::Ods,
                    6 => NewDocumentFormat::Odp,
                    _ => NewDocumentFormat::Text,
                };
                let file_name = document_file_name(&name, selected_format);
                let destination = unique_named_destination(&current_folder, &file_name);
                let result = create_document_file(&destination, selected_format);
                (destination, result)
            };
            if let Err(create_error) = create_result {
                error.set_text(&create_error);
                error.set_visible(true);
                return;
            }
            state.push_undo(UndoEntry::NewFile {
                path: destination.clone(),
            });
            state.pending_selection.replace(Some(destination.clone()));
            state.reload_current();
            state.status.set_text(&format!(
                "Created {}",
                destination
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_else(|| "document".to_string())
            ));
            state.release_automatic_refresh();
            dialog.close();
        });
        dialog.present();
    }

    fn show_empty_context_menu(self: &Rc<Self>, parent: &gtk::Widget, x: f64, y: f64) {
        let popover = gtk::Popover::new();
        popover.set_has_arrow(false);
        let menu = gtk::Box::new(gtk::Orientation::Vertical, 0);
        menu.set_margin_top(6);
        menu.set_margin_bottom(6);
        menu.set_margin_start(6);
        menu.set_margin_end(6);
        menu.set_size_request(240, -1);
        let weak = Rc::downgrade(self);
        menu.append(&context_menu_button(
            "New Folder",
            weak.clone(),
            &popover,
            |state| state.new_folder(),
        ));
        menu.append(&context_menu_button(
            "New Document…",
            weak.clone(),
            &popover,
            |state| state.new_document_dialog(),
        ));
        menu.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        menu.append(&context_menu_button(
            "Open With…",
            weak.clone(),
            &popover,
            |state| state.open_current_with(),
        ));
        if pictor_desktop_path().is_some() {
            menu.append(&context_menu_button(
                "Open Folder with Pictor",
                weak.clone(),
                &popover,
                |state| state.open_current_folder_with_pictor(),
            ));
        }
        menu.append(&context_menu_button(
            "Open in Console",
            weak.clone(),
            &popover,
            |state| state.open_in_console(),
        ));
        menu.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let paste_button = context_menu_button("Paste", weak.clone(), &popover, |state| {
            state.paste_clipboard()
        });
        paste_button.set_sensitive(
            self.file_clipboard.borrow().is_some()
                || gtk::gdk::Display::default()
                    .is_some_and(|display| clipboard_has_file_data(&display.clipboard())),
        );
        menu.append(&paste_button);
        menu.append(&context_menu_button(
            "Select All",
            weak,
            &popover,
            |state| state.select_all(),
        ));
        popover.set_child(Some(&menu));
        popover.set_parent(parent);
        popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        popover.connect_closed(|popover| {
            popover.unparent();
        });
        popover.popup();
    }

    fn show_file_context_menu(self: &Rc<Self>, parent: &gtk::Widget, x: f64, y: f64) {
        let popover = gtk::Popover::new();
        popover.set_has_arrow(false);
        let menu = gtk::Box::new(gtk::Orientation::Vertical, 0);
        menu.set_margin_top(6);
        menu.set_margin_bottom(6);
        menu.set_margin_start(6);
        menu.set_margin_end(6);
        menu.set_size_request(230, -1);
        let weak = Rc::downgrade(self);
        menu.append(&context_menu_button(
            "Open",
            weak.clone(),
            &popover,
            |state| state.open_selected(),
        ));
        menu.append(&context_menu_button(
            "Open With…",
            weak.clone(),
            &popover,
            |state| state.open_selected_with(),
        ));
        let selected_entries = self.selected_file_entries();
        let extract_action = selected_entries.len() == 1
            && !selected_entries[0].is_dir
            && selected_entries[0]
                .file
                .path()
                .is_some_and(|path| archive_kind_for_path(&path).is_some());
        let pictor_action = pictor_desktop_path().is_some()
            && selected_entries.iter().any(|entry| {
                entry.is_dir || entry.file.path().is_some_and(|path| is_media_path(&path))
            });
        if pictor_action {
            menu.append(&context_menu_button(
                "Open with Pictor",
                weak.clone(),
                &popover,
                |state| state.open_selected_with_pictor(),
            ));
        }
        if extract_action {
            menu.append(&context_menu_button(
                "Extract Here",
                weak.clone(),
                &popover,
                |state| state.extract_selected(),
            ));
            menu.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        }
        menu.append(&context_menu_button(
            "Cut",
            weak.clone(),
            &popover,
            |state| state.cut_selected_to_clipboard(),
        ));
        menu.append(&context_menu_button(
            "Copy",
            weak.clone(),
            &popover,
            |state| state.copy_selected_to_clipboard(),
        ));
        menu.append(&context_menu_button(
            "Move to…",
            weak.clone(),
            &popover,
            |state| state.choose_transfer_destination(true),
        ));
        menu.append(&context_menu_button(
            "Copy to…",
            weak.clone(),
            &popover,
            |state| state.choose_transfer_destination(false),
        ));
        menu.append(&context_menu_button(
            "Rename…",
            weak.clone(),
            &popover,
            |state| state.rename_selected(),
        ));
        menu.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        menu.append(&context_menu_button(
            "Compress",
            weak.clone(),
            &popover,
            |state| state.compress_selected(),
        ));
        menu.append(&context_menu_button(
            "Email",
            weak.clone(),
            &popover,
            |state| state.email_selected(),
        ));
        menu.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        menu.append(&context_menu_button(
            "Move to Trash",
            weak.clone(),
            &popover,
            |state| state.trash_selected(),
        ));
        menu.append(&context_menu_button(
            "Delete Permanently",
            weak.clone(),
            &popover,
            |state| state.delete_selected_permanently(),
        ));
        menu.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        menu.append(&context_menu_button(
            "Properties",
            weak.clone(),
            &popover,
            |state| state.show_selected_properties(),
        ));
        menu.append(&context_menu_button(
            "Permissions…",
            weak,
            &popover,
            |state| state.show_selected_permissions(),
        ));
        popover.set_child(Some(&menu));
        popover.set_parent(parent);
        popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        popover.connect_closed(|popover| {
            popover.unparent();
        });
        popover.popup();
    }

    fn choose_transfer_destination(self: &Rc<Self>, cut: bool) {
        let items = self.selected_uris();
        if items.is_empty() {
            self.status.set_text("Select items first");
            return;
        }
        let dialog = gtk::FileDialog::new();
        dialog.set_title(if cut { "Move To" } else { "Copy To" });
        dialog.set_modal(true);
        let window = self.window.clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            if let Ok(destination) = dialog.select_folder_future(Some(&window)).await {
                if let Some(state) = weak.upgrade() {
                    state.begin_operation(items, destination, cut, false);
                }
            }
        });
    }

    fn confirm_file_drop(
        self: &Rc<Self>,
        items: Vec<String>,
        destination: gio::File,
        destination_name: String,
        cut: bool,
    ) {
        let count = items.len();
        let item_label = if count == 1 { "item" } else { "items" };
        let action = if cut { "Move" } else { "Copy" };
        let destination_name = if destination_name.is_empty() {
            "folder".to_string()
        } else {
            destination_name
        };
        let heading = format!("{action} {count} {item_label} into “{destination_name}”?");
        let body = if cut {
            "The selected items will be moved into this folder. This can be undone with Ctrl+Z."
        } else {
            "The selected items will be copied into this folder. This can be undone with Ctrl+Z."
        };
        let dialog = adw::MessageDialog::new(Some(&self.window), Some(&heading), Some(body));
        dialog.set_modal(true);
        let response: &'static str = if cut { "move" } else { "copy" };
        let button_label = if cut { "Move Here" } else { "Copy Here" };
        dialog.add_response("cancel", "Cancel");
        dialog.add_response(response, button_label);
        dialog.set_response_appearance(response, adw::ResponseAppearance::Suggested);
        dialog.set_close_response("cancel");
        dialog.set_default_response(Some("cancel"));
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |dialog: &adw::MessageDialog, selected: &str| {
            if selected == response {
                if let Some(state) = weak.upgrade() {
                    state.begin_operation(items.clone(), destination.clone(), cut, false);
                }
            }
            dialog.close();
        });
        dialog.present();
    }

    fn extract_selected(self: &Rc<Self>) {
        let entries = self.selected_file_entries();
        if entries.len() != 1 {
            self.status.set_text("Select one archive to extract");
            return;
        }
        let Some(archive) = entries[0].file.path() else {
            self.status
                .set_text("Extract Here is available for local archives only");
            return;
        };
        let Some(kind) = archive_kind_for_path(&archive) else {
            self.status.set_text("This is not a supported archive");
            return;
        };
        let archive_name = archive
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "archive".to_string());

        let dialog = adw::MessageDialog::new(
            Some(&self.window),
            Some("Extracting"),
            Some(&format!("Extracting {archive_name}…")),
        );
        dialog.set_modal(true);
        let spinner = gtk::Spinner::new();
        spinner.start();
        dialog.set_extra_child(Some(&spinner));
        dialog.add_response("close", "Close");
        dialog.set_response_enabled("close", false);
        dialog.set_close_response("close");
        dialog.present();

        let (sender, receiver) = mpsc::channel();
        let archive_for_thread = archive.clone();
        std::thread::spawn(move || {
            let roots = archive_top_level_entries(&archive_for_thread, kind);
            let result = extraction_command(&archive_for_thread, kind).output();
            let _ = sender.send((result, roots));
        });

        let weak = Rc::downgrade(self);
        let dialog_for_timer = dialog.clone();
        let spinner_for_timer = spinner.clone();
        let archive_name_for_timer = archive_name.clone();
        let archive_for_timer = archive.clone();
        glib::timeout_add_local(
            std::time::Duration::from_millis(100),
            move || match receiver.try_recv() {
                Ok((Ok(output), roots)) => {
                    spinner_for_timer.stop();
                    dialog_for_timer.set_response_enabled("close", true);
                    if output.status.success() {
                        dialog_for_timer.set_heading(Some("Extraction Complete"));
                        dialog_for_timer.set_body(&format!("Extracted {archive_name_for_timer}"));
                        if let Some(state) = weak.upgrade() {
                            state
                                .status
                                .set_text(&format!("Extracted {archive_name_for_timer}"));
                            if let Some(selected) = extraction_selection(&archive_for_timer, &roots)
                            {
                                state.pending_selection.replace(Some(selected));
                            }
                            state.reload_current();
                        }
                    } else {
                        let error = String::from_utf8_lossy(&output.stderr);
                        dialog_for_timer.set_heading(Some("Extraction Failed"));
                        dialog_for_timer.set_body(&format!(
                            "Could not extract archive: {}",
                            error.trim().lines().next().unwrap_or("extraction failed")
                        ));
                    }
                    ControlFlow::Break
                }
                Ok((Err(error), _)) => {
                    spinner_for_timer.stop();
                    dialog_for_timer.set_response_enabled("close", true);
                    dialog_for_timer.set_heading(Some("Extraction Failed"));
                    dialog_for_timer.set_body(&format!("Could not start extraction: {error}"));
                    ControlFlow::Break
                }
                Err(mpsc::TryRecvError::Empty) => ControlFlow::Continue,
                Err(mpsc::TryRecvError::Disconnected) => {
                    spinner_for_timer.stop();
                    dialog_for_timer.set_response_enabled("close", true);
                    dialog_for_timer.set_heading(Some("Extraction Failed"));
                    dialog_for_timer.set_body("Extraction process ended unexpectedly");
                    ControlFlow::Break
                }
            },
        );
    }

    fn compress_selected(self: &Rc<Self>) {
        let entries = self.selected_file_entries();
        if entries.is_empty() {
            self.status.set_text("Select items to compress");
            return;
        }
        let Some(folder_file) = self.current_file.borrow().clone() else {
            return;
        };
        let Some(folder) = folder_file.path() else {
            self.status
                .set_text("Compress is available for local items only");
            return;
        };
        let mut names = Vec::new();
        let mut first_stem: Option<String> = None;
        for entry in entries {
            let Some(path) = entry.file.path() else {
                self.status
                    .set_text("Compress is available for local items only");
                return;
            };
            let Some(name) = path.file_name() else {
                continue;
            };
            names.push(name.to_string_lossy().to_string());
            if first_stem.is_none() {
                first_stem = path
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().to_string());
            }
        }
        if names.is_empty() {
            self.status.set_text("Nothing to compress");
            return;
        }
        let default_base = if names.len() == 1 {
            first_stem.unwrap_or_else(|| "Archive".to_string())
        } else {
            "Archive".to_string()
        };

        let dialog = adw::MessageDialog::new(
            Some(&self.window),
            Some("Compress Files or Folder"),
            Some("Choose an archive name and compression method."),
        );
        let grid = gtk::Grid::new();
        grid.set_column_spacing(10);
        grid.set_row_spacing(8);
        let name_entry = gtk::Entry::new();
        name_entry.set_text(&default_base);
        name_entry.set_hexpand(true);
        let method =
            gtk::DropDown::from_strings(&["TAR (tar.xz)", "Zip", "Encrypted Zip (password)"]);
        method.set_selected(0);
        let password = gtk::Entry::new();
        password.set_visibility(false);
        password.set_placeholder_text(Some("Password"));
        password.set_sensitive(false);
        let confirm = gtk::Entry::new();
        confirm.set_visibility(false);
        confirm.set_placeholder_text(Some("Confirm password"));
        confirm.set_sensitive(false);
        let error = gtk::Label::new(None);
        error.add_css_class("error");
        error.set_xalign(0.0);
        error.set_visible(false);

        let add_label = |row: i32, text: &str| {
            let label = gtk::Label::new(Some(text));
            label.set_xalign(0.0);
            grid.attach(&label, 0, row, 1, 1);
        };
        add_label(0, "Archive Name");
        grid.attach(&name_entry, 1, 0, 1, 1);
        add_label(1, "Compression Method");
        method.set_hexpand(true);
        grid.attach(&method, 1, 1, 1, 1);
        add_label(2, "Encryption");
        add_label(3, "Password");
        grid.attach(&password, 1, 3, 1, 1);
        add_label(4, "Confirm Password");
        grid.attach(&confirm, 1, 4, 1, 1);
        grid.attach(&error, 0, 5, 2, 1);

        let password_for_method = password.clone();
        let confirm_for_method = confirm.clone();
        method.connect_selected_notify(move |dropdown| {
            let encrypted = dropdown.selected() == 2;
            password_for_method.set_sensitive(encrypted);
            confirm_for_method.set_sensitive(encrypted);
        });

        dialog.set_extra_child(Some(&grid));
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("compress", "Compress");
        dialog.set_default_response(Some("compress"));
        dialog.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        let folder_for_dialog = folder.clone();
        dialog.connect_response(None, move |dialog: &adw::MessageDialog, response| {
            if response == "compress" {
                if let Some(state) = weak.upgrade() {
                    let method = match method.selected() {
                        0 => CompressionMethod::TarXz,
                        2 => CompressionMethod::EncryptedZip,
                        _ => CompressionMethod::Zip,
                    };
                    let password_value = if matches!(method, CompressionMethod::EncryptedZip) {
                        let value = password.text().to_string();
                        if value.is_empty() {
                            error.set_text("Enter a password");
                            error.set_visible(true);
                            return;
                        }
                        if value != confirm.text().as_str() {
                            error.set_text("Passwords do not match");
                            error.set_visible(true);
                            return;
                        }
                        Some(value)
                    } else {
                        None
                    };
                    let extension = method.extension();
                    let base = archive_name_base(&name_entry.text(), extension);
                    let archive = unique_archive_path(&folder_for_dialog, &base, extension);
                    dialog.close();
                    state.start_compression(
                        &folder_for_dialog,
                        &names,
                        method,
                        password_value,
                        archive,
                    );
                    return;
                }
            }
            dialog.close();
        });
        dialog.present();
    }

    fn start_compression(
        self: &Rc<Self>,
        folder: &std::path::Path,
        names: &[String],
        method: CompressionMethod,
        password: Option<String>,
        archive: PathBuf,
    ) {
        let archive_name = archive
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "archive".to_string());

        let dialog = adw::MessageDialog::new(
            Some(&self.window),
            Some("Compressing"),
            Some(&format!("Creating {archive_name}…")),
        );
        dialog.set_modal(true);
        let spinner = gtk::Spinner::new();
        spinner.start();
        dialog.set_extra_child(Some(&spinner));
        dialog.add_response("close", "Close");
        dialog.set_response_enabled("close", false);
        dialog.set_close_response("close");
        dialog.present();

        let (sender, receiver) = mpsc::channel();
        let archive_for_thread = archive.clone();
        let folder_for_thread = folder.to_path_buf();
        let names_for_thread = names.to_vec();
        std::thread::spawn(move || {
            let result = match method {
                CompressionMethod::TarXz => std::process::Command::new("tar")
                    .arg("-cJf")
                    .arg(&archive_for_thread)
                    .arg("--")
                    .args(&names_for_thread)
                    .current_dir(&folder_for_thread)
                    .output(),
                CompressionMethod::Zip => std::process::Command::new("zip")
                    .arg("-r")
                    .arg(&archive_for_thread)
                    .arg("--")
                    .args(&names_for_thread)
                    .current_dir(&folder_for_thread)
                    .output(),
                CompressionMethod::EncryptedZip => {
                    let password = password.clone().unwrap_or_default();
                    std::process::Command::new("zip")
                        .arg("-r")
                        .arg("-P")
                        .arg(password)
                        .arg(&archive_for_thread)
                        .arg("--")
                        .args(&names_for_thread)
                        .current_dir(&folder_for_thread)
                        .output()
                }
            };
            let _ = sender.send(result);
        });

        let weak = Rc::downgrade(self);
        let dialog_for_timer = dialog.clone();
        let spinner_for_timer = spinner.clone();
        let archive_for_undo = archive.clone();
        let archive_name_for_timer = archive_name.clone();
        glib::timeout_add_local(
            std::time::Duration::from_millis(100),
            move || match receiver.try_recv() {
                Ok(Ok(output)) => {
                    spinner_for_timer.stop();
                    dialog_for_timer.set_response_enabled("close", true);
                    if output.status.success() {
                        dialog_for_timer.set_heading(Some("Compression Complete"));
                        dialog_for_timer.set_body(&format!("Created {archive_name_for_timer}"));
                        if let Some(state) = weak.upgrade() {
                            state.push_undo(UndoEntry::Compress {
                                path: archive_for_undo.clone(),
                            });
                            state
                                .status
                                .set_text(&format!("Created {archive_name_for_timer}"));
                            state.reload_current();
                        }
                    } else {
                        let _ = remove_path(&archive_for_undo);
                        let error = String::from_utf8_lossy(&output.stderr);
                        dialog_for_timer.set_heading(Some("Compression Failed"));
                        dialog_for_timer.set_body(&format!(
                            "Could not create archive: {}",
                            error.trim().lines().next().unwrap_or("compression failed")
                        ));
                    }
                    ControlFlow::Break
                }
                Ok(Err(error)) => {
                    spinner_for_timer.stop();
                    dialog_for_timer.set_response_enabled("close", true);
                    dialog_for_timer.set_heading(Some("Compression Failed"));
                    dialog_for_timer.set_body(&format!("Could not start compression: {error}"));
                    ControlFlow::Break
                }
                Err(mpsc::TryRecvError::Empty) => ControlFlow::Continue,
                Err(mpsc::TryRecvError::Disconnected) => {
                    spinner_for_timer.stop();
                    dialog_for_timer.set_response_enabled("close", true);
                    dialog_for_timer.set_heading(Some("Compression Failed"));
                    dialog_for_timer.set_body("Compression process ended unexpectedly");
                    ControlFlow::Break
                }
            },
        );
    }

    fn email_selected(&self) {
        let entries = self.selected_file_entries();
        if entries.is_empty() {
            self.status.set_text("Select files to email");
            return;
        }
        let mut command = std::process::Command::new("xdg-email");
        for entry in &entries {
            let Some(path) = entry.file.path() else {
                self.status
                    .set_text("Email is available for local files only");
                return;
            };
            command.arg("--attach").arg(path);
        }
        match command.spawn() {
            Ok(_) => self.status.set_text("Opening email composer…"),
            Err(error) => self
                .status
                .set_text(&format!("Could not open email composer: {error}")),
        }
    }

    fn show_selected_permissions(self: &Rc<Self>) {
        let selected = self.selected_file_entries();
        if selected.is_empty() {
            self.status.set_text("Select items to change permissions");
            return;
        }
        let Some(first_path) = selected[0].file.path() else {
            self.status
                .set_text("Permissions are available for local items only");
            return;
        };
        if selected.iter().any(|entry| entry.file.path().is_none()) {
            self.status
                .set_text("Permissions are available for local items only");
            return;
        }
        let Ok(metadata) = std::fs::symlink_metadata(&first_path) else {
            self.status.set_text("Could not read file metadata");
            return;
        };
        let is_dir = metadata.is_dir();
        let mode = metadata.permissions().mode();
        let choices = permission_choices(is_dir);
        let labels: Vec<&str> = choices.iter().map(|(label, _)| *label).collect();
        let owner_access = gtk::DropDown::from_strings(&labels);
        let group_access = gtk::DropDown::from_strings(&labels);
        let other_access = gtk::DropDown::from_strings(&labels);
        owner_access.set_selected(permission_index((mode >> 6) & 0o7, &choices));
        group_access.set_selected(permission_index((mode >> 3) & 0o7, &choices));
        other_access.set_selected(permission_index(mode & 0o7, &choices));

        let dialog = adw::MessageDialog::new(
            Some(&self.window),
            Some("Permissions"),
            Some("Set custom permissions for the selected items."),
        );
        let grid = gtk::Grid::new();
        grid.set_column_spacing(12);
        grid.set_row_spacing(6);
        let mut row = 0;
        property_row(&grid, row, "Owner", &user_name_for_uid(metadata.uid()));
        row += 1;
        let owner_label = gtk::Label::new(Some("Owner Access"));
        owner_label.set_xalign(0.0);
        grid.attach(&owner_label, 0, row, 1, 1);
        owner_access.set_hexpand(true);
        grid.attach(&owner_access, 1, row, 1, 1);
        row += 1;
        property_row(&grid, row, "Group", &group_name_for_gid(metadata.gid()));
        row += 1;
        let group_label = gtk::Label::new(Some("Group Access"));
        group_label.set_xalign(0.0);
        grid.attach(&group_label, 0, row, 1, 1);
        group_access.set_hexpand(true);
        grid.attach(&group_access, 1, row, 1, 1);
        row += 1;
        let other_label = gtk::Label::new(Some("Other Users Access"));
        other_label.set_xalign(0.0);
        grid.attach(&other_label, 0, row, 1, 1);
        other_access.set_hexpand(true);
        grid.attach(&other_access, 1, row, 1, 1);
        row += 1;
        if let Some(context) = security_context(&selected[0].file) {
            property_row(&grid, row, "Security Context", &context);
            row += 1;
        }
        let recursive = gtk::CheckButton::with_label("Change permissions for enclosed files");
        recursive.set_sensitive(is_dir);
        grid.attach(&recursive, 0, row, 2, 1);
        row += 1;
        let error = gtk::Label::new(None);
        error.add_css_class("error");
        error.set_xalign(0.0);
        error.set_visible(false);
        grid.attach(&error, 0, row, 2, 1);
        dialog.set_extra_child(Some(&grid));
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("apply", "Apply");
        dialog.set_default_response(Some("apply"));
        dialog.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        let paths: Vec<PathBuf> = selected
            .iter()
            .filter_map(|entry| entry.file.path())
            .collect();
        dialog.connect_response(None, move |dialog: &adw::MessageDialog, response| {
            if response == "apply" {
                if let Some(state) = weak.upgrade() {
                    let owner_bits = choices[owner_access.selected() as usize].1;
                    let group_bits = choices[group_access.selected() as usize].1;
                    let other_bits = choices[other_access.selected() as usize].1;
                    let bits = (owner_bits << 6) | (group_bits << 3) | other_bits;
                    let recursive = recursive.is_active();
                    let mut errors = Vec::new();
                    for path in &paths {
                        if let Err(error) = apply_permissions(path, bits, recursive) {
                            errors.push(error);
                        }
                    }
                    if errors.is_empty() {
                        state.status.set_text("Permissions updated");
                        dialog.close();
                    } else {
                        error.set_text(&errors[0]);
                        error.set_visible(true);
                    }
                }
            } else {
                dialog.close();
            }
        });
        dialog.present();
    }

    fn show_selected_properties(self: &Rc<Self>) {
        let selected = self.selected_file_entries();
        if selected.is_empty() {
            self.status.set_text("Select items to inspect");
            return;
        }
        let location = self
            .current_file
            .borrow()
            .as_ref()
            .map(|file| {
                file.path()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| file.uri().to_string())
            })
            .unwrap_or_default();
        let dialog = adw::MessageDialog::new(Some(&self.window), Some("Properties"), None);
        let grid = gtk::Grid::new();
        grid.set_column_spacing(12);
        grid.set_row_spacing(6);
        let mut row = 0;
        if selected.len() == 1 {
            let entry = &selected[0];
            property_row(&grid, row, "Name", &entry.name);
            row += 1;
            property_row(&grid, row, "Location", &location);
            row += 1;
            property_row(&grid, row, "Details", &entry.detail);
            row += 1;
            if let Some(path) = entry.file.path() {
                if let Ok(metadata) = std::fs::metadata(&path) {
                    let mode = metadata.permissions().mode() & 0o777;
                    property_row(&grid, row, "Permissions", &format!("{mode:o}"));
                    row += 1;
                }
            }
            property_row(&grid, row, "URI", &entry.file.uri());
        } else {
            property_row(&grid, row, "Items", &selected.len().to_string());
            row += 1;
            property_row(&grid, row, "Location", &location);
            row += 1;
            let names = selected
                .iter()
                .take(8)
                .map(|entry| entry.name.clone())
                .collect::<Vec<_>>()
                .join("\n");
            property_row(&grid, row, "Selection", &names);
        }
        dialog.set_extra_child(Some(&grid));
        dialog.add_response("close", "Close");
        dialog.set_close_response("close");
        dialog.present();
    }

    fn paste_clipboard(self: &Rc<Self>) {
        let Some(destination) = self.current_file.borrow().clone() else {
            self.status.set_text("No destination folder");
            return;
        };
        let Some(display) = gtk::gdk::Display::default() else {
            self.paste_internal_clipboard(destination);
            return;
        };
        let clipboard = display.clipboard();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let external = read_clipboard_file_payload(&clipboard).await;
            let Some(state) = weak.upgrade() else {
                return;
            };
            if let Some(clipboard) = external {
                state.begin_operation(clipboard.items, destination, clipboard.cut, clipboard.cut);
                return;
            }
            state.paste_internal_clipboard(destination);
        });
    }

    fn paste_internal_clipboard(self: &Rc<Self>, destination: gio::File) {
        let Some(clipboard) = self.file_clipboard.borrow().clone() else {
            self.status.set_text("Nothing to paste");
            return;
        };
        self.begin_operation(clipboard.items, destination, clipboard.cut, clipboard.cut);
    }

    fn begin_operation(
        self: &Rc<Self>,
        items: Vec<String>,
        destination: gio::File,
        cut: bool,
        consume_clipboard: bool,
    ) {
        if items.is_empty() {
            self.status.set_text("No items selected");
            return;
        }
        let all_local = destination.path().is_some()
            && items
                .iter()
                .all(|uri| gio::File::for_uri(uri).path().is_some());
        if all_local {
            let sources: Vec<PathBuf> = items
                .iter()
                .filter_map(|uri| gio::File::for_uri(uri).path())
                .collect();
            let request = OperationRequest {
                sources,
                destination: destination.path().unwrap_or_default(),
                cut,
                consume_clipboard,
                policy: ConflictPolicy::KeepBoth,
            };
            let has_conflicts = operation_has_conflicts(&request);
            let job = OperationJob::Local(request);
            if has_conflicts {
                self.ask_conflict_policy(job);
            } else {
                self.enqueue_operation(job);
            }
        } else {
            let request = RemoteOperationRequest {
                sources: items,
                destination: destination.uri().to_string(),
                cut,
                consume_clipboard,
                policy: ConflictPolicy::KeepBoth,
            };
            if remote_operation_has_conflicts(&request) {
                self.ask_conflict_policy(OperationJob::Remote(request));
            } else {
                self.enqueue_operation(OperationJob::Remote(request));
            }
        }
    }

    fn ask_conflict_policy(self: &Rc<Self>, job: OperationJob) {
        let dialog = adw::MessageDialog::new(
            Some(&self.window),
            Some("File Already Exists"),
            Some("Some items already exist in the destination folder."),
        );
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("skip", "Skip Existing");
        dialog.add_response("keep-both", "Keep Both");
        dialog.add_response("replace", "Replace");
        dialog.set_response_appearance("replace", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("keep-both"));
        dialog.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |dialog: &adw::MessageDialog, response| {
            if let Some(state) = weak.upgrade() {
                let policy = match response {
                    "skip" => Some(ConflictPolicy::Skip),
                    "keep-both" => Some(ConflictPolicy::KeepBoth),
                    "replace" => Some(ConflictPolicy::Replace),
                    _ => None,
                };
                if let Some(policy) = policy {
                    let mut job = job.clone();
                    match &mut job {
                        OperationJob::Local(request) => request.policy = policy,
                        OperationJob::Remote(request) => request.policy = policy,
                    }
                    state.enqueue_operation(job);
                }
            }
            dialog.close();
        });
        dialog.present();
    }

    fn enqueue_operation(self: &Rc<Self>, job: OperationJob) {
        let consume_clipboard = match &job {
            OperationJob::Local(request) => request.consume_clipboard,
            OperationJob::Remote(request) => request.consume_clipboard,
        };
        if consume_clipboard {
            *self.file_clipboard.borrow_mut() = None;
            self.clear_system_file_clipboard();
        }
        if self.operation_active.get() {
            self.operation_queue.borrow_mut().push_back(job);
            self.status.set_text("File operation queued");
            return;
        }
        self.start_operation(job);
    }

    fn hide_operation_window(&self) {
        self.operation_window.set_visible(false);
    }

    fn start_operation(self: &Rc<Self>, job: OperationJob) {
        self.operation_active.set(true);
        let cancel = Arc::new(AtomicBool::new(false));
        let gio_cancel = gio::Cancellable::new();
        *self.operation_cancel.borrow_mut() = Some(cancel.clone());
        *self.operation_gio_cancel.borrow_mut() = Some(gio_cancel.clone());
        let (sender, receiver) = mpsc::channel();
        *self.operation_rx.borrow_mut() = Some(receiver);
        let (cut, destination) = match &job {
            OperationJob::Local(request) => {
                (request.cut, gio::File::for_path(&request.destination))
            }
            OperationJob::Remote(request) => {
                (request.cut, gio::File::for_uri(&request.destination))
            }
        };
        self.operation_cut.set(cut);
        self.operation_destination.replace(Some(destination));
        let action = if cut { "Move" } else { "Copy" };
        self.operation_heading
            .set_text(&format!("{action}ing files"));
        self.operation_detail.set_text("Preparing file operation…");
        self.operation_progress.set_fraction(0.0);
        self.operation_cancel_button.set_visible(true);
        self.operation_cancel_button.set_sensitive(true);
        self.operation_done_button.set_visible(false);
        self.operation_open_button.set_visible(false);
        self.operation_window.present();
        std::thread::spawn(move || run_job(job, cancel, gio_cancel, sender));
    }

    fn request_operation_cancel(&self) {
        if let Some(cancel) = self.operation_cancel.borrow().as_ref() {
            cancel.store(true, Ordering::Relaxed);
        }
        if let Some(cancel) = self.operation_gio_cancel.borrow().as_ref() {
            cancel.cancel();
        }
        self.operation_cancel_button.set_sensitive(false);
        self.operation_detail.set_text("Cancelling…");
    }

    fn handle_operation_event(self: &Rc<Self>, event: OperationEvent) {
        match event {
            OperationEvent::Progress {
                completed,
                total,
                current,
            } => {
                if total > 0 {
                    self.operation_progress
                        .set_fraction(completed as f64 / total as f64);
                }
                self.operation_detail
                    .set_text(&format!("{current} — {completed}/{total}"));
            }
            OperationEvent::Finished {
                copied,
                moved,
                skipped,
                errors,
                cancelled,
                undo,
            } => {
                self.operation_rx.borrow_mut().take();
                self.operation_cancel.borrow_mut().take();
                self.operation_gio_cancel.borrow_mut().take();
                self.operation_active.set(false);
                let mut parts = Vec::new();
                if copied > 0 {
                    parts.push(format!("copied {copied}"));
                }
                if moved > 0 {
                    parts.push(format!("moved {moved}"));
                }
                if skipped > 0 {
                    parts.push(format!("skipped {skipped}"));
                }
                if cancelled {
                    parts.push("cancelled".to_string());
                }
                if !errors.is_empty() {
                    parts.push(format!("{} failed: {}", errors.len(), errors[0]));
                }
                if parts.is_empty() {
                    parts.push("operation complete".to_string());
                }
                if let Some(undo) = undo {
                    self.push_undo(undo);
                }
                let summary = parts.join(" · ");
                self.status.set_text(&summary);
                let next = self.operation_queue.borrow_mut().pop_front();
                if let Some(next) = next {
                    self.start_operation(next);
                } else {
                    let action = if self.operation_cut.get() {
                        "Move"
                    } else {
                        "Copy"
                    };
                    let heading = if cancelled {
                        format!("{action} cancelled")
                    } else if errors.is_empty() {
                        format!("{action} complete")
                    } else {
                        format!("{action} finished with errors")
                    };
                    self.operation_heading.set_text(&heading);
                    self.operation_detail.set_text(&summary);
                    if !cancelled && errors.is_empty() {
                        self.operation_progress.set_fraction(1.0);
                    }
                    self.operation_cancel_button.set_visible(false);
                    self.operation_done_button.set_visible(true);
                    self.operation_open_button
                        .set_visible(self.operation_destination.borrow().is_some());
                    self.operation_window.present();
                }
                self.reload_current();
            }
        }
    }

    fn trash_selected(self: &Rc<Self>) {
        let selected = self.selected_file_entries();
        if selected.is_empty() {
            self.status.set_text("Select items to move to Trash");
            return;
        }
        let mut moved = 0usize;
        let mut errors = Vec::new();
        let mut removed_uris = Vec::new();
        let mut trashed_paths = Vec::new();
        for entry in selected {
            let uri = entry.file.uri().to_string();
            match entry.file.trash(gio::Cancellable::NONE) {
                Ok(()) => {
                    moved += 1;
                    removed_uris.push(uri);
                    if let Some(path) = entry.file.path() {
                        trashed_paths.push(path);
                    }
                }
                Err(error) => errors.push(format!("{}: {error}", entry.name)),
            }
        }
        if !trashed_paths.is_empty() {
            self.push_undo(UndoEntry::Trash {
                paths: trashed_paths,
            });
        }
        if errors.is_empty() {
            self.status.set_text(&format!(
                "Moved {moved} item{} to Trash",
                if moved == 1 { "" } else { "s" }
            ));
        } else {
            self.status.set_text(&format!(
                "Moved {moved} to Trash; {} failed: {}",
                errors.len(),
                errors[0]
            ));
        }
        self.remove_store_uris(&removed_uris);
    }

    fn delete_selected_permanently(self: &Rc<Self>) {
        let paths = self.selected_local_paths();
        if paths.is_empty() {
            self.status
                .set_text("Select local items to delete permanently");
            return;
        }
        let dialog = adw::MessageDialog::new(
            Some(&self.window),
            Some("Delete Permanently"),
            Some(&format!(
                "Permanently delete {} item{}? This cannot be undone.",
                paths.len(),
                if paths.len() == 1 { "" } else { "s" }
            )),
        );
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("delete", "Delete Permanently");
        dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        dialog.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |dialog: &adw::MessageDialog, response| {
            if response == "delete" {
                if let Some(state) = weak.upgrade() {
                    let mut deleted = 0usize;
                    let mut errors = Vec::new();
                    let mut deleted_uris = Vec::new();
                    for path in &paths {
                        match remove_path(path) {
                            Ok(()) => {
                                deleted += 1;
                                deleted_uris.push(gio::File::for_path(path).uri().to_string());
                            }
                            Err(error) => errors.push(format!("{}: {error}", path.display())),
                        }
                    }
                    if errors.is_empty() {
                        state.status.set_text(&format!(
                            "Deleted {deleted} item{}",
                            if deleted == 1 { "" } else { "s" }
                        ));
                    } else {
                        state.status.set_text(&format!(
                            "Deleted {deleted}; {} failed: {}",
                            errors.len(),
                            errors[0]
                        ));
                    }
                    state.remove_store_uris(&deleted_uris);
                }
            }
            dialog.close();
        });
        dialog.present();
    }

    fn copy_selected_paths(&self) {
        let selected = self.selected_file_entries();
        if selected.is_empty() {
            self.status.set_text("Select items to copy");
            return;
        }
        let text = selected
            .iter()
            .map(|entry| {
                entry
                    .file
                    .path()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| entry.file.uri().to_string())
            })
            .collect::<Vec<_>>()
            .join("\n");
        if let Some(display) = gtk::gdk::Display::default() {
            display.clipboard().set_text(&text);
            self.status.set_text(&format!(
                "Copied {} path{}",
                selected.len(),
                if selected.len() == 1 { "" } else { "s" }
            ));
        }
    }

    fn open_entry(self: &Rc<Self>, entry: FileEntry) {
        if entry.is_dir {
            self.navigate_to(entry.file, true);
            return;
        }
        self.open_file(entry.file, &entry.name);
    }

    fn open_file(&self, file: gio::File, name: &str) {
        if let Err(error) = gio::AppInfo::launch_default_for_uri(
            file.uri().as_str(),
            None::<&gio::AppLaunchContext>,
        ) {
            self.status
                .set_text(&format!("Could not open {name}: {error}"));
        }
    }

    fn open_in_sagitta(&self, hit: &SearchHit) {
        let Some(executable) = find_sagitta() else {
            self.status
                .set_text("Sagitta was not found. Install or update Sagitta to jump to matches.");
            return;
        };
        let mut command = std::process::Command::new(executable);
        command.env("DESKTOPINTEGRATION", "1");
        if let Some(line) = hit.line {
            command.arg("--line").arg(line.to_string());
        }
        if let Some(query) = self.search_query.borrow().as_ref() {
            command.arg("--search").arg(query);
            if let Some(options) = self.search_options.borrow().as_ref() {
                if options.case_sensitive {
                    command.arg("--case-sensitive");
                }
                if options.regex {
                    command.arg("--regex");
                }
            }
        }
        command.arg(&hit.path);
        if let Err(error) = command.spawn() {
            self.status
                .set_text(&format!("Could not launch Sagitta: {error}"));
        }
    }

    fn open_pdf_at_match(&self, hit: &SearchHit) {
        if hit.page.is_none() {
            self.status.set_text("No page match for this PDF");
            return;
        }
        self.open_pdf_path(&hit.path, hit.page, &hit.name);
    }

    fn open_pdf_path(&self, path: &std::path::Path, page: Option<usize>, name: &str) {
        if let Some(page) = page {
            let page_label = page.to_string();
            if let Some(papers) = find_in_path("papers") {
                if std::process::Command::new(papers)
                    .arg("--page-label")
                    .arg(&page_label)
                    .arg(path)
                    .spawn()
                    .is_ok()
                {
                    return;
                }
            }
            if let Some(flatpak) = find_in_path("flatpak") {
                let installed = std::process::Command::new(&flatpak)
                    .args(["info", "org.gnome.Papers"])
                    .status()
                    .map(|status| status.success())
                    .unwrap_or(false);
                if installed
                    && std::process::Command::new(&flatpak)
                        .arg("run")
                        .arg("org.gnome.Papers")
                        .arg("--page-label")
                        .arg(&page_label)
                        .arg(path)
                        .spawn()
                        .is_ok()
                {
                    return;
                }
            }
        }
        self.open_file(gio::File::for_path(path), name);
        self.status
            .set_text("Opened PDF; a page-targeting viewer was not available");
    }

    fn open_office_at_match(self: &Rc<Self>, hit: &SearchHit) {
        let Some(query) = self.search_query.borrow().clone() else {
            self.status
                .set_text("No active search query for this match");
            return;
        };
        let Some(options) = self.search_options.borrow().clone() else {
            self.status
                .set_text("No active search options for this match");
            return;
        };
        let source_path = hit.path.clone();
        self.status
            .set_text("Converting office document for match navigation…");
        let weak_window = glib::SendWeakRef::from(self.window.downgrade());
        std::thread::spawn(move || {
            let result = convert_office_to_pdf(&source_path).and_then(|pdf| {
                search::find_page_in_pdf(&pdf, &query, &options).map(|page| (pdf, page))
            });
            glib::MainContext::default().invoke(move || {
                if let Some(window) = weak_window.upgrade() {
                    if let Some(state) = state_for_window(&window) {
                        state.finish_office_jump(result);
                    }
                }
            });
        });
    }

    fn finish_office_jump(&self, result: Result<(PathBuf, usize), String>) {
        match result {
            Ok((pdf, page)) => {
                self.open_pdf_path(&pdf, Some(page), "Converted office document");
            }
            Err(error) => {
                self.status
                    .set_text(&format!("Could not convert office document: {error}"));
            }
        }
    }
}

fn add_state_action<F>(
    window: &adw::ApplicationWindow,
    name: &str,
    state: &Rc<AppState>,
    handler: F,
) where
    F: Fn(&Rc<AppState>) + 'static,
{
    let weak = Rc::downgrade(state);
    let action = gio::SimpleAction::new(name, None);
    action.connect_activate(move |_, _| {
        if let Some(state) = weak.upgrade() {
            handler(&state);
        }
    });
    window.add_action(&action);
}

fn current_uid() -> Option<u32> {
    let output = std::process::Command::new("id").arg("-u").output().ok()?;
    String::from_utf8(output.stdout).ok()?.trim().parse().ok()
}

fn user_name_for_uid(uid: u32) -> String {
    if current_uid() == Some(uid) {
        return format!("{} (you)", glib::user_name().to_string_lossy());
    }
    if let Ok(output) = std::process::Command::new("getent")
        .arg("passwd")
        .arg(uid.to_string())
        .output()
    {
        if let Ok(text) = String::from_utf8(output.stdout) {
            if let Some(name) = text.split(':').next().filter(|name| !name.is_empty()) {
                return name.to_string();
            }
        }
    }
    uid.to_string()
}

fn group_name_for_gid(gid: u32) -> String {
    if let Ok(output) = std::process::Command::new("getent")
        .arg("group")
        .arg(gid.to_string())
        .output()
    {
        if let Ok(text) = String::from_utf8(output.stdout) {
            if let Some(name) = text.split(':').next().filter(|name| !name.is_empty()) {
                return name.to_string();
            }
        }
    }
    gid.to_string()
}

fn permission_choices(is_dir: bool) -> Vec<(&'static str, u32)> {
    if is_dir {
        vec![
            ("No access", 0o0),
            ("List files only", 0o4),
            ("Access files", 0o5),
            ("Create and delete files", 0o7),
        ]
    } else {
        vec![
            ("No access", 0o0),
            ("Read only", 0o4),
            ("Read and write", 0o6),
            ("Read and execute", 0o5),
            ("Read, write, and execute", 0o7),
        ]
    }
}

fn permission_index(bits: u32, choices: &[(&str, u32)]) -> u32 {
    choices
        .iter()
        .position(|(_, value)| *value == bits)
        .unwrap_or(0) as u32
}

fn apply_permissions(path: &std::path::Path, bits: u32, recursive: bool) -> Result<(), String> {
    let metadata =
        std::fs::symlink_metadata(path).map_err(|error| format!("{}: {error}", path.display()))?;
    if metadata.file_type().is_symlink() {
        return Ok(());
    }
    let new_mode = (metadata.permissions().mode() & !0o777) | (bits & 0o777);
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(new_mode))
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if recursive && metadata.is_dir() {
        for entry in
            std::fs::read_dir(path).map_err(|error| format!("{}: {error}", path.display()))?
        {
            let entry = entry.map_err(|error| format!("{}: {error}", path.display()))?;
            apply_permissions(&entry.path(), bits, true)?;
        }
    }
    Ok(())
}

fn security_context(file: &gio::File) -> Option<String> {
    let info = file
        .query_info(
            "selinux::context",
            gio::FileQueryInfoFlags::NONE,
            None::<&gio::Cancellable>,
        )
        .ok()?;
    info.attribute_string("selinux::context")
        .map(|context| context.to_string())
}

fn property_row(grid: &gtk::Grid, row: i32, key: &str, value: &str) {
    let key_label = gtk::Label::new(Some(key));
    key_label.set_xalign(0.0);
    key_label.add_css_class("dim-label");
    let value_label = gtk::Label::new(Some(value));
    value_label.set_xalign(0.0);
    value_label.set_selectable(true);
    value_label.set_wrap(true);
    value_label.set_max_width_chars(60);
    grid.attach(&key_label, 0, row, 1, 1);
    grid.attach(&value_label, 1, row, 1, 1);
}

fn archive_name_base(input: &str, extension: &str) -> String {
    let mut name = input.trim();
    if let Some(stripped) = name.strip_suffix(extension) {
        name = stripped;
    }
    for suffix in [".tar.xz", ".zip"] {
        if let Some(stripped) = name.strip_suffix(suffix) {
            name = stripped;
            break;
        }
    }
    let name = name.trim();
    if name.is_empty() {
        "Archive".to_string()
    } else {
        name.to_string()
    }
}

fn archive_kind_for_path(path: &Path) -> Option<ArchiveKind> {
    let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
    if name.ends_with(".zip") {
        return Some(ArchiveKind::Zip);
    }
    for suffix in [
        ".tar.xz", ".txz", ".tar.gz", ".tgz", ".tar.bz2", ".tbz2", ".tar.zst", ".tzst", ".tar",
    ] {
        if name.ends_with(suffix) {
            return Some(ArchiveKind::Tar);
        }
    }
    None
}

fn extraction_command(archive: &Path, kind: ArchiveKind) -> std::process::Command {
    let destination = archive.parent().unwrap_or_else(|| Path::new("."));
    match kind {
        ArchiveKind::Tar => {
            let mut command = std::process::Command::new("tar");
            command.arg("-xf").arg(archive).arg("-C").arg(destination);
            command
        }
        ArchiveKind::Zip => {
            let mut command = std::process::Command::new("unzip");
            command.arg("-o").arg(archive).arg("-d").arg(destination);
            command
        }
    }
}

fn archive_listing_command(archive: &Path, kind: ArchiveKind) -> std::process::Command {
    match kind {
        ArchiveKind::Tar => {
            let mut command = std::process::Command::new("tar");
            command.arg("-tf").arg(archive);
            command
        }
        ArchiveKind::Zip => {
            let mut command = std::process::Command::new("unzip");
            command.arg("-Z1").arg(archive);
            command
        }
    }
}

fn parse_archive_top_level_names(listing: &str) -> Vec<String> {
    let mut names = Vec::new();
    for line in listing.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let line = line.strip_prefix("./").unwrap_or(line);
        let line = line.trim_start_matches('/');
        let Some(first) = line.split('/').next() else {
            continue;
        };
        if first.is_empty() || first == "." || first == ".." {
            continue;
        }
        if !names.iter().any(|name| name == first) {
            names.push(first.to_string());
        }
    }
    names
}

fn archive_top_level_entries(archive: &Path, kind: ArchiveKind) -> Vec<String> {
    let Ok(output) = archive_listing_command(archive, kind).output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    parse_archive_top_level_names(&String::from_utf8_lossy(&output.stdout))
}

fn extraction_selection(archive: &Path, top_level_entries: &[String]) -> Option<PathBuf> {
    let parent = archive.parent()?;
    let folders: Vec<PathBuf> = top_level_entries
        .iter()
        .map(|name| parent.join(name))
        .filter(|path| path.is_dir())
        .collect();
    if folders.len() == 1 {
        return folders.into_iter().next();
    }
    if folders.is_empty() {
        let extracted: Vec<PathBuf> = top_level_entries
            .iter()
            .map(|name| parent.join(name))
            .filter(|path| path.exists())
            .collect();
        if extracted.len() == 1 {
            return extracted.into_iter().next();
        }
    }
    None
}

fn template_files() -> Vec<PathBuf> {
    let Some(directory) = glib::user_special_dir(glib::UserDirectory::Templates) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut templates: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .file_name()
                    .map(|name| !name.to_string_lossy().starts_with('.'))
                    .unwrap_or(false)
        })
        .collect();
    templates.sort_by_key(|path| {
        path.file_name()
            .map(|name| name.to_string_lossy().to_lowercase())
            .unwrap_or_default()
    });
    templates
}

fn template_document_file_name(name: &str, template: &std::path::Path) -> String {
    let mut file_name = name.to_string();
    if std::path::Path::new(name).extension().is_none() {
        if let Some(extension) = template.extension() {
            file_name.push('.');
            file_name.push_str(&extension.to_string_lossy());
        }
    }
    file_name
}

fn copy_template_document(
    template: &std::path::Path,
    destination: &std::path::Path,
) -> Result<(), String> {
    std::fs::copy(template, destination)
        .map_err(|error| format!("Could not copy template: {error}"))?;
    if let Ok(metadata) = std::fs::metadata(template) {
        let _ = std::fs::set_permissions(destination, metadata.permissions());
    }
    Ok(())
}

fn document_file_name(name: &str, format: NewDocumentFormat) -> String {
    let Some(extension) = format.extension() else {
        return name.to_string();
    };
    if std::path::Path::new(name).extension().is_some() {
        name.to_string()
    } else {
        format!("{name}{extension}")
    }
}

fn unique_named_destination(folder: &std::path::Path, name: &str) -> PathBuf {
    let candidate = folder.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let path = std::path::Path::new(name);
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .unwrap_or_else(|| "Document".to_string());
    let extension = path
        .extension()
        .map(|extension| format!(".{}", extension.to_string_lossy()))
        .unwrap_or_default();
    for index in 1.. {
        let candidate = folder.join(format!("{stem} ({index}){extension}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!()
}

fn create_document_file(path: &std::path::Path, format: NewDocumentFormat) -> Result<(), String> {
    match format {
        NewDocumentFormat::None | NewDocumentFormat::Text | NewDocumentFormat::Markdown => {
            std::fs::File::create(path)
                .map(|_| ())
                .map_err(|error| format!("Could not create document: {error}"))
        }
        NewDocumentFormat::Shell => {
            std::fs::File::create(path)
                .map_err(|error| format!("Could not create document: {error}"))?;
            let metadata = std::fs::metadata(path)
                .map_err(|error| format!("Could not read document permissions: {error}"))?;
            let mut permissions = metadata.permissions();
            permissions.set_mode(permissions.mode() | 0o111);
            std::fs::set_permissions(path, permissions)
                .map_err(|error| format!("Could not make script executable: {error}"))
        }
        NewDocumentFormat::Odt | NewDocumentFormat::Ods | NewDocumentFormat::Odp => {
            create_open_document(path, format)
        }
    }
}

fn create_open_document(path: &std::path::Path, format: NewDocumentFormat) -> Result<(), String> {
    let (mimetype, body) = match format {
        NewDocumentFormat::Odt => (
            "application/vnd.oasis.opendocument.text",
            r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" office:version="1.3">
  <office:body><office:text></office:text></office:body>
</office:document-content>
"#,
        ),
        NewDocumentFormat::Ods => (
            "application/vnd.oasis.opendocument.spreadsheet",
            r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" office:version="1.3">
  <office:body><office:spreadsheet><table:table table:name="Sheet1"><table:table-row><table:table-cell/></table:table-row></table:table></office:spreadsheet></office:body>
</office:document-content>
"#,
        ),
        NewDocumentFormat::Odp => (
            "application/vnd.oasis.opendocument.presentation",
            r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0" office:version="1.3">
  <office:body><office:presentation><draw:page draw:name="page1"/></office:presentation></office:body>
</office:document-content>
"#,
        ),
        _ => return Err("Unsupported OpenDocument format".to_string()),
    };
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let directory =
        std::env::temp_dir().join(format!("vela-document-{}-{timestamp}", std::process::id()));
    std::fs::create_dir_all(directory.join("META-INF"))
        .map_err(|error| format!("Could not create document workspace: {error}"))?;
    std::fs::write(directory.join("mimetype"), mimetype)
        .map_err(|error| format!("Could not write document mimetype: {error}"))?;
    std::fs::write(
        directory.join("META-INF/manifest.xml"),
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0" manifest:version="1.3">
  <manifest:file-entry manifest:full-path="/" manifest:media-type="{mimetype}"/>
  <manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"/>
  <manifest:file-entry manifest:full-path="styles.xml" manifest:media-type="text/xml"/>
</manifest:manifest>
"#
        ),
    )
    .map_err(|error| format!("Could not write document manifest: {error}"))?;
    std::fs::write(directory.join("content.xml"), body)
        .map_err(|error| format!("Could not write document content: {error}"))?;
    std::fs::write(
        directory.join("styles.xml"),
        r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-styles xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" office:version="1.3"/>
"#,
    )
    .map_err(|error| format!("Could not write document styles: {error}"))?;

    let first = std::process::Command::new("zip")
        .arg("-0")
        .arg("-q")
        .arg(path)
        .arg("mimetype")
        .current_dir(&directory)
        .status()
        .map_err(|error| format!("Could not run zip: {error}"))?;
    let rest = if first.success() {
        std::process::Command::new("zip")
            .arg("-q")
            .arg("-r")
            .arg(path)
            .arg("META-INF")
            .arg("content.xml")
            .arg("styles.xml")
            .current_dir(&directory)
            .status()
            .map_err(|error| format!("Could not run zip: {error}"))?
    } else {
        first
    };
    let _ = std::fs::remove_dir_all(&directory);
    if rest.success() {
        Ok(())
    } else {
        let _ = std::fs::remove_file(path);
        Err("zip could not create the OpenDocument file".to_string())
    }
}

fn unique_archive_path(directory: &std::path::Path, base: &str, extension: &str) -> PathBuf {
    let candidate = directory.join(format!("{base}{extension}"));
    if !candidate.exists() {
        return candidate;
    }
    for index in 1.. {
        let candidate = directory.join(format!("{base} ({index}){extension}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!()
}

fn context_menu_button<F>(
    label: &str,
    weak: Weak<AppState>,
    popover: &gtk::Popover,
    action: F,
) -> gtk::Button
where
    F: Fn(&Rc<AppState>) + 'static,
{
    let button = gtk::Button::new();
    button.add_css_class("flat");
    button.set_halign(gtk::Align::Fill);
    let text = gtk::Label::new(Some(label));
    text.set_xalign(0.0);
    text.set_hexpand(true);
    button.set_child(Some(&text));
    let popover = popover.clone();
    button.connect_clicked(move |_| {
        if let Some(state) = weak.upgrade() {
            action(&state);
        }
        popover.popdown();
    });
    button
}

fn picked_is_file_row(widget: &gtk::Widget) -> bool {
    let mut current = Some(widget.clone());
    while let Some(widget) = current {
        if widget.has_css_class("vela-file-row") {
            return true;
        }
        current = widget.parent();
    }
    false
}

fn attach_empty_space_context_menu<T>(view: &T)
where
    T: IsA<gtk::Widget> + Clone + 'static,
{
    let context_gesture = gtk::GestureClick::new();
    context_gesture.set_button(gtk::gdk::BUTTON_SECONDARY);
    let view_for_context = view.clone();
    context_gesture.connect_pressed(move |gesture, _, x, y| {
        let Some(picked) = view_for_context.pick(x, y, gtk::PickFlags::DEFAULT) else {
            return;
        };
        if picked_is_file_row(&picked) {
            // Let the row's own context gesture and the list view handle it.
            gesture.set_state(gtk::EventSequenceState::Denied);
            return;
        }
        let Some(state) = state_for_widget(&view_for_context) else {
            return;
        };
        state.show_empty_context_menu(view_for_context.upcast_ref::<gtk::Widget>(), x, y);
    });
    view.add_controller(context_gesture);

    let click_gesture = gtk::GestureClick::new();
    click_gesture.set_button(gtk::gdk::BUTTON_PRIMARY);
    let view_for_click = view.clone();
    click_gesture.connect_pressed(move |gesture, _, x, y| {
        let Some(picked) = view_for_click.pick(x, y, gtk::PickFlags::DEFAULT) else {
            return;
        };
        if picked_is_file_row(&picked) {
            // Row clicks must reach GtkListView's activation gesture; without
            // denying here this view-level gesture swallows double-clicks.
            gesture.set_state(gtk::EventSequenceState::Denied);
            return;
        }
        if let Some(state) = state_for_widget(&view_for_click) {
            state.file_selection.unselect_all();
        }
    });
    view.add_controller(click_gesture);
}

fn attach_file_context_menu(row: &gtk::Box, list_item: &gtk::ListItem) {
    let gesture = gtk::GestureClick::new();
    gesture.set_button(gtk::gdk::BUTTON_SECONDARY);
    let list_item = list_item.clone();
    let popover_parent = row.clone();
    gesture.connect_pressed(move |_, _, x, y| {
        let Some(state) = state_for_widget(&popover_parent) else {
            return;
        };
        let position = list_item.position();
        if !state.file_selection.is_selected(position) {
            state.file_selection.select_item(position, true);
        }
        state.show_file_context_menu(popover_parent.upcast_ref::<gtk::Widget>(), x, y);
    });
    row.add_controller(gesture);
}

fn file_drag_provider(uris: &[String]) -> Option<gtk::gdk::ContentProvider> {
    let file_provider = file_list_content_provider(uris)?;
    let uri_list = file_uri_list_payload(uris);
    let plain_paths = plain_paths_payload(uris);
    let plain_provider = gtk::gdk::ContentProvider::for_bytes(
        "text/plain",
        &glib::Bytes::from(plain_paths.as_bytes()),
    );
    let uri_provider = gtk::gdk::ContentProvider::for_bytes(
        "text/uri-list",
        &glib::Bytes::from(uri_list.as_bytes()),
    );
    Some(gtk::gdk::ContentProvider::new_union(&[
        plain_provider,
        uri_provider,
        file_provider,
    ]))
}

fn file_list_content_provider(uris: &[String]) -> Option<gtk::gdk::ContentProvider> {
    if uris.is_empty() {
        return None;
    }
    let files: Vec<gio::File> = uris.iter().map(|uri| gio::File::for_uri(uri)).collect();
    let file_list = gtk::gdk::FileList::from_array(&files);
    let file_value = glib::Value::from(file_list);
    Some(gtk::gdk::ContentProvider::for_value(&file_value))
}

fn attach_file_drag_source(row: &gtk::Box, list_item: &gtk::ListItem) {
    let drag_source = gtk::DragSource::new();
    drag_source.set_actions(gtk::gdk::DragAction::COPY | gtk::gdk::DragAction::MOVE);
    let list_item_for_drag = list_item.clone();
    let row_for_drag = row.clone();
    drag_source.connect_prepare(move |_, _, _| {
        let Some(state) = state_for_widget(&row_for_drag) else {
            return None;
        };
        let position = list_item_for_drag.position();
        if !state.file_selection.is_selected(position) {
            state.file_selection.select_item(position, true);
        }
        file_drag_provider(&state.selected_uris())
    });
    let row_for_begin = row.clone();
    drag_source.connect_drag_begin(move |_, _| {
        if let Some(state) = state_for_widget(&row_for_begin) {
            state.file_drag_active.set(true);
        }
    });
    let row_for_end = row.clone();
    drag_source.connect_drag_end(move |_, _, _| {
        if let Some(state) = state_for_widget(&row_for_end) {
            state.file_drag_active.set(false);
        }
    });
    row.add_controller(drag_source);
}

fn file_drop_modifier_copy() -> bool {
    gtk::gdk::Display::default()
        .and_then(|display| display.default_seat())
        .and_then(|seat| seat.keyboard())
        .is_some_and(|keyboard| {
            keyboard
                .modifier_state()
                .contains(gtk::gdk::ModifierType::CONTROL_MASK)
        })
}

fn file_drop_action(state: &AppState) -> gtk::gdk::DragAction {
    file_drop_action_for(state.file_drag_active.get(), file_drop_modifier_copy())
}

fn file_drop_action_for(internal_drag: bool, copy_modifier: bool) -> gtk::gdk::DragAction {
    if copy_modifier || !internal_drag {
        gtk::gdk::DragAction::COPY
    } else {
        gtk::gdk::DragAction::MOVE
    }
}

fn list_item_entry(list_item: &gtk::ListItem) -> Option<FileEntry> {
    let item = list_item.item()?;
    let object = item.downcast::<BoxedAnyObject>().ok()?;
    Some(object.borrow::<FileEntry>().clone())
}

fn file_list_drop_items(value: &glib::Value) -> Option<Vec<String>> {
    let files = value.get::<gtk::gdk::FileList>().ok()?.files();
    let items: Vec<String> = files
        .iter()
        .filter_map(|file| local_file_uri(&file.uri()))
        .collect();
    (!items.is_empty()).then_some(items)
}

fn text_drop_items(value: &glib::Value) -> Option<Vec<String>> {
    let text = value.get::<String>().ok()?;
    if let Some(clipboard) = parse_uri_list_payload(&text) {
        return Some(clipboard.items);
    }
    let items: Vec<String> = text
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() {
                return None;
            }
            let file = file_from_text(line)?;
            file.path()
                .filter(|path| path.exists())
                .map(|_| file.uri().to_string())
        })
        .collect();
    (!items.is_empty()).then_some(items)
}

fn attach_file_drop_target<F>(
    row: &gtk::Box,
    list_item: &gtk::ListItem,
    target: gtk::DropTarget,
    require_uri_list: bool,
    parse: F,
) where
    F: Fn(&glib::Value) -> Option<Vec<String>> + 'static,
{
    target.set_preload(true);
    let list_item_for_accept = list_item.clone();
    target.connect_accept(move |_, drop| {
        if require_uri_list && !drop.formats().contain_mime_type("text/uri-list") {
            return false;
        }
        list_item_entry(&list_item_for_accept).is_some_and(|entry| entry.is_dir)
    });

    let row_for_enter = row.clone();
    target.connect_enter(move |_, _, _| {
        let Some(state) = state_for_widget(&row_for_enter) else {
            return gtk::gdk::DragAction::COPY;
        };
        row_for_enter.add_css_class("drop-target");
        file_drop_action(&state)
    });
    let row_for_motion = row.clone();
    target.connect_motion(move |_, _, _| {
        state_for_widget(&row_for_motion)
            .map(|state| file_drop_action(&state))
            .unwrap_or(gtk::gdk::DragAction::COPY)
    });
    let row_for_leave = row.clone();
    target.connect_leave(move |_| {
        row_for_leave.remove_css_class("drop-target");
    });

    let row_for_drop = row.clone();
    let list_item_for_drop = list_item.clone();
    target.connect_drop(move |_, value, _, _| {
        row_for_drop.remove_css_class("drop-target");
        let Some(entry) = list_item_entry(&list_item_for_drop) else {
            return false;
        };
        if !entry.is_dir {
            return false;
        }
        let Some(items) = parse(value) else {
            return false;
        };
        let Some(state) = state_for_widget(&row_for_drop) else {
            return false;
        };
        let cut = file_drop_action(&state) == gtk::gdk::DragAction::MOVE;
        state.confirm_file_drop(items, entry.file, entry.name, cut);
        true
    });
    row.add_controller(target);
}

fn attach_folder_drop_target(row: &gtk::Box, list_item: &gtk::ListItem) {
    let file_target = gtk::DropTarget::new(
        gtk::gdk::FileList::static_type(),
        gtk::gdk::DragAction::COPY | gtk::gdk::DragAction::MOVE,
    );
    attach_file_drop_target(row, list_item, file_target, false, file_list_drop_items);

    let text_target = gtk::DropTarget::new(
        glib::Type::STRING,
        gtk::gdk::DragAction::COPY | gtk::gdk::DragAction::MOVE,
    );
    attach_file_drop_target(row, list_item, text_target, true, text_drop_items);
}

fn file_list_factory() -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, list_item| {
        let Some(list_item) = list_item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        row.add_css_class("vela-file-row");
        row.set_margin_top(2);
        row.set_margin_bottom(2);
        row.set_margin_start(6);
        row.set_margin_end(6);
        let icon = gtk::Image::new();
        icon.set_pixel_size(24);
        let name = gtk::Label::new(None);
        name.set_xalign(0.0);
        name.set_hexpand(true);
        name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        let size = gtk::Label::new(None);
        size.set_xalign(1.0);
        size.set_size_request(100, -1);
        size.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let modified = gtk::Label::new(None);
        modified.set_xalign(0.0);
        modified.set_size_request(160, -1);
        modified.set_ellipsize(gtk::pango::EllipsizeMode::End);
        modified.add_css_class("dim-label");
        row.append(&icon);
        row.append(&name);
        row.append(&size);
        row.append(&modified);
        list_item.set_child(Some(&row));
        list_item.set_activatable(true);
        attach_file_context_menu(&row, list_item);
        attach_file_drag_source(&row, list_item);
        attach_folder_drop_target(&row, list_item);
    });
    factory.connect_bind(|_, list_item| {
        let Some(list_item) = list_item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let Some(item) = list_item.item() else {
            return;
        };
        let Some(object) = item.downcast::<BoxedAnyObject>().ok() else {
            return;
        };
        let entry = object.borrow::<FileEntry>();
        let Some((icon, name, size, modified)) = row_widgets(list_item) else {
            return;
        };
        let zoom = list_item
            .child()
            .and_then(|child| state_for_widget(&child))
            .map(|state| state.list_zoom.get())
            .unwrap_or(DEFAULT_LIST_ZOOM)
            .min(LIST_ZOOM_LEVELS.len().saturating_sub(1));
        bind_entry_icon(list_item, &entry, &icon, LIST_ZOOM_LEVELS[zoom]);
        name.set_text(&entry.name);
        size.set_text(&entry.size);
        modified.set_text(&entry.modified);
    });
    factory
}

fn icon_grid_factory() -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, list_item| {
        let Some(list_item) = list_item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let row = gtk::Box::new(gtk::Orientation::Vertical, 2);
        row.add_css_class("vela-file-row");
        row.set_margin_top(4);
        row.set_margin_bottom(4);
        row.set_margin_start(4);
        row.set_margin_end(4);
        row.set_halign(gtk::Align::Center);
        row.set_size_request(80, -1);
        let icon = gtk::Image::new();
        icon.set_pixel_size(48);
        icon.set_halign(gtk::Align::Center);
        let name = gtk::Label::new(None);
        name.set_xalign(0.5);
        name.set_justify(gtk::Justification::Center);
        name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        name.set_max_width_chars(10);
        row.append(&icon);
        row.append(&name);
        list_item.set_child(Some(&row));
        list_item.set_activatable(true);
        attach_file_context_menu(&row, list_item);
        attach_file_drag_source(&row, list_item);
        attach_folder_drop_target(&row, list_item);
    });
    factory.connect_bind(|_, list_item| {
        let Some(list_item) = list_item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let Some(item) = list_item.item() else {
            return;
        };
        let Some(object) = item.downcast::<BoxedAnyObject>().ok() else {
            return;
        };
        let entry = object.borrow::<FileEntry>();
        let Some(row) = list_item
            .child()
            .and_then(|child| child.downcast::<gtk::Box>().ok())
        else {
            return;
        };
        let Some(icon) = row
            .first_child()
            .and_then(|child| child.downcast::<gtk::Image>().ok())
        else {
            return;
        };
        let Some(name) = row
            .last_child()
            .and_then(|child| child.downcast::<gtk::Label>().ok())
        else {
            return;
        };
        let zoom = list_item
            .child()
            .and_then(|child| state_for_widget(&child))
            .map(|state| state.icon_zoom.get())
            .unwrap_or(DEFAULT_ICON_ZOOM)
            .min(ICON_ZOOM_LEVELS.len().saturating_sub(1));
        let (icon_size, cell_width, label_chars) = ICON_ZOOM_LEVELS[zoom];
        row.set_size_request(cell_width as i32, -1);
        name.set_max_width_chars(label_chars);
        bind_entry_icon(list_item, &entry, &icon, icon_size);
        name.set_text(&entry.name);
        row.set_tooltip_text(Some(&entry.detail));
    });
    factory
}

fn search_result_factory() -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, list_item| {
        let Some(list_item) = list_item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        row.set_margin_top(4);
        row.set_margin_bottom(4);
        row.set_margin_start(6);
        row.set_margin_end(6);
        let icon = gtk::Image::from_icon_name("text-x-generic-symbolic");
        icon.set_pixel_size(32);
        let text = gtk::Box::new(gtk::Orientation::Vertical, 0);
        text.set_hexpand(true);
        let name = gtk::Label::new(None);
        name.set_xalign(0.0);
        name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        let path = gtk::Label::new(None);
        path.set_xalign(0.0);
        path.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        path.add_css_class("dim-label");
        let excerpt = gtk::Label::new(None);
        excerpt.set_xalign(0.0);
        excerpt.set_ellipsize(gtk::pango::EllipsizeMode::End);
        text.append(&name);
        text.append(&path);
        text.append(&excerpt);
        row.append(&icon);
        row.append(&text);
        list_item.set_child(Some(&row));
        list_item.set_activatable(true);
    });
    factory.connect_bind(|_, list_item| {
        let Some(list_item) = list_item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let Some(item) = list_item.item() else {
            return;
        };
        let Some(object) = item.downcast::<BoxedAnyObject>().ok() else {
            return;
        };
        let hit = object.borrow::<SearchHit>();
        let Some((_icon, name, path, excerpt)) = search_row_widgets(list_item) else {
            return;
        };
        name.set_text(&hit.name);
        let mut path_text = format!("{} · {}", hit.parent, hit.kind);
        if !hit.labels.is_empty() {
            path_text.push_str(&format!(" · Labels: {}", hit.labels.join(", ")));
        }
        path.set_text(&path_text);
        excerpt.set_markup(&hit.excerpt_markup);
        let tooltip = if hit.kind == "PDF document" {
            hit.page
                .map(|page| format!("Page {page} · {}", hit.excerpt))
        } else {
            hit.line
                .map(|line| format!("Line {line} · {}", hit.excerpt))
        }
        .unwrap_or_else(|| hit.excerpt.clone());
        excerpt.set_tooltip_text(Some(&tooltip));
    });
    factory
}

fn row_widgets(
    list_item: &gtk::ListItem,
) -> Option<(gtk::Image, gtk::Label, gtk::Label, gtk::Label)> {
    let row = list_item.child()?.downcast::<gtk::Box>().ok()?;
    let icon = row.first_child()?.downcast::<gtk::Image>().ok()?;
    let name = icon.next_sibling()?.downcast::<gtk::Label>().ok()?;
    let size = name.next_sibling()?.downcast::<gtk::Label>().ok()?;
    let modified = size.next_sibling()?.downcast::<gtk::Label>().ok()?;
    Some((icon, name, size, modified))
}

fn search_row_widgets(
    list_item: &gtk::ListItem,
) -> Option<(gtk::Image, gtk::Label, gtk::Label, gtk::Label)> {
    let row = list_item.child()?.downcast::<gtk::Box>().ok()?;
    let icon = row.first_child()?.downcast::<gtk::Image>().ok()?;
    let text = row.last_child()?.downcast::<gtk::Box>().ok()?;
    let name = text.first_child()?.downcast::<gtk::Label>().ok()?;
    let path = text
        .first_child()?
        .next_sibling()?
        .downcast::<gtk::Label>()
        .ok()?;
    let excerpt = text.last_child()?.downcast::<gtk::Label>().ok()?;
    Some((icon, name, path, excerpt))
}

fn file_entry(file: gio::File, info: gio::FileInfo) -> FileEntry {
    let name = info.display_name().to_string();
    let is_dir = info.file_type() == gio::FileType::Directory;
    let content_type = info
        .content_type()
        .map(|content_type| content_type.to_string());
    let is_image = content_type
        .as_deref()
        .is_some_and(|content_type| content_type.starts_with("image/"));
    let kind = if is_dir {
        "Folder".to_string()
    } else {
        content_type
            .as_deref()
            .map(|content_type| gio::content_type_get_description(content_type).to_string())
            .unwrap_or_else(|| "File".to_string())
    };
    let mut detail = kind;
    let size_bytes = if is_dir { 0 } else { info.size().max(0) as u64 };
    let size = if is_dir {
        String::new()
    } else {
        format_size(info.size())
    };
    if !is_dir {
        detail.push_str(" · ");
        detail.push_str(&format_size(info.size()));
    }
    let modified_time = info.modification_date_time();
    let modified_unix = modified_time
        .as_ref()
        .map(|value| value.to_unix())
        .unwrap_or(0);
    let modified = format_time(modified_time);
    if !modified.is_empty() {
        detail.push_str(" · ");
        detail.push_str(&modified);
    }
    FileEntry {
        file,
        name,
        is_dir,
        is_hidden: info.is_hidden(),
        detail,
        size,
        modified,
        size_bytes,
        modified_unix,
        icon: info.icon(),
        is_image,
    }
}

fn entry_thumbnail_key(entry: &FileEntry) -> Option<ThumbnailKey> {
    if entry.is_dir || !entry.is_image {
        return None;
    }
    let path = entry.file.path()?;
    Some(ThumbnailKey {
        path,
        modified_unix: entry.modified_unix,
        size_bytes: entry.size_bytes,
    })
}

fn set_entry_icon(icon: &gtk::Image, entry: &FileEntry, icon_size: i32) {
    icon.set_pixel_size(icon_size);
    if let Some(entry_icon) = entry.icon.as_ref() {
        icon.set_from_gicon(entry_icon);
    } else if entry.is_dir {
        icon.set_icon_name(Some("folder-symbolic"));
    } else {
        icon.set_icon_name(Some("text-x-generic-symbolic"));
    }
}

fn list_item_icon(list_item: &gtk::ListItem) -> Option<gtk::Image> {
    let row = list_item.child()?.downcast::<gtk::Box>().ok()?;
    row.first_child()?.downcast::<gtk::Image>().ok()
}

enum ThumbnailLookup {
    Ready(gtk::gdk::Texture),
    Pending,
    Failed,
}

fn bind_entry_icon(
    list_item: &gtk::ListItem,
    entry: &FileEntry,
    icon: &gtk::Image,
    icon_size: i32,
) {
    // Always show the MIME icon immediately; a thumbnail replaces it once ready.
    set_entry_icon(icon, entry, icon_size);
    let Some(key) = entry_thumbnail_key(entry) else {
        return;
    };
    let mut start_load = false;
    let lookup = THUMBNAIL_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        match cache.get(&key) {
            Some(ThumbnailState::Ready(texture)) => ThumbnailLookup::Ready(texture.clone()),
            Some(ThumbnailState::Loading) => ThumbnailLookup::Pending,
            Some(ThumbnailState::Failed) => ThumbnailLookup::Failed,
            None => {
                cache.insert(key.clone(), ThumbnailState::Loading);
                start_load = true;
                ThumbnailLookup::Pending
            }
        }
    });
    match lookup {
        ThumbnailLookup::Ready(texture) => {
            icon.set_paintable(Some(&texture));
        }
        ThumbnailLookup::Pending => {
            THUMBNAIL_WAITERS.with(|waiters| {
                waiters.borrow_mut().push(ThumbnailWaiter {
                    key: key.clone(),
                    list_item: list_item.downgrade(),
                });
            });
            if start_load {
                let path = key.path.clone();
                glib::spawn_future_local(async move {
                    let result = load_image_thumbnail(&path).await;
                    finish_thumbnail_load(key, result);
                });
            }
        }
        ThumbnailLookup::Failed => {}
    }
}

async fn load_image_thumbnail(path: &Path) -> Result<gtk::gdk::Texture, glib::Error> {
    let pixbuf = decode_image_thumbnail(path).await?;
    Ok(gtk::gdk::Texture::for_pixbuf(&pixbuf))
}

async fn decode_image_thumbnail(path: &Path) -> Result<gtk::gdk_pixbuf::Pixbuf, glib::Error> {
    let stream = gio::File::for_path(path)
        .read_future(glib::Priority::DEFAULT)
        .await?;
    gtk::gdk_pixbuf::Pixbuf::from_stream_at_scale_future(
        &stream,
        THUMBNAIL_SIZE,
        THUMBNAIL_SIZE,
        true,
    )
    .await
}

fn finish_thumbnail_load(key: ThumbnailKey, result: Result<gtk::gdk::Texture, glib::Error>) {
    let waiters = THUMBNAIL_WAITERS.with(|waiters| {
        let mut waiters = waiters.borrow_mut();
        let mut matched = Vec::new();
        let mut remaining = Vec::new();
        for waiter in waiters.drain(..) {
            if waiter.key == key {
                matched.push(waiter);
            } else {
                remaining.push(waiter);
            }
        }
        *waiters = remaining;
        matched
    });
    THUMBNAIL_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Ok(texture) = &result {
            cache.insert(key.clone(), ThumbnailState::Ready(texture.clone()));
        } else {
            cache.insert(key.clone(), ThumbnailState::Failed);
        }
        if cache.len() > THUMBNAIL_CACHE_LIMIT {
            cache.retain(|_, state| !matches!(state, ThumbnailState::Failed));
        }
        if cache.len() > THUMBNAIL_CACHE_LIMIT {
            let mut excess = cache.len() - THUMBNAIL_CACHE_LIMIT;
            cache.retain(|_, state| {
                if excess > 0 && !matches!(state, ThumbnailState::Loading) {
                    excess -= 1;
                    false
                } else {
                    true
                }
            });
        }
    });
    let Ok(texture) = result else {
        return;
    };
    for waiter in waiters {
        let Some(list_item) = waiter.list_item.upgrade() else {
            continue;
        };
        let Some(item) = list_item.item() else {
            continue;
        };
        let Some(object) = item.downcast::<BoxedAnyObject>().ok() else {
            continue;
        };
        let entry = object.borrow::<FileEntry>();
        if entry_thumbnail_key(&entry).as_ref() != Some(&waiter.key) {
            continue;
        }
        if let Some(icon) = list_item_icon(&list_item) {
            icon.set_paintable(Some(&texture));
        }
    }
}

fn add_sort_actions(
    window: &adw::ApplicationWindow,
    state: &Rc<AppState>,
    sort_button: &gtk::MenuButton,
) {
    let sort_by = gio::SimpleAction::new_stateful(
        "sort-by",
        Some(glib::VariantTy::STRING),
        &"name".to_variant(),
    );
    let weak = Rc::downgrade(state);
    sort_by.connect_activate(move |action, target| {
        let Some(target) = target else {
            return;
        };
        action.set_state(target);
        if let Some(state) = weak.upgrade() {
            let column = match target.str() {
                Some("size") => SortColumn::Size,
                Some("modified") => SortColumn::Modified,
                _ => SortColumn::Name,
            };
            state.sort_column.set(column);
            state.resort_store();
        }
    });
    window.add_action(&sort_by);

    let sort_reverse = gio::SimpleAction::new_stateful("sort-reverse", None, &false.to_variant());
    let weak = Rc::downgrade(state);
    let sort_button = sort_button.clone();
    sort_reverse.connect_activate(move |action, _| {
        let Some(state) = weak.upgrade() else {
            return;
        };
        let reverse = !state.sort_reverse.get();
        state.sort_reverse.set(reverse);
        sort_button.set_icon_name(if reverse {
            "view-sort-descending-symbolic"
        } else {
            "view-sort-ascending-symbolic"
        });
        action.set_state(&reverse.to_variant());
        state.resort_store();
    });
    window.add_action(&sort_reverse);
}

fn sort_entries(entries: &mut [FileEntry], folders_first: bool, column: SortColumn, reverse: bool) {
    entries.sort_by(|left, right| {
        let folder_order = if folders_first {
            if left.is_dir != right.is_dir {
                right.is_dir.cmp(&left.is_dir)
            } else {
                left.is_hidden.cmp(&right.is_hidden)
            }
        } else {
            std::cmp::Ordering::Equal
        };
        let order = match column {
            SortColumn::Name => left.name.to_lowercase().cmp(&right.name.to_lowercase()),
            SortColumn::Size => left.size_bytes.cmp(&right.size_bytes),
            SortColumn::Modified => left.modified_unix.cmp(&right.modified_unix),
        };
        let order = if reverse { order.reverse() } else { order };
        folder_order
            .then(order)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
    });
}

fn format_size(size: i64) -> String {
    let size = size.max(0) as f64;
    if size < 1024.0 {
        format!("{size:.0} B")
    } else if size < 1024.0 * 1024.0 {
        format!("{:.1} KB", size / 1024.0)
    } else if size < 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1} MB", size / (1024.0 * 1024.0))
    } else {
        format!("{:.1} GB", size / (1024.0 * 1024.0 * 1024.0))
    }
}

fn format_time(value: Option<glib::DateTime>) -> String {
    let Some(value) = value else {
        return String::new();
    };
    let value = value.to_local().unwrap_or(value);
    if let Ok(now) = glib::DateTime::now_local() {
        let value_day = value.format("%Y-%m-%d").ok();
        let now_day = now.format("%Y-%m-%d").ok();
        if value_day == now_day {
            return format!(
                "Today {}",
                value
                    .format("%H:%M")
                    .map(|time| time.to_string())
                    .unwrap_or_default()
            );
        }
        if let Ok(yesterday) = now.add_days(-1) {
            if value.format("%Y-%m-%d").ok() == yesterday.format("%Y-%m-%d").ok() {
                return format!(
                    "Yesterday {}",
                    value
                        .format("%H:%M")
                        .map(|time| time.to_string())
                        .unwrap_or_default()
                );
            }
        }
    }
    value
        .format("%d %b %Y")
        .map(|text| text.to_string())
        .unwrap_or_default()
}

fn build_connection_uri(
    scheme: &str,
    server: &str,
    username: &str,
    port: &str,
    path: &str,
) -> String {
    let server = server.trim();
    if server.contains("://") {
        return server.to_string();
    }
    let username = username.trim();
    let host = if !username.is_empty() && server.contains('@') {
        server
            .rsplit_once('@')
            .map(|(_, host)| host)
            .unwrap_or(server)
    } else {
        server
    };
    let mut authority = if username.is_empty() {
        host.to_string()
    } else {
        format!("{username}@{host}")
    };
    if !port.is_empty() {
        authority.push(':');
        authority.push_str(port.trim());
    }
    let uri = format!("{scheme}://{authority}");
    let path = path.trim();
    if path.is_empty() {
        uri
    } else if path.starts_with('/') {
        format!("{uri}{}", glib::uri_escape_string(path, Some("/"), true))
    } else {
        format!("{uri}/{}", glib::uri_escape_string(path, Some("/"), true))
    }
}

fn desktop_entry_available(desktop_id: &str) -> bool {
    glib::user_data_dir()
        .join("applications")
        .join(desktop_id)
        .exists()
        || std::path::Path::new("/usr/share/applications")
            .join(desktop_id)
            .exists()
}

fn breadcrumb_targets(path: &Path, home: &Path) -> Vec<(String, PathBuf)> {
    let mut crumbs = Vec::new();
    if let Ok(relative) = path.strip_prefix(home) {
        crumbs.push(("Home".to_string(), home.to_path_buf()));
        let mut current = home.to_path_buf();
        for component in relative.components() {
            if let std::path::Component::Normal(part) = component {
                current.push(part);
                crumbs.push((part.to_string_lossy().to_string(), current.clone()));
            }
        }
    } else {
        crumbs.push(("File System".to_string(), PathBuf::from("/")));
        let mut current = PathBuf::from("/");
        for component in path.components() {
            if let std::path::Component::Normal(part) = component {
                current.push(part);
                crumbs.push((part.to_string_lossy().to_string(), current.clone()));
            }
        }
    }
    crumbs
}

fn is_media_path(path: &std::path::Path) -> bool {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        extension.as_str(),
        "mp4"
            | "mkv"
            | "webm"
            | "mov"
            | "avi"
            | "ts"
            | "m4v"
            | "mp3"
            | "flac"
            | "m4a"
            | "aac"
            | "alac"
            | "ogg"
            | "opus"
            | "wav"
    )
}

fn collect_media_files(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut media = Vec::new();
    for path in paths {
        if path.is_dir() {
            for entry in WalkDir::new(path).into_iter().filter_map(Result::ok) {
                if entry.file_type().is_file() && is_media_path(entry.path()) {
                    media.push(entry.into_path());
                }
            }
        } else if path.is_file() && is_media_path(path) {
            media.push(path.clone());
        }
    }
    media.sort();
    media.dedup();
    media
}

fn pictor_desktop_path() -> Option<PathBuf> {
    for desktop_id in ["org.siriusos.Pictor.desktop", "pictor.desktop"] {
        let user = glib::user_data_dir().join("applications").join(desktop_id);
        if user.is_file() {
            return Some(user);
        }
        let system = std::path::Path::new("/usr/share/applications").join(desktop_id);
        if system.is_file() {
            return Some(system);
        }
    }
    None
}

fn launch_pictor_with_files(files: &[PathBuf]) -> Result<(), String> {
    let desktop = pictor_desktop_path().ok_or_else(|| {
        "No installed Pictor desktop entry found; integrate Pictor with Gearlever first".to_string()
    })?;
    let gio = find_in_path("gio").ok_or_else(|| "gio is not available on PATH".to_string())?;
    // Do not capture output here: the launched player can inherit the pipes
    // and keep `gio launch` from reaching EOF, which would freeze Vela.
    std::process::Command::new(gio)
        .arg("launch")
        .arg(&desktop)
        .args(files)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|error| format!("Could not launch Pictor: {error}"))?;
    Ok(())
}

fn vela_desktop_id() -> Option<String> {
    for desktop_id in ["org.siriusos.Vela.desktop", "vela.desktop"] {
        if desktop_entry_available(desktop_id) {
            return Some(desktop_id.to_string());
        }
    }
    None
}

fn vela_service_exec(desktop_id: &str) -> Option<String> {
    let path = glib::user_data_dir().join("applications").join(desktop_id);
    let path = if path.exists() {
        path
    } else {
        Path::new("/usr/share/applications").join(desktop_id)
    };
    let exec = std::fs::read_to_string(path).ok().and_then(|text| {
        text.lines().find_map(|line| {
            line.strip_prefix("Exec=").map(|exec| {
                exec.replace("%U", "")
                    .replace("%u", "")
                    .replace("%F", "")
                    .replace("%f", "")
                    .trim()
                    .to_string()
            })
        })
    });
    if let Some(exec) = exec.filter(|exec| !exec.is_empty()) {
        return Some(exec);
    }
    std::env::var_os("APPIMAGE")
        .map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok())
        .map(|path| path.to_string_lossy().to_string())
}

fn ensure_file_manager_activation_file() -> Result<(), String> {
    let Some(desktop_id) = current_default_file_manager() else {
        return Ok(());
    };
    if !matches!(
        desktop_id.as_str(),
        "vela.desktop" | "org.siriusos.Vela.desktop"
    ) {
        return Ok(());
    }
    let exec = vela_service_exec(&desktop_id)
        .ok_or_else(|| "Could not determine how to launch Vela".to_string())?;
    let path = glib::user_data_dir()
        .join("dbus-1/services")
        .join(FILE_MANAGER1_SERVICE_FILE);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("Could not create D-Bus service directory: {error}"))?;
    }
    let contents = format!("[D-BUS Service]\nName={FILE_MANAGER1_NAME}\nExec={exec}\n");
    if std::fs::read_to_string(&path).ok().as_deref() != Some(contents.as_str()) {
        std::fs::write(&path, contents).map_err(|error| {
            format!("Could not write the file-manager activation file: {error}")
        })?;
    }
    let _ = std::process::Command::new("gdbus")
        .args([
            "call",
            "--session",
            "--dest",
            "org.freedesktop.DBus",
            "--object-path",
            "/org/freedesktop/DBus",
            "--method",
            "org.freedesktop.DBus.ReloadConfig",
        ])
        .output();
    Ok(())
}

fn file_manager1_uris(parameters: &glib::Variant) -> Option<Vec<gio::File>> {
    let (uris, _startup_id) = parameters.get::<(Vec<String>, String)>()?;
    Some(
        uris.into_iter()
            .map(|uri| gio::File::for_uri(&uri))
            .collect(),
    )
}

fn start_file_manager_service() {
    if FILE_MANAGER_SERVICE_STARTED.with(Cell::get) {
        return;
    }
    FILE_MANAGER_SERVICE_STARTED.with(|started| started.set(true));
    let Ok(connection) = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>) else {
        return;
    };
    let Ok(node) = gio::DBusNodeInfo::for_xml(FILE_MANAGER1_XML) else {
        return;
    };
    let Some(interface) = node.lookup_interface(FILE_MANAGER1_NAME) else {
        return;
    };
    let registered = connection
        .register_object(FILE_MANAGER1_PATH, &interface)
        .method_call(
            move |_connection,
                  _sender,
                  _object_path,
                  _interface_name,
                  method,
                  parameters,
                  invocation| {
                let Some(files) = file_manager1_uris(&parameters) else {
                    invocation.return_dbus_error(
                        "org.freedesktop.FileManager1.InvalidArguments",
                        "Expected a list of URIs and a startup ID",
                    );
                    return;
                };
                let handled = match method {
                    "ShowItems" | "ShowItemProperties" => {
                        if let Some(state) = active_window_state() {
                            state.reveal_external_files(&files);
                            true
                        } else {
                            false
                        }
                    }
                    "ShowFolders" => {
                        if let Some(state) = active_window_state() {
                            state.open_external_folders(&files);
                            true
                        } else {
                            false
                        }
                    }
                    _ => false,
                };
                if handled {
                    invocation.return_value(None);
                } else {
                    invocation.return_dbus_error(
                        "org.freedesktop.FileManager1.NotHandled",
                        "Vela could not handle this file-manager request",
                    );
                }
            },
        )
        .build();
    if registered.is_err() {
        return;
    }
    let _owner = gio::bus_own_name_on_connection(
        &connection,
        FILE_MANAGER1_NAME,
        gio::BusNameOwnerFlags::NONE,
        |_, _| {},
        |_, _| {},
    );
    FILE_MANAGER_SERVICE_CONNECTION.with(|slot| *slot.borrow_mut() = Some(connection));
    FILE_MANAGER_SERVICE_NODE.with(|slot| *slot.borrow_mut() = Some(node));
}

fn current_default_file_manager() -> Option<String> {
    let output = std::process::Command::new("gio")
        .args(["mime", "inode/directory"])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let first_line = text.lines().next()?;
    let (_, desktop_id) = first_line.rsplit_once(": ")?;
    let desktop_id = desktop_id.trim();
    if desktop_id.is_empty() || desktop_id.starts_with('(') {
        return None;
    }
    Some(desktop_id.to_string())
}

fn file_manager_display_name(desktop_id: &str) -> String {
    match desktop_id {
        "org.gnome.Nautilus.desktop" => "Files".to_string(),
        "vela.desktop" | "org.siriusos.Vela.desktop" => "Vela".to_string(),
        _ => desktop_id.to_string(),
    }
}

fn file_manager_default_subtitle() -> String {
    match current_default_file_manager() {
        Some(desktop_id) => format!("Currently: {}", file_manager_display_name(&desktop_id)),
        None => "No default file manager detected".to_string(),
    }
}

fn set_vela_as_default_file_manager() -> Result<String, String> {
    // This only updates the inode/directory handler used by xdg-open and GIO.
    // File pickers in other applications go through xdg-desktop-portal; on
    // GNOME 47+ xdg-desktop-portal-gnome delegates FileChooser to Nautilus, so
    // this association cannot change the file-picker UI.
    let desktop_id = vela_desktop_id().ok_or_else(|| {
        "No installed Vela desktop entry found; integrate Vela with Gearlever first".to_string()
    })?;
    let gio_result = std::process::Command::new("gio")
        .args(["mime", "inode/directory", &desktop_id])
        .output();
    if let Ok(output) = &gio_result {
        if output.status.success() {
            let _ = ensure_file_manager_activation_file();
            return Ok(desktop_id);
        }
    }
    let xdg_result = std::process::Command::new("xdg-mime")
        .args(["default", &desktop_id, "inode/directory"])
        .output();
    match xdg_result {
        Ok(output) if output.status.success() => {
            let _ = ensure_file_manager_activation_file();
            Ok(desktop_id)
        }
        Ok(output) => {
            let message = String::from_utf8_lossy(&output.stderr).trim().to_string();
            Err(if message.is_empty() {
                "could not update the inode/directory association".to_string()
            } else {
                message
            })
        }
        Err(error) => Err(format!("could not run xdg-mime: {error}")),
    }
}

fn columba_desktop_id() -> Option<String> {
    for desktop_id in ["org.siriusos.Columba.desktop", "columba.desktop"] {
        if desktop_entry_available(desktop_id) {
            return Some(desktop_id.to_string());
        }
    }
    None
}

fn current_default_pdf_viewer() -> Option<String> {
    let output = std::process::Command::new("gio")
        .args(["mime", "application/pdf"])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let first_line = text.lines().next()?;
    let desktop_id = first_line.split('"').nth(1)?;
    Some(desktop_id.to_string())
}

fn pdf_viewer_display_name(desktop_id: &str) -> String {
    match desktop_id {
        "org.siriusos.Columba.desktop" | "columba.desktop" => "Columba".to_string(),
        "org.gnome.Papers.desktop" => "Papers".to_string(),
        "org.gnome.Evince.desktop" => "Document Viewer".to_string(),
        "com.google.Chrome.desktop" => "Google Chrome".to_string(),
        "org.libreoffice.LibreOffice.draw.desktop" => "LibreOffice Draw".to_string(),
        _ => desktop_id.to_string(),
    }
}

fn pdf_viewer_default_subtitle() -> String {
    match current_default_pdf_viewer() {
        Some(desktop_id) => format!("Currently: {}", pdf_viewer_display_name(&desktop_id)),
        None => "No default PDF viewer detected".to_string(),
    }
}

fn set_columba_as_default_pdf_viewer() -> Result<String, String> {
    let desktop_id = columba_desktop_id().ok_or_else(|| {
        "No installed Columba desktop entry found; integrate Columba with Gearlever first"
            .to_string()
    })?;
    let gio_result = std::process::Command::new("gio")
        .args(["mime", "application/pdf", &desktop_id])
        .output();
    if let Ok(output) = &gio_result
        && output.status.success()
    {
        return Ok(desktop_id);
    }
    let xdg_result = std::process::Command::new("xdg-mime")
        .args(["default", &desktop_id, "application/pdf"])
        .output();
    match xdg_result {
        Ok(output) if output.status.success() => Ok(desktop_id),
        Ok(output) => {
            let message = String::from_utf8_lossy(&output.stderr).trim().to_string();
            Err(if message.is_empty() {
                "could not update the application/pdf association".to_string()
            } else {
                message
            })
        }
        Err(error) => Err(format!("could not run xdg-mime: {error}")),
    }
}

fn sanitize_trust_name(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '.' || character == '-' {
                character
            } else {
                '_'
            }
        })
        .collect()
}

fn import_nextcloud_ca(bundle: &Path, password: &str, server: &str) -> Result<(), String> {
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let directory = std::env::temp_dir().join(format!(
        "vela-nextcloud-ca-{}-{timestamp}",
        std::process::id()
    ));
    let result = (|| {
        std::fs::create_dir_all(&directory)
            .map_err(|error| format!("Could not create certificate workspace: {error}"))?;
        let ca_path = directory.join("nextcloud-ca.pem");
        let extension = bundle
            .extension()
            .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if extension == "p12" || extension == "pfx" {
            let output = std::process::Command::new("openssl")
                .args([
                    "pkcs12",
                    "-in",
                    bundle.to_string_lossy().as_ref(),
                    "-passin",
                    "env:VELA_P12_PASSWORD",
                    "-cacerts",
                    "-nokeys",
                    "-out",
                    ca_path.to_string_lossy().as_ref(),
                ])
                .env("VELA_P12_PASSWORD", password)
                .output()
                .map_err(|error| format!("Could not run openssl: {error}"))?;
            if !output.status.success() {
                let message = String::from_utf8_lossy(&output.stderr).trim().to_string();
                return Err(format!("Could not read certificate bundle: {message}"));
            }
        } else {
            let ca = std::fs::read_to_string(bundle)
                .map_err(|error| format!("Could not read CA certificate: {error}"))?;
            if !ca.contains("BEGIN CERTIFICATE") {
                return Err("The file does not contain a PEM CA certificate".to_string());
            }
            std::fs::write(&ca_path, ca)
                .map_err(|error| format!("Could not prepare CA certificate: {error}"))?;
        }
        let ca = std::fs::read_to_string(&ca_path)
            .map_err(|error| format!("Could not read extracted CA: {error}"))?;
        if !ca.contains("BEGIN CERTIFICATE") {
            return Err("The bundle does not contain a CA certificate".to_string());
        }
        let destination = format!(
            "/etc/pki/ca-trust/source/anchors/vela-nextcloud-{}.pem",
            sanitize_trust_name(server)
        );
        let script = "install -m 0644 -- \"$1\" \"$2\" && update-ca-trust extract";
        let output = std::process::Command::new("pkexec")
            .args([
                "sh",
                "-c",
                script,
                "vela-nextcloud-ca",
                ca_path.to_string_lossy().as_ref(),
                destination.as_str(),
            ])
            .output()
            .map_err(|error| format!("Could not start privileged import: {error}"))?;
        if !output.status.success() {
            let message = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(format!("Could not trust CA certificate: {message}"));
        }
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&directory);
    result
}

fn build_nextcloud_uri(server: &str, username: &str, port: &str, subpath: &str) -> String {
    let server = server.trim();
    let (webdav_scheme, rest) = if let Some(rest) = server.strip_prefix("https://") {
        ("davs", rest)
    } else if let Some(rest) = server.strip_prefix("http://") {
        ("dav", rest)
    } else {
        ("davs", server)
    };
    let (host, base_path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };
    let mut authority = format!("{username}@{host}");
    if !port.trim().is_empty() {
        authority.push(':');
        authority.push_str(port.trim());
    }
    let base_path = base_path.trim_end_matches('/');
    let escaped_user = glib::uri_escape_string(username, Some(""), true);
    let mut uri =
        format!("{webdav_scheme}://{authority}{base_path}/remote.php/dav/files/{escaped_user}/");
    let subpath = subpath.trim().trim_start_matches('/');
    if !subpath.is_empty() {
        uri.push_str(&glib::uri_escape_string(subpath, Some("/"), true));
        uri.push('/');
    }
    uri
}

fn needs_network_mount(uri: &str) -> bool {
    let scheme = uri.split("://").next().unwrap_or_default();
    matches!(
        scheme,
        "sftp" | "smb" | "ftp" | "dav" | "davs" | "nfs" | "afp" | "mtp" | "gphoto2" | "afc"
    )
}

fn place(label: &str, icon: &str, file: gio::File) -> Place {
    let uri = file.uri().to_string();
    Place {
        label: label.to_string(),
        icon: icon.to_string(),
        file: Some(file),
        uri,
        mount: None,
        bookmark_uri: None,
        connection_uri: None,
    }
}

fn place_row(place: &Place) -> gtk::ListBoxRow {
    let row = gtk::ListBoxRow::new();
    let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row_box.set_margin_top(6);
    row_box.set_margin_bottom(6);
    row_box.set_margin_start(8);
    row_box.set_margin_end(8);
    let icon = gtk::Image::from_icon_name(&place.icon);
    let label = gtk::Label::new(Some(&place.label));
    label.set_xalign(0.0);
    label.set_hexpand(true);
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    label.set_tooltip_text(Some(&place.label));
    row_box.append(&icon);
    row_box.append(&label);
    row.set_child(Some(&row_box));
    row.set_activatable(true);
    let gesture = gtk::GestureClick::new();
    gesture.set_button(gtk::gdk::BUTTON_SECONDARY);
    let row_for_gesture = row.clone();
    gesture.connect_pressed(move |_, _, x, y| {
        let Some(state) = state_for_widget(&row_for_gesture) else {
            return;
        };
        let index = row_for_gesture.index();
        if index < 0 {
            return;
        }
        let (mount, bookmark_uri, connection_uri) = {
            let places = state.places.borrow();
            let Some(place) = places.get(index as usize) else {
                return;
            };
            (
                place.mount.clone(),
                place.bookmark_uri.clone(),
                place.connection_uri.clone(),
            )
        };
        if let Some(mount) = mount {
            state.show_mount_context_menu(mount, row_for_gesture.upcast_ref::<gtk::Widget>(), x, y);
        } else if let Some(uri) = bookmark_uri {
            state.show_bookmark_context_menu(
                uri,
                row_for_gesture.upcast_ref::<gtk::Widget>(),
                x,
                y,
            );
        } else if let Some(uri) = connection_uri {
            state.show_connection_context_menu(
                uri,
                row_for_gesture.upcast_ref::<gtk::Widget>(),
                x,
                y,
            );
        }
    });
    row.add_controller(gesture);

    if let Some(bookmark_uri) = place.bookmark_uri.clone() {
        let drag_source = gtk::DragSource::new();
        drag_source.set_actions(gtk::gdk::DragAction::MOVE);
        let uri_for_drag = bookmark_uri.clone();
        drag_source.connect_prepare(move |_, _, _| {
            let value = glib::Value::from(uri_for_drag.clone());
            Some(gtk::gdk::ContentProvider::for_value(&value))
        });
        row.add_controller(drag_source);

        let drop_target = gtk::DropTarget::new(glib::Type::STRING, gtk::gdk::DragAction::MOVE);
        let target_uri = bookmark_uri;
        let row_for_drop = row.clone();
        drop_target.connect_drop(move |_, value, _, y| {
            let Some(source_uri) = value.get::<String>().ok() else {
                return false;
            };
            let Some(state) = state_for_widget(&row_for_drop) else {
                return false;
            };
            let after = y > f64::from(row_for_drop.height().max(1)) / 2.0;
            state.reorder_bookmark(&source_uri, &target_uri, after);
            true
        });
        row.add_controller(drop_target);
    }

    row
}

fn file_uri_list_payload(items: &[String]) -> String {
    items
        .iter()
        .map(|uri| format!("{uri}\r\n"))
        .collect::<String>()
}

fn plain_paths_payload(items: &[String]) -> String {
    items
        .iter()
        .map(|uri| {
            gio::File::for_uri(uri)
                .path()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| uri.clone())
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn gnome_copied_files_payload(items: &[String], cut: bool) -> String {
    let mut payload = String::from(if cut { "cut" } else { "copy" });
    for uri in items {
        payload.push('\n');
        payload.push_str(uri);
    }
    payload
}

fn local_file_uri(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || value.starts_with('#') || !value.starts_with("file://") {
        return None;
    }
    let file = gio::File::for_uri(value);
    let uri = file.uri();
    (uri.as_str().starts_with("file:///") && file.path().is_some()).then(|| uri.to_string())
}

fn push_unique_uri(items: &mut Vec<String>, uri: String) {
    if !items.contains(&uri) {
        items.push(uri);
    }
}

fn parse_gnome_copied_files_payload(payload: &str) -> Option<FileClipboard> {
    let mut lines = payload
        .lines()
        .map(|line| line.trim_end_matches('\r').trim())
        .filter(|line| !line.is_empty());
    let first = lines.next()?;
    let (cut, first_uri) = match first.to_ascii_lowercase().as_str() {
        "cut" => (true, None),
        "copy" => (false, None),
        _ => (false, Some(first)),
    };
    let mut items = Vec::new();
    if let Some(uri) = first_uri.and_then(local_file_uri) {
        push_unique_uri(&mut items, uri);
    }
    for line in lines {
        if let Some(uri) = local_file_uri(line) {
            push_unique_uri(&mut items, uri);
        }
    }
    (!items.is_empty()).then_some(FileClipboard { items, cut })
}

fn parse_uri_list_payload(payload: &str) -> Option<FileClipboard> {
    let mut items = Vec::new();
    for line in payload.lines() {
        if let Some(uri) = local_file_uri(line) {
            push_unique_uri(&mut items, uri);
        }
    }
    (!items.is_empty()).then_some(FileClipboard { items, cut: false })
}

fn clipboard_file_payload(mime_type: &str, payload: &str) -> Option<FileClipboard> {
    let mime_type = mime_type.to_ascii_lowercase();
    if mime_type.starts_with("x-special/gnome-copied-files") {
        parse_gnome_copied_files_payload(payload)
    } else if mime_type.starts_with("text/uri-list") {
        parse_uri_list_payload(payload)
    } else {
        None
    }
}

fn clipboard_has_file_data(clipboard: &gtk::gdk::Clipboard) -> bool {
    let formats = clipboard.formats();
    formats.contain_mime_type("x-special/gnome-copied-files")
        || formats.contain_mime_type("text/uri-list")
}

async fn read_clipboard_file_payload(clipboard: &gtk::gdk::Clipboard) -> Option<FileClipboard> {
    if !clipboard_has_file_data(clipboard) {
        return None;
    }
    let (stream, mime_type) = clipboard
        .read_future(
            &["x-special/gnome-copied-files", "text/uri-list"],
            glib::Priority::DEFAULT,
        )
        .await
        .ok()?;
    let mut data = Vec::new();
    loop {
        let bytes = stream
            .read_bytes_future(64 * 1024, glib::Priority::DEFAULT)
            .await
            .ok()?;
        if bytes.is_empty() {
            break;
        }
        data.extend_from_slice(bytes.as_ref());
        if data.len() >= 4 * 1024 * 1024 {
            break;
        }
    }
    let text = String::from_utf8(data).ok()?;
    clipboard_file_payload(mime_type.as_str(), &text)
}

fn append_saved_places(places: &mut Vec<Place>, connections: &ConnectionStore) {
    for connection in connections.connections() {
        places.push(Place {
            label: connection.label.clone(),
            icon: "network-server-symbolic".to_string(),
            file: Some(gio::File::for_uri(&connection.uri)),
            uri: connection.uri.clone(),
            mount: None,
            bookmark_uri: None,
            connection_uri: Some(connection.uri.clone()),
        });
    }
}

fn build_places(show_fstab_mounts: bool, bookmarks: &BookmarkStore) -> Vec<Place> {
    let mut places = vec![place(
        "Home",
        "user-home-symbolic",
        gio::File::for_path(glib::home_dir()),
    )];
    for (directory, label, icon) in [
        (
            glib::UserDirectory::Desktop,
            "Desktop",
            "user-desktop-symbolic",
        ),
        (
            glib::UserDirectory::Documents,
            "Documents",
            "folder-documents-symbolic",
        ),
        (
            glib::UserDirectory::Downloads,
            "Downloads",
            "folder-download-symbolic",
        ),
        (glib::UserDirectory::Music, "Music", "folder-music-symbolic"),
        (
            glib::UserDirectory::Pictures,
            "Pictures",
            "folder-pictures-symbolic",
        ),
        (
            glib::UserDirectory::Videos,
            "Videos",
            "folder-videos-symbolic",
        ),
    ] {
        if let Some(path) = glib::user_special_dir(directory) {
            if path.is_dir() {
                places.push(place(label, icon, gio::File::for_path(path)));
            }
        }
    }
    for bookmark in bookmarks.bookmarks() {
        places.push(Place {
            label: bookmark.label.clone(),
            icon: "user-bookmarks-symbolic".to_string(),
            file: Some(gio::File::for_uri(&bookmark.uri)),
            uri: bookmark.uri.clone(),
            mount: None,
            bookmark_uri: Some(bookmark.uri.clone()),
            connection_uri: None,
        });
    }
    places.push(place(
        "Other Locations",
        "computer-symbolic",
        gio::File::for_uri("computer:///"),
    ));
    // Constructing a GFile for network:/// starts GVfs's network and WS-Discovery
    // backends synchronously. On a fresh login that can stall startup for ~10s
    // while wsdd times out, so defer the GFile until the row is activated.
    places.push(Place {
        label: "Network".to_string(),
        icon: "network-workgroup-symbolic".to_string(),
        file: None,
        uri: "network:///".to_string(),
        mount: None,
        bookmark_uri: None,
        connection_uri: None,
    });
    for folder in nextcloud::sync_folders() {
        places.push(place(
            &folder.label,
            "folder-remote-symbolic",
            gio::File::for_path(folder.path),
        ));
    }
    append_mount_places(&mut places, show_fstab_mounts);
    places.push(place(
        "Trash",
        "user-trash-symbolic",
        gio::File::for_uri("trash:///"),
    ));
    places
}

fn append_mount_places(places: &mut Vec<Place>, show_fstab_mounts: bool) {
    let monitor = gio::VolumeMonitor::get();
    let mut mounts = monitor.mounts();
    mounts.sort_by_key(|mount| {
        mount
            .sort_key()
            .map(|key| key.to_string().to_ascii_lowercase())
            .unwrap_or_else(|| mount.name().to_ascii_lowercase())
    });
    for mount in mounts {
        if mount.is_shadowed() {
            continue;
        }
        let root = mount.root();
        let Some(path) = root.path() else {
            continue;
        };
        if path == std::path::Path::new("/") {
            continue;
        }
        if places
            .iter()
            .any(|place| place.path().as_deref() == Some(path.as_path()))
        {
            continue;
        }
        let removable = mount
            .volume()
            .and_then(|volume| volume.drive())
            .map(|drive| drive.is_removable() || drive.is_media_removable())
            .unwrap_or_else(|| path.starts_with("/run/media") || path.starts_with("/media"));
        if !removable && !show_fstab_mounts {
            continue;
        }
        let mut label = mount.name().to_string();
        if label.trim().is_empty() {
            label = path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| "Drive".to_string());
        }
        let icon = if removable {
            "drive-removable-media-symbolic"
        } else {
            "drive-harddisk-symbolic"
        };
        let uri = root.uri().to_string();
        places.push(Place {
            label,
            icon: icon.to_string(),
            file: Some(root),
            uri,
            mount: Some(mount),
            bookmark_uri: None,
            connection_uri: None,
        });
    }
}

fn file_from_text(text: &str) -> Option<gio::File> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if text.contains("://") {
        return Some(gio::File::for_uri(text));
    }
    let home = glib::home_dir();
    let path = if text == "~" {
        home
    } else if let Some(rest) = text.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(text)
    };
    Some(gio::File::for_path(path))
}

fn file_type_from_index(index: u32) -> FileTypeFilter {
    match index {
        1 => FileTypeFilter::TextAndCode,
        2 => FileTypeFilter::Documents,
        3 => FileTypeFilter::Images,
        4 => FileTypeFilter::Audio,
        5 => FileTypeFilter::Video,
        6 => FileTypeFilter::Archives,
        _ => FileTypeFilter::All,
    }
}

fn date_limit_from_index(index: u32) -> Option<u64> {
    match index {
        1 => Some(24 * 60 * 60),
        2 => Some(7 * 24 * 60 * 60),
        3 => Some(30 * 24 * 60 * 60),
        _ => None,
    }
}

fn max_file_size_from_index(index: u32) -> u64 {
    match index {
        0 => 1024 * 1024,
        1 => 8 * 1024 * 1024,
        2 => 32 * 1024 * 1024,
        3 => 128 * 1024 * 1024,
        4 => u64::MAX,
        _ => 8 * 1024 * 1024,
    }
}

fn file_for_hit(hit: &SearchHit) -> gio::File {
    if let Some(uri) = hit.uri.as_deref() {
        gio::File::for_uri(uri)
    } else {
        gio::File::for_path(&hit.path)
    }
}

fn app_chooser_accepted(response: gtk::ResponseType) -> bool {
    matches!(response, gtk::ResponseType::Ok | gtk::ResponseType::Accept)
}

fn shared_file_content_type(files: &[gio::File]) -> Option<String> {
    let mut shared: Option<String> = None;
    for file in files {
        let info = file
            .query_info(
                "standard::content-type",
                gio::FileQueryInfoFlags::NONE,
                None::<&gio::Cancellable>,
            )
            .ok()?;
        let content_type = info.content_type()?.to_string();
        if let Some(existing) = &shared {
            if existing != &content_type {
                return None;
            }
        } else {
            shared = Some(content_type);
        }
    }
    shared
}

fn copy_destination(directory: &std::path::Path, source: &std::path::Path) -> PathBuf {
    let base = directory.join(source.file_name().unwrap_or_default());
    if !base.exists() {
        return base;
    }
    let stem = source
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .unwrap_or_else(|| "item".to_string());
    let extension = source
        .extension()
        .map(|extension| format!(".{}", extension.to_string_lossy()))
        .unwrap_or_default();
    for index in 1.. {
        let suffix = if index == 1 {
            " (copy)".to_string()
        } else {
            format!(" (copy {index})")
        };
        let candidate = directory.join(format!("{stem}{suffix}{extension}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!()
}

fn copy_recursive(source: &std::path::Path, destination: &std::path::Path) -> std::io::Result<()> {
    let metadata = std::fs::symlink_metadata(source)?;
    if metadata.file_type().is_symlink() {
        let target = std::fs::read_link(source)?;
        std::os::unix::fs::symlink(target, destination)?;
    } else if metadata.is_dir() {
        std::fs::create_dir_all(destination)?;
        for entry in std::fs::read_dir(source)? {
            let entry = entry?;
            copy_recursive(&entry.path(), &destination.join(entry.file_name()))?;
        }
    } else {
        std::fs::copy(source, destination)?;
    }
    Ok(())
}

fn remove_path(path: &std::path::Path) -> std::io::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

fn restore_from_trash(original: &Path) -> Result<(), String> {
    if std::fs::symlink_metadata(original).is_ok() {
        return Err("the original path already exists".to_string());
    }
    let trashed = find_trashed_file(original)?;
    if let Some(parent) = original.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("could not recreate its folder: {error}"))?;
    }
    let destination = gio::File::for_path(original);
    trashed
        .move_(
            &destination,
            gio::FileCopyFlags::NONE,
            None::<&gio::Cancellable>,
            None,
        )
        .map_err(|error| format!("could not move it out of Trash: {error}"))
}

fn find_trashed_file(original: &Path) -> Result<gio::File, String> {
    let root = gio::File::for_uri("trash:///");
    let enumerator = root
        .enumerate_children(
            "standard::name,trash::orig-path,trash::deletion-date",
            gio::FileQueryInfoFlags::NONE,
            None::<&gio::Cancellable>,
        )
        .map_err(|error| format!("could not inspect Trash: {error}"))?;
    let mut best: Option<(String, gio::File)> = None;
    for info in enumerator {
        let info = info.map_err(|error| format!("could not read Trash: {error}"))?;
        let Some(original_path) = info.attribute_byte_string("trash::orig-path") else {
            continue;
        };
        if Path::new(original_path.as_str()) != original {
            continue;
        }
        let deletion_date = info
            .attribute_string("trash::deletion-date")
            .map(|value| value.to_string())
            .unwrap_or_default();
        if best.as_ref().is_none_or(|(date, _)| deletion_date >= *date) {
            let trashed = root.resolve_relative_path(info.name());
            best = Some((deletion_date, trashed));
        }
    }
    best.map(|(_, file)| file)
        .ok_or_else(|| "could not find it in Trash".to_string())
}

fn operation_has_conflicts(request: &OperationRequest) -> bool {
    request.sources.iter().any(|source| {
        let Some(name) = source.file_name() else {
            return false;
        };
        if source.parent() == Some(request.destination.as_path()) {
            return false;
        }
        request.destination.join(name).exists()
    })
}

struct OperationProgress<'a> {
    sender: &'a Sender<OperationEvent>,
    total: usize,
    completed: usize,
}

impl OperationProgress<'_> {
    fn advance(&mut self, path: &std::path::Path, count: usize) {
        self.completed = (self.completed + count).min(self.total);
        let current = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| path.display().to_string());
        let _ = self.sender.send(OperationEvent::Progress {
            completed: self.completed,
            total: self.total,
            current,
        });
    }
}

fn count_operation_path(path: &std::path::Path) -> usize {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return 1;
    };
    if metadata.is_dir() {
        1 + std::fs::read_dir(path)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|entry| count_operation_path(&entry.path()))
                    .sum::<usize>()
            })
            .unwrap_or(0)
    } else {
        1
    }
}

fn copy_tree_operation(
    source: &std::path::Path,
    destination: &std::path::Path,
    cancel: &AtomicBool,
    progress: &mut OperationProgress<'_>,
) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Cancelled".to_string());
    }
    let metadata = std::fs::symlink_metadata(source)
        .map_err(|error| format!("{}: {error}", source.display()))?;
    if metadata.file_type().is_symlink() {
        let target =
            std::fs::read_link(source).map_err(|error| format!("{}: {error}", source.display()))?;
        std::os::unix::fs::symlink(target, destination)
            .map_err(|error| format!("{}: {error}", destination.display()))?;
        progress.advance(source, 1);
    } else if metadata.is_dir() {
        std::fs::create_dir_all(destination)
            .map_err(|error| format!("{}: {error}", destination.display()))?;
        progress.advance(source, 1);
        let entries =
            std::fs::read_dir(source).map_err(|error| format!("{}: {error}", source.display()))?;
        for entry in entries {
            let entry = entry.map_err(|error| format!("{}: {error}", source.display()))?;
            copy_tree_operation(
                &entry.path(),
                &destination.join(entry.file_name()),
                cancel,
                progress,
            )?;
        }
    } else {
        std::fs::copy(source, destination)
            .map_err(|error| format!("{}: {error}", source.display()))?;
        progress.advance(source, 1);
    }
    Ok(())
}

fn move_operation(
    source: &std::path::Path,
    destination: &std::path::Path,
    cancel: &AtomicBool,
    progress: &mut OperationProgress<'_>,
) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Cancelled".to_string());
    }
    if std::fs::rename(source, destination).is_ok() {
        let count = count_operation_path(source);
        progress.advance(source, count);
        return Ok(());
    }
    copy_tree_operation(source, destination, cancel, progress)?;
    remove_path(source).map_err(|error| format!("{}: {error}", source.display()))
}

fn remote_operation_has_conflicts(request: &RemoteOperationRequest) -> bool {
    let destination = gio::File::for_uri(&request.destination);
    request.sources.iter().any(|source_uri| {
        let source = gio::File::for_uri(source_uri);
        let Some(name) = source.basename() else {
            return false;
        };
        if source
            .parent()
            .map(|parent| parent.uri().to_string())
            .as_deref()
            == Some(request.destination.as_str())
        {
            return false;
        }
        destination
            .child(name)
            .query_exists(None::<&gio::Cancellable>)
    })
}

fn count_gio_path(file: &gio::File, cancellable: &gio::Cancellable) -> usize {
    if file.query_file_type(gio::FileQueryInfoFlags::NONE, Some(cancellable))
        != gio::FileType::Directory
    {
        return 1;
    }
    let mut total = 1;
    if let Ok(enumerator) = file.enumerate_children(
        "standard::name,standard::type",
        gio::FileQueryInfoFlags::NONE,
        Some(cancellable),
    ) {
        while let Ok(Some(info)) = enumerator.next_file(Some(cancellable)) {
            total += count_gio_path(&enumerator.child(&info), cancellable);
        }
    }
    total
}

fn remote_copy_destination(directory: &gio::File, source: &gio::File) -> gio::File {
    let base = source.basename().unwrap_or_else(|| PathBuf::from("item"));
    let candidate = directory.child(&base);
    if !candidate.query_exists(None::<&gio::Cancellable>) {
        return candidate;
    }
    let stem = base
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .unwrap_or_else(|| "item".to_string());
    let extension = base
        .extension()
        .map(|extension| format!(".{}", extension.to_string_lossy()))
        .unwrap_or_default();
    for index in 1.. {
        let suffix = if index == 1 {
            " (copy)".to_string()
        } else {
            format!(" (copy {index})")
        };
        let candidate = directory.child(format!("{stem}{suffix}{extension}"));
        if !candidate.query_exists(None::<&gio::Cancellable>) {
            return candidate;
        }
    }
    unreachable!()
}

fn delete_gio_tree(file: &gio::File, cancellable: &gio::Cancellable) -> Result<(), String> {
    if file.query_file_type(gio::FileQueryInfoFlags::NONE, Some(cancellable))
        == gio::FileType::Directory
    {
        let enumerator = file
            .enumerate_children(
                "standard::name,standard::type",
                gio::FileQueryInfoFlags::NONE,
                Some(cancellable),
            )
            .map_err(|error| format!("{}: {error}", file.uri()))?;
        while let Some(info) = enumerator
            .next_file(Some(cancellable))
            .map_err(|error| format!("{}: {error}", file.uri()))?
        {
            delete_gio_tree(&enumerator.child(&info), cancellable)?;
        }
    }
    file.delete(Some(cancellable))
        .map_err(|error| format!("{}: {error}", file.uri()))
}

fn copy_gio_tree(
    source: &gio::File,
    destination: &gio::File,
    cancel: &AtomicBool,
    cancellable: &gio::Cancellable,
    progress: &mut OperationProgress<'_>,
) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) || cancellable.is_cancelled() {
        return Err("Cancelled".to_string());
    }
    let file_type = source.query_file_type(gio::FileQueryInfoFlags::NONE, Some(cancellable));
    if file_type == gio::FileType::Directory {
        destination
            .make_directory_with_parents(Some(cancellable))
            .map_err(|error| format!("{}: {error}", destination.uri()))?;
        progress.advance(&source.basename().unwrap_or_default(), 1);
        let enumerator = source
            .enumerate_children(
                "standard::name,standard::type",
                gio::FileQueryInfoFlags::NONE,
                Some(cancellable),
            )
            .map_err(|error| format!("{}: {error}", source.uri()))?;
        while let Some(info) = enumerator
            .next_file(Some(cancellable))
            .map_err(|error| format!("{}: {error}", source.uri()))?
        {
            copy_gio_tree(
                &enumerator.child(&info),
                &destination.child(info.name()),
                cancel,
                cancellable,
                progress,
            )?;
        }
    } else {
        source
            .copy(
                destination,
                gio::FileCopyFlags::NONE,
                Some(cancellable),
                None,
            )
            .map_err(|error| format!("{}: {error}", source.uri()))?;
        progress.advance(&source.basename().unwrap_or_default(), 1);
    }
    Ok(())
}

fn move_gio_file(
    source: &gio::File,
    destination: &gio::File,
    cancel: &AtomicBool,
    cancellable: &gio::Cancellable,
    progress: &mut OperationProgress<'_>,
) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) || cancellable.is_cancelled() {
        return Err("Cancelled".to_string());
    }
    if source
        .move_(
            destination,
            gio::FileCopyFlags::NONE,
            Some(cancellable),
            None,
        )
        .is_ok()
    {
        progress.advance(
            &source.basename().unwrap_or_default(),
            count_gio_path(source, cancellable),
        );
        return Ok(());
    }
    copy_gio_tree(source, destination, cancel, cancellable, progress)?;
    delete_gio_tree(source, cancellable)
}

fn run_job(
    job: OperationJob,
    cancel: Arc<AtomicBool>,
    gio_cancel: gio::Cancellable,
    sender: Sender<OperationEvent>,
) {
    match job {
        OperationJob::Local(request) => run_operation(request, cancel, sender),
        OperationJob::Remote(request) => run_remote_operation(request, cancel, gio_cancel, sender),
    }
}

fn run_remote_operation(
    request: RemoteOperationRequest,
    cancel: Arc<AtomicBool>,
    gio_cancel: gio::Cancellable,
    sender: Sender<OperationEvent>,
) {
    let destination = gio::File::for_uri(&request.destination);
    let sources: Vec<gio::File> = request
        .sources
        .iter()
        .map(|uri| gio::File::for_uri(uri))
        .collect();
    let total = sources
        .iter()
        .map(|source| count_gio_path(source, &gio_cancel))
        .sum::<usize>();
    let mut progress = OperationProgress {
        sender: &sender,
        total,
        completed: 0,
    };
    let mut copied = 0usize;
    let mut moved = 0usize;
    let mut skipped = 0usize;
    let mut errors = Vec::new();
    let mut cancelled = false;

    for source in &sources {
        if cancel.load(Ordering::Relaxed) || gio_cancel.is_cancelled() {
            cancelled = true;
            break;
        }
        if !source.query_exists(Some(&gio_cancel)) {
            errors.push(format!("{} no longer exists", source.uri()));
            continue;
        }
        let is_directory = source.query_file_type(gio::FileQueryInfoFlags::NONE, Some(&gio_cancel))
            == gio::FileType::Directory;
        let destination_uri = request.destination.trim_end_matches('/').to_string();
        let source_uri = source.uri().trim_end_matches('/').to_string();
        if is_directory && destination_uri.starts_with(&format!("{source_uri}/")) {
            errors.push(format!("{} is inside itself", source.uri()));
            continue;
        }
        let Some(name) = source.basename() else {
            continue;
        };
        let source_parent = source.parent().map(|parent| parent.uri().to_string());
        if request.cut && source_parent.as_deref() == Some(request.destination.as_str()) {
            skipped += 1;
            progress.advance(&name, count_gio_path(source, &gio_cancel));
            continue;
        }
        let mut destination_child = destination.child(&name);
        if destination_child.query_exists(Some(&gio_cancel)) {
            if !request.cut && source_parent.as_deref() == Some(request.destination.as_str()) {
                destination_child = remote_copy_destination(&destination, source);
            } else {
                match request.policy {
                    ConflictPolicy::Replace => {
                        if let Err(error) = delete_gio_tree(&destination_child, &gio_cancel) {
                            errors.push(error);
                            continue;
                        }
                    }
                    ConflictPolicy::Skip => {
                        skipped += 1;
                        progress.advance(&name, count_gio_path(source, &gio_cancel));
                        continue;
                    }
                    ConflictPolicy::KeepBoth => {
                        destination_child = remote_copy_destination(&destination, source);
                    }
                }
            }
        }
        let result = if request.cut {
            move_gio_file(
                source,
                &destination_child,
                &cancel,
                &gio_cancel,
                &mut progress,
            )
        } else {
            copy_gio_tree(
                source,
                &destination_child,
                &cancel,
                &gio_cancel,
                &mut progress,
            )
        };
        match result {
            Ok(()) => {
                if request.cut {
                    moved += 1;
                } else {
                    copied += 1;
                }
            }
            Err(error) => {
                if cancel.load(Ordering::Relaxed) || gio_cancel.is_cancelled() {
                    cancelled = true;
                    break;
                }
                errors.push(error);
            }
        }
    }

    let _ = sender.send(OperationEvent::Finished {
        copied,
        moved,
        skipped,
        errors,
        cancelled,
        undo: None,
    });
}

fn run_operation(
    request: OperationRequest,
    cancel: Arc<AtomicBool>,
    sender: Sender<OperationEvent>,
) {
    let total = request
        .sources
        .iter()
        .map(|source| count_operation_path(source))
        .sum::<usize>();
    let mut progress = OperationProgress {
        sender: &sender,
        total,
        completed: 0,
    };
    let mut copied = 0usize;
    let mut moved = 0usize;
    let mut skipped = 0usize;
    let mut errors = Vec::new();
    let mut cancelled = false;
    let mut undo_paths: Vec<PathBuf> = Vec::new();
    let mut undo_moves: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut overwrote = false;

    for source in &request.sources {
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }
        if !source.exists() {
            errors.push(format!("{} no longer exists", source.display()));
            continue;
        }
        if source.is_dir() && request.destination.starts_with(source) {
            errors.push(format!("{} is inside itself", source.display()));
            continue;
        }
        let Some(name) = source.file_name() else {
            continue;
        };
        if request.cut && source.parent() == Some(request.destination.as_path()) {
            skipped += 1;
            progress.advance(source, count_operation_path(source));
            continue;
        }
        let mut destination = request.destination.join(name);
        if destination.exists() {
            if !request.cut && source.parent() == Some(request.destination.as_path()) {
                destination = copy_destination(&request.destination, source);
            } else {
                match request.policy {
                    ConflictPolicy::Replace => {
                        overwrote = true;
                        if let Err(error) = remove_path(&destination) {
                            errors.push(format!("{}: {error}", destination.display()));
                            continue;
                        }
                    }
                    ConflictPolicy::Skip => {
                        skipped += 1;
                        progress.advance(source, count_operation_path(source));
                        continue;
                    }
                    ConflictPolicy::KeepBoth => {
                        destination = copy_destination(&request.destination, source);
                    }
                }
            }
        }
        let result = if request.cut {
            move_operation(source, &destination, &cancel, &mut progress)
        } else {
            copy_tree_operation(source, &destination, &cancel, &mut progress)
        };
        match result {
            Ok(()) => {
                if request.cut {
                    moved += 1;
                    undo_moves.push((source.clone(), destination.clone()));
                } else {
                    copied += 1;
                    undo_paths.push(destination.clone());
                }
            }
            Err(error) => {
                if cancel.load(Ordering::Relaxed) {
                    cancelled = true;
                    break;
                }
                errors.push(format!("{}: {error}", source.display()));
            }
        }
    }

    let undo = if overwrote {
        None
    } else if !undo_moves.is_empty() {
        Some(UndoEntry::Move { pairs: undo_moves })
    } else if !undo_paths.is_empty() {
        Some(UndoEntry::Copy { paths: undo_paths })
    } else {
        None
    };
    let _ = sender.send(OperationEvent::Finished {
        copied,
        moved,
        skipped,
        errors,
        cancelled,
        undo,
    });
}

fn is_office_kind(kind: &str) -> bool {
    matches!(
        kind,
        "DOCX document" | "ODT document" | "XLSX spreadsheet" | "DOC document"
    )
}

fn convert_office_to_pdf(source: &std::path::Path) -> Result<PathBuf, String> {
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let output_directory = glib::user_cache_dir()
        .join("vela")
        .join("office")
        .join(format!("{}-{timestamp}", std::process::id()));
    std::fs::create_dir_all(&output_directory)
        .map_err(|error| format!("Could not create conversion directory: {error}"))?;

    let output = if let Some(libreoffice) =
        find_in_path("libreoffice").or_else(|| find_in_path("soffice"))
    {
        std::process::Command::new(libreoffice)
            .arg("--headless")
            .arg("--convert-to")
            .arg("pdf")
            .arg("--outdir")
            .arg(&output_directory)
            .arg(source)
            .output()
            .map_err(|error| format!("Could not run LibreOffice: {error}"))?
    } else if let Some(flatpak) = find_in_path("flatpak") {
        let installed = std::process::Command::new(&flatpak)
            .args(["info", "org.libreoffice.LibreOffice"])
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        if !installed {
            return Err("LibreOffice is not installed".to_string());
        }
        std::process::Command::new(&flatpak)
            .arg("run")
            .arg("org.libreoffice.LibreOffice")
            .arg("--headless")
            .arg("--convert-to")
            .arg("pdf")
            .arg("--outdir")
            .arg(&output_directory)
            .arg(source)
            .output()
            .map_err(|error| format!("Could not run LibreOffice: {error}"))?
    } else {
        return Err("LibreOffice is not available".to_string());
    };

    if !output.status.success() {
        return Err(format!(
            "LibreOffice conversion failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    let mut pdf = None;
    let entries = std::fs::read_dir(&output_directory)
        .map_err(|error| format!("Could not read conversion directory: {error}"))?;
    for entry in entries.filter_map(Result::ok) {
        if entry.path().extension().and_then(|ext| ext.to_str()) == Some("pdf") {
            pdf = Some(entry.path());
            break;
        }
    }
    pdf.ok_or_else(|| "LibreOffice did not produce a PDF".to_string())
}

fn is_sagitta_kind(kind: &str) -> bool {
    matches!(
        kind,
        "Text file"
            | "Markdown document"
            | "HTML document"
            | "JSON file"
            | "YAML file"
            | "TOML file"
            | "Rust source"
            | "Python source"
            | "Shell script"
            | "JavaScript source"
            | "TypeScript source"
            | "CSS stylesheet"
            | "XML file"
            | "Log file"
            | "File"
    )
}

fn find_sagitta() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("VELA_SAGITTA") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    if let Some(path) = find_in_path("sagitta") {
        return Some(path);
    }
    let home = glib::home_dir();
    for candidate in [
        home.join(".local/appimages/sagitta.appimage"),
        home.join("Applications/sagitta.appimage"),
    ] {
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    for directory in [home.join(".local/appimages"), home.join("Applications")] {
        let Ok(entries) = std::fs::read_dir(directory) else {
            continue;
        };
        let mut matches: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.is_file()
                    && path
                        .file_name()
                        .map(|name| {
                            name.to_string_lossy()
                                .to_ascii_lowercase()
                                .contains("sagitta")
                        })
                        .unwrap_or(false)
            })
            .collect();
        matches.sort();
        if let Some(path) = matches.into_iter().next() {
            return Some(path);
        }
    }
    None
}

fn find_in_path(program: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    for directory in std::env::split_paths(&paths) {
        let candidate = directory.join(program);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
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
            std::env::temp_dir().join(format!("vela-fileops-test-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn bundled_sweet_overlays_cover_known_variants() {
        for theme in [
            "Sweet",
            "Sweet-Ambar",
            "Sweet-Ambar-Blue",
            "Sweet-Ambar-Blue-Dark",
            "Sweet-Dark",
            "Sweet-mars",
            "Space-dark",
        ] {
            assert!(bundled_theme(theme, true).is_some(), "{theme} dark");
        }
        assert!(bundled_theme("Sweet", false).is_some());
        assert!(bundled_theme("Sweet-Dark", false).is_some());
        assert!(bundled_theme("Not-A-Sweet-Theme", true).is_none());
    }

    #[test]
    fn theme_directory_overlays_use_requested_mode_then_fallback() {
        let root = temp_fixture();
        let theme_root = root.join("themes");
        let overlay_dir = theme_root.join("Sweet-Test").join("libadwaita");
        std::fs::create_dir_all(&overlay_dir).unwrap();
        let dark = overlay_dir.join("dark.css");
        let light = overlay_dir.join("light.css");
        std::fs::write(&dark, "/* dark */").unwrap();
        std::fs::write(&light, "/* light */").unwrap();

        let theme_dirs = vec![theme_root];
        assert_eq!(
            find_theme_directory_overlay_in(&theme_dirs, "Sweet-Test", true),
            Some((dark.clone(), true))
        );
        assert_eq!(
            find_theme_directory_overlay_in(&theme_dirs, "Sweet-Test", false),
            Some((light, false))
        );
        std::fs::remove_file(overlay_dir.join("light.css")).unwrap();
        assert_eq!(
            find_theme_directory_overlay_in(&theme_dirs, "Sweet-Test", false),
            Some((dark, true))
        );
        assert!(find_theme_directory_overlay_in(&theme_dirs, "../Sweet-Test", false).is_none());

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn collects_media_files_recursively_for_pictor() {
        let root = temp_fixture();
        let nested = root.join("album");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(root.join("one.mp3"), b"audio").unwrap();
        std::fs::write(root.join("cover.jpg"), b"image").unwrap();
        std::fs::write(root.join("notes.txt"), b"text").unwrap();
        std::fs::write(nested.join("two.flac"), b"audio").unwrap();
        let files = collect_media_files(&[root.clone()]);
        assert_eq!(files, vec![nested.join("two.flac"), root.join("one.mp3"),]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn breadcrumbs_use_home_for_the_home_tree_and_file_system_elsewhere() {
        let home = Path::new("/var/home/jonathon");
        let crumbs = breadcrumb_targets(Path::new("/var/home/jonathon/Music/Albums"), home);
        assert_eq!(
            crumbs
                .iter()
                .map(|(label, _)| label.as_str())
                .collect::<Vec<_>>(),
            vec!["Home", "Music", "Albums"]
        );
        assert_eq!(crumbs[1].1, Path::new("/var/home/jonathon/Music"));
        assert_eq!(crumbs[2].1, Path::new("/var/home/jonathon/Music/Albums"));

        let crumbs = breadcrumb_targets(Path::new("/etc/nginx"), home);
        assert_eq!(
            crumbs
                .iter()
                .map(|(label, _)| label.as_str())
                .collect::<Vec<_>>(),
            vec!["File System", "etc", "nginx"]
        );
    }

    #[test]
    fn sorts_by_name_size_and_modified_with_direction() {
        fn entry(name: &str, is_dir: bool, size: u64, modified: i64) -> FileEntry {
            FileEntry {
                file: gio::File::for_path(name),
                name: name.to_string(),
                is_dir,
                is_hidden: false,
                detail: String::new(),
                size: String::new(),
                modified: String::new(),
                size_bytes: size,
                modified_unix: modified,
                icon: None,
                is_image: false,
            }
        }

        let mut entries = vec![
            entry("Folder", true, 0, 5),
            entry("alpha.txt", false, 100, 10),
            entry("beta.bin", false, 300, 30),
        ];
        sort_entries(&mut entries, false, SortColumn::Modified, true);
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["beta.bin", "alpha.txt", "Folder"]
        );

        sort_entries(&mut entries, true, SortColumn::Modified, true);
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Folder", "beta.bin", "alpha.txt"]
        );

        sort_entries(&mut entries, false, SortColumn::Size, false);
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Folder", "alpha.txt", "beta.bin"]
        );

        let mut grouped = vec![
            entry(".config", true, 0, 1),
            entry("Music", true, 0, 2),
            entry(".bashrc", false, 10, 3),
            entry("notes.txt", false, 20, 4),
        ];
        for entry in &mut grouped {
            entry.is_hidden = entry.name.starts_with('.');
        }
        sort_entries(&mut grouped, true, SortColumn::Name, false);
        assert_eq!(
            grouped
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Music", ".config", "notes.txt", ".bashrc"]
        );
    }

    #[test]
    fn open_with_dialog_accepts_gtk_ok_and_accept_responses() {
        assert!(app_chooser_accepted(gtk::ResponseType::Ok));
        assert!(app_chooser_accepted(gtk::ResponseType::Accept));
        assert!(!app_chooser_accepted(gtk::ResponseType::Cancel));
    }

    #[test]
    fn open_with_default_requires_a_shared_content_type() {
        let root = temp_fixture();
        let first = root.join("first.txt");
        let second = root.join("second.txt");
        let third = root.join("third.pdf");
        std::fs::write(&first, "one").unwrap();
        std::fs::write(&second, "two").unwrap();
        std::fs::write(&third, b"%PDF-1.4\n").unwrap();
        let files: Vec<gio::File> = [&first, &second, &third]
            .into_iter()
            .map(gio::File::for_path)
            .collect();
        let text_type = files[0]
            .query_info(
                "standard::content-type",
                gio::FileQueryInfoFlags::NONE,
                None::<&gio::Cancellable>,
            )
            .unwrap()
            .content_type()
            .unwrap()
            .to_string();
        assert_eq!(shared_file_content_type(&files[0..2]), Some(text_type));
        assert_eq!(shared_file_content_type(&files), None);
        assert_eq!(shared_file_content_type(&[]), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn copy_destination_avoids_existing_names() {
        let root = temp_fixture();
        let source = root.join("notes.txt");
        std::fs::write(&source, "one").unwrap();
        let first = copy_destination(&root, &source);
        assert_eq!(first.file_name().unwrap(), "notes (copy).txt");
        std::fs::write(&first, "two").unwrap();
        let second = copy_destination(&root, &source);
        assert_eq!(second.file_name().unwrap(), "notes (copy 2).txt");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn trash_restore_recovers_a_directory() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            glib::user_cache_dir().join(format!("vela-trash-undo-{}-{nonce}", std::process::id()));
        let nested = root.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("note.txt"), "keep me").unwrap();

        // Headless CI runners may not have GVfs's trash backend.
        if gio::File::for_uri("trash:///")
            .enumerate_children(
                "standard::name",
                gio::FileQueryInfoFlags::NONE,
                None::<&gio::Cancellable>,
            )
            .is_err()
        {
            std::fs::remove_dir_all(&root).unwrap();
            return;
        }
        if gio::File::for_path(&root)
            .trash(gio::Cancellable::NONE)
            .is_err()
        {
            std::fs::remove_dir_all(&root).unwrap();
            return;
        }
        assert!(!root.exists());

        restore_from_trash(&root).unwrap();
        assert_eq!(
            std::fs::read_to_string(nested.join("note.txt")).unwrap(),
            "keep me"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn nextcloud_fields_build_webdav_uris() {
        assert_eq!(
            build_nextcloud_uri("https://cloud.example.test", "jonathon", "", ""),
            "davs://jonathon@cloud.example.test/remote.php/dav/files/jonathon/"
        );
        assert_eq!(
            build_nextcloud_uri("cloud.example.test/nextcloud", "jonathon", "", "Docs"),
            "davs://jonathon@cloud.example.test/nextcloud/remote.php/dav/files/jonathon/Docs/"
        );
    }

    #[test]
    fn file_clipboard_payloads_use_standard_gnome_formats() {
        let items = vec!["file:///tmp/one".to_string(), "file:///tmp/two".to_string()];
        assert_eq!(
            file_uri_list_payload(&items),
            "file:///tmp/one\r\nfile:///tmp/two\r\n"
        );
        assert_eq!(
            gnome_copied_files_payload(&items, false),
            "copy\nfile:///tmp/one\nfile:///tmp/two"
        );
        assert_eq!(
            gnome_copied_files_payload(&items, true),
            "cut\nfile:///tmp/one\nfile:///tmp/two"
        );
    }

    #[test]
    fn external_file_clipboard_payloads_are_parsed_for_paste() {
        let gnome =
            "copy\r\nfile:///tmp/one%20two\r\nfile:///tmp/three\r\nfile:///tmp/one%20two\r\n";
        let parsed = parse_gnome_copied_files_payload(gnome).unwrap();
        assert!(!parsed.cut);
        assert_eq!(
            parsed.items,
            vec!["file:///tmp/one%20two", "file:///tmp/three"]
        );
        assert_eq!(
            gio::File::for_uri(&parsed.items[0]).path().unwrap(),
            PathBuf::from("/tmp/one two")
        );

        let cut = parse_gnome_copied_files_payload("cut\nfile:///tmp/folder/\n").unwrap();
        assert!(cut.cut);
        assert_eq!(cut.items, vec!["file:///tmp/folder"]);

        let uri_list = parse_uri_list_payload(
            "# comment\r\nfile:///tmp/a%20b\r\nhttps://example.test/x\r\nrelative\r\nfile:///tmp/c\r\n",
        )
        .unwrap();
        assert_eq!(
            uri_list,
            FileClipboard {
                items: vec!["file:///tmp/a%20b".to_string(), "file:///tmp/c".to_string()],
                cut: false,
            }
        );
        assert!(parse_uri_list_payload("https://example.test/x\nrelative/path\n").is_none());
        assert!(parse_gnome_copied_files_payload("copy\nhttps://example.test/x\n").is_none());
        assert_eq!(
            clipboard_file_payload(
                "x-special/gnome-copied-files",
                "cut\nfile:///tmp/cut%20copy\n"
            ),
            Some(FileClipboard {
                items: vec!["file:///tmp/cut%20copy".to_string()],
                cut: true,
            })
        );
    }

    #[test]
    fn thumbnails_are_loaded_only_for_local_images() {
        fn entry(file: gio::File, is_dir: bool, is_image: bool) -> FileEntry {
            FileEntry {
                file,
                name: String::new(),
                is_dir,
                is_hidden: false,
                detail: String::new(),
                size: String::new(),
                modified: String::new(),
                size_bytes: 10,
                modified_unix: 20,
                icon: None,
                is_image,
            }
        }

        let local = entry(gio::File::for_path("/tmp/photo.jpg"), false, true);
        let key = entry_thumbnail_key(&local).unwrap();
        assert_eq!(key.path, PathBuf::from("/tmp/photo.jpg"));
        assert_eq!(key.size_bytes, 10);
        assert_eq!(key.modified_unix, 20);
        assert!(
            entry_thumbnail_key(&entry(
                gio::File::for_uri("sftp://example.test/photo.jpg"),
                false,
                true,
            ))
            .is_none()
        );
        assert!(
            entry_thumbnail_key(&entry(gio::File::for_path("/tmp/note.txt"), false, false))
                .is_none()
        );
        assert!(
            entry_thumbnail_key(&entry(gio::File::for_path("/tmp/album"), true, false)).is_none()
        );
    }

    #[test]
    fn decodes_image_thumbnails_at_scaled_size() {
        let root = temp_fixture();
        let source = root.join("source.png");
        let pixbuf =
            gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 400, 200)
                .unwrap();
        let png = pixbuf.save_to_bufferv("png", &[]).unwrap();
        std::fs::write(&source, png).unwrap();
        let thumbnail = glib::MainContext::default()
            .block_on(decode_image_thumbnail(&source))
            .unwrap();
        assert_eq!((thumbnail.width(), thumbnail.height()), (128, 64));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn plain_file_paths_are_published_for_terminals_and_editors() {
        let items = vec![
            "file:///tmp/one".to_string(),
            "file:///tmp/a%20b".to_string(),
            "https://example.test/file".to_string(),
        ];
        assert_eq!(
            plain_paths_payload(&items),
            "/tmp/one\n/tmp/a b\nhttps://example.test/file"
        );
    }

    #[test]
    fn new_document_formats_handle_names_and_executable_scripts() {
        assert_eq!(
            document_file_name("foo", NewDocumentFormat::Text),
            "foo.txt"
        );
        assert_eq!(
            document_file_name("foo.md", NewDocumentFormat::Text),
            "foo.md"
        );
        assert_eq!(document_file_name("foo", NewDocumentFormat::None), "foo");
        let root = temp_fixture();
        let script = unique_named_destination(&root, "run.sh");
        create_document_file(&script, NewDocumentFormat::Shell).unwrap();
        let mode = std::fs::metadata(&script).unwrap().permissions().mode();
        assert_eq!(mode & 0o111, 0o111);
        assert_eq!(
            unique_named_destination(&root, "run.sh"),
            root.join("run (1).sh")
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn connection_fields_build_sftp_uris() {
        assert_eq!(
            build_connection_uri("sftp", "192.168.1.20", "jonathon", "22", "/home/jonathon"),
            "sftp://jonathon@192.168.1.20:22/home/jonathon"
        );
        assert_eq!(
            build_connection_uri("sftp", "server.local", "", "", ""),
            "sftp://server.local"
        );
        assert_eq!(
            build_connection_uri("sftp", "server.local", "user", "", "My Files"),
            "sftp://user@server.local/My%20Files"
        );
        assert_eq!(
            build_connection_uri("sftp", "sftp://user@other@example.test/x", "", "", ""),
            "sftp://user@other@example.test/x"
        );
    }

    #[test]
    fn network_schemes_use_the_mount_path() {
        assert!(needs_network_mount("sftp://user@host/home/user"));
        assert!(needs_network_mount("smb://server/share"));
        assert!(!needs_network_mount("file:///tmp"));
        assert!(!needs_network_mount("computer:///"));
    }

    #[test]
    fn remote_worker_copies_and_tracks_gio_paths() {
        let root = temp_fixture();
        let source = root.join("remote-source.txt");
        let destination = root.join("remote-destination");
        std::fs::create_dir_all(&destination).unwrap();
        std::fs::write(&source, "gio").unwrap();
        let request = RemoteOperationRequest {
            sources: vec![gio::File::for_path(&source).uri().to_string()],
            destination: gio::File::for_path(&destination).uri().to_string(),
            cut: false,
            consume_clipboard: false,
            policy: ConflictPolicy::KeepBoth,
        };
        let (sender, receiver) = std::sync::mpsc::channel();
        run_remote_operation(
            request,
            Arc::new(AtomicBool::new(false)),
            gio::Cancellable::new(),
            sender,
        );
        let mut copied = 0;
        for event in receiver {
            if let OperationEvent::Finished { copied: count, .. } = event {
                copied = count;
            }
        }
        assert_eq!(copied, 1);
        assert_eq!(
            std::fs::read_to_string(destination.join("remote-source.txt")).unwrap(),
            "gio"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn queued_operation_copies_and_reports_completion() {
        let root = temp_fixture();
        let source = root.join("source.txt");
        let destination = root.join("destination");
        std::fs::create_dir_all(&destination).unwrap();
        std::fs::write(&source, "queued").unwrap();
        let request = OperationRequest {
            sources: vec![source],
            destination: destination.clone(),
            cut: false,
            consume_clipboard: false,
            policy: ConflictPolicy::KeepBoth,
        };
        let (sender, receiver) = std::sync::mpsc::channel();
        run_operation(request, Arc::new(AtomicBool::new(false)), sender);
        let mut copied = 0;
        for event in receiver {
            if let OperationEvent::Finished { copied: count, .. } = event {
                copied = count;
            }
        }
        assert_eq!(copied, 1);
        assert_eq!(
            std::fs::read_to_string(destination.join("source.txt")).unwrap(),
            "queued"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn copy_recursive_copies_a_directory_tree() {
        let root = temp_fixture();
        let source = root.join("source");
        std::fs::create_dir_all(source.join("nested")).unwrap();
        std::fs::write(source.join("top.txt"), "top").unwrap();
        std::fs::write(source.join("nested").join("child.txt"), "child").unwrap();
        let destination = root.join("destination");
        copy_recursive(&source, &destination).unwrap();
        assert_eq!(
            std::fs::read_to_string(destination.join("top.txt")).unwrap(),
            "top"
        );
        assert_eq!(
            std::fs::read_to_string(destination.join("nested").join("child.txt")).unwrap(),
            "child"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn archive_kind_recognizes_tar_and_zip_names() {
        for name in [
            "Boston.tar.xz",
            "icons.txz",
            "theme.tar.gz",
            "theme.tgz",
            "theme.tar.bz2",
            "theme.tbz2",
            "theme.tar.zst",
            "theme.tzst",
            "theme.tar",
            "THEME.ZIP",
        ] {
            let kind = archive_kind_for_path(Path::new(name)).unwrap();
            if name.eq_ignore_ascii_case("THEME.ZIP") {
                assert_eq!(kind, ArchiveKind::Zip);
            } else {
                assert_eq!(kind, ArchiveKind::Tar, "{name}");
            }
        }
        assert_eq!(archive_kind_for_path(Path::new("notes.txt")), None);
        assert_eq!(archive_kind_for_path(Path::new("theme.tar.lz")), None);
    }

    #[test]
    fn extracts_tar_xz_next_to_the_archive() {
        let root = temp_fixture();
        let source = root.join("source");
        std::fs::create_dir_all(source.join("Boston")).unwrap();
        std::fs::write(source.join("Boston").join("index.theme"), "icons").unwrap();
        let archive = root.join("Boston.tar.xz");
        let status = std::process::Command::new("tar")
            .arg("-cJf")
            .arg(&archive)
            .arg("-C")
            .arg(&source)
            .arg("Boston")
            .status()
            .unwrap();
        assert!(status.success());
        std::fs::remove_dir_all(&source).unwrap();

        let output = extraction_command(&archive, ArchiveKind::Tar)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            std::fs::read_to_string(root.join("Boston").join("index.theme")).unwrap(),
            "icons"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn parses_archive_top_level_names() {
        assert_eq!(
            parse_archive_top_level_names(
                "./Boston/index.theme\n./Boston/icons/a.svg\nREADME.txt\n/absolute/file\n"
            ),
            vec![
                "Boston".to_string(),
                "README.txt".to_string(),
                "absolute".to_string()
            ]
        );
    }

    #[test]
    fn selects_the_single_extracted_folder() {
        let root = temp_fixture();
        std::fs::create_dir_all(root.join("Boston")).unwrap();
        let archive = root.join("Boston.tar.xz");
        assert_eq!(
            extraction_selection(&archive, &["Boston".to_string(), "readme.txt".to_string()]),
            Some(root.join("Boston"))
        );
        std::fs::create_dir_all(root.join("Other")).unwrap();
        assert_eq!(
            extraction_selection(&archive, &["Boston".to_string(), "Other".to_string()]),
            None
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn drop_payloads_extract_local_files() {
        let root = temp_fixture();
        let file = root.join("drop me.txt");
        std::fs::write(&file, b"drop test").unwrap();
        let uri = gio::File::for_path(&file).uri().to_string();

        let uri_value = glib::Value::from(format!("{uri}\r\n"));
        assert_eq!(text_drop_items(&uri_value), Some(vec![uri.clone()]));

        let path_value = glib::Value::from(file.to_string_lossy().to_string());
        assert_eq!(text_drop_items(&path_value), Some(vec![uri.clone()]));

        let file_list = gtk::gdk::FileList::from_array(&[gio::File::for_path(&file)]);
        let file_list_value = glib::Value::from(file_list);
        assert_eq!(file_list_drop_items(&file_list_value), Some(vec![uri]));

        let text_value = glib::Value::from("just some text".to_string());
        assert_eq!(text_drop_items(&text_value), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn drop_actions_move_internal_files_and_copy_otherwise() {
        assert_eq!(
            file_drop_action_for(true, false),
            gtk::gdk::DragAction::MOVE
        );
        assert_eq!(file_drop_action_for(true, true), gtk::gdk::DragAction::COPY);
        assert_eq!(
            file_drop_action_for(false, false),
            gtk::gdk::DragAction::COPY
        );
    }
}
