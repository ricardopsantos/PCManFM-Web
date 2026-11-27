//! Turning the pictures that have no orientation tag viewers honour: PNG, WebP, HEIC (Python's rotate_pixels()).
//!
//! - PNG is rewritten with every sample value unchanged (palette, bit depth and transparency as they were; every other
//!   chunk carried over, pHYs turned with the picture), and that is checked by decoding the result.
//! - Lossless WebP likewise, through the image crate's lossless encoder.
//! - Lossy WebP (cwebp, quality 95) and HEIC (heif-dec, then heif-enc, quality 95) must be re-encoded: the caller keeps
//!   the original in the trash.
//! EXIF, the colour profile and XMP are kept; an orientation tag is applied first, exactly once, and set to 1.

use std::ffi::OsString;
use std::io::Cursor;
use std::os::fd::OwnedFd;
use std::path::Path;

use axum::http::StatusCode;
use image::DynamicImage;

use crate::api::media::{fd_arg, run_tool};
use crate::error::{ApiError, ApiResult};

fn unsupported(m: &str) -> ApiError {
    ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, m)
}

fn unchecked() -> ApiError {
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "the rotated copy did not check out; the file was left unchanged")
}

fn unreadable() -> ApiError {
    unsupported("this image could not be rotated; it is left as it is")
}

// ---------------------------------------------------------------- EXIF

/// The orientation tag of a TIFF-structured EXIF block: (offset of its value, value).
fn exif_orientation(t: &[u8]) -> Option<(usize, u16)> {
    let little = match t.get(..4)? {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let u16_at = |o: usize| -> Option<u16> {
        let b: [u8; 2] = t.get(o..o + 2)?.try_into().ok()?;
        Some(if little { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) })
    };
    let u32_at = |o: usize| -> Option<u32> {
        let b: [u8; 4] = t.get(o..o + 4)?.try_into().ok()?;
        Some(if little { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) })
    };
    let ifd = u32_at(4)? as usize;
    let n = u16_at(ifd)? as usize;
    for i in 0..n {
        let e = ifd + 2 + i * 12;
        if u16_at(e)? == 0x0112 {
            return Some((e + 8, u16_at(e + 8)?));
        }
    }
    None
}

/// The TIFF part of an EXIF block, past an "Exif\0\0" header if there is one.
fn tiff_start(b: &[u8]) -> usize {
    if b.starts_with(b"Exif\0\0") {
        6
    } else {
        0
    }
}

/// Drop the orientation tag (the picture is stored upright now), as Pillow's exif_transpose() does: the entry goes,
/// the later ones move up and the freed 12 bytes become padding, so no other offset changes. The value it had.
fn exif_upright(b: &mut [u8]) -> u16 {
    let s = tiff_start(b);
    let Some((at, v)) = exif_orientation(&b[s..]) else { return 1 };
    let t = &mut b[s..];
    let little = t[0] == b'I';
    let ifd = {
        let x: [u8; 4] = t[4..8].try_into().unwrap();
        (if little { u32::from_le_bytes(x) } else { u32::from_be_bytes(x) }) as usize
    };
    let n = {
        let x: [u8; 2] = t[ifd..ifd + 2].try_into().unwrap();
        if little { u16::from_le_bytes(x) } else { u16::from_be_bytes(x) }
    };
    let entry = at - 8;
    let end = ifd + 2 + n as usize * 12 + 4; // entries, then the next-IFD pointer
    if end > t.len() {
        return v;
    }
    t.copy_within(entry + 12..end, entry);
    t[end - 12..end].fill(0);
    let c = if little { (n - 1).to_le_bytes() } else { (n - 1).to_be_bytes() };
    t[ifd..ifd + 2].copy_from_slice(&c);
    v
}

// ---------------------------------------------------------------- sample grids

/// A decoded picture as stored: rows of packed pixels, `bits` per pixel.
#[derive(Clone, PartialEq)]
struct Raw {
    w: usize,
    h: usize,
    bits: usize,
    data: Vec<u8>,
}

#[derive(Clone, Copy)]
enum Op {
    Cw,
    Ccw,
    Half,
    FlipH,
    FlipV,
    Transpose,
    Transverse,
}

impl Raw {
    fn stride(w: usize, bits: usize) -> usize {
        (w * bits).div_ceil(8)
    }

    fn get(&self, x: usize, y: usize) -> u64 {
        let row = y * Self::stride(self.w, self.bits);
        if self.bits >= 8 {
            let n = self.bits / 8;
            let o = row + x * n;
            self.data[o..o + n].iter().fold(0u64, |a, b| a << 8 | *b as u64)
        } else {
            let bit = x * self.bits;
            let byte = self.data[row + bit / 8];
            let shift = 8 - self.bits - bit % 8;
            ((byte >> shift) & ((1 << self.bits) - 1) as u8) as u64
        }
    }

    fn set(&mut self, x: usize, y: usize, v: u64) {
        let row = y * Self::stride(self.w, self.bits);
        if self.bits >= 8 {
            let n = self.bits / 8;
            let o = row + x * n;
            for i in 0..n {
                self.data[o + i] = (v >> (8 * (n - 1 - i))) as u8;
            }
        } else {
            let bit = x * self.bits;
            let shift = 8 - self.bits - bit % 8;
            let mask = (((1u16 << self.bits) - 1) as u8) << shift;
            let b = &mut self.data[row + bit / 8];
            *b = (*b & !mask) | (((v as u8) << shift) & mask);
        }
    }

    fn apply(&self, op: Op) -> Raw {
        let (w, h) = (self.w, self.h);
        let (nw, nh) = match op {
            Op::Cw | Op::Ccw | Op::Transpose | Op::Transverse => (h, w),
            _ => (w, h),
        };
        let mut out = Raw { w: nw, h: nh, bits: self.bits, data: vec![0; Self::stride(nw, self.bits) * nh] };
        for dy in 0..nh {
            for dx in 0..nw {
                let (sx, sy) = match op {
                    Op::Cw => (dy, h - 1 - dx),
                    Op::Ccw => (w - 1 - dy, dx),
                    Op::Half => (w - 1 - dx, h - 1 - dy),
                    Op::FlipH => (w - 1 - dx, dy),
                    Op::FlipV => (dx, h - 1 - dy),
                    Op::Transpose => (dy, dx),
                    Op::Transverse => (w - 1 - dy, h - 1 - dx),
                };
                out.set(dx, dy, self.get(sx, sy));
            }
        }
        out
    }

    /// ImageOps.exif_transpose(): the picture as it is meant to be seen.
    fn upright(self, orientation: u16) -> Raw {
        match orientation {
            2 => self.apply(Op::FlipH),
            3 => self.apply(Op::Half),
            4 => self.apply(Op::FlipV),
            5 => self.apply(Op::Transpose),
            6 => self.apply(Op::Cw),
            7 => self.apply(Op::Transverse),
            8 => self.apply(Op::Ccw),
            _ => self,
        }
    }
}

// ---------------------------------------------------------------- PNG

struct Chunk {
    kind: [u8; 4],
    data: Vec<u8>,
}

const PNG_SIG: &[u8] = b"\x89PNG\r\n\x1a\n";

fn png_chunks(b: &[u8]) -> Option<Vec<Chunk>> {
    if !b.starts_with(PNG_SIG) {
        return None;
    }
    let mut out = Vec::new();
    let mut i = 8;
    while i + 12 <= b.len() {
        let n = u32::from_be_bytes(b[i..i + 4].try_into().ok()?) as usize;
        let kind: [u8; 4] = b[i + 4..i + 8].try_into().ok()?;
        let data = b.get(i + 8..i + 8 + n)?.to_vec();
        out.push(Chunk { kind, data });
        i += 12 + n;
        if &kind == b"IEND" {
            break;
        }
    }
    Some(out)
}

fn put_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut h = crc32fast::Hasher::new();
    h.update(kind);
    h.update(data);
    out.extend_from_slice(&h.finalize().to_be_bytes());
}

struct PngPicture {
    raw: Raw,
    color: png::ColorType,
    depth: png::BitDepth,
    palette: Option<Vec<u8>>,
    trns: Option<Vec<u8>>,
}

fn png_decode(b: &[u8]) -> Option<PngPicture> {
    let mut dec = png::Decoder::new(Cursor::new(b));
    dec.set_transformations(png::Transformations::IDENTITY);
    let mut reader = dec.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let frame = reader.next_frame(&mut buf).ok()?;
    let info = reader.info();
    let bits = info.color_type.samples() * info.bit_depth as usize;
    buf.truncate(frame.line_size * frame.height as usize);
    if frame.line_size != Raw::stride(frame.width as usize, bits) {
        return None;
    }
    Some(PngPicture {
        raw: Raw { w: frame.width as usize, h: frame.height as usize, bits, data: buf },
        color: info.color_type,
        depth: info.bit_depth,
        palette: info.palette.as_ref().map(|p| p.to_vec()),
        trns: info.trns.as_ref().map(|t| t.to_vec()),
    })
}

/// The decoded size an IHDR declares, in bytes (rows of packed samples, a filter byte each).
pub(crate) fn png_pixel_bytes(ihdr: &[u8]) -> Option<u64> {
    let w = u32::from_be_bytes(ihdr.get(0..4)?.try_into().ok()?) as u64;
    let h = u32::from_be_bytes(ihdr.get(4..8)?.try_into().ok()?) as u64;
    let (depth, color) = (*ihdr.get(8)? as u64, *ihdr.get(9)?);
    let samples = match color {
        0 | 3 => 1,
        4 => 2,
        2 => 3,
        6 => 4,
        _ => return None,
    };
    Some((w * samples * depth).div_ceil(8).saturating_add(1).saturating_mul(h))
}

/// A PNG turned a quarter, every sample value kept.
pub fn rotate_png(src: &[u8], right: bool) -> ApiResult<Vec<u8>> {
    let chunks = png_chunks(src).ok_or_else(unreadable)?;
    if chunks.iter().any(|c| &c.kind == b"acTL") {
        return Err(unsupported("an animated or multi-image file cannot be rotated here; it is left as it is"));
    }
    // A few bytes of PNG can claim a 60000 x 60000 picture: the pixels, and the four copies made of them, are
    // reserved from the decode budget before anything is allocated, so such a file is refused, not an abort.
    let need = chunks.iter().find(|c| &c.kind == b"IHDR").and_then(|c| png_pixel_bytes(&c.data)).ok_or_else(unreadable)?;
    let _room = crate::api::thumb::reserve_pixels(need.saturating_mul(4))
        .ok_or_else(|| ApiError::new(axum::http::StatusCode::PAYLOAD_TOO_LARGE, "this picture is too large to rotate here"))?;
    let pic = png_decode(src).ok_or_else(unreadable)?;
    let mut exif = chunks.iter().find(|c| &c.kind == b"eXIf").map(|c| c.data.clone());
    let orientation = exif.as_mut().map(|e| exif_upright(e)).unwrap_or(1);
    let turned = pic.raw.clone().upright(orientation).apply(if right { Op::Cw } else { Op::Ccw });

    let mut enc_out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut enc_out, turned.w as u32, turned.h as u32);
        enc.set_color(pic.color);
        enc.set_depth(pic.depth);
        if let Some(p) = &pic.palette {
            enc.set_palette(p.clone());
        }
        if let Some(t) = &pic.trns {
            enc.set_trns(t.clone());
        }
        let mut wr = enc.write_header().map_err(|_| unreadable())?;
        wr.write_image_data(&turned.data).map_err(|_| unreadable())?;
        wr.finish().map_err(|_| unreadable())?;
    }
    let fresh = png_chunks(&enc_out).ok_or_else(unchecked)?;
    let mut out = PNG_SIG.to_vec();
    let ihdr = fresh.iter().find(|c| &c.kind == b"IHDR").ok_or_else(unchecked)?;
    put_chunk(&mut out, b"IHDR", &ihdr.data);
    let mut idat_done = false;
    for c in &chunks {
        match &c.kind {
            b"IHDR" | b"IEND" => {}
            b"IDAT" if idat_done => {}
            b"IDAT" => {
                for f in fresh.iter().filter(|f| &f.kind == b"IDAT") {
                    put_chunk(&mut out, b"IDAT", &f.data);
                }
                idat_done = true;
            }
            b"pHYs" if c.data.len() == 9 => {
                // Pixels per unit across and down change places with the picture.
                let mut d = c.data[4..8].to_vec();
                d.extend_from_slice(&c.data[0..4]);
                d.push(c.data[8]);
                put_chunk(&mut out, b"pHYs", &d);
            }
            b"eXIf" => put_chunk(&mut out, b"eXIf", exif.as_deref().unwrap_or(&c.data)),
            k => put_chunk(&mut out, k, &c.data),
        }
    }
    put_chunk(&mut out, b"IEND", &[]);
    // The check: what was written decodes to exactly the turned samples, palette and transparency included.
    let back = png_decode(&out).ok_or_else(unchecked)?;
    if back.raw != turned || back.palette != pic.palette || back.trns != pic.trns || back.color != pic.color || back.depth != pic.depth {
        return Err(unchecked());
    }
    Ok(out)
}

// ---------------------------------------------------------------- WebP

fn riff_chunks(b: &[u8]) -> Option<Vec<Chunk>> {
    if b.len() < 12 || &b[..4] != b"RIFF" || &b[8..12] != b"WEBP" {
        return None;
    }
    let mut out = Vec::new();
    let mut i = 12;
    while i + 8 <= b.len() {
        let kind: [u8; 4] = b[i..i + 4].try_into().ok()?;
        let n = u32::from_le_bytes(b[i + 4..i + 8].try_into().ok()?) as usize;
        out.push(Chunk { kind, data: b.get(i + 8..i + 8 + n)?.to_vec() });
        i += 8 + n + n % 2;
    }
    Some(out)
}

fn riff(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut body = b"WEBP".to_vec();
    for (k, d) in chunks {
        body.extend_from_slice(*k);
        body.extend_from_slice(&(d.len() as u32).to_le_bytes());
        body.extend_from_slice(d);
        if d.len() % 2 == 1 {
            body.push(0);
        }
    }
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn webp_decode(b: &[u8]) -> Option<DynamicImage> {
    image::load_from_memory_with_format(b, image::ImageFormat::WebP).ok()
}

/// A WebP turned a quarter: (bytes, lossless). Lossless stays lossless with every pixel checked; lossy is
/// re-encoded by cwebp.
pub fn rotate_webp(src: &[u8], right: bool, spool: &Path) -> ApiResult<(Vec<u8>, bool)> {
    let chunks = riff_chunks(src).ok_or_else(unreadable)?;
    let mut img = webp_decode(src).ok_or_else(unreadable)?;
    let flags = chunks.iter().find(|c| &c.kind == b"VP8X").and_then(|c| c.data.first().copied()).unwrap_or(0);
    if flags & 0x02 != 0 || chunks.iter().any(|c| &c.kind == b"ANIM" || &c.kind == b"ANMF") {
        return Err(unsupported("an animated or multi-image file cannot be rotated here; it is left as it is"));
    }
    let lossless = src[..src.len().min(64)].windows(4).any(|w| w == b"VP8L");
    let find = |k: &[u8; 4]| chunks.iter().find(|c| &c.kind == k).map(|c| c.data.clone());
    let (icc, mut exif, xmp) = (find(b"ICCP"), find(b"EXIF"), find(b"XMP "));
    let orientation = exif.as_mut().map(|e| exif_upright(e)).unwrap_or(1);
    if let Some(o) = image::metadata::Orientation::from_exif(orientation as u8) {
        img.apply_orientation(o);
    }
    let img = if right { img.rotate90() } else { img.rotate270() };
    let alpha = img.color().has_alpha();
    let (w, h) = (img.width(), img.height());
    let stream: Vec<(&[u8; 4], Vec<u8>)> = if lossless {
        let mut enc_out = Vec::new();
        let (bytes, ct) = if alpha { (img.to_rgba8().into_raw(), image::ExtendedColorType::Rgba8) } else { (img.to_rgb8().into_raw(), image::ExtendedColorType::Rgb8) };
        image::codecs::webp::WebPEncoder::new_lossless(&mut enc_out).encode(&bytes, w, h, ct).map_err(|_| unreadable())?;
        let vp8l = riff_chunks(&enc_out).and_then(|c| c.into_iter().find(|c| &c.kind == b"VP8L")).ok_or_else(unchecked)?;
        vec![(b"VP8L", vp8l.data)]
    } else {
        let png = spool.join(format!(".pcmanfm-{}.png", crate::api::media::hex(32)));
        let webp = spool.join(format!(".pcmanfm-{}.webp", crate::api::media::hex(32)));
        let r = (|| {
            img.save_with_format(&png, image::ImageFormat::Png).map_err(|_| unreadable())?;
            let args: Vec<OsString> = ["-quiet", "-q", "95", "-m", "4", "-exact"].iter().map(OsString::from).chain([png.clone().into(), "-o".into(), webp.clone().into()]).collect();
            if !run_tool("cwebp", &args, &[], 120.0, "rotating a WebP", true, 5.0)? {
                return Err(unreadable());
            }
            let enc = std::fs::read(&webp)?;
            let c = riff_chunks(&enc).ok_or_else(unchecked)?;
            Ok(c.into_iter().filter(|c| &c.kind == b"ALPH" || &c.kind == b"VP8 ").map(|c| (if &c.kind == b"ALPH" { b"ALPH" } else { b"VP8 " }, c.data)).collect())
        })();
        let _ = std::fs::remove_file(&png);
        let _ = std::fs::remove_file(&webp);
        r?
    };
    let has_alph = stream.iter().any(|(k, _)| *k == b"ALPH");
    let mut parts: Vec<(&[u8; 4], &[u8])> = Vec::new();
    let vp8x;
    if icc.is_some() || exif.is_some() || xmp.is_some() || has_alph {
        let mut f = 0u8;
        if icc.is_some() {
            f |= 0x20;
        }
        if alpha {
            f |= 0x10;
        }
        if exif.is_some() {
            f |= 0x08;
        }
        if xmp.is_some() {
            f |= 0x04;
        }
        let mut d = vec![f, 0, 0, 0];
        d.extend_from_slice(&(w - 1).to_le_bytes()[..3]);
        d.extend_from_slice(&(h - 1).to_le_bytes()[..3]);
        vp8x = d;
        parts.push((b"VP8X", &vp8x));
    }
    if let Some(i) = &icc {
        parts.push((b"ICCP", i));
    }
    for (k, d) in &stream {
        parts.push((k, d));
    }
    if let Some(e) = &exif {
        parts.push((b"EXIF", e));
    }
    if let Some(x) = &xmp {
        parts.push((b"XMP ", x));
    }
    let out = riff(&parts);
    let back = webp_decode(&out).ok_or_else(unchecked)?;
    if (back.width(), back.height()) != (w, h) || (lossless && back.to_rgba8() != img.to_rgba8()) {
        return Err(unchecked());
    }
    Ok((out, lossless))
}

// ---------------------------------------------------------------- HEIC

/// A HEIC turned a quarter: decoded by heif-dec into a PNG (EXIF and XMP inside it), turned, encoded by heif-enc.
pub fn rotate_heic(fd: &OwnedFd, right: bool, spool: &Path) -> ApiResult<Vec<u8>> {
    let stem = spool.join(format!(".pcmanfm-{}", crate::api::media::hex(32)));
    let png = stem.with_extension("png");
    let turned = stem.with_extension("turned.png");
    let heic = stem.with_extension("heic");
    let r = (|| {
        if !run_tool("heif-dec", &[fd_arg(fd), png.clone().into()], &[fd], 120.0, "rotating HEIC", true, 5.0)? {
            return Err(unreadable());
        }
        let out = rotate_png(&std::fs::read(&png)?, right)?;
        std::fs::write(&turned, &out)?;
        let args: Vec<OsString> = vec!["-q".into(), "95".into(), "-o".into(), heic.clone().into(), turned.clone().into()];
        if !run_tool("heif-enc", &args, &[], 300.0, "rotating HEIC", true, 5.0)? {
            return Err(unreadable());
        }
        Ok(std::fs::read(&heic)?)
    })();
    for f in [&png, &turned, &heic] {
        let _ = std::fs::remove_file(f);
    }
    r
}
