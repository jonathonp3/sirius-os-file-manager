use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

#[derive(Default, Serialize, Deserialize)]
struct StoredLabels {
    files: BTreeMap<String, Vec<String>>,
}

pub struct Labels {
    path: PathBuf,
    files: BTreeMap<String, Vec<String>>,
}

impl Labels {
    pub fn load() -> Self {
        let path = glib::user_data_dir().join("vela").join("labels.json");
        let files = fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<StoredLabels>(&text).ok())
            .map(|stored| stored.files)
            .unwrap_or_default();
        Self { path, files }
    }

    pub fn labels_for(&self, path: &Path) -> Vec<String> {
        let key = path.to_string_lossy();
        self.files.get(key.as_ref()).cloned().unwrap_or_default()
    }

    pub fn set_labels_many(&mut self, updates: &[(PathBuf, Vec<String>)]) -> Result<(), String> {
        let mut syncs = Vec::with_capacity(updates.len());
        for (path, labels) in updates {
            let (before, after) = self.apply_labels(path, labels.clone());
            syncs.push((path.clone(), before, after));
        }
        self.save()?;
        for (path, before, after) in syncs {
            sync_desktop_tags(&path, &before, &after);
        }
        Ok(())
    }

    pub fn search_map(&self) -> BTreeMap<PathBuf, Vec<String>> {
        self.files
            .iter()
            .map(|(path, labels)| (PathBuf::from(path), labels.clone()))
            .collect()
    }

    fn save(&self) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("Could not create label storage: {error}"))?;
        }
        let stored = StoredLabels {
            files: self.files.clone(),
        };
        let text = serde_json::to_string_pretty(&stored)
            .map_err(|error| format!("Could not serialize labels: {error}"))?;
        fs::write(&self.path, text).map_err(|error| format!("Could not save labels: {error}"))
    }

    fn apply_labels(&mut self, path: &Path, labels: Vec<String>) -> (Vec<String>, Vec<String>) {
        let key = path.to_string_lossy().to_string();
        let before = self.labels_for(path);
        let after = normalize_labels(labels);
        if after.is_empty() {
            self.files.remove(&key);
        } else {
            self.files.insert(key, after.clone());
        }
        (before, after)
    }
}

fn sync_desktop_tags(path: &Path, before: &[String], after: &[String]) {
    let path = path.to_string_lossy();
    for label in before {
        if !after
            .iter()
            .any(|new_label| new_label.eq_ignore_ascii_case(label))
        {
            let _ = Command::new("localsearch")
                .arg("tag")
                .arg(path.as_ref())
                .arg("-d")
                .arg(label)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
    for label in after {
        if !before
            .iter()
            .any(|old_label| old_label.eq_ignore_ascii_case(label))
        {
            let _ = Command::new("localsearch")
                .arg("tag")
                .arg(path.as_ref())
                .arg("-a")
                .arg(label)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

pub fn parse_label_text(text: &str) -> Vec<String> {
    normalize_labels(
        text.split(',')
            .map(|label| label.trim().to_string())
            .collect(),
    )
}

fn normalize_labels(labels: Vec<String>) -> Vec<String> {
    let mut normalized = BTreeSet::new();
    for label in labels {
        let label = label.trim();
        if !label.is_empty() {
            normalized.insert(label.to_string());
        }
    }
    normalized.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_normalizes_labels() {
        assert_eq!(
            parse_label_text(" work, urgent, work , ,"),
            vec!["urgent".to_string(), "work".to_string()]
        );
    }
}
