use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Bookmark {
    pub label: String,
    pub uri: String,
}

#[derive(Default, Serialize, Deserialize)]
struct BookmarkFile {
    bookmarks: Vec<Bookmark>,
}

pub struct BookmarkStore {
    path: PathBuf,
    bookmarks: Vec<Bookmark>,
}

impl BookmarkStore {
    pub fn load() -> Self {
        let path = glib::user_data_dir().join("vela").join("bookmarks.json");
        let bookmarks = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<BookmarkFile>(&text).ok())
            .map(|file| file.bookmarks)
            .unwrap_or_default();
        Self { path, bookmarks }
    }

    pub fn bookmarks(&self) -> &[Bookmark] {
        &self.bookmarks
    }

    pub fn add(&mut self, label: String, uri: String) -> Result<bool, String> {
        if self.bookmarks.iter().any(|bookmark| bookmark.uri == uri) {
            return Ok(false);
        }
        let label = if label.trim().is_empty() {
            uri.clone()
        } else {
            label.trim().to_string()
        };
        self.bookmarks.push(Bookmark { label, uri });
        self.save()?;
        Ok(true)
    }

    pub fn remove(&mut self, uri: &str) -> Result<bool, String> {
        let Some(index) = self
            .bookmarks
            .iter()
            .position(|bookmark| bookmark.uri == uri)
        else {
            return Ok(false);
        };
        self.bookmarks.remove(index);
        self.save()?;
        Ok(true)
    }

    fn save(&self) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let file = BookmarkFile {
            bookmarks: self.bookmarks.clone(),
        };
        let json = serde_json::to_string_pretty(&file).map_err(|error| error.to_string())?;
        std::fs::write(&self.path, json).map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bookmarks_are_stored_and_removed_by_uri() {
        let mut store = BookmarkStore {
            path: std::env::temp_dir()
                .join(format!("vela-bookmarks-test-{}.json", std::process::id())),
            bookmarks: Vec::new(),
        };
        assert!(
            store
                .add("Home".to_string(), "file:///home/test".to_string())
                .unwrap()
        );
        assert!(
            !store
                .add("Home".to_string(), "file:///home/test".to_string())
                .unwrap()
        );
        assert_eq!(store.bookmarks().len(), 1);
        assert!(store.remove("file:///home/test").unwrap());
        assert!(store.bookmarks().is_empty());
        let _ = std::fs::remove_file(&store.path);
    }
}
