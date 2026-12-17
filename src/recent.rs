//! Recently opened projects, persisted as JSON in the user's config directory.

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

const MAX_ENTRIES: usize = 10;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecentEntry {
    pub name: String,
    pub path: PathBuf,
}

/// Most recent first. `file` is `None` when no config directory is known (nothing persisted).
pub struct RecentProjects {
    file: Option<PathBuf>,
    pub entries: Vec<RecentEntry>,
}

/// `%APPDATA%\simple-labeler\recent.json` on Windows,
/// `$XDG_CONFIG_HOME/simple-labeler/recent.json` or `~/.config/simple-labeler/recent.json` elsewhere.
fn default_file() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
    }?;
    Some(base.join("simple-labeler").join("recent.json"))
}

impl RecentProjects {
    pub fn load_default() -> Self {
        match default_file() {
            Some(f) => Self::load(f),
            None => Self {
                file: None,
                entries: Vec::new(),
            },
        }
    }

    /// Missing or unreadable file → empty list. A corrupt file is rewritten as an empty list.
    pub fn load(file: PathBuf) -> Self {
        let Ok(bytes) = std::fs::read(&file) else {
            return Self {
                file: Some(file),
                entries: Vec::new(),
            };
        };
        match serde_json::from_slice::<Vec<RecentEntry>>(&bytes) {
            Ok(entries) => Self {
                file: Some(file),
                entries,
            },
            Err(_) => {
                let r = Self {
                    file: Some(file),
                    entries: Vec::new(),
                };
                // Best effort: if rewriting fails, the next touch/remove retries.
                let _ = r.save();
                r
            }
        }
    }

    fn save(&self) -> Result<()> {
        let Some(file) = &self.file else {
            return Ok(());
        };
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(file, serde_json::to_vec_pretty(&self.entries)?)?;
        Ok(())
    }

    /// Move (or insert) `path` to the front and persist.
    pub fn touch(&mut self, name: &str, path: &Path) -> Result<()> {
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        self.entries.retain(|e| e.path != path);
        self.entries.insert(
            0,
            RecentEntry {
                name: name.to_owned(),
                path,
            },
        );
        self.entries.truncate(MAX_ENTRIES);
        self.save()
    }

    /// Drop an entry from the list (the project folder is untouched) and persist.
    pub fn remove(&mut self, path: &Path) -> Result<()> {
        self.entries.retain(|e| e.path != path);
        self.save()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touch_orders_dedupes_caps_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("cfg").join("recent.json");
        let mut r = RecentProjects::load(file.clone());
        assert!(r.entries.is_empty());
        for i in 0..12 {
            r.touch(&format!("p{i}"), &dir.path().join(format!("p{i}")))
                .unwrap();
        }
        r.touch("p5", &dir.path().join("p5")).unwrap();
        let names: Vec<_> = r.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            ["p5", "p11", "p10", "p9", "p8", "p7", "p6", "p4", "p3", "p2"]
        );

        r.remove(&dir.path().join("p11")).unwrap();
        let reloaded = RecentProjects::load(file);
        assert_eq!(reloaded.entries, r.entries);
        assert_eq!(reloaded.entries.len(), 9);
    }

    #[test]
    fn corrupt_file_loads_empty() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("recent.json");
        std::fs::write(&file, b"{not json").unwrap();
        assert!(RecentProjects::load(file.clone()).entries.is_empty());
        let rewritten: Vec<RecentEntry> =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert!(rewritten.is_empty());
    }
}
