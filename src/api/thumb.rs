//! `/api/thumb`: a JPEG (or PNG, when the picture has transparency) at most `dim` pixels on its long side, cached in
//! `state/thumbs` under the same key as the Python edition. Pictures are decoded by the image crate; HEIC, HEIF and
//! AVIF by libheif's heif-dec; a video's poster frame by ffmpeg. Each tool gets the already checked, open file.

use std::collections::HashMap;
use std::io::{BufReader, Seek};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use image::{DynamicImage, ImageDecoder, ImageEncoder};

use crate::api::files::{send_file, Opened};
use crate::api::media::{self, busy, derived, fd_arg, os, run_tool, touch, Gate, Version, THUMB_WAIT, THUMB_WORKERS};
use crate::app::{blocking, App};
use crate::config::Perm;
use crate::error::{ApiError, ApiResult};
use crate::security::names::media_kind;
use crate::security::paths::{open_checked, Want};

const THUMB_MAX_DIM: i64 = 2048;
const VIEW_PREVIEW_DIM: u32 = 1000;
pub const HEIF_EXT: &[&str] = &[".heic", ".heif", ".avif"];

static THUMB_GATE: LazyLock<Gate> = LazyLock::new(|| Gate::new(*THUMB_WORKERS));
/// The photo viewer's screen-sized previews: a grid of thumbnails cannot starve them.
static VIEW_GATE: LazyLock<Gate> = LazyLock::new(|| Gate::new(*THUMB_WORKERS));
/// Poster frames: a slow or broken video cannot hold the gate every photo thumbnail needs.
static POSTER_GATE: LazyLock<Gate> = LazyLock::new(|| Gate::new(*THUMB_WORKERS));

fn unsupported(msg: &str) -> ApiError {
    ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, msg)
}

pub fn lower_suffix(p: &Path) -> String {
    p.extension().map(|e| format!(".{}", e.to_string_lossy().to_lowercase())).unwrap_or_default()
}

/// The first frame near 1 s (or at 0) of a video, at most 640 px wide: state/video-poster.
pub fn video_poster(app: &App, v: &Version, fd: &std::os::fd::OwnedFd) -> ApiResult<PathBuf> {
    derived(app, v, "video-poster", "jpg", |tmp| {
        for seek in ["1", "0"] {
            let args: Vec<_> = ["-nostdin", "-loglevel", "error", "-y", "-ss", seek, "-i"].iter().map(|s| os(s)).chain([fd_arg(fd)])
                .chain(["-frames:v", "1", "-vf", "scale='min(640,iw)':-2", "-f", "image2"].iter().map(|s| os(s)))
                .chain([tmp.as_os_str().to_os_string()])
                .collect();
            run_tool("ffmpeg", &args, &[fd], 30.0, "video thumbnails", false, 0.0)?;
            if std::fs::metadata(tmp).is_ok_and(|m| m.len() > 0) {
                return Ok(());
            }
        }
        Err(unsupported("could not read a frame from this video"))
    })
}

/// A HEIC/HEIF/AVIF picture as a PNG (turned as stored), into `out`.
pub fn heif_to_png(fd: &std::os::fd::OwnedFd, out: &Path) -> ApiResult<()> {
    let ok = run_tool("heif-dec", &[fd_arg(fd), out.as_os_str().to_os_string()], &[fd], 60.0, "HEIC preview", false, 0.0)?;
    if !ok || !std::fs::metadata(out).is_ok_and(|m| m.len() > 0) {
        return Err(unsupported("could not convert this HEIC image for preview"));
    }
    Ok(())
}

/// The most one decoded picture may take (PCMANFM_MAX_DECODE_MB, 256): a 64-megapixel RGBA photo.
static DECODE_MAX: LazyLock<u64> = LazyLock::new(|| media_env_mb("PCMANFM_MAX_DECODE_MB", 256));
/// All decodes at once (PCMANFM_DECODE_BUDGET_MB, 512): thumbnails and previews wait for room instead of each
/// taking up to a gigabyte.
static DECODE_BUDGET: LazyLock<Budget> = LazyLock::new(|| Budget::new(media_env_mb("PCMANFM_DECODE_BUDGET_MB", 512).max(*DECODE_MAX)));

fn media_env_mb(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(default) * 1024 * 1024
}

/// A count of bytes taken and given back, waited on with a limit.
pub struct Budget {
    total: u64,
    used: std::sync::Mutex<u64>,
    cv: std::sync::Condvar,
}

pub struct Taken<'a> {
    b: &'a Budget,
    n: u64,
}

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        *self.b.used.lock().unwrap() -= self.n;
        self.b.cv.notify_all();
    }
}

impl Budget {
    pub fn new(total: u64) -> Budget {
        Budget { total, used: std::sync::Mutex::new(0), cv: std::sync::Condvar::new() }
    }

    /// `n` bytes (at most the whole budget), waiting up to `wait` for room.
    pub fn take(&self, n: u64, wait: Duration) -> Option<Taken<'_>> {
        let n = n.min(self.total);
        let end = std::time::Instant::now() + wait;
        let mut used = self.used.lock().unwrap();
        while *used + n > self.total {
            let left = end.checked_duration_since(std::time::Instant::now())?;
            used = self.cv.wait_timeout(used, left).unwrap().0;
        }
        *used += n;
        Some(Taken { b: self, n })
    }
}

/// Decode, apply the EXIF orientation, and (when `dim`) shrink to fit a dim x dim box, never enlarging.
pub fn decode(src: impl std::io::BufRead + Seek, dim: Option<u32>) -> Result<(DynamicImage, Option<Vec<u8>>), ()> {
    let mut reader = image::ImageReader::new(src).with_guessed_format().map_err(|_| ())?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(*DECODE_MAX);
    reader.limits(limits);
    let gif = reader.format() == Some(image::ImageFormat::Gif);
    let mut dec = reader.into_decoder().map_err(|_| ())?;
    // R493: the pixels are counted against one budget shared by every decode before any is allocated.
    let (w, h) = image::ImageDecoder::dimensions(&dec);
    let need = (w as u64 * h as u64 * image::ImageDecoder::color_type(&dec).bytes_per_pixel() as u64).max(1);
    if need > *DECODE_MAX {
        return Err(());
    }
    let _budget = DECODE_BUDGET.take(need, Duration::from_secs(20)).ok_or(())?;
    let icc = dec.icc_profile().ok().flatten();
    let orient = dec.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(dec).map_err(|_| ())?;
    if let Some(d) = dim {
        if img.width() > d || img.height() > d {
            // Shrink first, then turn: turning a full-size picture would hold a second copy of it.
            img = img.resize(d, d, image::imageops::FilterType::Triangle);
        }
    }
    img.apply_orientation(orient);
    // Looked at in place: to_rgba8() made a full copy of the picture just to read its alpha channel.
    let opaque = |img: &DynamicImage| match img {
        DynamicImage::ImageRgba8(b) => b.pixels().all(|p| p[3] == 255),
        DynamicImage::ImageLumaA8(b) => b.pixels().all(|p| p[1] == 255),
        other => !other.color().has_alpha() || other.to_rgba8().pixels().all(|p| p[3] == 255),
    };
    if gif && opaque(&img) {
        // A GIF always decodes with an alpha channel; it has transparency only when it says so (Pillow's "P" mode).
        img = DynamicImage::ImageRgb8(img.to_rgb8());
    }
    Ok((img, icc))
}

/// JPEG (quality `q`), or PNG when there is transparency and `alpha_png`; the colour profile is kept.
pub fn encode(img: &DynamicImage, icc: Option<Vec<u8>>, out: &Path, q: u8, alpha_png: bool) -> Result<&'static str, ()> {
    let mut f = std::io::BufWriter::new(std::fs::File::create(out).map_err(|_| ())?);
    if alpha_png && img.color().has_alpha() {
        let rgba = img.to_rgba8();
        let mut enc = image::codecs::png::PngEncoder::new(&mut f);
        if let Some(p) = icc {
            let _ = enc.set_icc_profile(p);
        }
        enc.write_image(&rgba, rgba.width(), rgba.height(), image::ExtendedColorType::Rgba8).map_err(|_| ())?;
        finish(f)?;
        return Ok("png");
    }
    let rgb = img.to_rgb8();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut f, q);
    if let Some(p) = icc {
        let _ = enc.set_icc_profile(p);
    }
    enc.write_image(&rgb, rgb.width(), rgb.height(), image::ExtendedColorType::Rgb8).map_err(|_| ())?;
    finish(f)?;
    Ok("jpg")
}

/// The buffered tail written out and checked: dropping the BufWriter flushed it but threw the error away, so on a
/// full disk a cut-off thumbnail was renamed into the cache and served from then on.
fn finish(f: std::io::BufWriter<std::fs::File>) -> Result<(), ()> {
    f.into_inner().map_err(|_| ())?.sync_data().map_err(|_| ())
}

/// Room in the shared decode budget for `need` bytes of pixels, or None when one picture may not take that much or
/// no room came free in time. For decodes outside decode() (the pixel digest of a photo edit).
pub fn reserve_pixels(need: u64) -> Option<Taken<'static>> {
    if need > *DECODE_MAX {
        return None;
    }
    DECODE_BUDGET.take(need.max(1), Duration::from_secs(20))
}

fn cached(dir: &Path, key: &str) -> Option<PathBuf> {
    ["jpg", "png"].iter().map(|e| dir.join(format!("{key}.{e}"))).find(|f| f.exists())
}

fn render(app: &App, src: &Path, dim: u32, dir: &Path, key: &str) -> ApiResult<PathBuf> {
    let file = std::fs::File::open(src)?;
    let (img, icc) = decode(BufReader::new(file), Some(dim)).map_err(|_| unsupported("could not render a thumbnail"))?;
    render_img(app, img, icc, dir, key)
}

fn render_img(_app: &App, img: DynamicImage, icc: Option<Vec<u8>>, dir: &Path, key: &str) -> ApiResult<PathBuf> {
    let tmp = dir.join(format!(".{key}.{}.tmp", media::hex(32)));
    let r = encode(&img, icc, &tmp, 82, true);
    let out = r.map(|ext| dir.join(format!("{key}.{ext}"))).map_err(|_| unsupported("could not render a thumbnail"));
    let out = out.and_then(|o| Ok(std::fs::rename(&tmp, &o).map(|_| o)?));
    let _ = std::fs::remove_file(&tmp);
    out
}

pub async fn thumb(State(app): State<Arc<App>>, Query(q): Query<HashMap<String, String>>, headers: HeaderMap) -> ApiResult<Response> {
    let opened = blocking(move || {
        app.with_guard(|g| {
            let resolved = g.resolve(q.get("path").map(String::as_str).or(Some("")), Perm::Read, false)?.path;
            let name = resolved.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let kind = media_kind(&name);
            let ext = lower_suffix(&resolved);
            if !resolved.is_file() || !matches!(kind, Some("image" | "video")) || ext == ".svg" {
                return Err(unsupported("no thumbnail for this file"));
            }
            g.block_if_secret(&resolved, "thumbnail")?; // up to 2048 px of an image /api/raw refuses
            let dim = match q.get("dim").map(|s| s.trim()) {
                None => 128,
                Some(s) => s.strip_prefix('+').unwrap_or(s).parse::<i64>().map_err(|_| ApiError::bad("invalid dim"))?,
            }
            .clamp(16, THUMB_MAX_DIM) as u32;
            let fd = open_checked(g.folders, &resolved, Want::File)?;
            let v = Version::of(&resolved, &fd)?;
            let key = v.key(&dim.to_string());
            let dir = app.settings.state_dir.join("thumbs");
            let out = match cached(&dir, &key) {
                Some(c) => {
                    touch(&c);
                    c
                }
                None => {
                    std::fs::create_dir_all(&dir)?;
                    let source = if kind == Some("video") { Some(poster(&app, &v, &fd)?) } else { None };
                    // A request that would queue long is sent away to ask again, so new thumbnails cannot take every
                    // worker from the rest of the app.
                    let gate = if dim >= VIEW_PREVIEW_DIM { &*VIEW_GATE } else { &*THUMB_GATE };
                    let _permit = gate.acquire(*THUMB_WAIT).ok_or_else(|| busy("busy making other thumbnails, try again in a moment", "1"))?;
                    match cached(&dir, &key) {
                        Some(c) => c,
                        None => match source {
                            Some(p) => render(&app, &p, dim, &dir, &key)?,
                            None if HEIF_EXT.contains(&ext.as_str()) => {
                                let tmp = dir.join(format!(".{key}.{}.heif.png", media::hex(32)));
                                let r = heif_to_png(&fd, &tmp).and_then(|_| render(&app, &tmp, dim, &dir, &key));
                                let _ = std::fs::remove_file(&tmp);
                                r?
                            }
                            None => {
                                let mut f = std::fs::File::from(fd.try_clone()?);
                                f.rewind()?;
                                let (img, icc) = decode(BufReader::new(f), Some(dim)).map_err(|_| unsupported("could not render a thumbnail"))?;
                                render_img(&app, img, icc, &dir, &key)?
                            }
                        },
                    }
                }
            };
            let mime = if out.extension().is_some_and(|e| e == "png") { "image/png" } else { "image/jpeg" };
            let f = std::fs::File::open(&out)?;
            Opened::new(f.into(), out, mime.into())
        })
    })
    .await?;
    send_file(opened, &headers, false, 86400, false).await
}

fn poster(app: &App, v: &Version, fd: &std::os::fd::OwnedFd) -> ApiResult<PathBuf> {
    if media::fail_get(app, "poster", v, *media::VIDEO_FAIL_SECONDS).is_some() {
        return Err(unsupported("could not read a frame from this video"));
    }
    let _permit = POSTER_GATE.acquire(*THUMB_WAIT).ok_or_else(|| busy("busy making other video thumbnails, try again in a moment", "1"))?;
    video_poster(app, v, fd).inspect_err(|e| {
        if e.status == StatusCode::UNSUPPORTED_MEDIA_TYPE {
            media::fail_set(app, "poster", v, "no frame");
        }
    })
}
