//! Community apps (D65): the whole list is read from GitHub when somebody opens the Community
//! tab, and kept for ten minutes. The check for updates asks only about the apps that are
//! installed, so a hub without any asks nothing.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use smhub_model::time::now_unix;
use smhub_model::{Error, Result};
use smhub_sys::community::{Answer, CommunityApp, FEED, Facts, Known, List, Need};
use smhub_sys::packages::Package;

use crate::apps;
use crate::state::{AppState, lock};

/// How long the list is kept in memory.
const LIST_KEPT_S: i64 = 600;
/// The check that follows the OS's daily `opkg update` runs at most this often.
const CHECK_EVERY_S: i64 = 12 * 3600;
/// Apps that need other apps of the list, one after the other.
const MAX_DEPTH: usize = 4;

/// The list as last read: when, and the descriptions of the one language that was asked for last.
#[derive(Clone)]
pub struct Kept {
    at: i64,
    list: std::sync::Arc<List>,
    texts: Option<(String, std::sync::Arc<BTreeMap<String, String>>)>,
}

/// What this hub is, for the requirements of an app.
pub async fn facts(hub: &AppState) -> Facts {
    let found = crate::resources::features(hub).await;
    let mut features: BTreeSet<String> = found.as_object().into_iter().flatten().filter(|(_, v)| **v == true).map(|(k, _)| k.clone()).collect();
    let model = hub.sys.model();
    for r in &model.radios {
        features.insert(
            match r.vendor {
                smhub_model::hardware::Vendor::Silabs => "silabs_radio",
                smhub_model::hardware::Vendor::Ti => "ti_radio",
            }
            .to_owned(),
        );
    }
    Facts { hub: hub.cfg.version.clone(), os: hub.sys.os_version(), board: hub.sys.eeprom().map(|e| e.hw_rev.clone()), model: model.model.clone(), features }
}

/// The list, from memory or from GitHub.
async fn all(hub: &AppState) -> Result<Kept> {
    let kept = |hub: &AppState| lock(&hub.community).clone().filter(|k| (0..LIST_KEPT_S).contains(&(now_unix() - k.at)));
    if let Some(a) = kept(hub) {
        return Ok(a);
    }
    let _one_reader = hub.community_read.lock().await;
    if let Some(a) = kept(hub) {
        return Ok(a);
    }
    let k = Kept { at: now_unix(), list: std::sync::Arc::new(hub.sys.community_list().await?), texts: None };
    *lock(&hub.community) = Some(k.clone());
    Ok(k)
}

/// The descriptions in the user's language, where the list has any. Without them the English ones show.
async fn texts(hub: &AppState, k: &Kept, language: &str) -> std::sync::Arc<BTreeMap<String, String>> {
    if let Some((_, t)) = k.texts.as_ref().filter(|(l, _)| l == language) {
        return std::sync::Arc::clone(t);
    }
    let base = language.split('-').next().unwrap_or(language);
    let Some(code) = [language, base].into_iter().find(|c| k.list.languages.iter().any(|l| l == c)) else { return Default::default() };
    let t = match hub.sys.community_texts(code).await {
        Ok(t) => std::sync::Arc::new(t),
        Err(e) => {
            tracing::warn!("community apps in {code}: {}", e.message());
            return Default::default();
        }
    };
    if let Some(kept) = lock(&hub.community).as_mut() {
        kept.texts = Some((language.to_owned(), std::sync::Arc::clone(&t)));
    }
    t
}

/// What an app's page and tile show beside what every app has.
fn more(app: &CommunityApp, release: usize, needs: &[Need]) -> Value {
    json!({
        "author": app.author, "license": app.license, "repository": app.repository, "category": app.category, "stars": app.stars, "forks": app.forks,
        "downloads": app.downloads, "updated": app.updated, "needs": needs, "runs_as": app.releases.get(release).and_then(|r| r.runs_as.as_ref()),
        "icon": app.icon.as_ref().map(|i| format!("/api/v2/community-apps/{i}")),
    })
}

/// Add what only community apps have to an app's summary or detail.
fn extend(v: &mut Value, app: &CommunityApp, release: usize, needs: &[Need]) {
    v["community"] = more(app, release, needs);
    if !needs.is_empty() {
        v["compatible"] = false.into();
    }
    if v["icon"].is_null() {
        v["icon"] = v["community"]["icon"].clone();
    }
}

/// `GET /community-apps`.
pub async fn list(hub: &AppState, language: &str) -> Result<Value> {
    let kept = all(hub).await?;
    let (list, texts) = (&kept.list.apps, texts(hub, &kept, language).await);
    let (c, f) = (apps::ctx(hub).await?, facts(hub).await);
    let installed = hub.sys.installed_packages();
    let mut out = Vec::with_capacity(list.len());
    for a in list {
        // a package of our own feeds wins over a name of the list
        if c.packages.iter().any(|p| p.package == a.name && p.feed != FEED) {
            continue;
        }
        let (release, needs) = a.pick(&f);
        let Some(p) = a.package(release, installed.get(&a.name)) else { continue };
        let mut v = apps::summary(hub, &c, &p);
        extend(&mut v, a, release, &needs);
        if let Some(t) = texts.get(&a.name) {
            v["description"] = t.as_str().into();
        }
        out.push(v);
    }
    Ok(json!({ "apps": out }))
}

/// An app that is not installed, for its own page: asked for alone, with its descriptions in every
/// language, or else from the list in memory.
pub async fn look_up(hub: &AppState, name: &str) -> Result<Option<(Package, CommunityApp)>> {
    let app = match hub.sys.community_app(name).await {
        Ok(Answer::App(a)) => *a,
        Ok(_) => return Ok(None),
        Err(e) => match lock(&hub.community).as_ref().and_then(|k| k.list.apps.iter().find(|a| a.name == name).cloned()) {
            Some(a) => a,
            None => return Err(e),
        },
    };
    let (release, _) = app.pick(&facts(hub).await);
    Ok(app.package(release, None).map(|p| (p, app)))
}

/// Complete an app's detail: what the list says, what the hub lacks, and whether it was withdrawn.
/// `found` is an app that is not installed.
pub async fn describe(hub: &AppState, name: &str, found: Option<&CommunityApp>, v: &mut Value) {
    if let Some(a) = found {
        let (release, needs) = a.pick(&facts(hub).await);
        extend(v, a, release, &needs);
        v["descriptions"] = json!(a.descriptions);
        return;
    }
    if let Some(k) = hub.sys.community_known().remove(name) {
        extend(v, &k.app, k.release, &k.needs);
        v["community"]["withdrawn"] = json!(k.withdrawn.map(|w| json!({ "reason": w.reason, "harmful": w.harmful })));
    }
}

/// Ask GitHub about the installed community apps, and only about those.
pub async fn check(hub: &AppState) -> Result<()> {
    *lock(&hub.community_checked) = now_unix();
    let installed = hub.sys.community_installed();
    let before = hub.sys.community_known();
    let mut known: BTreeMap<String, Known> = before.iter().filter(|(n, _)| installed.contains(n)).map(|(n, k)| (n.clone(), k.clone())).collect();
    let mut failed = None;
    let f = if installed.is_empty() { Facts::default() } else { facts(hub).await };
    for name in &installed {
        match hub.sys.community_app(name).await {
            Ok(Answer::App(a)) => {
                let (release, needs) = a.pick(&f);
                known.insert(name.clone(), Known { app: *a, release, needs, withdrawn: None });
            }
            Ok(Answer::Withdrawn(w)) => {
                if w.harmful && !before.get(name).is_some_and(|k| k.withdrawn.as_ref() == Some(&w)) {
                    tracing::warn!("community app {name} was withdrawn and is stopped: {}", w.reason);
                    let _ = apps::service(hub, name, "stop").await;
                    let _ = hub.sys.set_package_autostart(name, false).await;
                }
                if let Some(k) = known.get_mut(name) {
                    k.withdrawn = Some(w);
                }
            }
            // no longer in the list: it stays as it is
            Ok(Answer::Unknown) => {}
            Err(e) => failed = Some(e),
        }
    }
    hub.sys.set_community_known(&known)?;
    failed.map_or(Ok(()), Err)
}

/// Whether the check that follows the OS's daily one is due. Never on a hub without such an app.
pub fn due(hub: &AppState) -> bool {
    now_unix() - *lock(&hub.community_checked) >= CHECK_EVERY_S && !hub.sys.community_installed().is_empty()
}

/// Why an app cannot be installed, for the API's answer; the page says it in the user's language.
fn refused(name: &str, needs: &[Need]) -> Error {
    let list: Vec<String> = needs.iter().map(|n| format!("{} {}", n.kind, n.value)).collect();
    Error::Conflict(format!("{name} is not for this hub: {}", list.join(", ")))
}

/// The app as it is in the list now, before an install or update begins.
pub async fn find(hub: &AppState, name: &str) -> Result<CommunityApp> {
    match hub.sys.community_app(name).await? {
        Answer::App(a) => {
            let (_, needs) = a.pick(&facts(hub).await);
            if needs.is_empty() { Ok(*a) } else { Err(refused(name, &needs)) }
        }
        Answer::Withdrawn(w) => Err(Error::Conflict(format!("{name} was withdrawn: {}", w.reason))),
        Answer::Unknown => Err(Error::not_found(format!("app {name}"))),
    }
}

/// Download an app and install or update it, after the apps of the list it needs.
pub async fn install(hub: &AppState, app: CommunityApp) -> Result<()> {
    let f = facts(hub).await;
    let mut order = vec![app];
    let mut at = 0;
    // an app's needs go behind it, and the last is installed first
    while at < order.len() {
        let (release, needs) = order[at].pick(&f);
        if !needs.is_empty() {
            return Err(refused(&order[at].name, &needs));
        }
        let depends = order[at].releases.get(release).and_then(|r| r.depends.clone()).unwrap_or_default();
        for d in depends.split(',').filter_map(|d| d.split_whitespace().next()) {
            if hub.sys.package(d).is_some() || hub.sys.installed_packages().contains_key(d) || order.iter().any(|a| a.name == d) {
                continue;
            }
            if order.len() > MAX_DEPTH {
                return Err(Error::internal(format!("{} needs too many other apps", order[0].name)));
            }
            let needed = find(hub, d).await?;
            order.push(needed);
        }
        at += 1;
    }
    for a in order.into_iter().rev() {
        one(hub, a, &f).await?;
    }
    Ok(())
}

async fn one(hub: &AppState, app: CommunityApp, f: &Facts) -> Result<()> {
    let (release, needs) = app.pick(f);
    let version = app.releases.get(release).map(|r| r.version.clone()).unwrap_or_default();
    let name = app.name.clone();
    let result = async {
        let ipk = hub.sys.community_package(&app, release).await?;
        hub.sys.opkg(&["install", &ipk.to_string_lossy()], std::time::Duration::from_secs(1800)).await
    }
    .await;
    hub.sys.community_clean(&name);
    result?;
    // opkg exits 0 when it has nothing to do
    let now = hub.sys.installed_packages().get(&name).cloned();
    if now.as_deref() != Some(version.as_str()) {
        return Err(Error::internal(format!("opkg reported success, but {name} is {}; see {}", now.as_deref().unwrap_or("not installed"), smhub_sys::packages::OPKG_LOG)));
    }
    let mut known = hub.sys.community_known();
    known.insert(name, Known { app, release, needs, withdrawn: None });
    hub.sys.set_community_known(&known)
}

/// "Update all" for the community apps: each that has an update for this hub.
pub async fn upgrade_all(hub: &AppState) -> Result<()> {
    let names: Vec<String> = apps::offered(hub, None).into_iter().map(|o| o.0).filter(|n| hub.sys.package(n).is_some_and(|p| p.feed == FEED)).collect();
    let mut failed = None;
    for n in names {
        let r = match find(hub, &n).await {
            Ok(a) => install(hub, a).await,
            Err(e) => Err(e),
        };
        if let Err(e) = r {
            tracing::warn!("community app {n}: {}", e.message());
            failed = Some(e);
        }
    }
    failed.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::tests::{hub_in, script};

    const BASE: &str = "web/smlight-smhub.github.io/smhub-community-apps/v1";

    fn entry(name: &str, version: &str, depends: Option<&str>, requires: Value) -> Value {
        // a package of the stand-in opkg is one line: name, version
        let sum = {
            use sha2::Digest;
            sha2::Sha256::digest(format!("{name} {version}\n")).iter().map(|b| format!("{b:02x}")).collect::<String>()
        };
        json!({
            "name": name, "description": "An example", "descriptions": { "de": "Ein Beispiel" }, "author": "someone", "license": "MIT", "repository": format!("https://github.com/someone/{name}"),
            "category": "tools", "icon": null, "stars": 3, "forks": 0, "downloads": 7, "updated": "2026-12-19T22:00:00Z",
            "releases": [{ "version": version, "url": format!("https://github.com/someone/{name}/releases/download/v{version}/{name}.ipk"), "sha256": sum,
                "architecture": "all", "depends": depends, "required_os": "1.0.0", "requires": requires, "port": 8190, "size": 10, "changed": "x", "runs_as": "root" }],
        })
    }

    /// Put a list on the stand-in for GitHub.
    fn publish(root: &std::path::Path, apps: &[Value], withdrawn: Option<(&str, bool)>) -> Result<()> {
        let base = root.join(BASE);
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("apps"))?;
        std::fs::create_dir_all(base.join("i18n"))?;
        std::fs::write(base.join("i18n/de.json"), json!({ "format": 1, "descriptions": { "my-app": "Ein Beispiel" } }).to_string())?;
        std::fs::write(base.join("catalog.json"), json!({ "format": 1, "withdrawn": {}, "languages": ["de"], "apps": apps }).to_string())?;
        for a in apps {
            let (name, r) = (a["name"].as_str().unwrap_or(""), &a["releases"][0]);
            std::fs::write(base.join(format!("apps/{name}.json")), json!({ "format": 1, "app": a }).to_string())?;
            let file = root.join("web").join(r["url"].as_str().unwrap_or("").trim_start_matches("https://"));
            std::fs::create_dir_all(file.parent().unwrap_or(root))?;
            std::fs::write(file, format!("{name} {}\n", r["version"].as_str().unwrap_or("")))?;
        }
        if let Some((name, harmful)) = withdrawn {
            let w = json!({ "format": 1, "withdrawn": { "name": name, "reason": "It sends passwords away", "harmful": harmful } });
            std::fs::write(base.join(format!("apps/{name}.json")), w.to_string())?;
        }
        Ok(())
    }

    /// The whole way of a community app: seen, refused, installed with what it needs, updated, withdrawn.
    #[cfg(unix)]
    #[tokio::test]
    async fn from_the_list_to_the_hub() -> Result<()> {
        let (root, hub) = hub_in("community", &[("smhub-services", json!({})), ("nodejs", json!({}))], true)?;
        let r = root.display().to_string();
        std::fs::create_dir_all(root.join("var/lib/opkg/lists"))?;
        std::fs::create_dir_all(root.join("opt/smhub-services/config"))?;
        std::fs::create_dir_all(root.join("etc/init.d"))?;
        std::fs::write(root.join("etc/init.d/my-app"), "")?;
        std::fs::write(root.join("var/lib/opkg/lists/feed"), "Package: nodejs\nVersion: 1.0.0-1\n\nPackage: nodered\nVersion: 5.0.0-1\n\n")?;
        script(&root.join("bin/rc-service"), &format!("echo \"$*\" >> {r}/rc"))?;
        script(
            &root.join("bin/curl"),
            &format!("for a; do u=$a; done; echo \"$u\" >> {r}/asked; f={r}/web/${{u#https://}}\nwhile [ $# -gt 1 ]; do [ \"$1\" = -o ] && {{ cp \"$f\" \"$2\"; exit; }}; shift; done\n[ -f \"$f\" ] && {{ cat \"$f\"; printf '\\n200'; }} || printf '\\n404'"),
        )?;
        script(
            &root.join("bin/opkg"),
            &format!("[ \"$1\" = install ] || exit 0\nread n v < \"$2\"; s={r}/var/lib/opkg/status; echo \"$n $v\" >> {r}/installed\nawk -v n=\"$n\" 'BEGIN {{ RS=\"\"; ORS=\"\\n\\n\" }} $2 != n' $s > $s.new\nprintf 'Package: %s\\nVersion: %s\\nStatus: install ok installed\\n\\n' $n $v >> $s.new; mv $s.new $s\nprintf 'Package: %s\\nSection: community\\n' $n > {r}/var/lib/opkg/info/$n.control"),
        )?;
        let read = |f: &str| std::fs::read_to_string(root.join(f)).unwrap_or_default();
        publish(
            &root,
            &[
                entry("my-app", "1.0.0-1", Some("nodejs (>= 1.0), helper"), Value::Null),
                entry("helper", "2.0.0-1", None, Value::Null),
                entry("radar", "1.0.0-1", None, json!({ "features": ["wifi"] })),
                entry("nodered", "9.9.9-1", None, Value::Null),
            ],
            None,
        )?;

        check(&hub).await?;
        assert_eq!(read("asked"), "", "a hub without such an app asks nothing");

        // an author tries an app that is not in the list: it has its row, so its settings can be saved
        let info = root.join("var/lib/opkg/info");
        std::fs::write(info.join("mine.control"), "Package: mine\nVersion: 0.1-1\nSection: community\nHomepage: https://github.com/me/mine\nDescription: Mine\n")?;
        std::fs::write(info.join("mine.schema.json"), json!({ "system": { "config_sources": [{ "name": "mine", "provider": "json", "path": "/opt/mine/data/config.json" }] },
            "config": { "title": { "type": "string", "default": "x", "path": "title" } }, "translations": { "de": { "description": "Meine", "config": { "title": { "label": "Titel" } } } } }).to_string())?;
        std::fs::create_dir_all(root.join("opt/mine/data"))?;
        let status = read("var/lib/opkg/status");
        std::fs::write(root.join("var/lib/opkg/status"), format!("{status}Package: mine\nVersion: 0.1-1\nStatus: install ok installed\n\n"))?;
        apps::sync(&hub, None).await?;
        apps::save_settings(&hub, "mine", json!({ "title": "My own" }).as_object().cloned().unwrap_or_default()).await?;
        assert_eq!(serde_json::from_str::<Value>(&read("opt/mine/data/config.json"))?, json!({ "title": "My own" }));
        let page = apps::detail(&hub, "mine").await?;
        assert_eq!((page["descriptions"]["de"].as_str(), page["translations"]["de"]["config"]["title"]["label"].as_str()), (Some("Meine"), Some("Titel")));
        assert_eq!((page["section"].as_str(), page["homepage"].as_str(), page["update_available"].as_bool()), (Some("community"), Some("https://github.com/me/mine"), Some(false)));
        std::fs::write(root.join("var/lib/opkg/status"), status)?;
        std::fs::write(root.join("asked"), "")?;

        let v = list(&hub, "en").await?;
        let seen: Vec<(&str, bool)> = v["apps"].as_array().into_iter().flatten().map(|a| (a["name"].as_str().unwrap_or(""), a["compatible"] == true)).collect();
        assert_eq!(seen, [("my-app", true), ("helper", true), ("radar", false)], "our own nodered wins");
        assert_eq!(v["apps"][2]["community"]["needs"], json!([{ "kind": "feature", "value": "wifi" }]));
        assert_eq!(v["apps"][0]["community"]["runs_as"], "root");
        assert_eq!((v["apps"][0]["section"].as_str(), v["apps"][0]["community"]["downloads"].as_u64()), (Some("community"), Some(7)));
        list(&hub, "en").await?;
        assert_eq!(read("asked").lines().count(), 1, "read once, then from memory");
        for _ in 0..2 {
            let de = list(&hub, "de-ch").await?;
            assert_eq!((de["apps"][0]["description"].as_str(), de["apps"][1]["description"].as_str()), (Some("Ein Beispiel"), Some("An example")));
            list(&hub, "fr").await?;
        }
        assert_eq!(read("asked").lines().skip(1).map(|l| l.rsplit('/').next().unwrap_or("")).collect::<Vec<_>>(), ["de.json"], "the one language there is, once");
        assert!(apps::list(&hub).await?["apps"].as_array().is_some_and(|a| a.iter().all(|a| a["name"] != "my-app")), "the live list has only installed ones");

        assert!(find(&hub, "radar").await.is_err_and(|e| e.message().contains("wifi")));
        assert!(find(&hub, "nothing").await.is_err());
        let page = apps::detail(&hub, "my-app").await?;
        assert_eq!(page["descriptions"], json!({ "de": "Ein Beispiel" }));
        assert_eq!((page["installed"].as_bool(), page["latest_version"].as_str(), page["homepage"].as_str()), (Some(false), Some("1.0.0-1"), Some("https://github.com/someone/my-app")));

        install(&hub, find(&hub, "my-app").await?).await?;
        assert_eq!(read("installed"), "helper 2.0.0-1\nmy-app 1.0.0-1\n", "what it needs comes first");
        assert!(!root.join("opt/smhub-services/community-work").exists());

        // an update: only the installed apps are asked for
        publish(&root, &[entry("my-app", "1.1.0-1", Some("helper"), Value::Null), entry("helper", "2.0.0-1", None, Value::Null)], None)?;
        std::fs::write(root.join("asked"), "")?;
        check(&hub).await?;
        let mut asked: Vec<String> = read("asked").lines().map(|l| l.rsplit('/').next().unwrap_or("").to_owned()).collect();
        asked.sort();
        assert_eq!(asked, ["helper.json", "my-app.json"]);
        let offers = apps::offered(&hub, None).into_iter().find(|o| o.0 == "my-app");
        assert_eq!(offers, Some(("my-app".into(), Some("1.0.0-1".into()), "1.1.0-1".into())));
        upgrade_all(&hub).await?;
        assert!(read("installed").ends_with("my-app 1.1.0-1\n"));
        assert!(apps::offered(&hub, None).iter().all(|o| o.0 != "my-app"));

        // a file that is not the one of the list is not installed
        let mut other = entry("my-app", "1.2.0-1", None, Value::Null);
        publish(&root, &[other.clone()], None)?;
        other["releases"][0]["sha256"] = "00".repeat(32).into();
        let bad: CommunityApp = serde_json::from_value(other)?;
        assert!(install(&hub, bad).await.is_err_and(|e| e.message().contains("not the file the list describes")));
        assert!(read("installed").ends_with("my-app 1.1.0-1\n"));

        // gone from the list: it stays, and nothing is said. Withdrawn: stopped once, and its page says why
        publish(&root, &[], None)?;
        check(&hub).await?;
        assert!(apps::detail(&hub, "my-app").await?["community"]["withdrawn"].is_null());
        publish(&root, &[], Some(("my-app", true)))?;
        check(&hub).await?;
        check(&hub).await?;
        assert_eq!(apps::detail(&hub, "my-app").await?["community"]["withdrawn"], json!({ "reason": "It sends passwords away", "harmful": true }));
        assert_eq!(read("rc").matches("my-app stop").count(), 1, "{}", read("rc"));
        assert!(find(&hub, "my-app").await.is_err_and(|e| e.message().contains("passwords")));
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }
}
