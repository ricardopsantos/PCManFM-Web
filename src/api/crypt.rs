//! `/api/encrypt` and `/api/decrypt`.
//!
//! Both ways run here, in this process: no outside service or tool sees the files or the passphrase.
//! - Encrypt writes the `.crypt.tar` format (see `cryptfmt.rs`): a tar sealed with the passphrase the visitor types
//!   (AES-256-CBC, PBKDF2-HMAC-SHA256 600 000 rounds, HMAC-SHA256).
//! - Decrypt reads those (format v2 to v6) and the age passphrase files (`.tar.age`) older versions of this app wrote.
//!
//! Sources are read through `open_checked()` descriptors; results are stored with link(2) or O_EXCL beside the source,
//! never over anything; a decrypted tar is unpacked by descriptor, as `/api/extract` does.

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use rustix::fs::{AtFlags, FileType, Mode, OFlags};
use serde_json::{json, Map, Value};

use crate::api::cryptfmt;
use crate::api::extract::{safe_member, Made};
use crate::api::zipping::top_names;
use crate::api::{ok, truthy, JsonBody};
use crate::app::{blocking, heavy, App};
use crate::config::Perm;
use crate::error::{ApiError, ApiResult};
use crate::security::paths::{open_checked, Guard, Want};

const ENC_SUFFIX: &str = ".crypt.tar";
const AGE_SUFFIX: &str = ".tar.age";
const MIN_PASSPHRASE: usize = 8;

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

/// Encrypt and decrypt work in memory: the most a selection (or an archive) may hold.
static MAX_CRYPT_MB: LazyLock<u64> =
    LazyLock::new(|| env_u64("PCMANFM_MAX_CRYPT_MB", std::env::var("PCMANFM_MAX_AGE_MB").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(512)));
static MAX_EXTRACT_BYTES: LazyLock<u64> = LazyLock::new(|| env_u64("PCMANFM_MAX_EXTRACT_MB", 4096) * 1024 * 1024);
fn too_large(m: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, m)
}

fn conflict_exists(p: &Path) -> ApiError {
    ApiError::new(StatusCode::CONFLICT, format!("{} already exists", p.file_name().unwrap_or_default().to_string_lossy()))
}

/// Anything under the name, a dangling link included: one lstat (exists() after it only stat'ed it again).
fn exists(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

fn name_text(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// A spool file in `<state>/upload-tmp`, for a result on its way to its folder.
fn spool(app: &App, prefix: &str) -> io::Result<(PathBuf, File)> {
    let dir = app.settings.state_dir.join("upload-tmp");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(crate::fsops::temp_name(prefix));
    use std::os::unix::fs::OpenOptionsExt;
    // 0600, as tempfile makes it: the result keeps that mode when it is linked into place.
    let f = std::fs::OpenOptions::new().write(true).read(true).create_new(true).mode(0o600).open(&path)?;
    Ok((path, f))
}

/// _store_new(): the finished spool file into `dest`, never over anything.
fn store_new(g: &Guard, tmp: &Path, dest: &Path) -> ApiResult<()> {
    g.require_target_writable(dest)?;
    let dir = open_checked(g.folders, dest.parent().unwrap_or(Path::new("/")), Want::Dir)?;
    let name = dest.file_name().unwrap_or_default();
    match rustix::fs::linkat(rustix::fs::CWD, tmp, &dir, name, AtFlags::empty()) {
        Ok(()) => return Ok(()),
        Err(rustix::io::Errno::EXIST) => return Err(conflict_exists(dest)),
        Err(_) => {} // another disk: copy
    }
    let fd = match rustix::fs::openat(&dir, name, OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::from_raw_mode(0o666)) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::EXIST) => return Err(conflict_exists(dest)),
        Err(e) => return Err(e.into()),
    };
    let mut out = File::from(fd);
    // A copy cut short (disk full) must not stay behind under the result's name, looking whole.
    if let Err(e) = io::copy(&mut File::open(tmp)?, &mut out).and_then(|_| out.sync_all()) {
        let _ = rustix::fs::unlinkat(&dir, name, AtFlags::empty());
        return Err(e.into());
    }
    Ok(())
}

/// (name inside the result, path) for every readable regular file under `src`; secret files and protected names are
/// counted in `left_out`.
fn tree_entries(app: &App, g: &Guard, src: &Path, prefix: &str, left_out: &mut u64) -> ApiResult<Vec<(String, PathBuf)>> {
    let mut budget = app.settings.max_archive_entries as i64;
    let mut found = Vec::new();
    let skipped = std::cell::Cell::new(0u64);
    if let Ok(fd) = open_checked(g.folders, src, Want::Dir) {
        let hidden = |n: &str| {
            let h = g.hidden_from_walk(n);
            if h {
                skipped.set(skipped.get() + 1);
            }
            h
        };
        crate::fsops::walk(fd.as_fd(), Instant::now() + Duration::from_secs(120), &mut budget, &hidden, |w| {
            if crate::fsops::file_type(&w.st) == FileType::RegularFile {
                let rel: PathBuf = w.rel.iter().chain(std::iter::once(&w.name)).collect();
                found.push(rel);
            }
        });
    }
    *left_out += skipped.get();
    let mut out = Vec::new();
    for rel in found {
        let p = src.join(&rel);
        if !g.folders.match_entry(&p).is_some_and(|e| e.read) {
            continue;
        }
        if g.is_secret_file(&p) {
            // R476: the .crypt.tar is not a secret name and downloads freely.
            *left_out += 1;
            continue;
        }
        out.push((format!("{prefix}/{}", rel.to_string_lossy()), p));
    }
    if budget < 0 {
        return Err(too_large("too many files to encrypt at once"));
    }
    Ok(out)
}

fn passphrase(body: &Map<String, Value>) -> ApiResult<String> {
    match body.get("passphrase") {
        Some(Value::String(s)) if s.chars().count() >= MIN_PASSPHRASE => Ok(s.clone()),
        _ => Err(ApiError::bad(format!("a passphrase of at least {MIN_PASSPHRASE} characters is needed"))),
    }
}

/// Opened sources, with their sizes, ready to read.
fn open_all(g: &Guard, entries: &[(String, PathBuf)]) -> ApiResult<Vec<(String, File, u64)>> {
    entries
        .iter()
        .map(|(rel, p)| {
            let f = File::from(open_checked(g.folders, p, Want::File)?);
            let n = f.metadata()?.len();
            Ok((rel.clone(), f, n))
        })
        .collect()
}

/// tar the files (not gzipped: format v5 and later), then seal them into a spool file.
fn seal_files(app: &App, g: &Guard, entries: &[(String, PathBuf)], pw: String, flags: u8) -> ApiResult<PathBuf> {
    let total: u64 = entries.iter().map(|(_, p)| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)).sum();
    if total > *MAX_CRYPT_MB * 1024 * 1024 {
        return Err(too_large(format!("too large to encrypt in one go (more than {} MB)", *MAX_CRYPT_MB)));
    }
    // The tar and the sealed archive are both spool files: memory stays at a few buffers whatever the size (R484).
    let (tar_path, tar_file) = spool(app, "tar-")?;
    let tar_path = Spooled(tar_path);
    let mut tb = tar::Builder::new(io::BufWriter::new(tar_file));
    tb.mode(tar::HeaderMode::Complete);
    for (rel, mut f, _) in open_all(g, entries)? {
        tb.append_file(rel, &mut f)?;
    }
    let mut tar_file = tb.into_inner()?.into_inner().map_err(|e| e.into_error())?;
    use io::Seek;
    tar_file.seek(io::SeekFrom::Start(0))?;
    let (path, f) = spool(app, "crypt-")?;
    let mut w = io::BufWriter::new(f);
    if let Err(e) = cryptfmt::seal_to(&pw, flags, &mut io::BufReader::new(tar_file), &mut w).and_then(|_| w.flush()) {
        let _ = std::fs::remove_file(&path);
        return Err(e.into());
    }
    drop(tar_path);
    Ok(path)
}

/// Path.stem: the name less its last suffix (".bashrc" keeps its name).
fn py_stem(name: &str) -> String {
    match name.rfind('.') {
        Some(i) if i > 0 && i < name.len() - 1 => name[..i].to_string(),
        _ => name.to_string(),
    }
}

/// Removes the spool file however the request ends.
struct Spooled(PathBuf);

impl Drop for Spooled {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn list_of(body: &Map<String, Value>, k: &str) -> ApiResult<Vec<String>> {
    match body.get(k).filter(|v| truthy(Some(v))) {
        None => Ok(Vec::new()),
        Some(Value::Array(a)) => a.iter().map(|x| x.as_str().map(str::to_string).ok_or_else(|| ApiError::bad("invalid name"))).collect(),
        Some(_) => Err(ApiError::bad("names must be a list")),
    }
}

fn raw<'a>(body: &'a Map<String, Value>, k: &str) -> Option<&'a str> {
    match body.get(k) {
        None => Some(""),
        Some(v) => v.as_str(),
    }
}

pub async fn encrypt(State(app): State<Arc<App>>, body: JsonBody) -> ApiResult<Response> {
    let _permit = heavy(&app).await?;
    let a = app.clone();
    blocking(move || {
        let app = a;
        let body = body.object()?;
        let (names, paths) = (list_of(&body, "names")?, list_of(&body, "paths")?);
        app.with_guard(|g| {
            let mut left_out = 0u64;
            let mut flags = cryptfmt::FLAG_PASSPHRASE;
            let (dest_dir, entries, stem);
            if !paths.is_empty() {
                let items = paths.iter().map(|p| g.resolve(Some(p), Perm::Read, true).map(|r| r.path)).collect::<ApiResult<Vec<_>>>()?;
                let resolved = items[0].parent().unwrap_or(Path::new("/")).to_path_buf();
                let mut got = Vec::new();
                for (item, top) in items.iter().zip(top_names(&items)) {
                    if std::fs::symlink_metadata(item).is_ok_and(|m| m.file_type().is_symlink()) {
                        continue;
                    }
                    if item.is_dir() {
                        got.extend(tree_entries(&app, g, item, &top, &mut left_out)?);
                    } else {
                        g.block_if_secret(item, "encrypting")?;
                        got.push((top, item.clone()));
                    }
                }
                stem = if items.len() == 1 { name_text(&items[0]) } else { format!("{}-selection", name_text(&resolved)) };
                dest_dir = resolved;
                entries = got;
            } else {
                let resolved = g.resolve(raw(&body, "path"), Perm::Read, false)?.path;
                if !names.is_empty() {
                    if !resolved.is_dir() {
                        return Err(ApiError::bad("not a folder"));
                    }
                    let mut got = Vec::new();
                    for n in &names {
                        let v = g.valid_name_str(n)?;
                        let item = g.resolve(Some(&resolved.join(v).to_string_lossy()), Perm::Read, true)?.path;
                        if std::fs::symlink_metadata(&item).is_ok_and(|m| m.file_type().is_symlink()) {
                            continue;
                        }
                        let prefix = format!("{}/{}", name_text(&resolved), name_text(&item));
                        if item.is_dir() {
                            got.extend(tree_entries(&app, g, &item, &prefix, &mut left_out)?);
                        } else {
                            g.block_if_secret(&item, "encrypting")?;
                            got.push((prefix, item));
                        }
                    }
                    stem = if names.len() == 1 { names[0].clone() } else { format!("{}-selection", name_text(&resolved)) };
                    dest_dir = resolved;
                    entries = got;
                } else if resolved.is_dir() {
                    // Beside the folder, never inside it: a second encrypt would otherwise swallow the first one's
                    // output. A root has no parent to sit beside.
                    let name = name_text(&resolved);
                    entries = tree_entries(&app, g, &resolved, &name, &mut left_out)?;
                    stem = name;
                    dest_dir = if g.is_root(&resolved) { resolved.clone() } else { resolved.parent().unwrap_or(Path::new("/")).to_path_buf() };
                } else if resolved.is_file() {
                    g.block_if_secret(&resolved, "encrypting")?;
                    let name = name_text(&resolved);
                    let s = py_stem(&name);
                    stem = if s.is_empty() { name.clone() } else { s };
                    // A loose file goes in a folder of its stem, flagged, as the format records (flag bit2); decrypt gives the bare file back.
                    entries = vec![(format!("{stem}/{name}"), resolved.clone())];
                    flags |= cryptfmt::FLAG_SINGLE_FILE;
                    dest_dir = resolved.parent().unwrap_or(Path::new("/")).to_path_buf();
                } else {
                    return Err(ApiError::bad("not a file or folder"));
                }
            }
            g.resolve(Some(&dest_dir.to_string_lossy()), Perm::Write, false)?;
            if entries.is_empty() {
                return Err(ApiError::bad("nothing to encrypt"));
            }
            let dest = dest_dir.join(g.valid_name_str(&format!("{stem}{ENC_SUFFIX}"))?);
            if exists(&dest) {
                return Err(conflict_exists(&dest));
            }
            let tmp = seal_files(&app, g, &entries, passphrase(&body)?, flags)?;
            let tmp = Spooled(tmp);
            store_new(g, &tmp.0, &dest)?;
            Ok(ok(json!({"status": "ok", "name": name_text(&dest), "path": dest.to_string_lossy(), "left_out": left_out, "format": cryptfmt::VERSION})))
        })
    })
    .await
}

/// Open an encrypted file, within the size limit.
fn open_limited(g: &Guard, src: &Path) -> ApiResult<File> {
    let f = File::from(open_checked(g.folders, src, Want::File)?);
    if f.metadata()?.len() > *MAX_CRYPT_MB * 1024 * 1024 {
        return Err(too_large(format!("too large to decrypt in one go (more than {} MB)", *MAX_CRYPT_MB)));
    }
    Ok(f)
}

/// Copy at most MAX_EXTRACT_BYTES from `r` into a new spool file; a bigger result is refused.
fn spool_limited(app: &App, mut r: impl Read, bad: impl Fn() -> ApiError) -> ApiResult<Spooled> {
    let (path, f) = spool(app, "plain-")?;
    let path = Spooled(path);
    let mut w = io::BufWriter::new(f);
    let n = io::copy(&mut (&mut r).take(*MAX_EXTRACT_BYTES + 1), &mut w).map_err(|_| bad())?;
    if n > *MAX_EXTRACT_BYTES {
        return Err(too_large("the decrypted folder is larger than the allowed size"));
    }
    w.flush()?;
    Ok(path)
}

/// An age .tar.age (what this app wrote before it used the .crypt.tar format): its plain tar, streamed into `out`.
fn age_open_to(data: impl Read, pw: String, out: impl FnOnce(&mut dyn Read) -> ApiResult<Spooled>) -> ApiResult<Spooled> {
    let wrong = || ApiError::refused("wrong passphrase, or not an age file");
    let d = age::Decryptor::new(io::BufReader::new(data)).map_err(|_| wrong())?;
    let id = age::scrypt::Identity::new(age::secrecy::SecretString::from(pw));
    let mut r = d.decrypt(std::iter::once(&id as &dyn age::Identity)).map_err(|_| wrong())?;
    out(&mut r)
}

#[cfg(test)]
fn age_open(data: &[u8], pw: String) -> ApiResult<Vec<u8>> {
    let mut v = Vec::new();
    let d = age::Decryptor::new(data).map_err(|_| ApiError::refused("x"))?;
    let id = age::scrypt::Identity::new(age::secrecy::SecretString::from(pw));
    d.decrypt(std::iter::once(&id as &dyn age::Identity)).map_err(|_| ApiError::refused("x"))?.read_to_end(&mut v)?;
    Ok(v)
}

/// A .crypt.tar archive: its plain tar in a spool file (ungzipped for v4 and older), whether it holds one wrapped
/// loose file, and its version.
fn crypt_open(app: &App, src: File, pw: &str) -> ApiResult<(Spooled, bool, u8)> {
    let (path, f) = spool(app, "plain-")?;
    let plain = Spooled(path);
    let mut w = io::BufWriter::new(f);
    let (version, flags) = cryptfmt::open_to(pw, &mut io::BufReader::new(src), &mut w).map_err(|e| match e {
        cryptfmt::OpenError::Format(cryptfmt::Error::NotArchive) => ApiError::bad("not a .crypt.tar archive this version can read (format v2 to v6)"),
        cryptfmt::OpenError::Format(cryptfmt::Error::Keyfile) => ApiError::bad("this archive was made with a keyfile, which this app does not take"),
        cryptfmt::OpenError::Format(cryptfmt::Error::Integrity) => ApiError::refused("wrong passphrase, or the file was changed or cut short"),
        cryptfmt::OpenError::Io(e) => e.into(),
    })?;
    drop(w);
    let single = flags & cryptfmt::FLAG_SINGLE_FILE != 0;
    let mut magic = [0u8; 2];
    let gz = File::open(&plain.0)?.read_exact(&mut magic).is_ok() && magic == [0x1f, 0x8b];
    if gz {
        let bad = || ApiError::bad("the decrypted data is not a tar archive");
        let out = spool_limited(app, flate2::read::GzDecoder::new(io::BufReader::new(File::open(&plain.0)?)), bad)?;
        return Ok((out, single, version));
    }
    Ok((plain, single, version))
}

/// Unpack a decrypted tar beside `src`, into what it held; never over anything. `unwrap` drops the first path part
/// (the folder a loose file is wrapped in), so the bare file comes back.
fn unpack(app: &App, g: &Guard, plain: &Path, src: &Path, suffix: &str, dest_dir: &Path, unwrap: bool) -> ApiResult<PathBuf> {
    let not_tar = || ApiError::bad("the decrypted data is not a tar archive");
    let mut first = Vec::with_capacity(512);
    File::open(plain)?.take(512).read_to_end(&mut first)?;
    if !crate::api::extract::tar_block_ok(&first) {
        return Err(not_tar());
    }
    let rename = |n: String| -> Option<String> {
        let n = n.trim_start_matches("./").trim_matches('/').to_string();
        if n.is_empty() || n == "." {
            return None;
        }
        if !unwrap {
            return Some(n);
        }
        n.split_once('/').map(|(_, rest)| rest.to_string()).filter(|r| !r.is_empty())
    };
    // (name, is folder, size) of every member, before anything is written; None for one that is skipped.
    let mut members = Vec::new();
    let mut ar = tar::Archive::new(io::BufReader::new(File::open(plain)?));
    for e in ar.entries().map_err(|_| not_tar())? {
        let e = e.map_err(|_| not_tar())?;
        let kind = match e.header().entry_type() {
            tar::EntryType::Regular | tar::EntryType::Continuous => false,
            tar::EntryType::Directory => true,
            _ => return Err(ApiError::bad("the decrypted archive contains links or special files and was not unpacked")),
        };
        members.push(rename(String::from_utf8_lossy(&e.path_bytes()).into_owned()).map(|n| (n, kind, e.header().size().unwrap_or(0))));
    }
    let kept: Vec<&(String, bool, u64)> = members.iter().flatten().collect();
    if kept.is_empty() {
        return Err(ApiError::bad("the decrypted archive is empty"));
    }
    if kept.iter().map(|m| m.2).sum::<u64>() > *MAX_EXTRACT_BYTES || kept.len() > app.settings.max_archive_entries {
        return Err(too_large("the decrypted folder is larger than the allowed size"));
    }
    let tops: HashSet<String> = kept.iter().map(|m| m.0.split('/').next().unwrap_or("").to_string()).collect();
    // One top-level name (what Encrypt writes) comes back as itself; several are gathered in a folder named after the file.
    let sname = name_text(src);
    let root = if tops.len() == 1 { dest_dir.to_path_buf() } else { dest_dir.join(g.valid_name_str(&sname[..sname.len() - suffix.len()])?) };
    let result = if tops.len() == 1 { root.join(g.valid_name_str(tops.iter().next().unwrap())?) } else { root.clone() };
    if exists(&result) {
        return Err(conflict_exists(&result));
    }
    let plan = members.iter().map(|m| m.as_ref().map(|(n, d, _)| Ok((safe_member(g, &root, n)?, *d))).transpose()).collect::<ApiResult<Vec<_>>>()?;
    g.require_writable_parent(&result.join("x"), &mut HashSet::new())?;
    g.require_target_writable(&result)?;
    let mut made = Made::default();
    let written = (|| -> ApiResult<()> {
        let mut ar = tar::Archive::new(io::BufReader::new(File::open(plain)?));
        let mut plan = plan.into_iter();
        for e in ar.entries().map_err(|_| not_tar())? {
            let mut e = e.map_err(|_| not_tar())?;
            let Some(step) = plan.next() else { break };
            let Some((target, is_dir)) = step else { continue };
            if is_dir {
                if !target.is_dir() {
                    made.parent_fd(g, &target.join("x"))?;
                }
                continue;
            }
            let mut out = made.create(g, &target)?;
            io::copy(&mut e, &mut out)?;
        }
        Ok(())
    })();
    if let Err(e) = written {
        if std::fs::symlink_metadata(&result).is_ok_and(|m| m.is_dir()) {
            let _ = std::fs::remove_dir_all(&result);
        } else {
            let _ = std::fs::remove_file(&result);
        }
        made.undo();
        return Err(e);
    }
    Ok(result)
}

pub async fn decrypt(State(app): State<Arc<App>>, body: JsonBody) -> ApiResult<Response> {
    let _permit = heavy(&app).await?;
    let a = app.clone();
    blocking(move || {
        let app = a;
        let body = body.object()?;
        app.with_guard(|g| {
            let resolved = g.resolve(raw(&body, "path"), Perm::Read, false)?.path;
            let name = name_text(&resolved);
            let age = name.ends_with(AGE_SUFFIX);
            if !resolved.is_file() || !(age || name.ends_with(ENC_SUFFIX)) {
                return Err(ApiError::bad(format!("not a {ENC_SUFFIX} or {AGE_SUFFIX} file")));
            }
            let parent = resolved.parent().unwrap_or(Path::new("/")).to_string_lossy().into_owned();
            let dest_dir = g.resolve(Some(&parent), Perm::Write, false)?.path;
            let pw = passphrase(&body)?;
            let data = open_limited(g, &resolved)?;
            let (out, format) = if age {
                let bad = || ApiError::refused("wrong passphrase, or not an age file");
                let plain = age_open_to(data, pw, |r| spool_limited(&app, r, bad))?;
                (unpack(&app, g, &plain.0, &resolved, AGE_SUFFIX, &dest_dir, false)?, json!("age"))
            } else {
                let (plain, single, version) = crypt_open(&app, data, &pw)?;
                (unpack(&app, g, &plain.0, &resolved, ENC_SUFFIX, &dest_dir, single)?, json!(version))
            };
            Ok(ok(json!({"status": "ok", "name": name_text(&out), "path": out.to_string_lossy(), "is_dir": out.is_dir(), "format": format})))
        })
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A .tar.age made by the versions before 2026-11-26 still opens; a wrong passphrase does not.
    #[test]
    fn old_age_files_still_open() {
        let enc = age::Encryptor::with_user_passphrase(age::secrecy::SecretString::from("correct horse".to_string()));
        let mut out = Vec::new();
        let mut w = enc.wrap_output(&mut out).unwrap();
        w.write_all(b"tar bytes").unwrap();
        w.finish().unwrap();
        assert_eq!(age_open(&out, "correct horse".into()).unwrap(), b"tar bytes");
        assert!(age_open(&out, "wrong horse".into()).is_err());
    }
}
