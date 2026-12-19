//! The second core's ESPHome firmware: device-tree overlays that hand peripherals to it, the API
//! encryption key patched into its ELF, and the Bluetooth proxy mode (reference §5).

use smhub_model::{Error, Result};

use crate::{Sys, fsx};

pub const PATCHED_ELF: &str = "/opt/firmware/smhub-rtos.elf";
pub const OVERLAY_SRC: &str = "/lib/firmware/overlays";
pub const OVERLAY_DST: &str = "/mnt/misc/overlays";
pub const BT_MODE: &str = "/opt/firmware/bluetooth_proxy_mode";
/// Overlays the daemon's own package ships (packaging/smhub-services/overlays).
pub const OWN_OVERLAYS: &str = "/opt/smhub-services/overlays";
/// I2C2 on J10 for a UPS board, named `i2c2`.
pub const UPS_OVERLAY: &str = "ups-i2c2.dtbo";

/// The factory-default ESPHome API key shipped in every RTOS build. It is public (it is the
/// default in the old UI's schema); the patch looks for these bytes in the original ELF.
pub const FACTORY_KEY_B64: &str = "VGVzdGluZ1RSTkdFbmNyeXB0aW9uS2V5MTIzNDU2Nzg=";

/// Setting name to overlay file.
pub const OVERLAYS: [(&str, &str); 3] = [
    ("ambient_light", "rtos-spi0.dtbo"),
    ("buzzer", "rtos-pwm3.dtbo"),
    ("user_i2c", "rtos-i2c4.dtbo"),
];
/// The two analog inputs, where the OS has an overlay for each (1.0.2 and before).
pub const ADC_OVERLAYS: [(&str, &str); 2] = [("adc1", "rtos-adc1.dtbo"), ("adc2", "rtos-adc2.dtbo")];
/// The one overlay for both analog inputs in later OS versions. They are two channels of one
/// converter, and two cores cannot share its registers.
pub const ADC_OVERLAY: &str = "rtos-adc.dtbo";

fn b64(s: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.decode(s.trim()).ok()
}

impl Sys {
    fn backup_elf(&self) -> std::path::PathBuf {
        let nano = self.model().model.contains("nano");
        self.p(if nano { "/var/lib/opkg/info/esphome-bin.nano.elf" } else { "/var/lib/opkg/info/esphome-bin.smhub.elf" })
    }

    /// Whether the ESPHome firmware package is installed.
    pub fn esphome_available(&self) -> bool {
        self.backup_elf().exists() || self.p(PATCHED_ELF).exists()
    }

    /// Whether an overlay is active (copied to the boot partition).
    pub fn overlay_enabled(&self, file: &str) -> bool {
        self.p(&format!("{OVERLAY_DST}/{file}")).exists()
    }

    /// Copy or remove overlays for the settings given. Returns whether anything changed.
    pub fn set_overlays(&self, settings: &[(&str, bool)]) -> Result<bool> {
        let given = |name: &str| settings.iter().find(|(n, _)| *n == name).map(|(_, on)| *on);
        let mut changed = false;
        for (name, file) in OVERLAYS {
            if let Some(on) = given(name) {
                changed |= self.set_overlay(file, on)?;
            }
        }
        let adc = ADC_OVERLAYS.map(|(name, file)| (file, given(name)));
        if adc.iter().any(|(_, on)| on.is_some()) {
            // Only the files this OS has: a copy left from another OS version goes.
            let one = self.p(&format!("{OVERLAY_SRC}/{ADC_OVERLAY}")).exists();
            changed |= self.set_overlay(ADC_OVERLAY, one && adc.iter().any(|(_, on)| *on == Some(true)))?;
            for (file, on) in adc {
                if one {
                    changed |= self.set_overlay(file, false)?;
                } else if let Some(on) = on {
                    changed |= self.set_overlay(file, on)?;
                }
            }
        }
        Ok(changed)
    }

    /// Copy one of the OS's overlays to the boot overlays, or remove it there. Returns whether
    /// anything changed; a file the OS does not have is left out.
    fn set_overlay(&self, file: &str, on: bool) -> Result<bool> {
        let dst = self.p(&format!("{OVERLAY_DST}/{file}"));
        if !on {
            if dst.exists() {
                std::fs::remove_file(&dst)?;
                return Ok(true);
            }
            return Ok(false);
        }
        let src = self.p(&format!("{OVERLAY_SRC}/{file}"));
        if dst.exists() || !src.exists() {
            return Ok(false);
        }
        std::fs::create_dir_all(self.p(OVERLAY_DST))?;
        std::fs::copy(&src, &dst)?;
        Ok(true)
    }

    /// Whether the UPS board's overlay is among the boot overlays.
    pub fn ups_overlay(&self) -> bool {
        self.p(&format!("{OVERLAY_DST}/{UPS_OVERLAY}")).exists()
    }

    /// Put the UPS board's overlay among the boot overlays, or take it out. The OS's
    /// `dtbo-watcher` lists the folder in uEnv.txt at once; U-Boot applies it from the next start.
    /// Returns whether anything changed.
    pub fn set_ups_overlay(&self, on: bool) -> Result<bool> {
        let dst = self.p(&format!("{OVERLAY_DST}/{UPS_OVERLAY}"));
        if !on {
            if dst.exists() {
                std::fs::remove_file(&dst)?;
                return Ok(true);
            }
            return Ok(false);
        }
        if dst.exists() {
            return Ok(false);
        }
        let src = self.p(&format!("{OWN_OVERLAYS}/{UPS_OVERLAY}"));
        if !src.exists() {
            return Err(Error::Unavailable(format!("{UPS_OVERLAY} is missing from the hub's package")));
        }
        std::fs::create_dir_all(self.p(OVERLAY_DST))?;
        std::fs::copy(&src, &dst)?;
        Ok(true)
    }

    /// The Bluetooth proxy mode file's value.
    pub fn bt_mode(&self) -> Option<String> {
        fsx::read_trim(&self.p(BT_MODE))
    }

    /// Write the Bluetooth proxy mode (no newline). Returns whether it changed.
    pub fn set_bt_mode(&self, mode: &str) -> Result<bool> {
        if !matches!(mode, "off" | "hci" | "bluez" | "proxy") {
            return Err(Error::invalid("bluetooth_proxy_mode", "use off, hci or proxy"));
        }
        if self.bt_mode().as_deref() == Some(mode) {
            return Ok(false);
        }
        fsx::write_plain(&self.p(BT_MODE), mode.as_bytes())?;
        Ok(true)
    }

    /// Put an API encryption key into the RTOS ELF, as the old `patch_encryption_key`.
    /// Returns whether the ELF was rewritten.
    pub fn patch_esphome_key(&self, key_b64: &str) -> Result<bool> {
        let key = b64(key_b64).filter(|k| k.len() == 32).ok_or_else(|| Error::invalid("encryption_key", "the key must be 32 bytes in base64"))?;
        let factory = b64(FACTORY_KEY_B64).unwrap_or_default();
        let patched = self.p(PATCHED_ELF);
        let backup = self.backup_elf();
        if !patched.exists() {
            if !backup.exists() {
                return Ok(false);
            }
            if let Some(d) = patched.parent() {
                std::fs::create_dir_all(d)?;
            }
            std::fs::copy(&backup, &patched)?;
        }
        let current = std::fs::read(&patched)?;
        if current.windows(32).any(|w| w == key.as_slice()) {
            return Ok(false);
        }
        if !backup.exists() {
            return Ok(false);
        }
        let mut data = std::fs::read(&backup)?;
        if key != factory {
            let pos = data
                .windows(32)
                .position(|w| w == factory.as_slice())
                .ok_or_else(|| Error::internal("the factory key was not found in the ESPHome firmware"))?;
            data[pos..pos + 32].copy_from_slice(&key);
        }
        fsx::write_plain(&patched, &data)?;
        Ok(true)
    }

    /// The key currently in the RTOS ELF, if it is the factory key or a 32-byte value
    /// recognisable as the stored setting.
    pub fn esphome_key_matches(&self, key_b64: &str) -> bool {
        match (b64(key_b64), std::fs::read(self.p(PATCHED_ELF))) {
            (Some(k), Ok(elf)) if k.len() == 32 => elf.windows(32).any(|w| w == k.as_slice()),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake hub root whose OS has these overlays, with these copies on the boot partition.
    fn hub(tag: &str, os: &[&str], boot: &[&str]) -> std::io::Result<(std::path::PathBuf, Sys)> {
        let root = std::env::temp_dir().join(format!("smhub-overlays-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (dir, files) in [(OVERLAY_SRC, os), (OVERLAY_DST, boot)] {
            let dir = root.join(dir.trim_start_matches('/'));
            std::fs::create_dir_all(&dir)?;
            for f in files {
                std::fs::write(dir.join(f), f)?;
            }
        }
        let sys = Sys::new(&root, None);
        Ok((root, sys))
    }

    fn boot(root: &std::path::Path) -> std::io::Result<Vec<String>> {
        let mut v: Vec<String> = std::fs::read_dir(root.join(OVERLAY_DST.trim_start_matches('/')))?
            .filter_map(|e| e.ok().and_then(|e| e.file_name().into_string().ok()))
            .collect();
        v.sort();
        Ok(v)
    }

    const OLD_OS: [&str; 5] = ["rtos-adc1.dtbo", "rtos-adc2.dtbo", "rtos-i2c4.dtbo", "rtos-pwm3.dtbo", "rtos-spi0.dtbo"];
    const NEW_OS: [&str; 4] = ["rtos-adc.dtbo", "rtos-i2c4.dtbo", "rtos-pwm3.dtbo", "rtos-spi0.dtbo"];

    #[test]
    fn one_overlay_for_both_analog_inputs() -> Result<()> {
        // Either setting alone asks for the shared file, and the next start leaves it alone.
        for (tag, a, b) in [("both", true, true), ("first", true, false), ("second", false, true)] {
            let (root, sys) = hub(tag, &NEW_OS, &["rtos-pwm3.dtbo", UPS_OVERLAY])?;
            let set = [("buzzer", true), ("adc1", a), ("adc2", b)];
            assert!(sys.set_overlays(&set)?, "{tag}");
            assert_eq!(boot(&root)?, ["rtos-adc.dtbo", "rtos-pwm3.dtbo", UPS_OVERLAY], "{tag}");
            assert!(!sys.set_overlays(&set)?, "{tag}: the second start changes nothing");
            assert!(sys.set_overlays(&[("adc1", false), ("adc2", false)])?, "{tag}");
            assert_eq!(boot(&root)?, ["rtos-pwm3.dtbo", UPS_OVERLAY], "{tag}");
            let _ = std::fs::remove_dir_all(&root);
        }
        Ok(())
    }

    #[test]
    fn an_os_update_replaces_the_two_old_overlays() -> Result<()> {
        let (root, sys) = hub("update", &NEW_OS, &["rtos-adc1.dtbo", "rtos-adc2.dtbo", "rtos-spi0.dtbo"])?;
        assert!(sys.set_overlays(&[("ambient_light", true), ("adc1", true), ("adc2", false)])?);
        assert_eq!(boot(&root)?, ["rtos-adc.dtbo", "rtos-spi0.dtbo"]);
        // Both off: nothing of the three stays.
        std::fs::write(root.join("mnt/misc/overlays/rtos-adc2.dtbo"), "old")?;
        assert!(sys.set_overlays(&[("adc1", false), ("adc2", false)])?);
        assert_eq!(boot(&root)?, ["rtos-spi0.dtbo"]);
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn an_os_with_an_overlay_for_each_input_stays_as_it_was() -> Result<()> {
        // Back on 1.0.2 after a newer OS: its own files, not the newer one's.
        let (root, sys) = hub("old-os", &OLD_OS, &["rtos-adc.dtbo"])?;
        assert!(sys.set_overlays(&[("adc1", false), ("adc2", true)])?);
        assert_eq!(boot(&root)?, ["rtos-adc2.dtbo"]);
        assert!(!sys.set_overlays(&[("adc1", false), ("adc2", true)])?);
        assert!(sys.set_overlays(&[("adc1", true)])?);
        assert_eq!(boot(&root)?, ["rtos-adc1.dtbo", "rtos-adc2.dtbo"], "a setting that is not given stays as it is");
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn without_the_settings_the_analog_overlays_are_not_touched() -> Result<()> {
        let (root, sys) = hub("not-given", &NEW_OS, &["rtos-adc.dtbo", "rtos-adc1.dtbo"])?;
        assert!(sys.set_overlays(&[("buzzer", true)])?);
        assert_eq!(boot(&root)?, ["rtos-adc.dtbo", "rtos-adc1.dtbo", "rtos-pwm3.dtbo"]);
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }
}
