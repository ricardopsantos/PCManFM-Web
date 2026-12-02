//! R497: what a converter (soffice, ffmpeg, ffprobe, pdftotext, ...) may use: no network where the machine allows an
//! unprivileged network namespace, and a ceiling on memory and CPU time. The timeout and group kill stay in media.rs.

use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use rustix::process::{getrlimit, setrlimit, Resource, Rlimit};

/// Default address space per converter process, megabytes: this much plus `PER_CORE_MB` for each core, because a
/// transcoder reserves more with every thread (a 4K H.264 encode on 8 cores peaks near 4.9 GB).
/// `PCMANFM_TOOL_MEMORY_MB` sets it outright (0 = no limit).
pub const BASE_MB: u64 = 8192;
pub const PER_CORE_MB: u64 = 512;

fn cores() -> u64 {
    std::thread::available_parallelism().map_or(1, |n| n.get() as u64)
}

pub fn default_memory_mb() -> u64 {
    BASE_MB + PER_CORE_MB * cores()
}

const NO_NET: &[&str] = &["--user", "--map-current-user", "--net", "--"];

/// Whether `unshare` can give a child its own empty network here: a trial run, once. Containers and some
/// distributions forbid unprivileged user namespaces; converters then keep the network and the log says so.
pub fn network_isolation() -> bool {
    static WORKS: OnceLock<bool> = OnceLock::new();
    *WORKS.get_or_init(|| {
        if std::env::var("PCMANFM_TOOL_NETWORK").is_ok_and(|v| v.trim() == "1") {
            return false;
        }
        let ok = Command::new("unshare").args(NO_NET).arg("true").stdin(Stdio::null()).stdout(Stdio::null())
            .stderr(Stdio::null()).status().is_ok_and(|s| s.success());
        if !ok {
            eprintln!("preview converters keep network access: this machine cannot create an unprivileged network namespace (unshare)");
        }
        ok
    })
}

fn memory_bytes() -> u64 {
    std::env::var("PCMANFM_TOOL_MEMORY_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or_else(default_memory_mb)
        .saturating_mul(1024 * 1024)
}

/// Lower only: never above what this process itself is allowed.
fn cap(resource: Resource, wanted: u64) -> std::io::Result<()> {
    let hard = getrlimit(resource).maximum;
    let value = hard.map_or(wanted, |h| h.min(wanted));
    Ok(setrlimit(resource, Rlimit { current: Some(value), maximum: Some(value) })?)
}

/// The Command for one converter run. `timeout` (wall seconds) sets the CPU ceiling: all cores busy that long.
pub fn command(prog: &str, args: &[OsString], timeout: f64) -> Command {
    let mut cmd = if network_isolation() {
        let mut c = Command::new("unshare");
        c.args(NO_NET).arg(prog);
        c
    } else {
        Command::new(prog)
    };
    cmd.args(args);
    let memory = memory_bytes();
    let cpu = (timeout.ceil() as u64).max(1).saturating_mul(cores()).saturating_add(5);
    // SAFETY: only getrlimit and setrlimit (async-signal-safe) between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            if memory > 0 {
                cap(Resource::As, memory)?;
            }
            cap(Resource::Cpu, cpu)
        });
    }
    cmd
}

#[cfg(test)]
mod tests {
    use crate::api::media::{os, run_capture};

    fn sh(script: &str) -> String {
        String::from_utf8(run_capture("sh", &[os("-c"), os(script)], &[], 20.0).expect("sh ran")).unwrap()
    }

    #[test]
    fn r497_a_converter_runs_with_memory_and_cpu_ceilings() {
        let out = sh("ulimit -v; ulimit -t");
        let mut lines = out.lines();
        let kb: u64 = lines.next().unwrap().parse().expect("a memory ceiling");
        assert!(kb <= super::default_memory_mb() * 1024);
        lines.next().unwrap().parse::<u64>().expect("a CPU ceiling");
    }

    #[test]
    fn r497_a_converter_has_no_network_where_the_machine_allows_it() {
        if !super::network_isolation() {
            return;
        }
        // A new network namespace holds a loopback device only (two header lines, then "lo:").
        let devices: Vec<String> = sh("cat /proc/self/net/dev").lines().skip(2).map(|l| l.trim().split(':').next().unwrap().to_string()).collect();
        assert_eq!(devices, ["lo"]);
    }
}
