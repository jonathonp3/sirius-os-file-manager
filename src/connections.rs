use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedConnection {
    pub label: String,
    pub uri: String,
}

#[derive(Default, Serialize, Deserialize)]
struct ConnectionFile {
    connections: Vec<SavedConnection>,
}

pub struct ConnectionStore {
    path: PathBuf,
    connections: Vec<SavedConnection>,
}

impl ConnectionStore {
    pub fn load() -> Self {
        let path = glib::user_data_dir().join("vela").join("connections.json");
        let connections = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<ConnectionFile>(&text).ok())
            .map(|file| file.connections)
            .unwrap_or_default();
        Self { path, connections }
    }

    pub fn connections(&self) -> &[SavedConnection] {
        &self.connections
    }

    pub fn add(&mut self, label: String, uri: String) -> Result<(), String> {
        let uri = sanitize_uri(&uri);
        let label = if label.trim().is_empty() {
            uri.clone()
        } else {
            label.trim().to_string()
        };
        if let Some(existing) = self
            .connections
            .iter_mut()
            .find(|connection| connection.uri == uri)
        {
            existing.label = label;
        } else {
            self.connections.push(SavedConnection { label, uri });
        }
        self.save()
    }

    pub fn remove(&mut self, uri: &str) -> Result<bool, String> {
        let Some(index) = self
            .connections
            .iter()
            .position(|connection| connection.uri == uri)
        else {
            return Ok(false);
        };
        self.connections.remove(index);
        self.save()?;
        Ok(true)
    }

    fn save(&self) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let file = ConnectionFile {
            connections: self.connections.clone(),
        };
        let json = serde_json::to_string_pretty(&file).map_err(|error| error.to_string())?;
        std::fs::write(&self.path, json).map_err(|error| error.to_string())
    }
}

pub fn sanitize_uri(uri: &str) -> String {
    let Some(scheme_end) = uri.find("://") else {
        return uri.trim().to_string();
    };
    let rest = &uri[scheme_end + 3..];
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let Some(at) = authority.find('@') else {
        return uri.trim().to_string();
    };
    let userinfo = &authority[..at];
    let Some(colon) = userinfo.find(':') else {
        return uri.trim().to_string();
    };
    let user = &userinfo[..colon];
    let host = &authority[at + 1..];
    format!(
        "{}://{}@{}{}",
        &uri[..scheme_end],
        user,
        host,
        &rest[authority_end..]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_uris_do_not_keep_passwords() {
        assert_eq!(
            sanitize_uri("sftp://user:secret@example.test/home/user"),
            "sftp://user@example.test/home/user"
        );
        assert_eq!(
            sanitize_uri("sftp://user@example.test/home/user"),
            "sftp://user@example.test/home/user"
        );
    }
}
