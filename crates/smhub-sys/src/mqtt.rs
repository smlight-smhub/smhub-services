//! The Mosquitto broker: `mosquitto.conf` through the line-preserving editor (old `mqtt` page
//! handler, reference §4.8) and the password file in mosquitto's `$7$` format (§2.6).

use serde::Serialize;
use smhub_model::{Error, Result};

use crate::flatconf::FlatConf;
use crate::{Sys, fsx};

pub const CONF: &str = "/etc/mosquitto/mosquitto.conf";
pub const PASSWD: &str = "/var/lib/mosquitto/passwd";

#[derive(Debug, Clone, Serialize, Default, PartialEq, Eq)]
pub struct Bridge {
    pub enabled: bool,
    pub connection: String,
    pub address: String,
    pub username: String,
    #[serde(skip)]
    pub password: String,
    pub password_set: bool,
    pub topics: Vec<String>,
    pub clean_session: bool,
}

#[derive(Debug, Clone, Serialize, Default, PartialEq, Eq)]
pub struct Mqtt {
    pub port: u16,
    pub allow_external: bool,
    pub allow_anonymous: bool,
    pub bridge: Bridge,
}

fn first(c: &FlatConf, k: &str) -> Option<String> {
    c.get_active(k).into_iter().next()
}

/// Where the broker listens, if not on every interface.
const LOCAL: &str = "127.0.0.1";

/// The broker's settings as Mosquitto 2 actually applies them.
///
/// - No `listener` line (the OS image's file): Mosquitto runs in "local only mode", listening
///   on the loopback interface and letting clients in without a password unless the file says
///   `allow_anonymous false`. Apps on the hub, such as Zigbee2MQTT as installed, connect that way.
/// - A `listener` line: without an address (or with 0.0.0.0) it listens on every interface;
///   `allow_anonymous` then defaults to false.
///
/// The old backend read "no 0.0.0.0" as "not reachable from the network" and an absent
/// `allow_anonymous` as false, so its first save locked such apps out (and the switch did not
/// change where the broker listened).
pub fn read_mqtt(c: &FlatConf) -> Mqtt {
    let listener = first(c, "listener");
    let (port, allow_external, allow_anonymous) = match &listener {
        None => (1883, false, first(c, "allow_anonymous").as_deref() != Some("false")),
        Some(l) => {
            let mut parts = l.split_whitespace();
            let port = parts.next().and_then(|p| p.parse().ok()).unwrap_or(1883);
            let bind = parts.next().unwrap_or("");
            let external = matches!(bind, "" | "0.0.0.0" | "::");
            (port, external, first(c, "allow_anonymous").is_some_and(|v| v == "true"))
        }
    };
    let connection = first(c, "connection").unwrap_or_default();
    let password = first(c, "remote_password").unwrap_or_default();
    Mqtt {
        port,
        allow_external,
        allow_anonymous,
        bridge: Bridge {
            enabled: !connection.is_empty(),
            connection,
            address: first(c, "address").unwrap_or_default(),
            username: first(c, "remote_username").unwrap_or_default(),
            password_set: !password.is_empty(),
            password,
            topics: c.get_active_in("topic", first_bridge(c)),
            clean_session: first(c, "cleansession").is_none_or(|v| v == "true"),
        },
    }
}

/// The lines of the first bridge: from its `connection` line to the next one (a second bridge
/// keeps its own `topic` lines); the whole file when no bridge is on.
fn first_bridge(c: &FlatConf) -> std::ops::Range<usize> {
    match c.active_at("connection", 0) {
        Some(start) => start..c.active_at("connection", 1).unwrap_or(c.len()),
        None => 0..c.len(),
    }
}

/// The `listener` value for these settings, keeping the form the file already has: a bare
/// port (every interface, as the old backend wrote it) stays bare.
fn listener_value(c: &FlatConf, m: &Mqtt) -> String {
    if !m.allow_external {
        return format!("{} {LOCAL}", m.port);
    }
    let bare = first(c, "listener").is_some_and(|l| l.split_whitespace().nth(1).is_none());
    if bare { m.port.to_string() } else { format!("{} 0.0.0.0", m.port) }
}

/// Check the settings; returns the old-style page values for the database.
fn check_mqtt(m: &Mqtt) -> Result<Vec<(String, String)>> {
    if m.port == 0 {
        return Err(Error::invalid("port", "use a port from 1 to 65535"));
    }
    let b = &m.bridge;
    if b.enabled {
        if b.connection.trim().is_empty() || b.connection.contains(char::is_whitespace) {
            return Err(Error::invalid("bridge.connection", "give the bridge a name without spaces"));
        }
        if b.address.trim().is_empty() {
            return Err(Error::invalid("bridge.address", "give the remote broker's host:port"));
        }
        if b.topics.is_empty() {
            return Err(Error::invalid("bridge.topics", "bridge at least one topic, e.g. # both 0"));
        }
    }
    let on = |s: &str| if b.enabled { s.to_owned() } else { String::new() };
    // the old page value: the port, with 0.0.0.0 when other devices may connect
    let page_listener = if m.allow_external { format!("{} 0.0.0.0", m.port) } else { m.port.to_string() };
    let tf = |v: bool| if v { "True".to_owned() } else { "False".to_owned() };
    Ok(vec![
        ("listener_port".into(), page_listener),
        ("allow_anonymous".into(), tf(m.allow_anonymous)),
        ("enable_bridge_mode".into(), tf(b.enabled)),
        ("remote_connection".into(), on(&b.connection)),
        ("remote_address".into(), on(&b.address)),
        ("remote_username".into(), on(&b.username)),
        ("remote_password".into(), on(&b.password)),
        ("bridge_topic".into(), if b.enabled { serde_json::to_string(&b.topics).unwrap_or_default() } else { String::new() }),
        ("clean_session".into(), if b.enabled { tf(b.clean_session) } else { String::new() }),
    ])
}

/// Put the page's settings into the file and leave everything else as it is:
///
/// - Only the first (default) listener changes: its `listener` line, and the first
///   `allow_anonymous`. Further `listener` blocks (WebSockets, TLS) and their options stay.
/// - Only the first bridge changes: its `connection`, `address`, credentials, `cleansession`
///   and its own `topic` lines.
/// - `password_file` is turned on only when password sign-in is (an existing line is kept as
///   it is, as the file 1.x writes has one).
/// - The fixed values 1.x writes (persistence, log file) fill in only where the file has no
///   active line of its own.
pub fn edit_mqtt(c: &mut FlatConf, m: &Mqtt) {
    let b = &m.bridge;
    let on = |s: &str| if b.enabled { s.to_owned() } else { String::new() };
    let listener = listener_value(c, m);
    for (k, v) in [("persistence_file", "mosquitto.db"), ("persistence_location", "/var/lib/mosquitto/"), ("log_dest", "file /var/log/mosquitto.log")] {
        if c.active_at(k, 0).is_none() {
            c.set_first(k, v);
        }
    }
    if !m.allow_anonymous && c.active_at("password_file", 0).is_none() {
        c.set_first("password_file", PASSWD);
    }
    c.set_first("listener", &listener);
    c.set_first("allow_anonymous", if m.allow_anonymous { "true" } else { "false" });
    // a bridge's `topic` lines follow its `connection` line: with a bridge on, they are found
    // before it is changed (turning it off must not reach a second bridge's lines); without
    // one, after its `connection` line is in place
    let topics: Vec<String> = if b.enabled { b.topics.iter().map(|t| t.trim().to_owned()).collect() } else { vec![String::new()] };
    let had_bridge = c.active_at("connection", 0).is_some();
    if had_bridge {
        let range = first_bridge(c);
        c.set_in("topic", &topics, range);
    }
    c.set_first("connection", &on(b.connection.trim()));
    c.set_first("address", &on(b.address.trim()));
    c.set_first("remote_username", &on(&b.username));
    c.set_first("remote_password", &on(&b.password));
    c.set_first("cleansession", &on(if b.clean_session { "true" } else { "false" }));
    if !had_bridge {
        let range = first_bridge(c);
        c.set_in("topic", &topics, range);
    }
}

impl Sys {
    fn mqtt_conf(&self) -> FlatConf {
        let text = fsx::read_opt(&self.p(CONF)).ok().flatten().unwrap_or_default();
        FlatConf::parse(&text, &["#"])
    }

    /// Settings as the broker applies them (see `read_mqtt`).
    pub fn mqtt(&self) -> Mqtt {
        read_mqtt(&self.mqtt_conf())
    }

    /// Save the page's settings and restart the broker. Only what the page owns changes (see
    /// `edit_mqtt`); the file is replaced atomically, and when the broker does not run with it,
    /// the old file is put back, the broker started again and an error returned. Returns the
    /// old-style page values for the database.
    pub async fn set_mqtt(&self, m: &Mqtt) -> Result<Vec<(String, String)>> {
        let page = check_mqtt(m)?;
        let path = self.p(CONF);
        let old = fsx::read_opt(&path)?;
        let mut c = FlatConf::parse(old.as_deref().unwrap_or(""), &["#"]);
        edit_mqtt(&mut c, m);
        if first(&c, "password_file").as_deref() == Some(PASSWD) {
            self.ensure_passwd()?;
        }
        let new = c.render();
        if old.as_deref() != Some(new.as_str()) {
            fsx::write_atomic(&path, new.as_bytes())?;
        }
        if !self.service_exists("mosquitto") {
            return Ok(page);
        }
        if let Err(e) = self.restart_broker().await {
            tracing::warn!("mosquitto did not run with the new settings, putting the old ones back: {e}");
            let back = match &old {
                Some(text) => fsx::write_atomic(&path, text.as_bytes()),
                None => std::fs::remove_file(&path).map_err(|e| Error::internal(format!("remove {}: {e}", path.display()))),
            };
            if let Err(w) = back {
                tracing::error!("could not put the old mosquitto.conf back: {w}");
            } else if let Err(r) = self.restart_broker().await {
                tracing::error!("mosquitto did not run with the old settings either: {r}");
            }
            return Err(Error::Specific {
                code: "mqtt_not_started",
                field: None,
                message: format!("the broker did not start with these settings; the previous ones are back ({e})"),
            });
        }
        Ok(page)
    }

    /// Restart the broker and make sure it still runs a moment later (a broker that reads its
    /// file after OpenRC let it go stops on its own).
    async fn restart_broker(&self) -> Result<()> {
        self.service_action("mosquitto", "restart").await?;
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        self.services_changed();
        match self.services().await.get("mosquitto").copied() {
            Some(crate::services::State::Crashed | crate::services::State::Stopped) => Err(Error::internal("mosquitto stopped after its restart")),
            _ => Ok(()),
        }
    }

    /// An empty password file when there is none: Mosquitto does not start when the file its
    /// `password_file` names is missing.
    fn ensure_passwd(&self) -> Result<()> {
        let path = self.p(PASSWD);
        if path.exists() {
            return Ok(());
        }
        fsx::write_atomic_private(&path, b"", 0o600)?;
        if let Some((uid, gid, _)) = fsx::user_ids(&self.p("/etc/passwd"), "mosquitto") {
            fsx::chown(&path, uid, gid);
        }
        Ok(())
    }

    /// Broker accounts in the password file.
    pub fn mqtt_users(&self) -> Vec<String> {
        fsx::read_opt(&self.p(PASSWD))
            .ok()
            .flatten()
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.trim().split_once(':').map(|(u, _)| u.to_owned()))
            .filter(|u| !u.is_empty())
            .collect()
    }

    fn write_passwd(&self, lines: &[String]) -> Result<()> {
        let mut text = lines.join("\n");
        text.push('\n');
        let path = self.p(PASSWD);
        fsx::write_atomic_private(&path, text.as_bytes(), 0o600)?;
        if let Some((uid, gid, _)) = fsx::user_ids(&self.p("/etc/passwd"), "mosquitto") {
            fsx::chown(&path, uid, gid);
        }
        Ok(())
    }

    /// Add a broker account or replace its password.
    pub fn mqtt_add_user(&self, username: &str, password: &str) -> Result<()> {
        let entry = smhub_auth::mosquitto_entry(username, password)?;
        let mut lines: Vec<String> = fsx::read_opt(&self.p(PASSWD))?
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && l.split_once(':').is_none_or(|(u, _)| u != username))
            .map(str::to_owned)
            .collect();
        lines.push(entry);
        self.write_passwd(&lines)
    }

    pub fn mqtt_delete_user(&self, username: &str) -> Result<()> {
        let text = fsx::read_opt(&self.p(PASSWD))?.unwrap_or_default();
        let before = text.lines().filter(|l| !l.trim().is_empty()).count();
        let lines: Vec<String> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && l.split_once(':').is_none_or(|(u, _)| u != username))
            .map(str::to_owned)
            .collect();
        if lines.len() == before {
            return Err(Error::not_found("broker account"));
        }
        self.write_passwd(&lines)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The relevant lines of the OS image's file: everything commented out.
    const STOCK: &str = "# Place your local configuration in /etc/mosquitto/conf.d/\n#listener\n#allow_anonymous false\n#password_file\n#connection <name>\n#address <host>\n#topic <topic>\n";

    fn sys_with(name: &str, conf: &str) -> (Sys, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!("smhub-mqtt-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("etc/mosquitto")).unwrap_or_default();
        std::fs::write(root.join("etc/mosquitto/mosquitto.conf"), conf).unwrap_or_default();
        (Sys::new(&root, None), root)
    }

    fn active(root: &std::path::Path, key: &str) -> Option<String> {
        let t = std::fs::read_to_string(root.join("etc/mosquitto/mosquitto.conf")).unwrap_or_default();
        t.lines().find_map(|l| l.strip_prefix(&format!("{key} ")).map(str::to_owned))
    }

    #[test]
    fn stock_file_is_local_only_without_password() {
        let m = read_mqtt(&FlatConf::parse(STOCK, &["#"]));
        assert_eq!((m.port, m.allow_external, m.allow_anonymous), (1883, false, true));
    }

    #[tokio::test]
    async fn no_listener_keeps_an_explicit_password_rule() -> Result<()> {
        // local only mode still applies an active `allow_anonymous false`; a save must keep it
        let (sys, root) = sys_with("no-listener-anon", "allow_anonymous false\npassword_file /var/lib/mosquitto/passwd\n");
        let m = sys.mqtt();
        assert_eq!((m.port, m.allow_external, m.allow_anonymous), (1883, false, false));
        sys.set_mqtt(&m).await?;
        assert_eq!(active(&root, "allow_anonymous").as_deref(), Some("false"));
        assert_eq!(sys.mqtt(), m);
        // a commented-out rule is not a rule
        let m = read_mqtt(&FlatConf::parse("#allow_anonymous false\n", &["#"]));
        assert!(m.allow_anonymous);
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[tokio::test]
    async fn saving_the_stock_file_keeps_apps_on_the_hub_working() -> Result<()> {
        let (sys, root) = sys_with("stock-save", STOCK);
        let m = sys.mqtt();
        sys.set_mqtt(&m).await?;
        // still loopback only and no password: an app connecting to localhost without one works
        assert_eq!(active(&root, "listener").as_deref(), Some("1883 127.0.0.1"));
        assert_eq!(active(&root, "allow_anonymous").as_deref(), Some("true"));
        assert_eq!(sys.mqtt(), m);
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[tokio::test]
    async fn a_file_the_old_backend_saved_keeps_its_behaviour() -> Result<()> {
        // the old backend wrote a bare port for "not external": that listens on every interface
        let (sys, root) = sys_with("old-file", "listener 1883\nallow_anonymous false\npassword_file /var/lib/mosquitto/passwd\n");
        let m = sys.mqtt();
        assert_eq!((m.allow_external, m.allow_anonymous), (true, false));
        sys.set_mqtt(&m).await?;
        assert_eq!(active(&root, "listener").as_deref(), Some("1883"));
        assert_eq!(active(&root, "allow_anonymous").as_deref(), Some("false"));
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[tokio::test]
    async fn switches_change_where_and_how() -> Result<()> {
        let (sys, root) = sys_with("switches", STOCK);
        let mut m = sys.mqtt();
        m.allow_external = true;
        m.port = 1884;
        sys.set_mqtt(&m).await?;
        assert_eq!(active(&root, "listener").as_deref(), Some("1884 0.0.0.0"));
        m.allow_external = false;
        m.allow_anonymous = false;
        sys.set_mqtt(&m).await?;
        assert_eq!(active(&root, "listener").as_deref(), Some("1884 127.0.0.1"));
        assert_eq!(active(&root, "allow_anonymous").as_deref(), Some("false"));
        assert_eq!(sys.mqtt(), m);
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    fn conf(root: &std::path::Path) -> String {
        std::fs::read_to_string(root.join("etc/mosquitto/mosquitto.conf")).unwrap_or_default()
    }

    #[tokio::test]
    async fn only_the_first_listener_changes() -> Result<()> {
        let text = "listener 1883\nallow_anonymous false\npassword_file /etc/mosquitto/pw\n\nlistener 9001\nprotocol websockets\n\nlistener 8883\ncertfile /etc/mosquitto/cert.pem\nkeyfile /etc/mosquitto/key.pem\n";
        let (sys, root) = sys_with("listeners", text);
        let mut m = sys.mqtt();
        assert_eq!((m.port, m.allow_external, m.allow_anonymous), (1883, true, false));
        m.port = 1884;
        m.allow_external = false;
        sys.set_mqtt(&m).await?;
        let want = "listener 1884 127.0.0.1\nallow_anonymous false\npassword_file /etc/mosquitto/pw\n\nlistener 9001\nprotocol websockets\n\nlistener 8883\ncertfile /etc/mosquitto/cert.pem\nkeyfile /etc/mosquitto/key.pem\npersistence_file mosquitto.db\npersistence_location /var/lib/mosquitto/\nlog_dest file /var/log/mosquitto.log\n";
        assert_eq!(conf(&root), want);
        assert_eq!(sys.mqtt(), m);
        // the hand-made password file is not replaced, and none is created for it
        assert!(!root.join("var/lib/mosquitto/passwd").exists());
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[tokio::test]
    async fn a_commented_listener_before_the_active_one_stays_commented() -> Result<()> {
        let (sys, root) = sys_with("commented-first", "#listener 8883\nlistener 1883 127.0.0.1\nallow_anonymous true\n");
        let mut m = sys.mqtt();
        m.port = 1885;
        sys.set_mqtt(&m).await?;
        assert!(conf(&root).starts_with("#listener 8883\nlistener 1885 127.0.0.1\nallow_anonymous true\n"));
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[tokio::test]
    async fn password_file_only_with_password_sign_in() -> Result<()> {
        let (sys, root) = sys_with("passwd", STOCK);
        let mut m = sys.mqtt();
        sys.set_mqtt(&m).await?;
        assert_eq!(active(&root, "password_file"), None);
        assert!(conf(&root).contains("#password_file\n"));
        m.allow_anonymous = false;
        sys.set_mqtt(&m).await?;
        assert_eq!(active(&root, "password_file").as_deref(), Some(PASSWD));
        // Mosquitto does not start when the named file is missing: an empty one is made
        assert_eq!(std::fs::read(root.join("var/lib/mosquitto/passwd")).ok(), Some(Vec::new()));
        sys.mqtt_add_user("bob", "secret")?;
        // turning password sign-in off again keeps the line (1.x always writes one) and the file
        m.allow_anonymous = true;
        sys.set_mqtt(&m).await?;
        assert_eq!(active(&root, "password_file").as_deref(), Some(PASSWD));
        assert_eq!(sys.mqtt_users(), vec!["bob".to_owned()]);
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[tokio::test]
    async fn a_second_bridge_keeps_its_lines() -> Result<()> {
        let text = "listener 1883\nallow_anonymous true\nconnection one\naddress a.example:1883\ntopic a/# both 0\ntopic b/# out 1\nconnection two\naddress b.example:1883\ntopic c/# in 0\n";
        let (sys, root) = sys_with("bridges", text);
        let mut m = sys.mqtt();
        assert_eq!(m.bridge.topics, vec!["a/# both 0".to_owned(), "b/# out 1".to_owned()]);
        m.bridge.topics = vec!["x/# both 2".into()];
        sys.set_mqtt(&m).await?;
        let t = conf(&root);
        assert!(t.contains("connection one\naddress a.example:1883\ntopic x/# both 2\nconnection two\naddress b.example:1883\ntopic c/# in 0\n"), "{t}");
        assert_eq!(sys.mqtt().bridge.topics, vec!["x/# both 2".to_owned()]);
        m.bridge.enabled = false;
        sys.set_mqtt(&m).await?;
        let t = conf(&root);
        assert!(t.contains("#connection\n#address\n#topic\nconnection two\naddress b.example:1883\ntopic c/# in 0\n"), "{t}");
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[tokio::test]
    async fn turning_a_bridge_on_writes_it_in_order() -> Result<()> {
        let (sys, root) = sys_with("bridge-on", "listener 1883\nallow_anonymous true\n");
        let mut m = sys.mqtt();
        m.bridge = Bridge { enabled: true, connection: "up".into(), address: "r.example:1883".into(), topics: vec!["# both 0".into(), "x out 1".into()], clean_session: true, ..Bridge::default() };
        sys.set_mqtt(&m).await?;
        let t = conf(&root);
        assert!(t.ends_with("connection up\naddress r.example:1883\ncleansession true\ntopic # both 0\ntopic x out 1\n"), "{t}");
        assert_eq!(sys.mqtt().bridge.topics.len(), 2);
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_broker_that_does_not_start_gets_its_old_file_back() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let (_, root) = sys_with("restart", STOCK);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap_or_default();
        std::fs::create_dir_all(root.join("etc/init.d")).unwrap_or_default();
        std::fs::write(root.join("etc/init.d/mosquitto"), "").unwrap_or_default();
        let rc = bin.join("rc-service");
        let log = root.join("calls");
        let started = root.join("run/openrc/started");
        // exit code, and whether the broker is running afterwards
        let script = |code: u8, runs: bool| {
            let mark = if runs { format!("mkdir -p '{0}' && touch '{0}/mosquitto'", started.display()) } else { format!("rm -f '{}/mosquitto'", started.display()) };
            format!("#!/bin/sh\necho \"$*\" >> '{}'\n{mark}\nexit {code}\n", log.display())
        };
        let sys = Sys::new(&root, Some(&bin));
        let mut m = sys.mqtt();
        m.port = 1999;
        for (code, runs) in [(1, false), (0, false)] {
            std::fs::write(&rc, script(code, runs)).unwrap_or_default();
            std::fs::set_permissions(&rc, std::fs::Permissions::from_mode(0o755)).unwrap_or_default();
            let _ = std::fs::remove_file(&log);
            let e = sys.set_mqtt(&m).await.err();
            assert_eq!(e.as_ref().map(Error::code), Some("mqtt_not_started"));
            assert_eq!(conf(&root), STOCK);
            assert_eq!(std::fs::read_to_string(&log).ok().as_deref(), Some("mosquitto restart\nmosquitto restart\n"));
        }
        std::fs::write(&rc, script(0, true)).unwrap_or_default();
        sys.set_mqtt(&m).await?;
        assert_eq!(sys.mqtt().port, 1999);
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }
}
