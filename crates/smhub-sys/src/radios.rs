//! Radio firmware: the list from the firmware server, download, and flashing through the Python
//! helper that wraps the proven vendor flashers (decision D6, reference §6). The service that
//! holds the radio's port is stopped while flashing and started again afterwards, unless the
//! radio now runs another kind of firmware.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::Serialize;
use smhub_model::hardware::{Family, RadioMode, RadioSlot, Vendor};
use smhub_model::{Error, Result};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

use crate::Sys;

const OTA: &str = "https://updates.smlight.tech/services/api/slzb-06x-ota.php?type=ZB&format=slzb&device=";
pub const HELPER: &str = "/opt/smhub-services/flasher/radio-flash.py";
pub const HELPER_LIB: &str = "/opt/smhub-services/flasher/lib";

#[derive(Debug, Clone, Serialize)]
pub struct Firmware {
    pub version: String,
    pub notes: Option<String>,
    pub dev: bool,
    #[serde(skip)]
    pub link: String,
}

fn device_id(key: &str) -> Option<u32> {
    Some(match key {
        "SMHUB-MG21" => 65,
        "SMHUB-CCP1" => 66,
        "SMHUB-MG24" => 67,
        "SMHUB-MG26" => 68,
        "SMHUB-CCP7" => 69,
        "SMHUB-CCP10" => 70,
        "SMHUB-ZG23" => 71,
        _ => return None,
    })
}

/// Parse the firmware server's answer, keeping items of the requested type, newest first.
pub fn parse_firmware(text: &str, want_type: u8) -> Vec<Firmware> {
    let Ok(serde_json::Value::Array(items)) = serde_json::from_str::<serde_json::Value>(text) else { return Vec::new() };
    let mut out = Vec::new();
    for it in items {
        let ver = ["ver", "rev", "version"].iter().find_map(|k| it.get(*k).and_then(|v| v.as_str().map(str::to_owned).or_else(|| v.as_i64().map(|n| n.to_string()))));
        let Some(version) = ver else { continue };
        let t = it.get("type").and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())));
        if t.is_some_and(|t| t != i64::from(want_type)) {
            continue;
        }
        let prod = it.get("prod").and_then(serde_json::Value::as_bool).unwrap_or(true);
        let dev = it.get("dev").and_then(serde_json::Value::as_bool).unwrap_or(!prod);
        let link = ["link", "url"].iter().find_map(|k| it.get(*k).and_then(|v| v.as_str()).map(str::to_owned)).unwrap_or_default();
        let notes = it.get("notes").and_then(|v| v.as_str()).map(str::to_owned).filter(|n| !n.is_empty());
        out.push(Firmware { version, notes, dev, link });
    }
    out
}

/// Reset wiring name the helper understands, per model and slot (reference §6.4).
pub fn reset_target(family: Family, model: &str, hw_rev: Option<&str>, slot: &RadioSlot) -> &'static str {
    if slot.protocols.contains(&"zwave") {
        return "ADDON";
    }
    match family {
        Family::Smhub => "SMHUB",
        Family::Nano => "NANO",
        Family::Nanomr if model == "nanomr4" && hw_rev == Some("0.97") => "NANO",
        Family::Nanomr => "NANOMR",
    }
}

impl Sys {
    /// Firmware for a slot and mode from the server.
    pub async fn radio_firmware(&self, slot: &RadioSlot, mode: RadioMode) -> Result<Vec<Firmware>> {
        let id = device_id(slot.key).ok_or_else(|| Error::NotSupported(format!("no firmware for {}", slot.key)))?;
        let url = format!("{OTA}{id}");
        let text = self.fetch_text(&url, Duration::from_secs(15)).await?;
        Ok(parse_firmware(&text, mode.legacy_type()))
    }

    /// The OpenRC service whose process holds a device open (old `get_service_for_tty`).
    pub fn service_holding(&self, dev: &str) -> Option<String> {
        let mut holder = None;
        for e in std::fs::read_dir(self.p("/proc")).ok()?.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            let Ok(fds) = std::fs::read_dir(e.path().join("fd")) else { continue };
            if fds.flatten().any(|fd| std::fs::read_link(fd.path()).is_ok_and(|t| t == Path::new(dev))) {
                holder = Some(name);
                break;
            }
        }
        let mut pids = vec![holder?];
        for _ in 0..10 {
            let Some(last) = pids.last() else { break };
            let stat = std::fs::read_to_string(self.p(&format!("/proc/{last}/stat"))).unwrap_or_default();
            let ppid = stat.rsplit(')').next().and_then(|r| r.split_whitespace().nth(1)).unwrap_or("0").to_owned();
            if ppid == "0" || ppid == "1" {
                break;
            }
            pids.push(ppid);
        }
        if let Ok(rd) = std::fs::read_dir(self.p("/run/openrc/daemons")) {
            for svc in rd.flatten() {
                for f in std::fs::read_dir(svc.path()).into_iter().flatten().flatten() {
                    let text = std::fs::read_to_string(f.path()).unwrap_or_default();
                    for l in text.lines() {
                        if let Some(pf) = l.strip_prefix("pidfile=") {
                            if let Ok(pid) = std::fs::read_to_string(self.p(pf.trim())) {
                                if pids.iter().any(|p| p == pid.trim()) {
                                    return Some(svc.file_name().to_string_lossy().into_owned());
                                }
                            }
                        }
                    }
                }
            }
        }
        for f in std::fs::read_dir(self.p("/run")).ok()?.flatten() {
            let n = f.file_name().to_string_lossy().into_owned();
            if let Some(stem) = n.strip_suffix(".pid") {
                if std::fs::read_to_string(f.path()).is_ok_and(|p| pids.iter().any(|x| x == p.trim())) {
                    return Some(stem.to_owned());
                }
            }
        }
        None
    }

    /// Download firmware to a file.
    pub async fn radio_download(&self, fw: &Firmware, dest: &Path) -> Result<()> {
        if fw.link.is_empty() {
            return Err(Error::Unavailable("the firmware has no download address".into()));
        }
        if let Some(d) = dest.parent() {
            std::fs::create_dir_all(d)?;
        }
        self.fetch_file(&fw.link, dest, Duration::from_secs(300)).await
    }

    /// Whether the flash helper is installed.
    pub fn radio_helper_ready(&self) -> bool {
        self.p(HELPER).is_file()
    }

    /// Flash a firmware file with the helper, reporting `(percent, step)`. The helper is stopped
    /// (SIGTERM, then SIGKILL) when it runs longer than [`FLASH_LIMITS`] allow, when it writes
    /// nothing for too long, or when `stop` completes (the daemon is stopping), before this
    /// returns: nothing else may open the port while it still runs.
    pub async fn radio_flash<F, S>(&self, slot: &RadioSlot, file: &Path, ieee: Option<&str>, progress: F, stop: S) -> Result<()>
    where
        F: FnMut(Option<f64>, Option<String>),
        S: Future<Output = ()>,
    {
        if !self.radio_helper_ready() {
            return Err(Error::Unavailable("the radio flashing helper is not installed".into()));
        }
        let model = self.model();
        let target = reset_target(model.family, &model.model, self.eeprom().map(|e| e.hw_rev.as_str()), slot);
        let chip = match slot.vendor {
            Vendor::Ti => "ti",
            Vendor::Silabs if slot.protocols.contains(&"zwave") => "zwave",
            Vendor::Silabs => "silabs",
        };
        let mut c = self.command("python3");
        c.env("PYTHONPATH", self.p(HELPER_LIB))
            .arg(self.p(HELPER))
            .args(["--chip", chip, "--port", &slot.port, "--target", target, "--file"])
            .arg(file)
            .arg("--key")
            .arg(slot.key);
        if let Some(i) = ieee.filter(|i| !i.is_empty()) {
            c.args(["--ieee", i]);
        }
        run_helper(c, FLASH_LIMITS, progress, stop).await
    }

    /// The daemon's own folder on the user partition (not in RAM): downloaded firmware and the
    /// note of a service a flash stopped.
    fn radio_dir(&self) -> PathBuf {
        self.p("/mnt/user/.smhubd")
    }

    /// Where downloaded firmware goes.
    pub fn firmware_cache(&self, index: u8) -> PathBuf {
        self.radio_dir().join(format!("radio-{index}.fw"))
    }

    fn stopped_note(&self, index: u8) -> PathBuf {
        self.radio_dir().join(format!("radio-{index}.stopped"))
    }

    /// Note that a flash of radio `index` stopped `service`, so that a daemon that stops before
    /// starting it again does so at its next start.
    pub fn radio_service_stopped(&self, index: u8, service: &str) -> Result<()> {
        std::fs::create_dir_all(self.radio_dir())?;
        std::fs::write(self.stopped_note(index), format!("{service}\n"))?;
        Ok(())
    }

    /// The service a flash stopped runs again (or starting it was tried), or it stays stopped
    /// on purpose because the radio now runs another kind of firmware: forget the note, so the
    /// next start does not start it either.
    pub fn radio_service_settled(&self, index: u8) {
        let _ = std::fs::remove_file(self.stopped_note(index));
    }

    /// At start: what an interrupted flash left behind. Removes downloaded firmware and the
    /// notes, and answers the services the notes name.
    pub fn radio_leftovers(&self) -> Vec<String> {
        let mut services = Vec::new();
        let Ok(rd) = std::fs::read_dir(self.radio_dir()) else { return services };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.starts_with("radio-") {
                continue;
            }
            if name.ends_with(".stopped") {
                let text = std::fs::read_to_string(e.path()).unwrap_or_default();
                let svc = text.trim();
                if !svc.is_empty() && svc.len() <= 64 && !services.iter().any(|s| s == svc) {
                    services.push(svc.to_owned());
                }
            } else if !name.ends_with(".fw") {
                continue;
            }
            if let Err(err) = std::fs::remove_file(e.path()) {
                tracing::warn!("{name}: {err}");
            }
        }
        services
    }

    /// Start again the services an interrupted flash stopped, unless they run already.
    pub async fn radio_restart_services(&self, services: Vec<String>) {
        for svc in services {
            let state = self.services().await.get(svc.as_str()).copied();
            if matches!(state, Some(crate::services::State::Started | crate::services::State::Starting)) {
                tracing::info!("a radio flash was interrupted; {svc} runs already");
                continue;
            }
            tracing::info!("a radio flash was interrupted; starting {svc} again");
            if let Err(e) = self.service_action(&svc, "start").await {
                tracing::warn!("starting {svc} after an interrupted radio flash: {e}");
            }
        }
    }
}

/// Limits of one flash (`docs/architecture.md`, "Limits").
#[derive(Debug, Clone, Copy)]
pub struct FlashLimits {
    /// The whole flash.
    pub total: Duration,
    /// No line from the helper for this long fails the flash.
    pub quiet: Duration,
    /// After SIGTERM, the helper has this long before SIGKILL.
    pub grace: Duration,
}

pub const FLASH_LIMITS: FlashLimits =
    FlashLimits { total: Duration::from_secs(900), quiet: Duration::from_secs(120), grace: Duration::from_secs(3) };

/// What one line of the helper says: progress, a step of the API, an error.
#[derive(Debug, Default, PartialEq)]
struct HelperLine {
    progress: Option<f64>,
    step: Option<&'static str>,
    error: Option<String>,
}

fn helper_line(l: &str) -> HelperLine {
    let mut out = HelperLine::default();
    let Ok(v) = serde_json::from_str::<serde_json::Value>(l) else { return out };
    out.progress = v.get("progress").and_then(serde_json::Value::as_f64);
    if let Some(s) = v.get("step").and_then(|s| s.as_str()) {
        // the helper's stages, in the operation step names of the API
        out.step = match s {
            "entering_bootloader" => Some("preparing"),
            "flashing" => Some("flashing"),
            "writing_ieee" => Some("writing"),
            // the image is written; the radio starts its new firmware
            "done" => {
                out.progress = Some(100.0);
                Some("starting")
            }
            "ieee_failed" => {
                tracing::warn!("the radio was flashed, but its IEEE address could not be written back");
                None
            }
            _ => None,
        };
    }
    out.error = v.get("error").and_then(|s| s.as_str()).map(str::to_owned);
    out
}

/// Stop the helper: SIGTERM, then SIGKILL after the grace time.
async fn stop_helper(child: &mut Child, grace: Duration) {
    if let Some(pid) = child.id().and_then(|p| i32::try_from(p).ok()) {
        let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), nix::sys::signal::Signal::SIGTERM);
        if tokio::time::timeout(grace, child.wait()).await.is_ok() {
            return;
        }
    }
    let _ = child.kill().await;
}

/// Run the helper to its end, within the limits, reading its lines.
async fn run_helper<F, S>(mut c: Command, limits: FlashLimits, mut progress: F, stop: S) -> Result<()>
where
    F: FnMut(Option<f64>, Option<String>),
    S: Future<Output = ()>,
{
    c.stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let mut child = c.spawn().map_err(|e| Error::Unavailable(format!("cannot start the flash helper: {e}")))?;
    let stderr = child.stderr.take();
    let err_task = tokio::spawn(async move {
        let mut tail: Vec<String> = Vec::new();
        if let Some(e) = stderr {
            let mut lines = BufReader::new(e).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                tail.push(l);
                if tail.len() > 20 {
                    tail.remove(0);
                }
            }
        }
        tail.join("\n")
    });
    let deadline = tokio::time::Instant::now() + limits.total;
    let stopping = || Error::Unavailable("the hub's service is stopping; the flash was stopped".into());
    let too_long = || Error::Unavailable(format!("flashing took longer than {} minutes", limits.total.as_secs() / 60));
    tokio::pin!(stop);
    let mut error: Option<String> = None;
    let mut cut: Option<Error> = None;
    if let Some(o) = child.stdout.take() {
        let mut lines = BufReader::new(o).lines();
        loop {
            let line = tokio::select! {
                () = &mut stop => {
                    cut = Some(stopping());
                    break;
                }
                () = tokio::time::sleep_until(deadline) => {
                    cut = Some(too_long());
                    break;
                }
                r = tokio::time::timeout(limits.quiet, lines.next_line()) => match r {
                    Err(_) => {
                        cut = Some(Error::Unavailable(format!("the flash helper wrote nothing for {} s", limits.quiet.as_secs())));
                        break;
                    }
                    Ok(Ok(Some(l))) => l,
                    Ok(_) => break,
                },
            };
            let h = helper_line(&line);
            if h.progress.is_some() || h.step.is_some() {
                progress(h.progress, h.step.map(str::to_owned));
            }
            if h.error.is_some() {
                error = h.error;
            }
        }
    }
    let status = if cut.is_some() {
        None
    } else {
        tokio::select! {
            () = &mut stop => {
                cut = Some(stopping());
                None
            }
            () = tokio::time::sleep_until(deadline) => {
                cut = Some(too_long());
                None
            }
            s = child.wait() => Some(s),
        }
    };
    if let Some(e) = cut {
        tracing::warn!("radio flash: {}; stopping the helper", e.message());
        stop_helper(&mut child, limits.grace).await;
        err_task.abort();
        return Err(e);
    }
    let status = match status {
        Some(Ok(s)) => s,
        Some(Err(e)) => return Err(Error::internal(format!("flash helper: {e}"))),
        None => return Err(Error::internal("flash helper: no exit status")),
    };
    let tail = tokio::time::timeout(Duration::from_secs(2), err_task).await.ok().and_then(std::result::Result::ok).unwrap_or_default();
    match (status.success(), error) {
        (true, None) => Ok(()),
        (_, Some(e)) => Err(Error::internal(e)),
        (false, None) => Err(Error::internal(format!("the flash helper failed: {}", tail.lines().last().unwrap_or("no output")))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn firmware_list() {
        let t = r#"[{"ver":"20250101","type":0,"link":"https://x/a.bin","notes":"n"},{"ver":"2","type":1},{"rev":"7.4","type":"0","prod":false}]"#;
        let l = parse_firmware(t, 0);
        assert_eq!(l.len(), 2);
        assert_eq!(l[1].version, "7.4");
        assert!(l[1].dev);
    }

    #[test]
    fn helper_lines() {
        assert_eq!(helper_line(r#"{"step":"entering_bootloader"}"#).step, Some("preparing"));
        assert_eq!(helper_line(r#"{"step":"writing_ieee"}"#).step, Some("writing"));
        assert_eq!(helper_line(r#"{"step":"done"}"#), HelperLine { progress: Some(100.0), step: Some("starting"), error: None });
        assert_eq!(helper_line(r#"{"progress":42.0}"#).progress, Some(42.0));
        assert_eq!(helper_line(r#"{"error":"boom"}"#).error.as_deref(), Some("boom"));
        assert_eq!(helper_line("not json"), HelperLine::default());
    }

    #[cfg(unix)]
    fn fake_helper(name: &str, script: &str) -> (PathBuf, Sys) {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("smhub-flash-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap_or_default();
        let p = bin.join("python3");
        std::fs::write(&p, format!("#!/bin/sh\necho $$ > {}/pid\n{script}", root.display())).unwrap_or_default();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap_or_default();
        let sys = Sys::new(&root, Some(&bin));
        (root, sys)
    }

    #[cfg(unix)]
    fn gone(root: &Path) -> bool {
        let pid = std::fs::read_to_string(root.join("pid")).unwrap_or_default();
        !pid.trim().is_empty() && !Path::new(&format!("/proc/{}", pid.trim())).exists()
    }

    const QUICK: FlashLimits = FlashLimits { total: Duration::from_secs(20), quiet: Duration::from_secs(1), grace: Duration::from_millis(500) };

    #[cfg(unix)]
    #[tokio::test]
    async fn helper_runs_to_done() {
        let (root, sys) = fake_helper(
            "done",
            "echo '{\"step\":\"entering_bootloader\"}'\necho '{\"step\":\"flashing\"}'\necho '{\"progress\":50.0}'\necho '{\"step\":\"done\"}'\n",
        );
        let mut seen = Vec::new();
        let r = run_helper(sys.command("python3"), QUICK, |p, s| seen.push((p, s)), std::future::pending()).await;
        assert!(r.is_ok(), "{r:?}");
        assert_eq!(seen.last(), Some(&(Some(100.0), Some("starting".to_owned()))));
        assert!(seen.contains(&(None, Some("flashing".to_owned()))));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_quiet_helper_is_stopped() {
        let (root, sys) = fake_helper("quiet", "echo '{\"step\":\"flashing\"}'\nexec sleep 30\n");
        let started = std::time::Instant::now();
        let r = run_helper(sys.command("python3"), QUICK, |_, _| {}, std::future::pending()).await;
        assert!(r.as_ref().is_err_and(|e| e.message().contains("wrote nothing")), "{r:?}");
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(gone(&root), "the helper still runs");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_slow_helper_is_stopped() {
        // keeps talking, but never ends: the whole-flash limit applies
        let (root, sys) = fake_helper("slow", "trap '' TERM\nwhile true; do echo '{\"progress\":1.0}'; sleep 0.2; done\n");
        let limits = FlashLimits { total: Duration::from_secs(2), ..QUICK };
        let r = run_helper(sys.command("python3"), limits, |_, _| {}, std::future::pending()).await;
        assert!(r.as_ref().is_err_and(|e| e.message().contains("longer than")), "{r:?}");
        // SIGTERM is ignored: SIGKILL follows
        assert!(gone(&root), "the helper still runs");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stopping_the_daemon_stops_the_helper() {
        let (root, sys) = fake_helper("stop", "while true; do echo '{\"progress\":1.0}'; sleep 0.2; done\n");
        let stop = tokio::time::sleep(Duration::from_millis(600));
        let r = run_helper(sys.command("python3"), QUICK, |_, _| {}, stop).await;
        assert!(r.as_ref().is_err_and(|e| e.message().contains("stopping")), "{r:?}");
        assert!(gone(&root), "the helper still runs");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_failing_helper_says_why() {
        let (root, sys) = fake_helper("fail", "echo '{\"error\":\"no bootloader\"}'\nexit 1\n");
        let r = run_helper(sys.command("python3"), QUICK, |_, _| {}, std::future::pending()).await;
        assert!(r.as_ref().is_err_and(|e| e.message() == "no bootloader"), "{r:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn leftovers_of_an_interrupted_flash() {
        let root = std::env::temp_dir().join(format!("smhub-flash-left-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let sys = Sys::new(&root, None);
        assert!(sys.radio_leftovers().is_empty());
        let dir = root.join("mnt/user/.smhubd");
        assert!(sys.radio_service_stopped(2, "zigbee2mqtt").is_ok());
        assert!(sys.radio_service_stopped(3, "zigbee2mqtt").is_ok());
        assert!(sys.radio_service_stopped(1, "otbr").is_ok());
        sys.radio_service_settled(1);
        std::fs::write(sys.firmware_cache(2), b"fw").unwrap_or_default();
        std::fs::write(dir.join("upload-abc"), b"x").unwrap_or_default();
        assert_eq!(sys.radio_leftovers(), vec!["zigbee2mqtt".to_owned()]);
        assert!(!sys.firmware_cache(2).exists());
        assert!(!dir.join("radio-2.stopped").exists() && !dir.join("radio-3.stopped").exists());
        assert!(dir.join("upload-abc").exists(), "other files stay");
        assert!(sys.radio_leftovers().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stopped_services_start_again() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("smhub-flash-restart-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        for d in ["bin", "etc/init.d", "run/openrc/started"] {
            std::fs::create_dir_all(root.join(d)).unwrap_or_default();
        }
        for s in ["zigbee2mqtt", "otbr"] {
            std::fs::write(root.join("etc/init.d").join(s), "#!/sbin/openrc-run\n").unwrap_or_default();
        }
        // otbr runs: OpenRC marks it started
        std::fs::write(root.join("run/openrc/started/otbr"), "").unwrap_or_default();
        let rc = bin.join("rc-service");
        std::fs::write(&rc, format!("#!/bin/sh\necho \"$@\" >> {}/called\n", root.display())).unwrap_or_default();
        std::fs::set_permissions(&rc, std::fs::Permissions::from_mode(0o755)).unwrap_or_default();
        let sys = Sys::new(&root, Some(&bin));
        sys.radio_restart_services(vec!["zigbee2mqtt".into(), "otbr".into(), "missing".into()]).await;
        let called = std::fs::read_to_string(root.join("called")).unwrap_or_default();
        assert_eq!(called, "zigbee2mqtt start\n");
        let _ = std::fs::remove_dir_all(&root);
    }
}
