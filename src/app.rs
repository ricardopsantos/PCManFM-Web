//! Shared state and the router.

use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use axum::Router;

use crate::config::{FolderSource, Settings};
use crate::error::ApiError;
use crate::security::names::Redact;
use crate::security::paths::Guard;

pub struct App {
    pub settings: Settings,
    pub folders: FolderSource,
    pub redact: Redact,
    pub log_lock: Mutex<()>,
    /// Long jobs (copies, archives, conversions) at once; the rest wait a moment, then get a 503.
    pub heavy: Arc<tokio::sync::Semaphore>,
    /// The state folder and the refusal log's folder, by device and inode (R489).
    pub own: Vec<(u64, u64)>,
}

impl App {
    pub fn new(settings: Settings) -> Arc<App> {
        let _ = std::fs::create_dir_all(&settings.state_dir);
        let log_dir = settings.deny_log.parent().map(std::path::Path::to_path_buf).unwrap_or_default();
        let _ = std::fs::create_dir_all(&log_dir);
        let folders = FolderSource::new(settings.config_path.clone());
        // A folder that holds an allowlist entry (a state folder set to the home folder) is not hidden: that would
        // take the entry away.
        let roots = folders.get();
        let candidates: Vec<std::path::PathBuf> = [settings.state_dir.clone(), log_dir]
            .into_iter()
            .filter_map(|d| crate::security::paths::realpath(&d).ok())
            .filter(|d| !roots.entries.iter().any(|e| e.path.starts_with(d)))
            .collect();
        let own = crate::security::paths::dir_ids(&candidates.iter().map(|p| p.as_path()).collect::<Vec<_>>());
        Arc::new(App {
            own,
            folders,
            redact: Redact::new(settings.redact_path()),
            heavy: Arc::new(tokio::sync::Semaphore::new(settings.heavy_jobs)),
            settings,
            log_lock: Mutex::new(()),
        })
    }

    /// Run `f` with the allowlist as it is now. Filesystem work is blocking, so callers run this on the blocking pool.
    pub fn with_guard<T>(&self, f: impl FnOnce(&Guard) -> T) -> T {
        let folders = self.folders.get();
        let guard = Guard { folders: &folders, deny: &self.settings.deny, redact_on: self.redact.on(), own: &self.own };
        f(&guard)
    }
}

/// heavy(), for work that outlives the handler (a streamed answer holds its place until the stream ends).
pub async fn heavy_owned(app: &App) -> Result<tokio::sync::OwnedSemaphorePermit, ApiError> {
    let wait = std::time::Duration::from_secs_f64(app.settings.heavy_wait_seconds.max(0.0));
    match tokio::time::timeout(wait, app.heavy.clone().acquire_owned()).await {
        Ok(Ok(permit)) => Ok(permit),
        _ => {
            let mut e = ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "busy with other long jobs, try again in a moment");
            e.headers.push((axum::http::header::RETRY_AFTER, "5".into()));
            Err(e)
        }
    }
}

/// The `@heavy` gate: a place among the long jobs, or 503 after a short wait.
pub async fn heavy(app: &App) -> Result<tokio::sync::SemaphorePermit<'_>, ApiError> {
    let wait = std::time::Duration::from_secs_f64(app.settings.heavy_wait_seconds.max(0.0));
    match tokio::time::timeout(wait, app.heavy.acquire()).await {
        Ok(Ok(permit)) => Ok(permit),
        _ => {
            let mut e = ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "busy with other long jobs, try again in a moment");
            e.headers.push((axum::http::header::RETRY_AFTER, "5".into()));
            Err(e)
        }
    }
}

/// Run blocking filesystem work off the async threads.
pub async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, ApiError> + Send + 'static) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(f)
        .await
        .unwrap_or_else(|_| Err(ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "the server could not do that; the reason is in its log")))
}

pub fn router(app: Arc<App>) -> Router {
    use crate::api::{archive, ext, files, find, nav, ops, pages, previews, reads, search, state, trash};
    let mut r = Router::new()
        .route("/", get(pages::index))
        .route("/health", get(pages::health))
        .route("/manifest.json", get(pages::manifest))
        .route("/icons/{name}", get(pages::icon))
        .route("/api/folders", get(pages::folders))
        .route("/api/list", get(files::list))
        .route("/api/raw", get(files::raw))
        .route("/api/disk", get(files::disk))
        .route("/api/read", get(reads::read))
        .route("/api/archive", get(archive::archive))
        .route("/api/checksum", get(reads::checksum))
        .route("/api/usage", get(reads::usage))
        .route("/api/disk-report", get(reads::disk_report))
        .route("/api/meta", get(reads::meta))
        .route("/api/search-names", get(search::search_names))
        .route("/api/search", get(search::search))
        .route("/api/find", get(find::find))
        .route("/api/duplicates", get(nav::duplicates))
        .route("/api/recent", get(nav::recent))
        .route("/api/by-date", get(nav::by_date))
        .route("/api/folder-types", get(nav::folder_types))
        .route("/api/sqlite-preview", get(previews::sqlite_preview))
        .route("/api/zip", get(crate::api::zipping::zip).post(crate::api::zipping::zip))
        .route("/api/zip-save", post(crate::api::zipping::zip_save))
        .route("/api/extract", post(crate::api::extract::extract))
        .route("/api/encrypt", post(crate::api::crypt::encrypt))
        .route("/api/decrypt", post(crate::api::crypt::decrypt))
        .route("/api/cleanup-junk", post(crate::api::junk::cleanup_junk))
        .route("/api/thumb", get(crate::api::thumb::thumb))
        .route("/api/highlight", get(crate::api::text::highlight))
        .route("/api/file-view", get(crate::api::fileview::file_view))
        .route("/api/odf-preview", get(crate::api::docs::odf_preview))
        .route("/api/anydoc-preview", get(crate::api::docs::anydoc_preview))
        .route("/api/file-view/delete", post(crate::api::fileview::delete))
        .route("/api/file-view/rotate", post(crate::api::fileview::rotate))
        .route("/api/md-preview", get(crate::api::text::md_preview))
        .route("/api/html-preview", get(crate::api::text::html_preview))
        .route("/api/capture-dates", get(crate::api::photos::capture_dates))
        .route("/api/set-capture-date", post(crate::api::photos::set_capture_date))
        .route("/api/rotate-image", post(crate::api::photos::rotate_image))
        .route("/api/rename-by-date", post(crate::api::photos::rename_by_date))
        .route("/api/rename-batches", get(crate::api::photos::batches))
        .route("/api/rename-undo", post(crate::api::photos::rename_undo))
        .route("/api/ext/tokens", get(ext::tokens).post(ext::tokens_post))
        .route("/api/ext/tokens/{tid}", delete(ext::token_revoke))
        .route("/api/ext/ping", get(ext::ping))
        .route("/api/ext/read", get(ext::read))
        .route("/api/ext/write", post(ext::write))
        .route("/api/thumb-cache", delete(previews::thumb_cache))
        .route("/api/odf-cache", delete(previews::odf_cache))
        .route("/api/anydoc-cache", delete(previews::anydoc_cache))
        .route("/api/heic-cache", delete(previews::heic_cache))
        .route("/api/video-cache", delete(previews::video_cache))
        .route("/api/redact", get(state::redact).put(state::redact_put))
        .route("/api/favorites", get(state::favorites).put(state::favorites_put))
        .route("/api/pinned-files", get(state::pinned).put(state::pinned_put))
        .route("/api/bookmarks-missing", get(state::bookmarks_missing))
        .route("/api/saved-searches", get(state::saved_searches).put(state::saved_searches_put))
        .route("/api/trash", get(trash::list).delete(trash::purge))
        .route("/api/trash/restore", post(trash::restore))
        .route("/api/exists", post(ops::exists))
        .route("/api/write", post(ops::write))
        .route("/api/mkdir", post(ops::mkdir))
        .route("/api/rename", post(ops::rename))
        .route("/api/move", post(ops::move_))
        .route("/api/copy", post(ops::copy))
        .route("/api/duplicate", post(ops::duplicate))
        // axum caps a Multipart body at 2 MB unless told otherwise; read_upload() enforces PCMANFM_MAX_UPLOAD_MB itself.
        .route("/api/upload", post(ops::upload).layer(axum::extract::DefaultBodyLimit::disable()))
        .route(
            "/api/upload-part",
            post(ops::upload_part).delete(ops::upload_part_drop).layer(axum::extract::DefaultBodyLimit::max(ops::MAX_PART)),
        )
        .route("/api/delete", delete(ops::delete));
    r = r.route("/api/version", get(pages::version));
    r.fallback(|| async { ApiError::not_found() })
        .method_not_allowed_fallback(|| async {
            ApiError::new(StatusCode::METHOD_NOT_ALLOWED, "The method is not allowed for the requested URL.")
        })
        .layer(axum::middleware::from_fn_with_state(app.clone(), crate::api::nav::drop_index_after_change))
        .layer(axum::middleware::from_fn_with_state(app.clone(), crate::security::auth::auth))
        .layer(axum::middleware::from_fn_with_state(app.clone(), crate::security::guards::guard))
        .with_state(app)
}
