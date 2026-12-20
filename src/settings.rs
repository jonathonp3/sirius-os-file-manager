use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub show_hidden: bool,
    pub folders_first: bool,
    pub icon_view: bool,
    pub use_search_index: bool,
    pub theme_path: Option<String>,
    pub theme_directory: Option<String>,
    pub icon_zoom: usize,
    pub list_zoom: usize,
    pub window_width: Option<i32>,
    pub window_height: Option<i32>,
    pub show_fstab_mounts: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            show_hidden: false,
            folders_first: true,
            icon_view: false,
            use_search_index: false,
            theme_path: None,
            theme_directory: None,
            icon_zoom: 3,
            list_zoom: 2,
            window_width: None,
            window_height: None,
            show_fstab_mounts: true,
        }
    }
}

impl Settings {
    pub fn load() -> Self {
        let path = glib::user_config_dir().join("vela").join("settings.json");
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let directory = glib::user_config_dir().join("vela");
        std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
        let path: PathBuf = directory.join("settings.json");
        let json = serde_json::to_string_pretty(self).map_err(|error| error.to_string())?;
        std::fs::write(path, json).map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_serde_defaults_are_stable() {
        let settings = Settings::default();
        assert!(!settings.show_hidden);
        assert!(settings.folders_first);
        assert!(!settings.icon_view);
        assert!(settings.theme_path.is_none());
        assert!(settings.theme_directory.is_none());
        assert_eq!(settings.icon_zoom, 3);
        assert_eq!(settings.list_zoom, 2);
        assert!(settings.window_width.is_none());
        assert!(settings.window_height.is_none());
        assert!(settings.show_fstab_mounts);
        let parsed: Settings = serde_json::from_str("{}").unwrap();
        assert!(parsed.folders_first);
    }
}
