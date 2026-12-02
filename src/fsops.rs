//! Filesystem changes through directory descriptors.
//!
//! Every change names its object as (folder descriptor, plain name): the folder was opened by `open_checked()` after
//! the allowlist check, so swapping a folder on the way for a symlink cannot redirect a create, rename, copy or delete
//! out of the allowlist. Trees are copied and removed the same way, one opened folder at a time, never following a
//! link (as Python's fd-based `shutil.rmtree` does, and further than its `copytree`).

use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::{Duration, Instant};

use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, RenameFlags, Stat, Timespec, Timestamps};
use rustix::io::Errno;

pub type Fd = OwnedFd;

pub fn file_type(st: &Stat) -> FileType {
    FileType::from_raw_mode(st.st_mode as _)
}

/// lstat of `name` in `dir`.
pub fn lstat(dir: impl AsFd, name: &OsStr) -> io::Result<Stat> {
    Ok(rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?)
}

pub fn lexists(dir: impl AsFd, name: &OsStr) -> bool {
    lstat(dir, name).is_ok()
}

/// A real folder (not a link to one) in `dir`.
pub fn is_real_dir(dir: impl AsFd, name: &OsStr) -> bool {
    lstat(dir, name).is_ok_and(|s| file_type(&s) == FileType::Directory)
}

pub fn open_dir(dir: impl AsFd, name: &OsStr) -> io::Result<Fd> {
    Ok(rustix::fs::openat(dir, name, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())?)
}

/// Open a folder the app itself owns (the state folder, the trash), creating it when missing.
pub fn open_own_dir(path: &Path) -> io::Result<Fd> {
    std::fs::create_dir_all(path)?;
    Ok(rustix::fs::open(path, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())?)
}

pub fn names(dir: impl AsFd) -> io::Result<Vec<OsString>> {
    let mut out = Vec::new();
    for de in Dir::read_from(dir)? {
        let de = de?;
        let n = de.file_name().to_bytes();
        if n != b"." && n != b".." {
            out.push(OsStr::from_bytes(n).to_os_string());
        }
    }
    Ok(out)
}

/// `n` random bytes as hex. Without a readable /dev/urandom (a chroot, a seccomp profile) the bytes come from the
/// clock, the process and a counter: an all-zero name made every temporary file collide, so each create after the
/// first failed with EEXIST.
pub fn random_hex(n: usize) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut b = vec![0u8; n];
    if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_err() {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0) as u64;
        let mut x = t ^ (u64::from(std::process::id()) << 32) ^ COUNTER.fetch_add(1, Ordering::Relaxed).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        for v in b.iter_mut() {
            // splitmix64 step: spreads the few changing bits over every byte
            x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = x;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            *v = (z ^ (z >> 31)) as u8;
        }
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A name for a temporary file nobody else will pick.
pub fn temp_name(prefix: &str) -> OsString {
    OsString::from(format!("{prefix}{}", random_hex(6)))
}

/// rename that refuses to replace what is at the target (Python checks first and then renames; here the check and the
/// rename are one step). A filesystem without RENAME_NOREPLACE falls back to check-then-rename.
pub fn rename_noreplace(from: impl AsFd, a: &OsStr, to: impl AsFd, b: &OsStr) -> io::Result<()> {
    match rustix::fs::renameat_with(&from, a, &to, b, RenameFlags::NOREPLACE) {
        Err(Errno::INVAL) | Err(Errno::NOSYS) => {
            if lexists(&to, b) {
                return Err(io::Error::from(Errno::EXIST));
            }
            Ok(rustix::fs::renameat(&from, a, &to, b)?)
        }
        r => Ok(r?),
    }
}

pub fn rename_replace(from: impl AsFd, a: &OsStr, to: impl AsFd, b: &OsStr) -> io::Result<()> {
    Ok(rustix::fs::renameat(from, a, to, b)?)
}

fn ts(sec: i64, nsec: i64) -> Timespec {
    Timespec { tv_sec: sec as _, tv_nsec: nsec as _ }
}

/// shutil.copystat: permission bits and times (a link's own times; links have no mode of their own on Linux).
fn copy_stat(st: &Stat, dir: impl AsFd, name: &OsStr) -> io::Result<()> {
    let times = Timestamps {
        last_access: ts(st.st_atime as i64, st.st_atime_nsec as i64),
        last_modification: ts(st.st_mtime as i64, st.st_mtime_nsec as i64),
    };
    if file_type(st) != FileType::Symlink {
        rustix::fs::chmodat(&dir, name, Mode::from_raw_mode(st.st_mode as u32 & 0o7777), AtFlags::empty())?;
    }
    rustix::fs::utimensat(&dir, name, &times, AtFlags::SYMLINK_NOFOLLOW)?;
    Ok(())
}

pub struct CopyOptions<'a> {
    /// Names a folder copy leaves out (copy_ignore): given the source folder's path and the name.
    pub skip: &'a dyn Fn(&Path, &OsStr) -> bool,
    pub left_out: usize,
}

/// shutil.copy2(follow_symlinks=False) or copytree(symlinks=True): `src_name` in `src_dir` becomes `dst_name` in
/// `dst_dir`, which must not exist. `src_path` is the source's path, for the skip rule only.
pub fn copy_item(src_dir: BorrowedFd, src_name: &OsStr, src_path: &Path, dst_dir: BorrowedFd, dst_name: &OsStr,
                 opts: &mut CopyOptions) -> io::Result<()> {
    let st = lstat(src_dir, src_name)?;
    match file_type(&st) {
        FileType::Symlink => {
            let target = rustix::fs::readlinkat(src_dir, src_name, Vec::new())?;
            rustix::fs::symlinkat(target.as_c_str(), dst_dir, dst_name)?;
            copy_stat(&st, dst_dir, dst_name)
        }
        FileType::Directory => {
            let from = open_dir(src_dir, src_name)?;
            rustix::fs::mkdirat(dst_dir, dst_name, Mode::from_raw_mode(0o777))?;
            let to = open_dir(dst_dir, dst_name)?;
            for n in names(&from)? {
                if (opts.skip)(src_path, &n) {
                    opts.left_out += 1;
                    continue;
                }
                copy_item(from.as_fd(), &n, &src_path.join(&n), to.as_fd(), &n, opts)?;
            }
            copy_stat(&st, dst_dir, dst_name)
        }
        FileType::RegularFile => {
            let from = rustix::fs::openat(src_dir, src_name, OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())?;
            let to = rustix::fs::openat(dst_dir, dst_name,
                                        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                                        Mode::from_raw_mode(0o600))?;
            let mut r = std::fs::File::from(from);
            let mut w = std::fs::File::from(to);
            if (st.st_blocks as u64) * 512 < st.st_size as u64 {
                copy_sparse(&mut r, &mut w, st.st_size as u64)?;
            } else {
                io::copy(&mut r, &mut w)?; // copy_file_range on Linux
            }
            copy_stat(&st, dst_dir, dst_name)
        }
        _ => Err(io::Error::other(format!("`{}` is a special file (a pipe, socket or device) and cannot be copied",
                                           src_name.to_string_lossy()))),
    }
}

/// A file with holes (a VM disk image, a database preallocated with truncate) keeps them: only its data ranges are
/// copied. A plain copy wrote every hole out as zeros, so a 2 GB sparse file took 2 GB more and a folder of disk images
/// could fill the disk.
fn copy_sparse(r: &mut std::fs::File, w: &mut std::fs::File, size: u64) -> io::Result<()> {
    use io::Seek;
    use rustix::fs::SeekFrom;
    let mut at = 0u64;
    while at < size {
        let data = match rustix::fs::seek(&*r, SeekFrom::Data(at)) {
            Ok(d) => d,
            Err(Errno::NXIO) => break, // only a hole is left
            Err(Errno::INVAL) => { // no SEEK_DATA here: copy the rest plainly
                r.seek(io::SeekFrom::Start(at))?;
                w.seek(io::SeekFrom::Start(at))?;
                io::copy(r, w)?;
                return Ok(());
            }
            Err(e) => return Err(e.into()),
        };
        if data >= size {
            break; // the file grew while it was copied: data past the size taken at the start is not copied
        }
        let hole = rustix::fs::seek(&*r, SeekFrom::Hole(data))?.min(size);
        r.seek(io::SeekFrom::Start(data))?;
        w.seek(io::SeekFrom::Start(data))?;
        io::copy(&mut Read::by_ref(r).take(hole - data), w)?;
        at = hole;
    }
    w.set_len(size)
}

/// Remove a file, a link or a whole folder (shutil.rmtree's descriptor walk: links are removed, never followed).
pub fn remove(dir: BorrowedFd, name: &OsStr) -> io::Result<()> {
    if is_real_dir(dir, name) {
        let d = open_dir(dir, name)?;
        for n in names(&d)? {
            remove(d.as_fd(), &n)?;
        }
        Ok(rustix::fs::unlinkat(dir, name, AtFlags::REMOVEDIR)?)
    } else {
        Ok(rustix::fs::unlinkat(dir, name, AtFlags::empty())?)
    }
}

/// shutil.move: rename, and across disks copy then remove (copied beside the target under a random hidden name first, so a
/// copy that fails midway leaves the source as it was and nothing at the target).
pub fn move_item(src_dir: BorrowedFd, src_name: &OsStr, src_path: &Path, dst_dir: BorrowedFd, dst_name: &OsStr,
                 replace: bool) -> io::Result<()> {
    let r = if replace {
        rename_replace(src_dir, src_name, dst_dir, dst_name)
    } else {
        rename_noreplace(src_dir, src_name, dst_dir, dst_name)
    };
    match r {
        Err(e) if e.raw_os_error() == Some(Errno::XDEV.raw_os_error()) => {}
        r => return r,
    }
    // A random hidden name: a fixed `<name>.partial` collided with a user's own file of that name (which the clean-up
    // below then deleted) and with a second move of the same name running at the same time.
    let part = temp_name(MOVE_PREFIX);
    // R499: noted before the first byte, so a crash leaves a trace the next start can clean up
    let note = journal::begin(dst_dir, &part)?;
    let mut opts = CopyOptions { skip: &|_, _| false, left_out: 0 };
    let copied = copy_item(src_dir, src_name, src_path, dst_dir, &part, &mut opts).and_then(|_| {
        if replace {
            rename_replace(dst_dir, &part, dst_dir, dst_name)
        } else {
            rename_noreplace(dst_dir, &part, dst_dir, dst_name)
        }
    });
    if let Err(e) = copied {
        let _ = remove(dst_dir, &part);
        journal::end(note);
        return Err(e);
    }
    journal::end(note);
    remove(src_dir, src_name)
}

/// The hidden name a move across disks copies under, beside its target.
pub const MOVE_PREFIX: &str = ".pcmanfm-move-";

/// R499: one small file per cross-disk copy in progress, holding the path of its partial copy. The partial name is
/// ours and random and the source is untouched until the copy has its final name, so after a crash the partial is
/// only ever a spare: removing it loses nothing.
pub mod journal {
    use super::*;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::path::PathBuf;
    use std::sync::OnceLock;

    static DIR: OnceLock<PathBuf> = OnceLock::new();

    /// Set once at start-up; without it (unit tests of other parts) moves keep no journal.
    pub fn init(dir: PathBuf) -> PathBuf {
        DIR.get_or_init(|| dir).clone()
    }

    pub(super) fn begin(dst_dir: BorrowedFd, part: &OsStr) -> io::Result<Option<PathBuf>> {
        match DIR.get() {
            Some(dir) => record(dir, dst_dir, part).map(Some),
            None => Ok(None),
        }
    }

    pub fn record(dir: &Path, dst_dir: BorrowedFd, part: &OsStr) -> io::Result<PathBuf> {
        std::fs::create_dir_all(dir)?;
        let parent = std::fs::read_link(format!("/proc/self/fd/{}", dst_dir.as_raw_fd()))?;
        let note = dir.join(part);
        let mut f = std::fs::File::create(&note)?;
        f.write_all(parent.join(part).as_os_str().as_bytes())?;
        f.sync_all()?;
        Ok(note)
    }

    pub(super) fn end(note: Option<PathBuf>) {
        if let Some(n) = note {
            let _ = std::fs::remove_file(n);
        }
    }

    /// At start-up (no move is running): remove the partial copies the notes name. A note stays when its folder is
    /// not there (an unmounted disk) or the removal fails, and is tried again at the next start.
    pub fn recover(dir: &Path) -> usize {
        let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
        let mut removed = 0;
        for entry in rd.flatten() {
            let name = entry.file_name();
            let Ok(raw) = std::fs::read(entry.path()) else { continue };
            let part = PathBuf::from(std::ffi::OsString::from_vec(raw));
            // Only ever a name of ours, and the one this note was written for.
            let ours = name.as_bytes().starts_with(MOVE_PREFIX.as_bytes()) && part.file_name() == Some(name.as_os_str());
            let Some(parent) = part.parent().filter(|_| ours) else {
                let _ = std::fs::remove_file(entry.path()); // unreadable or cut short: nothing it can safely name
                continue;
            };
            let Ok(parent) = std::fs::File::open(parent) else { continue };
            match remove(parent.as_fd(), &name) {
                Ok(()) => removed += 1,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(_) => continue,
            }
            let _ = std::fs::remove_file(entry.path());
        }
        removed
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn r499_start_up_removes_noted_partial_copies_and_nothing_else() {
            let t = std::env::temp_dir().join(format!("pcm-r499-{}", std::process::id()));
            let (notes, dst) = (t.join("notes"), t.join("dst"));
            std::fs::create_dir_all(dst.join(".pcmanfm-move-abc/sub")).unwrap();
            std::fs::write(dst.join(".pcmanfm-move-abc/sub/half"), "x").unwrap();
            std::fs::write(dst.join(".pcmanfm-move-keep"), "no note names me").unwrap();
            std::fs::write(dst.join("users.txt"), "keep").unwrap();
            let d = std::fs::File::open(&dst).unwrap();
            record(&notes, d.as_fd(), OsStr::new(".pcmanfm-move-abc")).unwrap();
            // A note pointing at a name that is not ours is dropped, its target left alone.
            std::fs::write(notes.join("evil"), dst.join("users.txt").as_os_str().as_bytes()).unwrap();
            assert_eq!(recover(&notes), 1);
            assert!(!dst.join(".pcmanfm-move-abc").exists());
            assert!(dst.join(".pcmanfm-move-keep").exists() && dst.join("users.txt").exists());
            assert_eq!(std::fs::read_dir(&notes).unwrap().count(), 0);
            std::fs::remove_dir_all(&t).unwrap();
        }
    }
}

/// Write a whole file into the file that is there (its inode, so its hard links, owner and mode stay).
pub fn write_in_place(dir: BorrowedFd, name: &OsStr, data: &[u8]) -> io::Result<()> {
    let fd = rustix::fs::openat(dir, name, OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())?;
    let mut f = std::fs::File::from(fd);
    f.write_all(data)?;
    f.set_len(data.len() as u64)?;
    f.sync_all()
}

/// Write a whole file by replacing it: a temporary `.pcmanfm-*` file beside it, then a rename over the name.
pub fn atomic_write(dir: BorrowedFd, name: &OsStr, data: &[u8], mode: u32) -> io::Result<()> {
    atomic_write_as(dir, name, data, mode, true)
}

/// atomic_write for a new file: fails with EEXIST, writing nothing, when the name was taken meanwhile.
pub fn atomic_create(dir: BorrowedFd, name: &OsStr, data: &[u8], mode: u32) -> io::Result<()> {
    atomic_write_as(dir, name, data, mode, false)
}

fn atomic_write_as(dir: BorrowedFd, name: &OsStr, data: &[u8], mode: u32, replace: bool) -> io::Result<()> {
    let tmp = temp_name(".pcmanfm-");
    let fd = rustix::fs::openat(dir, &tmp, OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                                Mode::from_raw_mode(0o600))?;
    let done = (|| -> io::Result<()> {
        let mut f = std::fs::File::from(fd);
        f.write_all(data)?;
        rustix::fs::fchmod(&f, Mode::from_raw_mode(mode))?;
        // On disk before the rename: otherwise a crash soon after a save can leave the name pointing at an empty file
        // (ext4 and xfs may commit the rename before the data).
        f.sync_all()?;
        drop(f);
        if replace { rename_replace(dir, &tmp, dir, name) } else { rename_noreplace(dir, &tmp, dir, name) }
    })();
    if done.is_err() {
        let _ = rustix::fs::unlinkat(dir, &tmp, AtFlags::empty());
    }
    done
}

pub fn set_times(dir: BorrowedFd, name: &OsStr, atime: (i64, i64), mtime: (i64, i64)) -> io::Result<()> {
    let t = Timestamps { last_access: ts(atime.0, atime.1), last_modification: ts(mtime.0, mtime.1) };
    Ok(rustix::fs::utimensat(dir, name, &t, AtFlags::SYMLINK_NOFOLLOW)?)
}

/// Size for the trash list: a folder's content, counted for `seconds` at most (then a lower bound).
pub fn tree_bytes(dir: BorrowedFd, name: &OsStr, seconds: f64) -> u64 {
    let Ok(st) = lstat(dir, name) else { return 0 };
    if file_type(&st) != FileType::Directory {
        return st.st_size as u64;
    }
    let deadline = Instant::now() + Duration::from_secs_f64(seconds);
    let (mut total, mut seen) = (0u64, 0usize);
    // Pending folders wait as (parent, name) and are opened when their turn comes: opened up front, a wide folder
    // held one descriptor per subfolder at once.
    let root = match open_dir(dir, name) {
        Ok(d) => std::sync::Arc::new(d),
        Err(_) => return 0,
    };
    let mut stack: Vec<(std::sync::Arc<OwnedFd>, Option<OsString>)> = vec![(root, None)];
    while let Some((parent, sub)) = stack.pop() {
        let d = match sub {
            None => parent,
            Some(n) => match open_dir(&parent, &n) {
                Ok(d) => std::sync::Arc::new(d),
                Err(_) => continue,
            },
        };
        for n in names(&d).unwrap_or_default() {
            let Ok(s) = lstat(&d, &n) else { continue };
            if file_type(&s) == FileType::Directory {
                stack.push((d.clone(), Some(n)));
                continue;
            }
            total += s.st_size as u64;
            seen += 1;
            if seen > 20_000 || (seen % 256 == 0 && Instant::now() > deadline) {
                return total;
            }
        }
        if Instant::now() > deadline {
            break;
        }
    }
    total
}

/// One entry met by `walk()`: the folder it is in (relative to the walk's root), its name, and its lstat.
pub struct Walked<'a> {
    /// Borrowed from the folder being read: it was cloned for every entry (a Vec of names per file walked).
    pub rel: &'a [OsString],
    pub name: OsString,
    pub st: Stat,
}

impl Walked<'_> {
    pub fn is_dir(&self) -> bool {
        file_type(&self.st) == FileType::Directory
    }
}

/// Breadth first, shallow entries first (a walk cut short has seen every top folder), never following a link. Entries
/// `hidden` says to skip are left out with everything below them. `budget` counts entries down and the walk stops
/// when it goes below zero or `deadline` passes; the caller reads both afterwards to tell a cut-short walk.
pub fn walk(root: BorrowedFd, deadline: Instant, budget: &mut i64, hidden: &dyn Fn(&str) -> bool, each: impl FnMut(&Walked)) {
    walk_noting(root, deadline, budget, hidden, each, |_| {});
}

/// walk, and `unreadable` hears of every folder below the root it could not open or list (no permission), whose
/// contents the walk therefore never saw.
pub fn walk_noting(root: BorrowedFd, deadline: Instant, budget: &mut i64, hidden: &dyn Fn(&str) -> bool, mut each: impl FnMut(&Walked),
                   mut unreadable: impl FnMut(&[OsString])) {
    let mut queue: std::collections::VecDeque<Vec<OsString>> = std::collections::VecDeque::from([Vec::new()]);
    while let Some(rel) = queue.pop_front() {
        let dir = if rel.is_empty() {
            match rustix::io::fcntl_dupfd_cloexec(root, 0) {
                Ok(fd) => fd,
                Err(_) => continue,
            }
        } else {
            let path: std::path::PathBuf = rel.iter().collect();
            let how = rustix::fs::ResolveFlags::NO_SYMLINKS | rustix::fs::ResolveFlags::BENEATH;
            match rustix::fs::openat2(root, &path, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty(), how) {
                Ok(fd) => fd,
                Err(_) => {
                    unreadable(&rel);
                    continue;
                }
            }
        };
        let Ok(list) = names(&dir) else {
            unreadable(&rel);
            continue;
        };
        for name in list {
            if hidden(&name.to_string_lossy()) {
                continue;
            }
            let Ok(st) = lstat(&dir, &name) else { continue };
            *budget -= 1;
            if *budget < 0 || Instant::now() > deadline {
                return;
            }
            let w = Walked { rel: &rel, name, st };
            each(&w);
            if w.is_dir() {
                let mut next = rel.clone();
                next.push(w.name);
                queue.push_back(next);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("pcmanfm2-fsops-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn copy_keeps_holes() {
        let d = std::env::temp_dir().join(temp_name("pcm-sparse-"));
        std::fs::create_dir(&d).unwrap();
        let f = std::fs::File::create(d.join("s")).unwrap();
        f.set_len(64 << 20).unwrap();
        use std::os::unix::fs::FileExt;
        f.write_at(b"middle", 32 << 20).unwrap();
        drop(f);
        let dir = open_dir(rustix::fs::CWD, d.as_os_str()).unwrap();
        let mut opts = CopyOptions { skip: &|_, _| false, left_out: 0 };
        copy_item(dir.as_fd(), OsStr::new("s"), &d.join("s"), dir.as_fd(), OsStr::new("t"), &mut opts).unwrap();
        let a = std::fs::read(d.join("s")).unwrap();
        assert_eq!(a, std::fs::read(d.join("t")).unwrap());
        use std::os::unix::fs::MetadataExt;
        assert!(std::fs::metadata(d.join("t")).unwrap().blocks() * 512 < 4 << 20);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_move_across_disks_leaves_a_users_partial_file_alone() {
        // Needs two file systems: /dev/shm (tmpfs) and the build folder. Skipped where they are one.
        let a = std::path::PathBuf::from("/dev/shm").join(temp_name("pcm-xdev-"));
        let b = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target").join(temp_name("pcm-xdev-"));
        if std::fs::create_dir(&a).is_err() {
            return;
        }
        std::fs::create_dir_all(&b).unwrap();
        use std::os::unix::fs::MetadataExt;
        if std::fs::metadata(&a).unwrap().dev() != std::fs::metadata(&b).unwrap().dev() {
            std::fs::write(a.join("f.txt"), "moved").unwrap();
            std::fs::write(b.join("f.txt.partial"), "the user's own").unwrap();
            let (from, to) = (open_own_dir(&a).unwrap(), open_own_dir(&b).unwrap());
            move_item(from.as_fd(), OsStr::new("f.txt"), &a.join("f.txt"), to.as_fd(), OsStr::new("f.txt"), false).unwrap();
            assert_eq!(std::fs::read_to_string(b.join("f.txt")).unwrap(), "moved");
            assert_eq!(std::fs::read_to_string(b.join("f.txt.partial")).unwrap(), "the user's own");
            assert!(!a.join("f.txt").exists());
            // A move that fails (the name is taken) cleans up only its own partial copy.
            std::fs::write(a.join("g.txt"), "x").unwrap();
            std::fs::write(b.join("g.txt"), "theirs").unwrap();
            std::fs::write(b.join("g.txt.partial"), "keep me").unwrap();
            assert!(move_item(from.as_fd(), OsStr::new("g.txt"), &a.join("g.txt"), to.as_fd(), OsStr::new("g.txt"), false).is_err());
            assert_eq!(std::fs::read_to_string(b.join("g.txt.partial")).unwrap(), "keep me");
            assert_eq!(names(&to).unwrap().len(), 4, "no temporary copy is left behind");
        }
        let _ = std::fs::remove_dir_all(&a);
        let _ = std::fs::remove_dir_all(&b);
    }

    #[test]
    fn copy_tree_keeps_links_and_skips() {
        let d = tmp("copy");
        std::fs::create_dir_all(d.join("a/sub")).unwrap();
        std::fs::write(d.join("a/sub/f.txt"), "x").unwrap();
        std::fs::write(d.join("a/.env"), "secret").unwrap();
        symlink("/etc/passwd", d.join("a/link")).unwrap();
        let root = open_own_dir(&d).unwrap();
        let mut opts = CopyOptions { skip: &|_, n| n == ".env", left_out: 0 };
        copy_item(root.as_fd(), OsStr::new("a"), &d.join("a"), root.as_fd(), OsStr::new("b"), &mut opts).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("b/sub/f.txt")).unwrap(), "x");
        assert_eq!(std::fs::read_link(d.join("b/link")).unwrap(), Path::new("/etc/passwd"));
        assert!(!d.join("b/.env").exists());
        assert_eq!(opts.left_out, 1);
        remove(root.as_fd(), OsStr::new("b")).unwrap();
        assert!(!d.join("b").exists() && d.join("a/sub/f.txt").exists());
        // remove() takes the link away, not what it points at
        remove(root.as_fd(), OsStr::new("a")).unwrap();
        assert!(Path::new("/etc/passwd").exists());
    }

    #[test]
    fn noreplace_and_atomic_write() {
        let d = tmp("ren");
        std::fs::write(d.join("x"), "1").unwrap();
        std::fs::write(d.join("y"), "2").unwrap();
        let root = open_own_dir(&d).unwrap();
        assert!(rename_noreplace(&root, OsStr::new("x"), &root, OsStr::new("y")).is_err());
        assert_eq!(std::fs::read_to_string(d.join("y")).unwrap(), "2");
        atomic_write(root.as_fd(), OsStr::new("y"), b"new", 0o640).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("y")).unwrap(), "new");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(d.join("y")).unwrap().permissions().mode() & 0o777, 0o640);
        assert_eq!(names(&root).unwrap().len(), 2);
    }
}
