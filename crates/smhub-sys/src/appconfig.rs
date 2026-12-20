//! Writing settings into the config files of apps and the OS, driven by the registry the
//! database keeps (`configsource`, `configsetting`). Providers match the old backend:
//! `yaml`, `json`, `flat` (line-preserving `key value` files) and `single` (one value per file).

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Map, Value};
use smhub_model::{Error, Result};

use crate::flatconf::FlatConf;
use crate::{Sys, fsx};

/// A config file and how to edit it.
#[derive(Debug, Clone)]
pub struct Source {
    pub name: String,
    pub provider: String,
    pub path: String,
    pub params: Option<Value>,
}

/// A setting name and where it lives in its source.
#[derive(Debug, Clone)]
pub struct Setting {
    pub name: String,
    pub path: String,
}

fn load_tree(provider: &str, path: &Path) -> Result<Value> {
    let Some(text) = fsx::read_opt(path)? else { return Ok(Value::Object(Map::new())) };
    if text.trim().is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    let v: Value = match provider {
        "yaml" => serde_saphyr::from_str(&text).map_err(|e| Error::internal(format!("YAML in {}: {e}", path.display())))?,
        _ => serde_json::from_str(&text).map_err(|e| Error::internal(format!("JSON in {}: {e}", path.display())))?,
    };
    Ok(if v.is_object() { v } else { Value::Object(Map::new()) })
}

fn get_path<'a>(tree: &'a Value, dotted: &str) -> Option<&'a Value> {
    let mut cur = tree;
    for k in dotted.split('.') {
        cur = cur.get(k)?;
    }
    Some(cur)
}

/// Set a value at a dotted path, creating objects on the way. An empty string removes the key,
/// as the old `ConfigProvider.set` did.
fn set_path(tree: &mut Value, dotted: &str, value: Value) {
    let keys: Vec<&str> = dotted.split('.').collect();
    let Some((last, parents)) = keys.split_last() else { return };
    let mut cur = tree;
    for k in parents {
        if !cur.get(*k).is_some_and(Value::is_object) {
            if let Some(obj) = cur.as_object_mut() {
                obj.insert((*k).to_owned(), Value::Object(Map::new()));
            }
        }
        let Some(next) = cur.get_mut(*k) else { return };
        cur = next;
    }
    if let Some(obj) = cur.as_object_mut() {
        if value.as_str() == Some("") {
            obj.remove(*last);
        } else {
            obj.insert((*last).to_owned(), value);
        }
    }
}

/// YAML text as a tree, `None` when it is not valid YAML (the serial bridge reads its file's
/// entries one by one with it).
pub(crate) fn parse_yaml(text: &str) -> Option<Value> {
    serde_saphyr::from_str(text).ok()
}

pub(crate) fn dump_yaml(tree: &Value, header: Option<&str>) -> Result<String> {
    let body = serde_saphyr::to_string(tree).map_err(|e| Error::internal(format!("YAML: {e}")))?;
    Ok(match header {
        Some(h) => {
            let mut h = h.trim_end().to_owned();
            if body.starts_with("---\n") && h.ends_with("---") {
                h.truncate(h.len() - 3);
                h = h.trim_end().to_owned();
            } else if h.starts_with("%YAML") && !h.ends_with("---") {
                h.push_str("\n---");
            }
            if h.is_empty() { body } else { format!("{h}\n{body}") }
        }
        None => body,
    })
}

/// Text of a value for flat and single files: booleans as `true`/`false`.
fn flat_text(v: &Value) -> Vec<String> {
    match v {
        Value::Null => vec![String::new()],
        Value::Bool(b) => vec![if *b { "true".into() } else { "false".into() }],
        Value::String(s) => vec![s.clone()],
        Value::Array(a) => a.iter().map(|x| flat_text(x).join(" ")).collect(),
        other => vec![other.to_string()],
    }
}

fn comment_prefixes(params: Option<&Value>) -> Vec<String> {
    match params.and_then(|p| p.get("comment_prefixes")) {
        Some(Value::Array(a)) => a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect(),
        Some(Value::String(s)) => vec![s.clone()],
        _ => vec!["#".into(), ";".into()],
    }
}

/// Whether a value fits a source: in a line file (`flat`, `single`) a line break would start a
/// setting of its own.
pub fn fits(provider: &str, v: &Value) -> bool {
    !matches!(provider, "flat" | "single") || !flat_text(v).iter().any(|t| t.contains(['\n', '\r']))
}

impl Sys {
    /// Write values (setting name to value) into one source file.
    pub fn write_config(&self, src: &Source, settings: &[Setting], values: &[(String, Value)]) -> Result<()> {
        let path = self.p(&src.path);
        let by_name: BTreeMap<&str, &str> = settings.iter().map(|s| (s.name.as_str(), s.path.as_str())).collect();
        let by_path: BTreeMap<&str, &str> = settings.iter().map(|s| (s.path.as_str(), s.name.as_str())).collect();
        let resolve = |k: &str| -> Option<String> {
            by_name.get(k).map(|p| (*p).to_owned()).or_else(|| by_path.contains_key(k).then(|| k.to_owned()))
        };
        if let Some((k, _)) = values.iter().find(|(_, v)| !fits(&src.provider, v)) {
            return Err(Error::invalid(k, "must be on one line"));
        }
        match src.provider.as_str() {
            "yaml" | "json" => {
                let mut tree = load_tree(&src.provider, &path)?;
                for (k, v) in values {
                    if let Some(p) = resolve(k) {
                        set_path(&mut tree, &p, v.clone());
                    } else {
                        tracing::warn!("setting {k} not found in {}", src.name);
                    }
                }
                let text = if src.provider == "yaml" {
                    let header = src.params.as_ref().and_then(|p| p.get("header")).and_then(Value::as_str);
                    dump_yaml(&tree, header)?
                } else {
                    serde_json::to_string_pretty(&tree)?
                };
                fsx::write_atomic(&path, text.as_bytes())?;
                self.repair_config_owner(src).map(|_| ())
            }
            "flat" => {
                let text = fsx::read_opt(&path)?.unwrap_or_default();
                let prefixes = comment_prefixes(src.params.as_ref());
                let refs: Vec<&str> = prefixes.iter().map(String::as_str).collect();
                let mut conf = FlatConf::parse(&text, &refs);
                for (k, v) in values {
                    match resolve(k) {
                        Some(p) => match v {
                            Value::String(s) => conf.set_str(&p, s),
                            other => conf.set(&p, &flat_text(other)),
                        },
                        None => tracing::warn!("setting {k} not found in {}", src.name),
                    }
                }
                fsx::write_atomic(&path, conf.render().as_bytes())
            }
            "single" => {
                let Some((_, v)) = values.iter().find(|(k, _)| resolve(k).is_some()) else { return Ok(()) };
                let text = flat_text(v).join(" ");
                let zone = src.path.ends_with("timezone");
                if zone && !text.is_empty() && !self.settable(&text) {
                    return Err(Error::invalid("timezone", "unknown time zone"));
                }
                let body = if text.is_empty() { String::new() } else { format!("{text}\n") };
                fsx::write_plain(&path, body.as_bytes())?;
                if zone && !text.is_empty() {
                    self.link_localtime(&text)?;
                }
                Ok(())
            }
            other => Err(Error::NotSupported(format!("config provider {other}"))),
        }
    }

    /// An app's YAML or JSON settings file belongs to whoever owns its folder: the app runs as that
    /// user. When root has the file in another user's folder (a file made here for the first time, or
    /// one replaced by 2.0.3, which did not keep the owner), it is given back. Every other owner is
    /// left as it is. Returns whether the owner changed.
    pub fn repair_config_owner(&self, src: &Source) -> Result<bool> {
        use std::os::unix::fs::MetadataExt;
        if !matches!(src.provider.as_str(), "yaml" | "json") {
            return Ok(false);
        }
        let path = self.p(&src.path);
        // a link is left alone: its target is in a folder of its own
        let Ok(file) = std::fs::symlink_metadata(&path) else { return Ok(false) };
        let Some(folder) = path.parent().and_then(|d| std::fs::metadata(d).ok()) else { return Ok(false) };
        if !file.is_file() || file.uid() != 0 || folder.uid() == 0 {
            return Ok(false);
        }
        std::os::unix::fs::lchown(&path, Some(folder.uid()), Some(folder.gid()))
            .map_err(|e| Error::internal(format!("owner of {}: {e}", path.display())))?;
        Ok(true)
    }

    /// Read the current values of settings from one source file.
    pub fn read_config(&self, src: &Source, settings: &[Setting]) -> BTreeMap<String, Value> {
        let path = self.p(&src.path);
        let mut out = BTreeMap::new();
        match src.provider.as_str() {
            "yaml" | "json" => {
                if let Ok(tree) = load_tree(&src.provider, &path) {
                    for s in settings {
                        if let Some(v) = get_path(&tree, &s.path) {
                            out.insert(s.name.clone(), v.clone());
                        }
                    }
                }
            }
            "flat" => {
                let text = fsx::read_opt(&path).ok().flatten().unwrap_or_default();
                let prefixes = comment_prefixes(src.params.as_ref());
                let refs: Vec<&str> = prefixes.iter().map(String::as_str).collect();
                let conf = FlatConf::parse(&text, &refs);
                for s in settings {
                    let vals = conf.get_active(&s.path);
                    match vals.len() {
                        0 => {}
                        1 => {
                            out.insert(s.name.clone(), Value::String(vals[0].clone()));
                        }
                        _ => {
                            out.insert(s.name.clone(), Value::Array(vals.into_iter().map(Value::String).collect()));
                        }
                    }
                }
            }
            "single" => {
                if let Some(v) = fsx::read_trim(&path) {
                    for s in settings {
                        out.insert(s.name.clone(), Value::String(v.clone()));
                    }
                }
            }
            _ => {}
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yaml_paths() -> Result<()> {
        let mut tree: Value = serde_saphyr::from_str("serial:\n  port: /dev/ttyS1\nmqtt:\n  server: mqtt://x\n")
            .map_err(|e| Error::internal(e.to_string()))?;
        set_path(&mut tree, "serial.adapter", Value::String("ember".into()));
        set_path(&mut tree, "mqtt.server", Value::String(String::new()));
        set_path(&mut tree, "advanced.channel", Value::from(15));
        assert_eq!(get_path(&tree, "serial.adapter").and_then(Value::as_str), Some("ember"));
        assert!(get_path(&tree, "mqtt.server").is_none());
        let y = dump_yaml(&tree, Some("# header"))?;
        assert!(y.starts_with("# header\n"));
        assert!(y.contains("channel: 15"));
        Ok(())
    }

    #[test]
    fn a_value_in_a_line_file_is_one_line() -> Result<()> {
        let io = |e: std::io::Error| Error::internal(e.to_string());
        let root = std::env::temp_dir().join(format!("smhub-appconfig-line-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("etc")).map_err(io)?;
        std::fs::create_dir_all(root.join("usr/share/zoneinfo/Europe")).map_err(io)?;
        std::fs::write(root.join("usr/share/zoneinfo/Europe/Berlin"), "x").map_err(io)?;
        std::fs::write(root.join("etc/app.conf"), "# mine\nname old\n").map_err(io)?;
        let sys = Sys::new(&root, None);
        let src = |provider: &str, path: &str| Source { name: "app".into(), provider: provider.into(), path: path.into(), params: None };
        let sets = [Setting { name: "name".into(), path: "name".into() }];
        let save = |s: &Source, v: Value| sys.write_config(s, &sets, &[("name".into(), v)]);
        let flat = src("flat", "/etc/app.conf");
        for bad in [Value::from("a\nallow_all true"), Value::from("a\rb"), serde_json::json!(["a", "b\nc"])] {
            assert!(save(&flat, bad).is_err());
        }
        assert_eq!(std::fs::read_to_string(root.join("etc/app.conf")).map_err(io)?, "# mine\nname old\n");
        save(&flat, Value::from("new"))?;
        assert_eq!(std::fs::read_to_string(root.join("etc/app.conf")).map_err(io)?, "# mine\nname new\n");
        // YAML and JSON quote a line break themselves
        assert!(fits("yaml", &Value::from("a\nb")));
        // a time zone the OS does not have is refused before anything is written
        let zone = src("single", "/etc/timezone");
        assert!(save(&zone, Value::from("../../etc/app.conf")).is_err());
        assert!(save(&zone, Value::from("Europe/Nowhere")).is_err());
        assert!(!root.join("etc/timezone").exists());
        save(&zone, Value::from("Europe/Berlin"))?;
        assert_eq!(std::fs::read_to_string(root.join("etc/timezone")).map_err(io)?, "Europe/Berlin\n");
        std::fs::remove_dir_all(&root).map_err(io)
    }

    #[test]
    fn an_apps_file_belongs_to_its_folders_owner() -> Result<()> {
        use std::os::unix::fs::{MetadataExt, chown};
        let io = |e: std::io::Error| Error::internal(e.to_string());
        let root = std::env::temp_dir().join(format!("smhub-appconfig-owner-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("opt/z2m/data");
        std::fs::create_dir_all(&dir).map_err(io)?;
        let file = dir.join("configuration.yaml");
        if chown(&dir, Some(1000), Some(1000)).is_err() {
            return std::fs::remove_dir_all(&root).map_err(io); // only root can give files away
        }
        let sys = Sys::new(&root, None);
        let src = Source { name: "z2m".into(), provider: "yaml".into(), path: "/opt/z2m/data/configuration.yaml".into(), params: None };
        let sets = [Setting { name: "channel".into(), path: "advanced.channel".into() }];
        let owner = || std::fs::metadata(&file).map(|m| (m.uid(), m.gid())).map_err(io);
        let save = |n: i64| sys.write_config(&src, &sets, &[("channel".into(), Value::from(n))]);

        // no file yet: nothing to repair, and the first save makes one the app can write
        assert!(!sys.repair_config_owner(&src)?);
        save(11)?;
        assert_eq!(owner()?, (1000, 1000));
        // a later save keeps the app's file the app's
        save(15)?;
        assert_eq!(owner()?, (1000, 1000));
        // what 2.0.3 left behind: root's file in the app's folder
        chown(&file, Some(0), Some(0)).map_err(io)?;
        assert!(sys.repair_config_owner(&src)?);
        assert_eq!(owner()?, (1000, 1000));
        assert!(!sys.repair_config_owner(&src)?);
        // another user's file is nobody's mistake
        chown(&file, Some(1002), Some(1002)).map_err(io)?;
        assert!(!sys.repair_config_owner(&src)?);
        save(20)?;
        assert_eq!(owner()?, (1002, 1002));
        // an app that runs as root, in root's folder
        chown(&file, Some(0), Some(0)).map_err(io)?;
        chown(&dir, Some(0), Some(0)).map_err(io)?;
        assert!(!sys.repair_config_owner(&src)?);
        // the OS's own line files are not touched
        chown(&dir, Some(1000), Some(1000)).map_err(io)?;
        assert!(!sys.repair_config_owner(&Source { provider: "flat".into(), ..src.clone() })?);
        assert_eq!(owner()?, (0, 0));
        std::fs::remove_dir_all(&root).map_err(io)
    }
}
