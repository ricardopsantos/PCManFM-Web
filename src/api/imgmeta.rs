//! What `/api/meta` says about a photo or a video, read from the header only (the pixels are never decoded):
//! - image_metadata(): size, format and mode as Pillow names them, every EXIF tag as [name, text];
//! - capture_info(): when and where it was taken (EXIF for photos, QuickTime tags for videos);
//! - video_details(): duration, frame size as shown, codecs, bit rate, from ffprobe.
//!
//! The EXIF reading follows Pillow's own (TiffImagePlugin.ImageFileDirectory_v2 and Image.Exif), so the same file
//! gives the same tags in both editions: a truncated table keeps what was read, an unknown value type is skipped, a
//! tag declared to hold one value keeps the first, and a one-value list is a plain value.

use std::fs::File;
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;
use std::sync::LazyLock;

use serde_json::{json, Map, Value};

use crate::api::exif_names::{GPS_TAGS, ONE_BASE, ONE_EXIF, ONE_GPS, TAGS};
use crate::api::media::{fd_arg, os, run_capture};

// ---------------------------------------------------------------- byte sources

trait Src {
    fn len(&self) -> u64;
    /// Up to `n` bytes at `off`: fewer at the end.
    fn at(&self, off: u64, n: usize) -> Vec<u8>;
}

struct Mem<'a>(&'a [u8]);

impl Src for Mem<'_> {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
    fn at(&self, off: u64, n: usize) -> Vec<u8> {
        let s = (off.min(self.0.len() as u64)) as usize;
        self.0[s..(s.saturating_add(n)).min(self.0.len())].to_vec()
    }
}

/// No metadata value worth showing is larger; a tag that claims more is read only this far.
const MAX_TAG_BYTES: usize = 16 * 1024 * 1024;

struct FileSrc<'a> {
    f: &'a File,
    len: u64,
}

impl Src for FileSrc<'_> {
    fn len(&self) -> u64 {
        self.len
    }
    fn at(&self, off: u64, n: usize) -> Vec<u8> {
        // A tag's count is the file's word: one claiming gigabytes in a large video allocated all of it up front.
        let n = n.min(self.len.saturating_sub(off) as usize).min(MAX_TAG_BYTES);
        let mut b = vec![0u8; n];
        let mut got = 0;
        while got < n {
            match self.f.read_at(&mut b[got..], off + got as u64) {
                Ok(0) | Err(_) => break,
                Ok(k) => got += k,
            }
        }
        b.truncate(got);
        b
    }
}

// ---------------------------------------------------------------- TIFF tables (Pillow's reading)

#[derive(Clone, Debug)]
enum V {
    Bytes(Vec<u8>),
    Str(String),
    Int(i128),
    F(f64),
    /// IFDRational: a zero denominator is NaN.
    Rat(i64, i64),
    T(Vec<V>),
}

impl V {
    fn num(&self) -> Option<f64> {
        match self {
            V::Int(i) => Some(*i as f64),
            V::F(f) => Some(*f),
            V::Rat(n, d) => Some(if *d == 0 { f64::NAN } else { *n as f64 / *d as f64 }),
            _ => None,
        }
    }
}

type Table = Vec<(u16, V)>;

fn get(t: &Table, tag: u16) -> Option<&V> {
    t.iter().find(|(k, _)| *k == tag).map(|(_, v)| v)
}

fn put(t: &mut Table, tag: u16, v: V) {
    match t.iter_mut().find(|(k, _)| *k == tag) {
        Some(e) => e.1 = v,
        None => t.push((tag, v)),
    }
}

fn unit(typ: u16) -> Option<u64> {
    Some(match typ {
        1 | 2 | 6 | 7 => 1,
        3 | 8 => 2,
        4 | 9 | 11 | 13 => 4,
        5 | 10 | 12 | 16 => 8,
        _ => return None,
    })
}

fn decode(typ: u16, d: &[u8], le: bool, tag: u16, ones: &[u16]) -> V {
    let u16_ = |b: &[u8]| if le { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) };
    let u32_ = |b: &[u8]| {
        let a = [b[0], b[1], b[2], b[3]];
        if le { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) }
    };
    let u64_ = |b: &[u8]| {
        let a: [u8; 8] = b[..8].try_into().unwrap();
        if le { u64::from_le_bytes(a) } else { u64::from_be_bytes(a) }
    };
    let list: Vec<V> = match typ {
        1 => return V::Bytes(d.to_vec()), // BYTE is always one value: its bytes
        2 => {
            let s = d.strip_suffix(b"\0").unwrap_or(d);
            return V::Str(s.iter().map(|&b| b as char).collect());
        }
        7 => vec![V::Bytes(d.to_vec())],
        3 => d.chunks_exact(2).map(|c| V::Int(u16_(c) as i128)).collect(),
        8 => d.chunks_exact(2).map(|c| V::Int(u16_(c) as i16 as i128)).collect(),
        4 | 13 => d.chunks_exact(4).map(|c| V::Int(u32_(c) as i128)).collect(),
        9 => d.chunks_exact(4).map(|c| V::Int(u32_(c) as i32 as i128)).collect(),
        6 => d.iter().map(|&b| V::Int(b as i8 as i128)).collect(),
        16 => d.chunks_exact(8).map(|c| V::Int(u64_(c) as i128)).collect(),
        11 => d.chunks_exact(4).map(|c| V::F(f32::from_bits(u32_(c)) as f64)).collect(),
        12 => d.chunks_exact(8).map(|c| V::F(f64::from_bits(u64_(c)))).collect(),
        5 => d.chunks_exact(8).map(|c| V::Rat(u32_(c) as i64, u32_(&c[4..]) as i64)).collect(),
        10 => d.chunks_exact(8).map(|c| V::Rat(u32_(c) as i32 as i64, u32_(&c[4..]) as i32 as i64)).collect(),
        _ => return V::Bytes(d.to_vec()),
    };
    if ones.contains(&tag) || list.len() == 1 {
        return list.into_iter().next().unwrap_or(V::T(Vec::new()));
    }
    V::T(list)
}

/// ImageFileDirectory_v2.load() at `off`: a short read ends the table, keeping what was read.
fn load_ifd(src: &dyn Src, le: bool, off: u64, ones: &[u16]) -> Table {
    let mut t = Table::new();
    let n = src.at(off, 2);
    if n.len() < 2 {
        return t;
    }
    let count = if le { u16::from_le_bytes([n[0], n[1]]) } else { u16::from_be_bytes([n[0], n[1]]) };
    for i in 0..count as u64 {
        let e = src.at(off + 2 + i * 12, 12);
        if e.len() < 12 {
            break;
        }
        let r16 = |b: &[u8]| if le { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) };
        let r32 = |b: &[u8]| if le { u32::from_le_bytes([b[0], b[1], b[2], b[3]]) } else { u32::from_be_bytes([b[0], b[1], b[2], b[3]]) };
        let (tag, typ, cnt) = (r16(&e[0..2]), r16(&e[2..4]), r32(&e[4..8]) as u64);
        let Some(us) = unit(typ) else { continue };
        let size = cnt * us;
        let data = if size > 4 {
            let at = r32(&e[8..12]) as u64;
            if at.saturating_add(size) > src.len() {
                break; // _safe_read: "Truncated File Read" ends the table
            }
            src.at(at, size as usize)
        } else {
            e[8..8 + size as usize].to_vec()
        };
        if data.is_empty() {
            continue;
        }
        put(&mut t, tag, decode(typ, &data, le, tag, ones));
    }
    t
}

#[derive(Default)]
struct Exif {
    ifd0: Table,
    exif: Table,
    gps: Table,
}

const PREFIXES: &[&[u8; 4]] = &[b"MM\x00\x2A", b"II\x2A\x00", b"MM\x2A\x00", b"II\x00\x2A"];

/// Image.Exif().load(): None where Pillow raises (not a TIFF header).
fn exif_from(src: &dyn Src, first: Option<u64>) -> Option<Exif> {
    let head = src.at(0, 8);
    if head.len() < 8 || !PREFIXES.iter().any(|p| &head[..4] == *p) {
        return None;
    }
    let le = &head[..2] == b"II";
    let next = first.unwrap_or_else(|| {
        let a = [head[4], head[5], head[6], head[7]];
        (if le { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) }) as u64
    });
    let ifd0 = load_ifd(src, le, next, ONE_BASE);
    let sub = |tag: u16, ones: &[u16]| match get(&ifd0, tag) {
        Some(V::Int(o)) if *o >= 0 => load_ifd(src, le, *o as u64, ones),
        _ => Table::new(),
    };
    let (exif, gps) = (sub(0x8769, ONE_EXIF), sub(0x8825, ONE_GPS));
    Some(Exif { ifd0, exif, gps })
}

fn exif_bytes(mut data: &[u8]) -> Option<Exif> {
    while let Some(rest) = data.strip_prefix(b"Exif\x00\x00") {
        data = rest;
    }
    if data.is_empty() {
        return Some(Exif::default());
    }
    // A damaged header reads as no tags at all (Pillow's Exif.load gives an empty table, not an error).
    Some(exif_from(&Mem(data), None).unwrap_or_default())
}

// ---------------------------------------------------------------- tag text (server.py _tag_text / _gps_text)

fn py_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

/// str(int(x)) for a float with no fraction; f"{x:.4f}".rstrip("0") otherwise.
fn num_text(n: f64, name: &str) -> String {
    if !n.is_finite() {
        return "0".into();
    }
    if name == "ExposureTime" && n > 0.0 && n < 1.0 {
        return format!("1/{:.0} s", (1.0 / n).round_ties_even());
    }
    if n == n.trunc() {
        return format!("{:.0}", n.trunc()).replace("-0", if n == 0.0 { "0" } else { "-0" });
    }
    format!("{n:.4}").trim_end_matches('0').to_string()
}

fn tag_text(v: &V, name: &str) -> String {
    match v {
        V::Bytes(b) => {
            let text = &b[..b.iter().rposition(|&c| c != 0).map_or(0, |i| i + 1)];
            if !text.is_empty() && text.len() <= 120 && text.iter().all(|&c| (32..127).contains(&c)) {
                String::from_utf8_lossy(text).into_owned()
            } else {
                format!("<{} bytes>", b.len())
            }
        }
        V::T(items) => {
            let mut s = items.iter().take(16).map(|x| tag_text(x, "")).collect::<Vec<_>>().join(", ");
            if items.len() > 16 {
                s.push_str(", …");
            }
            s
        }
        V::Str(s) => s.replace('\0', "").trim_matches(py_space).chars().take(300).collect(),
        V::Int(i) => i.to_string(),
        V::F(_) | V::Rat(..) => num_text(v.num().unwrap_or(f64::NAN), name),
    }
}

fn py_fixed2(x: f64) -> String {
    if x.is_nan() {
        "nan".into()
    } else if x.is_infinite() {
        if x > 0.0 { "inf".into() } else { "-inf".into() }
    } else {
        format!("{x:.2}")
    }
}

fn ref_text(r: Option<&V>) -> String {
    match r {
        Some(V::Str(s)) => s.trim_matches(py_space).to_string(),
        Some(V::Int(i)) if *i != 0 => i.to_string(),
        _ => String::new(),
    }
}

/// None where Python's int() of a NaN or infinite degree raises (and the whole tag list is lost).
fn gps_text(v: &V, r: Option<&V>) -> Option<String> {
    let parts = match v {
        V::T(items) if items.len() == 3 => items.iter().map(V::num).collect::<Option<Vec<f64>>>(),
        _ => None,
    };
    let Some(p) = parts else { return Some(tag_text(v, "")) };
    if !p[0].is_finite() || !p[1].is_finite() {
        return None;
    }
    Some(format!("{}° {}′ {}″ {}", p[0].trunc() as i128, p[1].trunc() as i128, py_fixed2(p[2]), ref_text(r)).trim_matches(py_space).to_string())
}

const PRIORITY_TAGS: &[&str] = &["Make", "Model", "LensModel", "DateTimeOriginal", "ExposureTime", "FNumber", "ISOSpeedRatings", "FocalLength", "Orientation", "Software"];

fn name_of(tag: u16, table: &[(u16, &str)], unknown: &str) -> String {
    match table.binary_search_by_key(&tag, |(t, _)| *t) {
        Ok(i) => table[i].1.to_string(),
        Err(_) => format!("{unknown} 0x{tag:04X}"),
    }
}

/// exif_tags(): every tag as [name, text]: the main table, the camera settings, the GPS table.
fn exif_tags(e: &Exif) -> Option<Vec<(String, String)>> {
    let mut found: Vec<(String, String)> = Vec::new();
    let mut set = |n: String, t: String| match found.iter_mut().find(|(k, _)| *k == n) {
        Some(x) => x.1 = t,
        None => found.push((n, t)),
    };
    for table in [&e.ifd0, &e.exif] {
        for (tag, v) in table {
            if [0x8769, 0x8825, 0xA005].contains(tag) {
                continue;
            }
            let name = name_of(*tag, TAGS, "Tag");
            let text = tag_text(v, &name);
            set(name, text);
        }
    }
    for (tag, v) in &e.gps {
        let name = name_of(*tag, GPS_TAGS, "GPS");
        if name == "GPSLatitude" || name == "GPSLongitude" {
            let text = gps_text(v, get(&e.gps, tag.wrapping_sub(1)))?;
            set(name, text);
        } else if !(name.ends_with("Ref") && ["GPSLatitude", "GPSLongitude"].contains(&&name[..name.len() - 3])) {
            let text = tag_text(v, &name);
            set(name, text);
        }
    }
    let mut out: Vec<(String, String)> = PRIORITY_TAGS.iter().filter_map(|p| found.iter().find(|(n, _)| n == p).cloned()).collect();
    let mut rest: Vec<(String, String)> = found.into_iter().filter(|(n, _)| !PRIORITY_TAGS.contains(&n.as_str())).collect();
    rest.sort_by(|a, b| a.0.cmp(&b.0));
    out.extend(rest);
    Some(out.into_iter().filter(|(_, t)| !t.is_empty()).collect())
}

// ---------------------------------------------------------------- opening an image (Pillow's identification)

struct Opened {
    format: &'static str,
    mode: &'static str,
    size: (u64, u64),
    /// info["exif"], or for a TIFF the file itself.
    exif: ExifSource,
    /// info["xmp"] (or "XML:com.adobe.xmp"): only its orientation is used.
    xmp: Option<Vec<u8>>,
    /// pillow-heif sets the orientation it applied to 1.
    reset_orientation: bool,
}

enum ExifSource {
    None,
    Bytes(Vec<u8>),
    Tiff,
}

fn be16(b: &[u8], i: usize) -> u64 {
    u16::from_be_bytes([b[i], b[i + 1]]) as u64
}
fn le16(b: &[u8], i: usize) -> u64 {
    u16::from_le_bytes([b[i], b[i + 1]]) as u64
}
fn be32(b: &[u8], i: usize) -> u64 {
    u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]) as u64
}
fn le32(b: &[u8], i: usize) -> u64 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]) as u64
}

const XMP_APP1: &[u8] = b"http://ns.adobe.com/xap/1.0/\x00";

fn open_jpeg(src: &dyn Src) -> Option<Opened> {
    let mut pos = 2u64;
    let (mut exif, mut xmp, mut mp, mut hdr) = (None, None, None::<Vec<u8>>, false);
    let mut sof: Option<(u64, u64, u8)> = None;
    loop {
        let m = src.at(pos, 4);
        if m.len() < 2 {
            break;
        }
        if m[0] != 0xFF {
            pos += 1; // Pillow skips stray bytes between markers
            continue;
        }
        let marker = m[1];
        if marker == 0xFF {
            pos += 1;
            continue;
        }
        if marker == 0xD8 || (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            pos += 2;
            continue;
        }
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if m.len() < 4 {
            break;
        }
        let n = be16(&m, 2);
        if n < 2 {
            break;
        }
        let body = src.at(pos + 4, (n - 2) as usize);
        match marker {
            0xE1 if body.starts_with(b"Exif\x00\x00") && exif.is_none() => exif = Some(body.clone()),
            0xE1 if body.starts_with(XMP_APP1) => xmp = Some(body[XMP_APP1.len()..].to_vec()),
            0xE1 if body.windows(16).any(|w| w == b" hdrgm:Version=\"") => hdr = true,
            0xE2 if body.starts_with(b"MPF\x00") && mp.is_none() => mp = Some(body[4..].to_vec()),
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF if sof.is_none() && body.len() >= 6 => {
                sof = Some((be16(&body, 3), be16(&body, 1), body[5]));
            }
            _ => {}
        }
        pos += 2 + n;
    }
    let (w, h, layers) = sof?;
    let mode = match layers {
        1 => "L",
        3 => "RGB",
        4 => "CMYK",
        _ => return None,
    };
    // A multi-picture file (MPF with more than one image, not an Ultra HDR one) is "MPO".
    let mpo = !hdr
        && mp.as_deref().and_then(|d| exif_from(&Mem(d), None)).is_some_and(|e| {
            let n = match get(&e.ifd0, 0xB001) {
                Some(V::Int(n)) => *n,
                _ => 0,
            };
            n > 1 && matches!(get(&e.ifd0, 0xB002), Some(V::Bytes(b)) if b.len() as i128 >= n * 16)
        });
    Some(Opened {
        format: if mpo { "MPO" } else { "JPEG" },
        mode,
        size: (w, h),
        exif: exif.map_or(ExifSource::None, ExifSource::Bytes),
        xmp,
        reset_orientation: false,
    })
}

fn open_png(src: &dyn Src) -> Option<Opened> {
    let mut pos = 8u64;
    let (mut ihdr, mut exif, mut xmp) = (None, None, None);
    while pos + 8 <= src.len() {
        let h = src.at(pos, 8);
        let n = be32(&h, 0);
        let kind = &h[4..8];
        match kind {
            b"IHDR" => ihdr = Some(src.at(pos + 8, n.min(13) as usize)),
            b"eXIf" => {
                let d = src.at(pos + 8, n as usize);
                exif = Some(d.strip_prefix(b"Exif\x00\x00").unwrap_or(&d).to_vec());
            }
            b"iTXt" | b"tEXt" if n < 16 << 20 => {
                let d = src.at(pos + 8, n as usize);
                if let Some(rest) = d.strip_prefix(b"XML:com.adobe.xmp\x00") {
                    // iTXt: compression flag, method, language and translated keyword before the text
                    let text = if kind == b"iTXt" {
                        if rest.first() == Some(&0) {
                            rest.get(2..).map(|r| r.splitn(3, |&b| b == 0).nth(2).unwrap_or(&[]).to_vec())
                        } else {
                            None
                        }
                    } else {
                        Some(rest.to_vec())
                    };
                    if let Some(t) = text {
                        xmp = Some(t);
                    }
                }
            }
            b"IEND" => break,
            _ => {}
        }
        pos += 12 + n;
    }
    let ih = ihdr.filter(|b| b.len() >= 13)?;
    let (w, h, depth, ct) = (be32(&ih, 0), be32(&ih, 4), ih[8], ih[9]);
    let mode = match (depth, ct) {
        (1, 0) => "1",
        (2 | 4 | 8, 0) => "L",
        (16, 0) => "I;16",
        (8 | 16, 2) => "RGB",
        (1 | 2 | 4 | 8, 3) => "P",
        (8, 4) => "LA",
        (16, 4) | (8 | 16, 6) => "RGBA",
        _ => return None,
    };
    Some(Opened { format: "PNG", mode, size: (w, h), exif: exif.map_or(ExifSource::None, ExifSource::Bytes), xmp, reset_orientation: false })
}

fn open_gif(src: &dyn Src) -> Option<Opened> {
    let s = src.at(0, 13);
    if s.len() < 13 {
        return None;
    }
    let (mut w, mut h) = (le16(&s, 6), le16(&s, 8));
    let flags = s[10];
    let mut pos = 13u64;
    let needed = |p: &[u8]| p.chunks(3).enumerate().any(|(i, c)| c.len() < 3 || !(i == c[0] as usize && c[0] == c[1] && c[1] == c[2]));
    let mut global = false;
    if flags & 128 != 0 {
        let n = 3usize << ((flags & 7) + 1);
        global = needed(&src.at(pos, n));
        pos += n as u64;
    }
    let mut xmp = None;
    // To the first image: its local palette, or the global one, decides "P" or "L".
    let mut palette: Option<bool> = None;
    loop {
        let b = src.at(pos, 1);
        let Some(&c) = b.first() else { return None };
        pos += 1;
        match c {
            b'!' => {
                let label = src.at(pos, 1);
                pos += 1;
                let mut first = true;
                let mut app = Vec::new();
                let mut data = Vec::new();
                loop {
                    let n = src.at(pos, 1);
                    let Some(&n) = n.first() else { return None };
                    pos += 1;
                    if n == 0 {
                        break;
                    }
                    let blk = src.at(pos, n as usize);
                    if first {
                        app = blk.clone();
                    } else {
                        data.extend_from_slice(&blk);
                        data.push(n);
                    }
                    first = false;
                    pos += n as u64;
                }
                if label.first() == Some(&0xFF) && app.starts_with(b"XMP DataXMP") {
                    xmp = Some(data);
                }
            }
            b',' => {
                let d = src.at(pos, 9);
                if d.len() < 9 {
                    return None;
                }
                let (x0, y0) = (le16(&d, 0), le16(&d, 2));
                let (x1, y1) = (x0 + le16(&d, 4), y0 + le16(&d, 6));
                if x1 > w || y1 > h {
                    w = w.max(x1);
                    h = h.max(y1);
                }
                let f = d[8];
                if f & 128 != 0 {
                    let n = 3usize << ((f & 7) + 1);
                    palette = Some(needed(&src.at(pos + 9, n)));
                }
                break;
            }
            _ => return None,
        }
    }
    let p = palette.unwrap_or(global);
    Some(Opened { format: "GIF", mode: if p { "P" } else { "L" }, size: (w, h), exif: ExifSource::None, xmp, reset_orientation: false })
}

fn open_webp(src: &dyn Src) -> Option<Opened> {
    let mut pos = 12u64;
    let (mut size, mut alpha, mut exif, mut xmp, mut vp8x) = (None, false, None, None, false);
    while pos + 8 <= src.len() {
        let h = src.at(pos, 8);
        let n = le32(&h, 4);
        let d = || src.at(pos + 8, n as usize);
        match &h[..4] {
            b"VP8X" => {
                let b = src.at(pos + 8, 10);
                if b.len() == 10 {
                    vp8x = true;
                    alpha = b[0] & 0x10 != 0;
                    size = Some((1 + (le32(&[b[4], b[5], b[6], 0], 0)), 1 + le32(&[b[7], b[8], b[9], 0], 0)));
                }
            }
            b"VP8 " if !vp8x => {
                let b = src.at(pos + 8, 10);
                if b.len() == 10 {
                    size = Some((le16(&b, 6) & 0x3FFF, le16(&b, 8) & 0x3FFF));
                }
            }
            b"VP8L" if !vp8x => {
                let b = src.at(pos + 8, 5);
                if b.len() == 5 && b[0] == 0x2F {
                    let bits = le32(&b, 1);
                    size = Some(((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1));
                    alpha = (bits >> 28) & 1 == 1;
                }
            }
            b"EXIF" => exif = Some(d()),
            b"XMP " => xmp = Some(d()),
            _ => {}
        }
        pos += 8 + n + n % 2;
    }
    Some(Opened {
        format: "WEBP",
        mode: if alpha { "RGBA" } else { "RGB" },
        size: size?,
        exif: exif.map_or(ExifSource::None, ExifSource::Bytes),
        xmp,
        reset_orientation: false,
    })
}

fn open_bmp(src: &dyn Src) -> Option<Opened> {
    let h = src.at(0, 14 + 124);
    if h.len() < 14 + 12 {
        return None;
    }
    let hs = le32(&h, 14);
    let (w, hh, bits, comp, mut colors, masks_at) = if hs == 12 {
        (le16(&h, 18), le16(&h, 20), le16(&h, 24), 0, 0, 0)
    } else if hs >= 40 && h.len() >= 14 + 40 {
        let height = (le32(&h, 22) as u32 as i32).unsigned_abs() as u64;
        (le32(&h, 18), height, le16(&h, 28), le32(&h, 30), le32(&h, 46), 14 + 40)
    } else {
        return None;
    };
    let mode = match bits {
        1 | 4 | 8 => {
            if colors == 0 {
                colors = 1 << bits;
            }
            let pad = if hs == 12 { 3 } else { 4 };
            let pal = src.at(14 + hs, (colors * pad) as usize);
            let idx: Vec<u64> = if colors == 2 { vec![0, 255] } else { (0..colors).collect() };
            let grey = idx.iter().enumerate().all(|(i, &v)| {
                let o = i * pad as usize;
                pal.get(o..o + 3).is_some_and(|c| c.iter().all(|&x| x as u64 == v))
            });
            if grey {
                if colors == 2 { "1" } else { "L" }
            } else {
                "P"
            }
        }
        16 | 24 => "RGB",
        32 => {
            // BITFIELDS with an alpha mask (in the V4/V5 header, or the 52/56-byte ones) reads as RGBA.
            let amask = if (comp == 3 || comp == 6) && hs >= 56 { h.get(masks_at + 12..masks_at + 16).map(|b| le32(b, 0)).unwrap_or(0) } else { 0 };
            if amask != 0 { "RGBA" } else { "RGB" }
        }
        _ => return None,
    };
    Some(Opened { format: "BMP", mode, size: (w, hh), exif: ExifSource::None, xmp: None, reset_orientation: false })
}

fn open_tiff(src: &dyn Src) -> Option<(Opened, Exif)> {
    let e = exif_from(src, None)?;
    let int = |t: u16| match get(&e.ifd0, t) {
        Some(V::Int(i)) => Some(*i as i64),
        Some(V::T(v)) => v.first().and_then(|x| if let V::Int(i) = x { Some(*i as i64) } else { None }),
        _ => None,
    };
    let (w, h) = (int(256)?, int(257)?);
    let photo = int(262).unwrap_or(1);
    let bits = int(258).unwrap_or(1);
    let spp = int(277).unwrap_or(1);
    let extra = int(338);
    let fmt = int(339).unwrap_or(1);
    let mode = match (photo, spp, bits, fmt, extra) {
        (0 | 1, 1, 1, _, _) => "1",
        (0 | 1, 1, 8, 1, _) => "L",
        (0 | 1, 1, 16, 1, _) => "I;16",
        (0 | 1, 1, 32, 1 | 2, _) => "I",
        (0 | 1, 1, 32, 3, _) => "F",
        (1, 2, 8, _, _) => "LA",
        (2, 3, 8 | 16, 1, _) => "RGB",
        (2, 4, 8 | 16, 1, Some(1 | 2)) => "RGBA",
        (2, 4, 8, 1, _) => "RGBX",
        (3, 1, 1 | 2 | 4 | 8, _, _) => "P",
        (5, 4, 8, _, _) => "CMYK",
        (6, 3, 8, _, _) => "RGB",
        _ => return None,
    };
    // Pillow's TIFF reader reports the size as displayed: swapped for orientations 5 to 8.
    let (w, h) = if (5..=8).contains(&int(0x0112).unwrap_or(1)) { (h, w) } else { (w, h) };
    Some((Opened { format: "TIFF", mode, size: (w as u64, h as u64), exif: ExifSource::Tiff, xmp: None, reset_orientation: false }, e))
}

fn open_ico(src: &dyn Src) -> Option<Opened> {
    let h = src.at(0, 6);
    let n = le16(&h, 4);
    let dir = src.at(6, (n * 16) as usize);
    let mut best: Option<(u64, u64, u64, u64)> = None; // (w, h, bpp, offset)
    for e in dir.chunks_exact(16) {
        let (w, hh) = (if e[0] == 0 { 256 } else { e[0] as u64 }, if e[1] == 0 { 256 } else { e[1] as u64 });
        let bpp = le16(e, 6);
        let off = le32(e, 12);
        if best.is_none_or(|b| w * hh > b.0 * b.1 || (w * hh == b.0 * b.1 && bpp > b.2)) {
            best = Some((w, hh, bpp, off));
        }
    }
    let (w, hh, _, off) = best?;
    let png = src.at(off, 8) == b"\x89PNG\r\n\x1a\n";
    let mode = if png {
        let ih = src.at(off + 16, 13);
        if ih.len() < 13 {
            return None;
        }
        match (ih[8], ih[9]) {
            (8, 2) | (16, 2) => "RGB",
            (1 | 2 | 4 | 8, 3) => "P",
            (8, 4) => "LA",
            (8 | 2 | 4, 0) => "L",
            _ => "RGBA",
        }
    } else {
        "RGBA"
    };
    Some(Opened { format: "ICO", mode, size: (w, hh), exif: ExifSource::None, xmp: None, reset_orientation: false })
}

// ---- HEIF / AVIF (ISO base media boxes)

struct Box_ {
    kind: [u8; 4],
    start: u64, // of the payload
    end: u64,
}

fn boxes(src: &dyn Src, mut pos: u64, end: u64) -> Vec<Box_> {
    let mut out = Vec::new();
    while pos + 8 <= end {
        let h = src.at(pos, 16);
        if h.len() < 8 {
            break;
        }
        let mut size = be32(&h, 0);
        let mut hl = 8;
        if size == 1 && h.len() == 16 {
            size = u64::from_be_bytes(h[8..16].try_into().unwrap());
            hl = 16;
        } else if size == 0 {
            size = end - pos;
        }
        if size < hl || pos + size > end {
            break;
        }
        out.push(Box_ { kind: h[4..8].try_into().unwrap(), start: pos + hl, end: pos + size });
        pos += size;
    }
    out
}

fn open_heif(src: &dyn Src) -> Option<Opened> {
    let top = boxes(src, 0, src.len());
    let ftyp = top.iter().find(|b| &b.kind == b"ftyp")?;
    let major = src.at(ftyp.start, 4);
    let meta = top.iter().find(|b| &b.kind == b"meta")?;
    let inner = boxes(src, meta.start + 4, meta.end);
    let find = |k: &[u8; 4]| inner.iter().find(|b| &b.kind == k);
    let pitm = find(b"pitm")?;
    let pv = src.at(pitm.start, 8);
    let primary = if pv[0] == 0 { be16(&pv, 4) } else { be32(&pv, 4) };
    // iinf: item id -> (type, content type)
    let mut items: Vec<(u64, [u8; 4], Vec<u8>)> = Vec::new();
    if let Some(iinf) = find(b"iinf") {
        let v = src.at(iinf.start, 1);
        let skip = if v.first() == Some(&0) { 6 } else { 8 };
        for infe in boxes(src, iinf.start + skip, iinf.end).iter().filter(|b| &b.kind == b"infe") {
            let d = src.at(infe.start, (infe.end - infe.start) as usize);
            if d.first().is_some_and(|&ver| ver >= 2) && d.len() >= 12 {
                let (id, at) = if d[0] == 2 { (be16(&d, 4), 8) } else { (be32(&d, 4), 10) };
                let kind: [u8; 4] = d[at..at + 4].try_into().unwrap();
                let rest = &d[at + 4..];
                let name_end = rest.iter().position(|&b| b == 0).map_or(rest.len(), |i| i + 1);
                let ct = rest[name_end..].split(|&b| b == 0).next().unwrap_or(&[]).to_vec();
                items.push((id, kind, ct));
            }
        }
    }
    let ptype = items.iter().find(|i| i.0 == primary).map(|i| i.1)?;
    let format = match (&major[..], &ptype) {
        (b"avif" | b"avis", _) | (_, b"av01") => "AVIF",
        _ => "HEIF",
    };
    // iref: (type, from, [to])
    let mut refs: Vec<([u8; 4], u64, Vec<u64>)> = Vec::new();
    if let Some(iref) = find(b"iref") {
        let v = src.at(iref.start, 1).first().copied().unwrap_or(0);
        for r in boxes(src, iref.start + 4, iref.end) {
            let d = src.at(r.start, (r.end - r.start) as usize);
            let w = if v == 0 { 2 } else { 4 };
            if d.len() < 2 * w + 2 {
                continue;
            }
            let rd = |i: usize| if w == 2 { be16(&d, i) } else { be32(&d, i) };
            let from = rd(0);
            let n = be16(&d, w) as usize;
            let to: Vec<u64> = (0..n).filter(|i| w + 2 + (i + 1) * w <= d.len()).map(|i| rd(w + 2 + i * w)).collect();
            refs.push((r.kind, from, to));
        }
    }
    // properties of the primary item: ispe (size), irot (turn), auxC of an auxl item pointing at it (alpha)
    let (mut props, mut assoc): (Vec<Box_>, Vec<(u64, Vec<usize>)>) = (Vec::new(), Vec::new());
    if let Some(iprp) = find(b"iprp") {
        let ib = boxes(src, iprp.start, iprp.end);
        if let Some(ipco) = ib.iter().find(|b| &b.kind == b"ipco") {
            props = boxes(src, ipco.start, ipco.end);
        }
        if let Some(ipma) = ib.iter().find(|b| &b.kind == b"ipma") {
            let d = src.at(ipma.start, (ipma.end - ipma.start) as usize);
            if d.len() >= 8 {
                let (ver, flags) = (d[0], d[3]);
                let n = be32(&d, 4);
                let mut p = 8usize;
                for _ in 0..n {
                    let id = if ver < 1 { be16(&d, p) } else { be32(&d, p) };
                    p += if ver < 1 { 2 } else { 4 };
                    let Some(&k) = d.get(p) else { break };
                    p += 1;
                    let mut list = Vec::new();
                    for _ in 0..k {
                        let idx = if flags & 1 != 0 {
                            let x = be16(&d, p) & 0x7FFF;
                            p += 2;
                            x
                        } else {
                            let x = d[p] as u64 & 0x7F;
                            p += 1;
                            x
                        };
                        if idx > 0 {
                            list.push(idx as usize - 1);
                        }
                    }
                    assoc.push((id, list));
                }
            }
        }
    }
    let prop_of = |id: u64, k: &[u8; 4]| -> Option<Vec<u8>> {
        let a = assoc.iter().find(|a| a.0 == id)?;
        a.1.iter().filter_map(|&i| props.get(i)).find(|b| &b.kind == k).map(|b| src.at(b.start, (b.end - b.start) as usize))
    };
    let ispe = prop_of(primary, b"ispe").filter(|d| d.len() >= 12)?;
    let (mut w, mut h) = (be32(&ispe, 4), be32(&ispe, 8));
    if prop_of(primary, b"irot").and_then(|d| d.first().copied()).is_some_and(|r| r & 3 == 1 || r & 3 == 3) {
        std::mem::swap(&mut w, &mut h);
    }
    let alpha = refs.iter().filter(|r| &r.0 == b"auxl" && r.2.contains(&primary)).any(|r| {
        prop_of(r.1, b"auxC").is_some_and(|d| {
            let urn = &d[4.min(d.len())..];
            urn.starts_with(b"urn:mpeg:hevc:2015:auxid:1") || urn.starts_with(b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha")
        })
    });
    // the Exif and XMP items describing the primary picture
    let described = |id: u64| refs.iter().any(|r| &r.0 == b"cdsc" && r.1 == id && r.2.contains(&primary));
    let exif_id = items.iter().find(|i| &i.1 == b"Exif" && described(i.0)).or_else(|| items.iter().find(|i| &i.1 == b"Exif")).map(|i| i.0);
    let xmp_id = items.iter().find(|i| &i.1 == b"mime" && i.2 == b"application/rdf+xml").map(|i| i.0);
    let data_of = |id: u64| -> Option<Vec<u8>> {
        let iloc = find(b"iloc")?;
        let d = src.at(iloc.start, (iloc.end - iloc.start).min(1 << 20) as usize);
        let ver = *d.first()?;
        let (os_, ls) = ((d[4] >> 4) as usize, (d[4] & 15) as usize);
        let (bs, is_) = ((d[5] >> 4) as usize, if ver == 1 || ver == 2 { (d[5] & 15) as usize } else { 0 });
        let mut p = 6usize;
        let rd = |p: &mut usize, n: usize| -> Option<u64> {
            let b = d.get(*p..*p + n)?;
            *p += n;
            Some(b.iter().fold(0u64, |a, x| a << 8 | *x as u64))
        };
        let count = if ver < 2 { rd(&mut p, 2)? } else { rd(&mut p, 4)? };
        for _ in 0..count {
            let item = if ver < 2 { rd(&mut p, 2)? } else { rd(&mut p, 4)? };
            let method = if ver == 1 || ver == 2 { rd(&mut p, 2)? & 15 } else { 0 };
            let _dri = rd(&mut p, 2)?;
            let base = rd(&mut p, bs)?;
            let ext = rd(&mut p, 2)?;
            let mut out = Vec::new();
            for _ in 0..ext {
                if is_ > 0 {
                    rd(&mut p, is_)?;
                }
                let off = rd(&mut p, os_)?;
                let len = rd(&mut p, ls)?;
                if item == id {
                    if method != 0 {
                        return None;
                    }
                    out.extend(src.at(base + off, len.min(16 << 20) as usize));
                }
            }
            if item == id {
                return Some(out);
            }
        }
        None
    };
    let exif = exif_id.and_then(data_of).and_then(|d| {
        // 4 bytes: where the TIFF header starts after them.
        let skip = be32(d.get(..4)?, 0) as usize;
        d.get(4 + skip..).map(<[u8]>::to_vec)
    });
    Some(Opened {
        format,
        mode: if alpha { "RGBA" } else { "RGB" },
        size: (w, h),
        exif: exif.map_or(ExifSource::None, ExifSource::Bytes),
        xmp: xmp_id.and_then(data_of),
        reset_orientation: format == "HEIF",
    })
}

/// Image.open(): what Pillow would identify this file as, from its content.
fn open_image(src: &dyn Src) -> Option<(Opened, Option<Exif>)> {
    let head = src.at(0, 16);
    let o = if head.starts_with(b"\xFF\xD8\xFF") {
        open_jpeg(src)?
    } else if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        open_png(src)?
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        open_gif(src)?
    } else if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        open_webp(src)?
    } else if head.starts_with(b"BM") {
        open_bmp(src)?
    } else if head.len() >= 4 && PREFIXES.iter().any(|p| &head[..4] == *p) {
        let (o, e) = open_tiff(src)?;
        return Some((o, Some(e)));
    } else if head.starts_with(b"\x00\x00\x01\x00") {
        open_ico(src)?
    } else if head.len() >= 12 && &head[4..8] == b"ftyp" {
        open_heif(src)?
    } else {
        return None;
    };
    Some((o, None))
}

/// Image.getexif(): None where Pillow raises; the XMP orientation is added when EXIF has none.
fn getexif(o: &Opened, tiff: Option<Exif>) -> Option<Exif> {
    let mut e = match (&o.exif, tiff) {
        (ExifSource::Tiff, Some(e)) => e,
        (ExifSource::Bytes(b), _) => exif_bytes(b)?,
        _ => Exif::default(),
    };
    if o.reset_orientation && get(&e.ifd0, 0x0112).is_some() {
        put(&mut e.ifd0, 0x0112, V::Int(1));
    }
    if get(&e.ifd0, 0x0112).is_none() {
        static XMP_ORIENT: LazyLock<regex::bytes::Regex> = LazyLock::new(|| regex::bytes::Regex::new(r#"tiff:Orientation(="|>)([0-9])"#).unwrap());
        if let Some(c) = o.xmp.as_deref().and_then(|x| XMP_ORIENT.captures(x)) {
            let v = if o.reset_orientation { 1 } else { (c[2][0] - b'0') as i128 };
            e.ifd0.push((0x0112, V::Int(v)));
        }
    }
    Some(e)
}

// ---------------------------------------------------------------- the answers

fn source(fd: &OwnedFd) -> Option<File> {
    let f = File::from(fd.try_clone().ok()?);
    Some(f)
}

/// image_metadata(): {} for what Pillow cannot open; without "tags" when its EXIF cannot be read.
pub fn image_metadata(fd: &OwnedFd) -> Value {
    let Some(f) = source(fd) else { return json!({}) };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let src = FileSrc { f: &f, len };
    let Some((o, tiff)) = open_image(&src) else { return json!({}) };
    let mut out = Map::new();
    out.insert("width".into(), json!(o.size.0));
    out.insert("height".into(), json!(o.size.1));
    out.insert("format".into(), json!(o.format));
    out.insert("mode".into(), json!(o.mode));
    if let Some(tags) = getexif(&o, tiff).and_then(|e| exif_tags(&e)) {
        const SHORT: &[&str] = &["Make", "Model", "DateTime", "Orientation", "DateTimeOriginal", "ExposureTime", "FNumber", "ISOSpeedRatings", "FocalLength"];
        let short: Map<String, Value> = tags.iter().filter(|(n, _)| SHORT.contains(&n.as_str())).map(|(n, t)| (n.clone(), json!(t))).collect();
        out.insert("tags".into(), Value::Array(tags.iter().map(|(n, t)| json!([n, t])).collect()));
        out.insert("exif".into(), Value::Object(short));
    }
    Value::Object(out)
}

fn round6(x: f64) -> f64 {
    format!("{x:.6}").parse().unwrap_or(x)
}

fn gps_degrees(v: Option<&V>, r: Option<&V>, default: &str) -> Option<f64> {
    let V::T(items) = v? else { return None };
    if items.len() != 3 {
        return None;
    }
    let p: Vec<f64> = items.iter().map(V::num).collect::<Option<_>>()?;
    let deg = p[0] + p[1] / 60.0 + p[2] / 3600.0;
    let r = match r {
        Some(V::Str(s)) => s.to_uppercase(),
        Some(_) => String::new(),
        None => default.into(),
    };
    Some(round6(if r == "S" || r == "W" { -deg } else { deg }))
}

/// capture_info() for a photo: {} when it carries neither date nor place, or cannot be read.
pub fn image_capture(fd: &OwnedFd) -> Value {
    let Some(f) = source(fd) else { return json!({}) };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let src = FileSrc { f: &f, len };
    let Some((o, tiff)) = open_image(&src) else { return json!({}) };
    let Some(e) = getexif(&o, tiff) else { return json!({}) };
    let mut out = Map::new();
    static WHEN: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"^(\d{4}):(\d{2}):(\d{2})[ T](\d{2}):(\d{2}):(\d{2})").unwrap());
    let truthy = |v: &&V| match v {
        V::Str(s) => !s.is_empty(),
        V::Bytes(b) => !b.is_empty(),
        V::Int(i) => *i != 0,
        V::T(t) => !t.is_empty(),
        V::F(f) => *f != 0.0,
        V::Rat(n, d) => *n != 0 || *d == 0,
    };
    let when = get(&e.exif, 0x9003).filter(truthy).or_else(|| get(&e.ifd0, 0x0132));
    if let Some(V::Str(s)) = when {
        if let Some(c) = WHEN.captures(s) {
            if &c[1] != "0000" {
                out.insert("date".into(), json!(format!("{}-{}-{}T{}:{}:{}", &c[1], &c[2], &c[3], &c[4], &c[5], &c[6])));
            }
        }
    }
    if get(&e.gps, 2).is_some() && get(&e.gps, 4).is_some() {
        let lat = gps_degrees(get(&e.gps, 2), get(&e.gps, 1), "N");
        let lon = gps_degrees(get(&e.gps, 4), get(&e.gps, 3), "E");
        let (Some(lat), Some(lon)) = (lat, lon) else { return json!({}) };
        if (lat, lon) != (0.0, 0.0) && lat.abs() <= 90.0 && lon.abs() <= 180.0 {
            out.insert("gps".into(), json!([lat, lon]));
        }
    }
    Value::Object(out)
}

fn ffprobe(fd: &OwnedFd, entries: &str) -> Option<Value> {
    let args = vec![os("-v"), os("error"), os("-show_entries"), os(entries), os("-of"), os("json"), fd_arg(fd)];
    let out = run_capture("ffprobe", &args, &[fd], 15.0)?;
    serde_json::from_slice(if out.is_empty() { b"{}" } else { &out }).ok()
}

/// float() of a JSON value as ffprobe writes them (numbers as strings).
fn fnum(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::String(s) => crate::api::find::py_float(s),
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

/// capture_info() for a video: the QuickTime creation date and location.
pub fn video_capture(fd: &OwnedFd) -> Value {
    if !crate::api::media::on_path("ffprobe") {
        return json!({});
    }
    let Some(j) = ffprobe(fd, "format_tags") else { return json!({}) };
    let tags: Map<String, Value> = j.get("format").and_then(|f| f.get("tags")).and_then(Value::as_object).map(|m| m.iter().map(|(k, v)| (k.to_lowercase(), v.clone())).collect()).unwrap_or_default();
    let s = |k: &str| tags.get(k).and_then(Value::as_str).filter(|v| !v.is_empty()).map(str::to_string);
    let mut out = Map::new();
    if let Some(when) = s("com.apple.quicktime.creationdate").or_else(|| s("creation_time")) {
        if !when.starts_with("1970") && !when.starts_with("1904") {
            static ZONE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"([+-]\d{2})(\d{2})$").unwrap());
            out.insert("date".into(), json!(ZONE.replace(&when, "$1:$2")));
        }
    }
    static LOC: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"^([+-]\d+(?:\.\d+)?)([+-]\d+(?:\.\d+)?)").unwrap());
    if let Some(c) = LOC.captures(&s("com.apple.quicktime.location.iso6709").or_else(|| s("location")).unwrap_or_default()) {
        if let (Ok(a), Ok(b)) = (c[1].parse::<f64>(), c[2].parse::<f64>()) {
            out.insert("gps".into(), json!([round6(a), round6(b)]));
        }
    }
    Value::Object(out)
}

/// video_details(): {} without ffprobe.
pub fn video_details(fd: &OwnedFd) -> Value {
    if !crate::api::media::on_path("ffprobe") {
        return json!({});
    }
    let Some(data) = ffprobe(fd, "format=duration,bit_rate:stream=codec_type,codec_name,width,height,avg_frame_rate,channels:stream_tags=rotate:stream_side_data=rotation") else {
        return json!({});
    };
    let mut out = Map::new();
    let empty = Map::new();
    let fmt = data.get("format").and_then(Value::as_object).unwrap_or(&empty);
    // int(fmt["bit_rate"]): a ValueError skips the rest of the format part.
    let present = |k: &str| fmt.get(k).is_some_and(|v| !matches!(v, Value::Null) && v.as_str() != Some(""));
    let dur = if present("duration") { fnum(fmt.get("duration")) } else { Some(0.0) };
    if let Some(d) = dur {
        if d > 0.0 {
            out.insert("duration".into(), json!(round_n(d, 2)));
        }
        if present("bit_rate") {
            let br = match fmt.get("bit_rate") {
                Some(Value::String(s)) => s.trim().replace('_', "").parse::<i64>().ok(),
                Some(Value::Number(n)) => n.as_i64(),
                _ => None,
            };
            if let Some(b) = br.filter(|b| *b > 0) {
                out.insert("bitrate".into(), json!(b));
            }
        }
    }
    for st in data.get("streams").and_then(Value::as_array).cloned().unwrap_or_default() {
        let kind = st.get("codec_type").and_then(Value::as_str);
        let width = st.get("width").and_then(Value::as_i64).filter(|w| *w != 0);
        if kind == Some("video") && !out.contains_key("codec") && width.is_some() {
            let turn = st
                .get("tags")
                .and_then(|t| t.get("rotate"))
                .cloned()
                .or_else(|| st.get("side_data_list").and_then(Value::as_array).and_then(|l| l.iter().find_map(|d| d.get("rotation").cloned())));
            let sideways = fnum(turn.as_ref()).is_some_and(|t| (t.trunc() as i64).abs() % 180 == 90);
            let (w, h) = (width.unwrap_or(0), st.get("height").and_then(Value::as_i64).unwrap_or(0));
            out.insert("codec".into(), st.get("codec_name").cloned().unwrap_or(Value::Null));
            out.insert("width".into(), json!(if sideways { h } else { w }));
            out.insert("height".into(), json!(if sideways { w } else { h }));
            let rate = st.get("avg_frame_rate").and_then(Value::as_str).unwrap_or("0/1");
            if let Some((n, d)) = rate.split_once('/') {
                if let (Some(n), Some(d)) = (crate::api::find::py_float(n), crate::api::find::py_float(d)) {
                    if n > 0.0 && d > 0.0 {
                        out.insert("fps".into(), json!(round_n(n / d, 2)));
                    }
                }
            }
        } else if kind == Some("audio") && !out.contains_key("audio") {
            out.insert("audio".into(), st.get("codec_name").cloned().unwrap_or(Value::Null));
        }
    }
    Value::Object(out)
}

fn round_n(x: f64, n: usize) -> f64 {
    format!("{x:.n$}").parse().unwrap_or(x)
}


#[cfg(test)]
mod cap_tests {
    use super::{FileSrc, Src, MAX_TAG_BYTES};

    #[test]
    fn a_tag_claiming_more_than_the_cap_reads_only_the_cap() {
        let p = std::env::temp_dir().join(format!("pcm-imgmeta-cap-{}", std::process::id()));
        let f = std::fs::File::create(&p).unwrap();
        f.set_len(MAX_TAG_BYTES as u64 * 2).unwrap(); // sparse: no disk used
        let f = std::fs::File::open(&p).unwrap();
        let src = FileSrc { f: &f, len: MAX_TAG_BYTES as u64 * 2 };
        assert_eq!(src.at(0, MAX_TAG_BYTES * 2).len(), MAX_TAG_BYTES);
        assert_eq!(src.at(10, 4).len(), 4);
        let _ = std::fs::remove_file(&p);
    }
}
