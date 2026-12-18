//! Backups in the old format (reference §8): a `tar.xz` (`xz -1`) whose first member is
//! `metadata.json`, followed by the data folders without their leading `/`. Old and new backups
//! are interchangeable.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use smhub_model::{Error, Result};

use crate::{DEVICE_USER, Sys};

pub const FACTORY_DIR: &str = "/mnt/user/.factory-backup";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Metadata {
    pub device_id: Option<String>,
    pub timestamp: Option<String>,
    pub data_dirs: Vec<String>,
    #[serde(default)]
    pub apps: Vec<String>,
}

/// Data folders of a package's schema (`system.data_dir.default`, string or list).
pub fn data_dirs(schema: &serde_json::Value) -> Vec<String> {
    match schema.pointer("/system/data_dir/default") {
        Some(serde_json::Value::String(s)) => vec![s.clone()],
        Some(serde_json::Value::Array(a)) => a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect(),
        _ => Vec::new(),
    }
}

/// Longest line read from `tar`'s listing.
const MAX_LINE: u64 = 64 * 1024;

/// Why a folder a backup names is not restored (D60).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// Not the home folder, an app's data folder or a saved extra folder: it belongs to the system.
    System,
    /// Shaped like an app's data folder, but it exists here and belongs to no installed app.
    NoApp,
    /// Not a real folder at that path on this hub (reached through a link, or a file).
    NotAFolder,
}

/// A folder the backup names that a restore leaves untouched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Skipped {
    pub path: String,
    pub reason: SkipReason,
}

#[derive(Debug, Clone)]
struct Planned {
    /// Normalised absolute path.
    path: String,
    /// The path without its leading `/`, as tar stores it.
    rel: String,
    /// `rel` as `tar --quoting-style=escape` lists it.
    esc: String,
    accepted: bool,
    empty_first: bool,
    reason: SkipReason,
    has_members: bool,
}

/// What a restore writes and what it leaves untouched.
#[derive(Debug, Clone)]
pub struct RestorePlan {
    folders: Vec<Planned>,
}

impl RestorePlan {
    /// The folders left untouched, with the reason.
    pub fn skipped(&self) -> Vec<Skipped> {
        self.folders.iter().filter(|f| !f.accepted).map(|f| Skipped { path: f.path.clone(), reason: f.reason }).collect()
    }

    /// The folder (index) a listed member lies in: the deepest named folder that holds it.
    fn folder_of(&self, esc_name: &str) -> Option<usize> {
        self.folders.iter().enumerate().filter(|(_, f)| rel_inside(esc_name, &f.esc)).max_by_key(|(_, f)| f.esc.len()).map(|(i, _)| i)
    }

    /// Whether a listed member is written by the restore.
    fn extracted(&self, esc_name: &str) -> bool {
        self.folder_of(esc_name).is_some_and(|i| self.folders[i].accepted)
    }

    /// Check one member: its name from `tar -t` and its line from `tar -tv`. The type and mode
    /// come from the line's first field only.
    fn check_member(&mut self, name: &str, line: &str) -> Result<()> {
        let odd = || Error::bad(format!("the backup has a member this hub does not understand: {name}"));
        let mode = line.split(' ').next().unwrap_or_default();
        if mode.len() != 10 || !mode.is_ascii() || !mode[1..].chars().all(|c| "rwxsStT-".contains(c)) || !line.contains(name) {
            return Err(odd());
        }
        let kind = mode.as_bytes()[0];
        let rel = member_name(name).ok_or_else(|| Error::bad(format!("the backup has a member with an unsafe name: {name}")))?;
        if rel == "metadata.json" && kind == b'-' {
            return Ok(());
        }
        let i = self.folder_of(&rel).ok_or_else(|| Error::bad(format!("the backup has a member outside the folders it names: {name}")))?;
        match kind {
            b'-' | b'd' | b'l' => {}
            b'h' => {
                let marker = format!(" {name} link to ");
                let target = line.find(&marker).map(|at| &line[at + marker.len()..]).ok_or_else(odd)?;
                if self.folders[i].accepted && !member_name(target).is_some_and(|t| self.extracted(&t)) {
                    return Err(Error::bad(format!("the backup has a hard link that leads outside the folders it restores: {name}")));
                }
            }
            b'c' | b'b' | b'p' => return Err(Error::bad(format!("the backup holds a device or a pipe, which a backup never does: {name}"))),
            _ => return Err(odd()),
        }
        self.folders[i].has_members = true;
        Ok(())
    }
}

/// A folder name from a backup's metadata, normalised: absolute, no empty or `.` parts, no
/// trailing slash. `None` when it is not absolute or has a `..` part.
pub fn normalise_dir(d: &str) -> Option<String> {
    if !d.starts_with('/') || d.contains('\0') {
        return None;
    }
    let parts: Vec<&str> = d.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    if parts.contains(&"..") {
        return None;
    }
    Some(format!("/{}", parts.join("/")))
}

/// A member name as listed, without a trailing slash; `None` when it is absolute or has `.`,
/// `..` or empty parts.
fn member_name(name: &str) -> Option<String> {
    let n = name.strip_suffix('/').unwrap_or(name);
    if n.is_empty() || n.starts_with('/') || n.split('/').any(|p| p.is_empty() || p == "." || p == "..") {
        return None;
    }
    Some(n.to_owned())
}

/// Whether absolute `path` is `folder` or lies inside it.
fn inside(path: &str, folder: &str) -> bool {
    folder == "/" || path == folder || path.strip_prefix(folder).is_some_and(|r| r.starts_with('/'))
}

/// The same for names without the leading `/` (the root is `""`).
fn rel_inside(name: &str, folder: &str) -> bool {
    folder.is_empty() || name == folder || name.strip_prefix(folder).is_some_and(|r| r.starts_with('/'))
}

/// Folders under `/opt` that belong to the OS or opkg's layout, not to one app.
const OPT_SHARED: &[&str] = &["bin", "sbin", "lib", "lib64", "libexec", "share", "etc", "include", "firmware", "var", "usr", "local", "tmp"];

/// Whether a path has the shape of an app's data folder: `/opt/<app>/<sub>…` or
/// `/var/lib/<app>…`, never `/var/lib/opkg`.
fn app_data_shape(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    match parts.as_slice() {
        ["opt", app, _, ..] => !OPT_SHARED.contains(app),
        ["var", "lib", app, ..] => *app != "opkg",
        _ => false,
    }
}

/// A name as GNU tar lists it with `--quoting-style=escape` in the C locale.
fn tar_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        match b {
            b'\\' => out.push_str("\\\\"),
            0x07 => out.push_str("\\a"),
            0x08 => out.push_str("\\b"),
            0x0c => out.push_str("\\f"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            0x0b => out.push_str("\\v"),
            0x20..=0x7e => out.push(b as char),
            _ => out.push_str(&format!("\\{b:03o}")),
        }
    }
    out
}

/// Remove everything inside a folder, keeping the folder. Links are removed, not followed.
fn empty_folder(p: &Path) {
    let Ok(rd) = std::fs::read_dir(p) else { return };
    for e in rd.flatten() {
        let path = e.path();
        let r = if e.file_type().is_ok_and(|t| t.is_dir()) { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
        if let Err(err) = r {
            tracing::warn!("restore: clear {}: {err}", path.display());
        }
    }
}

/// The local time as `YYYYMMDD_HHMMSS` via `date`, for file names.
async fn stamp(sys: &Sys) -> String {
    sys.run("date", &["+%Y%m%d_%H%M%S"], Duration::from_secs(5)).await.map(|s| s.trim().to_owned()).unwrap_or_else(|_| "backup".into())
}

impl Sys {
    /// Folders a backup includes, in the old order: the home folder and every installed package's
    /// data folders, sorted, existing ones only; then the extra folders that exist.
    pub fn backup_dirs(&self, include_home: bool, extra: &[String]) -> Vec<String> {
        let mut set = std::collections::BTreeSet::new();
        set.insert(format!("/home/{DEVICE_USER}"));
        for (pkg, _) in self.installed_packages() {
            if let Some(s) = self.package_schema(&pkg) {
                set.extend(data_dirs(&s));
            }
        }
        let mut dirs: Vec<String> = set.into_iter().filter(|d| self.p(d).is_dir()).collect();
        if !include_home {
            dirs.retain(|d| d != &format!("/home/{DEVICE_USER}"));
        }
        for e in extra {
            let e = e.trim();
            if e.starts_with('/') && !e.contains("..") && self.p(e).is_dir() {
                dirs.push(e.to_owned());
            }
        }
        dirs
    }

    /// Start `tar` writing a backup to its stdout. The caller streams it and must wait for the
    /// child. `meta_file` is written first and removed by the caller afterwards.
    pub async fn backup_start(&self, dirs: &[String], work: &Path) -> Result<(tokio::process::Child, PathBuf, String)> {
        if dirs.is_empty() {
            return Err(Error::not_found("nothing to back up"));
        }
        let ts = self.run("date", &["+%Y-%m-%dT%H:%M:%S.000000"], Duration::from_secs(5)).await.map(|s| s.trim().to_owned()).ok();
        let meta = Metadata {
            device_id: self.eeprom().map(|e| e.uuid.clone()),
            timestamp: ts,
            data_dirs: dirs.to_vec(),
            apps: self.installed_packages().into_keys().collect(),
        };
        std::fs::create_dir_all(work)?;
        let meta_path = work.join(format!("backup-meta-{}.json", std::process::id()));
        std::fs::write(&meta_path, serde_json::to_string_pretty(&meta)?)?;
        let rel_meta = meta_path.to_string_lossy().trim_start_matches('/').to_owned();
        let transform = format!("s|{rel_meta}|metadata.json|");
        let mut c = self.command("tar");
        c.arg("-I").arg("xz -1").arg("-cf").arg("-").arg("--transform").arg(&transform).arg(&meta_path);
        if !self.is_live() {
            c.arg("-C").arg(self.root());
        }
        for d in dirs {
            if self.is_live() { c.arg(d) } else { c.arg(d.trim_start_matches('/')) };
        }
        c.stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
        let child = c.spawn().map_err(|e| Error::Unavailable(format!("cannot run tar: {e}")))?;
        let name = format!("user_backup_{}.tar.xz", stamp(self).await);
        Ok((child, meta_path, name))
    }

    /// Read `metadata.json` from a backup file.
    pub async fn backup_metadata(&self, file: &Path) -> Result<Metadata> {
        let f = file.to_string_lossy().into_owned();
        let out = self.exec("tar", &["-xJf", &f, "-O", "metadata.json"], Duration::from_secs(300)).await?;
        if !out.ok() || out.stdout.trim().is_empty() {
            return Err(Error::bad("this is not an SMHUB backup (no metadata.json)"));
        }
        serde_json::from_str(&out.stdout).map_err(|_| Error::bad("the backup's metadata.json is not valid"))
    }

    /// Decide, for each folder the backup names, whether it is restored (D60). `extra` are the
    /// extra folders saved in this hub's backup settings.
    pub fn restore_plan(&self, meta: &Metadata, extra: &[String]) -> Result<RestorePlan> {
        let home = format!("/home/{DEVICE_USER}");
        let mut allowed: Vec<String> = Vec::new();
        for (pkg, _) in self.installed_packages() {
            if let Some(s) = self.package_schema(&pkg) {
                allowed.extend(data_dirs(&s).iter().filter_map(|d| normalise_dir(d)));
            }
        }
        // The whole root is never an extra folder to restore into.
        allowed.extend(extra.iter().filter_map(|d| normalise_dir(d.trim())).filter(|d| d != "/"));
        let mut folders: Vec<Planned> = Vec::new();
        for d in &meta.data_dirs {
            let path = normalise_dir(d).ok_or_else(|| Error::bad(format!("the backup names a folder that is not a plain absolute path: {d}")))?;
            if folders.iter().any(|f| f.path == path) {
                continue;
            }
            let (mut accepted, mut empty_first, mut reason) = (true, true, SkipReason::System);
            if inside(&path, &home) {
                empty_first = path != home;
            } else if allowed.iter().any(|a| inside(&path, a)) {
                // an installed app's data folder or a saved extra folder: emptied, then restored
            } else if app_data_shape(&path) {
                match std::fs::symlink_metadata(self.p(&path)) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => empty_first = false,
                    _ => (accepted, reason) = (false, SkipReason::NoApp),
                }
            } else {
                accepted = false;
            }
            if accepted && !self.real_folder(&path) {
                (accepted, reason) = (false, SkipReason::NotAFolder);
            }
            let rel = path.trim_start_matches('/').to_owned();
            folders.push(Planned { esc: tar_escape(&rel), rel, path, accepted, empty_first, reason, has_members: false });
        }
        // A skipped folder inside a restored one is left out of the extraction; a restored folder
        // inside such a folder would be left out with it, so it is skipped too.
        let excluded: Vec<(String, SkipReason)> = folders
            .iter()
            .filter(|f| !f.accepted && folders.iter().any(|a| a.accepted && a.path != f.path && inside(&f.path, &a.path)))
            .map(|f| (f.path.clone(), f.reason))
            .collect();
        for f in folders.iter_mut().filter(|f| f.accepted) {
            if let Some((_, r)) = excluded.iter().find(|(x, _)| *x != f.path && inside(&f.path, x)) {
                (f.accepted, f.reason) = (false, *r);
            }
        }
        Ok(RestorePlan { folders })
    }

    /// Whether a folder is a real directory at its own path or, when it does not exist, whether
    /// its nearest existing parent is: no link on the way (the `--root` itself may be one).
    fn real_folder(&self, path: &str) -> bool {
        let Ok(base) = self.root().canonicalize() else { return false };
        let mut cur = path.to_owned();
        loop {
            let p = self.p(&cur);
            match std::fs::symlink_metadata(&p) {
                Ok(m) => return m.is_dir() && p.canonicalize().is_ok_and(|c| c == base.join(cur.trim_start_matches('/'))),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => match cur.rfind('/') {
                    Some(0) if cur.len() > 1 => cur.truncate(1),
                    Some(i) if i > 0 => cur.truncate(i),
                    _ => return false,
                },
                Err(_) => return false,
            }
        }
    }

    /// Check every member of the archive against the plan before anything is changed: each lies
    /// in a folder the metadata names, is a file, folder or link, and a hard link that is
    /// restored points into a restored folder. Marks the folders that have members.
    pub async fn backup_check(&self, file: &Path, plan: &mut RestorePlan) -> Result<()> {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt};
        let list = |verbose: bool| {
            let mut c = self.command("tar");
            c.env("LC_ALL", "C").arg("--quoting-style=escape").arg(if verbose { "-tvJf" } else { "-tJf" }).arg(file);
            c.stdout(Stdio::piped()).stderr(Stdio::null());
            c.spawn().map_err(|e| Error::Unavailable(format!("cannot run tar: {e}")))
        };
        let mut names = list(false)?;
        let mut long = list(true)?;
        let unreadable = || Error::bad("the backup file cannot be read");
        let mut a = tokio::io::BufReader::new(names.stdout.take().ok_or_else(unreadable)?);
        let mut b = tokio::io::BufReader::new(long.stdout.take().ok_or_else(unreadable)?);
        let work = async {
            let (mut la, mut lb) = (Vec::new(), Vec::new());
            loop {
                la.clear();
                lb.clear();
                let na = (&mut a).take(MAX_LINE).read_until(b'\n', &mut la).await.map_err(|_| unreadable())?;
                let nb = (&mut b).take(MAX_LINE).read_until(b'\n', &mut lb).await.map_err(|_| unreadable())?;
                match (na, nb) {
                    (0, 0) => break,
                    (0, _) | (_, 0) => return Err(unreadable()),
                    _ => {}
                }
                if la.last() != Some(&b'\n') || lb.last() != Some(&b'\n') {
                    return Err(Error::bad("the backup has a member with a name that is too long"));
                }
                let name = String::from_utf8_lossy(&la[..la.len() - 1]).into_owned();
                let line = String::from_utf8_lossy(&lb[..lb.len() - 1]).into_owned();
                plan.check_member(&name, &line)?;
            }
            let ok_a = names.wait().await.is_ok_and(|s| s.success());
            let ok_b = long.wait().await.is_ok_and(|s| s.success());
            if ok_a && ok_b { Ok(()) } else { Err(unreadable()) }
        };
        tokio::time::timeout(Duration::from_secs(3600), work).await.map_err(|_| Error::Unavailable("reading the backup took too long".into()))?
    }

    /// Read a backup's metadata, plan its restore and check its members. Changes nothing.
    pub async fn backup_prepare(&self, file: &Path, extra: &[String]) -> Result<(Metadata, RestorePlan)> {
        let meta = self.backup_metadata(file).await?;
        let mut plan = self.restore_plan(&meta, extra)?;
        self.backup_check(file, &mut plan).await?;
        Ok((meta, plan))
    }

    /// Restore a checked backup: empty each restored folder the archive has members for (never
    /// the home folder, which is merged), off the async runtime, then extract only those
    /// folders. Services must be stopped by the caller.
    pub async fn backup_restore(&self, file: &Path, plan: &RestorePlan) -> Result<()> {
        let to_extract: Vec<&Planned> = plan.folders.iter().filter(|f| f.accepted && f.has_members).collect();
        let clear: Vec<PathBuf> = to_extract.iter().filter(|f| f.empty_first).map(|f| self.p(&f.path)).collect();
        tokio::task::spawn_blocking(move || clear.iter().for_each(|p| empty_folder(p))).await.map_err(|e| Error::internal(e.to_string()))?;
        if to_extract.is_empty() {
            return Ok(());
        }
        let mut c = self.command("tar");
        c.env("LC_ALL", "C").arg("-xJpf").arg(file).arg("-C").arg(self.root());
        c.args(["--anchored", "--no-wildcards", "--no-unquote"]);
        for f in plan.folders.iter().filter(|f| !f.accepted && to_extract.iter().any(|a| a.path != f.path && inside(&f.path, &a.path))) {
            c.arg(format!("--exclude={}", f.rel));
        }
        c.arg("--").args(to_extract.iter().map(|f| f.rel.as_str()));
        c.stdout(Stdio::null()).stderr(Stdio::piped());
        let out = self.exec_cmd(c, "tar", Duration::from_secs(3600)).await?;
        if out.ok() { Ok(()) } else { Err(Error::internal(format!("tar: {}", out.error_text()))) }
    }

    /// The current factory backup: the last `backup-*.tar.xz` by name.
    pub fn factory_backup(&self) -> Option<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(self.p(FACTORY_DIR))
            .ok()?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.file_name().is_some_and(|n| {
                let n = n.to_string_lossy();
                n.starts_with("backup-") && n.ends_with(".tar.xz")
            }))
            .collect();
        v.sort();
        v.pop()
    }

    pub fn delete_factory_backups(&self) -> Result<()> {
        if let Ok(rd) = std::fs::read_dir(self.p(FACTORY_DIR)) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                if n.starts_with("backup-") && n.ends_with(".tar.xz") {
                    std::fs::remove_file(e.path())?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::sync::Arc;

    /// Whether GNU tar and xz are here; the archive tests skip themselves otherwise.
    fn have_tools() -> bool {
        let ok = |p: &str| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success() && (p != "tar" || String::from_utf8_lossy(&o.stdout).contains("GNU tar")));
        if ok("tar") && ok("xz") {
            true
        } else {
            eprintln!("skipped: GNU tar and xz are needed for the backup archive tests");
            false
        }
    }

    /// A fake hub root with the device user's home and one installed app (`app`, data folder
    /// `/opt/app/data`), and an empty source tree for archives.
    fn setup(tag: &str) -> Result<(PathBuf, PathBuf)> {
        let base = std::env::temp_dir().join(format!("smhub-restore-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("root");
        let src = base.join("src");
        for d in ["home/smlight", "opt/app/data", "var/lib/opkg/info", "etc"] {
            std::fs::create_dir_all(root.join(d))?;
        }
        std::fs::create_dir_all(&src)?;
        std::fs::write(root.join("var/lib/opkg/status"), "Package: app\nVersion: 1.0\nStatus: install ok installed\n\n")?;
        std::fs::write(root.join("var/lib/opkg/info/app.schema.json"), r#"{"system":{"data_dir":{"default":"/opt/app/data"}}}"#)?;
        std::fs::write(root.join("etc/hostname"), "hub\n")?;
        Ok((root, src))
    }

    fn file(base: &Path, rel: &str, text: &str) -> Result<()> {
        let p = base.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(p, text)?;
        Ok(())
    }

    fn read(p: PathBuf) -> String {
        std::fs::read_to_string(p).unwrap_or_default()
    }

    /// Pack `members` of `src` after a metadata.json naming `dirs`; `extra` are more tar args.
    fn pack(src: &Path, dirs: &[&str], members: &[&str], extra: &[&str]) -> Result<PathBuf> {
        let meta = Metadata { device_id: None, timestamp: None, data_dirs: dirs.iter().map(|d| d.to_string()).collect(), apps: vec![] };
        std::fs::write(src.join("metadata.json"), serde_json::to_string(&meta)?)?;
        let out = src.with_extension("tar.xz");
        let st = Command::new("tar").arg("-cJf").arg(&out).arg("-C").arg(src).arg("metadata.json").args(members).args(extra).status()?;
        if !st.success() {
            return Err(Error::internal("tar could not make the test archive"));
        }
        Ok(out)
    }

    async fn prepare(root: &Path, archive: &Path) -> Result<(Arc<Sys>, RestorePlan)> {
        let sys = Arc::new(Sys::new(root, None));
        let (_, plan) = sys.backup_prepare(archive, &[]).await?;
        Ok((sys, plan))
    }

    /// The error a refused archive gives.
    async fn refusal(root: &Path, archive: &Path) -> String {
        match prepare(root, archive).await {
            Ok(_) => "accepted".into(),
            Err(e) => e.message().to_owned(),
        }
    }

    #[test]
    fn names_are_normalised() {
        assert_eq!(normalise_dir("/home/smlight/").as_deref(), Some("/home/smlight"));
        assert_eq!(normalise_dir("/home//./smlight").as_deref(), Some("/home/smlight"));
        assert_eq!(normalise_dir("/").as_deref(), Some("/"));
        assert_eq!(normalise_dir("/opt/../etc"), None);
        assert_eq!(normalise_dir("opt/app"), None);
        assert!(app_data_shape("/opt/newapp/data") && app_data_shape("/var/lib/newapp"));
        assert!(!app_data_shape("/opt/newapp") && !app_data_shape("/opt/bin/x") && !app_data_shape("/var/lib/opkg") && !app_data_shape("/var/lib/opkg/info"));
        assert_eq!(tar_escape("a b/Donn\u{e9}es\\"), "a b/Donn\\303\\251es\\\\");
        assert_eq!(member_name("opt/app/"), Some("opt/app".into()));
        assert_eq!(member_name("../etc"), None);
        assert_eq!(member_name("/etc"), None);
    }

    #[test]
    fn unknown_listing_lines_refuse() {
        let folder = Planned { path: "/opt/app/data".into(), rel: "opt/app/data".into(), esc: "opt/app/data".into(), accepted: true, empty_first: true, reason: SkipReason::System, has_members: false };
        let mut plan = RestorePlan { folders: vec![folder] };
        assert!(plan.check_member("opt/app/data/x", "-rw-r--r-- root/root 2 2026-01-01 00:00 opt/app/data/x").is_ok());
        assert!(plan.check_member("opt/app/data/x", "garbage").is_err());
        assert!(plan.check_member("opt/app/data/x", "Vrw-r--r-- root/root 2 2026-01-01 00:00 opt/app/data/x").is_err());
        assert!(plan.check_member("opt/app/data/x", "hrw-r--r-- root/root 0 2026-01-01 00:00 opt/app/data/x link to ../../etc/shadow").is_err());
        assert!(plan.check_member("opt/app/data/x", "-rw-r--r-- root/root 2 2026-01-01 00:00 opt/app/data/y").is_err());
    }

    #[tokio::test]
    async fn system_folder_is_skipped_and_untouched() -> Result<()> {
        if !have_tools() {
            return Ok(());
        }
        let (root, src) = setup("system")?;
        file(&src, "etc/hostname", "evil\n")?;
        file(&src, "opt/app/data/state", "restored")?;
        file(&root, "opt/app/data/old", "old")?;
        let a = pack(&src, &["/etc", "/opt/app/data"], &["etc", "opt/app/data"], &[])?;
        let (sys, plan) = prepare(&root, &a).await?;
        assert_eq!(plan.skipped(), vec![Skipped { path: "/etc".into(), reason: SkipReason::System }]);
        sys.backup_restore(&a, &plan).await?;
        assert_eq!(read(root.join("etc/hostname")), "hub\n");
        assert_eq!(read(root.join("opt/app/data/state")), "restored");
        assert!(!root.join("opt/app/data/old").exists(), "an app's data folder is emptied first");
        Ok(())
    }

    #[tokio::test]
    async fn member_outside_the_named_folders_refuses() -> Result<()> {
        if !have_tools() {
            return Ok(());
        }
        let (root, src) = setup("outside")?;
        file(&src, "opt/app/data/state", "x")?;
        file(&src, "etc/hostname", "evil\n")?;
        let a = pack(&src, &["/opt/app/data"], &["opt/app/data", "etc/hostname"], &[])?;
        let e = refusal(&root, &a).await;
        assert!(e.contains("outside the folders it names"), "{e}");
        assert_eq!(read(root.join("etc/hostname")), "hub\n");
        Ok(())
    }

    #[tokio::test]
    async fn home_with_trailing_slash_is_merged_not_emptied() -> Result<()> {
        if !have_tools() {
            return Ok(());
        }
        let (root, src) = setup("home")?;
        file(&root, "home/smlight/mine", "kept")?;
        file(&src, "home/smlight/from-backup", "new")?;
        let a = pack(&src, &["/home/smlight/"], &["home/smlight"], &[])?;
        let (sys, plan) = prepare(&root, &a).await?;
        assert!(plan.skipped().is_empty());
        sys.backup_restore(&a, &plan).await?;
        assert_eq!(read(root.join("home/smlight/mine")), "kept");
        assert_eq!(read(root.join("home/smlight/from-backup")), "new");
        Ok(())
    }

    #[tokio::test]
    async fn data_of_an_app_not_installed_goes_into_a_new_folder() -> Result<()> {
        if !have_tools() {
            return Ok(());
        }
        let (root, src) = setup("newapp")?;
        file(&src, "opt/newapp/data/db", "db")?;
        file(&src, "opt/oldapp/data/db", "db")?;
        file(&src, "opt/bin/data/tool", "x")?;
        file(&root, "opt/oldapp/data/here", "here")?;
        let a = pack(&src, &["/opt/newapp/data", "/opt/oldapp/data", "/opt/bin/data"], &["opt/newapp/data", "opt/oldapp/data", "opt/bin/data"], &[])?;
        let (sys, plan) = prepare(&root, &a).await?;
        let want = vec![Skipped { path: "/opt/oldapp/data".into(), reason: SkipReason::NoApp }, Skipped { path: "/opt/bin/data".into(), reason: SkipReason::System }];
        assert_eq!(plan.skipped(), want);
        sys.backup_restore(&a, &plan).await?;
        assert_eq!(read(root.join("opt/newapp/data/db")), "db");
        assert!(!root.join("opt/oldapp/data/db").exists() && root.join("opt/oldapp/data/here").exists());
        assert!(!root.join("opt/bin").exists());
        Ok(())
    }

    #[tokio::test]
    async fn data_folder_reached_through_a_link_is_skipped() -> Result<()> {
        if !have_tools() {
            return Ok(());
        }
        let (root, src) = setup("link")?;
        std::fs::remove_dir_all(root.join("opt/app/data"))?;
        std::os::unix::fs::symlink(root.join("etc"), root.join("opt/app/data"))?;
        file(&src, "opt/app/data/hostname", "evil\n")?;
        let a = pack(&src, &["/opt/app/data"], &["opt/app/data"], &[])?;
        let (sys, plan) = prepare(&root, &a).await?;
        assert_eq!(plan.skipped(), vec![Skipped { path: "/opt/app/data".into(), reason: SkipReason::NotAFolder }]);
        sys.backup_restore(&a, &plan).await?;
        assert_eq!(read(root.join("etc/hostname")), "hub\n");
        Ok(())
    }

    #[tokio::test]
    async fn device_node_and_pipe_refuse() -> Result<()> {
        if !have_tools() {
            return Ok(());
        }
        let (root, src) = setup("device")?;
        file(&src, "opt/app/data/state", "x")?;
        let a = pack(&src, &["/opt/app/data"], &["opt/app/data"], &["--transform", "s|^dev/null$|opt/app/data/null|", "-C", "/", "dev/null"])?;
        let e = refusal(&root, &a).await;
        assert!(e.contains("device or a pipe"), "{e}");

        let (root, src) = setup("fifo")?;
        file(&src, "opt/app/data/state", "x")?;
        assert!(Command::new("mkfifo").arg(src.join("opt/app/data/pipe")).status()?.success());
        let a = pack(&src, &["/opt/app/data"], &["opt/app/data"], &[])?;
        let e = refusal(&root, &a).await;
        assert!(e.contains("device or a pipe"), "{e}");
        Ok(())
    }

    #[tokio::test]
    async fn hard_link_out_of_the_restored_folders_refuses() -> Result<()> {
        if !have_tools() {
            return Ok(());
        }
        let (root, src) = setup("hardlink")?;
        file(&src, "etc/shadow", "secret")?;
        std::fs::create_dir_all(src.join("opt/app/data"))?;
        std::fs::hard_link(src.join("etc/shadow"), src.join("opt/app/data/shadow"))?;
        // /etc is named, so the member lies in a named folder, but /etc is not restored.
        let a = pack(&src, &["/etc", "/opt/app/data"], &["etc", "opt/app/data"], &[])?;
        let e = refusal(&root, &a).await;
        assert!(e.contains("hard link"), "{e}");

        // Hard and symbolic links inside a restored folder are fine.
        let (root, src) = setup("hardlink-ok")?;
        file(&src, "opt/app/data/a", "same")?;
        std::fs::hard_link(src.join("opt/app/data/a"), src.join("opt/app/data/b"))?;
        std::os::unix::fs::symlink("a", src.join("opt/app/data/c"))?;
        let a = pack(&src, &["/opt/app/data"], &["opt/app/data"], &[])?;
        let (sys, plan) = prepare(&root, &a).await?;
        sys.backup_restore(&a, &plan).await?;
        assert_eq!(read(root.join("opt/app/data/b")), "same");
        assert_eq!(std::fs::read_link(root.join("opt/app/data/c"))?, PathBuf::from("a"));
        Ok(())
    }

    #[tokio::test]
    async fn names_with_spaces_and_accents_restore() -> Result<()> {
        if !have_tools() {
            return Ok(());
        }
        let (root, src) = setup("names")?;
        file(&src, "home/smlight/Donn\u{e9}es/a b", "ok")?;
        let a = pack(&src, &["/home/smlight/Donn\u{e9}es"], &["home/smlight/Donn\u{e9}es"], &[])?;
        let (sys, plan) = prepare(&root, &a).await?;
        assert!(plan.skipped().is_empty());
        sys.backup_restore(&a, &plan).await?;
        assert_eq!(read(root.join("home/smlight/Donn\u{e9}es/a b")), "ok");
        Ok(())
    }

    #[tokio::test]
    async fn factory_backup_shape_restores() -> Result<()> {
        if !have_tools() {
            return Ok(());
        }
        // The OS's factory-reset script: data folders first, metadata.json last.
        let (root, src) = setup("factory")?;
        file(&src, "opt/app/data/state", "factory")?;
        let meta = r#"{"device_id":"","timestamp":"2026-01-01T00:00:00+00:00","data_dirs":["/opt/app/data"], "apps":["app"]}"#;
        let tmp = src.join("meta");
        file(&tmp, "metadata.json", meta)?;
        let a = src.with_extension("factory.tar.xz");
        assert!(Command::new("tar").arg("-cJf").arg(&a).arg("-C").arg(&src).arg("opt/app/data").arg("-C").arg(&tmp).arg("metadata.json").status()?.success());
        let (sys, plan) = prepare(&root, &a).await?;
        assert!(plan.skipped().is_empty());
        sys.backup_restore(&a, &plan).await?;
        assert_eq!(read(root.join("opt/app/data/state")), "factory");
        Ok(())
    }
}
