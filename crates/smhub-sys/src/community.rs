//! Community apps (D65): the list is a small static site on GitHub, and each app is a package in
//! the newest release of its author's repository. opkg installs, updates and removes it like any
//! other package.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use smhub_model::{Error, Result};

use crate::Sys;
use crate::packages::{INFO, Package, check_package, compare_versions};

/// `catalog.json`, `apps/<name>.json` for each app, and `icons/`. A later form of the list gets an
/// address of its own.
const LIST: &str = "https://smlight-smhub.github.io/smhub-community-apps/v1";
const GITHUB: &str = "https://github.com/";
/// [`Package::feed`] of an app that comes from here and not from an opkg feed.
pub const FEED: &str = "github";
/// What the list last said about the installed community apps, by name.
const KNOWN: &str = "/opt/smhub-services/config/community-apps.json";
/// Where packages are downloaded to: on the disk, `/tmp` is memory.
const WORK: &str = "/opt/smhub-services/community-work";
/// Icons of apps that are not installed, until the next restart.
const ICONS: &str = "/tmp/smhub-community-icons";

/// Most apps read from the list.
const MAX_APPS: usize = 2000;
/// Largest package.
const MAX_PACKAGE: u64 = 20 * 1024 * 1024;
/// Largest icon, and how many are kept.
const MAX_ICON: u64 = 32 * 1024;
const MAX_ICONS: usize = 200;

/// One app as the list describes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommunityApp {
    pub name: String,
    pub description: String,
    pub author: String,
    pub license: String,
    pub repository: String,
    /// The newest first. An older one is there for hubs that the newer ones are not for.
    pub releases: Vec<Release>,
    /// The description in other languages; not in the whole list, see [`Sys::community_texts`].
    #[serde(default)]
    pub descriptions: BTreeMap<String, String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub stars: u64,
    #[serde(default)]
    pub forks: u64,
    #[serde(default)]
    pub downloads: u64,
    #[serde(default)]
    pub updated: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub version: String,
    /// The package in the author's release, and its SHA-256.
    pub url: String,
    pub sha256: String,
    pub architecture: String,
    pub required_os: String,
    #[serde(default)]
    pub requires: Option<Requires>,
    #[serde(default)]
    pub depends: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub port: Option<u32>,
    /// The user its service runs as; `None` for an app without a service.
    #[serde(default)]
    pub runs_as: Option<String>,
}

/// What a release needs of a hub, beside the OS version of its control file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Requires {
    pub hub: Range,
    pub os: Range,
    pub board: Range,
    pub models: Vec<String>,
    pub not_models: Vec<String>,
    pub features: Vec<String>,
    /// What a later list may ask for and this version does not know: never met.
    #[serde(flatten)]
    pub other: BTreeMap<String, serde_json::Value>,
}

/// Both ends count.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Range {
    pub oldest: Option<String>,
    pub newest: Option<String>,
}

/// What this hub is, to compare with [`Requires`]. What is not known excludes nothing.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    pub hub: String,
    pub os: Option<String>,
    pub board: Option<String>,
    pub model: String,
    pub features: BTreeSet<String>,
}

/// One thing that keeps an app off this hub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Need {
    /// `os`, `hub`, `board`: at least this version. `os_newest`, `hub_newest`, `board_newest`: at
    /// most this one. `feature`, `model` (one of these, with commas), `not_model`, `other`.
    pub kind: String,
    pub value: String,
}

/// An app that was taken off the list because it does harm, or must not be used any more.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Withdrawn {
    pub name: String,
    pub reason: String,
    /// The hub stops it.
    pub harmful: bool,
}

/// An installed app: what the list last said, and which release is for this hub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Known {
    pub app: CommunityApp,
    pub release: usize,
    #[serde(default)]
    pub needs: Vec<Need>,
    #[serde(default)]
    pub withdrawn: Option<Withdrawn>,
}

/// What the list says about one name.
pub enum Answer {
    App(Box<CommunityApp>),
    Withdrawn(Withdrawn),
    Unknown,
}

fn only(s: &str, extra: &str) -> bool {
    !s.is_empty() && s.len() <= 100 && s.chars().all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
}

fn line(s: &str, max: usize) -> bool {
    !s.trim().is_empty() && s.len() <= max && !s.chars().any(char::is_control)
}

/// Whether `version` is at most `newest`, compared as far as `newest` goes: 2.4.7 is within 2.4.
fn at_most(version: &str, newest: &str) -> bool {
    let parts = newest.split('.').count();
    let cut: Vec<&str> = version.split(['.', '-', '~']).take(parts).collect();
    compare_versions(&cut.join("."), newest) <= 0
}

/// `nano` is the Nano alone, `nanomr` every Nano MR.
fn is_model(model: &str, family: &str) -> bool {
    match family {
        "nano" => model.starts_with("nano") && !model.starts_with("nanomr"),
        "nanomr" => model.starts_with("nanomr"),
        f => model == f,
    }
}

impl Release {
    fn valid(&self, repository: &str) -> bool {
        only(&self.version, ".+-~")
            && self.version.starts_with(|c: char| c.is_ascii_digit())
            && self.url.strip_prefix(repository).and_then(|u| u.strip_prefix("/releases/download/")).is_some_and(|f| {
                f.len() <= 300 && f.ends_with(".ipk") && f.split('/').count() == 2 && f.chars().all(|c| c.is_ascii_alphanumeric() || "/%.+-_~".contains(c))
            })
            && self.sha256.len() == 64
            && only(&self.sha256, "")
            && matches!(self.architecture.as_str(), "all" | "riscv64")
            && only(&self.required_os, ".")
            && self.depends.as_deref().is_none_or(|d| line(d, 1000))
            && self.runs_as.as_deref().is_none_or(|u| only(u, "_-"))
    }

    /// What this hub lacks for it; empty when it fits.
    pub fn needs(&self, hub: &Facts) -> Vec<Need> {
        let mut out = Vec::new();
        let mut need = |kind: &str, value: &str| out.push(Need { kind: kind.into(), value: value.into() });
        let none = Requires::default();
        let r = self.requires.as_ref().unwrap_or(&none);
        let os = Range { oldest: Some(self.required_os.clone()), newest: r.os.newest.clone() };
        for (kind, range, have) in [("os", &os, hub.os.as_deref()), ("hub", &r.hub, Some(hub.hub.as_str())), ("board", &r.board, hub.board.as_deref())] {
            let Some(have) = have.filter(|h| h.starts_with(|c: char| c.is_ascii_digit())) else { continue };
            if let Some(v) = range.oldest.as_deref().filter(|v| compare_versions(have, v) < 0) {
                need(kind, v);
            }
            if let Some(v) = range.newest.as_deref().filter(|v| !at_most(have, v)) {
                need(&format!("{kind}_newest"), v);
            }
        }
        if !r.models.is_empty() && !r.models.iter().any(|m| is_model(&hub.model, m)) {
            need("model", &r.models.join(", "));
        }
        if r.not_models.iter().any(|m| is_model(&hub.model, m)) {
            need("not_model", &hub.model);
        }
        for f in r.features.iter().filter(|f| !hub.features.contains(*f)) {
            need("feature", f);
        }
        for k in r.other.keys() {
            need("other", k);
        }
        out
    }
}

impl CommunityApp {
    /// Whether every field is what it should be: they go into addresses, paths and pages.
    fn valid(&self) -> bool {
        let repo = self.repository.strip_prefix(GITHUB).and_then(|r| r.split_once('/'));
        check_package(&self.name).is_ok()
            && !self.name.starts_with("smhub")
            && repo.is_some_and(|(owner, name)| only(owner, "-") && only(name, "-._") && !name.starts_with('.'))
            && self.icon.as_deref().is_none_or(|i| icon_type(i).is_some())
            && line(&self.description, 1000)
            && self.descriptions.iter().all(|(k, v)| is_language(k) && line(v, 1000))
            && line(&self.author, 200)
            && line(&self.license, 100)
            && !self.releases.is_empty()
            && self.releases.iter().all(|r| r.valid(&self.repository))
    }

    /// The newest release that fits this hub, or the newest of all with what the hub lacks for it.
    pub fn pick(&self, hub: &Facts) -> (usize, Vec<Need>) {
        match self.releases.iter().position(|r| r.needs(hub).is_empty()) {
            Some(i) => (i, Vec::new()),
            None => (0, self.releases.first().map(|r| r.needs(hub)).unwrap_or_default()),
        }
    }

    /// The same as a package, as the feeds' packages are handled.
    pub fn package(&self, release: usize, installed: Option<&String>) -> Option<Package> {
        let r = self.releases.get(release)?;
        Some(Package {
            package: self.name.clone(),
            latest_version: r.version.clone(),
            version: installed.cloned(),
            description: Some(self.description.clone()),
            depends: r.depends.clone(),
            size: r.size,
            required_os: Some(r.required_os.clone()),
            section: Some("community".into()),
            homepage: Some(self.repository.clone()),
            feed: FEED.into(),
        })
    }
}

/// A language code of the list: `de`, `sr-latn`.
pub fn is_language(code: &str) -> bool {
    (2..=11).contains(&code.len()) && code.chars().all(|c| c.is_ascii_lowercase() || c == '-') && !code.starts_with('-')
}

/// The media type of an icon of the list, from its name; `None` when the name is not one.
pub fn icon_type(icon: &str) -> Option<&'static str> {
    let file = icon.strip_prefix("icons/")?;
    if !only(file, "-.") || file.starts_with('.') {
        return None;
    }
    match file.rsplit_once('.')?.1 {
        "svg" => Some("image/svg+xml"),
        "png" => Some("image/png"),
        _ => None,
    }
}

fn read(text: &str) -> Result<serde_json::Value> {
    let v: serde_json::Value = serde_json::from_str(text).map_err(|e| Error::Unavailable(format!("the list of community apps: {e}")))?;
    if v["format"] != 1 {
        return Err(Error::Unavailable("the list of community apps has a format this version does not know".into()));
    }
    Ok(v)
}

fn entry(v: serde_json::Value) -> Option<CommunityApp> {
    let name = v["name"].as_str().unwrap_or("?").to_owned();
    let app = serde_json::from_value::<CommunityApp>(v).ok().filter(CommunityApp::valid);
    if app.is_none() {
        tracing::warn!("community app {name:?}: its entry in the list is not understood");
    }
    app
}

/// The whole list, without the descriptions in other languages.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct List {
    pub apps: Vec<CommunityApp>,
    /// Those that some description is translated into.
    pub languages: Vec<String>,
}

/// `catalog.json`. What does not fit is left out.
fn parse_list(text: &str) -> Result<List> {
    let mut v = read(text)?;
    let languages = v["languages"].as_array().into_iter().flatten().filter_map(|l| l.as_str()).filter(|l| is_language(l)).map(str::to_owned).collect();
    let apps = match v["apps"].take() {
        serde_json::Value::Array(a) => a,
        _ => Vec::new(),
    };
    Ok(List { apps: apps.into_iter().take(MAX_APPS).filter_map(entry).collect(), languages })
}

/// What `apps/<name>.json` says.
fn parse_one(text: &str, name: &str) -> Result<Answer> {
    let mut v = read(text)?;
    if let Ok(w) = serde_json::from_value::<Withdrawn>(v["withdrawn"].take()) {
        return Ok(if w.name == name && line(&w.reason, 1000) { Answer::Withdrawn(w) } else { Answer::Unknown });
    }
    Ok(entry(v["app"].take()).filter(|a| a.name == name).map_or(Answer::Unknown, |a| Answer::App(Box::new(a))))
}

impl Sys {
    /// A file of the list; `None` when GitHub has no such file.
    async fn community_file(&self, name: &str) -> Result<Option<String>> {
        let url = format!("{LIST}/{name}");
        let args = ["-sSL", "--compressed", "--max-filesize", "4194304", "-m", "20", "-w", "\n%{http_code}", &url];
        let out = self.exec("curl", &args, Duration::from_secs(22)).await?;
        let no = |why: &str| Error::Unavailable(format!("cannot read the list of community apps: {why}"));
        if !out.ok() {
            return Err(no(&out.error_text()));
        }
        match out.stdout.rsplit_once('\n') {
            Some((body, "200")) => Ok(Some(body.to_owned())),
            Some((_, "404")) => Ok(None),
            Some((_, code)) => Err(no(&format!("GitHub answered {code}"))),
            None => Err(no("no answer")),
        }
    }

    /// The whole list, from GitHub.
    pub async fn community_list(&self) -> Result<List> {
        let text = self.community_file("catalog.json").await?.ok_or_else(|| Error::Unavailable("there is no list of community apps".into()))?;
        parse_list(&text)
    }

    /// The apps' descriptions in another language, by name.
    pub async fn community_texts(&self, language: &str) -> Result<BTreeMap<String, String>> {
        if !is_language(language) {
            return Ok(BTreeMap::new());
        }
        let Some(text) = self.community_file(&format!("i18n/{language}.json")).await? else { return Ok(BTreeMap::new()) };
        let texts: BTreeMap<String, String> = serde_json::from_value(read(&text)?["descriptions"].clone()).unwrap_or_default();
        Ok(texts.into_iter().filter(|(_, t)| line(t, 1000)).collect())
    }

    /// What the list says about one app, from GitHub.
    pub async fn community_app(&self, name: &str) -> Result<Answer> {
        check_package(name)?;
        match self.community_file(&format!("apps/{name}.json")).await? {
            Some(text) => parse_one(&text, name),
            None => Ok(Answer::Unknown),
        }
    }

    /// What the list last said about the installed community apps.
    pub fn community_known(&self) -> BTreeMap<String, Known> {
        let text = std::fs::read_to_string(self.p(KNOWN)).unwrap_or_default();
        let map: BTreeMap<String, Known> = serde_json::from_str(&text).unwrap_or_default();
        map.into_iter().filter(|(k, a)| *k == a.app.name && a.app.valid() && a.release < a.app.releases.len()).collect()
    }

    /// Keep what the list says about installed apps. Nothing is written when nothing changed.
    pub fn set_community_known(&self, known: &BTreeMap<String, Known>) -> Result<()> {
        if *known == self.community_known() {
            return Ok(());
        }
        let text = serde_json::to_vec_pretty(known).map_err(|e| Error::internal(format!("community apps: {e}")))?;
        crate::fsx::write_atomic(&self.p(KNOWN), &text)
    }

    /// An installed package that says it is a community app, from its own control file.
    pub(crate) fn community_by_hand(&self, name: &str, version: &str) -> Option<Package> {
        let text = std::fs::read_to_string(self.p(&format!("{INFO}/{name}.control"))).ok()?;
        let c = crate::packages::blocks(&text).into_iter().next()?;
        (c.get("section").map(String::as_str) == Some("community")).then(|| Package {
            package: name.to_owned(),
            latest_version: version.to_owned(),
            version: Some(version.to_owned()),
            description: c.get("description").map(|d| d.lines().next().unwrap_or("").to_owned()),
            depends: c.get("depends").cloned(),
            size: None,
            required_os: c.get("required-os-version").cloned(),
            section: Some("community".into()),
            homepage: c.get("homepage").cloned(),
            feed: FEED.into(),
        })
    }

    /// The installed packages that came from the list: their control file says so, and no feed
    /// offers a package of that name.
    pub fn community_installed(&self) -> Vec<String> {
        self.packages().into_iter().filter(|p| p.feed == FEED && p.version.is_some()).map(|p| p.package).collect()
    }

    /// Download an app's package and compare it with what the list says. The caller removes it
    /// afterwards ([`Sys::community_clean`]).
    pub async fn community_package(&self, app: &CommunityApp, release: usize) -> Result<PathBuf> {
        let Some(r) = app.releases.get(release).filter(|_| app.valid()) else {
            return Err(Error::internal(format!("{}: its entry in the list is not valid", app.name)));
        };
        self.community_clean(&app.name);
        let dir = self.p(WORK).join(&app.name);
        std::fs::create_dir_all(&dir).map_err(|e| Error::internal(format!("create {}: {e}", dir.display())))?;
        let ipk = dir.join(format!("{}.ipk", app.name));
        self.community_download(&r.url, &ipk, MAX_PACKAGE, Duration::from_secs(300)).await?;
        let p = ipk.clone();
        let sum = tokio::task::spawn_blocking(move || sha256_of(&p)).await.map_err(|e| Error::internal(format!("community app: {e}")))??;
        if !sum.eq_ignore_ascii_case(&r.sha256) {
            return Err(Error::internal(format!("{} is not the file the list describes; check for updates and try again", r.url)));
        }
        Ok(ipk)
    }

    async fn community_download(&self, url: &str, to: &Path, max: u64, limit: Duration) -> Result<()> {
        let (max, secs, to) = (max.to_string(), limit.as_secs().to_string(), to.to_string_lossy().into_owned());
        let out = self.exec("curl", &["-fsSL", "--max-filesize", &max, "-m", &secs, "-o", &to, url], limit + Duration::from_secs(2)).await?;
        if out.ok() { Ok(()) } else { Err(Error::Unavailable(format!("cannot download {url}: {}", out.error_text()))) }
    }

    /// Remove what [`Sys::community_package`] downloaded for an app.
    pub fn community_clean(&self, name: &str) {
        if check_package(name).is_ok() {
            let _ = std::fs::remove_dir_all(self.p(WORK).join(name));
            let _ = std::fs::remove_dir(self.p(WORK));
        }
    }

    /// An icon of the list, from memory or from GitHub.
    pub async fn community_icon(&self, icon: &str) -> Result<Vec<u8>> {
        if icon_type(icon).is_none() {
            return Err(Error::not_found("icon"));
        }
        let dir = self.p(ICONS);
        let file = dir.join(icon.trim_start_matches("icons/"));
        if let Ok(data) = std::fs::read(&file) {
            return Ok(data);
        }
        std::fs::create_dir_all(&dir).map_err(|e| Error::internal(format!("create {}: {e}", dir.display())))?;
        if std::fs::read_dir(&dir).map(|d| d.count()).unwrap_or(0) >= MAX_ICONS {
            for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let _ = std::fs::remove_file(e.path());
            }
        }
        let part = file.with_extension("part");
        let got = self.community_download(&format!("{LIST}/{icon}"), &part, MAX_ICON, Duration::from_secs(20)).await;
        let data = got.and_then(|()| std::fs::read(&part).map_err(|e| Error::internal(format!("icon: {e}"))));
        if data.is_ok() {
            let _ = std::fs::rename(&part, &file);
        } else {
            let _ = std::fs::remove_file(&part);
        }
        data
    }
}

fn sha256_of(p: &Path) -> Result<String> {
    use sha2::Digest;
    use std::io::Read;
    let no = |e: std::io::Error| Error::internal(format!("{}: {e}", p.display()));
    let mut f = std::fs::File::open(p).map_err(no)?;
    let mut sum = sha2::Sha256::new();
    let mut buf = [0u8; 16384];
    loop {
        let n = f.read(&mut buf).map_err(no)?;
        if n == 0 {
            return Ok(sum.finalize().iter().map(|b| format!("{b:02x}")).collect());
        }
        sum.update(&buf[..n]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, version: &str) -> serde_json::Value {
        serde_json::json!({
            "name": name, "description": "An example", "author": "someone", "license": "MIT", "repository": format!("https://github.com/someone/{name}"),
            "icon": format!("icons/{name}-0123456789ab.svg"), "category": "tools", "stars": 3, "forks": 1, "downloads": 12, "updated": "2026-12-19T22:00:00Z",
            "releases": [release(name, version, serde_json::Value::Null)],
        })
    }

    fn release(name: &str, version: &str, requires: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "version": version, "url": format!("https://github.com/someone/{name}/releases/download/v{version}/{name}_{version}_all.ipk"),
            "sha256": "ab".repeat(32), "architecture": "all", "depends": null, "required_os": "1.0.0", "requires": requires, "port": 8190, "size": 1234, "changed": "x",
        })
    }

    #[test]
    fn the_list() -> Result<()> {
        let good = app("my-app", "1.0.0-1");
        let list = |apps: Vec<serde_json::Value>| serde_json::json!({ "format": 1, "withdrawn": {}, "apps": apps }).to_string();
        let got = parse_list(&list(vec![good.clone()]))?.apps;
        assert_eq!((got.len(), got[0].stars, got[0].downloads, got[0].releases[0].port), (1, 3, 12, Some(8190)));
        let one = |v: serde_json::Value| parse_one(&v.to_string(), "my-app");
        assert!(matches!(one(serde_json::json!({ "format": 1, "app": good }))?, Answer::App(a) if *a == got[0]));
        assert!(matches!(one(serde_json::json!({ "format": 1, "app": app("other", "1.0-1") }))?, Answer::Unknown));
        let w = serde_json::json!({ "format": 1, "withdrawn": { "name": "my-app", "reason": "It sends passwords away", "harmful": true } });
        assert!(matches!(one(w)?, Answer::Withdrawn(w) if w.harmful));
        assert!(parse_list(&serde_json::json!({ "format": 2, "apps": [] }).to_string()).is_err());
        assert!(parse_list("not json").is_err());
        // a later list may say more
        let mut more = good.clone();
        more["something"] = true.into();
        assert_eq!(parse_list(&list(vec![more]))?.apps, got);
        let l = parse_list(&serde_json::json!({ "format": 1, "languages": ["de", "../x", 5], "apps": [] }).to_string())?;
        assert_eq!(l.languages, ["de"]);
        for (field, value) in [
            ("/name", "../x"), ("/name", "smhub-services"), ("/name", "My App"), ("/releases/0/version", "1.0 -1"), ("/releases/0/version", ""), ("/releases/0/sha256", "abc"),
            ("/releases/0/url", "https://github.com/someone/other/releases/download/v1/x.ipk"), ("/releases/0/url", "https://github.com/someone/my-app/releases/download/../../x.ipk"),
            ("/releases/0/url", "https://github.com/someone/my-app/releases/download/v1/x.ipk?y"), ("/icon", "icons/../x.svg"), ("/icon", "https://example.com/x.svg"),
            ("/repository", "https://example.com/a/b"), ("/repository", "https://github.com/a/b/../c"), ("/repository", "https://github.com/a"), ("/repository", "https://github.com/a/.."),
            ("/releases/0/architecture", "amd64"), ("/description", "two\nlines"), ("/releases/0/depends", "python3\nProvides: x"), ("/releases/0/required_os", "1.0\n"),
        ] {
            let mut bad = good.clone();
            if let Some(v) = bad.pointer_mut(field) {
                *v = value.into();
            }
            assert_eq!(parse_list(&list(vec![bad, good.clone()]))?.apps.len(), 1, "{field}: {value:?}");
        }
        Ok(())
    }

    #[test]
    fn the_release_for_a_hub() -> Result<()> {
        let hub = Facts {
            hub: "2.3.0-1~dev1".into(),
            os: Some("1.0.2".into()),
            board: Some("1.01".into()),
            model: "nanomr4".into(),
            features: ["wifi", "bluetooth"].map(String::from).into(),
        };
        let needs = |requires: serde_json::Value| -> Result<Vec<(String, String)>> {
            let r: Release = serde_json::from_value(release("my-app", "1.0.0-1", requires))?;
            Ok(r.needs(&hub).into_iter().map(|n| (n.kind, n.value)).collect())
        };
        for fits in [
            serde_json::json!(null), serde_json::json!({}), serde_json::json!({ "hub": { "oldest": "2.3.0" } }), serde_json::json!({ "hub": { "newest": "2.3" } }),
            serde_json::json!({ "board": { "oldest": "0.97", "newest": "1.01" } }), serde_json::json!({ "os": { "newest": "1.0" } }),
            serde_json::json!({ "models": ["premium", "nanomr"] }), serde_json::json!({ "not_models": ["nano"] }), serde_json::json!({ "features": ["wifi"] }),
        ] {
            assert_eq!(needs(fits.clone())?, [], "{fits}");
        }
        for (requires, kind, value) in [
            (serde_json::json!({ "hub": { "oldest": "2.4" } }), "hub", "2.4"), (serde_json::json!({ "hub": { "newest": "2.2" } }), "hub_newest", "2.2"),
            (serde_json::json!({ "board": { "oldest": "2.00" } }), "board", "2.00"), (serde_json::json!({ "board": { "newest": "1.00" } }), "board_newest", "1.00"),
            (serde_json::json!({ "os": { "newest": "1.0.1" } }), "os_newest", "1.0.1"), (serde_json::json!({ "models": ["essential", "nano"] }), "model", "essential, nano"),
            (serde_json::json!({ "not_models": ["nanomr"] }), "not_model", "nanomr4"), (serde_json::json!({ "features": ["wifi", "ambient_light"] }), "feature", "ambient_light"),
            (serde_json::json!({ "country": ["CH"] }), "other", "country"),
        ] {
            assert_eq!(needs(requires.clone())?, [(kind.to_owned(), value.to_owned())], "{requires}");
        }
        // what is not known excludes nothing
        let r: Release = serde_json::from_value(release("my-app", "1.0.0-1", serde_json::json!({ "board": { "oldest": "2.00" } })))?;
        assert!(r.needs(&Facts { board: None, ..hub.clone() }).is_empty());
        // the newest that fits; or the newest of all, with the reason
        let mut a = app("my-app", "3.0.0-1");
        a["releases"] = serde_json::json!([
            release("my-app", "3.0.0-1", serde_json::json!({ "features": ["ambient_light"] })), release("my-app", "2.0.0-1", serde_json::json!({ "board": { "newest": "1.01" } })),
            release("my-app", "1.0.0-1", serde_json::Value::Null),
        ]);
        let mut a: CommunityApp = serde_json::from_value(a)?;
        assert_eq!(a.pick(&hub), (1, vec![]));
        assert_eq!(a.package(1, None).map(|p| p.latest_version).as_deref(), Some("2.0.0-1"));
        a.releases.truncate(1);
        assert_eq!(a.pick(&hub), (0, vec![Need { kind: "feature".into(), value: "ambient_light".into() }]));
        Ok(())
    }

    /// Only the file that the list describes is handed to opkg, and an icon is asked for once.
    #[cfg(unix)]
    #[tokio::test]
    async fn downloads() -> std::io::Result<()> {
        use crate::testing::script;
        let root = std::env::temp_dir().join(format!("smhub-community-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin)?;
        // curl: the last argument is the address; the file after -o gets the content
        let r = root.display();
        script(&bin.join("curl"), &format!("#!/bin/sh\nfor a; do u=$a; done\necho \"$u\" >> {r}/asked\nwhile [ \"$1\" != -o ]; do shift; done\nprintf hello > \"$2\"\n"))?;
        let sys = Sys::new(&root, Some(&bin));
        let mut a: CommunityApp = serde_json::from_value(app("my-app", "1.0.0-1"))?;
        let e = sys.community_package(&a, 0).await;
        assert!(e.is_err_and(|e| e.message().contains("not the file the list describes")));
        a.releases[0].sha256 = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824".into();
        let ipk = sys.community_package(&a, 0).await.map_err(|e| std::io::Error::other(e.message().to_owned()))?;
        assert_eq!(std::fs::read_to_string(&ipk)?, "hello");
        sys.community_clean("my-app");
        assert!(!root.join("opt/smhub-services/community-work").exists());
        std::fs::remove_file(root.join("asked"))?;
        for _ in 0..2 {
            assert!(sys.community_icon("icons/my-app-0123456789ab.svg").await.is_ok_and(|d| d == b"hello"));
        }
        assert_eq!(std::fs::read_to_string(root.join("asked"))?, format!("{LIST}/icons/my-app-0123456789ab.svg\n"));
        assert!(sys.community_icon("icons/../../etc/passwd").await.is_err());
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }
}
