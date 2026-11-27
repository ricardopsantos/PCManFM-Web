//! Viewing what no mainstream browser decodes itself (`/api/raw` without `download=1`): a HEIC picture is shown as
//! a JPEG copy, and a video in a codec or container browsers cannot be trusted with is converted to H.264 MP4 in the
//! background while the page asks again. Download always returns the original bytes.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::BufReader;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use axum::http::StatusCode;

use crate::api::media::{self, derived, fail_get_raw, fail_set_raw, fd_arg, os, py_repr, run_capture, run_tool, Version, VIDEO_FAIL_SECONDS};
use crate::api::state::FileLock;
use crate::api::thumb::{decode, encode, heif_to_png};
use crate::app::App;
use crate::error::{ApiError, ApiResult};

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

static MAX_TRANSCODE_BYTES: LazyLock<u64> = LazyLock::new(|| env_u64("PCMANFM_MAX_TRANSCODE_MB", 500) * 1024 * 1024);
static VIDEO_TIMEOUT: LazyLock<u64> = LazyLock::new(|| env_u64("PCMANFM_VIDEO_TIMEOUT", 300));
const CONTAINERS_TO_CONVERT: &[&str] = &[".avi", ".mpg", ".mpeg", ".wmv", ".flv", ".3gp"];
const BROWSER_VIDEO_CODECS: &[&str] = &["h264", "vp8", "vp9", "av1", "theora"];

fn unsupported(m: &str) -> ApiError {
    ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, m)
}

/// The HEIC picture, upright, as a quality-90 JPEG with its colour profile: state/heic-preview.
pub fn heic_as_jpeg(app: &App, v: &Version, fd: &OwnedFd) -> ApiResult<PathBuf> {
    derived(app, v, "heic-preview", "jpg", |tmp| {
        let png = tmp.with_extension("dec.png");
        let r = (|| {
            heif_to_png(fd, &png)?;
            let f = std::fs::File::open(&png)?;
            let (img, icc) = decode(BufReader::new(f), None).map_err(|_| unsupported("could not convert this HEIC image for preview"))?;
            encode(&img, icc, tmp, 90, false).map_err(|_| unsupported("could not convert this HEIC image for preview"))?;
            Ok(())
        })();
        let _ = std::fs::remove_file(&png);
        r
    })
}

static PROBED: LazyLock<Mutex<HashMap<(String, i128), bool>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// True when a browser's own decoder cannot be trusted with this file: HEVC, 10-bit H.264, or a container browsers
/// do not open. ffprobe reads only the header; the verdict is remembered per (path, mtime).
pub fn needs_transcode(v: &Version, ext: &str, fd: &OwnedFd) -> bool {
    if !media::on_path("ffprobe") {
        return false;
    }
    let key = (v.path.clone(), v.mtime_ns);
    if let Some(n) = PROBED.lock().unwrap().get(&key) {
        return *n;
    }
    let mut needs = CONTAINERS_TO_CONVERT.contains(&ext);
    // A probe that did not answer (timed out on a busy Pi) is not a verdict: remembered, the video stayed
    // unconverted until its file changed.
    let mut probed = true;
    if !needs {
        let args: Vec<OsString> = ["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=codec_name,pix_fmt", "-of", "json"]
            .iter()
            .map(|s| os(s))
            .chain([fd_arg(fd)])
            .collect();
        probed = false;
        if let Some(out) = run_capture("ffprobe", &args, &[fd], 15.0) {
            probed = true;
            let j: serde_json::Value = serde_json::from_slice(if out.is_empty() { b"{}" } else { &out }).unwrap_or_default();
            let s = j.get("streams").and_then(|s| s.get(0)).cloned().unwrap_or_default();
            let codec = s.get("codec_name").and_then(|c| c.as_str()).unwrap_or("");
            let pix = s.get("pix_fmt").and_then(|c| c.as_str()).unwrap_or("");
            needs = !codec.is_empty() && (!BROWSER_VIDEO_CODECS.contains(&codec) || (codec == "h264" && high_bit_depth(pix)));
        }
    }
    if !probed {
        return needs;
    }
    let mut m = PROBED.lock().unwrap();
    if m.len() > 2000 {
        m.clear();
    }
    m.insert(key, needs);
    needs
}

/// A 10- or 12-bit pixel format (yuv420p10le, gray12be). Matching "10" anywhere also took 8-bit yuv410p for one.
pub(crate) fn high_bit_depth(pix: &str) -> bool {
    pix.contains("p10") || pix.contains("p12") || pix.starts_with("gray10") || pix.starts_with("gray12")
}

pub enum VideoState {
    Ready(PathBuf),
    Converting,
}

static JOBS: LazyLock<Mutex<HashMap<String, std::thread::JoinHandle<()>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn too_large(v: &Version) -> ApiResult<()> {
    if v.size > *MAX_TRANSCODE_BYTES {
        return Err(ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "this video is too large to convert for preview; use Download"));
    }
    Ok(())
}

/// Ready, or converting (the conversion starts in the background the first time); a remembered failure is an error.
pub fn video_state(app: &std::sync::Arc<App>, v: &Version, fd: &OwnedFd) -> ApiResult<VideoState> {
    too_large(v)?;
    let key = v.key("video-preview");
    let out = app.settings.state_dir.join("video-preview").join(format!("{key}.mp4"));
    if out.exists() {
        media::touch(&out);
        return Ok(VideoState::Ready(out));
    }
    // Disk work first, outside the jobs lock: under it every video request in the app waited on each one's reads.
    if let Some(why) = fail_get_raw(app, "video", &py_repr(&key), *VIDEO_FAIL_SECONDS) {
        return Err(unsupported(&why));
    }
    // The other edition may already be converting this video: it holds the lock, a thread here would only wait.
    let elsewhere = FileLock::busy(app, &format!("video-preview-{key}"));
    let mut jobs = JOBS.lock().unwrap();
    let running = jobs.get(&key).is_some_and(|j| !j.is_finished());
    if !running && !elsewhere {
        let (a, v2, fd2, k) = (app.clone(), v.clone(), fd.try_clone()?, key.clone());
        let job = std::thread::Builder::new()
            .name("video-convert".into())
            .spawn(move || {
                if let Err(e) = video_as_mp4(&a, &v2, &fd2, 1800.0) {
                    fail_set_raw(&a, "video", &py_repr(&k), &e.message);
                }
                JOBS.lock().unwrap().remove(&k);
            })
            .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        jobs.insert(key, job);
    }
    Ok(VideoState::Converting)
}

/// A preview, not an archive copy: 8-bit H.264 at most 1280 px wide is what every browser plays and what a Pi can
/// encode in reasonable time. state/video-preview.
pub fn video_as_mp4(app: &App, v: &Version, fd: &OwnedFd, wait: f64) -> ApiResult<PathBuf> {
    too_large(v)?;
    derived(app, v, "video-preview", "mp4", |tmp: &Path| {
        let args: Vec<OsString> = ["-nostdin", "-loglevel", "error", "-y", "-i"]
            .iter()
            .map(|s| os(s))
            .chain([fd_arg(fd)])
            .chain(
                [
                    "-map", "0:v:0", "-map", "0:a:0?", "-vf", "scale='min(1280,iw)':-2", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-profile:v", "high", "-crf", "24", "-preset",
                    "veryfast", "-c:a", "aac", "-movflags", "+faststart", "-f", "mp4",
                ]
                .iter()
                .map(|s| os(s)),
            )
            .chain([tmp.as_os_str().to_os_string()])
            .collect();
        let ok = run_tool("ffmpeg", &args, &[fd], *VIDEO_TIMEOUT as f64, "video preview", true, wait)?;
        if !ok || !std::fs::metadata(tmp).is_ok_and(|m| m.len() > 0) {
            return Err(unsupported("could not convert this video for preview; use Download to open it locally"));
        }
        Ok(())
    })
}
