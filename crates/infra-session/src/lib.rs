//! Driven-port adapter (hexagonal infrastructure ring): persists user
//! preferences to a JSON file on disk (`~/.harxes/config.json` by default).

use std::fs;
use std::path::{Path, PathBuf};

use harxes_core_domain::ports::{
    ConfigStoreError, ConfigStorePort, HarxesConfig, SessionRecord, SessionStoreError,
    SessionStorePort,
};

/// Stores configuration as pretty-printed JSON at `<config_dir>/config.json`.
#[derive(Debug, Clone)]
pub struct JsonConfigStore {
    config_dir: PathBuf,
}

impl JsonConfigStore {
    pub fn new(config_dir: impl Into<PathBuf>) -> Self {
        Self {
            config_dir: config_dir.into(),
        }
    }

    fn config_path(&self) -> PathBuf {
        self.config_dir.join("config.json")
    }
}

impl ConfigStorePort for JsonConfigStore {
    fn load(&self) -> HarxesConfig {
        let path = self.config_path();
        match fs::read_to_string(&path) {
            Ok(raw) => match serde_json::from_str(&raw) {
                Ok(cfg) => cfg,
                Err(e) => {
                    // Never let a later save() silently clobber a file the
                    // user wrote: move the broken file aside first.
                    let aside = path.with_extension("json.bad");
                    let _ = fs::rename(&path, &aside);
                    eprintln!(
                        "harxes: config.json did not parse ({e}); moved to {}",
                        aside.display()
                    );
                    HarxesConfig::default()
                }
            },
            Err(_) => HarxesConfig::default(),
        }
    }

    fn save(&self, config: &HarxesConfig) -> Result<(), ConfigStoreError> {
        let path = self.config_path();
        if let Some(parent) = Path::new(&path).parent() {
            fs::create_dir_all(parent).map_err(|e| ConfigStoreError::Io(e.to_string()))?;
        }
        let raw = serde_json::to_string_pretty(config)
            .map_err(|e| ConfigStoreError::Io(e.to_string()))?;
        fs::write(&path, raw).map_err(|e| ConfigStoreError::Io(e.to_string()))
    }
}

/// Stores agent sessions as JSON files at `<config_dir>/sessions/<id>.json`.
#[derive(Debug, Clone)]
pub struct JsonSessionStore {
    config_dir: PathBuf,
}

impl JsonSessionStore {
    pub fn new(config_dir: impl Into<PathBuf>) -> Self {
        Self {
            config_dir: config_dir.into(),
        }
    }

    fn path_for(&self, id: &str) -> PathBuf {
        // Session ids come from CLI flags and slash commands: only a safe
        // charset may touch the filesystem (no traversal).
        let safe: String = id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .take(64)
            .collect();
        self.config_dir.join("sessions").join(format!(
            "{}.json",
            if safe.is_empty() { "invalid" } else { &safe }
        ))
    }

    /// List all saved session ids (sorted by newest mtime first).
    pub fn list(&self) -> Vec<String> {
        let dir = self.config_dir.join("sessions");
        let mut out = Vec::new();
        if let Ok(rd) = fs::read_dir(&dir) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if let Some(id) = name.strip_suffix(".json") {
                    out.push(id.to_string());
                }
            }
        }
        out.sort_by(|a, b| {
            let pa = self.path_for(a);
            let pb = self.path_for(b);
            let mt_a = fs::metadata(&pa).and_then(|m| m.modified()).ok();
            let mt_b = fs::metadata(&pb).and_then(|m| m.modified()).ok();
            mt_b.cmp(&mt_a)
        });
        out
    }

    /// When the session was last saved.
    pub fn modified(&self, id: &str) -> Option<std::time::SystemTime> {
        fs::metadata(self.path_for(id)).ok()?.modified().ok()
    }

    /// Hide a session by moving it to `sessions/deleted`, so it can come back.
    pub fn delete(&self, id: &str) -> std::io::Result<()> {
        let path = self.path_for(id);
        let bin = self.config_dir.join("sessions").join("deleted");
        fs::create_dir_all(&bin)?;
        fs::rename(&path, bin.join(path.file_name().unwrap_or_default()))
    }

    /// Bring back a deleted session.
    pub fn restore(&self, id: &str) -> std::io::Result<()> {
        let path = self.path_for(id);
        let bin = self.config_dir.join("sessions").join("deleted");
        fs::rename(bin.join(path.file_name().unwrap_or_default()), &path)
    }
}

impl SessionStorePort for JsonSessionStore {
    fn save(&self, session: &SessionRecord) -> Result<(), SessionStoreError> {
        let path = self.path_for(&session.id);
        if let Some(parent) = Path::new(&path).parent() {
            fs::create_dir_all(parent).map_err(|e| SessionStoreError::Io(e.to_string()))?;
        }
        // Callers routinely pass a blank created_at; keep the original stamp
        // (or set one now) instead of blanking it on every save.
        let mut session = session.clone();
        if session.created_at.is_empty() {
            session.created_at = self
                .load(&session.id)
                .map(|r| r.created_at)
                .filter(|c| !c.is_empty())
                .unwrap_or_else(|| {
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs().to_string())
                        .unwrap_or_default()
                });
        }
        if session.title.is_none() {
            session.title = self.load(&session.id).and_then(|r| r.title);
        }
        let session = &session;
        let raw = serde_json::to_string_pretty(session)
            .map_err(|e| SessionStoreError::Io(e.to_string()))?;
        // Atomic: write a temp file, then rename, so a crash mid-write can't
        // leave a truncated session that load() would treat as absent.
        // Each save has its own temp file: a finished reply can be stored from
        // a worker while the window stores the same chat.
        static SAVES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let number = SAVES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = path.with_extension(format!("{}-{number}.tmp", std::process::id()));
        fs::write(&tmp, raw).map_err(|e| SessionStoreError::Io(e.to_string()))?;
        fs::rename(&tmp, &path).map_err(|e| SessionStoreError::Io(e.to_string()))
    }
    fn load(&self, id: &str) -> Option<SessionRecord> {
        let raw = fs::read_to_string(self.path_for(id)).ok()?;
        serde_json::from_str(&raw).ok()
    }
}

#[cfg(test)]
mod session_tests {
    use super::*;
    use harxes_core_domain::domain::value_objects::{Message, Role};
    #[test]
    fn json_session_round_trip() {
        let dir = std::env::temp_dir().join(format!("hx-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = JsonSessionStore::new(dir);
        let rec = SessionRecord {
            id: "s1".to_string(),
            created_at: String::new(),
            transcript: vec![
                Message::new(Role::System, "sys"),
                Message::new(Role::User, "hi"),
            ],
            turn_usage: vec![],
            title: None,
            workspace: None,
        };
        store.save(&rec).unwrap();
        let loaded = store.load("s1").expect("should load");
        assert_eq!(loaded.transcript.len(), 2);

        // A rename survives later saves that do not mention the title.
        let mut named = rec.clone();
        named.title = Some("Named".into());
        store.save(&named).unwrap();
        store.save(&rec).unwrap();
        assert_eq!(store.load("s1").unwrap().title.as_deref(), Some("Named"));

        store.delete("s1").unwrap();
        assert!(store.load("s1").is_none());
        assert!(!store.list().contains(&"s1".to_string()));
        store.restore("s1").unwrap();
        assert!(store.load("s1").is_some());
    }
}
