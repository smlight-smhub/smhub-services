//! Shared state of the daemon: the OS layer, the store, sessions, the event bus, operations.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use serde_json::Value;
use smhub_model::time::{now_unix, rfc3339};
use smhub_model::{Error, Result};
use smhub_store::Store;
use smhub_sys::Sys;
use tokio::sync::{Semaphore, broadcast};

/// Limits from `docs/architecture.md` ("Limits").
pub mod limits {
    pub const EVENT_CLIENTS: usize = 16;
    pub const BUS: usize = 256;
    pub const LOG_FOLLOWERS: usize = 4;
    pub const TERMINALS: usize = 2;
    pub const OPERATIONS_KEPT: usize = 20;
    pub const BODY: usize = 256 * 1024;
    pub const PIECE: usize = 768 * 1024;
    pub const UPLOAD_MAX: u64 = 2 * 1024 * 1024 * 1024;
    pub const SESSION_DAYS: i64 = 30;
    /// At shutdown, how long a running radio flash may still take before its helper is stopped.
    /// Within OpenRC's `retry="TERM/30/KILL/5"`, with the helper's 3 s from SIGTERM to SIGKILL.
    pub const FLASH_DRAIN: std::time::Duration = std::time::Duration::from_secs(24);
    /// After the helper was told to stop, how long the flash still has to end.
    pub const FLASH_DRAIN_STOP: std::time::Duration = std::time::Duration::from_secs(4);
}

/// Operations a restart or power-off from the API waits for (see [`Hub::power_blocker`]).
pub const POWER_BLOCKERS: [&str; 4] = ["os_update", "radio_flash", "backup_restore", "factory_restore"];

/// Where the daemon is between start and exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shutdown {
    Running,
    /// Stopping: no new operation starts; a running radio flash may still finish.
    Draining,
    /// Stopping now: a radio flash stops its helper.
    Now,
}

/// What travels on the event bus.
#[derive(Debug, Clone)]
pub enum BusEvent {
    /// A resource's new state, computed once for every subscriber.
    State(&'static str, Arc<Value>),
    /// An operation changed.
    Operation(Arc<Value>),
}

/// Resources a client can subscribe to on the event connection.
pub const RESOURCES: [&str; 14] =
    ["system", "metrics", "network", "wifi", "services", "apps", "updates", "lte", "radios", "operations", "vpn", "hardware", "audio", "ir"];

/// An API token as the sign-in layer keeps it (its hash is the map key).
#[derive(Debug, Clone)]
pub struct TokenInfo {
    pub id: String,
    pub user_id: String,
    pub name: String,
    /// When its last use was written to the store.
    pub last_written: i64,
}

pub fn resource_name(s: &str) -> Option<&'static str> {
    RESOURCES.iter().copied().find(|r| *r == s)
}

/// Startup configuration.
#[derive(Debug, Clone)]
pub struct Config {
    pub version: String,
    /// Directory for upload pieces (on the user partition, not in RAM).
    pub upload_dir: std::path::PathBuf,
}

/// An operation, as the API shows it.
#[derive(Debug, Clone, Serialize)]
pub struct Operation {
    pub id: String,
    pub kind: &'static str,
    pub target: Option<String>,
    pub state: &'static str,
    pub progress: Option<f64>,
    pub step: Option<String>,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub error: Option<String>,
    pub reboot_needed: bool,
    /// Folders a restore left untouched (backup_restore, factory_restore; D60).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<smhub_sys::backups::Skipped>,
}

/// A session kept in memory; the store keeps only the token's hash.
#[derive(Debug, Clone)]
pub struct Session {
    pub user_id: String,
    pub expires: i64,
}

/// Everything handlers share.
pub struct Hub {
    pub sys: Arc<Sys>,
    pub store: Store,
    pub cfg: Config,
    pub bus: broadcast::Sender<BusEvent>,
    pub sessions: Mutex<BTreeMap<String, Session>>,
    pub operations: Mutex<Vec<Operation>>,
    /// Whether the daemon is stopping (see [`Hub::drain`]).
    pub shutdown: tokio::sync::watch::Sender<Shutdown>,
    /// Subscriber counts per resource; watchers run only while a resource has subscribers.
    pub subscribers: Mutex<BTreeMap<&'static str, usize>>,
    pub event_clients: AtomicUsize,
    pub log_followers: AtomicUsize,
    pub terminals: AtomicUsize,
    /// One password check at a time (Argon2 needs 19 MiB).
    pub password_checks: Semaphore,
    pub auth_failures: Mutex<Vec<i64>>,
    pub uploads: Mutex<BTreeMap<String, Upload>>,
    pub watchers: Mutex<BTreeMap<&'static str, tokio::task::JoinHandle<()>>>,
    /// Sign-in required (page `security`, key `enabled`).
    pub security_required: std::sync::atomic::AtomicBool,
    /// No one has finished or skipped the first-run setup on this hub, and it is not an upgrade.
    pub setup_needed: std::sync::atomic::AtomicBool,
    /// The account an open hub acts as.
    pub open_user: Mutex<Option<smhub_store::UserRow>>,
    /// When the hub's own background check for OS updates last ran.
    pub updates_checked: Mutex<Option<i64>>,
    /// Detected hardware features, refreshed at most every ten minutes.
    pub features: Mutex<Option<(i64, Value)>>,
    /// When Wi-Fi last scanned on request.
    pub wifi_scanned: Mutex<Option<i64>>,
    /// Internet reachability, reused for a minute.
    pub internet: Mutex<Option<(i64, Option<bool>)>>,
    /// The list of community apps as last read, one reader at a time, and when the installed ones
    /// were last asked for.
    pub community: Mutex<Option<crate::community::Kept>>,
    pub community_read: tokio::sync::Mutex<()>,
    pub community_checked: Mutex<i64>,
    /// The modem's last answers, reused for twenty seconds.
    pub modem: Mutex<Option<(i64, Value)>>,
    /// API tokens by hash.
    pub tokens: Mutex<BTreeMap<String, TokenInfo>>,
    /// One SSH change at a time: held across the lock-out check, the write and the sshd restart.
    pub ssh: tokio::sync::Mutex<()>,
    /// The hub's own hardware.
    pub hw: crate::hw::Hw,
    /// This boot and the ones before it (the boot record).
    pub boot: crate::boots::Boots,
}

#[derive(Debug, Clone)]
pub struct Upload {
    pub path: std::path::PathBuf,
    pub size: u64,
    pub received: u64,
    pub name: Option<String>,
    pub created: i64,
}

pub type AppState = Arc<Hub>;

pub(crate) fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Hub {
    pub fn new(sys: Arc<Sys>, store: Store, cfg: Config) -> AppState {
        let (bus, _) = broadcast::channel(limits::BUS);
        Arc::new(Self {
            sys,
            store,
            cfg,
            bus,
            sessions: Mutex::new(BTreeMap::new()),
            operations: Mutex::new(Vec::new()),
            shutdown: tokio::sync::watch::Sender::new(Shutdown::Running),
            subscribers: Mutex::new(BTreeMap::new()),
            event_clients: AtomicUsize::new(0),
            log_followers: AtomicUsize::new(0),
            terminals: AtomicUsize::new(0),
            password_checks: Semaphore::new(1),
            auth_failures: Mutex::new(Vec::new()),
            uploads: Mutex::new(BTreeMap::new()),
            watchers: Mutex::new(BTreeMap::new()),
            security_required: std::sync::atomic::AtomicBool::new(false),
            setup_needed: std::sync::atomic::AtomicBool::new(false),
            open_user: Mutex::new(None),
            updates_checked: Mutex::new(None),
            features: Mutex::new(None),
            wifi_scanned: Mutex::new(None),
            internet: Mutex::new(None),
            community: Mutex::new(None),
            community_read: tokio::sync::Mutex::new(()),
            community_checked: Mutex::new(0),
            modem: Mutex::new(None),
            tokens: Mutex::new(BTreeMap::new()),
            ssh: tokio::sync::Mutex::new(()),
            hw: crate::hw::Hw::default(),
            boot: crate::boots::Boots::default(),
        })
    }

    /// Whether anybody listens to a resource.
    pub fn has_subscribers(&self, r: &'static str) -> bool {
        lock(&self.subscribers).get(r).copied().unwrap_or(0) > 0
    }

    /// Send a resource's state to its subscribers, and tell what was sent. Nothing is computed
    /// when nobody listens.
    pub async fn publish(self: &Arc<Self>, r: &'static str) -> Option<Arc<Value>> {
        if !self.has_subscribers(r) {
            return None;
        }
        match crate::resources::state(self, r).await {
            Ok(v) => {
                let v = Arc::new(v);
                let _ = self.bus.send(BusEvent::State(r, Arc::clone(&v)));
                Some(v)
            }
            Err(e) => {
                tracing::warn!("state of {r}: {e}");
                None
            }
        }
    }

    /// Publish several resources, in the background.
    pub fn publish_later(self: &Arc<Self>, rs: &[&'static str]) {
        let st = Arc::clone(self);
        let rs = rs.to_vec();
        tokio::spawn(async move {
            for r in rs {
                st.publish(r).await;
            }
        });
    }

    /// Start an operation. Fails with `busy` when one of the same kind and target, another app
    /// operation or another operation on the same radio (or on one that restarts together with
    /// it) runs, or when an OS update or restore runs (they exclude everything else).
    pub fn start_op(self: &Arc<Self>, kind: &'static str, target: Option<String>) -> Result<OpHandle> {
        if *self.shutdown.borrow() != Shutdown::Running {
            return Err(Error::Busy("the hub's service is stopping".into()));
        }
        let radios = self.radios_of(target.as_deref());
        let mut ops = lock(&self.operations);
        let exclusive = |k: &str| matches!(k, "os_update" | "backup_restore" | "factory_restore");
        if let Some(r) = ops.iter().find(|o| {
            o.state == "running"
                && (exclusive(o.kind)
                    || exclusive(kind)
                    || (o.kind == kind && o.target == target)
                    || (kind.starts_with("app") && o.kind.starts_with("app"))
                    || (kind.starts_with("radio_") && o.kind.starts_with("radio_") && (o.target == target || o.target.as_ref().is_some_and(|t| radios.contains(t)))))
        }) {
            return Err(Error::Busy(format!("{} is still running", r.kind)));
        }
        let id = smhub_auth::new_id()?;
        let op = Operation {
            id: id.clone(),
            kind,
            target,
            state: "running",
            progress: None,
            step: None,
            started_at: rfc3339(now_unix()),
            finished_at: None,
            error: None,
            reboot_needed: false,
            skipped: Vec::new(),
        };
        ops.push(op.clone());
        let excess = ops.len().saturating_sub(limits::OPERATIONS_KEPT);
        if excess > 0 {
            let mut removed = 0;
            ops.retain(|o| {
                if removed < excess && o.state != "running" {
                    removed += 1;
                    false
                } else {
                    true
                }
            });
        }
        drop(ops);
        self.op_changed(&op);
        crate::hw::op_started(self, kind);
        Ok(OpHandle { st: Arc::clone(self), id })
    }

    /// The numbers of the other radios an operation on this radio restarts too.
    fn radios_of(&self, target: Option<&str>) -> Vec<String> {
        let slot = target.and_then(|t| t.parse::<u8>().ok()).and_then(|i| self.sys.model().radios.iter().find(|r| r.index == i));
        slot.map(|s| self.sys.radio_partners(s).iter().map(|r| r.index.to_string()).collect()).unwrap_or_default()
    }

    fn op_changed(self: &Arc<Self>, op: &Operation) {
        if let Ok(v) = serde_json::to_value(op) {
            let _ = self.bus.send(BusEvent::Operation(Arc::new(v)));
        }
        // a handle dropped outside the runtime (at exit) changes the list without publishing
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            let st = Arc::clone(self);
            rt.spawn(async move { st.publish("operations").await });
        }
    }

    pub fn operations(&self) -> Vec<Operation> {
        lock(&self.operations).clone()
    }

    pub fn operation(&self, id: &str) -> Option<Operation> {
        lock(&self.operations).iter().find(|o| o.id == id).cloned()
    }

    pub fn running_op(&self, kind: &str) -> bool {
        lock(&self.operations).iter().any(|o| o.kind == kind && o.state == "running")
    }

    /// A running operation that a restart or power-off from the API would leave unfinished:
    /// the exclusive ones (OS update, restores) and a radio flash. The API refuses to restart
    /// while one runs unless the request says `force`.
    pub fn power_blocker(&self) -> Option<&'static str> {
        let ops = lock(&self.operations);
        let blocks = |k: &str| POWER_BLOCKERS.contains(&k);
        ops.iter().find(|o| o.state == "running" && blocks(o.kind)).map(|o| o.kind)
    }

    /// Completes when the daemon stops now: a radio flash then stops its helper.
    pub fn stop_signal(&self) -> impl std::future::Future<Output = ()> + Send + 'static {
        let mut rx = self.shutdown.subscribe();
        async move {
            if rx.wait_for(|s| *s == Shutdown::Now).await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }

    /// Whether the daemon is stopping now.
    pub fn stopping_now(&self) -> bool {
        *self.shutdown.borrow() == Shutdown::Now
    }

    /// At shutdown, before the server stops: refuse new operations, give a running radio flash
    /// up to [`limits::FLASH_DRAIN`] to finish (as 1.x does), then stop it. The service the flash
    /// stopped is started again at the next start (`Sys::radio_leftovers`).
    pub async fn drain(&self) {
        self.drain_for(limits::FLASH_DRAIN, limits::FLASH_DRAIN_STOP).await;
    }

    async fn drain_for(&self, wait: std::time::Duration, then: std::time::Duration) {
        self.shutdown.send_replace(Shutdown::Draining);
        let flashing = || self.running_op("radio_flash");
        if !flashing() {
            return;
        }
        tracing::info!("waiting up to {} s for the radio flash to finish", wait.as_secs());
        let until = |limit: std::time::Duration| async move {
            let end = tokio::time::Instant::now() + limit;
            while flashing() && tokio::time::Instant::now() < end {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
        };
        until(wait).await;
        if flashing() {
            tracing::warn!("the radio flash did not finish in time; stopping it");
            self.shutdown.send_replace(Shutdown::Now);
            until(then).await;
        }
    }

    pub fn subscribe_counts(&self, rs: &[&'static str], delta: isize) {
        let mut m = lock(&self.subscribers);
        for r in rs {
            let e = m.entry(r).or_insert(0);
            *e = if delta >= 0 { *e + delta.unsigned_abs() } else { e.saturating_sub(delta.unsigned_abs()) };
        }
    }

    pub fn inc(c: &AtomicUsize, max: usize) -> bool {
        c.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| if n < max { Some(n + 1) } else { None }).is_ok()
    }

    pub fn dec(c: &AtomicUsize) {
        let _ = c.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| Some(n.saturating_sub(1)));
    }
}

/// Handle to a running operation.
pub struct OpHandle {
    st: AppState,
    id: String,
}

impl OpHandle {
    pub fn id(&self) -> &str {
        &self.id
    }

    fn update<F: FnOnce(&mut Operation)>(&self, f: F) {
        let snapshot = {
            let mut ops = lock(&self.st.operations);
            match ops.iter_mut().find(|o| o.id == self.id) {
                Some(o) => {
                    f(o);
                    o.clone()
                }
                None => return,
            }
        };
        self.st.op_changed(&snapshot);
    }

    pub fn progress(&self, percent: Option<f64>, step: Option<&str>) {
        self.update(|o| {
            if let Some(p) = percent {
                o.progress = Some(p.clamp(0.0, 100.0));
            }
            if let Some(s) = step {
                o.step = Some(s.to_owned());
            }
        });
    }

    pub fn reboot_needed(&self) {
        self.update(|o| o.reboot_needed = true);
    }

    /// The folders a restore leaves untouched.
    pub fn skipped(&self, list: Vec<smhub_sys::backups::Skipped>) {
        self.update(|o| o.skipped = list);
    }

    pub fn finish(&self, result: &Result<()>) {
        self.update(|o| {
            o.finished_at = Some(rfc3339(now_unix()));
            match result {
                Ok(()) => {
                    o.state = "succeeded";
                    o.progress = Some(100.0);
                }
                Err(e) => {
                    o.state = "failed";
                    o.error = Some(e.message().to_owned());
                }
            }
        });
        if let Some(op) = self.snapshot() {
            crate::hw::op_finished(&self.st, op.kind, result.is_ok());
        }
    }

    /// The operation as it is now.
    pub fn snapshot(&self) -> Option<Operation> {
        self.st.operation(&self.id)
    }
}

/// A handle dropped while its operation still runs (its task panicked or was cancelled): the
/// operation fails as interrupted, so it does not block its slot.
impl Drop for OpHandle {
    fn drop(&mut self) {
        if self.snapshot().is_none_or(|o| o.state != "running") {
            return;
        }
        tracing::warn!("operation {} ended without a result", self.id);
        let interrupted = Err(Error::internal("interrupted"));
        if tokio::runtime::Handle::try_current().is_ok() {
            self.finish(&interrupted);
        } else {
            self.update(|o| {
                o.finished_at = Some(rfc3339(now_unix()));
                o.state = "failed";
                o.error = Some("interrupted".into());
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn hub(name: &str) -> Option<(std::path::PathBuf, AppState)> {
        let root = std::env::temp_dir().join(format!("smhub-state-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap_or_default();
        let up = smhub_store::Upgrade { zigbee_adapter: "zstack", rtos_key: "" };
        let store = Store::open(&root.join("backend.db"), &root.join("smhubd.db"), &up).ok()?;
        let sys = Arc::new(Sys::new(&root, None));
        let hub = Hub::new(sys, store, Config { version: "test".into(), upload_dir: root.join("up") });
        Some((root, hub))
    }

    #[tokio::test]
    async fn a_dropped_handle_fails_its_operation() {
        let made = hub("drop");
        assert!(made.is_some(), "the test store did not open");
        let Some((root, hub)) = made else { return };
        let op = hub.start_op("radio_flash", Some("1".into()));
        assert!(op.is_ok());
        let id = op.as_ref().map(|o| o.id().to_owned()).unwrap_or_default();
        // a task that is cancelled (or panics) drops its handle
        let task = tokio::spawn(async move {
            let _op = op;
            std::future::pending::<()>().await;
        });
        tokio::task::yield_now().await;
        task.abort();
        assert!(task.await.is_err());
        let o = hub.operation(&id);
        assert_eq!(o.as_ref().map(|o| o.state), Some("failed"));
        assert_eq!(o.and_then(|o| o.error).as_deref(), Some("interrupted"));
        // the slot is free again
        assert!(hub.start_op("radio_flash", Some("1".into())).is_ok());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn a_finished_handle_keeps_its_result() {
        let made = hub("finish");
        assert!(made.is_some(), "the test store did not open");
        let Some((root, hub)) = made else { return };
        let op = hub.start_op("radio_flash", Some("1".into()));
        assert!(op.is_ok());
        if let Ok(op) = op {
            let id = op.id().to_owned();
            op.finish(&Ok(()));
            drop(op);
            assert_eq!(hub.operation(&id).map(|o| o.state), Some("succeeded"));
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn one_operation_at_a_time_on_a_radio() {
        let made = hub("radio");
        assert!(made.is_some(), "the test store did not open");
        let Some((root, hub)) = made else { return };
        let flash = hub.start_op("radio_flash", Some("1".into()));
        assert!(flash.is_ok());
        assert!(hub.start_op("radio_reset", Some("1".into())).is_err(), "the same radio is being flashed");
        let reset = hub.start_op("radio_reset", Some("2".into()));
        assert!(reset.is_ok(), "another radio is free");
        assert!(hub.start_op("radio_flash", Some("2".into())).is_err(), "that radio is being restarted");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn restarting_waits_for_long_operations() {
        let made = hub("power");
        assert!(made.is_some(), "the test store did not open");
        let Some((root, hub)) = made else { return };
        assert_eq!(hub.power_blocker(), None);
        let install = hub.start_op("app_install", Some("x".into()));
        assert_eq!(hub.power_blocker(), None, "an app install does not block");
        let flash = hub.start_op("radio_flash", Some("1".into()));
        assert_eq!(hub.power_blocker(), Some("radio_flash"));
        if let Ok(op) = &flash {
            op.finish(&Ok(()));
        }
        assert_eq!(hub.power_blocker(), None, "a finished flash does not block");
        if let Ok(op) = &install {
            op.finish(&Ok(()));
        }
        let update = hub.start_op("os_update", Some("2.1".into()));
        assert_eq!(hub.power_blocker(), Some("os_update"));
        drop(update);
        assert_eq!(hub.power_blocker(), None, "an interrupted update does not block");
        let restore = hub.start_op("backup_restore", None);
        assert!(restore.is_ok());
        assert_eq!(hub.power_blocker(), Some("backup_restore"));
        drop(restore);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn shutdown_waits_for_a_flash() {
        let made = hub("drain");
        assert!(made.is_some(), "the test store did not open");
        let Some((root, hub)) = made else { return };
        let op = hub.start_op("radio_flash", Some("1".into()));
        assert!(op.is_ok());
        // a flash that ends by itself after 300 ms
        let task = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            if let Ok(op) = op {
                op.finish(&Ok(()));
            }
        });
        hub.drain_for(Duration::from_secs(5), Duration::from_secs(1)).await;
        assert!(!hub.running_op("radio_flash"));
        assert!(!hub.stopping_now(), "the flash finished in time");
        assert!(hub.start_op("app_install", Some("x".into())).is_err(), "no new operation while stopping");
        let _ = task.await;
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn shutdown_stops_a_flash_that_takes_too_long() {
        let made = hub("stop");
        assert!(made.is_some(), "the test store did not open");
        let Some((root, hub)) = made else { return };
        let op = hub.start_op("radio_flash", Some("2".into()));
        assert!(op.is_ok());
        let stop = hub.stop_signal();
        let task = tokio::spawn(async move {
            stop.await;
            if let Ok(op) = op {
                op.finish(&Err(Error::Unavailable("stopped".into())));
            }
        });
        let started = std::time::Instant::now();
        hub.drain_for(Duration::from_millis(300), Duration::from_secs(2)).await;
        assert!(hub.stopping_now());
        assert!(!hub.running_op("radio_flash"));
        assert!(started.elapsed() < Duration::from_secs(2));
        let _ = task.await;
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn shutdown_without_a_flash_is_immediate() {
        let made = hub("idle");
        assert!(made.is_some(), "the test store did not open");
        let Some((root, hub)) = made else { return };
        let started = std::time::Instant::now();
        hub.drain().await;
        assert!(started.elapsed() < Duration::from_millis(100));
        let _ = std::fs::remove_dir_all(&root);
    }
}
