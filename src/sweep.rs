//! The sweeper (R490): leftovers of requests that never finished, and the trash's retention.
//!
//! - At start-up no request is running, so `upload-tmp` and `extract-tmp` are emptied whole: an upload or an extraction
//!   cut off by a crash or an out-of-memory kill left its spool file (up to the upload limit) there for good.
//! - Every hour, entries there older than a day go, and trash slots past `PCMANFM_TRASH_DAYS` are removed (they were
//!   pruned only when someone opened the trash).

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crate::app::App;

const EVERY: Duration = Duration::from_secs(3600);
const STALE: Duration = Duration::from_secs(24 * 3600);

/// Remove the entries of `dir` last changed more than `older` ago (all of them for zero). Returns how many went.
pub fn clear_dir(dir: &Path, older: Duration) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    let now = SystemTime::now();
    let mut n = 0;
    for e in rd.flatten() {
        let Ok(m) = e.path().symlink_metadata() else { continue };
        let age = m.modified().ok().and_then(|t| now.duration_since(t).ok()).unwrap_or_default();
        if age < older {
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
        loop {
            let a = app.clone();
            let _ = tokio::task::spawn_blocking(move || sweep(&a, older)).await;
            older = STALE;
            tokio::time::sleep(EVERY).await;
        }
    });
}
