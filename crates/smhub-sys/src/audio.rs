//! The 3.5 mm socket of the full-size SMHUB through ALSA (docs/peripherals.md): the card named
//! `SMHUB`, device 0, with `aplay` of the OS image. The daemon hands it finished samples; it
//! exists only while something plays.

use std::process::Stdio;

use smhub_model::{Error, Result};
use tokio::process::Child;

use crate::{Sys, fsx};

/// The card's name in the OS's device tree; a USB sound card has another.
pub const CARD: &str = "SMHUB";
const SOUND_CLASS: &str = "/sys/class/sound";
/// The converter's one format: 48 kHz, 16 bit, stereo.
const FORMAT: [&str; 9] = ["-q", "-t", "raw", "-f", "S16_LE", "-c", "2", "-r", "48000"];

impl Sys {
    /// Whether the OS has the socket's sound card. Cards are numbered as they come, so it is
    /// found by its name.
    pub fn sound_card(&self) -> bool {
        std::fs::read_dir(self.p(SOUND_CLASS)).is_ok_and(|d| d.flatten().any(|e| fsx::read_trim(&e.path().join("id")).as_deref() == Some(CARD)))
    }

    /// Play what is written to the child's input; the child ends after the last sample. A short
    /// buffer, so that stopping and a new volume are heard soon.
    pub fn speaker_open(&self) -> Result<Child> {
        let mut c = self.command("aplay");
        c.args(["-D", &format!("hw:{CARD},0")]).args(FORMAT).args(["--buffer-time=300000", "-"]);
        c.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
        c.spawn().map_err(|e| Error::Unavailable(format!("cannot run aplay: {e}")))
    }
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
}
