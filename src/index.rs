use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use walkdir::WalkDir;

use crate::search::{extract_text, kind_for_path};

pub struct SearchIndex {
    connection: Connection,
}

pub struct IndexedDocument {
    pub path: PathBuf,
    pub name: String,
    pub parent: String,
    pub kind: String,
    pub size: u64,
    pub modified: u64,
    pub content: String,
}

impl SearchIndex {
    fn cache_path() -> PathBuf {
        glib::user_cache_dir()
            .join("vela")
            .join("search-index.sqlite")
    }

    pub fn open() -> Result<Self, String> {
        let directory = glib::user_cache_dir().join("vela");
        fs::create_dir_all(&directory)
            .map_err(|error| format!("Could not create cache directory: {error}"))?;
        let connection = Connection::open(Self::cache_path())
            .map_err(|error| format!("Could not open search index: {error}"))?;
        connection
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 CREATE TABLE IF NOT EXISTS indexed_files (
                     path TEXT PRIMARY KEY,
                     name TEXT NOT NULL,
                     parent TEXT NOT NULL,
                     kind TEXT NOT NULL,
                     size INTEGER NOT NULL,
                     modified INTEGER NOT NULL
                 );
                 CREATE VIRTUAL TABLE IF NOT EXISTS indexed_content USING fts5(
                     path UNINDEXED,
                     content,
                     tokenize = 'unicode61'
                 );",
            )
            .map_err(|error| format!("Could not initialize search index: {error}"))?;
        Ok(Self { connection })
    }

    /// Open an existing index without creating or updating anything. Agent
    /// searches use this path so a tool call cannot rebuild or mutate Vela's
    /// search cache.
    pub fn open_read_only() -> Result<Self, String> {
        let path = Self::cache_path();
        if !path.is_file() {
            return Err("Vela's search index has not been built yet".to_string());
        }
        let connection = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|error| format!("Could not open search index read-only: {error}"))?;
        let has_content: Option<i64> = connection
            .query_row(
                "SELECT 1 FROM sqlite_master
                 WHERE type = 'table' AND name = 'indexed_content'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| format!("Could not inspect search index: {error}"))?;
        if has_content.is_none() {
            return Err("Vela's search index is not initialized".to_string());
        }
        let has_files: Option<i64> = connection
            .query_row(
                "SELECT 1 FROM sqlite_master
                 WHERE type = 'table' AND name = 'indexed_files'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| format!("Could not inspect search index: {error}"))?;
        if has_files.is_none() {
            return Err("Vela's search index is not initialized".to_string());
        }
        Ok(Self { connection })
    }

    pub fn update(
        &mut self,
        root: &Path,
        max_file_size: u64,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(usize),
    ) -> Result<(), String> {
        let mut seen = HashSet::new();
        let mut scanned = 0usize;
        let mut cancelled = false;
        let transaction = self
            .connection
            .transaction()
            .map_err(|error| format!("Could not start index update: {error}"))?;

        let entries = WalkDir::new(root)
            .follow_links(false)
            .into_iter()
            .filter_entry(|entry| !is_hidden(entry.path()));

        for entry in entries.filter_map(Result::ok) {
            if cancel.load(Ordering::Relaxed) {
                cancelled = true;
                break;
            }
            if !entry.file_type().is_file() {
                continue;
            }
            scanned += 1;
            if scanned % 100 == 0 {
                progress(scanned);
            }
            let path = entry.path();
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if metadata.len() > max_file_size {
                continue;
            }
            let modified = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|duration| duration.as_secs())
                .unwrap_or(0);
            let size = metadata.len();
            seen.insert(path.to_path_buf());
            let path_text = path.to_string_lossy().to_string();
            let existing: Option<(i64, i64)> = transaction
                .query_row(
                    "SELECT size, modified FROM indexed_files WHERE path = ?1",
                    params![path_text],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(|error| format!("Could not read index entry: {error}"))?;
            if existing == Some((size as i64, modified as i64)) {
                continue;
            }

            match extract_text(path) {
                Ok(Some(text)) => {
                    let name = path
                        .file_name()
                        .map(|name| name.to_string_lossy().to_string())
                        .unwrap_or_else(|| path.display().to_string());
                    let parent = path
                        .parent()
                        .map(|parent| parent.display().to_string())
                        .unwrap_or_default();
                    let kind = kind_for_path(path);
                    transaction
                        .execute(
                            "INSERT INTO indexed_files(path, name, parent, kind, size, modified)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                             ON CONFLICT(path) DO UPDATE SET
                                 name = excluded.name,
                                 parent = excluded.parent,
                                 kind = excluded.kind,
                                 size = excluded.size,
                                 modified = excluded.modified",
                            params![path_text, name, parent, kind, size as i64, modified as i64],
                        )
                        .map_err(|error| format!("Could not update file index: {error}"))?;
                    transaction
                        .execute(
                            "DELETE FROM indexed_content WHERE path = ?1",
                            params![path_text],
                        )
                        .map_err(|error| format!("Could not clear indexed text: {error}"))?;
                    transaction
                        .execute(
                            "INSERT INTO indexed_content(path, content) VALUES (?1, ?2)",
                            params![path_text, text],
                        )
                        .map_err(|error| format!("Could not store indexed text: {error}"))?;
                }
                Ok(None) | Err(_) => {
                    transaction
                        .execute(
                            "DELETE FROM indexed_files WHERE path = ?1",
                            params![path_text],
                        )
                        .map_err(|error| format!("Could not remove file index entry: {error}"))?;
                    transaction
                        .execute(
                            "DELETE FROM indexed_content WHERE path = ?1",
                            params![path_text],
                        )
                        .map_err(|error| format!("Could not remove indexed text: {error}"))?;
                }
            }
        }

        if !cancelled {
            let mut statement = transaction
                .prepare("SELECT path FROM indexed_files")
                .map_err(|error| format!("Could not inspect index entries: {error}"))?;
            let paths: Vec<String> = statement
                .query_map([], |row| row.get(0))
                .map_err(|error| format!("Could not read index entries: {error}"))?
                .filter_map(Result::ok)
                .collect();
            drop(statement);
            for old in paths {
                let old_path = PathBuf::from(&old);
                if old_path.starts_with(root) && !seen.contains(&old_path) {
                    transaction
                        .execute("DELETE FROM indexed_files WHERE path = ?1", params![old])
                        .map_err(|error| format!("Could not remove stale index entry: {error}"))?;
                    transaction
                        .execute("DELETE FROM indexed_content WHERE path = ?1", params![old])
                        .map_err(|error| format!("Could not remove stale indexed text: {error}"))?;
                }
            }
        }

        transaction
            .commit()
            .map_err(|error| format!("Could not commit index update: {error}"))?;
        Ok(())
    }

    pub fn search(&self, query: &str) -> Result<Vec<IndexedDocument>, String> {
        let fts_query = format!("\"{}\"", query.replace('"', "\"\""));
        let mut statement = self
            .connection
            .prepare(
                "SELECT f.path, f.name, f.parent, f.kind, f.size, f.modified, c.content
                 FROM indexed_content c
                 JOIN indexed_files f ON f.path = c.path
                 WHERE c.content MATCH ?1",
            )
            .map_err(|error| format!("Could not prepare indexed search: {error}"))?;
        let rows = statement
            .query_map(params![fts_query], |row| {
                Ok(IndexedDocument {
                    path: PathBuf::from(row.get::<_, String>(0)?),
                    name: row.get(1)?,
                    parent: row.get(2)?,
                    kind: row.get(3)?,
                    size: row.get::<_, i64>(4)? as u64,
                    modified: row.get::<_, i64>(5)? as u64,
                    content: row.get(6)?,
                })
            })
            .map_err(|error| format!("Could not search index: {error}"))?;
        Ok(rows.filter_map(Result::ok).collect())
    }
}

fn is_hidden(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with('.'))
}
