use crate::capture;
use crate::config::{self, Paths};
use crate::db::Database;
use crate::hooks;
use crate::sync;
use crate::util::atomic_write;
use anyhow::{Context, Result, bail};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::Duration;

struct PidGuard(PathBuf);
impl Drop for PidGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub fn start_foreground(once: bool) -> Result<()> {
    let paths = Paths::discover()?;
    paths.ensure()?;
    let pid_path = paths.data.join("daemon.pid");
    if daemon_pid(&pid_path).is_some() {
        bail!("One Memory daemon is already running");
    }
    atomic_write(&pid_path, std::process::id().to_string().as_bytes())?;
    let _guard = PidGuard(pid_path);
    let db = Database::open(&paths.database())?;
    let device = config::ensure_device(&paths)?;
    let mut cycle = 0u64;
    loop {
        let app = config::load_app(&paths)?;
        let stats = capture::process_spool(&paths, &db, &app, &device)?;
        if cycle.is_multiple_of(30) {
            for project in db.projects()? {
                if project.root.is_empty() {
                    // A synced project record is metadata only until this
                    // device initializes the project locally.
                    continue;
                }
                let root = PathBuf::from(&project.root);
                if root.join(".one-memory/project.toml").exists() {
                    let _ = capture::scan_project(&paths, &db, &app, &device, &root);
                }
                if app.sync_root.is_some() {
                    let _ = sync::pull(&paths, &db, &app, &project.id);
                    let _ = sync::push(&paths, &app, &project.id);
                }
            }
        }
        db.meta_set("daemon:last-cycle", &crate::util::now())?;
        db.meta_set("daemon:last-events-added", &stats.events_added.to_string())?;
        if once {
            break;
        }
        cycle += 1;
        thread::sleep(Duration::from_secs(2));
    }
    Ok(())
}

pub fn install(dry_run: bool) -> Result<PathBuf> {
    let path = hooks::install_launch_agent(dry_run)?;
    if !dry_run {
        let domain = format!("gui/{}", uid()?);
        let _ = Command::new("launchctl")
            .args([
                "bootout",
                &domain,
                path.to_str().context("non-UTF-8 plist path")?,
            ])
            .status();
        let status = Command::new("launchctl")
            .args([
                "bootstrap",
                &domain,
                path.to_str().context("non-UTF-8 plist path")?,
            ])
            .status()?;
        if !status.success() {
            bail!("launchctl bootstrap failed");
        }
    }
    Ok(path)
}

pub fn stop() -> Result<()> {
    let path = hooks::launch_agent_path()?;
    let domain = format!("gui/{}", uid()?);
    let status = Command::new("launchctl")
        .args([
            "bootout",
            &domain,
            path.to_str().context("non-UTF-8 plist path")?,
        ])
        .status()?;
    if !status.success() {
        bail!("launchctl bootout failed");
    }
    Ok(())
}

pub fn status() -> Result<String> {
    let paths = Paths::discover()?;
    let pid = daemon_pid(&paths.data.join("daemon.pid"));
    let db = Database::open(&paths.database())?;
    let last = db
        .meta_get("daemon:last-cycle")?
        .unwrap_or_else(|| "never".into());
    Ok(format!(
        "daemon: {}\nlast cycle: {last}",
        pid.map(|id| format!("running (pid {id})"))
            .unwrap_or_else(|| "stopped".into())
    ))
}

fn daemon_pid(path: &std::path::Path) -> Option<u32> {
    let pid = fs::read_to_string(path).ok()?.trim().parse::<u32>().ok()?;
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .status()
        .ok()
        .filter(|s| s.success())
        .map(|_| pid)
}

fn uid() -> Result<String> {
    let output = Command::new("id").arg("-u").output()?;
    if !output.status.success() {
        bail!("id -u failed");
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_string())
}
