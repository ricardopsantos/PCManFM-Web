//! PCManFM-Web 2.0: the Rust edition of the PCManFM-Web backend. Same page, same API, same folders.json.

mod api;
mod app;
mod config;
mod conn;
mod error;
mod fsops;
mod mime_table;
mod security;
mod sweep;
#[cfg(test)]
mod review_tests;
#[cfg(test)]
mod bugfix_tests;
#[cfg(test)]
mod bugfix2_tests;
#[cfg(test)]
mod bugfix3_tests;
#[cfg(test)]
mod bugfix4_tests;

use std::net::SocketAddr;

fn main() {
    if std::env::args().nth(1).as_deref() == Some("hash-password") {
        std::process::exit(security::auth::hash_password_cli());
    }
    let settings = config::Settings::from_env();
    // Every filesystem call runs on the blocking pool. Bounded like the Python edition's gunicorn (2 workers x 16
    // threads): a folder of slow network mounts queues requests instead of starting a thread for each of them.
    let workers = settings.workers;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .max_blocking_threads(workers)
        .build()
        .expect("tokio runtime");
    runtime.block_on(serve(settings));
}

async fn serve(settings: config::Settings) {
    let addr = format!("{}:{}", settings.host, settings.port);
    let workers = settings.workers;
    let app = app::App::new(settings);
    // R499: clean up after a move across disks that a crash or power cut interrupted
    let notes = fsops::journal::init(app.settings.state_dir.join("move-journal"));
    let swept = fsops::journal::recover(&notes);
    if swept > 0 {
        eprintln!("removed {swept} partial copies of interrupted moves");
    }
    sweep::start(app.clone());
    let listener = tokio::net::TcpListener::bind(&addr).await.unwrap_or_else(|e| panic!("cannot listen on {addr}: {e}"));
    eprintln!("PCManFM-Web {} (Rust edition) on http://{addr}, {workers} filesystem workers", config::VERSION);
    // No login of its own: anything but loopback must sit behind an authenticating reverse proxy.
    if listener.local_addr().is_ok_and(|a| !a.ip().to_canonical().is_loopback()) {
        eprintln!("WARNING: listening on {addr}, not loopback. PCManFM-Web has no login: put an authenticating reverse proxy in front of it, or set PCMANFM_HOST=127.0.0.1");
    }
    let env = |n: &str, d: u64| std::env::var(n).ok().map(|v| v.trim().parse::<u64>().unwrap_or_else(|_| panic!("{n} must be a number"))).unwrap_or(d);
    let listener = conn::Limited::new(listener, env("PCMANFM_MAX_CONNECTIONS", 512) as usize, std::time::Duration::from_secs(env("PCMANFM_IDLE_SECONDS", 330)));
    use axum::serve::ListenerExt;
    let router = app::router(app).into_make_service_with_connect_info::<SocketAddr>();
    axum::serve(listener.tap_io(|_| {}), router)
        .with_graceful_shutdown(async {
            let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM");
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {},
                _ = term.recv() => {},
            }
        })
        .await
        .expect("server");
}
