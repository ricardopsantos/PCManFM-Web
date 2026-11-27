//! The `.crypt.tar` archive format, written and read here in-process: no service, no shell tool.
//!
//! The format is versioned by its first four bytes; a reference implementation outside this repository writes the
//! same bytes, and the test below checks both ways against it when `PCMANFM_CRYPT_TOOL` names it. Version 6, the
//! one written:
//!
//! ```text
//!   "D2V6" . flags(1) . ciphertext . hmac(32) . sha256(flags . ciphertext . hmac)
//!   ciphertext = "Salted__" . salt(8) . AES-256-CBC(tar), PKCS#7 padded            (what `openssl enc -pbkdf2` writes)
//!   key . iv   = PBKDF2-HMAC-SHA256(passphrase, salt, 600 000 rounds, 48 bytes)
//!   mac key    = PBKDF2-HMAC-SHA256(passphrase, "D2V4-mac" . salt, 600 000 rounds, 32 bytes)
//!   hmac       = HMAC-SHA256(mac key, flags . ciphertext)
//!   flags      : bit0 a per-file passphrase, bit1 a keyfile, bit2 a loose file wrapped in a folder of its stem
//! ```
//!
//! The trailing sha256 needs no passphrase: it lets anyone holding the file check it arrived whole.
//! Reading also takes v5 (same layout, 200 000 rounds), v4 (no flags byte, gzipped tar) and v2/v3 (HMAC keyed with the
//! raw passphrase). A keyfile (flags bit1) is not supported here.
//!
//! WHEN THE FORMAT GETS A NEW VERSION: add the new magic to `params()`, move `WRITE` to it, keep the old ones readable,
//! and run the test below against the reference tool of that version. `VERSION` is what the page shows.

use std::io::{self, Read, Seek, SeekFrom, Write};

use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use hmac::{Hmac, Mac};
use sha2_10::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

/// The version new archives are written in.
pub const VERSION: u8 = 6;
const WRITE: &[u8; 4] = b"D2V6";
const ITER_V6: u32 = 600_000;
const ITER_OLD: u32 = 200_000;

pub const FLAG_PASSPHRASE: u8 = 1;
pub const FLAG_KEYFILE: u8 = 2;
pub const FLAG_SINGLE_FILE: u8 = 4;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// Not a .crypt.tar archive, or one of a version this build does not read.
    NotArchive,
    /// The archive needs a keyfile, which this app does not take.
    Keyfile,
    /// Wrong passphrase, or the file was changed or cut short.
    Integrity,
}

/// What a header says about the bytes after it.
struct Params {
    version: u8,
    cipher_start: usize,
    trailer: usize,
    iter: u32,
    derived_mac: bool,
    flags: Option<u8>,
}

fn params(data: &[u8]) -> Result<Params, Error> {
    let p = |version, cipher_start, trailer, iter, derived_mac| Params { version, cipher_start, trailer, iter, derived_mac, flags: None };
    let mut out = match data.get(..4) {
        Some(b"D2V6") => p(6, 5, 64, ITER_V6, true),
        Some(b"D2V5") => p(5, 5, 64, ITER_OLD, true),
        Some(b"D2V4") => p(4, 4, 64, ITER_OLD, true),
        Some(b"D2V3") => p(3, 4, 64, ITER_OLD, false),
        Some(b"D2V2") => p(2, 4, 32, ITER_OLD, false),
        _ => return Err(Error::NotArchive),
    };
    // The smallest real one: header, salt header, one AES block, trailer.
    if data.len() < out.cipher_start + 16 + 16 + out.trailer {
        return Err(Error::NotArchive);
    }
    if out.cipher_start == 5 {
        out.flags = Some(data[4]);
    }
    if &data[out.cipher_start..out.cipher_start + 8] != b"Salted__" {
        return Err(Error::NotArchive);
    }
    Ok(out)
}

fn pbkdf2(pw: &[u8], salt: &[u8], iter: u32, out: &mut [u8]) {
    pbkdf2::pbkdf2_hmac::<Sha256>(pw, salt, iter, out);
}

fn mac_key(pw: &[u8], salt: &[u8], iter: u32) -> [u8; 32] {
    let mut k = [0u8; 32];
    pbkdf2(pw, &[b"D2V4-mac".as_slice(), salt].concat(), iter, &mut k);
    k
}

/// Bytes read or written per step: encrypt and decrypt stream through files, never holding an archive in memory.
const CHUNK: usize = 64 * 1024;
const BLOCK: usize = 16;

/// Encrypt `plain` (a tar, not gzipped) into a version-`VERSION` archive, in memory (tests and small callers).
#[cfg(test)]
pub fn seal(pw: &str, flags: u8, plain: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    seal_to(pw, flags, &mut &plain[..], &mut out).expect("writing to memory");
    out
}

/// Encrypt what `src` yields into `out`, `CHUNK` bytes at a time.
pub fn seal_to(pw: &str, flags: u8, src: &mut impl Read, out: &mut impl Write) -> io::Result<()> {
    let mut salt = [0u8; 8];
    getrandom::getrandom(&mut salt).expect("the system random source failed");
    seal_with_salt(pw, flags, src, out, salt)
}

/// Feeds every byte after the magic to the HMAC (until the tag) and the trailing checksum.
struct Sealer<'a, W: Write> {
    out: &'a mut W,
    mac: HmacSha256,
    chk: Sha256,
}

impl<W: Write> Sealer<'_, W> {
    fn put(&mut self, b: &[u8]) -> io::Result<()> {
        self.mac.update(b);
        self.chk.update(b);
        self.out.write_all(b)
    }
}

fn read_full(src: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match src.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

fn seal_with_salt(pw: &str, flags: u8, src: &mut impl Read, out: &mut impl Write, salt: [u8; 8]) -> io::Result<()> {
    let mut kiv = [0u8; 48];
    pbkdf2(pw.as_bytes(), &salt, ITER_V6, &mut kiv);
    let mut enc = cbc::Encryptor::<aes::Aes256>::new(kiv[..32].into(), kiv[32..].into());
    out.write_all(WRITE)?;
    let mac = <HmacSha256 as Mac>::new_from_slice(&mac_key(pw.as_bytes(), &salt, ITER_V6)).expect("any key length");
    let mut s = Sealer { out, mac, chk: Sha256::new() };
    s.put(&[flags])?;
    s.put(b"Salted__")?;
    s.put(&salt)?;
    let mut buf = vec![0u8; CHUNK + BLOCK];
    loop {
        let n = read_full(src, &mut buf[..CHUNK])?;
        if n == CHUNK {
            for b in buf[..n].chunks_exact_mut(BLOCK) {
                enc.encrypt_block_mut(b.into());
            }
            s.put(&buf[..n])?;
            continue;
        }
        // The last, short read: PKCS#7 pads it to whole blocks (a full block of 16s when it ends on a boundary).
        let pad = BLOCK - n % BLOCK;
        buf[n..n + pad].fill(pad as u8);
        for b in buf[..n + pad].chunks_exact_mut(BLOCK) {
            enc.encrypt_block_mut(b.into());
        }
        s.put(&buf[..n + pad])?;
        break;
    }
    let tag = s.mac.clone().finalize().into_bytes();
    s.chk.update(tag);
    s.out.write_all(&tag)?;
    let chk = s.chk.finalize();
    s.out.write_all(&chk)?;
    s.out.flush()
}

/// What `open` found: the plain tar (maybe gzipped, for v4 and older), the version and the flags.
#[cfg(test)]
pub struct Opened {
    pub plain: Vec<u8>,
    pub version: u8,
    pub flags: u8,
}

/// Check and decrypt an archive held in memory (tests and small callers).
#[cfg(test)]
pub fn open(pw: &str, data: &[u8]) -> Result<Opened, Error> {
    let mut plain = Vec::new();
    let (version, flags) = open_to(pw, &mut io::Cursor::new(data), &mut plain).map_err(|e| match e {
        OpenError::Format(e) => e,
        OpenError::Io(_) => Error::Integrity,
    })?;
    Ok(Opened { plain, version, flags })
}

#[derive(Debug)]
pub enum OpenError {
    Format(Error),
    Io(io::Error),
}

impl From<io::Error> for OpenError {
    fn from(e: io::Error) -> Self {
        OpenError::Io(e)
    }
}

/// Check and decrypt an archive into `out`, reading it twice: the HMAC is checked over the whole file first, so
/// nothing undecided is ever written. Returns (version, flags).
pub fn open_to<R: Read + Seek>(pw: &str, src: &mut R, out: &mut impl Write) -> Result<(u8, u8), OpenError> {
    let len = src.seek(SeekFrom::End(0))?;
    src.seek(SeekFrom::Start(0))?;
    let mut head = [0u8; 21];
    let got = read_full(src, &mut head)?;
    // params() looks at the header and the minimum length only.
    let mut probe = head[..got].to_vec();
    probe.resize(len.min(4096) as usize, 0);
    let p = params(&probe).map_err(OpenError::Format)?;
    let flags = p.flags.unwrap_or(0);
    if flags & FLAG_KEYFILE != 0 {
        return Err(OpenError::Format(Error::Keyfile));
    }
    let end = len - p.trailer as u64;
    let start = (p.cipher_start + 16) as u64;
    if (end - start) % BLOCK as u64 != 0 {
        return Err(OpenError::Format(Error::Integrity));
    }
    let salt = head[p.cipher_start + 8..p.cipher_start + 16].to_vec();
    let key = if p.derived_mac { mac_key(pw.as_bytes(), &salt, p.iter).to_vec() } else { pw.as_bytes().to_vec() };
    let mut mac = <HmacSha256 as Mac>::new_from_slice(&key).expect("any key length");
    src.seek(SeekFrom::Start(4))?;
    let mut buf = vec![0u8; CHUNK];
    let mut left = end - 4;
    while left > 0 {
        let n = read_full(src, &mut buf[..(left.min(CHUNK as u64)) as usize])?;
        if n == 0 {
            return Err(OpenError::Format(Error::Integrity));
        }
        mac.update(&buf[..n]);
        left -= n as u64;
    }
    let mut tag = [0u8; 32];
    if read_full(src, &mut tag)? != 32 {
        return Err(OpenError::Format(Error::Integrity));
    }
    mac.verify_slice(&tag).map_err(|_| OpenError::Format(Error::Integrity))?;
    let mut kiv = [0u8; 48];
    pbkdf2(pw.as_bytes(), &salt, p.iter, &mut kiv);
    let mut dec = cbc::Decryptor::<aes::Aes256>::new(kiv[..32].into(), kiv[32..].into());
    src.seek(SeekFrom::Start(start))?;
    let mut left = end - start;
    // The last block is held back until the end: its padding is removed, not written.
    let mut last: Option<[u8; BLOCK]> = None;
    while left > 0 {
        let n = read_full(src, &mut buf[..(left.min(CHUNK as u64)) as usize])?;
        if n == 0 || n % BLOCK != 0 {
            return Err(OpenError::Format(Error::Integrity));
        }
        left -= n as u64;
        for b in buf[..n].chunks_exact_mut(BLOCK) {
            dec.decrypt_block_mut(b.into());
        }
        if let Some(prev) = last.take() {
            out.write_all(&prev)?;
        }
        out.write_all(&buf[..n - BLOCK])?;
        last = Some(buf[n - BLOCK..n].try_into().expect("one block"));
    }
    let last = last.ok_or(OpenError::Format(Error::Integrity))?;
    let pad = last[BLOCK - 1] as usize;
    if pad == 0 || pad > BLOCK || last[BLOCK - pad..].iter().any(|&b| b as usize != pad) {
        return Err(OpenError::Format(Error::Integrity));
    }
    out.write_all(&last[..BLOCK - pad])?;
    out.flush()?;
    Ok((p.version, flags))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_layout() {
        let plain = b"hello tar bytes".repeat(100);
        let a = seal("correct horse", FLAG_PASSPHRASE, &plain);
        assert_eq!(&a[..5], b"D2V6\x01");
        assert_eq!(&a[5..13], b"Salted__");
        let end = a.len() - 64;
        assert_eq!(&a[end + 32..], Sha256::digest(&a[4..end + 32]).as_slice(), "the no-password checksum");
        let o = open("correct horse", &a).unwrap();
        assert_eq!((o.plain, o.version, o.flags), (plain, 6, FLAG_PASSPHRASE));
    }

    /// R484: archives bigger than one buffer, and sizes on and off the block and buffer boundaries, round-trip
    /// through the streaming code, and a truncated one is refused.
    #[test]
    fn streaming_sizes_round_trip() {
        for n in [0usize, 1, 15, 16, 17, CHUNK - 1, CHUNK, CHUNK + 1, 3 * CHUNK + 5] {
            let plain: Vec<u8> = (0..n).map(|i| (i * 7 % 251) as u8).collect();
            let a = seal("correct horse", 0, &plain);
            assert_eq!(a.len(), 5 + 16 + (n / 16 + 1) * 16 + 64, "{n}");
            assert_eq!(open("correct horse", &a).unwrap().plain, plain, "{n}");
            assert!(open("correct horse", &a[..a.len() - 1]).is_err(), "{n}");
        }
    }

    #[test]
    fn wrong_passphrase_and_tamper_fail() {
        let mut a = seal("correct horse", 0, b"data");
        assert_eq!(open("wrong horse", &a).err(), Some(Error::Integrity));
        a[4] ^= FLAG_SINGLE_FILE; // the flags are inside the HMAC
        assert_eq!(open("correct horse", &a).err(), Some(Error::Integrity));
        assert_eq!(open("x", b"PK\x03\x04 not ours").err(), Some(Error::NotArchive));
    }

    /// Both ways against the reference tool (a bash script taking OVERRIDE_PASSWORD, CRYPT_FORMAT and `-o <dir>`),
    /// when PCMANFM_CRYPT_TOOL names it.
    #[test]
    fn matches_reference_tool() {
        let Some(tool) = std::env::var_os("PCMANFM_CRYPT_TOOL").map(std::path::PathBuf::from).filter(|p| p.exists()) else {
            eprintln!("skipped: PCMANFM_CRYPT_TOOL is not set");
            return;
        };
        let dir = std::env::temp_dir().join(format!("cryptfmt-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("in/box")).unwrap();
        std::fs::write(dir.join("in/box/note.txt"), b"from the tool").unwrap();
        let run = |args: &[&str], fmt: &str| {
            let s = std::process::Command::new("bash")
                .arg(&tool)
                .args(args)
                .env("OVERRIDE_PASSWORD", "shared secret 1")
                .env("CRYPT_FORMAT", fmt)
                .current_dir(&dir)
                .output()
                .unwrap();
            assert!(s.status.success(), "reference tool: {}", String::from_utf8_lossy(&s.stdout));
        };
        // the tool -> here
        run(&["-o", dir.join("enc").to_str().unwrap(), dir.join("in/box").to_str().unwrap()], "6");
        let made = std::fs::read(dir.join("enc/box.crypt.tar")).unwrap();
        let o = open("shared secret 1", &made).unwrap();
        assert_eq!(o.version, 6);
        let mut ar = tar::Archive::new(&o.plain[..]);
        let names: Vec<String> = ar.entries().unwrap().map(|e| e.unwrap().path().unwrap().to_string_lossy().into_owned()).collect();
        assert!(names.iter().any(|n| n.trim_end_matches('/') == "box/note.txt"), "{names:?}");
        // here -> the tool
        let mut tb = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_gnu();
        h.set_size(4);
        h.set_mode(0o644);
        h.set_cksum();
        tb.append_data(&mut h, "mine/a.txt", &b"ours"[..]).unwrap();
        std::fs::write(dir.join("mine.crypt.tar"), seal("shared secret 1", FLAG_PASSPHRASE, &tb.into_inner().unwrap())).unwrap();
        run(&["-o", dir.join("dec").to_str().unwrap(), dir.join("mine.crypt.tar").to_str().unwrap()], "6");
        assert_eq!(std::fs::read(dir.join("dec/mine/a.txt")).unwrap(), b"ours");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
