//! Background work. Always on: inotify watches on OpenRC's and opkg's state (no wake-ups
//! while nothing changes) and daily housekeeping. Only while somebody listens: the metrics
//! ticker and `nmcli monitor` (decision D17). The boot record needs no timer of its own: its
//! heartbeat rides the 30-minute upload sweep, its OS ready time the OpenRC watch.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::state::{AppState, lock};

/// How often live metrics are sent while somebody watches them.
const METRICS_EVERY: Duration = Duration::from_secs(3);

/// How long to collect NetworkManager's reports before the network resources are published:
/// changes come in bursts.
const NM_QUIET: Duration = Duration::from_millis(800);
/// What `nmcli monitor` says first, 0.2 s after its start, when nothing has changed.
const NM_GREETING: &str = "NetworkManager is running";
/// The longest this gets while publishing tells nothing new (see [`Quiet`]).
const NM_QUIET_MAX: Duration = Duration::from_secs(30);

/// opkg's files under watch, and the installed packages the apps were brought in line with.
pub struct Packages {
    changes: tokio::sync::mpsc::Receiver<()>,
    seen: BTreeMap<String, String>,
}

/// At start: bring the apps in line with opkg's list. The watch comes first: an update starts
/// this daemon from the package's own script, while opkg still runs, and opkg writes its list
/// after that. What it writes from here on is compared with what was read here.
pub async fn start_apps(hub: &AppState) -> Packages {
    let dirs = vec![hub.sys.p("/var/lib/opkg"), hub.sys.p(smhub_sys::packages::LISTS)];
    let changes = smhub_sys::watch::watch(dirs, smhub_sys::watch::changes());
    let seen = match crate::apps::sync(hub, None).await {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!("app sync: {e}");
            BTreeMap::new()
        }
    };
    if let Err(e) = crate::apps::sync_stunnel(hub).await {
        tracing::warn!("stunnel: {e}");
    }
    Packages { changes, seen }
}

pub fn start(hub: &AppState, packages: Packages) {
    let h = Arc::clone(hub);
    tokio::spawn(async move {
        let dirs: Vec<PathBuf> = ["started", "starting", "stopping", "inactive", "failed", "daemons"]
            .iter()
            .map(|d| h.sys.p(&format!("/run/openrc/{d}")))
            .collect();
        let mut rx = smhub_sys::watch::watch(dirs, smhub_sys::watch::changes());
        crate::boots::services_changed(&h).await;
        while rx.recv().await.is_some() {
            tokio::time::sleep(Duration::from_millis(400)).await;
            while rx.try_recv().is_ok() {}
            h.sys.services_changed();
            let crashed = h.sys.services().await.into_iter().filter(|(_, s)| *s == smhub_sys::services::State::Crashed).map(|(n, _)| n).collect();
            crate::hw::services_changed(&h, crashed);
            crate::boots::services_changed(&h).await;
            h.publish("services").await;
            h.publish("apps").await;
        }
    });
    let h = Arc::clone(hub);
    tokio::spawn(async move {
        // installed packages and versions as last seen: a change made outside the UI (opkg over
        // SSH) gets the same post-install step as one made through it
        let Packages { changes: mut rx, mut seen } = packages;
        while rx.recv().await.is_some() {
            tokio::time::sleep(Duration::from_secs(2)).await;
            while rx.try_recv().is_ok() {}
            // not known: opkg is writing its list, and its next change comes here too
            let Some(now) = h.sys.installed_packages_known(crate::apps::OPKG_WRITES).await else { continue };
            let ops = h.operations();
            let app_op = ops.iter().any(|o| o.state == "running" && o.kind.starts_with("app"));
            let exclusive = ops.iter().any(|o| o.state == "running" && (o.kind == "os_update" || o.kind.ends_with("_restore")));
            let run_step = packages_changed(&mut seen, now, app_op, exclusive);
            if app_op {
                continue;
            }
            if run_step {
                // writes the database and stunnel's files, never opkg's: no new event from it
                crate::apps::after_change(&h, None).await;
                continue;
            }
            // the OS has read the feeds' lists, once a day: the time to ask about community apps too
            if crate::community::due(&h) {
                if let Err(e) = crate::community::check(&h).await {
                    tracing::warn!("community apps: {}", e.message());
                }
            }
            h.publish("apps").await;
            h.publish("updates").await;
        }
    });
    let h = Arc::clone(hub);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(600)).await;
        loop {
            let ch = crate::resources::channel(&h);
            h.sys.os_releases(ch, true).await;
            *lock(&h.updates_checked) = Some(smhub_model::time::now_unix());
            h.publish("updates").await;
            crate::auth::prune_sessions(&h).await;
            tokio::time::sleep(Duration::from_secs(86_400)).await;
        }
    });
    crate::transfer::clear_stale_uploads(hub);
    let h = Arc::clone(hub);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(1800)).await;
            crate::transfer::expire_uploads(&h);
            crate::boots::heartbeat(&h).await;
        }
    });
}

/// Whether the installed packages changed since they were last seen, so that the post-install
/// step must run. An app operation runs the step itself when it ends: its changes count as seen.
/// While an OS update or a restore runs nothing is decided yet.
fn packages_changed(seen: &mut BTreeMap<String, String>, now: BTreeMap<String, String>, app_op: bool, exclusive: bool) -> bool {
    if app_op {
        *seen = now;
        return false;
    }
    if exclusive || now == *seen {
        return false;
    }
    *seen = now;
    true
}

fn ensure(hub: &AppState, name: &'static str, wanted: bool, f: impl FnOnce(AppState) -> tokio::task::JoinHandle<()>) {
    let mut w = lock(&hub.watchers);
    match (wanted, w.contains_key(name)) {
        (true, false) => {
            w.insert(name, f(Arc::clone(hub)));
        }
        (false, true) => {
            if let Some(j) = w.remove(name) {
                j.abort();
            }
        }
        _ => {}
    }
}

/// Start or stop the on-demand watchers after subscriptions changed.
pub fn subscriptions_changed(hub: &AppState) {
    ensure(hub, "metrics", hub.has_subscribers("metrics"), |h| {
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(METRICS_EVERY).await;
                h.publish("metrics").await;
            }
        })
    });
    let net = hub.has_subscribers("network") || hub.has_subscribers("wifi") || hub.has_subscribers("vpn");
    ensure(hub, "nmcli", net, |h| tokio::spawn(follow_network_manager(h, Quiet::new(NM_QUIET, NM_QUIET_MAX))));
}

/// Publish the network resources when `nmcli monitor` reports a change, while somebody listens.
/// Its greeting is no change: who has just subscribed gets the first states anyway, and reading
/// them again for the greeting doubled the work of opening a network page.
async fn follow_network_manager(h: AppState, mut quiet: Quiet) {
    let mut c = h.sys.command("nmcli");
    c.arg("monitor").stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
    let Ok(mut child) = c.spawn() else { return };
    let Some(out) = child.stdout.take() else { return };
    let mut lines = BufReader::new(out).lines();
    let mut published: Option<Instant> = None;
    let mut told = None;
    let mut first = true;
    while let Ok(Some(line)) = lines.next_line().await {
        if std::mem::take(&mut first) && line.trim() == NM_GREETING {
            continue;
        }
        // wait for the burst to end, then publish once: whatever came meanwhile is in it
        let deadline = tokio::time::sleep(quiet.wait(published.map(|t| t.elapsed())));
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                () = &mut deadline => break,
                l = lines.next_line() => if !matches!(l, Ok(Some(_))) { return },
            }
        }
        *lock(&h.internet) = None;
        let now = [h.publish("network").await, h.publish("wifi").await, h.publish("vpn").await].map(|v| v.map(|v| settled(&v)));
        quiet.published(told.as_ref() != Some(&now));
        told = Some(now);
        published = Some(Instant::now());
    }
}

/// How long to wait after a report of NetworkManager before publishing.
///
/// Publishing reads the network through `nmcli`, and a read can itself make NetworkManager
/// report a change: `nmcli -s` did so for the hotspot's profile (NetworkManager 1.56). The
/// daemon then published, read and was told again, for as long as a network page was open, with
/// more than a third of the processor. That read is gone, but another one, or another program on
/// the hub, can do the same. So while a publish tells the same as the one before it the wait
/// doubles, up to `max`. A publish with news sets it back, and so does a pause longer than
/// `max`, so that a change after a quiet time shows at once.
struct Quiet {
    base: Duration,
    max: Duration,
    now: Duration,
}

impl Quiet {
    fn new(base: Duration, max: Duration) -> Self {
        Self { base, max, now: base }
    }

    /// The wait for a report that came this long after the last publish (`None`: the first one).
    fn wait(&mut self, since: Option<Duration>) -> Duration {
        if since.is_none_or(|s| s > self.max) {
            self.now = self.base;
        }
        self.now
    }

    fn published(&mut self, news: bool) {
        self.now = if news { self.base } else { (self.now * 2).min(self.max) };
    }
}

/// A network resource without what changes by itself: the Wi-Fi networks in range and the
/// strength of a signal. With them in it an echo would look like news.
fn settled(v: &Value) -> Value {
    let mut v = v.clone();
    if let Some(o) = v.as_object_mut() {
        o.remove("networks");
        if let Some(c) = o.get_mut("current").and_then(Value::as_object_mut) {
            c.remove("signal");
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_package_change_outside_the_ui_runs_the_step_once() {
        let m = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect::<BTreeMap<_, _>>();
        let mut seen = m(&[("zigbee2mqtt", "1")]);
        // nothing changed (the step's own writes, a list refresh)
        assert!(!packages_changed(&mut seen, m(&[("zigbee2mqtt", "1")]), false, false));
        // installed over SSH: the step runs once, then the state counts as seen
        assert!(packages_changed(&mut seen, m(&[("zigbee2mqtt", "1"), ("nodered", "4")]), false, false));
        assert!(!packages_changed(&mut seen, m(&[("zigbee2mqtt", "1"), ("nodered", "4")]), false, false));
        // a new version
        assert!(packages_changed(&mut seen, m(&[("zigbee2mqtt", "2"), ("nodered", "4")]), false, false));
        // an app operation's changes are its own
        assert!(!packages_changed(&mut seen, m(&[("zigbee2mqtt", "2")]), true, false));
        assert!(!packages_changed(&mut seen, m(&[("zigbee2mqtt", "2")]), false, false));
        // during a restore nothing is decided; afterwards the change is seen
        assert!(!packages_changed(&mut seen, m(&[]), false, true));
        assert!(packages_changed(&mut seen, m(&[]), false, false));
    }

    #[test]
    fn the_wait_grows_while_nothing_is_new() {
        let s = Duration::from_secs;
        let mut q = Quiet::new(NM_QUIET, NM_QUIET_MAX);
        assert_eq!(q.wait(None), NM_QUIET);
        // echo after echo: 1.6, 3.2, 6.4, 12.8, 25.6, then 30 s
        let mut waits = Vec::new();
        for _ in 0..8 {
            q.published(false);
            waits.push(q.wait(Some(s(1))).as_millis());
        }
        assert_eq!(waits, [1600, 3200, 6400, 12_800, 25_600, 30_000, 30_000, 30_000]);
        // news sets it back
        q.published(true);
        assert_eq!(q.wait(Some(s(1))), NM_QUIET);
        // so does a pause longer than the longest wait
        q.published(false);
        q.published(false);
        assert_eq!(q.wait(Some(s(30))), NM_QUIET * 4);
        assert_eq!(q.wait(Some(s(31))), NM_QUIET);
    }

    #[test]
    fn signals_are_not_news() {
        let wifi = |signal: u8, ssid: &str| serde_json::json!({ "state": "connected", "current": { "ssid": ssid, "signal": signal }, "networks": [{ "ssid": "Next door", "signal": signal }] });
        assert_eq!(settled(&wifi(40, "Home")), settled(&wifi(71, "Home")));
        assert_ne!(settled(&wifi(40, "Home")), settled(&wifi(40, "Office")));
        let off = serde_json::json!({ "state": "disconnected", "current": null });
        assert_eq!(settled(&off), off);
    }

    /// NetworkManager reports a change after every look at a connection, as 1.56 does when
    /// secrets are read: publishing must not chase its own echo.
    #[cfg(unix)]
    #[tokio::test]
    async fn publishing_does_not_chase_its_own_echo() -> smhub_model::Result<()> {
        use crate::state::{BusEvent, Config, Hub};
        let root = std::env::temp_dir().join(format!("smhub-nm-echo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin)?;
        let d = root.display();
        let nmcli = format!(
            r#"#!/bin/sh
echo "$*" >> '{d}/calls'
case "$*" in
  monitor) exec cat '{d}/reports' ;;
  "-t -f NAME,TYPE,AUTOCONNECT connection show") echo 'smhub-hotspot:802-11-wireless:yes' ;;
  *"connection show smhub-hotspot")
    case "$1" in -s) echo '802-11-wireless-security.psk:k7mq-3xtd-p9wa' ;; *) cat '{d}/profile' ;; esac
    echo 'smhub-hotspot: connection profile changed' >> '{d}/reports' ;;
esac
"#
        );
        crate::testing::script(&bin.join("nmcli"), &nmcli)?;
        // a named pipe hands each report on at once; held open here, it keeps what is written
        // before the monitor listens and never ends
        assert!(std::process::Command::new("mkfifo").arg(root.join("reports")).status()?.success());
        let mut reports = std::fs::OpenOptions::new().read(true).write(true).open(root.join("reports"))?;
        std::io::Write::write_all(&mut reports, b"NetworkManager is running\n")?;
        let mut report = || std::io::Write::write_all(&mut reports, b"wlan0: connected\n");
        let profile = |ssid: &str| std::fs::write(root.join("profile"), format!("802-11-wireless.ssid:{ssid}\nconnection.autoconnect:yes\n"));
        profile("SMHUB-12CD")?;
        let up = smhub_store::Upgrade { zigbee_adapter: "zstack", rtos_key: "" };
        let store = smhub_store::Store::open(&root.join("backend.db"), &root.join("smhubd.db"), &up)?;
        let sys = Arc::new(smhub_sys::Sys::new(&root, Some(&bin)));
        let hub = Hub::new(sys, store, Config { version: "test".into(), upload_dir: root.join("up") });
        lock(&hub.subscribers).insert("wifi", 1);
        let mut bus = hub.bus.subscribe();
        let task = tokio::spawn(follow_network_manager(Arc::clone(&hub), Quiet::new(Duration::from_millis(10), Duration::from_millis(400))));
        // the next Wi-Fi state that was published, if one comes in time
        let mut next = async |limit: Duration| {
            tokio::time::timeout(limit, async {
                loop {
                    if let Ok(BusEvent::State("wifi", v)) = bus.recv().await {
                        break v["hotspot"]["ssid"].as_str().unwrap_or_default().to_owned();
                    }
                }
            })
            .await
            .ok()
        };
        // the greeting alone publishes nothing
        assert_eq!(next(Duration::from_secs(1)).await, None);
        report()?;
        let first = next(Duration::from_secs(10)).await;
        assert_eq!(first.as_deref(), Some("SMHUB-12CD"));
        // nothing changes: the echo goes on, and slows down to one publish every 400 ms
        let until = Instant::now() + Duration::from_secs(3);
        let mut n = 0;
        while let Some(left) = until.checked_duration_since(Instant::now()) {
            n += u32::from(next(left).await.is_some());
        }
        assert!((3..=16).contains(&n), "{n} publishes in 3 s");
        // a real change that comes during the long wait goes out when the wait ends: at the
        // latest with the second publish from now, if one was being worked out already
        profile("Kitchen")?;
        report()?;
        let seen = [next(Duration::from_secs(2)).await, next(Duration::from_secs(2)).await];
        assert!(seen.iter().flatten().any(|s| s == "Kitchen"), "{seen:?}");
        task.abort();
        // the secrets were asked for once in all that time
        let calls = std::fs::read_to_string(root.join("calls"))?;
        assert_eq!(calls.lines().filter(|l| l.starts_with("-s ")).count(), 1);
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }
}
