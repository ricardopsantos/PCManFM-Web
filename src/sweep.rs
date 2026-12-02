//! The sweeper (R490, R148): leftovers of requests that never finished, the trash's retention, the preview caches.
//!
//! - At start-up no request is running, so `upload-tmp` and `extract-tmp` are emptied (except the parts of an
//!   upload that can go on after a restart, R502, kept for a day): an upload or an extraction
//!   cut off by a crash or an out-of-memory kill left its spool file (up to the upload limit) there for good.
//! - Every hour, entries there older than a day go, and trash slots past `PCMANFM_TRASH_DAYS` are removed (they were
//!   pruned only when someone opened the trash).
//! - Every `PCMANFM_SWEEP_HOURS` (6; 0 = never) the converted-preview caches are pruned by last use and total size
//!   (R148, `CACHE_LIMITS`). The Rust port had dropped this, so thumbnails and converted videos grew without end.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crate::app::App;

const EVERY: Duration = Duration::from_secs(3600);
const STALE: Duration = Duration::from_secs(24 * 3600);

/// Cache folder in the state folder: (days unused, megabytes), as in 0.21 (R148).
pub const CACHE_LIMITS: &[(&str, u64, u64)] = &[
    ("thumbs", 60, 1024),
    ("video-poster", 30, 256),
    ("heic-preview", 14, 512),
    ("odf-preview", 14, 512),
    ("anydoc-preview", 14, 256),
    ("video-preview", 14, 2048),
    ("capture-dates", 365, 64),
    ("search-latest", 1, 1),
];

/// Delete the files of `dir` not used for `days` (last use is the newer of modification and access time; a cache hit
/// refreshes it, `media::touch`), then the least recently used until the folder fits in `megabytes`.
pub fn prune_cache(dir: &Path, days: u64, megabytes: u64, now: SystemTime) -> usize {
    use std::os::unix::fs::MetadataExt;
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    let mut files: Vec<(i64, u64, std::path::PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let m = e.path().symlink_metadata().ok().filter(|m| m.is_file())?;
            Some((m.mtime().max(m.atime()), m.len(), e.path()))
        })
        .collect();
    files.sort_by_key(|f| f.0);
    let now = now.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let cutoff = now - (days * 86400) as i64;
    let mut removed = 0;
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    for (used, size, path) in &files {
        if *used >= cutoff && total <= megabytes * 1024 * 1024 {
            break;
        }
        if std::fs::remove_file(path).is_ok() {
            removed += 1;
            total -= size;
        }
    }
    removed
}

pub fn prune_caches(app: &App) -> usize {
    CACHE_LIMITS.iter().map(|(name, days, mb)| prune_cache(&app.settings.state_dir.join(name), *days, *mb, SystemTime::now())).sum()
}

/// How often the caches are pruned: `PCMANFM_SWEEP_HOURS` (6), at least once a minute's worth; 0 means never.
fn cache_every() -> Option<Duration> {
    let h: f64 = std::env::var("PCMANFM_SWEEP_HOURS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(6.0);
    (h > 0.0).then(|| Duration::from_secs_f64((h * 3600.0).max(60.0)))
}

/// Remove the entries of `dir` last changed more than `older` ago (all of them for zero). Returns how many went.
pub fn clear_dir(dir: &Path, older: Duration) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    let now = SystemTime::now();
    let mut n = 0;
    for e in rd.flatten() {
        let Ok(m) = e.path().symlink_metadata() else { continue };
        let age = m.modified().ok().and_then(|t| now.duration_since(t).ok()).unwrap_or_default();
        let resumable = e.file_name().as_encoded_bytes().starts_with(b"part-");
        if age < if resumable { older.max(STALE) } else { older } {
            continue;
        }
        let gone = if m.is_dir() { std::fs::remove_dir_all(e.path()) } else { std::fs::remove_file(e.path()) };
        if gone.is_ok() {
            n += 1;
        }
    }
    n
}

/// Lock files older than `older` that nobody holds right now (a non-blocking flock succeeds). The lock is held while
/// the file is removed, so a request cannot take it in between.
pub fn clear_unheld_locks(dir: &Path, older: Duration) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    let now = SystemTime::now();
    let mut n = 0;
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().is_none_or(|x| x != "lock") {
            continue;
        }
        let Ok(m) = p.symlink_metadata() else { continue };
        let age = m.modified().ok().and_then(|t| now.duration_since(t).ok()).unwrap_or_default();
        if !m.is_file() || age < older {
            continue;
        }
        let Ok(f) = std::fs::File::open(&p) else { continue };
        if rustix::fs::flock(&f, rustix::fs::FlockOperation::NonBlockingLockExclusive).is_ok() && std::fs::remove_file(&p).is_ok() {
            n += 1;
        }
    }
    n
}

pub fn sweep(app: &App, older: Duration) {
    let n = clear_dir(&app.settings.state_dir.join("upload-tmp"), older) + clear_dir(&app.settings.trash_parent.join("extract-tmp"), older);
    // Typing-session markers of the search box: one small file per browser tab ever opened, never removed before.
    let markers = clear_dir(&app.settings.state_dir.join("search-latest"), STALE);
    // One lock file per conversion ever made (state/locks/<kind>-<sha1>.lock) and one remembered failure each
    // (state/failed): neither was ever removed. A lock nobody holds is safe to remove once stale.
    let locks = clear_unheld_locks(&app.settings.state_dir.join("locks"), STALE);
    let failed = clear_dir(&app.settings.state_dir.join("failed"), STALE);
    // One pass over the trash (it was read twice, and a delete between the two reads made `before - after` wrap).
    let expired = crate::api::trash::prune_expired(app);
    if n > 0 || expired > 0 || markers > 0 || locks > 0 || failed > 0 {
        eprintln!("sweeper: removed {n} leftover spool files, {expired} expired trash items, {markers} stale search markers, \
                   {locks} stale lock files, {failed} old failure notes");
    }
    let _ = std::fs::write(app.settings.state_dir.join("sweep-last"), format!("{:.0}", SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs_f64()));
}

pub fn start(app: Arc<App>) {
    tokio::spawn(async move {
        let mut older = Duration::ZERO;
        let caches = cache_every();
        let mut pruned: Option<std::time::Instant> = None;
        loop {
            let a = app.clone();
            let prune = caches.is_some_and(|every| pruned.is_none_or(|t| t.elapsed() >= every));
            let _ = tokio::task::spawn_blocking(move || {
                sweep(&a, older);
                if prune {
                    let n = prune_caches(&a);
                    if n > 0 {
                        eprintln!("sweeper: pruned {n} cached previews");
                    }
                }
            })
            .await;
            if prune {
                pruned = Some(std::time::Instant::now());
            }
            older = STALE;
            // Wake for whichever comes first: the hourly leftovers pass or the next cache prune.
            tokio::time::sleep(caches.map_or(EVERY, |c| c.min(EVERY))).await;
        }
    });
}
