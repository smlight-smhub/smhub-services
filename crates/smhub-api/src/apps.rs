//! Apps: the store, each app's state and settings form, and the sync between opkg, the
//! database rows the old backend used, and the apps' config files (reference §1.6, §3).

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use serde_json::{Map, Value, json};
use smhub_model::{Error, Result};
use smhub_store::{AppRow, AppUpdate, ConfigSettingRow, ConfigSourceRow, parse_bool};
use smhub_sys::appconfig::{Setting, Source};
use smhub_sys::packages::{Package, check_package, compare_versions};
use smhub_sys::services::{Snapshot, service_for_package};
use smhub_sys::stunnel::WebApp;

use crate::state::AppState;

/// Packages that are part of the hub itself: shown, never removable from the UI.
pub const SYSTEM_PACKAGES: &[&str] =
    &["smhub-services", "smhub-ui", "smhub-broker", "smhub-os-base", "nodejs", "python3", "libopenssl-abi", "esphome-bin", "uv"];

/// Built-in config sources the old backend registered at every start (its `system_schema.json`).
fn system_registry() -> (Vec<ConfigSourceRow>, Vec<ConfigSettingRow>) {
    let src = |name: &str, provider: &str, path: &str, params: Option<Value>| ConfigSourceRow {
        name: name.into(),
        provider: provider.into(),
        path: path.into(),
        params,
        app_id: None,
    };
    let sources = vec![
        src("mosquitto", "flat", "/etc/mosquitto/mosquitto.conf", Some(json!({"comment_prefixes": ["#"]}))),
        src("hostname", "single", "/etc/hostname", None),
        src("timezone", "single", "/etc/timezone", None),
        src("usb_mode", "single", "/etc/usb_mode", None),
    ];
    let set = |name: &str, source: &str, path: &str, v: &str| ConfigSettingRow {
        name: name.into(),
        source_name: source.into(),
        path: path.into(),
        value: Some(v.into()),
        app_id: None,
    };
    let settings = vec![
        set("hostname", "hostname", "hostname", "smhub"),
        set("timezone", "timezone", "timezone", "UTC"),
        set("usb_mode", "usb_mode", "usb_mode", "device"),
        set("listener_port", "mosquitto", "listener", "1883"),
        set("bind_interface", "mosquitto", "bind_interface", "localhost"),
        set("persistence_file", "mosquitto", "persistence_file", "mosquitto.db"),
        set("persistence_location", "mosquitto", "persistence_location", "/var/lib/mosquitto/"),
        set("log_dest", "mosquitto", "log_dest", "file /var/log/mosquitto.log"),
        set("password_file", "mosquitto", "password_file", "/var/lib/mosquitto/passwd"),
        set("allow_anonymous", "mosquitto", "allow_anonymous", "true"),
        set("remote_connection", "mosquitto", "connection", ""),
        set("remote_address", "mosquitto", "address", ""),
        set("remote_username", "mosquitto", "remote_username", ""),
        set("remote_password", "mosquitto", "remote_password", ""),
        set("clean_session", "mosquitto", "cleansession", "true"),
        set("bridge_topic", "mosquitto", "topic", ""),
    ];
    (sources, settings)
}

/// A default value the way the old startup sync stored it (raw JSON bound to TEXT).
fn default_text(v: &Value) -> String {
    match v {
        Value::Bool(b) => if *b { "1".into() } else { "0".into() },
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

/// A saved value the way the old settings route stored it (Python `str()`).
fn saved_text(v: &Value) -> String {
    match v {
        Value::Bool(b) => if *b { "True".into() } else { "False".into() },
        Value::String(s) => s.clone(),
        Value::Null => "None".into(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

fn schema_config(schema: &Value) -> Map<String, Value> {
    schema.get("config").and_then(Value::as_object).cloned().unwrap_or_default()
}

fn int_of(v: Option<&Value>) -> Option<i64> {
    v.and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
}

/// How long to wait for opkg to finish writing its list of installed packages.
pub const OPKG_WRITES: Duration = Duration::from_secs(10);

/// Bring the database rows in line with the installed packages (old startup steps 4.1–4.7).
/// With `only`, just that package. Skipped when nothing changed since the last run. Answers the
/// installed packages it worked with; while opkg's list is not known, nothing is changed.
pub async fn sync(hub: &AppState, only: Option<String>) -> Result<BTreeMap<String, String>> {
    let sys = hub.sys.clone();
    let Some(installed) = sys.installed_packages_known(OPKG_WRITES).await else {
        return Err(Error::Unavailable("opkg's list of installed packages is not complete".into()));
    };
    let seen = installed.clone();
    let packages = sys.packages();
    let mut schemas: BTreeMap<String, Value> = BTreeMap::new();
    for p in installed.keys() {
        if let Some(s) = sys.package_schema(p) {
            schemas.insert(p.clone(), s);
        }
    }
    let mut autostart: BTreeMap<String, bool> = BTreeMap::new();
    for p in installed.keys() {
        autostart.insert(p.clone(), sys.package_autostart(p));
    }
    let fingerprint = {
        let mut f = String::new();
        for (k, v) in &installed {
            f.push_str(&format!("{k}={v};"));
        }
        for (k, s) in &schemas {
            f.push_str(&format!("{k}:{};", s.to_string().len()));
        }
        f.push_str(&format!("{};{}", packages.len(), hub.cfg.version));
        f
    };
    let model = sys.model().clone();
    let usb_ports = sys.usb_serial_ports();
    let (sys_sources, sys_settings) = system_registry();
    let is_nano = model.model.starts_with("nano");
    let model_name = model.model.clone();
    // (app, app id, database corrected) for the Nano serial port check of the config files
    let serial_apps: Vec<(String, i64, bool)> = hub.store
        .run(move |db| {
            let mut serial_apps = Vec::new();
            if only.is_none() && db.meta("apps_fingerprint")?.as_deref() == Some(fingerprint.as_str()) {
                return Ok(serial_apps);
            }
            // like the old backend: a row for every package in the feed indexes, none for
            // packages that are only installed (OS packages, files installed by hand)
            let all: Vec<(String, Option<String>, String)> =
                packages.iter().map(|p| (p.package.clone(), p.description.clone(), p.latest_version.clone())).collect();
            for (name, desc, ver) in &all {
                if only.as_ref().is_some_and(|o| o != name) {
                    continue;
                }
                let is_inst = installed.contains_key(name);
                let row = match db.app(name)? {
                    Some(r) => {
                        if r.installed != is_inst {
                            db.update_app(name, &AppUpdate { installed: Some(is_inst), ..Default::default() })?;
                        }
                        r
                    }
                    None => db.create_app(name, desc.as_deref(), ver, is_inst)?,
                };
                if !is_inst {
                    continue;
                }
                let mut u = AppUpdate::default();
                if let Some(a) = autostart.get(name) {
                    if *a != row.start_at_boot {
                        u.start_at_boot = Some(*a);
                    }
                }
                let Some(schema) = schemas.get(name) else {
                    db.update_app(name, &u)?;
                    continue;
                };
                if let Some(port) = int_of(schema.pointer("/system/iframe_port/default")) {
                    if row.iframe_port != Some(port) {
                        u.iframe_port = Some(Some(port));
                    }
                }
                if let Some(s) = schema.pointer("/system/service/default").and_then(Value::as_bool) {
                    if s != row.is_service {
                        u.is_service = Some(s);
                    }
                }
                db.update_app(name, &u)?;
                let config = schema_config(schema);
                let defaults: Vec<(String, String)> = config
                    .iter()
                    .filter(|(_, v)| v.get("toggle").is_none() || v.get("default").is_some() || v.get("type").and_then(Value::as_str) != Some("separator"))
                    .map(|(k, v)| (k.clone(), v.get("default").map(default_text).unwrap_or_default()))
                    .collect();
                db.add_missing_app_settings(row.id, &defaults)?;
                if let Some(srcs) = schema.pointer("/system/config_sources").and_then(Value::as_array) {
                    for s in srcs {
                        let Some(n) = s.get("name").and_then(Value::as_str) else { continue };
                        db.upsert_config_source(&ConfigSourceRow {
                            name: n.to_owned(),
                            provider: s.get("provider").and_then(Value::as_str).unwrap_or("json").to_owned(),
                            path: s.get("path").and_then(Value::as_str).unwrap_or("").to_owned(),
                            params: s.get("params").cloned().filter(|p| !p.is_null()),
                            app_id: Some(row.id),
                        })?;
                    }
                }
                for (k, v) in &config {
                    let source = v.get("source").and_then(Value::as_str).unwrap_or(name).to_owned();
                    if let Some(path) = v.get("path").and_then(Value::as_str) {
                        let value = v.get("value").or_else(|| v.get("default")).map(default_text);
                        db.upsert_config_setting(&ConfigSettingRow { name: k.clone(), source_name: source.clone(), path: path.into(), value, app_id: Some(row.id) })?;
                    }
                    if let Some(t) = v.get("toggle").filter(|t| t.is_object()) {
                        if let (Some(field), Some(path)) = (t.get("field").and_then(Value::as_str), t.get("path").and_then(Value::as_str)) {
                            let value = v.get("value").or_else(|| v.get("default")).or_else(|| t.get("default")).map(default_text);
                            db.upsert_config_setting(&ConfigSettingRow { name: field.into(), source_name: source.clone(), path: path.into(), value, app_id: Some(row.id) })?;
                        }
                    }
                }
                if (name == "zigbee2mqtt" || name == "openthread") && is_nano {
                    // like the old backend: the app's setting, its registry rows and (after the
                    // database) its config file
                    let mut fixed = false;
                    let s = db.app_settings(row.id)?;
                    if s.get("serial_port").is_some_and(|p| serial_port_bad(p, &model.model)) {
                        db.save_app_settings(row.id, &[("serial_port".into(), NANO_SERIAL_PORT.into())])?;
                        fixed = true;
                    }
                    for c in db.config_settings()? {
                        if c.app_id == Some(row.id) && c.name == "serial_port" && c.value.as_deref().is_some_and(|p| serial_port_bad(p, &model.model)) {
                            db.upsert_config_setting(&ConfigSettingRow { value: Some(NANO_SERIAL_PORT.into()), ..c })?;
                            fixed = true;
                        }
                    }
                    serial_apps.push((name.clone(), row.id, fixed));
                }
                let _ = &usb_ports;
            }
            // a package that no feed lists any more is not in the loop above: once it is removed
            // its row must not stay "installed" (it would keep its HTTPS entry)
            for r in db.apps()? {
                if r.installed && !installed.contains_key(&r.key) && only.as_ref().is_none_or(|o| *o == r.key) {
                    db.update_app(&r.key, &AppUpdate { installed: Some(false), ..Default::default() })?;
                }
            }
            if only.is_none() {
                for s in &sys_sources {
                    db.upsert_config_source(s)?;
                }
                for s in &sys_settings {
                    db.upsert_config_setting(s)?;
                }
                db.set_meta("apps_fingerprint", &fingerprint)?;
            }
            Ok(serial_apps)
        })
        .await?;
    for (name, id, db_fixed) in serial_apps {
        let registry = registry_for(hub, &name, id).await?;
        if let Err(e) = fix_serial_port_file(&hub.sys, &model_name, &registry, db_fixed) {
            tracing::warn!("{name}: could not correct serial_port in its config file: {e}");
        }
    }
    Ok(seen)
}

/// Once per hub, at start: a broker that 1.x left so that nobody can connect serves the hub's own
/// apps again (`Sys::repair_mqtt`, D53). Only once, because "ask for a password" may also be
/// chosen here before the first account is added.
pub async fn repair_broker(hub: &AppState) -> Result<()> {
    const DONE: &str = "mqtt_checked";
    let (done, page) = hub.store.run(|db| Ok((db.meta(DONE)?, db.page_settings("mqtt")?))).await?;
    if done.is_some() {
        return Ok(());
    }
    if let Some(saved) = hub.sys.repair_mqtt(&page).await? {
        tracing::info!("the MQTT broker asked for a password and had no accounts; it now serves the hub's own apps without one");
        hub.store.run(move |db| db.save_page_settings("mqtt", "Mosquitto MQTT Broker", &saved)).await?;
    }
    hub.store.run(|db| db.set_meta(DONE, "1")).await
}

/// At start: give back the apps' settings files that 2.0.3 left to root when it saved them, so the
/// app can read its file at its next start.
pub async fn repair_config_owners(hub: &AppState) -> Result<()> {
    let sources = hub.store.run(|db| db.config_sources()).await?;
    for s in sources.into_iter().filter(|s| s.app_id.is_some()) {
        let src = Source { name: s.name, provider: s.provider, path: s.path, params: s.params };
        match hub.sys.repair_config_owner(&src) {
            Ok(true) => tracing::info!("{}: {} given back to its folder's owner", src.name, src.path),
            Ok(false) => {}
            Err(e) => tracing::warn!("{}: {e}", src.name),
        }
    }
    Ok(())
}

/// The serial port a Nano's apps fall back to.
const NANO_SERIAL_PORT: &str = "/dev/ttyS1";

/// Whether a serial port is not usable on this Nano model (old `_serial_port_needs_correction`):
/// the internal ports are /dev/ttyS1 (and /dev/ttyS2 on a NanoMR); USB adapters are fine.
fn serial_port_bad(port: &str, model: &str) -> bool {
    if port.starts_with("/dev/ttyS") {
        if model.starts_with("nanomr") { port != "/dev/ttyS1" && port != "/dev/ttyS2" } else { port != NANO_SERIAL_PORT }
    } else {
        !(port.starts_with("/dev/ttyUSB") || port.starts_with("/dev/serial/by-id/"))
    }
}

/// Put the Nano serial port into the app's existing config files where they hold one that is not
/// usable, or none after the database was corrected (old provider repair). A valid port stays; a
/// missing file is left for the app to create. Returns whether a file was written.
fn fix_serial_port_file(sys: &smhub_sys::Sys, model: &str, registry: &[(Source, Vec<Setting>)], db_fixed: bool) -> Result<bool> {
    let mut wrote = false;
    for (src, sets) in registry {
        if !sets.iter().any(|s| s.name == "serial_port") || !sys.p(&src.path).is_file() {
            continue; // no file yet: the app writes its own defaults at first start
        }
        let current = sys.read_config(src, sets).remove("serial_port");
        let write = match current.as_ref() {
            Some(Value::String(p)) => serial_port_bad(p, model),
            Some(_) => true,
            None => db_fixed,
        };
        if write {
            sys.write_config(src, sets, &[("serial_port".into(), Value::String(NANO_SERIAL_PORT.into()))])?;
            wrote = true;
        }
    }
    Ok(wrote)
}

/// Bring stunnel's entries in line with the apps.
pub async fn sync_stunnel(hub: &AppState) -> Result<bool> {
    let rows = hub.store.run(|db| db.apps()).await?;
    let apps: Vec<WebApp> = rows
        .iter()
        .filter_map(|r| {
            let port = u32::try_from(r.iframe_port?).ok()?;
            Some(WebApp { key: r.key.clone(), port, installed: r.installed })
        })
        .collect();
    hub.sys.sync_stunnel(&apps).await
}

/// Data each listing needs once.
pub(crate) struct Ctx {
    pub(crate) packages: Vec<Package>,
    rows: BTreeMap<String, AppRow>,
    services: Snapshot,
    https: BTreeMap<String, u32>,
    /// `None` when the OS does not say its version: no app counts as needing a newer one.
    os_version: Option<String>,
}

pub(crate) async fn ctx(hub: &AppState) -> Result<Ctx> {
    let rows = hub.store.run(|db| db.apps()).await?;
    Ok(Ctx {
        packages: hub.sys.packages(),
        rows: rows.into_iter().map(|r| (r.key.clone(), r)).collect(),
        services: hub.sys.services().await,
        https: hub.sys.https_ports(),
        os_version: hub.sys.os_version(),
    })
}

fn web_of(c: &Ctx, name: &str, schema: Option<&Value>) -> Value {
    let port = c
        .rows
        .get(name)
        .and_then(|r| r.iframe_port)
        .or_else(|| schema.and_then(|s| int_of(s.pointer("/system/iframe_port/default"))))
        .filter(|p| *p > 0);
    match port {
        Some(p) => json!({ "port": p, "https_port": c.https.get(name) }),
        None => Value::Null,
    }
}

/// A feed's `Homepage:` only when it is an `http:` or `https:` address with a host: anything
/// else (`javascript:`, `data:`, a bare word) never reaches a link in the UI.
fn web_link(s: &str) -> Option<String> {
    let s = s.trim();
    let lower = s.get(..8).unwrap_or(s).to_ascii_lowercase();
    let rest = if lower.starts_with("https://") {
        &s[8..]
    } else if lower.starts_with("http://") {
        &s[7..]
    } else {
        return None;
    };
    let host_ok = rest.split(['/', '?', '#']).next().is_some_and(|h| !h.is_empty() && !h.contains('@'));
    let clean = s.len() <= 2048 && !s.chars().any(|c| c.is_whitespace() || c.is_control() || c == '"' || c == '<' || c == '>');
    (host_ok && clean).then(|| s.to_owned())
}

/// Whether the OS is new enough for a package, ordered as opkg orders versions, because opkg has
/// the last word (`Depends: smhub-os-base (>= 1.0.3)`): to it, the test version `1.0.3.dev3`
/// comes after `1.0.3` and will do. An OS that does not say its version fits everything.
fn fits_os(os_version: Option<&str>, p: &Package) -> bool {
    match (os_version, p.required_os.as_deref()) {
        (Some(v), Some(r)) => compare_versions(v, r) >= 0,
        _ => true,
    }
}

/// The OS version an app's newest version needs, when this hub's is older. opkg would answer
/// "No packages installed or removed" and exit 0, which says nothing to anybody.
pub fn needs_os(hub: &AppState, name: &str) -> Option<String> {
    let p = hub.sys.package(name)?;
    if fits_os(hub.sys.os_version().as_deref(), &p) { None } else { p.required_os }
}

pub(crate) fn summary(hub: &AppState, c: &Ctx, p: &Package) -> Value {
    let schema = if p.version.is_some() { hub.sys.package_schema(&p.package) } else { None };
    let row = c.rows.get(&p.package);
    let is_service = row.map(|r| r.is_service).unwrap_or(false)
        || schema.as_ref().and_then(|s| s.pointer("/system/service/default")).and_then(Value::as_bool).unwrap_or(false);
    let svc = service_for_package(schema.as_ref(), &p.package);
    let state = if p.version.is_some() && is_service {
        Some(c.services.get(&svc).map_or("stopped", |s| s.as_str()))
    } else {
        None
    };
    let update = p.version.as_deref().is_some_and(|v| compare_versions(&p.latest_version, v) > 0);
    let compatible = fits_os(c.os_version.as_deref(), p);
    let icon = (p.version.is_some() && hub.sys.package_icon(&p.package, "icon").is_some()).then(|| format!("/api/v2/apps/{}/icon", p.package));
    json!({
        "name": p.package,
        "description": p.description,
        "section": if p.feed == "community" { Some("community".to_owned()) } else { p.section.clone() },
        "installed": p.version.is_some(),
        "installed_version": p.version,
        "latest_version": p.latest_version,
        "update_available": update,
        "state": state,
        "is_service": is_service,
        "service": is_service.then_some(&svc),
        "autostart": p.version.is_some() && hub.sys.package_autostart(&p.package),
        "sidebar": row.map(|r| r.show_in_sidebar).unwrap_or(true),
        "web": web_of(c, &p.package, schema.as_ref()),
        "icon": icon,
        "homepage": p.homepage.as_deref().and_then(web_link),
        "size": p.size,
        "required_os": p.required_os,
        "compatible": compatible,
        "system": SYSTEM_PACKAGES.contains(&p.package.as_str()),
        "descriptions": descriptions(schema.as_ref()),
    })
}

/// The description in other languages, from the package: `translations.<language>.description`.
fn descriptions(schema: Option<&Value>) -> Map<String, Value> {
    let all = schema.and_then(|s| s.get("translations")).and_then(Value::as_object);
    all.into_iter().flatten().filter_map(|(k, t)| Some((k.clone(), t.get("description").filter(|d| d.is_string())?.clone()))).collect()
}

/// The `apps` resource.
pub async fn list(hub: &AppState) -> Result<Value> {
    let c = ctx(hub).await?;
    let mut apps: Vec<Value> = c.packages.iter().map(|p| summary(hub, &c, p)).collect();
    let installed = hub.sys.installed_packages();
    for (name, ver) in &installed {
        if !c.packages.iter().any(|p| &p.package == name) {
            let p = Package {
                package: name.clone(),
                latest_version: ver.clone(),
                version: Some(ver.clone()),
                description: None,
                depends: None,
                size: None,
                required_os: None,
                section: None,
                homepage: None,
                feed: String::new(),
            };
            apps.push(summary(hub, &c, &p));
        }
    }
    // an update that needs a newer OS is shown with its reason, but is none the user can install
    let updates = apps.iter().filter(|a| a["update_available"].as_bool() == Some(true) && a["compatible"].as_bool() == Some(true)).count();
    Ok(json!({
        "apps": apps,
        "channel": hub.sys.app_channel(),
        "updates": updates,
        "refreshed_at": hub.sys.lists_refreshed().map(smhub_model::time::rfc3339_system),
    }))
}

fn field_type(t: &str) -> &'static str {
    match t {
        "boolean" | "bool" => "boolean",
        "integer" | "int" => "integer",
        "number" | "float" => "number",
        "enum" | "select" => "enum",
        "password" | "secret" => "password",
        "separator" => "separator",
        "text-list" | "list" | "array" | "address-list" => "list",
        _ => "text",
    }
}

fn options_of(v: &Value) -> Vec<Value> {
    let raw = v.get("options").or_else(|| v.get("enum")).and_then(Value::as_array).cloned().unwrap_or_default();
    raw.into_iter()
        .map(|o| match o {
            Value::Object(m) if m.contains_key("value") => Value::Object(m),
            other => json!({ "value": other }),
        })
        .collect()
}

/// The regions Z-Wave JS UI offers, with the numbers it stores for them (Z-Wave JS's `RFRegion`).
const ZWAVE_REGIONS: [(i64, &str); 10] = [
    (0, "Europe"),
    (1, "USA"),
    (2, "Australia/New Zealand"),
    (3, "Hong Kong"),
    (5, "India"),
    (6, "Israel"),
    (7, "Russia"),
    (8, "China"),
    (32, "Japan"),
    (33, "Korea"),
];

/// The settings form from a package's schema, in order, with the serial-port list patched in
/// for Zigbee2MQTT and OpenThread (old `get_hotpatched_schema`), and the region's numbers for
/// Z-Wave JS UI.
pub fn form(name: &str, schema: &Value, model: &str, usb_ports: &[String]) -> Vec<Value> {
    let mut out = Vec::new();
    for (key, v) in schema_config(schema) {
        let mut t = field_type(v.get("type").and_then(Value::as_str).unwrap_or("text"));
        let mut options = options_of(&v);
        let mut default = v.get("default").cloned();
        if key == "serial_port" && (name == "zigbee2mqtt" || name == "openthread") {
            t = "enum";
            let internal: Vec<&str> = if model.starts_with("nano") && !model.starts_with("nanomr") {
                default = Some(json!("/dev/ttyS1"));
                vec!["/dev/ttyS1"]
            } else {
                vec!["/dev/ttyS1", "/dev/ttyS2"]
            };
            let mut seen = BTreeSet::new();
            options = internal
                .into_iter()
                .map(str::to_owned)
                .chain(usb_ports.iter().cloned())
                .filter(|p| seen.insert(p.clone()))
                .map(|p| json!({ "value": p }))
                .collect();
        }
        // the package lists the regions by name only, but the app reads a number and ignores a name
        if name == "zwavejsui" && key == "region" && options.iter().all(|o| o["value"].is_string()) {
            options = ZWAVE_REGIONS.iter().map(|(n, label)| json!({ "value": n, "label": label })).collect();
        }
        let mut f = json!({ "key": key, "type": t });
        let obj = f.as_object_mut().map(std::mem::take).unwrap_or_default();
        let mut obj = obj;
        if let Some(d) = default {
            obj.insert("default".into(), d);
        }
        if !options.is_empty() {
            obj.insert("options".into(), Value::Array(options));
        }
        for k in ["min", "max", "pattern", "required", "label"] {
            if let Some(x) = v.get(k) {
                obj.insert(k.into(), x.clone());
            }
        }
        // hints the old form honoured: shown or checked by the UI; the length also here
        for (from, to) in [("placeholder", "placeholder"), ("pattern_message", "pattern_message"), ("hiddenBy", "hidden_by")] {
            if let Some(x) = v.get(from).filter(|x| x.is_string()) {
                obj.insert(to.into(), x.clone());
            }
        }
        if let Some(n) = int_of(v.get("maxLength")).filter(|n| *n > 0) {
            obj.insert("max_length".into(), Value::from(n));
        }
        if let Some(d) = v.get("data_description").or_else(|| v.get("description")) {
            obj.insert("description".into(), d.clone());
        }
        if let Some(adv) = v.get("advanced").and_then(Value::as_bool) {
            obj.insert("advanced".into(), Value::Bool(adv));
        }
        // `read-only` in the package schema (app-builder `docs/schema-json.md`); the old UI
        // disabled such fields, for example Z-Wave JS UI's security keys.
        if v.get("read-only").and_then(Value::as_bool) == Some(true) {
            obj.insert("read_only".into(), Value::Bool(true));
        }
        if let Some(tg) = v.get("toggle").filter(|t| t.is_object()) {
            obj.insert("toggle".into(), json!({ "field": tg.get("field"), "default": tg.get("default").and_then(Value::as_bool).unwrap_or(false) }));
        }
        f = Value::Object(obj);
        out.push(f);
    }
    out
}

fn parse_text_list(s: &str) -> Value {
    let t = s.trim();
    if t.is_empty() {
        return json!([]);
    }
    if let Ok(v @ Value::Array(_)) = serde_json::from_str::<Value>(t) {
        return v;
    }
    if t.starts_with('[') {
        let fixed = t.replace('\'', "\"");
        if let Ok(v @ Value::Array(_)) = serde_json::from_str::<Value>(&fixed) {
            return v;
        }
    }
    json!([t])
}

/// A stored text value as the form's type.
fn typed(t: &str, s: &str, options: Option<&Value>) -> Value {
    match t {
        "boolean" => Value::Bool(parse_bool(s)),
        "integer" => s.trim().parse::<i64>().map(Value::from).unwrap_or(Value::Null),
        "number" => s.trim().parse::<f64>().map(Value::from).unwrap_or(Value::Null),
        "list" => parse_text_list(s),
        "enum" => {
            let numeric = options.and_then(Value::as_array).is_some_and(|o| o.iter().all(|x| x["value"].is_number()));
            if numeric { s.trim().parse::<f64>().map(|n| if n.fract() == 0.0 { Value::from(n as i64) } else { Value::from(n) }).unwrap_or(Value::Null) } else { Value::String(s.to_owned()) }
        }
        _ => if s == "None" { Value::String(String::new()) } else { Value::String(s.to_owned()) },
    }
}

/// Coerce a JSON value from the UI to the form's type, or explain why not.
fn coerce(field: &Value, v: &Value) -> Result<Value> {
    let key = field["key"].as_str().unwrap_or("");
    let t = field["type"].as_str().unwrap_or("text");
    let bad = |m: &str| Error::invalid(key, m.to_owned());
    let num = |v: &Value| v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()));
    let out = match t {
        "boolean" => Value::Bool(v.as_bool().or_else(|| v.as_str().map(parse_bool)).ok_or_else(|| bad("must be on or off"))?),
        "integer" | "number" => {
            let n = num(v).ok_or_else(|| bad("must be a number"))?;
            if let Some(min) = field.get("min").and_then(Value::as_f64) {
                if n < min {
                    return Err(bad(&format!("must be at least {min}")));
                }
            }
            if let Some(max) = field.get("max").and_then(Value::as_f64) {
                if n > max {
                    return Err(bad(&format!("must be at most {max}")));
                }
            }
            if t == "integer" {
                if n.fract() != 0.0 {
                    return Err(bad("must be a whole number"));
                }
                Value::from(n as i64)
            } else {
                Value::from(n)
            }
        }
        "enum" => {
            let opts = field.get("options").and_then(Value::as_array).cloned().unwrap_or_default();
            let numeric = !opts.is_empty() && opts.iter().all(|o| o["value"].is_number());
            let val = if numeric { Value::from(num(v).ok_or_else(|| bad("must be one of the choices"))?) } else { Value::String(v.as_str().map_or_else(|| v.to_string(), str::to_owned)) };
            let allowed_extra = key == "serial_port";
            let matches = |o: &Value| o["value"] == val || (numeric && o["value"].as_f64() == val.as_f64());
            if !opts.is_empty() && !allowed_extra && !opts.iter().any(matches) {
                return Err(bad("must be one of the choices"));
            }
            if let Some(f) = val.as_f64().filter(|f| numeric && f.fract() == 0.0) { Value::from(f as i64) } else { val }
        }
        "list" => match v {
            Value::Array(a) => Value::Array(a.iter().map(|x| Value::String(x.as_str().map_or_else(|| x.to_string(), str::to_owned))).collect()),
            Value::String(s) if s.is_empty() => json!([]),
            Value::String(s) => json!([s]),
            _ => return Err(bad("must be a list")),
        },
        _ => {
            let s = match v {
                Value::String(s) => s.clone(),
                Value::Null => String::new(),
                other => other.to_string(),
            };
            if s.len() > 1024 || s.contains(['\n', '\r']) && t == "password" {
                return Err(bad("is too long or has line breaks"));
            }
            if let Some(max) = field.get("max_length").and_then(Value::as_u64) {
                if s.chars().count() as u64 > max {
                    return Err(bad(&format!("must be at most {max} characters")));
                }
            }
            Value::String(s)
        }
    };
    Ok(out)
}

async fn registry_for(hub: &AppState, name: &str, app_id: i64) -> Result<Vec<(Source, Vec<Setting>)>> {
    let n = name.to_owned();
    let (sources, settings) = hub.store.run(|db| Ok((db.config_sources()?, db.config_settings()?))).await?;
    let mut out = Vec::new();
    for s in sources.into_iter().filter(|s| s.app_id == Some(app_id) || s.name == n) {
        let sets: Vec<Setting> =
            settings.iter().filter(|x| x.source_name == s.name).map(|x| Setting { name: x.name.clone(), path: x.path.clone() }).collect();
        out.push((Source { name: s.name, provider: s.provider, path: s.path, params: s.params }, sets));
    }
    Ok(out)
}

/// One app with its form and current values.
pub async fn detail(hub: &AppState, name: &str) -> Result<Value> {
    check_package(name)?;
    let c = ctx(hub).await?;
    let pkg = c
        .packages
        .iter()
        .find(|p| p.package == name)
        .cloned()
        .or_else(|| {
            hub.sys.installed_packages().get(name).map(|v| Package {
                package: name.to_owned(),
                latest_version: v.clone(),
                version: Some(v.clone()),
                description: None,
                depends: None,
                size: None,
                required_os: None,
                section: None,
                homepage: None,
                feed: String::new(),
            })
        });
    let (pkg, found) = match pkg {
        Some(p) => (p, None),
        None => crate::community::look_up(hub, name).await?.map(|(p, a)| (p, Some(a))).ok_or_else(|| Error::not_found(format!("app {name}")))?,
    };
    let mut s = summary(hub, &c, &pkg);
    if pkg.feed == smhub_sys::community::FEED {
        crate::community::describe(hub, name, found.as_ref(), &mut s).await;
    }
    let schema = hub.sys.package_schema(name);
    let form = schema.as_ref().map(|sc| form(name, sc, &hub.sys.model().model, &hub.sys.usb_serial_ports())).unwrap_or_default();
    let mut values = Map::new();
    let mut secrets = Vec::new();
    if let (Some(row), true) = (c.rows.get(name), pkg.version.is_some()) {
        let id = row.id;
        let stored = hub.store.run(move |db| db.app_settings(id)).await?;
        let mut from_files: BTreeMap<String, Value> = BTreeMap::new();
        for (src, sets) in registry_for(hub, name, row.id).await? {
            from_files.extend(hub.sys.read_config(&src, &sets));
        }
        for f in &form {
            let key = f["key"].as_str().unwrap_or("");
            let t = f["type"].as_str().unwrap_or("text");
            if t == "separator" {
                if let Some(tf) = f.pointer("/toggle/field").and_then(Value::as_str) {
                    let v = from_files.get(tf).map(|v| Value::Bool(v.as_bool().unwrap_or_else(|| v.as_str().is_some_and(parse_bool))))
                        .or_else(|| stored.get(tf).map(|s| Value::Bool(parse_bool(s))))
                        .unwrap_or_else(|| f.pointer("/toggle/default").cloned().unwrap_or(Value::Bool(false)));
                    values.insert(tf.to_owned(), v);
                }
                continue;
            }
            let file_v = from_files.get(key).map(|v| match v {
                Value::String(s) => typed(t, s, f.get("options")),
                other if t == "list" && !other.is_array() => json!([other]),
                other => other.clone(),
            });
            let v = file_v
                .or_else(|| stored.get(key).map(|s| typed(t, s, f.get("options"))))
                .or_else(|| f.get("default").cloned())
                .unwrap_or(Value::Null);
            if t == "password" {
                if v.as_str().is_some_and(|s| !s.is_empty()) {
                    secrets.push(Value::String(key.to_owned()));
                }
                continue;
            }
            values.insert(key.to_owned(), v);
        }
    }
    let data_dirs = schema.as_ref().map(smhub_sys::backups::data_dirs).unwrap_or_default();
    let watchdog = schema.as_ref().and_then(|sc| sc.pointer("/system/watchdog")).map(|_| hub.sys.package_flag(name, "watchdog"));
    let can_reset = schema.as_ref().is_some_and(|sc| resettable(name, sc));
    // whether the app's web page answers yet: only here, never in the live list
    let web_port = s.pointer("/web/port").and_then(Value::as_u64).and_then(|p| u16::try_from(p).ok());
    let up = pkg.version.is_some() && (s["is_service"] != true || s["state"] == "started");
    let listening = match web_port {
        Some(p) if up => Some(hub.sys.port_listening(p).await),
        _ => None,
    };
    let mut extras = Vec::new();
    if name == "tailscale" {
        extras.push("tailscale");
    }
    if name == "openthread" {
        extras.push("thread");
    }
    if let Some(o) = s.as_object_mut() {
        o.insert("settings".into(), Value::Object(values));
        o.insert("secrets_set".into(), Value::Array(secrets));
        o.insert("form".into(), Value::Array(form));
        o.insert("translations".into(), schema.as_ref().and_then(|s| s.get("translations")).filter(|t| t.is_object()).cloned().unwrap_or_else(|| json!({})));
        o.insert("data_dirs".into(), json!(data_dirs));
        o.insert("watchdog".into(), json!(watchdog));
        o.insert("can_reset".into(), Value::Bool(can_reset && pkg.version.is_some()));
        o.insert("has_changelog".into(), Value::Bool(hub.sys.package_changelog(name).is_some()));
        o.insert("log".into(), json!(pkg.version.as_ref().map(|_| smhub_sys::logs::log_for_package(name))));
        o.insert("extras".into(), json!(extras));
        o.insert("listening".into(), json!(listening));
    }
    Ok(s)
}

/// Save settings: validate everything first, then the database (old text forms) and the app's
/// config files (typed values; an empty text removes the key).
pub async fn save_settings(hub: &AppState, name: &str, body: Map<String, Value>) -> Result<Value> {
    check_package(name)?;
    let schema = hub.sys.package_schema(name).ok_or_else(|| Error::not_found("this app has no settings"))?;
    let row = {
        let n = name.to_owned();
        hub.store.run(move |db| db.app(&n)).await?.filter(|r| r.installed).ok_or_else(|| Error::not_found("the app is not installed"))?
    };
    let fields = form(name, &schema, &hub.sys.model().model, &hub.sys.usb_serial_ports());
    let mut by_key: BTreeMap<String, Value> = BTreeMap::new();
    for f in &fields {
        if let Some(k) = f["key"].as_str() {
            by_key.insert(k.to_owned(), f.clone());
        }
        if let Some(tf) = f.pointer("/toggle/field").and_then(Value::as_str) {
            by_key.insert(tf.to_owned(), json!({ "key": tf, "type": "boolean", "read_only": f["read_only"] == true }));
        }
    }
    let mut typed_values: Vec<(String, Value)> = Vec::new();
    for (k, v) in &body {
        let f = by_key.get(k).ok_or_else(|| Error::invalid(k, "this app has no such setting"))?;
        // The app owns these values (Z-Wave network keys among them): the hub never writes them.
        if f["read_only"] == true {
            return Err(Error::invalid(k, "this setting is managed by the app and can't be changed here"));
        }
        if f["type"] == "separator" {
            continue;
        }
        if f["type"] == "password" && (v.is_null() || v.as_str() == Some("")) {
            continue;
        }
        // an optional number left empty: the stored value goes, the default applies again
        if (f["type"] == "integer" || f["type"] == "number") && f["required"] != true && (v.is_null() || v.as_str().is_some_and(|s| s.trim().is_empty())) {
            typed_values.push((k.clone(), Value::Null));
            continue;
        }
        typed_values.push((k.clone(), coerce(f, v)?));
    }
    let db_values: Vec<(String, String)> = typed_values
        .iter()
        .map(|(k, v)| {
            let text = match v {
                Value::Null => by_key.get(k).and_then(|f| f.get("default")).map(default_text).unwrap_or_default(),
                v if v.is_array() => v.to_string(),
                v => saved_text(v),
            };
            (k.clone(), text)
        })
        .collect();
    // in the app's files an empty value removes the key
    let typed_values: Vec<(String, Value)> =
        typed_values.into_iter().map(|(k, v)| if v.is_null() { (k, Value::String(String::new())) } else { (k, v) }).collect();
    let mut registry = registry_for(hub, name, row.id).await?;
    if registry.is_empty() {
        sync(hub, Some(name.to_owned())).await?;
        registry = registry_for(hub, name, row.id).await?;
    }
    // before anything is saved, so the database and the file say the same
    for (src, sets) in &registry {
        if let Some((k, _)) = typed_values.iter().find(|(k, v)| sets.iter().any(|s| &s.name == k) && !smhub_sys::appconfig::fits(&src.provider, v)) {
            return Err(Error::invalid(k, "must be on one line"));
        }
    }
    let id = row.id;
    hub.store.run(move |db| db.save_app_settings(id, &db_values)).await?;
    for (src, sets) in &registry {
        let mine: Vec<(String, Value)> = typed_values.iter().filter(|(k, _)| sets.iter().any(|s| &s.name == k)).cloned().collect();
        if !mine.is_empty() {
            hub.sys.write_config(src, sets, &mine)?;
        }
    }
    let svc = service_for_package(Some(&schema), name);
    let running = hub.sys.services().await.get(&svc).is_some_and(|s| *s == smhub_sys::services::State::Started);
    let detail = detail(hub, name).await?;
    Ok(json!({ "settings": detail["settings"], "restart_needed": running }))
}

/// Change autostart, watchdog and sidebar flags (flag files are read by OS scripts).
pub async fn set_flags(hub: &AppState, name: &str, autostart: Option<bool>, watchdog: Option<bool>, sidebar: Option<bool>) -> Result<()> {
    check_package(name)?;
    if let Some(a) = autostart {
        hub.sys.set_package_autostart(name, a).await?;
    }
    if let Some(w) = watchdog {
        hub.sys.set_package_flag(name, "watchdog", w)?;
    }
    let n = name.to_owned();
    hub.store
        .run(move |db| {
            if db.app(&n)?.is_none() {
                return Ok(());
            }
            db.update_app(&n, &AppUpdate { start_at_boot: autostart, watchdog, show_in_sidebar: sidebar, ..Default::default() })
        })
        .await?;
    hub.sys.services_changed();
    Ok(())
}

/// Start, stop or restart the app's service.
pub async fn service(hub: &AppState, name: &str, action: &str) -> Result<()> {
    check_package(name)?;
    let schema = hub.sys.package_schema(name);
    let svc = service_for_package(schema.as_ref(), name);
    hub.sys.service_action(&svc, action).await
}

/// Whether an app may be reset: its package asks for it (`system.config_reset.default: true`,
/// 1.x's rule; Zigbee2MQTT and Node-RED) and it is not part of the hub.
pub fn resettable(name: &str, schema: &Value) -> bool {
    !SYSTEM_PACKAGES.contains(&name) && schema.pointer("/system/config_reset/default").and_then(Value::as_bool) == Some(true)
}

/// Reset an app (old `reset_config`): its settings rows, its data folders and its post-install
/// script; the service is stopped and started around it if it ran. Only for apps whose package
/// asks for it ([`resettable`]); any other is refused before anything is stopped or deleted.
/// Whether the app starts with the hub is the user's choice, not a setting of the app: the
/// post-install script registers the service for boot again, so the choice is put back after it.
pub async fn reset(hub: &AppState, name: &str) -> Result<()> {
    check_package(name)?;
    if !hub.sys.installed_packages().contains_key(name) {
        return Err(Error::not_found("the app is not installed"));
    }
    let schema = hub.sys.package_schema(name).ok_or_else(|| Error::not_found("this app has no settings"))?;
    if !resettable(name, &schema) {
        return Err(Error::Forbidden("this app can't be reset".into()));
    }
    let svc = service_for_package(Some(&schema), name);
    let was_running = hub.sys.services().await.get(&svc).is_some_and(|s| *s == smhub_sys::services::State::Started);
    let at_boot = hub.sys.package_autostart(name);
    if was_running {
        let _ = hub.sys.service_action(&svc, "stop").await;
    }
    let n = name.to_owned();
    let adapter = hub.sys.model().zigbee_adapter().to_owned();
    hub.store
        .run(move |db| {
            if let Some(r) = db.app(&n)? {
                db.delete_app_settings(r.id)?;
                if n == "zigbee2mqtt" {
                    db.save_app_settings(r.id, &[("adapter".into(), adapter)])?;
                }
            }
            Ok(())
        })
        .await?;
    let result = async {
        let dirs = smhub_sys::backups::data_dirs(&schema);
        if !dirs.is_empty() {
            let sys = hub.sys.clone();
            // a large folder takes a while to delete: not on the async runtime
            tokio::task::spawn_blocking(move || sys.remove_data_dirs(&dirs)).await.map_err(|e| Error::internal(e.to_string()))??;
            let post = hub.sys.package_info_file(name, "postinst");
            if post.exists() {
                let out = hub.sys.exec(&post.to_string_lossy(), &[], std::time::Duration::from_secs(300)).await?;
                if !out.ok() {
                    return Err(Error::internal(format!("the app's setup script failed: {}", out.error_text())));
                }
            }
        }
        Ok(())
    }
    .await;
    if hub.sys.package_autostart(name) != at_boot {
        if let Err(e) = hub.sys.set_package_autostart(name, at_boot).await {
            tracing::warn!("app reset: cannot put back whether {name} starts with the hub: {e}");
        }
    }
    sync(hub, Some(name.to_owned())).await?;
    if was_running {
        let _ = hub.sys.service_action(&svc, "start").await;
    }
    result
}

/// What an install or upgrade is expected to change: (package, installed version, offered
/// version). `name` is the package of an install or upgrade; `None` means every update. A version
/// this OS is too old for is not expected: opkg leaves the package as it is.
pub fn offered(hub: &AppState, name: Option<&str>) -> Vec<(String, Option<String>, String)> {
    let mut out = Vec::new();
    let os = hub.sys.os_version();
    for p in hub.sys.packages().into_iter().filter(|p| fits_os(os.as_deref(), p)) {
        let wanted = match name {
            Some(n) => p.package == n,
            None => p.version.is_some(),
        };
        let newer = p.version.as_deref().is_none_or(|v| compare_versions(&p.latest_version, v) > 0);
        if wanted && newer {
            out.push((p.package, p.version, p.latest_version));
        }
    }
    out
}

/// After opkg answered success: every package it was to install or upgrade must have changed.
/// opkg exits 0 when it has nothing to do, for example when the offered version is not in any
/// feed it reads.
pub fn check_changed(installed: &BTreeMap<String, String>, offered: &[(String, Option<String>, String)]) -> Result<()> {
    let mut stuck = Vec::new();
    for (name, before, version) in offered {
        let now = installed.get(name);
        if now.is_none() || now == before.as_ref() {
            stuck.push(match before {
                Some(b) => format!("{name} is still at {b} (offered: {version})"),
                None => format!("{name} was not installed (offered: {version})"),
            });
        }
    }
    if stuck.is_empty() { Ok(()) } else { Err(Error::internal(format!("opkg reported success, but {}; see {}", stuck.join("; "), smhub_sys::packages::OPKG_LOG))) }
}

/// After opkg changed packages: rows, stunnel, and listeners.
pub async fn after_change(hub: &AppState, name: Option<&str>) {
    if let Err(e) = sync(hub, name.map(str::to_owned)).await {
        tracing::warn!("app sync: {e}");
    }
    if let Err(e) = sync(hub, None).await {
        tracing::warn!("app sync: {e}");
    }
    if let Err(e) = sync_stunnel(hub).await {
        tracing::warn!("stunnel: {e}");
    }
    hub.sys.services_changed();
    crate::hw::refresh(hub).await;
    hub.publish_later(&["apps", "services", "updates", "system"]);
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The firmware that needs OS 1.0.3 on an older hub: shown with its reason, not counted as
    /// an update, and "update all" does not fail over it. Versions compare as in opkg.
    #[tokio::test]
    async fn an_update_for_a_newer_os_is_not_promised() -> Result<()> {
        let (root, hub) = hub_with("needsos", &[("smhub-services", json!({})), ("zigbee2mqtt", json!({}))])?;
        std::fs::create_dir_all(root.join("var/lib/opkg/lists"))?;
        std::fs::create_dir_all(root.join("etc"))?;
        std::fs::write(
            root.join("var/lib/opkg/lists/smhub_core"),
            "Package: smhub-services\nVersion: 2.2.0-1\nRequired-OS-Version: 1.0.3\n\nPackage: zigbee2mqtt\nVersion: 2.0.0-1\nRequired-OS-Version: 1.0.0\n",
        )?;
        for (os, fits) in [("1.0.2", false), ("1.0.3.dev3", true), ("1.0.3", true), ("1.0.4", true)] {
            std::fs::write(root.join("etc/os-release"), format!("VERSION_ID={os}\n"))?;
            let v = list(&hub).await?;
            let app = v["apps"].as_array().and_then(|a| a.iter().find(|a| a["name"] == "smhub-services")).cloned().unwrap_or(Value::Null);
            assert_eq!((app["update_available"].as_bool(), app["compatible"].as_bool()), (Some(true), Some(fits)), "{os}");
            assert_eq!(v["updates"], json!(if fits { 2 } else { 1 }), "{os}");
            assert_eq!(needs_os(&hub, "smhub-services"), (!fits).then(|| "1.0.3".to_owned()), "{os}");
            let names: Vec<String> = offered(&hub, None).into_iter().map(|o| o.0).collect();
            assert_eq!(names.contains(&"smhub-services".to_owned()), fits, "{os}");
            assert!(names.contains(&"zigbee2mqtt".to_owned()), "{os}");
        }
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn read_only_reaches_the_form() {
        let schema = json!({ "config": {
            "enabled": { "type": "boolean", "default": true, "read-only": true, "path": "zwave.enabled" },
            "port": { "type": "string", "default": "/dev/ttyS3", "path": "zwave.port" },
            "S0_Legacy_key": { "type": "string", "default": "", "read-only": true, "path": "zwave.securityKeys.S0_Legacy" }
        }});
        let f = form("zwavejsui", &schema, "essential", &[]);
        let ro = |k: &str| f.iter().find(|x| x["key"] == k).map(|x| x["read_only"] == true);
        assert_eq!(ro("enabled"), Some(true));
        assert_eq!(ro("S0_Legacy_key"), Some(true));
        assert_eq!(ro("port"), Some(false));
    }

    /// Z-Wave JS UI's region is shown by name and saved as the number the app reads, also where a
    /// name was saved before, which the app ignores.
    #[tokio::test]
    async fn zwave_region_is_saved_as_the_apps_number() -> Result<()> {
        let schema = json!({
            "system": { "config_sources": [{ "name": "zwavejsui", "provider": "json", "path": "/opt/zwavejsui/.zwave-js-ui/settings.json" }] },
            "config": { "region": { "default": "", "type": "enum", "options": ["Europe", "USA", "N/A"], "path": "zwave.rf.region" } }
        });
        let (root, hub) = hub_with("zwave-region", &[("zwavejsui", schema)])?;
        std::fs::create_dir_all(root.join("var/lib/opkg/lists"))?;
        std::fs::write(root.join("var/lib/opkg/lists/feed"), "Package: zwavejsui\nVersion: 1.0.0-1\n")?;
        sync(&hub, Some("zwavejsui".into())).await?;
        let file = root.join("opt/zwavejsui/.zwave-js-ui/settings.json");
        std::fs::create_dir_all(file.parent().unwrap_or(&root))?;
        let region = || -> Value {
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            serde_json::from_str::<Value>(&text).unwrap_or_default().pointer("/zwave/rf/region").cloned().unwrap_or(Value::Null)
        };
        // a name from before: nothing is chosen, as for the app
        std::fs::write(&file, r#"{"zwave":{"port":"/dev/ttyS3","rf":{"region":"Europe"}}}"#)?;
        assert_eq!(detail(&hub, "zwavejsui").await?["settings"]["region"], Value::Null);
        // the app's own number
        std::fs::write(&file, r#"{"zwave":{"port":"/dev/ttyS3","rf":{"region":2}}}"#)?;
        let d = detail(&hub, "zwavejsui").await?;
        assert_eq!(d["settings"]["region"], json!(2));
        assert_eq!(d["form"][0]["options"][2], json!({ "value": 2, "label": "Australia/New Zealand" }));
        for n in [1, 0] {
            save_settings(&hub, "zwavejsui", json!({ "region": n }).as_object().cloned().unwrap_or_default()).await?;
            assert_eq!(region(), json!(n));
            assert_eq!(detail(&hub, "zwavejsui").await?["settings"]["region"], json!(n));
        }
        for bad in [json!("Europe"), json!(4), json!(255)] {
            assert!(save_settings(&hub, "zwavejsui", json!({ "region": bad }).as_object().cloned().unwrap_or_default()).await.is_err());
        }
        assert_eq!(region(), json!(0));
        // a package that brings the numbers itself is left as it is
        let own = json!({ "config": { "region": { "type": "enum", "options": [{ "value": 0, "label": "EU" }] } } });
        assert_eq!(form("zwavejsui", &own, "essential", &[])[0]["options"], json!([{ "value": 0, "label": "EU" }]));
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    /// A hub under a fresh temp directory with these installed packages (name, schema).
    fn hub_with(tag: &str, pkgs: &[(&str, Value)]) -> Result<(std::path::PathBuf, AppState)> {
        hub_in(tag, pkgs, false)
    }

    /// The same; with `stand_ins` the hub looks for OS commands in `<root>/bin` first.
    pub(crate) fn hub_in(tag: &str, pkgs: &[(&str, Value)], stand_ins: bool) -> Result<(std::path::PathBuf, AppState)> {
        let root = std::env::temp_dir().join(format!("smhub-apps-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let info = root.join("var/lib/opkg/info");
        std::fs::create_dir_all(&info)?;
        let mut status = String::new();
        for (name, schema) in pkgs {
            status.push_str(&format!("Package: {name}\nVersion: 1.0.0-1\nStatus: install ok installed\n\n"));
            std::fs::write(info.join(format!("{name}.schema.json")), schema.to_string())?;
        }
        std::fs::write(root.join("var/lib/opkg/status"), status)?;
        let up = smhub_store::Upgrade { zigbee_adapter: "zstack", rtos_key: "" };
        let store = smhub_store::Store::open(&root.join("backend.db"), &root.join("smhubd.db"), &up)?;
        let bin = root.join("bin");
        if stand_ins {
            std::fs::create_dir_all(&bin)?;
        }
        let sys = std::sync::Arc::new(smhub_sys::Sys::new(&root, stand_ins.then_some(bin.as_path())));
        let hub = crate::state::Hub::new(sys, store, crate::state::Config { version: "test".into(), upload_dir: root.join("up") });
        Ok((root, hub))
    }

    /// Write an executable shell script.
    pub(crate) fn script(path: &std::path::Path, text: &str) -> Result<()> {
        crate::testing::script(path, &format!("#!/bin/sh\n{text}\n"))?;
        Ok(())
    }

    const STATUS: &str = "var/lib/opkg/status";

    /// Whether the database calls zigbee2mqtt installed, and whether it has its HTTPS entry.
    async fn z2m(root: &std::path::Path, hub: &AppState) -> (bool, bool) {
        let rows = hub.store.run(|db| db.apps()).await.unwrap_or_default();
        let conf = std::fs::read_dir(root.join("opt/smhub-services/config/stunnel.conf.d")).into_iter().flatten().flatten();
        (rows.iter().any(|r| r.key == "zigbee2mqtt" && r.installed), conf.into_iter().any(|e| e.file_name() == "app-zigbee2mqtt.conf"))
    }

    /// A hub with zigbee2mqtt from a feed, and opkg's whole list.
    fn hub_before_an_update(tag: &str) -> Result<(std::path::PathBuf, AppState, String)> {
        let pkgs = [("smhub-services", json!({})), ("zigbee2mqtt", json!({ "system": { "iframe_port": { "default": 8080 } } }))];
        let (root, hub) = hub_with(tag, &pkgs)?;
        for d in ["var/lib/opkg/lists", "etc/opkg", "opt/smhub-services/config/stunnel.conf.d"] {
            std::fs::create_dir_all(root.join(d))?;
        }
        std::fs::write(root.join("etc/opkg/smlight.conf"), "src/gz core https://example.com/core\n")?;
        std::fs::write(root.join("var/lib/opkg/lists/core"), "Package: smhub-services\nVersion: 1.0.0-1\n\nPackage: zigbee2mqtt\nVersion: 1.0.0-1\n\n")?;
        std::fs::write(root.join("var/lib/opkg/info/smhub-services.control"), "")?;
        let status = std::fs::read_to_string(root.join(STATUS))?;
        Ok((root, hub, status))
    }

    /// An update starts the daemon while opkg still runs. Whatever the list looks like in that
    /// moment, the apps and their HTTPS entries stay, and the whole list is waited for.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_start_while_opkg_writes_its_list_keeps_the_apps() -> Result<()> {
        let (root, hub, status) = hub_before_an_update("opkg-writes")?;
        let _ = crate::watchers::start_apps(&hub).await;
        assert_eq!(z2m(&root, &hub).await, (true, true), "before");
        let own = status.split_inclusive("\n\n").next().unwrap_or_default();
        let other = status.split_inclusive("\n\n").nth(1).unwrap_or_default();
        for (what, text) in [("empty", ""), ("cut off", &own[..own.len() - 5]), ("without smhub-services", other)] {
            std::fs::write(root.join(STATUS), text)?;
            let h = hub.clone();
            let start = tokio::spawn(async move { crate::watchers::start_apps(&h).await });
            tokio::time::sleep(Duration::from_millis(400)).await;
            assert_eq!(z2m(&root, &hub).await, (true, true), "{what}: nothing is changed");
            std::fs::write(root.join(STATUS), &status)?;
            assert!(start.await.is_ok());
            assert_eq!(z2m(&root, &hub).await, (true, true), "{what}: after it");
        }
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    /// A list that looks whole but is not the last word is put right by what opkg writes next,
    /// also when that comes before the daemon has finished starting.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_list_read_too_early_is_read_again() -> Result<()> {
        for late in [false, true] {
            let (root, hub, status) = hub_before_an_update(if late { "opkg-late" } else { "opkg-early" })?;
            std::fs::write(root.join(STATUS), status.split_inclusive("\n\n").next().unwrap_or_default())?;
            let packages = crate::watchers::start_apps(&hub).await;
            assert_eq!(z2m(&root, &hub).await, (false, false));
            if !late {
                std::fs::write(root.join(STATUS), &status)?;
            }
            crate::watchers::start(&hub, packages);
            if late {
                tokio::time::sleep(Duration::from_millis(300)).await;
                std::fs::write(root.join(STATUS), &status)?;
            }
            let mut is = (false, false);
            for _ in 0..80 {
                is = z2m(&root, &hub).await;
                if is == (true, true) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            assert_eq!(is, (true, true), "written {}", if late { "after the start" } else { "during the start" });
            let _ = std::fs::remove_dir_all(&root);
        }
        Ok(())
    }

    /// The post-install script of a package registers its service for boot, as the packages'
    /// own scripts do; a reset runs it, and must leave the user's choice as it was.
    #[tokio::test]
    async fn reset_keeps_whether_the_app_starts_with_the_hub() -> Result<()> {
        let pkgs = [("zigbee2mqtt", json!({ "system": { "config_reset": { "default": true }, "data_dir": { "default": "/opt/zigbee2mqtt/data" } } }))];
        let (root, hub) = hub_in("reset-boot", &pkgs, true)?;
        let r = root.display();
        let at_boot = root.join("etc/runlevels/default/zigbee2mqtt");
        std::fs::create_dir_all(root.join("etc/init.d"))?;
        std::fs::create_dir_all(root.join("etc/runlevels/default"))?;
        std::fs::write(root.join("etc/init.d/zigbee2mqtt"), "")?;
        script(&root.join("bin/rc-update"), &format!("case \"$1\" in add) : > {r}/etc/runlevels/default/$2 ;; del) rm -f {r}/etc/runlevels/default/$2 ;; esac"))?;
        script(&root.join("var/lib/opkg/info/zigbee2mqtt.postinst"), &format!(": > {r}/etc/runlevels/default/zigbee2mqtt"))?;
        // off before: the script turns it on, the reset turns it off again
        std::fs::create_dir_all(root.join("opt/zigbee2mqtt/data"))?;
        reset(&hub, "zigbee2mqtt").await?;
        assert!(!at_boot.exists());
        // on before: it stays on
        std::fs::create_dir_all(root.join("opt/zigbee2mqtt/data"))?;
        std::fs::write(&at_boot, "")?;
        reset(&hub, "zigbee2mqtt").await?;
        assert!(at_boot.exists());
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    /// A package that no feed lists and that is no longer installed: its row is not left
    /// "installed" (it would keep its HTTPS entry).
    #[tokio::test]
    async fn a_removed_package_in_no_feed_is_not_installed() -> Result<()> {
        let (root, hub) = hub_with("gone", &[("zigbee2mqtt", json!({ "system": {} }))])?;
        hub.store.run(|db| db.create_app("ghost", None, "1.0.0-1", true).map(|_| ())).await?;
        hub.store.run(|db| db.create_app("zigbee2mqtt", None, "1.0.0-1", true).map(|_| ())).await?;
        sync(&hub, None).await?;
        let rows = hub.store.run(|db| db.apps()).await?;
        let installed = |k: &str| rows.iter().find(|r| r.key == k).map(|r| r.installed);
        assert_eq!(installed("ghost"), Some(false));
        assert_eq!(installed("zigbee2mqtt"), Some(true));
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn only_apps_that_ask_for_it_can_be_reset() {
        let opt_in = json!({ "system": { "config_reset": { "default": true }, "data_dir": { "default": "/opt/z/data" } } });
        let data_only = json!({ "system": { "data_dir": { "default": "/opt/z/data" } } });
        let opt_out = json!({ "system": { "config_reset": { "default": false }, "data_dir": { "default": "/opt/z/data" } } });
        assert!(resettable("zigbee2mqtt", &opt_in));
        assert!(!resettable("zwavejsui", &data_only));
        assert!(!resettable("zwavejsui", &opt_out));
        assert!(!resettable("smhub-services", &opt_in));
    }

    #[tokio::test]
    async fn reset_keeps_the_data_of_apps_that_do_not_ask_for_it() -> Result<()> {
        let pkgs = [
            ("zwavejsui", json!({ "system": { "data_dir": { "default": "/opt/zwavejsui/store" } } })),
            ("smhub-services", json!({ "system": { "config_reset": { "default": true }, "data_dir": { "default": "/opt/smhub-services/config" } } })),
            ("zigbee2mqtt", json!({ "system": { "config_reset": { "default": true }, "data_dir": { "default": "/opt/zigbee2mqtt/data" } } })),
        ];
        let (root, hub) = hub_with("reset", &pkgs)?;
        for d in ["opt/zwavejsui/store", "opt/smhub-services/config", "opt/zigbee2mqtt/data"] {
            std::fs::create_dir_all(root.join(d))?;
            std::fs::write(root.join(d).join("keep"), "x")?;
        }
        // a package with only a data folder: refused, the folder stays, and detail says so
        assert!(matches!(reset(&hub, "zwavejsui").await, Err(Error::Forbidden(_))));
        assert!(root.join("opt/zwavejsui/store/keep").is_file());
        // the hub's own package: refused even though its schema asks for it
        assert!(matches!(reset(&hub, "smhub-services").await, Err(Error::Forbidden(_))));
        assert!(root.join("opt/smhub-services/config/keep").is_file());
        // an app that is not installed
        assert!(matches!(reset(&hub, "nodered").await, Err(Error::NotFound(_))));
        // an app that asks for it: its data folder is deleted
        reset(&hub, "zigbee2mqtt").await?;
        assert!(!root.join("opt/zigbee2mqtt/data").exists());
        assert!(root.join("opt/zwavejsui/store/keep").is_file());
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn an_install_or_upgrade_that_changed_nothing_fails() {
        let offered = vec![("zigbee2mqtt".to_owned(), Some("1.0.0-1".to_owned()), "2.0.0-1".to_owned()), ("nodered".to_owned(), None, "4.0.0-1".to_owned())];
        let mut installed = BTreeMap::new();
        installed.insert("zigbee2mqtt".to_owned(), "1.0.0-1".to_owned());
        let e = check_changed(&installed, &offered).err().map(|e| e.message().to_owned()).unwrap_or_default();
        assert!(e.contains("zigbee2mqtt is still at 1.0.0-1") && e.contains("nodered was not installed"));
        installed.insert("zigbee2mqtt".to_owned(), "2.0.0-1".to_owned());
        installed.insert("nodered".to_owned(), "4.0.0-1".to_owned());
        assert!(check_changed(&installed, &offered).is_ok());
        // nothing was offered (all up to date): nothing to check
        assert!(check_changed(&BTreeMap::new(), &[]).is_ok());
    }

    #[test]
    fn only_web_addresses_become_homepage_links() {
        assert_eq!(web_link("https://www.zigbee2mqtt.io/").as_deref(), Some("https://www.zigbee2mqtt.io/"));
        assert_eq!(web_link(" HTTP://example.com/x?y=1 ").as_deref(), Some("HTTP://example.com/x?y=1"));
        for bad in ["javascript:alert(1)", "data:text/html,x", "//example.com", "example.com", "https://", "http:///x", "https://a b.com", "https://user@evil.example", "ftp://example.com", ""] {
            assert_eq!(web_link(bad), None, "{bad}");
        }
    }

    #[test]
    fn form_hints_reach_the_form_and_the_length_is_enforced() {
        let schema = json!({ "config": {
            "ha_discovery_topic": { "type": "string", "default": "", "placeholder": "homeassistant", "hiddenBy": "ha_enabled", "maxLength": 8, "pattern": "[a-z/]+", "pattern_message": "lower case only" }
        }});
        let f = form("zigbee2mqtt", &schema, "essential", &[]);
        let field = &f[0];
        assert_eq!(field["placeholder"], "homeassistant");
        assert_eq!(field["hidden_by"], "ha_enabled");
        assert_eq!(field["max_length"], 8);
        assert_eq!(field["pattern_message"], "lower case only");
        assert!(coerce(field, &json!("12345678")).is_ok());
        assert!(coerce(field, &json!("123456789")).is_err());
        // characters, not bytes
        assert!(coerce(field, &json!("äöüäöüäö")).is_ok());
        // the pattern is a hint for the UI only: the daemon has no regex engine
        assert!(coerce(field, &json!("UPPER")).is_ok());
    }

    #[tokio::test]
    async fn an_optional_number_can_be_emptied() -> Result<()> {
        let schema = json!({ "config": {
            "port": { "type": "integer", "default": 8080, "path": "frontend.port" },
            "baud": { "type": "integer", "required": true, "default": 115200, "path": "serial.baud" }
        }, "system": { "config_sources": [ { "name": "app", "provider": "yaml", "path": "/opt/app/configuration.yaml" } ] } });
        let (root, hub) = hub_with("emptynum", &[("app", schema)])?;
        std::fs::create_dir_all(root.join("opt/app"))?;
        std::fs::write(root.join("opt/app/configuration.yaml"), "frontend:\n  port: 9000\nserial:\n  baud: 9600\n")?;
        std::fs::create_dir_all(root.join("var/lib/opkg/lists"))?;
        std::fs::write(root.join("var/lib/opkg/lists/feed"), "Package: app\nVersion: 1.0.0-1\n")?;
        sync(&hub, Some("app".into())).await?;
        let mut body = Map::new();
        body.insert("port".into(), Value::Null);
        save_settings(&hub, "app", body).await?;
        let text = std::fs::read_to_string(root.join("opt/app/configuration.yaml"))?;
        assert!(!text.contains("port") && text.contains("9600"), "{text}");
        assert_eq!(detail(&hub, "app").await?["settings"]["port"], 8080);
        // a required number still needs one
        let mut body = Map::new();
        body.insert("baud".into(), Value::Null);
        assert!(save_settings(&hub, "app", body).await.is_err());
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn nano_serial_ports() {
        assert!(!serial_port_bad("/dev/ttyS1", "nano"));
        assert!(serial_port_bad("/dev/ttyS2", "nano"));
        assert!(!serial_port_bad("/dev/ttyS2", "nanomr"));
        assert!(serial_port_bad("/dev/ttyS3", "nanomr"));
        assert!(!serial_port_bad("/dev/ttyUSB0", "nano"));
        assert!(!serial_port_bad("/dev/serial/by-id/usb-x", "nano"));
        assert!(serial_port_bad("", "nano"));
    }

    #[test]
    fn nano_serial_port_reaches_the_config_file() -> Result<()> {
        let root = std::env::temp_dir().join(format!("smhub-apps-serial-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("opt/z2m");
        std::fs::create_dir_all(&dir).map_err(|e| Error::internal(e.to_string()))?;
        let file = dir.join("configuration.yaml");
        let sys = smhub_sys::Sys::new(&root, None);
        let registry = vec![(
            Source { name: "zigbee2mqtt".into(), provider: "yaml".into(), path: "/opt/z2m/configuration.yaml".into(), params: None },
            vec![Setting { name: "serial_port".into(), path: "serial.port".into() }],
        )];
        let port = |_: &std::path::Path| -> Option<String> {
            let (src, sets) = &registry[0];
            sys.read_config(src, sets).get("serial_port").and_then(Value::as_str).map(str::to_owned)
        };
        let write = |t: &str| std::fs::write(&file, t).map_err(|e| Error::internal(e.to_string()));

        // a wrong internal port is corrected, the rest of the file stays
        write("serial:\n  port: /dev/ttyS3\n  adapter: zstack\nmqtt:\n  server: mqtt://localhost\n")?;
        assert!(fix_serial_port_file(&sys, "nano", &registry, false)?);
        assert_eq!(port(&file).as_deref(), Some("/dev/ttyS1"));
        let t = std::fs::read_to_string(&file).unwrap_or_default();
        assert!(t.contains("zstack") && t.contains("mqtt://localhost"));

        // a usable port is not written, not even after the database was corrected
        for ok in ["/dev/ttyS1", "/dev/ttyUSB0"] {
            write(&format!("serial:\n  port: {ok}\n"))?;
            assert!(!fix_serial_port_file(&sys, "nano", &registry, true)?);
            assert_eq!(port(&file).as_deref(), Some(ok));
        }
        // a NanoMR may use /dev/ttyS2
        write("serial:\n  port: /dev/ttyS2\n")?;
        assert!(!fix_serial_port_file(&sys, "nanomr", &registry, false)?);
        assert!(fix_serial_port_file(&sys, "nano", &registry, false)?);
        assert_eq!(port(&file).as_deref(), Some("/dev/ttyS1"));

        // no port in the file: written only when the database was corrected
        write("serial:\n  adapter: zstack\n")?;
        assert!(!fix_serial_port_file(&sys, "nano", &registry, false)?);
        assert_eq!(port(&file), None);
        assert!(fix_serial_port_file(&sys, "nano", &registry, true)?);
        assert_eq!(port(&file).as_deref(), Some("/dev/ttyS1"));

        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }
}
