//! What every preview route shares: the bounded gates, the derived-file cache (`state/<kind>/<sha1>.<ext>`, the same
//! keys and lock names as the Python edition), the remembered failures, and running a converter (ffmpeg, heif-dec,
//! soffice) on a file this edition has already checked and opened: the tool is given `/dev/fd/N`, never a path that
//! could be swapped for a link while it works.

use std::ffi::{OsStr, OsString};
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Stdio};
use std::sync::{Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

use axum::http::StatusCode;
use sha1::{Digest, Sha1};

use crate::api::state::FileLock;
use crate::app::App;
use crate::error::{ApiError, ApiResult};

fn env_num(name: &str, default: f64) -> f64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

/// A counting gate taken from the blocking pool, with a wait limit (Python's BoundedSemaphore.acquire(timeout=)).
pub struct Gate {
    free: Mutex<usize>,
    cv: Condvar,
}

pub struct Permit<'a>(&'a Gate);

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        *self.0.free.lock().unwrap() += 1;
        self.0.cv.notify_one();
    }
}

impl Gate {
    pub fn new(n: usize) -> Gate {
        Gate { free: Mutex::new(n.max(1)), cv: Condvar::new() }
    }

    pub fn acquire(&self, wait: Duration) -> Option<Permit<'_>> {
        let end = Instant::now() + wait;
        let mut free = self.free.lock().unwrap();
        while *free == 0 {
            let left = end.checked_duration_since(Instant::now())?;
            free = self.cv.wait_timeout(free, left).unwrap().0;
        }
        *free -= 1;
        Some(Permit(self))
    }
}

pub static THUMB_WORKERS: LazyLock<usize> = LazyLock::new(|| env_num("PCMANFM_THUMB_WORKERS", 2.0) as usize);
pub static THUMB_WAIT: LazyLock<Duration> = LazyLock::new(|| Duration::from_secs_f64(env_num("PCMANFM_THUMB_WAIT_SECONDS", 2.5).max(0.0)));
pub static VIDEO_FAIL_SECONDS: LazyLock<f64> = LazyLock::new(|| env_num("PCMANFM_VIDEO_FAIL_SECONDS", 600.0));
/// soffice, ffmpeg transcodes: heavy on a Pi, so few at once.
pub static CONVERT_GATE: LazyLock<Gate> = LazyLock::new(|| Gate::new(env_num("PCMANFM_CONVERT_WORKERS", 2.0) as usize));

/// 503 with Retry-After: the page asks again.
pub fn busy(msg: &str, retry: &str) -> ApiError {
    let mut e = ApiError::new(StatusCode::SERVICE_UNAVAILABLE, msg);
    e.headers.push((axum::http::header::RETRY_AFTER, retry.into()));
    e
}

pub fn sha1_hex(s: &[u8]) -> String {
    Sha1::digest(s).iter().map(|b| format!("{b:02x}")).collect()
}

/// `n` random hex digits, for temporary names. An unreadable /dev/urandom gave all zeros, so concurrent conversions
/// wrote the same temporary file.
pub fn hex(n: usize) -> String {
    let mut s = crate::fsops::random_hex(n.div_ceil(2));
    s.truncate(n);
    s
}

/// Python's repr() of a str, for keys both editions hash the same way.
pub fn py_repr(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::from(q);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == q => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(q);
    out
}

/// What identifies one version of a file: path, mtime in ns, size.
#[derive(Clone)]
pub struct Version {
    pub path: String,
    pub mtime_ns: i128,
    pub size: u64,
}

impl Version {
    pub fn of(path: &Path, fd: &OwnedFd) -> ApiResult<Version> {
        let st = rustix::fs::fstat(fd)?;
        Ok(Version { path: path.to_string_lossy().into_owned(), mtime_ns: st.st_mtime as i128 * 1_000_000_000 + st.st_mtime_nsec as i128, size: st.st_size as u64 })
    }

    /// sha1("path|mtime_ns|size|<extra>")
    pub fn key(&self, extra: &str) -> String {
        sha1_hex(format!("{}|{}|{}|{extra}", self.path, self.mtime_ns, self.size).as_bytes())
    }

    fn repr(&self) -> String {
        format!("({}, {}, {})", py_repr(&self.path), self.mtime_ns, self.size)
    }
}

fn fail_file(app: &App, kind: &str, repr: &str) -> PathBuf {
    app.settings.state_dir.join("failed").join(format!("{kind}-{}.json", sha1_hex(repr.as_bytes())))
}

/// A failure remembered on disk for `seconds` (both editions see it); None when there is none.
pub fn fail_get_raw(app: &App, kind: &str, repr: &str, seconds: f64) -> Option<String> {
    let f = fail_file(app, kind, repr);
    let age = std::fs::metadata(&f).ok()?.modified().ok()?.elapsed().map(|d| d.as_secs_f64()).unwrap_or(0.0);
    if age >= seconds {
        let _ = std::fs::remove_file(&f);
        return None;
    }
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&f).ok()?).ok()?;
    v.get("why").and_then(|w| w.as_str()).map(str::to_string)
}

pub fn fail_set_raw(app: &App, kind: &str, repr: &str, why: &str) {
    let f = fail_file(app, kind, repr);
    let _ = std::fs::create_dir_all(f.parent().unwrap());
    let _ = std::fs::write(&f, serde_json::json!({"why": why}).to_string());
}

pub fn fail_get(app: &App, kind: &str, v: &Version, seconds: f64) -> Option<String> {
    fail_get_raw(app, kind, &v.repr(), seconds)
}

pub fn fail_set(app: &App, kind: &str, v: &Version, why: &str) {
    fail_set_raw(app, kind, &v.repr(), why)
}

/// A cache hit keeps the file young (to the hour): the caches are pruned by last use.
pub fn touch(p: &Path) {
    let old = std::fs::metadata(p).ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|d| d.as_secs() > 3600);
    if old {
        let _ = std::fs::File::options().append(true).open(p).and_then(|f| f.set_modified(SystemTime::now()));
    }
}

static KEY_LOCKS: LazyLock<Mutex<std::collections::HashMap<PathBuf, (std::sync::Arc<Mutex<()>>, usize)>>> = LazyLock::new(Default::default);

/// derived(): the cached conversion `state/<kind>/<key>.<ext>` of this version of a file, made with `make(tmp)` when
/// missing. Requests for the same file wait for one conversion (a lock here, a file lock for the Python edition).
pub fn derived(app: &App, v: &Version, kind: &str, ext: &str, make: impl FnOnce(&Path) -> ApiResult<()>) -> ApiResult<PathBuf> {
    let key = v.key(kind);
    let dir = app.settings.state_dir.join(kind);
    let out = dir.join(format!("{key}.{ext}"));
    if out.exists() {
        touch(&out);
        return Ok(out);
    }
    std::fs::create_dir_all(&dir)?;
    let lock = {
        let mut m = KEY_LOCKS.lock().unwrap();
        let e = m.entry(out.clone()).or_insert_with(|| (Default::default(), 0));
        e.1 += 1;
        e.0.clone()
    };
    // The count is given back however this ends: a converter that panicked left the entry behind for ever.
    struct Release<'a>(&'a Path);
    impl Drop for Release<'_> {
        fn drop(&mut self) {
            let mut m = KEY_LOCKS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(e) = m.get_mut(self.0) {
                e.1 -= 1;
                if e.1 == 0 {
                    m.remove(self.0);
                }
            }
        }
    }
    let _release = Release(&out);
    let result = (|| {
        // A panic while holding it poisons the lock; the next request still converts instead of panicking too.
        let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
        let _f = FileLock::new(app, &format!("{kind}-{key}"))?;
        if !out.exists() {
            let tmp = dir.join(format!(".{key}.{}.tmp.{ext}", hex(32)));
            let r = make(&tmp).and_then(|_| Ok(std::fs::rename(&tmp, &out)?));
            let _ = std::fs::remove_file(&tmp);
            r?;
        }
        Ok(out.clone())
    })();
    result
}

/// Asked on every preview: each answer is kept a minute (a stat per PATH folder per request before), short enough
/// that a tool installed or removed shows within a minute.
pub fn on_path(tool: &str) -> bool {
    static SEEN: LazyLock<Mutex<std::collections::HashMap<String, (Instant, bool)>>> = LazyLock::new(Default::default);
    if let Some((t, v)) = SEEN.lock().unwrap().get(tool) {
        if t.elapsed() < Duration::from_secs(60) {
            return *v;
        }
    }
    let v = std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(tool).is_file()));
    SEEN.lock().unwrap().insert(tool.to_string(), (Instant::now(), v));
    v
}

/// `/dev/fd/N` for an open file, as the child sees it (the descriptor is passed on by run_tool's `keep`).
pub fn fd_arg(fd: &OwnedFd) -> OsString {
    OsString::from(format!("/dev/fd/{}", fd.as_raw_fd()))
}

/// run_tool(): the converter in its own process group, the whole group killed at the timeout; 501 when it is not
/// installed, 503 when `gated` and the conversion gate stays full for `wait`. `keep` descriptors stay open in the
/// child alone. Ok(true) when it exited 0.
pub fn run_tool(prog: &str, args: &[OsString], keep: &[&OwnedFd], timeout: f64, what: &str, gated: bool, wait: f64) -> ApiResult<bool> {
    if !on_path(prog) {
        return Err(ApiError::new(StatusCode::NOT_IMPLEMENTED, format!("{what} needs {prog}, which is not installed on this server")));
    }
    let _permit = if gated {
        Some(CONVERT_GATE.acquire(Duration::from_secs_f64(wait.max(0.0))).ok_or_else(|| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "other conversions are already running, try again shortly"))?)
    } else {
        None
    };
    let raws: Vec<i32> = keep.iter().map(|f| f.as_raw_fd()).collect();
    let mut cmd = super::isolate::command(prog, args, timeout); // R497: no network, memory and CPU ceilings
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0);
    // SAFETY: only fcntl between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            for &r in &raws {
                rustix::io::fcntl_setfd(BorrowedFd::borrow_raw(r), rustix::io::FdFlags::empty()).map_err(std::io::Error::from)?;
            }
            Ok(())
        });
    }
    let Ok(mut child) = cmd.spawn() else { return Ok(false) };
    let end = Instant::now() + Duration::from_secs_f64(timeout);
    loop {
        if let Ok(Some(s)) = child.try_wait() {
            return Ok(s.success());
        }
        if Instant::now() > end {
            let _ = rustix::process::kill_process_group(rustix::process::Pid::from_child(&child), rustix::process::Signal::KILL);
            let _ = child.wait();
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

pub fn os(s: &str) -> OsString {
    OsStr::new(s).to_os_string()
}

/// Like run_tool, for a quick probe whose standard output is the answer (ffprobe): not gated. None when the tool is
/// missing, fails or runs past `timeout`.
pub fn run_capture(prog: &str, args: &[OsString], keep: &[&OwnedFd], timeout: f64) -> Option<Vec<u8>> {
    run_capture_with(prog, args, keep, None, timeout, CAPTURE_MAX)
}

/// Standard output kept from a probe by default: far more than any answer the app reads.
pub const CAPTURE_MAX: usize = 64 * 1024 * 1024;

/// run_capture() with `stdin` as the tool's input, and its output capped at `max` bytes (R491): a tool that runs
/// past `timeout` or writes more than `max` is killed, its process group with it, and None is the answer.
pub fn run_capture_with(prog: &str, args: &[OsString], keep: &[&OwnedFd], stdin: Option<std::fs::File>, timeout: f64, max: usize) -> Option<Vec<u8>> {
    if !on_path(prog) {
        return None;
    }
    let raws: Vec<i32> = keep.iter().map(|f| f.as_raw_fd()).collect();
    let mut cmd = super::isolate::command(prog, args, timeout); // R497
    cmd.stdin(stdin.map(Stdio::from).unwrap_or_else(Stdio::null)).stdout(Stdio::piped()).stderr(Stdio::null()).process_group(0);
    // SAFETY: only fcntl between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            for &r in &raws {
                rustix::io::fcntl_setfd(BorrowedFd::borrow_raw(r), rustix::io::FdFlags::empty()).map_err(std::io::Error::from)?;
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().ok()?;
    let mut out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = std::io::Read::read_to_end(&mut std::io::Read::take(&mut out, max as u64 + 1), &mut b);
        b
    });
    let end = Instant::now() + Duration::from_secs_f64(timeout);
    let kill = |child: &mut std::process::Child| {
        let _ = rustix::process::kill_process_group(rustix::process::Pid::from_child(child), rustix::process::Signal::KILL);
        let _ = child.wait();
    };
    let mut reader = Some(reader);
    let mut out: Option<Vec<u8>> = None;
    loop {
        if reader.as_ref().is_some_and(|r| r.is_finished()) {
            let b = reader.take()?.join().ok()?;
            if b.len() > max {
                // The reader stopped at the cap while the tool may still be writing.
                kill(&mut child);
                return None;
            }
            out = Some(b);
        }
        if let Ok(Some(s)) = child.try_wait() {
            // Whatever the tool left running in its group (a helper it forked) still holds the pipe open, and the
            // reader would wait for it for ever: the group goes with the tool.
            let _ = rustix::process::kill_process_group(rustix::process::Pid::from_child(&child), rustix::process::Signal::KILL);
            let b = match out.take() {
                Some(b) => b,
                None => reader.take()?.join().ok()?,
            };
            return (s.success() && b.len() <= max).then_some(b);
        }
        if Instant::now() > end {
            kill(&mut child);
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
