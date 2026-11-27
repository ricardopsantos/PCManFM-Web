//! The allowlist boundary. Every filesystem access goes through here:
//!
//! 1. `resolve()` maps a client path to a real path (symlinks followed, like Python's `Path.resolve()`), then checks
//!    it against the allowlist, the trash folder and the denylist: the same decisions as the Python server.
//! 2. `open_checked()` then opens *that* path without trusting the path again: it starts from the allowlist entry's
//!    folder and opens one component at a time with `O_NOFOLLOW`. A component swapped for a symlink between the
//!    check and the open makes the open fail instead of following the link out (the race `canonicalize()` alone has).

use std::ffi::OsString;
use std::io;
use std::os::fd::OwnedFd;
use std::path::{Component, Path, PathBuf};

use rustix::fs::{Mode, OFlags};

use crate::config::{Folders, Perm, TRASH_DIR_NAME};
use crate::error::ApiError;
use crate::security::names::{hidden_secret_name, DenyList};

enum Part {
    Name(OsString),
    /// A symlink's target has been resolved: record it for the link at this path (Python pushes None, then the path).
    Done(PathBuf),
}

/// posixpath.realpath(strict=False) of Python 3.13, step for step: symlinks are followed where they exist, a missing
/// or unreadable part is kept as written, and a symlink loop leaves the looping link in place instead of failing.
/// Relative paths are taken from `/`: the server only resolves absolute ones.
pub fn realpath(p: &Path) -> io::Result<PathBuf> {
    use std::collections::HashMap;
    use std::os::unix::ffi::OsStrExt;
    let split = |p: &Path| -> Vec<Part> {
        p.as_os_str().as_bytes().split(|b| *b == b'/').rev().map(|s| Part::Name(std::ffi::OsStr::from_bytes(s).into())).collect()
    };
    let mut rest = split(p);
    let mut part_count = rest.len();
    let mut path = PathBuf::from("/");
    let mut seen: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
    while part_count > 0 {
        let name = match rest.pop() {
            Some(Part::Done(link)) => {
                seen.insert(link, Some(path.clone()));
                continue;
            }
            Some(Part::Name(n)) => n,
            None => break,
        };
        part_count -= 1;
        if name.is_empty() || name == "." {
            continue;
        }
        if name == ".." {
            path.pop();
            continue;
        }
        let newpath = path.join(&name);
        let target = match std::fs::symlink_metadata(&newpath) {
            Ok(m) if !m.file_type().is_symlink() => {
                path = newpath;
                continue;
            }
            Ok(_) => {
                if let Some(cached) = seen.get(&newpath) {
                    // A link met again: its resolved target, or (still unresolved) a loop, left as it is.
                    path = cached.clone().unwrap_or(newpath);
                    continue;
                }
                std::fs::read_link(&newpath)
            }
            Err(e) => Err(e),
        };
        let Ok(target) = target else {
            path = newpath;
            continue;
        };
        if target.is_absolute() {
            path = PathBuf::from("/");
        }
        seen.insert(newpath.clone(), None);
        rest.push(Part::Done(newpath));
        let parts = split(&target);
        part_count += parts.len();
        rest.extend(parts);
    }
    Ok(path)
}

/// What every check needs: the allowlist as it is now, the denylist and the Redact-secrets switch.
pub struct Guard<'a> {
    pub folders: &'a Folders,
    pub deny: &'a DenyList,
    /// Read once per request: checked per name, a listing of 5,000 entries stat'ed redact.json 5,000 times.
    pub redact_on: bool,
    /// (device, inode) of the app's own folders (state, refusal log): never reachable through the API, under whatever
    /// path they are also mounted (R489).
    pub own: &'a [(u64, u64)],
}

/// Folder path -> is one of the app's own folders. Ancestors repeat across requests, so each is stat'ed once.
static OWN_CACHE: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<PathBuf, bool>>> =
    std::sync::LazyLock::new(Default::default);

/// (device, inode) of each folder that exists.
pub fn dir_ids(dirs: &[&Path]) -> Vec<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    dirs.iter().filter_map(|d| std::fs::metadata(d).ok().filter(|m| m.is_dir()).map(|m| (m.dev(), m.ino()))).collect()
}

pub struct Resolved {
    pub path: PathBuf,
}

impl Guard<'_> {
    /// A name nobody may reach: the denylist, and key material while Redact secrets is on.
    pub fn denied_name(&self, name: &str) -> bool {
        self.deny.matches(name) || (self.redact_on && hidden_secret_name(name))
    }

    pub fn hidden_from_walk(&self, name: &str) -> bool {
        name == TRASH_DIR_NAME || self.denied_name(name)
    }

    /// `resolved` is one of the app's own folders or inside one.
    pub fn inside_own(&self, resolved: &Path) -> bool {
        use std::os::unix::fs::MetadataExt;
        if self.own.is_empty() {
            return false;
        }
        let mut cache = OWN_CACHE.lock().unwrap();
        if cache.len() > 50_000 {
            cache.clear();
        }
        resolved.ancestors().any(|a| {
            *cache.entry(a.to_path_buf()).or_insert_with(|| {
                std::fs::symlink_metadata(a).is_ok_and(|m| m.is_dir() && self.own.contains(&(m.dev(), m.ino())))
            })
        })
    }

    fn rel_parts(&self, resolved: &Path) -> Vec<String> {
        let root = self.folders.outermost(resolved).map(|e| e.path.clone()).unwrap_or_default();
        resolved
            .strip_prefix(&root)
            .map(|rel| rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect())
            .unwrap_or_default()
    }

    /// Non-aborting form of resolve()'s checks, for a path that is already resolved.
    pub fn path_allowed(&self, resolved: &Path, perm: Perm) -> bool {
        match self.folders.match_entry(resolved) {
            Some(e) if e.grants(perm) => {
                let rel = self.rel_parts(resolved);
                !rel.iter().any(|p| p == TRASH_DIR_NAME) && !rel.iter().any(|p| self.denied_name(p)) && !self.inside_own(resolved)
            }
            _ => false,
        }
    }

    /// Map a client path to a real path inside the allowlist, or refuse. `link` resolves only the parent, so the
    /// operation acts on a symlink itself (delete, rename, move) instead of whatever it points at.
    pub fn resolve(&self, raw: Option<&str>, perm: Perm, link: bool) -> Result<Resolved, ApiError> {
        let raw = match raw {
            Some(r) if !r.is_empty() && !r.contains('\0') => r,
            _ => return Err(ApiError::bad("missing or invalid path")),
        };
        let p = Path::new(raw);
        if !p.is_absolute() {
            return Err(ApiError::bad("path must be absolute"));
        }
        let unresolvable = |_| ApiError::bad("unresolvable path");
        let path = if link {
            let name = match p.components().next_back() {
                Some(Component::Normal(n)) => n.to_os_string(),
                _ => return Err(ApiError::bad("invalid path")),
            };
            realpath(p.parent().unwrap_or(Path::new("/"))).map_err(unresolvable)?.join(name)
        } else {
            realpath(p).map_err(unresolvable)?
        };
        let Some(entry) = self.folders.match_entry(&path) else {
            return Err(ApiError::refused("outside the allowed folders"));
        };
        let rel = self.rel_parts(&path);
        if rel.iter().any(|p| p == TRASH_DIR_NAME) {
            return Err(ApiError::refused("the trash folder is not directly accessible"));
        }
        if rel.iter().any(|p| self.denied_name(p)) {
            return Err(ApiError::refused("this path is blocked by the denylist"));
        }
        if self.inside_own(&path) {
            return Err(ApiError::refused("the app's own data folder is not accessible"));
        }
        if !entry.grants(perm) {
            return Err(ApiError::refused(format!("{} is not permitted here", perm.name())));
        }
        Ok(Resolved { path })
    }

    pub fn is_root(&self, resolved: &Path) -> bool {
        self.folders.entries.iter().any(|e| e.path == resolved)
    }

    /// Allowlist entries strictly inside `resolved` (Python: `resolved in e.path.parents`).
    fn nested<'b>(&'b self, resolved: &'b Path) -> impl Iterator<Item = &'b crate::config::Entry> + 'b {
        self.folders.entries.iter().filter(move |e| e.path != resolved && e.path.starts_with(resolved))
    }

    /// A folder operation must also be allowed by every nested allowlist entry.
    pub fn require_tree_perm(&self, resolved: &Path, perm: Perm) -> Result<(), ApiError> {
        match self.nested(resolved).find(|e| !e.grants(perm)) {
            Some(e) => Err(ApiError::refused(format!("{} is not permitted on nested folder {}", perm.name(), e.label))),
            None => Ok(()),
        }
    }

    /// Renaming or moving a folder would silently detach any allowlist entry inside it.
    pub fn refuse_if_holds_entry(&self, resolved: &Path) -> Result<(), ApiError> {
        match self.nested(resolved).next() {
            Some(e) => Err(ApiError::new(
                axum::http::StatusCode::CONFLICT,
                format!("this folder contains the allowlisted folder {} and cannot be renamed or moved", e.label),
            )),
            None => Ok(()),
        }
    }

    /// `target` (its parent already resolved) is about to come into existence. The deepest entry covering that very
    /// path must grant write, and so must every entry beneath it: a read-only entry that does not exist on disk yet
    /// cannot be created from its writable parent, nor arrive inside a folder moved into place.
    pub fn require_target_writable(&self, target: &Path) -> Result<(), ApiError> {
        match self.folders.match_entry(target) {
            Some(e) if e.write => self.require_tree_perm(target, Perm::Write),
            _ => Err(ApiError::refused("write is not permitted here")),
        }
    }

    /// `target` is about to be created, perhaps with missing parent folders: its nearest existing ancestor must
    /// resolve inside the allowlist with write permission and be a folder.
    pub fn require_writable_parent(&self, target: &Path, seen: &mut std::collections::HashSet<PathBuf>) -> Result<(), ApiError> {
        self.require_target_writable(target)?;
        let mut anc = target.parent().unwrap_or(Path::new("/")).to_path_buf();
        while std::fs::metadata(&anc).is_err() && anc.parent().is_some() {
            anc.pop();
        }
        if !seen.insert(anc.clone()) {
            return Ok(());
        }
        let r = self.resolve(Some(&anc.to_string_lossy()), Perm::Write, false)?;
        if !r.path.is_dir() {
            return Err(ApiError::bad("a parent of the destination is not a folder"));
        }
        Ok(())
    }

    pub fn valid_name(&self, name: Option<&serde_json::Value>) -> Result<String, ApiError> {
        let name = match name {
            Some(serde_json::Value::String(s)) => s.as_str(),
            _ => return Err(ApiError::bad("invalid name")),
        };
        self.valid_name_str(name)
    }

    pub fn valid_name_str(&self, name: &str) -> Result<String, ApiError> {
        if name.is_empty() || name == "." || name == ".." || name.contains('/')
            || name.chars().any(|c| (c as u32) < 32 || c as u32 == 127) || name.len() > 255 {
            return Err(ApiError::bad("invalid name"));
        }
        if name == TRASH_DIR_NAME || self.denied_name(name) {
            return Err(ApiError::refused("this name is blocked"));
        }
        Ok(name.to_string())
    }

    pub fn is_secret_file(&self, path: &Path) -> bool {
        self.redact_on && crate::security::names::is_secret_path(path)
    }

    pub fn block_if_secret(&self, path: &Path, what: &str) -> Result<(), ApiError> {
        if self.is_secret_file(path) {
            return Err(ApiError::refused(format!("{what} is blocked for secret files while Redact secrets is on")));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Want {
    Dir,
    File,
}

#[cfg(target_os = "linux")]
const WALK_FLAGS: OFlags = OFlags::PATH;
#[cfg(not(target_os = "linux"))]
const WALK_FLAGS: OFlags = OFlags::RDONLY;

/// Open a path that resolve() has checked, from its allowlist entry down, never following a symlink on the way.
/// The path has no symlinks in it (resolve() followed them all), so a symlink met now was put there after the
/// check: that open fails with "the path changed" (409) instead of leaving the allowlist.
pub fn open_checked(folders: &Folders, resolved: &Path, want: Want) -> Result<OwnedFd, ApiError> {
    let entry = folders.match_entry(resolved).ok_or_else(|| ApiError::refused("outside the allowed folders"))?;
    let rel: Vec<OsString> = match resolved.strip_prefix(&entry.path) {
        Ok(r) => r.components().map(|c| c.as_os_str().to_os_string()).collect(),
        Err(_) => return Err(ApiError::refused("outside the allowed folders")),
    };
    let last_flags = match want {
        Want::Dir => OFlags::RDONLY | OFlags::DIRECTORY,
        // NONBLOCK: a FIFO swapped in after the check cannot hang the request on open().
        Want::File => OFlags::RDONLY | OFlags::NONBLOCK,
    } | OFlags::CLOEXEC;
    let changed = |e: rustix::io::Errno| -> ApiError {
        if e == rustix::io::Errno::LOOP || e == rustix::io::Errno::NOTDIR {
            ApiError::new(axum::http::StatusCode::CONFLICT, "the path changed while it was being opened; try again")
        } else {
            ApiError::from(io::Error::from(e))
        }
    };
    if rel.is_empty() {
        // The entry's own folder: written in folders.json and resolved when the file was read.
        return rustix::fs::open(&entry.path, last_flags, Mode::empty()).map_err(changed);
    }
    let mut fd = rustix::fs::open(&entry.path, WALK_FLAGS | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())
        .map_err(changed)?;
    for (i, name) in rel.iter().enumerate() {
        let last = i + 1 == rel.len();
        let flags = if last { last_flags } else { WALK_FLAGS | OFlags::DIRECTORY | OFlags::CLOEXEC };
        fd = rustix::fs::openat(&fd, name.as_os_str(), flags | OFlags::NOFOLLOW, Mode::empty()).map_err(changed)?;
    }
    Ok(fd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pcmanfm2-paths-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        realpath(&d).unwrap()
    }

    #[test]
    fn realpath_follows_links_and_keeps_missing_tails() {
        let d = tmp("real");
        std::fs::create_dir(d.join("a")).unwrap();
        symlink(d.join("a"), d.join("l")).unwrap();
        symlink("a/../a", d.join("rel")).unwrap();
        assert_eq!(realpath(&d.join("l/x/../y")).unwrap(), d.join("a/y"));
        assert_eq!(realpath(&d.join("rel")).unwrap(), d.join("a"));
        assert_eq!(realpath(&d.join("missing/../a")).unwrap(), d.join("a"));
        symlink(d.join("loop2"), d.join("loop1")).unwrap();
        symlink(d.join("loop1"), d.join("loop2")).unwrap();
        // Python 3.13 answers the looping link itself, with the rest of the path after it.
        assert_eq!(realpath(&d.join("loop1/x")).unwrap(), d.join("loop1/x"));
        // The same link twice is a cached answer, not a loop.
        assert_eq!(realpath(&d.join("l/../l/z")).unwrap(), d.join("a/z"));
    }

    #[test]
    fn a_folder_swapped_for_a_symlink_after_the_check_is_not_followed() {
        use crate::config::Entry;
        let d = tmp("race");
        let (root, outside) = (d.join("root"), d.join("outside"));
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(root.join("a/f.txt"), "mine").unwrap();
        std::fs::write(outside.join("f.txt"), "secret").unwrap();
        let entry = Entry { path: root.clone(), label: "r".into(), read: true, write: false, delete: false, moves: false };
        let folders = Folders::new(vec![entry]);
        let deny = DenyList::from_globs::<&str>(&[]);
        let g = Guard { folders: &folders, deny: &deny, redact_on: true, own: &[] };

        let checked = g.resolve(Some(root.join("a/f.txt").to_str().unwrap()), Perm::Read, false).unwrap();
        assert!(open_checked(&folders, &checked.path, Want::File).is_ok());
        assert!(open_checked(&folders, &root.join("a"), Want::Dir).is_ok());

        // The attacker's move, between the check and the open: `a` becomes a link out of the allowlist.
        std::fs::rename(root.join("a"), d.join("a-moved")).unwrap();
        symlink(&outside, root.join("a")).unwrap();
        for (path, want) in [(root.join("a/f.txt"), Want::File), (root.join("a"), Want::Dir)] {
            let err = open_checked(&folders, &path, want).err().expect("must not open through the link");
            assert_eq!(err.status, axum::http::StatusCode::CONFLICT, "{path:?}");
        }
        // Checked again, the same path is now refused outright.
        let again = g.resolve(Some(root.join("a/f.txt").to_str().unwrap()), Perm::Read, false);
        assert_eq!(again.err().unwrap().status, axum::http::StatusCode::FORBIDDEN);

        // A file swapped for a symlink (even to a file inside the allowlist) is refused too: links are resolved by
        // resolve(), never by the open.
        std::fs::remove_file(root.join("a")).unwrap();
        std::fs::rename(d.join("a-moved"), root.join("a")).unwrap();
        std::fs::remove_file(root.join("a/f.txt")).unwrap();
        symlink(outside.join("f.txt"), root.join("a/f.txt")).unwrap();
        assert_eq!(open_checked(&folders, &checked.path, Want::File).err().unwrap().status, axum::http::StatusCode::CONFLICT);
        // And a FIFO swapped in cannot hang the open.
        std::fs::remove_file(root.join("a/f.txt")).unwrap();
        rustix::fs::mknodat(rustix::fs::CWD, root.join("a/f.txt"), rustix::fs::FileType::Fifo, Mode::from_raw_mode(0o600), 0).unwrap();
        let fd = open_checked(&folders, &checked.path, Want::File).unwrap();
        let st = rustix::fs::fstat(&fd).unwrap();
        assert_eq!(rustix::fs::FileType::from_raw_mode(st.st_mode as _), rustix::fs::FileType::Fifo);
    }
}
