//! The state of every resource, as `GET` returns it and the event connection sends it.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::{Value, json};
use smhub_model::hardware::{ModelInfo, RadioMode};
use smhub_model::time::{now_unix, rfc3339};
use smhub_model::{Error, Result};
use smhub_store::parse_bool;
use smhub_sys::services::{State as Svc, service_for_package};

use crate::state::{AppState, lock};

/// Services the hub shows besides app services.
const SYSTEM_SERVICES: &[&str] =
    &["networkmanager", "mosquitto", "sshd", "stunnel", "nginx", "ntpd", "avahi-daemon", "bluetoothd", "smhub-broker", "smhub-services"];

pub async fn state(hub: &AppState, r: &str) -> Result<Value> {
    match r {
        "system" => system(hub).await,
        "metrics" => Ok(serde_json::to_value(hub.sys.metrics())?),
        "network" => network(hub).await,
        "wifi" => wifi(hub).await,
        "services" => services(hub).await,
        "apps" => crate::apps::list(hub).await,
        "updates" => updates(hub).await,
        "lte" => lte(hub).await,
        "radios" => radios(hub).await,
        "operations" => Ok(json!({ "operations": hub.operations() })),
        "vpn" => vpn(hub).await,
        "hardware" => Ok(crate::hw::state_json(hub)),
        "audio" => Ok(crate::hw::audio::state_json(hub)),
        "ir" => crate::hw::ir::state_json(hub).await,
        other => Err(Error::not_found(format!("resource {other}"))),
    }
}

/// Read an add-on detection line (active-low, true = fitted); `None` when it could not be read.
async fn addon(hub: &AppState, args: &[&str]) -> Option<bool> {
    match hub.sys.exec("gpioget", args, Duration::from_secs(5)).await {
        Ok(o) if o.ok() => Some(o.stdout.trim() == "1"),
        _ => None,
    }
}

/// How long detected features are kept, and how soon they are read again after a line could
/// not be read (a line that another `gpioget` holds answers "busy").
const FEATURES_KEEP_S: i64 = 600;
const FEATURES_RETRY_S: i64 = 30;

/// One caller reads the detection lines at a time: two requests reading the same line at once
/// make the second read fail.
static FEATURES_READ: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn features_kept(hub: &AppState) -> Option<Value> {
    lock(&hub.features).clone().filter(|(at, _)| now_unix() - at < FEATURES_KEEP_S).map(|(_, v)| v)
}

/// Hardware features, with add-on detection by GPIO for the full-size hub (old UI read
/// `4g_check`, `zwave_check`, `poe_check`, `ups_check`; chip numbers per reference §13.1).
/// A line that cannot be read keeps the module's last known state, and the lines are read again
/// after [`FEATURES_RETRY_S`]: a fitted module is not shown as missing for ten minutes.
pub async fn features(hub: &AppState) -> Value {
    if let Some(v) = features_kept(hub) {
        return v;
    }
    let _one_reader = FEATURES_READ.lock().await;
    if let Some(v) = features_kept(hub) {
        return v;
    }
    let before = lock(&hub.features).clone().map(|(_, v)| v);
    let known = |key: &str| before.as_ref().and_then(|v| v[key].as_bool()).unwrap_or(false);
    let m: &ModelInfo = hub.sys.model();
    let (lte, zwave, poe, all_read) = if m.addon_detection {
        let lte = hub.sys.modem_fitted_read().await;
        let zwave = addon(hub, &["--numeric", "--active-low", "-c", "gpiochip3", "8"]).await;
        let poe = addon(hub, &["--numeric", "--active-low", "-c", "gpiochip0", "0"]).await;
        (lte.unwrap_or_else(|| known("lte")), zwave.unwrap_or_else(|| known("zwave")), poe.unwrap_or_else(|| known("poe")), lte.is_some() && zwave.is_some() && poe.is_some())
    } else {
        (false, false, false, true)
    };
    // a UPS board is not detected by a line (J10 pin 5 reads "fitted" on a hub without one):
    // the owner marks it as connected (Peripherals → UPS)
    let ups = crate::hw::ups::installed(hub);
    let wifi = hub.sys.p("/sys/class/net/wlan0").exists();
    // the Wi-Fi's driver, wpa_supplicant and dnsmasq must all allow it (D61)
    let hotspot = wifi && hub.sys.hotspot_supported().await;
    let v = json!({
        "wifi": wifi,
        "hotspot": hotspot,
        "bluetooth": hub.sys.p("/sys/class/bluetooth").exists() || m.family == smhub_model::hardware::Family::Smhub,
        "lte": lte,
        "zwave": zwave,
        "poe": poe,
        "ups": ups,
        "module_slots": m.addon_detection,
        "ambient_light": m.ambient_light,
        "buzzer": m.buzzer,
        "ir": m.ir,
        // the socket, and the OS's driver for it: OS 1.0.2 and older have none
        "audio": m.audio && hub.sys.sound_card(),
        "esphome": hub.sys.esphome_available(),
        "sdcard": hub.sys.is_mounted("/mnt/sdcard"),
        "sd_slot": m.sd_slot,
        "usb_role": true,
    });
    // after a failed read the answer is kept only until the next try
    let at = if all_read { now_unix() } else { now_unix() - (FEATURES_KEEP_S - FEATURES_RETRY_S) };
    *lock(&hub.features) = Some((at, v.clone()));
    v
}

/// The version the pages show: the installed package's, or the program's own where the daemon is
/// no package or the control file cannot be read.
///
/// Two packages of one program version differ only here, and a page tells a successful update of
/// the hub from a failed one by this value before and after it. It is read each time and not kept
/// from the start: an update starts the daemon while opkg still runs.
fn core_version(hub: &AppState) -> String {
    hub.sys.package_version(smhub_sys::packages::OWN).unwrap_or_else(|| hub.cfg.version.clone())
}

pub async fn system(hub: &AppState) -> Result<Value> {
    let m = hub.sys.model();
    let e = hub.sys.eeprom();
    let feats = features(hub).await;
    let mut radios: Vec<Value> = m.radios.iter().map(|r| serde_json::to_value(r).unwrap_or(Value::Null)).collect();
    if !feats["zwave"].as_bool().unwrap_or(false) && m.addon_detection {
        radios.retain(|r| !r["protocols"].as_array().is_some_and(|p| p.iter().any(|x| x == "zwave")));
    }
    Ok(json!({
        "model": m.model,
        "product": m.product,
        "family": m.family,
        "hardware_revision": e.map(|e| e.hw_rev.clone()),
        "device_id": e.map(|e| e.uuid.clone()),
        "hostname": hub.sys.hostname(),
        "os_version": hub.sys.os_version(),
        "core_version": core_version(hub),
        // the installed web UI; a page built for another version reloads itself
        "ui_version": hub.sys.package_version("smhub-ui"),
        "uptime_s": hub.sys.uptime(),
        "time": rfc3339(now_unix()),
        "timezone": hub.sys.timezone(),
        "auth": { "required": hub.security_required.load(std::sync::atomic::Ordering::Relaxed) },
        "setup_needed": hub.setup_needed.load(std::sync::atomic::Ordering::Relaxed),
        "features": feats,
        "radios": radios,
        "boot": crate::boots::json(hub),
    }))
}

pub async fn internet(hub: &AppState) -> Option<bool> {
    if let Some((at, v)) = *lock(&hub.internet) {
        if now_unix() - at < 60 {
            return v;
        }
    }
    let v = hub.sys.internet().await;
    *lock(&hub.internet) = Some((now_unix(), v));
    v
}

pub async fn network(hub: &AppState) -> Result<Value> {
    let ifaces = hub.sys.interfaces().await;
    Ok(json!({ "hostname": hub.sys.hostname(), "internet": internet(hub).await, "interfaces": ifaces }))
}

pub async fn wifi(hub: &AppState) -> Result<Value> {
    let w = hub.sys.wifi().await;
    let mut v = serde_json::to_value(w)?;
    if let Some(o) = v.as_object_mut() {
        o.insert("scanned_at".into(), json!(lock(&hub.wifi_scanned).map(rfc3339)));
    }
    Ok(v)
}

pub async fn vpn(hub: &AppState) -> Result<Value> {
    let wg = hub.sys.wireguard();
    let (active, state) = if wg.is_some() { hub.sys.wireguard_active().await } else { (false, "unconfigured") };
    let settings = wg.clone().unwrap_or_default();
    Ok(json!({
        "configured": wg.is_some(),
        "active": active,
        "state": state,
        "settings": settings,
        "handshake_at": null,
        "rx_bytes": null,
        "tx_bytes": null,
    }))
}

pub async fn services(hub: &AppState) -> Result<Value> {
    let snap = hub.sys.services().await;
    let rows = hub.store.run(|db| db.apps()).await?;
    let mut out: Vec<Value> = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut names: Vec<&str> = SYSTEM_SERVICES.to_vec();
    if hub.sys.ser2net_configured() || hub.sys.service_autostart("ser2net") {
        names.push("ser2net");
    }
    for name in names {
        if !hub.sys.service_exists(name) {
            continue;
        }
        seen.insert(name.to_owned());
        out.push(json!({
            "name": name,
            "app": null,
            "state": snap.get(name).copied().unwrap_or(Svc::Stopped),
            "autostart": hub.sys.service_autostart(name),
            "kind": "system",
        }));
    }
    for r in rows.iter().filter(|r| r.installed && r.is_service) {
        let schema = hub.sys.package_schema(&r.key);
        let svc = service_for_package(schema.as_ref(), &r.key);
        if !seen.insert(svc.clone()) || !hub.sys.service_exists(&svc) {
            continue;
        }
        out.push(json!({
            "name": svc,
            "app": r.key,
            "state": snap.get(&svc).copied().unwrap_or(Svc::Stopped),
            "autostart": hub.sys.service_autostart(&svc),
            "kind": "app",
        }));
    }
    Ok(json!({ "services": out }))
}

/// The update channel: `dev` when the dev feed is configured.
pub fn channel(hub: &AppState) -> &'static str {
    hub.sys.app_channel()
}

pub async fn updates(hub: &AppState) -> Result<Value> {
    let ch = channel(hub);
    let current = hub.sys.os_version();
    // an installed update that waits for a restart: it and older releases are not offered
    let pending = hub.sys.update_pending();
    let newer = |v: &str| smhub_sys::updates::is_update(v, current.as_deref(), pending.as_deref());
    let cached = hub.sys.os_releases_cached().filter(|c| c.channel == ch);
    let releases: Vec<Value> = cached
        .as_ref()
        .map(|c| {
            c.releases
                .iter()
                .map(|r| {
                    json!({
                        "version": r.version,
                        "channel": if r.channel == "dev" { "dev" } else { "stable" },
                        "changelog": r.changelog,
                        "newer": newer(&r.version),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let update_available = releases.iter().any(|r| r["newer"].as_bool() == Some(true));
    let apps = crate::apps::list(hub).await?;
    let auto = hub.store.run(|db| db.page_setting("updates", "auto_update")).await?.is_some_and(|v| parse_bool(&v));
    Ok(json!({
        "os": {
            "current": current,
            "channel": ch,
            "releases": releases,
            "update_available": update_available,
            "restart_pending": pending,
            "checked_at": cached.as_ref().map(|c| rfc3339(c.checked_at)),
            "error": cached.as_ref().and_then(|c| c.error.clone()),
        },
        "apps": { "updates": apps["updates"] },
        "auto_update": auto,
    }))
}

pub async fn lte(hub: &AppState) -> Result<Value> {
    let page = hub.store.run(|db| db.page_settings("lte")).await?;
    let settings = json!({
        "apn": page.get("apn").cloned().unwrap_or_default(),
        "autostart": hub.sys.package_flag("lte", "autostart"),
        "led": !page.get("led_control").is_some_and(|v| parse_bool(v)),
    });
    let present = features(hub).await["lte"].as_bool().unwrap_or(false);
    if !present {
        return Ok(json!({ "present": false, "powered": false, "state": "absent", "usb_host_needed": false, "settings": settings }));
    }
    let usb_host = hub.sys.usb_role_now().unwrap_or_else(|| hub.sys.usb_mode()) == "host";
    let on_usb = hub.sys.modem_on_usb().await;
    if !on_usb {
        return Ok(json!({ "present": true, "powered": false, "state": "off", "usb_host_needed": !usb_host, "settings": settings }));
    }
    if let Some((at, v)) = lock(&hub.modem).clone() {
        if now_unix() - at < 20 {
            return Ok(v);
        }
    }
    let v = match hub.sys.modem_status().await {
        Ok(s) => {
            let state = match s.registered {
                Some(1) => "registered",
                Some(5) => "roaming",
                Some(3) => "denied",
                Some(2) | Some(0) => "searching",
                _ => "searching",
            };
            json!({
                "present": true, "powered": true, "state": state,
                "operator": s.operator, "technology": s.technology,
                "signal_dbm": s.signal_dbm, "signal_percent": s.signal_percent, "imei": s.imei,
                "usb_host_needed": false, "settings": settings,
            })
        }
        Err(e) => json!({ "present": true, "powered": true, "state": "error", "error": e.message(), "usb_host_needed": false, "settings": settings }),
    };
    *lock(&hub.modem) = Some((now_unix(), v.clone()));
    Ok(v)
}

/// The mode the last flash of radio `index` saved in the `radios` page (1.x's `mode{N}`, with its
/// `version{N}`), or `None` when the hub does not know what the radio runs.
pub fn saved_mode(page: &BTreeMap<String, String>, index: u8) -> Option<RadioMode> {
    let i = index.checked_sub(1)?;
    page.get(&format!("version{i}")).filter(|v| !v.is_empty())?;
    RadioMode::from_legacy_type(page.get(&format!("mode{i}"))?)
}

pub async fn radios(hub: &AppState) -> Result<Value> {
    let sys_v = system(hub).await?;
    let page = hub.store.run(|db| db.page_settings("radios")).await?;
    let model = hub.sys.model();
    let mut out = Vec::new();
    for slot in model.radios.iter() {
        if !sys_v["radios"].as_array().is_some_and(|a| a.iter().any(|r| r["index"] == slot.index)) {
            continue;
        }
        let i = slot.index - 1;
        let version = page.get(&format!("version{i}")).filter(|v| !v.is_empty()).cloned();
        let ieee = page.get(&format!("ieee{i}")).filter(|v| !v.is_empty()).cloned();
        let firmware = match (&version, saved_mode(&page, slot.index)) {
            (Some(v), Some(m)) => json!({ "mode": m.as_str(), "version": v, "ieee": ieee }),
            _ => Value::Null,
        };
        let mut v = serde_json::to_value(slot)?;
        if let Some(o) = v.as_object_mut() {
            o.insert("modes".into(), json!(ModelInfo::modes_for(slot).iter().map(|m| m.as_str()).collect::<Vec<_>>()));
            o.insert("firmware".into(), firmware);
            o.insert("in_use_by".into(), json!(hub.sys.service_holding(&slot.port)));
        }
        out.push(v);
    }
    Ok(json!({ "radios": out }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hub under a fresh temp directory whose `gpioget` is this shell script (`$R` is the root).
    fn hub_with_gpioget(tag: &str, gpioget: &str) -> Result<(std::path::PathBuf, AppState)> {
        let root = std::env::temp_dir().join(format!("smhub-features-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin)?;
        crate::testing::script(&bin.join("gpioget"), &format!("#!/bin/sh\nR={}\n{gpioget}\n", root.display()))?;
        let up = smhub_store::Upgrade { zigbee_adapter: "zstack", rtos_key: "" };
        let store = smhub_store::Store::open(&root.join("backend.db"), &root.join("smhubd.db"), &up)?;
        let sys = std::sync::Arc::new(smhub_sys::Sys::new(&root, Some(bin.as_path())));
        let hub = crate::state::Hub::new(sys, store, crate::state::Config { version: "test".into(), upload_dir: root.join("up") });
        Ok((root, hub))
    }

    /// `core_version` is the installed package's version, as the file says it at that moment.
    #[tokio::test]
    async fn the_version_is_the_installed_packages() -> Result<()> {
        let (root, hub) = hub_with_gpioget("version", "echo 0")?;
        let info = root.join("var/lib/opkg/info");
        let file = info.join("smhub-services.control");
        let shown = async || Ok::<_, Error>(system(&hub).await?["core_version"].clone());
        assert_eq!(shown().await?, json!("test"), "no package: the program's own version");
        std::fs::create_dir_all(&info)?;
        std::fs::write(&file, "Package: smhub-services\nVersion: 2.2.1-1\nArchitecture: riscv64\n")?;
        assert_eq!(shown().await?, json!("2.2.1-1"));
        // opkg puts the next one there while the daemon runs
        std::fs::write(&file, "Package: smhub-services\nVersion: 2.2.1-2\nArchitecture: riscv64\n")?;
        assert_eq!(shown().await?, json!("2.2.1-2"), "the file as it is now");
        for (what, text) in [("empty", ""), ("no Version line", "Package: smhub-services\n"), ("no version in it", "Version: \n"), ("half written", "Package: smhub-services\nVersion: 2.2.1-")] {
            std::fs::write(&file, text)?;
            assert_eq!(shown().await?, json!("test"), "{what}");
        }
        std::fs::remove_file(&file)?;
        std::fs::create_dir(&file)?;
        assert_eq!(shown().await?, json!("test"), "cannot be read");
        // the UI's package by the same rules, but without a version of its own to fall back on
        assert_eq!(system(&hub).await?["ui_version"], Value::Null);
        std::fs::write(info.join("smhub-ui.control"), "Package: smhub-ui\nVersion: 2.2.1-2\n")?;
        assert_eq!(system(&hub).await?["ui_version"], json!("2.2.1-2"));
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    /// A line answers "busy" while another `gpioget` holds it: two requests at once must not
    /// leave one of them with a module that is fitted reported as missing.
    #[tokio::test]
    async fn two_requests_at_once_read_the_lines_one_after_the_other() -> Result<()> {
        let busy = "if mkdir \"$R/gpio.lock\" 2>/dev/null; then sleep 0.2; echo 1; rmdir \"$R/gpio.lock\"; else echo busy >&2; exit 1; fi";
        let (root, hub) = hub_with_gpioget("busy", busy)?;
        let (a, b) = tokio::join!(features(&hub), features(&hub));
        for v in [&a, &b] {
            assert_eq!((v["lte"].as_bool(), v["zwave"].as_bool(), v["poe"].as_bool()), (Some(true), Some(true), Some(true)));
        }
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[tokio::test]
    async fn a_line_that_cannot_be_read_keeps_the_last_state_and_is_read_again_soon() -> Result<()> {
        let (root, hub) = hub_with_gpioget("retry", "[ -e \"$R/gpio.fail\" ] && exit 1; echo 1")?;
        let age = |hub: &AppState| lock(&hub.features).as_ref().map(|(at, _)| now_unix() - at);
        let expire = |hub: &AppState| {
            if let Some((at, _)) = lock(&hub.features).as_mut() {
                *at = now_unix() - FEATURES_KEEP_S - 1;
            }
        };
        // nothing known yet and the lines cannot be read: not fitted for now, read again soon
        std::fs::write(root.join("gpio.fail"), "")?;
        assert_eq!(features(&hub).await["poe"].as_bool(), Some(false));
        assert!(age(&hub).is_some_and(|a| a >= FEATURES_KEEP_S - FEATURES_RETRY_S));
        // read: fitted, kept for the full time
        std::fs::remove_file(root.join("gpio.fail"))?;
        expire(&hub);
        assert_eq!(features(&hub).await["poe"].as_bool(), Some(true));
        assert!(age(&hub).is_some_and(|a| a < 5));
        // a later read fails: the module stays as last seen, and the lines are read again soon
        std::fs::write(root.join("gpio.fail"), "")?;
        expire(&hub);
        let v = features(&hub).await;
        assert_eq!((v["lte"].as_bool(), v["zwave"].as_bool(), v["poe"].as_bool()), (Some(true), Some(true), Some(true)));
        assert!(age(&hub).is_some_and(|a| a >= FEATURES_KEEP_S - FEATURES_RETRY_S));
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }
}
