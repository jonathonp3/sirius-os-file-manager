use std::cmp::Ordering;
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
        let insert_at = self
            .bookmarks
            .iter()
            .position(|bookmark| natural_label_cmp(&label, &bookmark.label) == Ordering::Less)
            .unwrap_or(self.bookmarks.len());
        self.bookmarks.insert(insert_at, Bookmark { label, uri });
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

    pub fn reorder(
        &mut self,
        source_uri: &str,
        target_uri: &str,
        after: bool,
    ) -> Result<bool, String> {
        if source_uri == target_uri {
            return Ok(false);
        }
        let Some(source_index) = self
            .bookmarks
            .iter()
            .position(|bookmark| bookmark.uri == source_uri)
        else {
            return Ok(false);
        };
        let bookmark = self.bookmarks.remove(source_index);
        let Some(target_index) = self
            .bookmarks
            .iter()
            .position(|bookmark| bookmark.uri == target_uri)
        else {
            self.bookmarks.insert(source_index, bookmark);
            return Ok(false);
        };
        let insert_at = if after {
            target_index + 1
        } else {
            target_index
        };
        self.bookmarks.insert(insert_at, bookmark);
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

fn natural_label_cmp(left: &str, right: &str) -> Ordering {
    let left = left.to_lowercase();
    let right = right.to_lowercase();
    let mut left_chars = left.chars().peekable();
    let mut right_chars = right.chars().peekable();
    loop {
        match (left_chars.peek().copied(), right_chars.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(left_char), Some(right_char))
                if left_char.is_ascii_digit() && right_char.is_ascii_digit() =>
            {
                let left_number = take_digits(&mut left_chars);
                let right_number = take_digits(&mut right_chars);
                let left_number = left_number.trim_start_matches('0');
                let right_number = right_number.trim_start_matches('0');
                let ordering = left_number
                    .len()
                    .cmp(&right_number.len())
                    .then_with(|| left_number.cmp(right_number));
                if ordering != Ordering::Equal {
                    return ordering;
                }
            }
            (Some(left_char), Some(right_char)) => {
                if left_char != right_char {
                    return left_char.cmp(&right_char);
                }
                left_chars.next();
                right_chars.next();
            }
        }
    }
}

fn take_digits(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> String {
    let mut digits = String::new();
    while let Some(character) = chars.peek().copied() {
        if !character.is_ascii_digit() {
            break;
        }
        digits.push(character);
        chars.next();
    }
    digits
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
        store
            .add("Two".to_string(), "file:///home/two".to_string())
            .unwrap();
        assert!(
            store
                .reorder("file:///home/two", "file:///home/test", false)
                .unwrap()
        );
        assert_eq!(store.bookmarks()[0].uri, "file:///home/two");
        assert!(store.remove("file:///home/test").unwrap());
        assert!(store.remove("file:///home/two").unwrap());
        assert!(store.bookmarks().is_empty());
        let _ = std::fs::remove_file(&store.path);
    }

    #[test]
    fn bookmarks_are_inserted_in_natural_label_order() {
        let mut store = BookmarkStore {
            path: std::env::temp_dir().join(format!(
                "vela-bookmarks-natural-test-{}.json",
                std::process::id()
            )),
            bookmarks: Vec::new(),
        };
        for (label, uri) in [
            ("Zeta", "file:///zeta"),
            ("alpha", "file:///alpha"),
            ("Folder 10", "file:///folder-10"),
            ("Folder 2", "file:///folder-2"),
        ] {
            store.add(label.to_string(), uri.to_string()).unwrap();
        }
        let labels: Vec<&str> = store
            .bookmarks()
            .iter()
            .map(|bookmark| bookmark.label.as_str())
            .collect();
        assert_eq!(labels, ["alpha", "Folder 2", "Folder 10", "Zeta"]);
        let _ = std::fs::remove_file(&store.path);
    }
}
