//! Settings from the same `PCMANFM_*` variables as the Python server, and the allowlist (`folders.json`), re-read when
//! the file changes. Same defaults, same file formats: a deployment can switch between the two servers with no edit.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use crate::security::names::DenyList;
use crate::security::paths::realpath;

pub const VERSION: &str = "2.0.2";
/// The Python version whose behaviour this server follows (its API contract).
pub const COMPAT_VERSION: &str = "0.21.0";
pub const TRASH_DIR_NAME: &str = ".pcmanfm-web-trash";
const FOLDERS_TTL: Duration = Duration::from_secs(1);

fn env_str(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn env_num<T: std::str::FromStr>(name: &str, default: T) -> T {
    match env_str(name) {
        // Python's int() fails at start-up on a bad value; so does this, instead of silently using the default.
        Some(v) => v.trim().parse().unwrap_or_else(|_| panic!("{name} must be a number, not {v:?}")),
        None => default,
    }
}

#[derive(Debug)]
pub struct Settings {
    pub config_path: PathBuf,
    pub state_dir: PathBuf,
    pub frontend_dir: PathBuf,
    pub host: String,
    pub port: u16,
    pub max_list_entries: usize,
    pub webmacdown_port: u16,
    pub allowed_hosts: HashSet<String>,
    pub deny_log: PathBuf,
    pub max_log_bytes: u64,
    pub max_walk_seconds: f64,
    pub max_find_seconds: f64,
    pub live_video_max_bytes: u64,
    /// The trash folder's parent: PCMANFM_TRASH_DIR, else the state folder.
    pub trash_parent: PathBuf,
    pub trash_days: f64,
    /// Threads for filesystem work (PCMANFM_WORKERS).
    pub workers: usize,
    pub max_write_bytes: usize,
    pub max_upload_bytes: u64,
    pub heavy_jobs: usize,
    pub heavy_wait_seconds: f64,
    pub max_preview_bytes: i64,
    pub max_archive_entries: usize,
    pub max_archive_list: usize,
    pub max_walk_entries: i64,
    /// The Disk Report's walk (R481): far larger than a search's, since it measures a whole tree.
    pub report_entries: i64,
    pub report_seconds: f64,
    pub max_checksum_bytes: u64,
    pub checksum_seconds: f64,
    pub deny: DenyList,
    /// Peers that reach the app without the login proxy and may only use the editor grant (R486).
    pub ext_only_nets: crate::security::guards::ExtOnly,
}

impl Settings {
    pub fn from_env() -> Settings {
        let here = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let state_dir = env_str("PCMANFM_STATE").map(PathBuf::from).unwrap_or_else(|| here.join("state"));
        let mut allowed: HashSet<String> = ["127.0.0.1", "localhost", "::1"].iter().map(|s| s.to_string()).collect();
        for h in env_str("PCMANFM_ALLOWED_HOSTS").unwrap_or_default().split(',') {
            let h = h.trim();
            if !h.is_empty() {
                allowed.insert(h.to_lowercase());
            }
        }
        Settings {
            config_path: env_str("PCMANFM_CONFIG").map(PathBuf::from).unwrap_or_else(|| here.join("config/folders.json")),
            deny_log: env_str("PCMANFM_DENY_LOG")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| state_dir.join("logs/denied.log")),
            // The frontend is index.html and icons/ in this same repository (the API contract did not change).
            frontend_dir: env_str("PCMANFM_FRONTEND_DIR").map(PathBuf::from).unwrap_or_else(|| here.clone()),
            host: env_str("PCMANFM_HOST").unwrap_or_else(|| "127.0.0.1".into()),
            port: env_num("PCMANFM_PORT", 9530),
            max_list_entries: env_num("PCMANFM_MAX_LIST_ENTRIES", 5000),
            webmacdown_port: env_num("PCMANFM_WEBMACDOWN_PORT", 9561),
            allowed_hosts: allowed,
            max_log_bytes: env_num::<u64>("PCMANFM_MAX_LOG_MB", 16) * 1024 * 1024,
            max_walk_seconds: env_num("PCMANFM_MAX_WALK_SECONDS", 8.0),
            max_find_seconds: env_num("PCMANFM_MAX_FIND_SECONDS", 60.0),
            live_video_max_bytes: env_num::<u64>("PCMANFM_LIVE_VIDEO_MAX_MB", 40) * 1024 * 1024,
            trash_parent: env_str("PCMANFM_TRASH_DIR").filter(|s| !s.is_empty()).map(PathBuf::from).unwrap_or_else(|| state_dir.clone()),
            trash_days: env_num("PCMANFM_TRASH_DAYS", 30.0),
            workers: env_num::<usize>("PCMANFM_WORKERS", 32).max(1),
            max_write_bytes: env_num("PCMANFM_MAX_WRITE_BYTES", 8 * 1024 * 1024),
            max_upload_bytes: env_num::<u64>("PCMANFM_MAX_UPLOAD_MB", 102400) * 1024 * 1024,
            heavy_jobs: env_num::<usize>("PCMANFM_HEAVY_JOBS", 3).max(1),
            heavy_wait_seconds: env_num("PCMANFM_HEAVY_WAIT_SECONDS", 2.0),
            max_archive_entries: env_num("PCMANFM_MAX_ARCHIVE_ENTRIES", 100000),
            max_archive_list: env_num("PCMANFM_MAX_ARCHIVE_LIST", 2000),
            max_preview_bytes: env_num("PCMANFM_MAX_PREVIEW_BYTES", 2 * 1024 * 1024),
            max_walk_entries: env_num("PCMANFM_MAX_WALK_ENTRIES", 50000),
            report_entries: env_num("PCMANFM_REPORT_ENTRIES", 5_000_000),
            report_seconds: env_num("PCMANFM_REPORT_SECONDS", 120.0),
            max_checksum_bytes: env_num::<u64>("PCMANFM_MAX_CHECKSUM_MB", 8192) * 1024 * 1024,
            checksum_seconds: env_num("PCMANFM_CHECKSUM_SECONDS", 300.0),
            deny: DenyList::from_env(),
            ext_only_nets: crate::security::guards::ext_only_nets_from_env(),
            state_dir,
        }
    }

    pub fn redact_path(&self) -> PathBuf {
        self.state_dir.join("redact.json")
    }
}

/// One allowlist entry. `path` is resolved (symlinks followed) when the file is read, as in Python.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub path: PathBuf,
    pub label: String,
    pub read: bool,
    pub write: bool,
    pub delete: bool,
    pub moves: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Perm {
    Read,
    Write,
    Delete,
    Move,
}

impl Perm {
    pub fn name(self) -> &'static str {
        match self {
            Perm::Read => "read",
            Perm::Write => "write",
            Perm::Delete => "delete",
            Perm::Move => "move",
        }
    }
}

impl Entry {
    pub fn grants(&self, perm: Perm) -> bool {
        match perm {
            Perm::Read => self.read,
            Perm::Write => self.write,
            Perm::Delete => self.delete,
            Perm::Move => self.moves,
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({"path": self.path.to_string_lossy(), "label": self.label, "read": self.read,
                           "write": self.write, "delete": self.delete, "move": self.moves})
    }
}

/// The allowlist plus the same rows sorted deepest first, as text, for prefix matching.
#[derive(Debug, Default)]
pub struct Folders {
    pub entries: Vec<Entry>,
    /// (path text, path text + "/", index into entries), deepest first (stable, like Python's sorted()).
    pub by_depth: Vec<(String, String, usize)>,
}

impl Folders {
    pub(crate) fn new(entries: Vec<Entry>) -> Folders {
        let mut idx: Vec<usize> = (0..entries.len()).collect();
        idx.sort_by_key(|&i| std::cmp::Reverse(entries[i].path.components().count()));
        let by_depth = idx
            .into_iter()
            .map(|i| {
                let text = entries[i].path.to_string_lossy().into_owned();
                let prefix = format!("{}/", text.trim_end_matches('/'));
                (text, prefix, i)
            })
            .collect();
        Folders { entries, by_depth }
    }

    fn matches(text: &str, exact: &str, prefix: &str) -> bool {
        text == exact || text.starts_with(prefix)
    }

    /// Deepest entry containing `resolved`: its permissions win.
    pub fn match_entry(&self, resolved: &Path) -> Option<&Entry> {
        let text = resolved.to_string_lossy();
        self.by_depth.iter().find(|(e, p, _)| Self::matches(&text, e, p)).map(|(_, _, i)| &self.entries[*i])
    }

    /// Outermost entry containing `resolved`: names are checked relative to it.
    pub fn outermost(&self, resolved: &Path) -> Option<&Entry> {
        let text = resolved.to_string_lossy();
        self.by_depth.iter().rev().find(|(e, p, _)| Self::matches(&text, e, p)).map(|(_, _, i)| &self.entries[*i])
    }
}

/// What says the file changed: its mtime alone missed an edit in the same tick of a coarse clock, and a file
/// replaced by rename with its old mtime kept.
type Stamp = (SystemTime, u64, u64);

struct Cache {
    stamp: Option<Stamp>,
    checked: Option<Instant>,
    folders: std::sync::Arc<Folders>,
}

/// The allowlist, re-read only when the file's mtime changes, stat'ed at most once a second.
pub struct FolderSource {
    path: PathBuf,
    cache: Mutex<Cache>,
}

impl FolderSource {
    pub fn new(path: PathBuf) -> FolderSource {
        FolderSource { path, cache: Mutex::new(Cache { stamp: None, checked: None, folders: Default::default() }) }
    }

    pub fn get(&self) -> std::sync::Arc<Folders> {
        let mut c = self.cache.lock().unwrap();
        if c.stamp.is_some() && c.checked.is_some_and(|t| t.elapsed() < FOLDERS_TTL) {
            return c.folders.clone();
        }
        c.checked = Some(Instant::now());
        use std::os::unix::fs::MetadataExt;
        let Ok(mtime) = std::fs::metadata(&self.path).and_then(|m| Ok((m.modified()?, m.len(), m.ino()))) else {
            // No file: grant nothing (Python returns an empty tuple, and re-checks next time).
            c.stamp = None;
            c.folders = Default::default();
            return c.folders.clone();
        };
        if c.stamp != Some(mtime) {
            match load(&self.path) {
                Ok(entries) => {
                    c.folders = std::sync::Arc::new(Folders::new(entries));
                    c.stamp = Some(mtime);
                }
                // A config caught half-written must not take every request down: keep the last good allowlist.
                Err(why) => eprintln!("folders.json is unreadable ({why}); keeping the previous allowlist"),
            }
        }
        c.folders.clone()
    }
}

fn load(path: &Path) -> Result<Vec<Entry>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let raw: serde_json::Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let items = raw.as_array().ok_or("not a list")?;
    let truthy = |v: Option<&serde_json::Value>| match v {
        None | Some(serde_json::Value::Null) => false,
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(serde_json::Value::String(s)) => !s.is_empty(),
        Some(serde_json::Value::Array(a)) => !a.is_empty(),
        Some(serde_json::Value::Object(o)) => !o.is_empty(),
    };
    let mut out = Vec::new();
    for item in items {
        let obj = item.as_object().ok_or("an entry is not an object")?;
        let p = obj.get("path").and_then(|v| v.as_str()).ok_or("an entry has no path")?;
        let p = Path::new(p);
        if !p.is_absolute() {
            continue;
        }
        let resolved = realpath(p).map_err(|e| e.to_string())?;
        let label = match obj.get("label") {
            Some(v) if truthy(Some(v)) => v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()),
            // The name as written in the file, not of what it resolves to (Python: `p.name`).
            _ => p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        };
        let delete = truthy(obj.get("delete"));
        // "move" defaults to "delete": where things can be deleted they can always be moved out.
        let moves = if obj.contains_key("move") { truthy(obj.get("move")) } else { delete };
        out.push(Entry { label, read: truthy(obj.get("read")), write: truthy(obj.get("write")), delete, moves,
                         path: resolved });
    }
    Ok(out)
}
