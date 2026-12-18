//! The 3.5 mm socket of the full-size SMHUB through ALSA (docs/peripherals.md): the card named
//! `SMHUB`, device 0 for playing and device 1 for recording, with the `alsa-utils` programs of
//! the OS image. The daemon hands `aplay` finished samples and reads `arecord`'s. Both exist
//! only while something plays or the microphone is on.

use std::process::Stdio;
use std::time::Duration;

use smhub_model::{Error, Result};
use tokio::process::Child;

use crate::{Sys, fsx};

/// The card's name in the OS's device tree; a USB sound card has another.
pub const CARD: &str = "SMHUB";
const SOUND_CLASS: &str = "/sys/class/sound";
/// The converters' one format: 48 kHz, 16 bit, stereo.
const FORMAT: [&str; 9] = ["-q", "-t", "raw", "-f", "S16_LE", "-c", "2", "-r", "48000"];
/// The only control of the card, one value per channel in steps of 2 dB.
const MIC_CONTROL: &str = "Internal I2S Capture Volume";

impl Sys {
    /// Whether the OS has the socket's sound card. Cards are numbered as they come, so it is
    /// found by its name.
    pub fn sound_card(&self) -> bool {
        std::fs::read_dir(self.p(SOUND_CLASS)).is_ok_and(|d| d.flatten().any(|e| fsx::read_trim(&e.path().join("id")).as_deref() == Some(CARD)))
    }

    fn alsa(&self, prog: &str, device: u8, buffer_us: u32) -> tokio::process::Command {
        let mut c = self.command(prog);
        c.args(["-D", &format!("hw:{CARD},{device}")]).args(FORMAT).arg(format!("--buffer-time={buffer_us}")).arg("-").stderr(Stdio::piped());
        c
    }

    /// Play what is written to the child's input; the child ends after the last sample. A short
    /// buffer, so that stopping and a new volume are heard soon.
    pub fn speaker_open(&self) -> Result<Child> {
        let mut c = self.alsa("aplay", 0, 300_000);
        c.stdin(Stdio::piped()).stdout(Stdio::null());
        c.spawn().map_err(|e| Error::Unavailable(format!("cannot run aplay: {e}")))
    }

    /// Record until the child is dropped: stereo frames on its output. The left channel is the
    /// microphone; the right one is a copy of the right output, for echo cancellation.
    pub fn mic_open(&self) -> Result<Child> {
        let mut c = self.alsa("arecord", 1, 500_000);
        c.stdout(Stdio::piped());
        c.spawn().map_err(|e| Error::Unavailable(format!("cannot run arecord: {e}")))
    }

    /// Set the microphone's gain in dB. The image has no `amixer`; `alsactl` sets a control from
    /// a state file. The echo reference on the right keeps 0 dB. Neither its exit code nor what
    /// it prints says for sure that a control was set, so the value is read back.
    pub async fn mic_gain(&self, db: u32) -> Result<()> {
        let file = self.p("/run/smhubd-mixer.state");
        fsx::write_plain(&file, mixer_state(db).as_bytes())?;
        let f = file.to_string_lossy().into_owned();
        let out = self.exec("alsactl", &["--no-lock", "--no-init-fallback", "--no-ucm", "-f", &f, "restore", CARD], Duration::from_secs(5)).await;
        let _ = std::fs::remove_file(&file);
        let out = out?;
        let now = self.exec("alsactl", &["--no-lock", "--no-ucm", "-f", "-", "store", CARD], Duration::from_secs(5)).await?;
        if mixer_value(&now.stdout) == Some(step(db)) {
            return Ok(());
        }
        let said = out.error_text();
        let why = said.strip_prefix("alsactl: ").unwrap_or(&said);
        Err(Error::Unavailable(format!("alsactl: {}", if why.is_empty() { "the gain was not set" } else { why })))
    }
}

/// The control's value for a gain in dB.
fn step(db: u32) -> u32 {
    db.min(48) / 2
}

/// The microphone's value in what `alsactl store` prints: the first `value.0` after its name.
fn mixer_value(state: &str) -> Option<u32> {
    let (_, rest) = state.split_once(&format!("name '{MIC_CONTROL}'"))?;
    rest.lines().find_map(|l| l.trim().strip_prefix("value.0 "))?.trim().parse().ok()
}

/// `alsactl`'s state file for the microphone's gain.
fn mixer_state(db: u32) -> String {
    let value = step(db);
    format!("state.{CARD} {{\n\tcontrol.1 {{\n\t\tiface MIXER\n\t\tname '{MIC_CONTROL}'\n\t\tvalue.0 {value}\n\t\tvalue.1 0\n\t}}\n}}\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_card_is_found_by_its_name() -> std::io::Result<()> {
        let root = std::env::temp_dir().join(format!("smhub-sound-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let sys = Sys::new(&root, None);
        assert!(!sys.sound_card(), "no sound system");
        let card = |n: &str, id: &str| {
            let d = root.join(format!("sys/class/sound/{n}"));
            std::fs::create_dir_all(&d)?;
            std::fs::write(d.join("id"), format!("{id}\n"))
        };
        std::fs::create_dir_all(root.join("sys/class/sound/timer"))?;
        card("card0", "Device")?;
        assert!(!sys.sound_card(), "a USB sound card is not the socket");
        card("card1", "SMHUB")?;
        assert!(sys.sound_card());
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn the_gain_in_steps() {
        assert!(mixer_state(24).contains("value.0 12\n") && mixer_state(24).contains("value.1 0\n"));
        assert!(mixer_state(48).contains("value.0 24\n"));
        assert!(mixer_state(0).contains("value.0 0\n"));
        assert_eq!(mixer_value(&mixer_state(30)), Some(15));
        // another control comes first, and the comment has values of its own
        let stored = "state.SMHUB {\n\tcontrol.1 {\n\t\tname Other\n\t\tvalue.0 3\n\t}\n\tcontrol.2 {\n\t\tiface MIXER\n\t\tname 'Internal I2S Capture Volume'\n\t\tvalue.0 7\n\t\tvalue.1 0\n\t\tcomment {\n\t\t\trange '0 - 24'\n\t\t}\n\t}\n}\n";
        assert_eq!(mixer_value(stored), Some(7));
        assert_eq!(mixer_value("state.SMHUB {\n}\n"), None);
    }
}
