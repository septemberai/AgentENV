//! What a previous server run left behind when it stopped without cleaning up.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use nix::sys::signal::{kill, Signal};
use nix::unistd::Pid;
use tokio::time::Instant;
use tracing::{info, warn};

use super::config::FIRECRACKER_WORK_DIR_PREFIX;
use crate::cfg::AppConfig;

const EXIT_TIMEOUT: Duration = Duration::from_secs(10);

/// Kills the Firecracker processes of a previous server run and returns that
/// run's sandbox work directories, which hold the drives' last writes.
///
/// Firecracker outlives a crashed server, but nothing can take such a VM back:
/// its disks went away with the ublk daemon. Call this before this run creates
/// its first work directory.
pub async fn stop_leftover_sandboxes(config: &AppConfig) -> Result<Vec<PathBuf>> {
    let Some(parent) = config.firecracker.work_dir.as_deref() else {
        return Ok(Vec::new());
    };
    stop_leftovers_in(parent).await
}

async fn stop_leftovers_in(parent: &Path) -> Result<Vec<PathBuf>> {
    let work_dirs = leftover_work_dirs(parent)
        .with_context(|| format!("list sandbox work directories in {}", parent.display()))?;
    if work_dirs.is_empty() {
        return Ok(work_dirs);
    }
    let processes = firecracker_processes_in(&work_dirs)?;
    info!(
        work_dirs = work_dirs.len(),
        processes = processes.len(),
        "the previous run did not shut down cleanly; stopping its sandboxes"
    );
    for pid in &processes {
        if let Err(error) = kill(*pid, Signal::SIGKILL) {
            warn!(%pid, %error, "failed to kill a leftover firecracker process");
        }
    }
    let deadline = Instant::now() + EXIT_TIMEOUT;
    while !firecracker_processes_in(&work_dirs)?.is_empty() {
        if Instant::now() >= deadline {
            warn!("leftover firecracker processes are still exiting; continuing startup");
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(work_dirs)
}

fn leftover_work_dirs(parent: &Path) -> std::io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut work_dirs = Vec::new();
    for entry in entries {
        let entry = entry?;
        let is_work_dir = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(FIRECRACKER_WORK_DIR_PREFIX));
        if is_work_dir && entry.file_type()?.is_dir() {
            work_dirs.push(fs::canonicalize(entry.path())?);
        }
    }
    Ok(work_dirs)
}

/// Firecracker runs inside its sandbox's work directory and is started with
/// `--api-sock`; both must hold before a process is treated as a leftover.
fn firecracker_processes_in(work_dirs: &[PathBuf]) -> Result<Vec<Pid>> {
    let mut processes = Vec::new();
    for entry in fs::read_dir("/proc").context("list processes")? {
        let Ok(entry) = entry else { continue };
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<i32>().ok())
        else {
            continue;
        };
        // A process that exits or belongs to someone else is not readable.
        let (Ok(cwd), Ok(cmdline)) = (
            fs::read_link(entry.path().join("cwd")),
            fs::read(entry.path().join("cmdline")),
        ) else {
            continue;
        };
        let has_api_socket = cmdline
            .split(|byte| *byte == 0)
            .any(|arg| arg == b"--api-sock");
        if has_api_socket && work_dirs.iter().any(|dir| cwd.starts_with(dir)) {
            processes.push(Pid::from_raw(pid));
        }
    }
    Ok(processes)
}

#[cfg(test)]
mod tests {
    use std::process::{Child, Command};

    use super::*;

    fn long_running(cwd: &Path, args: &[&str]) -> Child {
        Command::new("sh")
            .args(["-c", "sleep 60; :"])
            .args(args)
            .current_dir(cwd)
            .spawn()
            .unwrap()
    }

    #[tokio::test]
    async fn only_firecracker_processes_of_leftover_work_dirs_are_killed() {
        let parent = tempfile::tempdir().unwrap();
        let work_dir = parent.path().join("agentenv-fc-old");
        let unrelated_dir = parent.path().join("managed-snapshots");
        fs::create_dir(&work_dir).unwrap();
        fs::create_dir(&unrelated_dir).unwrap();
        let mut firecracker = long_running(&work_dir, &["--api-sock"]);
        let mut same_dir = long_running(&work_dir, &["--other"]);
        let mut other_dir = long_running(&unrelated_dir, &["--api-sock"]);

        let work_dirs = stop_leftovers_in(parent.path()).await.unwrap();

        assert_eq!(work_dirs, vec![fs::canonicalize(&work_dir).unwrap()]);
        assert!(!firecracker.wait().unwrap().success());
        assert!(same_dir.try_wait().unwrap().is_none());
        assert!(other_dir.try_wait().unwrap().is_none());
        same_dir.kill().unwrap();
        other_dir.kill().unwrap();
        same_dir.wait().unwrap();
        other_dir.wait().unwrap();
    }

    #[tokio::test]
    async fn a_first_start_has_no_leftovers() {
        let parent = tempfile::tempdir().unwrap();
        let missing = parent.path().join("missing");
        assert!(stop_leftovers_in(&missing).await.unwrap().is_empty());
    }
}
