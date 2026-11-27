//! `/api/extract`: zip and tar (gz, bz2, xz) natively, RAR and 7z through The Unarchiver's `lsar` + `unar` into a
//! private staging folder first.
//!
//! Every member is planned before a byte is written (entry and size ceilings, no unsafe or blocked names, nothing
//! overwritten, every new folder's nearest existing ancestor writable), then written by descriptor: folders made with
//! mkdirat and files with O_CREAT|O_EXCL|O_NOFOLLOW from a checked folder descriptor, so no link is followed on the way.
//! A failed run takes away what it made, and nothing else.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use rustix::fs::{Mode, OFlags};
use serde_json::{json, Value};

use crate::api::ops::{free_name, FreeStyle};
use crate::api::{ok, truthy, JsonBody};
use crate::app::{blocking, heavy, App};
use crate::config::Perm;
use crate::error::{ApiError, ApiResult};
use crate::security::paths::{open_checked, Guard, Want};

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

static MAX_EXTRACT_BYTES: LazyLock<u64> = LazyLock::new(|| env_u64("PCMANFM_MAX_EXTRACT_MB", 4096) * 1024 * 1024);
static UNAR_TIMEOUT: LazyLock<u64> = LazyLock::new(|| env_u64("PCMANFM_UNAR_TIMEOUT", 600));

const DAMAGED: &str = "this archive is damaged, password-protected or uses something that is not supported";

fn too_large(m: &str) -> ApiError {
    ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, m)
}

fn unsupported(m: &str) -> ApiError {
    ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, m)
}

fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// What one extraction has created, so a failed one can take it all away again.
#[derive(Default)]
pub(crate) struct Made {
    pub files: Vec<PathBuf>,
    pub dirs: Vec<PathBuf>,
}

impl Made {
    pub fn undo(&self) {
        for f in &self.files {
            let _ = std::fs::remove_file(f);
        }
        for d in self.dirs.iter().rev() {
            let _ = std::fs::remove_dir(d);
        }
    }

    /// Opens (making what is missing) the folder `target` goes in, from a checked descriptor of its nearest existing
    /// ancestor, one component at a time and never through a link.
    pub fn parent_fd(&mut self, g: &Guard, target: &Path) -> io::Result<OwnedFd> {
        let parent = target.parent().unwrap_or(Path::new("/"));
        let mut anc = parent.to_path_buf();
        let mut missing = Vec::new();
        while std::fs::symlink_metadata(&anc).is_err() {
            missing.push(anc.file_name().unwrap_or_default().to_os_string());
            anc = anc.parent().unwrap_or(Path::new("/")).to_path_buf();
        }
        let mut fd = open_checked(g.folders, &anc, Want::Dir).map_err(|_| io::Error::from(io::ErrorKind::PermissionDenied))?;
        let mut at = anc;
        for name in missing.into_iter().rev() {
            rustix::fs::mkdirat(&fd, &name, Mode::from_raw_mode(0o777))?;
            at = at.join(&name);
            self.dirs.push(at.clone());
            fd = crate::fsops::open_dir(&fd, &name)?;
        }
        Ok(fd)
    }

    /// A new file at `target`, refused if anything (a link included) is already there.
    pub fn create(&mut self, g: &Guard, target: &Path) -> io::Result<File> {
        let dir = self.parent_fd(g, target)?;
        let name = target.file_name().unwrap_or_default();
        let fd = rustix::fs::openat(&dir, name, OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::from_raw_mode(0o666))?;
        self.files.push(target.to_path_buf());
        Ok(File::from(fd))
    }
}

/// _safe_member(): a member's place under `dest`, refused if it would land outside it or use a blocked name.
pub(crate) fn safe_member(g: &Guard, dest: &Path, name: &str) -> ApiResult<PathBuf> {
    let parts: Vec<&str> = name.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    if parts.is_empty() || name.starts_with('/') || parts.contains(&"..") {
        return Err(ApiError::bad(format!("unsafe path in archive: {}", cut(name, 80))));
    }
    for part in &parts {
        if g.hidden_from_walk(part) {
            return Err(ApiError::refused(format!("archive contains a blocked name: {}", cut(part, 80))));
        }
    }
    Ok(parts.iter().fold(dest.to_path_buf(), |p, part| p.join(part)))
}

struct Plan<'a> {
    app: &'a App,
    g: &'a Guard<'a>,
    dest: PathBuf,
    flatten: bool,
}

impl Plan<'_> {
    /// Where each member goes, all checked before anything is written.
    fn run(&self, names: &[String], sizes: &[u64]) -> ApiResult<Vec<PathBuf>> {
        if names.len() > self.app.settings.max_archive_entries {
            return Err(too_large("archive has too many entries"));
        }
        // Saturating: the sizes are the archive's own claims, and two members claiming 2^63 bytes each wrapped the
        // plain sum to 0, which passed the check.
        if sizes.iter().fold(0u64, |a, s| a.saturating_add(*s)) > *MAX_EXTRACT_BYTES {
            return Err(too_large("archive unpacks to more than the allowed size"));
        }
        let mut names: Vec<String> = names.iter().map(|n| n.replace('\\', "/")).collect();
        let tops: HashSet<&str> = names.iter().map(|n| n.split('/').next().unwrap_or("")).collect();
        if self.flatten && tops.len() == 1 && !tops.contains("") && names.iter().all(|n| n.contains('/')) {
            // Every entry sits under one folder (what "Compress" makes of a folder): leave that wrapper out.
            names = names.iter().map(|n| n.split_once('/').map(|x| x.1).unwrap_or("").trim_start_matches('/').to_string()).collect();
        }
        let targets = names.iter().map(|n| safe_member(self.g, &self.dest, n)).collect::<ApiResult<Vec<_>>>()?;
        // A path that appears twice, or both as a file and as a folder above another member ("a" and "a/b"), failed
        // midway with the members before it already written: refused before anything is.
        let mut once = HashSet::new();
        for t in &targets {
            if !once.insert(t.as_path()) {
                return Err(ApiError::new(StatusCode::CONFLICT, format!("the archive holds {} twice", cut(&t.to_string_lossy(), 120))));
            }
        }
        for t in &targets {
            if t.ancestors().skip(1).any(|a| once.contains(a)) {
                return Err(ApiError::new(StatusCode::CONFLICT, format!("the archive holds {} as a file and as a folder", cut(&t.to_string_lossy(), 120))));
            }
        }
        let mut checked = HashSet::new();
        for t in &targets {
            self.g.require_writable_parent(t, &mut checked)?;
        }
        if targets.iter().any(|t| std::fs::symlink_metadata(t).is_ok() || t.exists()) {
            return Err(ApiError::new(StatusCode::CONFLICT, "extracting would overwrite existing files"));
        }
        Ok(targets)
    }
}

pub(crate) fn set_mtime(f: &File, secs: i64) {
    let t = rustix::fs::Timespec { tv_sec: secs, tv_nsec: 0 };
    let _ = rustix::fs::futimens(f, &rustix::fs::Timestamps { last_access: t, last_modification: t });
}

/// zipfile.is_zipfile(): an end-of-central-directory record near the end.
fn is_zip(f: &mut File) -> bool {
    let Ok(len) = f.seek(SeekFrom::End(0)) else { return false };
    let start = len.saturating_sub(65536 + 22);
    let mut tail = Vec::new();
    if f.seek(SeekFrom::Start(start)).is_err() || f.read_to_end(&mut tail).is_err() {
        return false;
    }
    let _ = f.seek(SeekFrom::Start(0));
    tail.windows(4).any(|w| w == b"PK\x05\x06")
}

#[derive(Clone, Copy)]
enum Squeeze {
    None,
    Gz,
    Bz2,
    Xz,
}

fn tar_reader(f: &File, z: Squeeze) -> io::Result<Box<dyn Read>> {
    let mut f = f.try_clone()?;
    f.seek(SeekFrom::Start(0))?;
    Ok(match z {
        Squeeze::None => Box::new(f),
        Squeeze::Gz => Box::new(flate2::read::MultiGzDecoder::new(f)),
        Squeeze::Bz2 => Box::new(bzip2::read::MultiBzDecoder::new(f)),
        Squeeze::Xz => Box::new(xz2::read::XzDecoder::new_multi_decoder(f)),
    })
}

/// tarfile.is_tarfile(): whichever compression it is in, the first block is a tar header with a good checksum.
fn tar_kind(f: &File) -> Option<Squeeze> {
    let mut magic = [0u8; 6];
    let mut probe = f.try_clone().ok()?;
    probe.seek(SeekFrom::Start(0)).ok()?;
    let n = probe.read(&mut magic).ok()?;
    let z = if n >= 2 && magic[..2] == [0x1f, 0x8b] {
        Squeeze::Gz
    } else if n >= 3 && &magic[..3] == b"BZh" {
        Squeeze::Bz2
    } else if n >= 6 && magic == [0xfd, b'7', b'z', b'X', b'Z', 0] {
        Squeeze::Xz
    } else {
        Squeeze::None
    };
    let mut block = [0u8; 512];
    tar_reader(f, z).ok()?.read_exact(&mut block).ok()?;
    tar_block_ok(&block).then_some(z)
}

/// A tar header block with a good checksum: what tarfile needs before it calls something a tar.
pub(crate) fn tar_block_ok(block: &[u8]) -> bool {
    if block.len() < 512 {
        return false;
    }
    let field = String::from_utf8_lossy(&block[148..156]).trim_matches(|c: char| c == '\0' || c == ' ').to_string();
    let Ok(stored) = u64::from_str_radix(&field, 8) else { return false };
    let sum: u64 = block[..512].iter().enumerate().map(|(i, b)| if (148..156).contains(&i) { 32 } else { *b as u64 }).sum();
    stored == sum
}

fn zip_local_time(t: zip::DateTime) -> Option<i64> {
    use chrono::TimeZone;
    let d = chrono::NaiveDate::from_ymd_opt(t.year() as i32, t.month() as u32, t.day() as u32)?;
    let dt = d.and_hms_opt(t.hour() as u32, t.minute() as u32, t.second() as u32)?;
    chrono::Local.from_local_datetime(&dt).earliest().map(|x| x.timestamp())
}

fn extract_zip(p: &Plan, f: File, made: &mut Made) -> ApiResult<u64> {
    let damaged = |_| unsupported(DAMAGED);
    let mut za = zip::ZipArchive::new(f).map_err(damaged)?;
    let (mut idx, mut names, mut sizes, mut flags_bad, mut links) = (Vec::new(), Vec::new(), Vec::new(), false, false);
    for i in 0..za.len() {
        let m = za.by_index_raw(i).map_err(damaged)?;
        let name = m.name().map_err(damaged)?.into_owned();
        if name.ends_with('/') {
            continue;
        }
        flags_bad |= m.encrypted();
        links |= (m.external_attributes() >> 16) & 0o170000 == 0o120000;
        idx.push(i);
        names.push(name);
        sizes.push(m.size());
    }
    if flags_bad {
        return Err(unsupported("password-protected archives are not supported"));
    }
    // A zip can carry symlinks in its mode bits; extracting those as links would let a later member write through one.
    if links {
        return Err(ApiError::bad("archives containing symlinks are not extracted"));
    }
    let targets = p.run(&names, &sizes)?;
    let mut n = 0;
    for (i, target) in idx.into_iter().zip(targets) {
        let mut m = za.by_index(i).map_err(damaged)?;
        let mut out = made.create(p.g, &target)?;
        io::copy(&mut m, &mut out).map_err(|e| if e.kind() == io::ErrorKind::InvalidData { unsupported(DAMAGED) } else { e.into() })?;
        if let Some(t) = m.last_modified().and_then(zip_local_time) {
            set_mtime(&out, t);
        }
        n += 1;
    }
    Ok(n)
}

fn extract_tar(p: &Plan, f: File, z: Squeeze, made: &mut Made) -> ApiResult<u64> {
    let damaged = |_| unsupported(DAMAGED);
    let regular = |t: tar::EntryType| matches!(t, tar::EntryType::Regular | tar::EntryType::Continuous);
    let (mut names, mut sizes) = (Vec::new(), Vec::new());
    let mut ar = tar::Archive::new(tar_reader(&f, z)?);
    for e in ar.entries().map_err(damaged)? {
        let e = e.map_err(damaged)?;
        if regular(e.header().entry_type()) {
            names.push(String::from_utf8_lossy(&e.path_bytes()).into_owned());
            sizes.push(e.header().size().map_err(damaged)?);
        }
    }
    let targets = p.run(&names, &sizes)?;
    let mut ar = tar::Archive::new(tar_reader(&f, z)?);
    let mut targets = targets.into_iter();
    let mut n = 0;
    for e in ar.entries().map_err(damaged)? {
        let mut e = e.map_err(damaged)?;
        if !regular(e.header().entry_type()) {
            continue;
        }
        let Some(target) = targets.next() else { break };
        let mut out = made.create(p.g, &target)?;
        io::copy(&mut e, &mut out).map_err(damaged)?;
        set_mtime(&out, e.header().mtime().unwrap_or(0) as i64);
        n += 1;
    }
    Ok(n)
}

fn on_path(tool: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(tool).is_file()))
}

fn dir_bytes(p: &Path) -> u64 {
    let mut total = 0;
    if let Ok(list) = std::fs::read_dir(p) {
        for e in list.flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => total += dir_bytes(&e.path()),
                _ => total += e.metadata().map(|m| m.len()).unwrap_or(0),
            }
        }
    }
    total
}

/// run_tool() with a watch: the tool in its own process group, killed whole at the timeout or as soon as what it has
/// written is over the ceiling.
fn run_watched(cmd: &[&OsStr], timeout: u64, watch: &Path) -> bool {
    use std::os::unix::process::CommandExt;
    let Ok(mut child) = Command::new(cmd[0]).args(&cmd[1..]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0).spawn() else {
        return false;
    };
    let end = Instant::now() + Duration::from_secs(timeout);
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return status.success();
        }
        if Instant::now() > end || dir_bytes(watch) > *MAX_EXTRACT_BYTES {
            let _ = rustix::process::kill_process_group(rustix::process::Pid::from_child(&child), rustix::process::Signal::KILL);
            let _ = child.wait();
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn extract_unar(app: &App, p: &Plan, archive: &Path, made: &mut Made) -> ApiResult<u64> {
    if !on_path("lsar") || !on_path("unar") {
        return Err(ApiError::new(StatusCode::NOT_IMPLEMENTED, "RAR and 7z extraction needs unar, which is not installed on this server"));
    }
    let listing = crate::api::media::run_capture_with("lsar", &["-json".into(), archive.as_os_str().to_os_string()], &[], None,
                                                      crate::api::archive::LSAR_SECONDS, crate::api::archive::LSAR_MAX);
    let entries = listing
        .and_then(|o| serde_json::from_slice::<Value>(&o).ok())
        .and_then(|v| v.as_object().map(|o| o.get("lsarContents").cloned().unwrap_or(json!([]))))
        .and_then(|v| v.as_array().cloned())
        .ok_or_else(|| unsupported("unsupported or damaged archive"))?;
    if entries.iter().any(|e| truthy(e.get("XADIsEncrypted"))) {
        return Err(unsupported("password-protected archives are not supported"));
    }
    if entries.iter().any(|e| truthy(e.get("XADIsLink")) || truthy(e.get("XADIsHardLink")) || truthy(e.get("XADLinkDestination"))) {
        // A link followed by a file "inside" it would be written through the link.
        return Err(ApiError::bad("archives containing links are not extracted"));
    }
    let files: Vec<&Value> = entries.iter().filter(|e| !truthy(e.get("XADIsDirectory"))).collect();
    let name_of = |e: &Value| match e.get("XADFileName") {
        Some(Value::String(s)) => s.clone(),
        Some(v) if !v.is_null() => v.to_string(),
        _ => String::new(),
    };
    let size_of = |e: &Value| e.get("XADFileSize").and_then(Value::as_u64).unwrap_or(0);
    p.run(&files.iter().map(|e| name_of(e)).collect::<Vec<_>>(), &files.iter().map(|e| size_of(e)).collect::<Vec<_>>())?;
    // Staged in the app's own folder, never in the folder being extracted into: that one may be synced, and a run
    // killed half way would leave the staging folder there for good. The sweeper clears this one.
    let staging = app.settings.trash_parent.join("extract-tmp");
    std::fs::create_dir_all(&staging)?;
    let stage = staging.join(crate::fsops::temp_name("unar-"));
    std::fs::create_dir(&stage)?;
    let result = (|| -> ApiResult<u64> {
        let args: [&OsStr; 8] = ["unar".as_ref(), "-quiet".as_ref(), "-force-overwrite".as_ref(), "-no-directory".as_ref(), "-output-directory".as_ref(), stage.as_os_str(), archive.as_os_str(), "".as_ref()];
        if !run_watched(&args[..7], *UNAR_TIMEOUT, &stage) {
            if dir_bytes(&stage) > *MAX_EXTRACT_BYTES {
                return Err(too_large("archive unpacks to more than the allowed size"));
            }
            return Err(unsupported("could not extract this archive"));
        }
        let mut found = Vec::new();
        let mut todo = vec![stage.clone()];
        while let Some(d) = todo.pop() {
            for e in std::fs::read_dir(&d)?.flatten() {
                let t = e.file_type()?;
                if t.is_dir() {
                    todo.push(e.path());
                } else if t.is_file() {
                    found.push(e.path());
                } else {
                    return Err(ApiError::bad("archives containing links are not extracted"));
                }
            }
        }
        // Checked again on what was really produced: unar may name things differently from the listing.
        let names: Vec<String> = found.iter().map(|f| f.strip_prefix(&stage).unwrap_or(f).to_string_lossy().into_owned()).collect();
        let sizes: Vec<u64> = found.iter().map(|f| std::fs::symlink_metadata(f).map(|m| m.len()).unwrap_or(0)).collect();
        let targets = p.run(&names, &sizes)?;
        for (f, target) in found.iter().zip(&targets) {
            let dir = made.parent_fd(p.g, target)?;
            let name = target.file_name().unwrap_or_default();
            let src_dir = crate::fsops::open_own_dir(f.parent().unwrap_or(&stage))?;
            let src_name = f.file_name().unwrap_or_default();
            made.files.push(target.clone());
            match crate::fsops::rename_noreplace(&src_dir, src_name, &dir, name) {
                Ok(()) => {}
                Err(e) if e.raw_os_error() == Some(rustix::io::Errno::XDEV.raw_os_error()) => {
                    // The staging folder is on another disk than the destination.
                    let mut src = File::open(f)?;
                    let fd = rustix::fs::openat(&dir, name, OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::from_raw_mode(0o644))?;
                    let mut out = File::from(fd);
                    io::copy(&mut src, &mut out)?;
                    if let Ok(m) = src.metadata() {
                        use std::os::unix::fs::MetadataExt;
                        set_mtime(&out, m.mtime());
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(targets.len() as u64)
    })();
    let _ = std::fs::remove_dir_all(&stage);
    result
}

pub async fn extract(State(app): State<Arc<App>>, body: JsonBody) -> ApiResult<Response> {
    let _permit = heavy(&app).await?;
    let a = app.clone();
    blocking(move || {
        let app = a;
        let body = body.object()?;
        let raw = |k: &str| match body.get(k) {
            None => Some(""),
            Some(v) => v.as_str(),
        };
        app.with_guard(|g| {
            let archive = g.resolve(raw("path"), Perm::Read, false)?.path;
            if !archive.is_file() {
                return Err(ApiError::bad("not a file"));
            }
            let flatten = truthy(body.get("flatten"));
            let dest = if truthy(body.get("dest")) {
                let d = g.resolve(raw("dest"), Perm::Write, false)?.path;
                if !d.is_dir() {
                    return Err(ApiError::bad("destination is not a folder"));
                }
                d
            } else {
                let parent = archive.parent().unwrap_or(Path::new("/")).to_path_buf();
                g.resolve(Some(&parent.to_string_lossy()), Perm::Write, false)?;
                static ARCHIVE_EXT: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"(?i)\.(tar\.(gz|bz2|xz)|tgz|zip|tar|rar|7z)$").unwrap());
                let name = archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let mut stem = ARCHIVE_EXT.replace(&name, "").into_owned();
                if stem.is_empty() {
                    stem = format!("{name}-extracted");
                }
                let stem = g.valid_name_str(&stem)?;
                let dir = open_checked(g.folders, &parent, Want::Dir)?;
                parent.join(free_name(dir.as_fd(), &stem, FreeStyle::Number)?)
            };
            let made_dest = std::fs::symlink_metadata(&dest).is_err();
            let plan = Plan { app: &app, g, dest: dest.clone(), flatten };
            let mut made = Made::default();
            let result = (|| -> ApiResult<u64> {
                let mut f = File::from(open_checked(g.folders, &archive, Want::File)?);
                if is_zip(&mut f) {
                    return extract_zip(&plan, f, &mut made);
                }
                if let Some(z) = tar_kind(&f) {
                    return extract_tar(&plan, f, z, &mut made);
                }
                let ext = archive.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
                if ext == "rar" || ext == "7z" {
                    return extract_unar(&app, &plan, &archive, &mut made);
                }
                Err(unsupported("unsupported archive type (zip, tar, rar and 7z are supported)"))
            })();
            match result {
                Ok(n) => Ok(ok(json!({"status": "ok", "extracted": n, "path": dest.to_string_lossy()}))),
                Err(e) => {
                    // Whatever this run created goes again: a half-unpacked archive is worse than none.
                    if made_dest && std::fs::symlink_metadata(&dest).is_ok() {
                        let _ = std::fs::remove_dir_all(&dest);
                    } else {
                        made.undo();
                    }
                    Err(e)
                }
            }
        })
    })
    .await
}
