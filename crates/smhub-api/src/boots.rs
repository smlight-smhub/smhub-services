//! The boot record: one row per boot of the hub in `smhubd.db` (table `boots`), and the summary
//! the `system` resource shows from memory: how soon this boot was ready, the longest run, and
//! the restarts of the last 30 days.
//!
//! Nothing here runs on a timer of its own (D17): the row is written at ready, at the 30-minute
//! upload sweep (the heartbeat), when OpenRC's `api-ready` service starts, when the API is asked
//! to restart or power off, and at the stop signal.
//!
//! What is the same boot: the kernel's boot id. A restart of the daemon alone (an update of the
//! package, `rc-service smhub-services restart`) finds this boot's row and adds none, so it never
//! counts as a restart of the hub. Without a boot id, a row whose start lies within 120 s of
//! this boot's start by the clock counts as this boot.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};
use smhub_model::Result;
use smhub_model::time::{now_unix, rfc3339};
use smhub_store::BootRow;

use crate::state::{AppState, lock};

/// A daemon that starts later than this after the kernel did not start with the boot.
const FRESH_UPTIME_S: f64 = 900.0;
/// Without a boot id: how far apart two starts by the clock may be and still be one boot.
const SAME_BOOT_S: i64 = 120;
/// The window of "restarts, last 30 days".
const RECENT_S: i64 = 30 * 86_400;
/// The OS service that turns the light ring green once the API answers.
const OS_READY_SERVICE: &str = "api-ready";
/// How old OpenRC's mark of that service may be, by the clock, when the daemon reacts to it.
const REACTION_S: f64 = 10.0;
/// The setting with the row of the latest unexpected restart that somebody has seen the note about.
const SEEN: &str = "restart_seen";

/// What the API shows about this boot and the ones before it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Summary {
    /// Uptime when the daemon was ready; `None` when the daemon did not start with the boot.
    pub ready_s: Option<f64>,
    /// Uptime when the OS's `api-ready` service started.
    pub os_ready_s: Option<f64>,
    /// The longest run among the kept rows that have ended (the API adds the current uptime).
    pub longest_ended_s: f64,
    /// Boots in the last 30 days that followed an earlier one, this boot included.
    pub restarts_30d: u32,
    /// Of those, the ones whose previous boot ended without a restart or power-off of the OS.
    pub unexpected_30d: u32,
    /// When the hub came back from the latest unexpected end (unix time).
    pub last_unexpected_at: Option<i64>,
    /// The row of the boot that followed it.
    pub last_unexpected_id: Option<i64>,
    /// The latest unexpected end is the one before this boot: the API then gives this boot's
    /// start by the clock at the time of asking, which is right as soon as NTP has set it.
    pub current_unexpected: bool,
}

#[derive(Debug, Default)]
struct Inner {
    /// This daemon started with the boot (not a restart of the daemon alone).
    fresh: bool,
    /// This boot's row, once written.
    id: Option<i64>,
    summary: Summary,
    /// The row of the latest boot after an unexpected end that somebody has seen the note about.
    seen: Option<i64>,
    /// The database write at start failed (logged once).
    failed: bool,
}

/// The boot record's state in memory (one field of [`crate::state::Hub`]).
#[derive(Debug, Default)]
pub struct Boots {
    inner: Mutex<Inner>,
    /// The hub was asked to restart or power off through the API.
    planned: AtomicBool,
}

impl Boots {
    /// Whether this daemon started with the boot: the start sound plays only then.
    pub fn fresh(&self) -> bool {
        lock(&self.inner).fresh
    }

    pub fn summary(&self) -> Summary {
        lock(&self.inner).summary.clone()
    }

    fn id(&self) -> Option<i64> {
        lock(&self.inner).id
    }
}

/// Whether the daemon starts with the boot: it did not run before in this boot (the marker in
/// `/run` is new) and the kernel started at most 15 minutes ago. Writes the marker.
pub fn fresh_boot(sys: &smhub_sys::Sys, uptime: f64) -> bool {
    let ran_before = sys.boot_marker();
    !ran_before && uptime <= FRESH_UPTIME_S
}

/// The OS goes down on purpose: OpenRC's runlevel reads `reboot` or `shutdown` while it stops
/// the services (OpenRC 0.63). A restart of one service leaves the runlevel as it is.
pub fn planned_by_os(softlevel: Option<&str>) -> bool {
    matches!(softlevel, Some("reboot" | "shutdown"))
}

/// Whether a row is the boot that runs now.
fn same_boot(row: &BootRow, boot_id: Option<&str>, booted_at: i64) -> bool {
    match (row.boot_id.as_deref(), boot_id) {
        (Some(a), Some(b)) => a == b,
        _ => (row.booted_at - booted_at).abs() <= SAME_BOOT_S,
    }
}

/// The summary from the kept rows. `current` is this boot's row; its start is taken from the
/// clock now (`now - uptime`), not from the stored value, which may predate NTP.
pub fn summarize(rows: &[BootRow], current: i64, now: i64, uptime: f64) -> Summary {
    let mut s = Summary::default();
    let since = now - RECENT_S;
    let mut previous: Option<&BootRow> = None;
    for r in rows {
        let started = if r.id == current { now - uptime as i64 } else { r.booted_at };
        if r.id == current {
            s.ready_s = r.ready_s;
            s.os_ready_s = r.os_ready_s;
        } else {
            s.longest_ended_s = s.longest_ended_s.max(r.last_seen_s);
        }
        if let Some(p) = previous {
            if started >= since {
                s.restarts_30d += 1;
                if !p.planned {
                    s.unexpected_30d += 1;
                    s.last_unexpected_at = Some(s.last_unexpected_at.map_or(started, |t: i64| t.max(started)));
                    s.last_unexpected_id = Some(r.id);
                    s.current_unexpected = r.id == current;
                }
            }
        }
        previous = Some(r);
    }
    s
}

/// Where the OS's ready mark lies in this boot. Only a daemon that started with the boot can
/// say: it watches OpenRC and reacts within a second, so the time is the uptime now, less the
/// mark's age when that is a plausible reaction time. A daemon that started later cannot work
/// it out from the mark's age: the hub's clock starts from a saved time and NTP sets it some
/// seconds after the mark is made, so by the clock the mark is older than it is by as long as
/// the hub was off (measured on a hub: 32 s after a restart). It leaves the time unknown.
fn os_ready_at(uptime: f64, age: Option<f64>, fresh: bool) -> Option<f64> {
    if !watching_the_boot(fresh, uptime) {
        return None;
    }
    match age? {
        a if (0.0..=REACTION_S).contains(&a) => Some(uptime - a),
        _ => Some(uptime),
    }
}

/// The daemon started with the boot and the boot is still young: the OS can still say "ready".
fn watching_the_boot(fresh: bool, uptime: f64) -> bool {
    fresh && uptime <= FRESH_UPTIME_S
}

/// The ready time to keep: only for a daemon that started with the boot, and only when the
/// uptime could be read (`Sys::uptime` gives 0 when it cannot).
fn ready_figure(fresh: bool, ready_s: f64) -> Option<f64> {
    (fresh && ready_s > 0.0).then_some(ready_s)
}

/// At ready (`main.rs`, right after the ready log): decide whether this is a fresh boot and
/// record it. `ready_s` is the uptime read then.
pub fn start(hub: &AppState, ready_s: f64) {
    let fresh = begin(hub, ready_s);
    let h = std::sync::Arc::clone(hub);
    tokio::spawn(async move { record(&h, fresh, ready_s).await });
}

/// The part of [`start`] that must be done before the hardware tasks start: the fresh-boot
/// decision, and a summary from what is known until the row is read.
fn begin(hub: &AppState, ready_s: f64) -> bool {
    let fresh = fresh_boot(&hub.sys, ready_s);
    let mut b = lock(&hub.boot.inner);
    b.fresh = fresh;
    b.summary = Summary { ready_s: ready_figure(fresh, ready_s), ..Summary::default() };
    fresh
}

/// Find or add this boot's row, then build the summary. A new row ends the boot before it.
async fn record(hub: &AppState, fresh: bool, ready_s: f64) {
    let boot_id = hub.sys.boot_id();
    let uptime = hub.sys.uptime();
    let now = now_unix();
    let booted_at = now - uptime as i64;
    let res = hub
        .store
        .run(move |db| {
            let rows = db.boots()?;
            let id = match rows.last().filter(|r| same_boot(r, boot_id.as_deref(), booted_at)) {
                Some(r) => {
                    db.boot_seen(r.id, booted_at, uptime, false)?;
                    r.id
                }
                None => db.add_boot(&BootRow {
                    id: 0,
                    booted_at,
                    ready_s: ready_figure(fresh, ready_s),
                    os_ready_s: None,
                    last_seen_s: uptime,
                    planned: false,
                    boot_id,
                })?,
            };
            let seen = db.hub_setting(SEEN)?.and_then(|v| v.parse().ok());
            Ok((id, seen, db.boots()?))
        })
        .await;
    match res {
        Ok((id, seen, rows)) => {
            let mut b = lock(&hub.boot.inner);
            b.id = Some(id);
            b.seen = seen;
            b.summary = summarize(&rows, id, now, uptime);
        }
        Err(e) => {
            let mut b = lock(&hub.boot.inner);
            if !b.failed {
                b.failed = true;
                tracing::warn!("boot record: {e}");
            }
            return;
        }
    }
    services_changed(hub).await;
}

/// Every 30 minutes, in the upload sweep: this boot's latest uptime and its start by the clock,
/// which is right once NTP has set it; then the summary again.
pub async fn heartbeat(hub: &AppState) {
    let Some(id) = hub.boot.id() else { return };
    let uptime = hub.sys.uptime();
    let now = now_unix();
    let res = hub
        .store
        .run(move |db| {
            db.boot_seen(id, now - uptime as i64, uptime, false)?;
            db.boots()
        })
        .await;
    match res {
        Ok(rows) => {
            let mut b = lock(&hub.boot.inner);
            b.summary = summarize(&rows, id, now, uptime);
        }
        Err(e) => tracing::warn!("boot record: {e}"),
    }
}

/// The hub was asked to restart or power off: this boot ends on purpose.
pub async fn planned(hub: &AppState) {
    hub.boot.planned.store(true, Ordering::Relaxed);
    write_end(hub, true).await;
}

/// At the stop signal: the latest uptime once more, and whether the OS is going down on purpose.
pub async fn stop(hub: &AppState) {
    let softlevel = hub.sys.softlevel();
    let planned = planned_by_os(softlevel.as_deref()) || hub.boot.planned.load(Ordering::Relaxed);
    tracing::info!("boot record at stop: runlevel {}, planned {planned}", softlevel.as_deref().unwrap_or("unknown"));
    write_end(hub, planned).await;
}

async fn write_end(hub: &AppState, planned: bool) {
    let Some(id) = hub.boot.id() else { return };
    let uptime = hub.sys.uptime();
    let booted_at = now_unix() - uptime as i64;
    if let Err(e) = hub.store.run(move |db| db.boot_seen(id, booted_at, uptime, planned)).await {
        tracing::warn!("boot record: {e}");
    }
}

/// OpenRC's state changed (and once after the row is written): when `api-ready` has started
/// and this boot has no OS ready time yet, write it.
pub async fn services_changed(hub: &AppState) {
    let (id, fresh) = {
        let b = lock(&hub.boot.inner);
        match b.id {
            Some(id) if b.summary.os_ready_s.is_none() => (id, b.fresh),
            _ => return,
        }
    };
    // nothing to learn later in the boot, or for a daemon that started late: do not read the
    // services for it at every change
    if !watching_the_boot(fresh, hub.sys.uptime()) {
        return;
    }
    if hub.sys.services().await.get(OS_READY_SERVICE) != Some(&smhub_sys::services::State::Started) {
        return;
    }
    let Some(at) = os_ready_at(hub.sys.uptime(), hub.sys.started_since(OS_READY_SERVICE), fresh) else { return };
    match hub.store.run(move |db| db.boot_os_ready(id, at)).await {
        Ok(()) => lock(&hub.boot.inner).summary.os_ready_s = Some(at),
        Err(e) => tracing::warn!("boot record: {e}"),
    }
}

/// Somebody has seen the note about the latest unexpected end: it goes, in every browser. It is
/// kept by the boot's row and not by its time, which moves when NTP sets the clock.
pub async fn seen(hub: &AppState) -> Result<()> {
    let Some(id) = lock(&hub.boot.inner).summary.last_unexpected_id else { return Ok(()) };
    hub.store.run(move |db| db.set_hub_setting(SEEN, &id.to_string())).await?;
    lock(&hub.boot.inner).seen = Some(id);
    Ok(())
}

/// When the hub came back from the latest unexpected end. For the boot that runs now that is
/// its start by the clock now: the summary was built at the daemon's start, when the clock may
/// still have shown the saved time, and is only built again every 30 minutes.
fn last_unexpected(s: &Summary, now: i64, uptime: f64) -> Option<i64> {
    if s.current_unexpected { Some(now - uptime as i64) } else { s.last_unexpected_at }
}

/// `System.boot`, from memory.
pub fn json(hub: &AppState) -> Value {
    let (s, seen) = {
        let b = lock(&hub.boot.inner);
        (b.summary.clone(), b.seen)
    };
    let uptime = hub.sys.uptime();
    json!({
        "ready_s": s.ready_s,
        "os_ready_s": s.os_ready_s,
        "uptime_longest_s": s.longest_ended_s.max(uptime),
        "restarts_30d": s.restarts_30d,
        "unexpected_30d": s.unexpected_30d,
        "last_unexpected_at": last_unexpected(&s, now_unix(), uptime).map(rfc3339),
        "unexpected_seen": s.last_unexpected_id.is_some() && s.last_unexpected_id == seen,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use smhub_store::Store;
    use smhub_sys::Sys;

    use crate::state::{Config, Hub};

    fn root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("smhub-boots-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in ["proc/sys/kernel/random", "run/openrc/started", "etc/init.d"] {
            std::fs::create_dir_all(root.join(d)).unwrap_or_default();
        }
        root
    }

    fn put(root: &Path, file: &str, text: &str) {
        std::fs::write(root.join(file), text).unwrap_or_default();
    }

    fn hub(root: &Path) -> Option<AppState> {
        let up = smhub_store::Upgrade { zigbee_adapter: "zstack", rtos_key: "" };
        let store = Store::open(&root.join("backend.db"), &root.join("smhubd.db"), &up).ok()?;
        let sys = Arc::new(Sys::new(root, None));
        Some(Hub::new(sys, store, Config { version: "test".into(), upload_dir: root.join("up") }))
    }

    fn row(id: i64, booted_at: i64, last_seen_s: f64, planned: bool) -> BootRow {
        BootRow { id, booted_at, ready_s: Some(4.0), os_ready_s: None, last_seen_s, planned, boot_id: Some(id.to_string()) }
    }

    #[test]
    fn a_fresh_boot_needs_no_marker_and_a_short_uptime() {
        let root = root("fresh");
        let sys = Sys::new(&root, None);
        assert!(fresh_boot(&sys, 4.2), "no marker, 4 s after the kernel");
        assert!(!fresh_boot(&sys, 4.2), "the marker exists: the daemon restarted");
        let _ = std::fs::remove_file(root.join("run/smhubd-started"));
        assert!(!fresh_boot(&sys, 901.0), "started 15 minutes after the kernel");
        assert!(root.join("run/smhubd-started").exists(), "the marker is written either way");
        assert_eq!(ready_figure(true, 4.2), Some(4.2));
        assert_eq!(ready_figure(true, 0.0), None, "the uptime could not be read");
        assert_eq!(ready_figure(false, 4.2), None, "not started with the boot");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn planned_from_the_runlevel() {
        let root = root("softlevel");
        let sys = Sys::new(&root, None);
        assert!(!planned_by_os(sys.softlevel().as_deref()), "no runlevel file");
        for (level, planned) in [("reboot", true), ("shutdown", true), ("default", false)] {
            put(&root, "run/openrc/softlevel", &format!("{level}\n"));
            assert_eq!(planned_by_os(sys.softlevel().as_deref()), planned, "{level}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn summary_numbers() {
        let day = 86_400;
        let now = 100 * day;
        // 1: 60 days ago, ran 20 days, ended unexpectedly; 2: 40 days ago, ran 25 days, restarted
        // on purpose; 3: 14 days ago, ran 13 days, power cut; 4: now, up for 6 hours
        let rows = vec![
            row(1, now - 60 * day, 20.0 * 86_400.0, false),
            row(2, now - 40 * day, 25.0 * 86_400.0, true),
            row(3, now - 14 * day, 13.0 * 86_400.0, false),
            BootRow { os_ready_s: Some(12.0), ..row(4, 0, 0.0, false) },
        ];
        let s = summarize(&rows, 4, now, 6.0 * 3600.0);
        assert_eq!(s.ready_s, Some(4.0));
        assert_eq!(s.os_ready_s, Some(12.0));
        assert!((s.longest_ended_s - 25.0 * 86_400.0).abs() < 1e-6);
        // boot 2 came 40 days ago: outside the window; boots 3 and 4 inside
        assert_eq!(s.restarts_30d, 2);
        // boot 3 followed a planned end, boot 4 an unexpected one
        assert_eq!(s.unexpected_30d, 1);
        assert_eq!(s.last_unexpected_at, Some(now - 6 * 3600));
        // that end is the one before the boot that runs now: its time follows the clock. NTP sets
        // the clock 3 hours on and 10 minutes pass: the hub came back 6 h 10 min before that
        assert!(s.current_unexpected);
        let later = now + 3 * 3600 + 600;
        assert_eq!(last_unexpected(&s, later, 6.0 * 3600.0 + 600.0), Some(later - 6 * 3600 - 600));
        // an earlier unexpected end keeps the time stored with its boot
        let earlier = summarize(&rows[..3], 3, now - 14 * day, 60.0);
        assert!(!earlier.current_unexpected, "boot 3 followed a planned end");
        let mut planned_now = rows.clone();
        planned_now[2].planned = true;
        planned_now[1].planned = false;
        planned_now[2].booted_at = now - 20 * day;
        let p = summarize(&planned_now, 4, now, 6.0 * 3600.0);
        assert!(!p.current_unexpected);
        assert_eq!(last_unexpected(&p, now + 999, 6.0 * 3600.0), Some(now - 20 * day), "boot 3 followed boot 2, which ended unexpectedly");
        // one row: no restarts, nothing ended
        let one = summarize(&rows[3..], 4, now, 60.0);
        assert_eq!((one.restarts_30d, one.unexpected_30d, one.last_unexpected_at, one.longest_ended_s), (0, 0, None, 0.0));
    }

    #[test]
    fn the_os_ready_time() {
        // the daemon started with the boot and reacts 0.6 s after OpenRC made the mark
        assert_eq!(os_ready_at(44.0, Some(0.6), true), Some(43.4));
        // NTP set the clock in between (32 s on, or back): the reaction is still now
        assert_eq!(os_ready_at(44.0, Some(32.6), true), Some(44.0));
        assert_eq!(os_ready_at(44.0, Some(-5.0), true), Some(44.0));
        // not started yet
        assert_eq!(os_ready_at(44.0, None, true), None);
        // a daemon that started later in the boot (a package update) cannot tell from the mark's age
        assert_eq!(os_ready_at(1850.0, Some(1834.0), false), None);
        assert_eq!(os_ready_at(30.0, Some(0.5), false), None);
        // the OS service was restarted by hand an hour into the boot: not this boot's ready time
        assert_eq!(os_ready_at(3600.0, Some(0.5), true), None);
    }

    #[test]
    fn same_boot_by_id_or_by_clock() {
        let r = row(1, 1_000, 0.0, false);
        assert!(same_boot(&r, Some("1"), 50_000), "the id decides, not the clock");
        assert!(!same_boot(&r, Some("2"), 1_000));
        let no_id = BootRow { boot_id: None, ..r };
        assert!(same_boot(&no_id, Some("1"), 1_100));
        assert!(!same_boot(&no_id, None, 1_200));
    }

    #[tokio::test]
    async fn boots_restarts_and_ends_on_a_store() {
        let root = root("record");
        let made = hub(&root);
        assert!(made.is_some(), "the test store did not open");
        let Some(h) = made else { return };
        put(&root, "proc/uptime", "4.20 3.00\n");
        put(&root, "proc/sys/kernel/random/boot_id", "boot-a\n");
        // the first boot
        assert!(begin(&h, 4.2));
        assert!(h.boot.fresh());
        record(&h, true, 4.2).await;
        let s = h.boot.summary();
        assert_eq!((s.ready_s, s.restarts_30d), (Some(4.2), 0));
        // an update of the package restarts the daemon alone: no new row, no restart
        put(&root, "proc/uptime", "1200.00 900.00\n");
        let h2 = hub(&root);
        assert!(h2.is_some());
        let Some(h2) = h2 else { return };
        assert!(!begin(&h2, 1200.0));
        record(&h2, false, 1200.0).await;
        let s = h2.boot.summary();
        assert_eq!((s.ready_s, s.restarts_30d), (Some(4.2), 0), "this boot's row, found by its id");
        let rows = h2.store.run(|db| db.boots()).await.unwrap_or_default();
        assert_eq!(rows.len(), 1);
        // the heartbeat and the stop signal: a plain service restart is not planned
        put(&root, "proc/uptime", "1800.00 900.00\n");
        heartbeat(&h2).await;
        put(&root, "run/openrc/softlevel", "default\n");
        stop(&h2).await;
        let rows = h2.store.run(|db| db.boots()).await.unwrap_or_default();
        assert_eq!(rows.first().map(|r| (r.last_seen_s, r.planned)), Some((1800.0, false)));
        // a power cut, then the next boot: the first ended unexpectedly
        let _ = std::fs::remove_file(root.join("run/smhubd-started"));
        let _ = std::fs::remove_file(root.join("run/openrc/softlevel"));
        put(&root, "proc/uptime", "3.90 3.00\n");
        put(&root, "proc/sys/kernel/random/boot_id", "boot-b\n");
        let h3 = hub(&root);
        assert!(h3.is_some());
        let Some(h3) = h3 else { return };
        assert!(begin(&h3, 3.9));
        record(&h3, true, 3.9).await;
        let s = h3.boot.summary();
        assert_eq!((s.ready_s, s.restarts_30d, s.unexpected_30d), (Some(3.9), 1, 1));
        assert!((s.longest_ended_s - 1800.0).abs() < 1e-6);
        assert!(s.last_unexpected_at.is_some());
        // the note about it goes for good once it was seen, also after a restart of the daemon
        assert_eq!(json(&h3)["unexpected_seen"], false);
        assert!(seen(&h3).await.is_ok());
        assert_eq!(json(&h3)["unexpected_seen"], true);
        heartbeat(&h3).await;
        assert_eq!(json(&h3)["unexpected_seen"], true, "the summary is built again every 30 minutes");
        let h3b = hub(&root);
        assert!(h3b.is_some());
        let Some(h3b) = h3b else { return };
        record(&h3b, false, 8.0).await;
        assert_eq!(json(&h3b)["unexpected_seen"], true);
        // the OS's ready mark, made just now at an uptime of 20 s (the watcher drops the cache)
        put(&root, "proc/uptime", "20.00 3.00\n");
        std::fs::write(root.join("etc/init.d/api-ready"), "").unwrap_or_default();
        let _ = std::os::unix::fs::symlink(root.join("etc/init.d/api-ready"), root.join("run/openrc/started/api-ready"));
        h3.sys.services_changed();
        services_changed(&h3).await;
        let os = h3.boot.summary().os_ready_s;
        assert!(os.is_some_and(|v| (18.0..=20.0).contains(&v)), "{os:?}");
        let rows = h3.store.run(|db| db.boots()).await.unwrap_or_default();
        assert_eq!(rows.last().and_then(|r| r.os_ready_s), os, "written once");
        // the hub restarts through the API: planned, also when the runlevel is not seen
        planned(&h3).await;
        stop(&h3).await;
        let rows = h3.store.run(|db| db.boots()).await.unwrap_or_default();
        assert_eq!(rows.last().map(|r| r.planned), Some(true));
        let v = json(&h3);
        assert_eq!(v["restarts_30d"], 1);
        assert!(v["uptime_longest_s"].as_f64().is_some_and(|l| (l - 1800.0).abs() < 1e-6));
        // another power cut has a note of its own
        let boots = [("boot-c", "5.00 3.00\n"), ("boot-d", "6.00 3.00\n")];
        for (n, (id, up)) in boots.into_iter().enumerate() {
            let _ = std::fs::remove_file(root.join("run/smhubd-started"));
            put(&root, "proc/uptime", up);
            put(&root, "proc/sys/kernel/random/boot_id", &format!("{id}\n"));
            let h = hub(&root);
            assert!(h.is_some());
            let Some(h) = h else { return };
            begin(&h, 5.0);
            record(&h, true, 5.0).await;
            // boot-c followed the planned restart, boot-d a cut
            assert_eq!(json(&h)["unexpected_seen"], n == 0, "{id}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
