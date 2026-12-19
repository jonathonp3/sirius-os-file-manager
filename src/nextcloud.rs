use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct SyncFolder {
    pub label: String,
    pub path: PathBuf,
}

pub fn sync_folders() -> Vec<SyncFolder> {
    let home = glib::home_dir();
    let mut configs = vec![
        glib::user_config_dir()
            .join("Nextcloud")
            .join("nextcloud.cfg"),
        home.join(".config/Nextcloud/nextcloud.cfg"),
        home.join(".var/app/com.nextcloud.desktopclient.nextcloud/config/Nextcloud/nextcloud.cfg"),
    ];
    configs.sort();
    configs.dedup();

    let mut folders = Vec::new();
    let mut seen = BTreeSet::new();
    for config in configs {
        collect_from_config(&config, &mut folders, &mut seen);
    }
    folders.sort_by(|a, b| a.label.cmp(&b.label));
    folders
}

fn collect_from_config(config: &Path, folders: &mut Vec<SyncFolder>, seen: &mut BTreeSet<PathBuf>) {
    let Ok(text) = std::fs::read_to_string(config) else {
        return;
    };
    let mut urls: BTreeMap<String, String> = BTreeMap::new();
    let mut local_paths: Vec<(String, PathBuf)> = Vec::new();
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let parts: Vec<&str> = key.split('\\').collect();
        let Some(account) = parts.first() else {
            continue;
        };
        if parts.last() == Some(&"url") {
            urls.insert((*account).to_string(), value.trim().to_string());
        } else if parts.last() == Some(&"localPath") {
            let path = PathBuf::from(value.trim());
            if path.is_dir() {
                local_paths.push(((*account).to_string(), path));
            }
        }
    }
    for (account, path) in local_paths {
        if !seen.insert(path.clone()) {
            continue;
        }
        let folder_name = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "Nextcloud".to_string());
        let host = urls.get(&account).and_then(|url| url_host(url));
        let label = if folder_name.eq_ignore_ascii_case("nextcloud") {
            host.map(|host| format!("Nextcloud — {host}"))
                .unwrap_or_else(|| "Nextcloud".to_string())
        } else {
            format!("Nextcloud — {folder_name}")
        };
        folders.push(SyncFolder { label, path });
    }
}

fn url_host(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let host = rest.split('/').next()?.trim();
    if host.is_empty() {
        None
    } else {
        Some(host.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_hosts_from_nextcloud_urls() {
        assert_eq!(
            url_host("https://cloud.example.test/nextcloud").as_deref(),
            Some("cloud.example.test")
        );
        assert!(url_host("invalid").is_none());
    }
}
