//! Radio firmware: the list from the firmware server, download, and flashing through the Python
//! helper that wraps the proven vendor flashers (decision D6, reference §6). The service that
//! holds the radio's port is stopped while flashing and started again afterwards, unless the
//! radio now runs another kind of firmware.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::Serialize;
use smhub_model::hardware::{Family, ModelInfo, RadioMode, RadioSlot, Vendor};
use smhub_model::{Error, Result};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

use crate::Sys;

/// `idx=0` asks for the server's current list (`ZB06x_SLZB_v2.json`), in the form of the old one.
/// Without it the server answers from the old list, which gets no new releases. A hub's radios have
/// a device number each, so every one of them is the first radio of its device.
const OTA: &str = "https://updates.smlight.tech/services/api/slzb-06x-ota.php?type=ZB&format=slzb&idx=0&device=";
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

/// The services people come in through. A program somebody runs over SSH, Tailscale or the hub's
/// own terminal is a child of one of these; when it has a radio's port open, the service is not an
/// app that uses the radio, and stopping it would shut people out or stop this daemon.
const WAYS_IN: [&str; 4] = ["sshd", "smhub-services", "tailscale", "dropbear"];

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

/// One GPIO line: the chip and the offset on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Line {
    pub chip: &'static str,
    pub offset: u32,
}

/// The lines that reset a radio and select its bootloader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResetWiring {
    pub reset: Line,
    pub boot: Line,
    /// Let the lines go as inputs afterwards, as universal-silabs-flasher does; smlight-cc-flasher
    /// leaves them driven high.
    pub to_inputs: bool,
}

/// How long the reset line is held low.
pub const RESET_HOLD: Duration = Duration::from_millis(200);
/// How long the boot line stays high after the reset is let go, so the chip starts its
/// application and not its bootloader.
pub const RESET_SETTLE: Duration = Duration::from_millis(500);

/// The reset wiring of a slot: the lines the flash helper pulses for it, which the openthread
/// package's service script pulses too. Slot 1 has the same lines on every model; that matters on
/// the Nano MR5, whose two radios are of one maker.
pub fn reset_wiring(family: Family, model: &str, hw_rev: Option<&str>, slot: &RadioSlot) -> Option<ResetWiring> {
    let line = |chip, offset| Line { chip, offset };
    let target = if slot.index == 1 { "NANO" } else { reset_target(family, model, hw_rev, slot) };
    let (reset, boot) = match target {
        "SMHUB" => (line("gpiochip3", 7), line("gpiochip3", 6)),
        "NANO" => (line("gpiochip2", 11), line("gpiochip2", 12)),
        "NANOMR" => (line("gpiochip1", 0), line("gpiochip3", 11)),
        "ADDON" => (line("gpiochip3", 1), line("gpiochip3", 0)),
        _ => return None,
    };
    Some(ResetWiring { reset, boot, to_inputs: slot.vendor == Vendor::Silabs })
}

/// The other radios on this slot's reset line. The Nano MR4 of revision 0.97 has one reset line
/// and one bootloader line for both of its radios, so whatever flashes or restarts one of them
/// does the same to the other.
pub fn reset_partners(model: &ModelInfo, hw_rev: Option<&str>, slot: &RadioSlot) -> Vec<RadioSlot> {
    let line = |s: &RadioSlot| reset_wiring(model.family, &model.model, hw_rev, s).map(|w| w.reset);
    let Some(mine) = line(slot) else { return Vec::new() };
    model.radios.iter().filter(|s| s.index != slot.index && line(s) == Some(mine)).cloned().collect()
}

impl Sys {
    /// The other radios that restart together with this one on this board ([`reset_partners`]).
    pub fn radio_partners(&self, slot: &RadioSlot) -> Vec<RadioSlot> {
        reset_partners(self.model(), self.eeprom().map(|e| e.hw_rev.as_str()), slot)
    }

    /// Restart a radio's chip with its reset line, keeping the bootloader line high so that the
    /// firmware starts and not the bootloader. Nothing is written to the radio. The caller stops
    /// the app that uses the radio first.
    pub async fn radio_reset(&self, slot: &RadioSlot) -> Result<()> {
        let model = self.model();
        let w = reset_wiring(model.family, &model.model, self.eeprom().map(|e| e.hw_rev.as_str()), slot)
            .ok_or_else(|| Error::NotSupported(format!("no reset line known for {}", slot.key)))?;
        self.pulse_reset(w).await
    }

    /// Boot line high and reset low, hold, let the reset go, wait for the firmware to start.
    pub async fn pulse_reset(&self, w: ResetWiring) -> Result<()> {
        if w.boot.chip == w.reset.chip {
            self.gpio_set(w.reset.chip, &[(w.boot.offset, true), (w.reset.offset, false)]).await?;
        } else {
            self.gpio_set(w.boot.chip, &[(w.boot.offset, true)]).await?;
            self.gpio_set(w.reset.chip, &[(w.reset.offset, false)]).await?;
        }
        tokio::time::sleep(RESET_HOLD).await;
        // never leave the chip held in reset because of one failed command
        let mut released = self.gpio_set(w.reset.chip, &[(w.reset.offset, true)]).await;
        if released.is_err() {
            released = self.gpio_set(w.reset.chip, &[(w.reset.offset, true)]).await;
        }
        tokio::time::sleep(RESET_SETTLE).await;
        released?;
        if w.to_inputs {
            for l in [w.reset, w.boot] {
                self.gpio_read(l.chip, &[l.offset], false).await?;
            }
        }
        Ok(())
    }

    /// Firmware for a slot and mode from the server.
    pub async fn radio_firmware(&self, slot: &RadioSlot, mode: RadioMode) -> Result<Vec<Firmware>> {
        let id = device_id(slot.key).ok_or_else(|| Error::NotSupported(format!("no firmware for {}", slot.key)))?;
        let url = format!("{OTA}{id}");
        let text = self.fetch_text(&url, Duration::from_secs(15)).await?;
        Ok(parse_firmware(&text, mode.legacy_type()))
    }

    /// The OpenRC service whose process holds a device open (old `get_service_for_tty`). `None`
    /// when a person's program holds it: see [`WAYS_IN`].
    pub fn service_holding(&self, dev: &str) -> Option<String> {
        self.service_of_holder(dev).filter(|s| !WAYS_IN.contains(&s.as_str()) && !s.starts_with("agetty"))
    }

    fn service_of_holder(&self, dev: &str) -> Option<String> {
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

    /// The holder's service is found through its parents; a person's program is no app.
    #[cfg(unix)]
    #[test]
    fn a_program_run_over_ssh_is_not_an_app() -> Result<()> {
        let root = std::env::temp_dir().join(format!("smhub-holder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // 300 has the port open; its parents are 200 and 100, which a service's pid file names
        for (pid, parent) in [(100, 1), (200, 100), (300, 200)] {
            std::fs::create_dir_all(root.join(format!("proc/{pid}/fd")))?;
            std::fs::write(root.join(format!("proc/{pid}/stat")), format!("{pid} (a (b) c) S {parent} 0 0"))?;
        }
        std::os::unix::fs::symlink("/dev/ttyS1", root.join("proc/300/fd/5"))?;
        std::fs::create_dir_all(root.join("run"))?;
        std::fs::write(root.join("run/holder.pid"), "100\n")?;
        let sys = Sys::new(&root, None);
        for (service, app) in [("zigbee2mqtt", true), ("ser2net", true), ("sshd", false), ("smhub-services", false), ("tailscale", false), ("agetty.ttyS0", false)] {
            let d = root.join("run/openrc/daemons").join(service);
            std::fs::create_dir_all(&d)?;
            std::fs::write(d.join("001"), "exec=/x\npidfile=/run/holder.pid\n")?;
            assert_eq!(sys.service_holding("/dev/ttyS1").as_deref(), app.then_some(service));
            assert_eq!(sys.service_holding("/dev/ttyS2"), None);
            std::fs::remove_dir_all(&d)?;
        }
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn reset_wiring_per_model_and_slot() {
        let w = |model: &str, rev: Option<&str>, index: u8| {
            let m = smhub_model::hardware::lookup(Some(model));
            let slot = m.radios.iter().find(|r| r.index == index)?;
            let w = reset_wiring(m.family, model, rev, slot)?;
            Some((w.reset.chip, w.reset.offset, w.boot.chip, w.boot.offset, w.to_inputs))
        };
        // the full-size hub: TI, Silicon Labs, the Z-Wave add-on
        assert_eq!(w("essential", None, 1), Some(("gpiochip2", 11, "gpiochip2", 12, false)));
        assert_eq!(w("essential", None, 2), Some(("gpiochip3", 7, "gpiochip3", 6, true)));
        assert_eq!(w("premium", None, 3), Some(("gpiochip3", 1, "gpiochip3", 0, true)));
        assert_eq!(w("nanomg24", None, 1), Some(("gpiochip2", 11, "gpiochip2", 12, true)));
        assert_eq!(w("nanomr3", None, 1), Some(("gpiochip2", 11, "gpiochip2", 12, false)));
        assert_eq!(w("nanomr3", None, 2), Some(("gpiochip1", 0, "gpiochip3", 11, true)));
        assert_eq!(w("nanomr4", Some("0.97"), 2), Some(("gpiochip2", 11, "gpiochip2", 12, true)));
        // two radios of one maker: each has its own line
        assert_eq!(w("nanomr5", None, 1), Some(("gpiochip2", 11, "gpiochip2", 12, true)));
        assert_eq!(w("nanomr5", None, 2), Some(("gpiochip1", 0, "gpiochip3", 11, true)));
        assert_eq!(w("nanomg24", None, 2), None);
    }

    /// Only the Nano MR4 of revision 0.97 has two radios on one reset line.
    #[test]
    fn radios_that_restart_together() {
        let models = ["essential", "premium", "nanop10", "nanomg24", "nanomr1", "nanomr2", "nanomr3", "nanomr4", "nanomr5", "nanomr6", "nanomr7"];
        for model in models {
            let m = smhub_model::hardware::lookup(Some(model));
            for rev in [None, Some("0.97"), Some("0.98"), Some("1.03")] {
                for slot in &m.radios {
                    let with: Vec<u8> = reset_partners(&m, rev, slot).iter().map(|r| r.index).collect();
                    let want = if model == "nanomr4" && rev == Some("0.97") { vec![3 - slot.index] } else { vec![] };
                    assert_eq!(with, want, "{model} {rev:?} radio {}", slot.index);
                }
            }
        }
    }

    /// Stand-ins for `gpioset` and `gpioget` record the calls: boot high with reset low, reset
    /// high, then both lines back to inputs (for a Silicon Labs radio across two chips).
    #[cfg(unix)]
    #[tokio::test]
    async fn reset_pulse_order() {
        let root = std::env::temp_dir().join(format!("smhub-radio-reset-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap_or_default();
        let log = root.join("calls");
        for name in ["gpioset", "gpioget"] {
            let p = bin.join(name);
            crate::testing::script(&p, &format!("#!/bin/sh\necho \"{name} $*\" >> {}\necho 1\n", log.display())).unwrap_or_default();
        }
        let sys = Sys::new(&root, Some(&bin));
        let calls = || std::fs::read_to_string(&log).unwrap_or_default();
        let w = ResetWiring { reset: Line { chip: "gpiochip1", offset: 0 }, boot: Line { chip: "gpiochip3", offset: 11 }, to_inputs: true };
        assert!(sys.pulse_reset(w).await.is_ok());
        assert_eq!(
            calls().lines().collect::<Vec<_>>(),
            [
                "gpioset -t 0 -c gpiochip3 11=1",
                "gpioset -t 0 -c gpiochip1 0=0",
                "gpioset -t 0 -c gpiochip1 0=1",
                "gpioget --numeric -c gpiochip1 0",
                "gpioget --numeric -c gpiochip3 11",
            ]
        );
        std::fs::write(&log, "").unwrap_or_default();
        let ti = ResetWiring { reset: Line { chip: "gpiochip2", offset: 11 }, boot: Line { chip: "gpiochip2", offset: 12 }, to_inputs: false };
        assert!(sys.pulse_reset(ti).await.is_ok());
        assert_eq!(calls().lines().collect::<Vec<_>>(), ["gpioset -t 0 -c gpiochip2 12=1 11=0", "gpioset -t 0 -c gpiochip2 11=1"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn firmware_list() {
        let t = r#"[{"ver":"20250101","type":0,"link":"https://x/a.bin","notes":"n"},{"ver":"2","type":1},{"rev":"7.4","type":"0","prod":false}]"#;
        let l = parse_firmware(t, 0);
        assert_eq!(l.len(), 2);
        assert_eq!(l[1].version, "7.4");
        assert!(l[1].dev);
    }

    #[test]
    fn firmware_list_of_the_server() {
        assert!(OTA.contains("&idx=0&") && OTA.ends_with("&device="));
        // as the server answers for device 67 and 70, shortened
        let t = r#"[{"type":"0","baud":115200,"prod":false,"rev":"20261208","notes":"SDK 9.1.2.0","link":"https://x/ncp_9.1.2.0.gbl"},
            {"type":"2","baud":460800,"prod":false,"hwFlow":true,"rev":"3.1.2.0","notes":"Thread SDK 3.1.2.0","link":"https://x/rcp_3.1.2.0.gbl"},
            {"type":"0","baud":115200,"prod":true,"rev":"20261219","semver":"1.0.4","notes":"","link":"https://x/zerostack.hex","zs":true}]"#;
        let l = parse_firmware(t, 0);
        assert_eq!(l.iter().map(|f| (f.version.as_str(), f.dev)).collect::<Vec<_>>(), [("20261208", true), ("20261219", false)]);
        assert_eq!(l[1].link, "https://x/zerostack.hex");
        assert_eq!(parse_firmware(t, 2).first().map(|f| f.version.as_str()), Some("3.1.2.0"));
        assert!(parse_firmware("[]", 5).is_empty());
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
        let root = std::env::temp_dir().join(format!("smhub-flash-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap_or_default();
        let p = bin.join("python3");
        crate::testing::script(&p, &format!("#!/bin/sh\necho $$ > {}/pid\n{script}", root.display())).unwrap_or_default();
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
        crate::testing::script(&rc, &format!("#!/bin/sh\necho \"$@\" >> {}/called\n", root.display())).unwrap_or_default();
        let sys = Sys::new(&root, Some(&bin));
        sys.radio_restart_services(vec!["zigbee2mqtt".into(), "otbr".into(), "missing".into()]).await;
        let called = std::fs::read_to_string(root.join("called")).unwrap_or_default();
        assert_eq!(called, "zigbee2mqtt start\n");
        let _ = std::fs::remove_dir_all(&root);
    }
}
