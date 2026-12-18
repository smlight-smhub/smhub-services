//! Networking through NetworkManager's `nmcli` (the plan's fallback to D-Bus in D24, chosen for
//! maturity and zero idle memory). Connection names follow the old backend: Ethernet `eth0`,
//! Wi-Fi named after the SSID, WireGuard `wg0`; existing connections are modified, never
//! duplicated. The hotspot is NetworkManager's own access-point connection `smhub-hotspot`
//! (D61).

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::time::Duration;

use serde::Serialize;
use smhub_model::{Error, Result};

use crate::{Sys, fsx, lock};

const NM_TIMEOUT: Duration = Duration::from_secs(20);
const UP_TIMEOUT: Duration = Duration::from_secs(60);
/// nmcli's exit code for "no such connection profile".
const NM_NOT_FOUND: i32 = 10;
pub const WIFI_IF: &str = "wlan0";
pub const ETH_IF: &str = "eth0";
pub const WG_NAME: &str = "wg0";
const CONN_DIR: &str = "/etc/NetworkManager/system-connections";

/// The hub's access-point connection, made and owned by the daemon (D61).
pub const HOTSPOT_NAME: &str = "smhub-hotspot";
/// While the hotspot is on it comes before every saved network when NetworkManager picks a
/// connection for the Wi-Fi at start (saved networks keep NetworkManager's default, 0).
const HOTSPOT_PRIORITY: &str = "100";
/// Whether phones on the hotspot reach past the hub (the hub's uplink, the internet).
/// NetworkManager's shared mode always forwards and masquerades (`ipv4.forwarding` is ignored
/// with `ipv4.method shared`), so when this is `false` the hotspot's own profile carries
/// [`HOTSPOT_RULE`], which refuses every packet from the hotspot that is not for the hub.
const HOTSPOT_REACHES_UPLINK: bool = false;
/// A routing rule for packets that arrive on the Wi-Fi: packets for the hub's own addresses are
/// found in the `local` table (rule 0) first, DHCP and multicast never reach the rules, so this
/// refuses only what the hub would forward. NetworkManager adds it while the hotspot is up and
/// removes it when it goes down.
const HOTSPOT_RULE: &str = "priority 100 iif wlan0 prohibit";
/// WPA2-PSK passphrases: 8 to 63 printable ASCII characters (IEEE 802.11i).
pub const HOTSPOT_PASSWORD_LEN: std::ops::RangeInclusive<usize> = 8..=63;

/// Split one line of `nmcli -t` output on unescaped colons.
pub fn split_terse(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            ':' => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct Interface {
    pub name: String,
    pub kind: &'static str,
    pub state: &'static str,
    pub connection: Option<String>,
    pub mac: Option<String>,
    pub addresses: Vec<String>,
    pub gateway: Option<String>,
    pub dns: Vec<String>,
    pub speed_mbps: Option<u32>,
    pub duplex: Option<&'static str>,
}

fn kind_of(name: &str, nm_type: &str) -> &'static str {
    match nm_type {
        "wifi" => "wifi",
        "wireguard" | "tun" => "vpn",
        "gsm" | "modem" => "lte",
        "ethernet" if name.starts_with("usb") => "usb",
        "ethernet" => "ethernet",
        _ if name.starts_with("wwan") || name.starts_with("ppp") => "lte",
        _ => "other",
    }
}

fn state_of(s: &str) -> &'static str {
    let code: u32 = s.split_whitespace().next().and_then(|c| c.parse().ok()).unwrap_or(0);
    match code {
        100 => "connected",
        40..=90 => "connecting",
        30 => "disconnected",
        20 => "unavailable",
        10 => "unmanaged",
        _ => "unavailable",
    }
}

/// Parse `nmcli -t -f GENERAL.DEVICE,... device show` (blocks separated by blank lines).
pub fn parse_devices(text: &str) -> Vec<Interface> {
    let mut out = Vec::new();
    let mut cur: Option<(Interface, String)> = None;
    for line in text.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let key = k.split('[').next().unwrap_or(k);
        match key {
            "GENERAL.DEVICE" => {
                if let Some((i, _)) = cur.take() {
                    out.push(i);
                }
                cur = Some((Interface { name: v.to_owned(), ..Default::default() }, String::new()));
            }
            _ => {
                let Some((i, t)) = cur.as_mut() else { continue };
                match key {
                    "GENERAL.TYPE" => *t = v.to_owned(),
                    "GENERAL.HWADDR" if !v.is_empty() && v != "00:00:00:00:00:00" => i.mac = Some(v.to_owned()),
                    "GENERAL.STATE" => i.state = state_of(v),
                    "GENERAL.CONNECTION" if !v.is_empty() => i.connection = Some(v.to_owned()),
                    "IP4.ADDRESS" | "IP6.ADDRESS" if !v.is_empty() => i.addresses.push(v.to_owned()),
                    "IP4.GATEWAY" if !v.is_empty() => i.gateway = Some(v.to_owned()),
                    "IP4.DNS" | "IP6.DNS" if !v.is_empty() => i.dns.push(v.to_owned()),
                    _ => {}
                }
                i.kind = kind_of(&i.name, t);
            }
        }
    }
    if let Some((i, _)) = cur {
        out.push(i);
    }
    out.retain(|i| i.name != "lo");
    out
}

#[derive(Debug, Clone, Serialize, Default, PartialEq)]
pub struct IpSettings {
    pub method: String,
    pub addresses: Vec<String>,
    pub gateway: Option<String>,
    pub dns: Vec<String>,
    pub mtu: Option<u32>,
    pub autoconnect: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct WifiNetwork {
    pub ssid: String,
    pub signal: u8,
    pub security: String,
    pub frequency_mhz: Option<u32>,
    pub saved: bool,
    pub in_use: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SavedWifi {
    pub name: String,
    pub ssid: String,
    pub autoconnect: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CurrentWifi {
    pub ssid: String,
    pub signal: Option<u8>,
    pub security: Option<String>,
    pub frequency_mhz: Option<u32>,
    pub addresses: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WifiState {
    pub available: bool,
    pub enabled: bool,
    pub state: &'static str,
    pub current: Option<CurrentWifi>,
    pub saved: Vec<SavedWifi>,
    pub networks: Vec<WifiNetwork>,
    pub hotspot: Hotspot,
}

/// The hotspot as `GET /wifi` reports it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Hotspot {
    /// Switched on: it runs now and comes back after a restart.
    pub enabled: bool,
    /// NetworkManager runs it on the Wi-Fi now.
    pub active: bool,
    pub ssid: String,
    /// Shown, not write-only: it is there to be given to phones (D61). `None` until the
    /// hotspot is first switched on or given a password.
    pub password: Option<String>,
    /// The hub's address for phones on the hotspot, while it runs.
    pub address: Option<String>,
}

/// A change of the hotspot; `None` leaves that part as it is.
#[derive(Debug, Clone, Default)]
pub struct HotspotChange {
    pub enabled: Option<bool>,
    pub ssid: Option<String>,
    pub password: Option<String>,
}

/// The hotspot's profile as NetworkManager keeps it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct HotspotProfile {
    ssid: String,
    /// `None` or empty: not known (see [`Sys::hotspot_psk`]).
    psk: Option<String>,
    autoconnect: bool,
}

/// The hotspot's password in NetworkManager's key file. NetworkManager writes the section as
/// `[wifi-security]` and reads the setting's full name as well.
fn parse_hotspot_psk(text: &str) -> Option<String> {
    let kf = parse_keyfile(text);
    ["wifi-security", "802-11-wireless-security"].iter().find_map(|s| kf.get(*s)?.get("psk")).map(|v| keyfile_unescape(v)).filter(|p| !p.is_empty())
}

/// Undo the escapes of GLib's key files: `\s` (a space at the start), `\n`, `\t`, `\r`, `\\`.
fn keyfile_unescape(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut chars = v.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') | None => out.push('\\'),
            Some(other) => out.extend(['\\', other]),
        }
    }
    out
}

/// Parse what `nmcli -t -f <properties> connection show smhub-hotspot` prints of the name, the
/// password (with `-s`) and `connection.autoconnect`. In this form nmcli prints each property as
/// `name:value` with the value as it is, not escaped (checked with nmcli 1.56 on a hub), so the
/// line is split at its first colon only: a name or a password may contain `:` and `\`.
fn parse_hotspot_profile(text: &str) -> HotspotProfile {
    let mut p = HotspotProfile::default();
    for line in text.lines() {
        let Some((k, v)) = line.split_once(':') else { continue };
        match k {
            "802-11-wireless.ssid" => p.ssid = v.to_string(),
            "802-11-wireless-security.psk" => p.psk = Some(v.to_string()),
            "connection.autoconnect" => p.autoconnect = v == "yes",
            _ => {}
        }
    }
    p
}

/// The hotspot's network name until the owner picks one: `SMHUB-` and the last four characters
/// of the device id (the EEPROM's UUID, as `System.device_id` reports it), in capitals; on a
/// board without an EEPROM the last four hex digits of the Wi-Fi MAC address; else `SMHUB`.
pub fn default_hotspot_ssid(device_id: Option<&str>, mac: Option<&str>) -> String {
    let tail = |s: &str| {
        let hex: Vec<char> = s.chars().filter(char::is_ascii_hexdigit).collect();
        (hex.len() >= 4).then(|| hex[hex.len() - 4..].iter().collect::<String>().to_ascii_uppercase())
    };
    match device_id.and_then(tail).or_else(|| mac.and_then(tail)) {
        Some(t) => format!("SMHUB-{t}"),
        None => "SMHUB".to_owned(),
    }
}

/// A hotspot's network name: 1 to 32 bytes (the 802.11 limit), no control characters, and no
/// space at either end (phones and `nmcli` do not keep those reliably).
pub fn check_hotspot_ssid(s: &str) -> Result<()> {
    if s.trim().is_empty() || s.len() > 32 {
        return Err(Error::invalid("ssid", "a network name has 1 to 32 bytes"));
    }
    if s.chars().any(char::is_control) || s.trim() != s {
        return Err(Error::invalid("ssid", "a network name has no control characters and no space at either end"));
    }
    Ok(())
}

/// A hotspot's password: a WPA2 passphrase of 8 to 63 printable ASCII characters, with no space
/// at either end.
pub fn check_hotspot_password(p: &str) -> Result<()> {
    if !HOTSPOT_PASSWORD_LEN.contains(&p.len()) || !p.bytes().all(|b| (0x20..=0x7e).contains(&b)) || p.trim() != p {
        return Err(Error::invalid("password", "a hotspot password has 8 to 63 letters, digits, spaces or keyboard symbols, with no space at either end"));
    }
    Ok(())
}

/// The hotspot's Wi-Fi channel, from its network name: one of the three 2.4 GHz channels that do
/// not overlap and that every region allows. A name always gives the same channel, and hubs side
/// by side spread over the three. Left to itself NetworkManager also picks 13, which a phone set
/// to a region without that channel (the US) does not show. The hash (FNV-1a) is written out
/// because the standard library does not promise its own to stay the same.
fn hotspot_channel(ssid: &str) -> &'static str {
    let hash = ssid.bytes().fold(0x811c_9dc5_u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193));
    match hash % 3 {
        0 => "1",
        1 => "6",
        _ => "11",
    }
}

/// The hotspot profile's settings for `nmcli connection add|modify`: an access point on the
/// 2.4 GHz band, WPA2 only (RSN with CCMP), addresses handed out by NetworkManager's shared
/// mode, no IPv6.
fn hotspot_args(ssid: &str, psk: &str, on: bool) -> Vec<String> {
    let rules = if HOTSPOT_REACHES_UPLINK { "" } else { HOTSPOT_RULE };
    [
        ("connection.autoconnect", yes(on)),
        ("connection.autoconnect-priority", HOTSPOT_PRIORITY),
        ("802-11-wireless.ssid", ssid),
        ("802-11-wireless.mode", "ap"),
        ("802-11-wireless.band", "bg"),
        ("802-11-wireless.channel", hotspot_channel(ssid)),
        ("ipv4.method", "shared"),
        ("ipv4.routing-rules", rules),
        ("ipv6.method", "disabled"),
        ("wifi-sec.key-mgmt", "wpa-psk"),
        ("wifi-sec.proto", "rsn"),
        ("wifi-sec.pairwise", "ccmp"),
        ("wifi-sec.group", "ccmp"),
        ("wifi-sec.psk", psk),
    ]
    .into_iter()
    .flat_map(|(k, v)| [k.to_owned(), v.to_owned()])
    .collect()
}

/// Whether `nmcli -t -f DEVICE,TYPE device` lists `name` as a Wi-Fi device.
fn lists_wifi_device(text: &str, name: &str) -> bool {
    text.lines().any(|l| {
        let f = split_terse(l);
        f.first().map(String::as_str) == Some(name) && f.get(1).map(String::as_str) == Some("wifi")
    })
}

/// Whether wpa_supplicant's D-Bus `Capabilities`, as `dbus-send --print-reply` prints them,
/// include access-point mode: an element that is exactly `"ap"`.
pub fn supplicant_can_ap(text: &str) -> bool {
    text.split('"').skip(1).step_by(2).any(|s| s == "ap")
}

fn ip_of(cidr: &str) -> Option<IpAddr> {
    cidr.split('/').next()?.trim().parse().ok()
}

/// Whether `ip` lies in the network of `cidr` (an interface address with its prefix).
fn in_network(ip: IpAddr, cidr: &str) -> bool {
    let Some((a, p)) = cidr.split_once('/') else { return false };
    let (Ok(net), Ok(p)) = (a.parse::<IpAddr>(), p.parse::<u32>()) else { return false };
    match (ip, net) {
        (IpAddr::V4(x), IpAddr::V4(n)) if p <= 32 => {
            let m = u32::MAX.checked_shl(32 - p).unwrap_or(0);
            u32::from(x) & m == u32::from(n) & m
        }
        (IpAddr::V6(x), IpAddr::V6(n)) if p <= 128 => {
            let m = u128::MAX.checked_shl(128 - p).unwrap_or(0);
            u128::from(x) & m == u128::from(n) & m
        }
        _ => false,
    }
}

/// The address in a `Host` header, without its port: `192.168.1.20:8080`, `[fe80::1]`.
fn host_ip(host: &str) -> Option<IpAddr> {
    let h = host.trim();
    let h = match h.strip_prefix('[') {
        Some(rest) => rest.split(']').next()?,
        None if h.matches(':').count() == 1 => h.split(':').next()?,
        None => h,
    };
    h.parse().ok()
}

/// Whether a request reached the hub through interface `name`: the address the browser asked
/// for (`Host`) is one of the interface's, or the browser's own address (nginx's `X-Real-IP`)
/// lies in one of the interface's networks and in no other connected interface's. Behind stunnel
/// every browser has the loopback address, and only `Host` tells. A host name (`smhub.local`)
/// with a browser in two of the hub's networks cannot be told apart and counts as not.
pub fn arrives_over(name: &str, host: Option<&str>, client: Option<&str>, ifaces: &[Interface]) -> bool {
    let Some(iface) = ifaces.iter().find(|i| i.name == name && i.state == "connected") else { return false };
    if host.and_then(host_ip).is_some_and(|h| iface.addresses.iter().any(|a| ip_of(a) == Some(h))) {
        return true;
    }
    let Some(c) = client.and_then(|c| c.trim().parse::<IpAddr>().ok()).filter(|c| !c.is_loopback()) else { return false };
    iface.addresses.iter().any(|a| in_network(c, a))
        && !ifaces.iter().filter(|i| i.name != name && i.state == "connected").any(|i| i.addresses.iter().any(|a| in_network(c, a)))
}

/// Validate an IPv4 or IPv6 address with an optional prefix.
pub fn valid_cidr(s: &str, need_prefix: bool) -> bool {
    let (addr, prefix) = match s.split_once('/') {
        Some((a, p)) => (a, Some(p)),
        None => (s, None),
    };
    if need_prefix && prefix.is_none() {
        return false;
    }
    let ip: std::result::Result<std::net::IpAddr, _> = addr.parse();
    let Ok(ip) = ip else { return false };
    match prefix {
        None => true,
        Some(p) => p.parse::<u8>().is_ok_and(|n| n <= if ip.is_ipv4() { 32 } else { 128 }),
    }
}

fn yes(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

/// WireGuard settings as stored in the `wg0` keyfile.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Wireguard {
    pub addresses: Vec<String>,
    #[serde(skip)]
    pub private_key: String,
    pub private_key_set: bool,
    pub public_key: String,
    pub endpoint: String,
    pub allowed_ips: Vec<String>,
    pub dns: Vec<String>,
    pub keepalive: Option<u32>,
    #[serde(skip)]
    pub preshared_key: String,
    pub preshared_key_set: bool,
    pub autoconnect: bool,
}

fn parse_keyfile(text: &str) -> BTreeMap<String, BTreeMap<String, String>> {
    let mut out: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut section = String::new();
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        if let Some(s) = l.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = s.to_owned();
            out.entry(section.clone()).or_default();
        } else if let Some((k, v)) = l.split_once('=') {
            out.entry(section.clone()).or_default().insert(k.trim().to_owned(), v.trim().to_owned());
        }
    }
    out
}

fn list(v: Option<&String>) -> Vec<String> {
    v.map(|s| s.split([';', ',']).map(str::trim).filter(|x| !x.is_empty()).map(str::to_owned).collect())
        .unwrap_or_default()
}

impl Sys {
    async fn nmcli(&self, args: &[&str], limit: Duration) -> Result<String> {
        let out = self.exec("nmcli", args, limit).await?;
        if out.ok() {
            Ok(out.stdout)
        } else {
            let msg = out.error_text();
            let msg = msg.strip_prefix("Error: ").unwrap_or(&msg).to_owned();
            Err(Error::Unavailable(msg))
        }
    }

    /// Interfaces with their addresses.
    pub async fn interfaces(&self) -> Vec<Interface> {
        let text = self
            .nmcli(
                &["-t", "-f", "GENERAL.DEVICE,GENERAL.TYPE,GENERAL.HWADDR,GENERAL.STATE,GENERAL.CONNECTION,IP4.ADDRESS,IP4.GATEWAY,IP4.DNS,IP6.ADDRESS", "device", "show"],
                NM_TIMEOUT,
            )
            .await
            .unwrap_or_default();
        let mut list = parse_devices(&text);
        for i in &mut list {
            if i.kind == "ethernet" || i.kind == "usb" {
                i.speed_mbps = fsx::read_trim(&self.p(&format!("/sys/class/net/{}/speed", i.name)))
                    .and_then(|s| s.parse::<i64>().ok())
                    .and_then(|s| u32::try_from(s).ok());
                i.duplex = self.duplex(&i.name);
            }
        }
        list
    }

    /// `full` or `half` from `/sys/class/net/<name>/duplex` (Ethernet only); anything else is `None`.
    fn duplex(&self, name: &str) -> Option<&'static str> {
        match fsx::read_trim(&self.p(&format!("/sys/class/net/{name}/duplex")))?.as_str() {
            "full" => Some("full"),
            "half" => Some("half"),
            _ => None,
        }
    }

    /// Whether the internet answers: NetworkManager's connectivity state, else a quick TCP
    /// connection to well-known resolvers.
    pub async fn internet(&self) -> Option<bool> {
        if let Ok(s) = self.nmcli(&["networking", "connectivity"], Duration::from_secs(5)).await {
            match s.trim() {
                "full" => return Some(true),
                "none" | "limited" | "portal" => return Some(false),
                _ => {}
            }
        }
        let ok = tokio::task::spawn_blocking(|| {
            ["1.1.1.1:443", "8.8.8.8:53"].iter().any(|a| {
                a.parse::<SocketAddr>().is_ok_and(|sa| TcpStream::connect_timeout(&sa, Duration::from_secs(2)).is_ok())
            })
        })
        .await
        .unwrap_or(false);
        Some(ok)
    }

    async fn connection_exists(&self, name: &str) -> bool {
        self.nmcli(&["-t", "-f", "NAME", "connection", "show"], NM_TIMEOUT)
            .await
            .map(|t| t.lines().any(|l| split_terse(l).first().map(String::as_str) == Some(name)))
            .unwrap_or(false)
    }

    /// Ethernet settings of connection `eth0`.
    pub async fn ethernet(&self) -> Result<IpSettings> {
        if !self.connection_exists(ETH_IF).await {
            return Ok(IpSettings { method: "auto".into(), autoconnect: true, ..Default::default() });
        }
        let text = self
            .nmcli(
                &["-t", "-f", "ipv4.method,ipv4.addresses,ipv4.gateway,ipv4.dns,802-3-ethernet.mtu,connection.autoconnect", "connection", "show", ETH_IF],
                NM_TIMEOUT,
            )
            .await?;
        let mut s = IpSettings::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once(':') else { continue };
            let v = v.trim();
            match k {
                "ipv4.method" => s.method = if v == "manual" { "manual".into() } else { "auto".into() },
                "ipv4.addresses" => s.addresses = v.split(',').map(str::trim).filter(|x| !x.is_empty()).map(str::to_owned).collect(),
                "ipv4.gateway" if !v.is_empty() && v != "--" => s.gateway = Some(v.to_owned()),
                "ipv4.dns" => s.dns = v.split(',').map(str::trim).filter(|x| !x.is_empty()).map(str::to_owned).collect(),
                "802-3-ethernet.mtu" => s.mtu = v.parse().ok(),
                "connection.autoconnect" => s.autoconnect = v == "yes",
                _ => {}
            }
        }
        Ok(s)
    }

    fn ip_args(s: &IpSettings) -> Result<Vec<String>> {
        let mut a: Vec<String> = Vec::new();
        if s.method == "manual" {
            if s.addresses.is_empty() {
                return Err(Error::invalid("addresses", "a manual configuration needs an address"));
            }
            for x in &s.addresses {
                if !valid_cidr(x, true) {
                    return Err(Error::invalid("addresses", format!("{x} is not an address with a prefix, e.g. 192.168.1.20/24")));
                }
            }
            if let Some(g) = &s.gateway {
                if !g.is_empty() && !valid_cidr(g, false) {
                    return Err(Error::invalid("gateway", "not an IP address"));
                }
            }
            for d in &s.dns {
                if !valid_cidr(d, false) {
                    return Err(Error::invalid("dns", format!("{d} is not an IP address")));
                }
            }
            a.extend(["ipv4.method".into(), "manual".into(), "ipv4.addresses".into(), s.addresses.join(",")]);
            a.extend(["ipv4.gateway".into(), s.gateway.clone().unwrap_or_default()]);
            a.extend(["ipv4.dns".into(), s.dns.join(",")]);
        } else {
            a.extend(["ipv4.method".into(), "auto".into(), "ipv4.addresses".into(), String::new(), "ipv4.gateway".into(), String::new(), "ipv4.dns".into(), String::new()]);
        }
        Ok(a)
    }

    /// Apply Ethernet settings to connection `eth0` and bring it up.
    pub async fn set_ethernet(&self, s: &IpSettings) -> Result<IpSettings> {
        let mut args: Vec<String> = Self::ip_args(s)?;
        if let Some(m) = s.mtu {
            if !(576..=9000).contains(&m) {
                return Err(Error::invalid("mtu", "use a value from 576 to 9000"));
            }
            args.extend(["802-3-ethernet.mtu".into(), m.to_string()]);
        }
        args.extend(["connection.autoconnect".into(), yes(s.autoconnect).into()]);
        let mut cmd: Vec<String> = if self.connection_exists(ETH_IF).await {
            vec!["connection".into(), "modify".into(), ETH_IF.into()]
        } else {
            vec!["connection".into(), "add".into(), "type".into(), "ethernet".into(), "ifname".into(), ETH_IF.into(), "con-name".into(), ETH_IF.into()]
        };
        cmd.extend(args);
        let refs: Vec<&str> = cmd.iter().map(String::as_str).collect();
        self.nmcli(&refs, NM_TIMEOUT).await?;
        self.nmcli(&["connection", "up", ETH_IF], UP_TIMEOUT).await?;
        self.ethernet().await
    }

    /// Wi-Fi state, saved networks, the last scan and the hotspot. While the hotspot runs, the
    /// Wi-Fi is not connected to a network and no scan is listed.
    pub async fn wifi(&self) -> WifiState {
        let ifaces = self.interfaces().await;
        let on_air = ifaces.iter().any(|i| i.name == WIFI_IF && i.connection.as_deref() == Some(HOTSPOT_NAME));
        let wlan = ifaces.iter().find(|i| i.name == WIFI_IF);
        let enabled = self.nmcli(&["radio", "wifi"], NM_TIMEOUT).await.is_ok_and(|s| s.trim() == "enabled");
        let (saved, has_hotspot) = self.wifi_profiles().await;
        let hotspot = self.hotspot_state(&ifaces, has_hotspot).await;
        let mut networks: Vec<WifiNetwork> = Vec::new();
        if enabled && wlan.is_some() && !on_air {
            let text = self
                .nmcli(&["-t", "-f", "IN-USE,SSID,SIGNAL,SECURITY,FREQ", "device", "wifi", "list", "ifname", WIFI_IF, "--rescan", "no"], NM_TIMEOUT)
                .await
                .unwrap_or_default();
            for line in text.lines() {
                let f = split_terse(line);
                if f.len() < 5 || f[1].is_empty() {
                    continue;
                }
                let signal = f[2].parse::<u8>().unwrap_or(0);
                let freq = f[4].split_whitespace().next().and_then(|v| v.parse().ok());
                let security = if f[3].trim().is_empty() { "none".to_owned() } else { f[3].replace(' ', "/") };
                let in_use = f[0].trim() == "*";
                match networks.iter_mut().find(|n| n.ssid == f[1]) {
                    Some(n) => {
                        if signal > n.signal || in_use {
                            n.signal = n.signal.max(signal);
                            if in_use {
                                n.in_use = true;
                                n.frequency_mhz = freq;
                            }
                        }
                    }
                    None => networks.push(WifiNetwork {
                        ssid: f[1].clone(),
                        signal,
                        security,
                        frequency_mhz: freq,
                        saved: saved.iter().any(|s| s.ssid == f[1]),
                        in_use,
                    }),
                }
            }
            networks.sort_by(|a, b| b.in_use.cmp(&a.in_use).then(b.signal.cmp(&a.signal)));
        }
        let current = wlan.filter(|w| w.state == "connected" && !on_air).map(|w| {
            let ssid = networks
                .iter()
                .find(|n| n.in_use)
                .map(|n| n.ssid.clone())
                .or_else(|| saved.iter().find(|s| Some(&s.name) == w.connection.as_ref()).map(|s| s.ssid.clone()))
                .or_else(|| w.connection.clone())
                .unwrap_or_default();
            let net = networks.iter().find(|n| n.ssid == ssid);
            CurrentWifi {
                ssid,
                signal: net.map(|n| n.signal),
                security: net.map(|n| n.security.clone()),
                frequency_mhz: net.and_then(|n| n.frequency_mhz),
                addresses: w.addresses.clone(),
            }
        });
        WifiState {
            available: wlan.is_some(),
            enabled,
            state: wlan.map_or("unavailable", |w| match w.state {
                _ if on_air => "disconnected",
                "connected" => "connected",
                "connecting" => "connecting",
                "disconnected" => "disconnected",
                _ => "unavailable",
            }),
            current,
            saved,
            networks,
            hotspot,
        }
    }

    /// Saved Wi-Fi networks; the hotspot is not one of them.
    async fn saved_wifi(&self) -> Vec<SavedWifi> {
        self.wifi_profiles().await.0
    }

    /// Saved Wi-Fi networks, and whether the hotspot's profile exists.
    async fn wifi_profiles(&self) -> (Vec<SavedWifi>, bool) {
        let text = self.nmcli(&["-t", "-f", "NAME,TYPE,AUTOCONNECT", "connection", "show"], NM_TIMEOUT).await.unwrap_or_default();
        let mut out = Vec::new();
        let mut hotspot = false;
        for line in text.lines() {
            let f = split_terse(line);
            if f.len() >= 3 && f[1] == "802-11-wireless" && f[0] == HOTSPOT_NAME {
                hotspot = true;
            } else if f.len() >= 3 && f[1] == "802-11-wireless" {
                let ssid = self
                    .nmcli(&["-g", "802-11-wireless.ssid", "connection", "show", &f[0]], NM_TIMEOUT)
                    .await
                    .map(|s| s.trim().replace("\\:", ":"))
                    .unwrap_or_else(|_| f[0].clone());
                out.push(SavedWifi { name: f[0].clone(), ssid, autoconnect: f[2] == "yes" });
            }
        }
        (out, hotspot)
    }

    pub async fn set_wifi_radio(&self, on: bool) -> Result<()> {
        self.nmcli(&["radio", "wifi", if on { "on" } else { "off" }], NM_TIMEOUT).await.map(|_| ())
    }

    /// Ask the Wi-Fi interface to scan again.
    pub async fn wifi_rescan(&self) -> Result<()> {
        self.nmcli(&["device", "wifi", "rescan", "ifname", WIFI_IF], NM_TIMEOUT).await.map(|_| ())
    }

    /// Create or update the connection named after the SSID, then connect to it.
    pub async fn wifi_connect(&self, ssid: &str, password: Option<&str>, security: &str, hidden: bool, ip: &IpSettings) -> Result<()> {
        if ssid.is_empty() || ssid.len() > 32 {
            return Err(Error::invalid("ssid", "a network name has 1 to 32 characters"));
        }
        if ssid == HOTSPOT_NAME {
            // the connection would be named after the network and take over the hotspot's
            return Err(Error::invalid("ssid", "this name belongs to the hub's own hotspot"));
        }
        let pw = password.unwrap_or("");
        let open = security == "none" || security == "None";
        if !open && !pw.is_empty() && !(8..=63).contains(&pw.len()) {
            return Err(Error::invalid("password", "a Wi-Fi password has 8 to 63 characters"));
        }
        let mut args: Vec<String> = Vec::new();
        args.extend(["802-11-wireless.ssid".into(), ssid.into(), "802-11-wireless.hidden".into(), yes(hidden).into()]);
        if open {
            args.extend(["remove".into(), "wifi-sec".into()]);
        } else if !pw.is_empty() {
            let key_mgmt = match security {
                "WPA3" => "sae",
                _ => "wpa-psk",
            };
            args.extend(["wifi-sec.key-mgmt".into(), key_mgmt.into(), "wifi-sec.psk".into(), pw.into()]);
        }
        args.extend(Self::ip_args(ip)?);
        args.extend(["connection.autoconnect".into(), "yes".into()]);
        let exists = self.connection_exists(ssid).await;
        let mut cmd: Vec<String> = if exists {
            vec!["connection".into(), "modify".into(), ssid.into()]
        } else {
            vec!["connection".into(), "add".into(), "type".into(), "wifi".into(), "ifname".into(), WIFI_IF.into(), "con-name".into(), ssid.into()]
        };
        if !exists {
            if let Some(i) = args.iter().position(|a| a == "remove") {
                args.drain(i..i + 2);
            }
        }
        cmd.extend(args);
        let refs: Vec<&str> = cmd.iter().map(String::as_str).collect();
        self.nmcli(&refs, NM_TIMEOUT).await?;
        // one radio: joining a network switches the hotspot off, so a restart joins it too
        let hotspot_on = self.hotspot_profile().await.ok().flatten().is_some_and(|p| p.autoconnect);
        if hotspot_on {
            self.nmcli(&["connection", "modify", HOTSPOT_NAME, "connection.autoconnect", "no"], NM_TIMEOUT).await?;
        }
        let up = self.nmcli(&["connection", "up", ssid], UP_TIMEOUT).await.map(|_| ()).map_err(wifi_failure);
        if up.is_err() && !exists {
            // a profile made for this attempt would keep retrying in the background (it
            // connects automatically); the old backend left it behind
            let _ = self.nmcli(&["connection", "delete", ssid], NM_TIMEOUT).await;
        }
        if up.is_err() && hotspot_on {
            // a hub reached through its hotspot keeps it rather than being left without Wi-Fi
            let _ = self.nmcli(&["connection", "modify", HOTSPOT_NAME, "connection.autoconnect", "yes"], NM_TIMEOUT).await;
            let _ = self.nmcli(&["connection", "up", HOTSPOT_NAME], UP_TIMEOUT).await;
        }
        up
    }

    /// The hotspot's profile; `None` when there is none, which nmcli says with an exit code of
    /// its own. Anything else that goes wrong (no answer from NetworkManager, out of time) is an
    /// error: taken for "none", the next change would add a second profile with a new password.
    async fn hotspot_profile(&self) -> Result<Option<HotspotProfile>> {
        let out = self.exec("nmcli", &["-t", "-f", "802-11-wireless.ssid,connection.autoconnect", "connection", "show", HOTSPOT_NAME], NM_TIMEOUT).await?;
        match out.code {
            0 => Ok(Some(HotspotProfile { psk: self.hotspot_psk().await, ..parse_hotspot_profile(&out.stdout) })),
            NM_NOT_FOUND => Ok(None),
            _ => Err(Error::Unavailable(out.error_text())),
        }
    }

    /// The hotspot's password, from NetworkManager's key file; `None` when it is not known.
    ///
    /// Not with `nmcli -s`: NetworkManager 1.56 answers that and then reports the profile as
    /// changed (`nmcli monitor`: "smhub-hotspot: connection profile changed"). The daemon
    /// follows those reports while a network page is open and reads the Wi-Fi again, so asking
    /// this way made it read without end. Only when the file does not tell is NetworkManager
    /// asked, once: the answer is kept until the hotspot is changed or gone.
    ///
    /// An answer without a password is not "none": NetworkManager 1.56 gave one, without an
    /// error, to 4 of 100 such reads of a profile that has a password (measured on a hub).
    async fn hotspot_psk(&self) -> Option<String> {
        let file = self.p(&format!("{CONN_DIR}/{HOTSPOT_NAME}.nmconnection"));
        let known = std::fs::read_to_string(file).ok().and_then(|t| parse_hotspot_psk(&t)).or_else(|| lock(&self.hotspot_psk).clone());
        if known.is_some() {
            return known;
        }
        let text = self.nmcli(&["-s", "-t", "-f", "802-11-wireless-security.psk", "connection", "show", HOTSPOT_NAME], NM_TIMEOUT).await.ok()?;
        let psk = parse_hotspot_profile(&text).psk.filter(|p| !p.is_empty())?;
        *lock(&self.hotspot_psk) = Some(psk.clone());
        Some(psk)
    }

    /// The default network name of this hub's hotspot.
    fn hotspot_default_ssid(&self) -> String {
        let mac = fsx::read_trim(&self.p(&format!("/sys/class/net/{WIFI_IF}/address")));
        default_hotspot_ssid(self.eeprom().map(|e| e.uuid.as_str()), mac.as_deref())
    }

    /// The hotspot's state; its profile is read only when `has_profile` (from the connection
    /// list), which saves a call on hubs that never used it.
    async fn hotspot_state(&self, ifaces: &[Interface], has_profile: bool) -> Hotspot {
        let profile = if has_profile {
            self.hotspot_profile().await.ok().flatten()
        } else {
            *lock(&self.hotspot_psk) = None;
            None
        };
        let wlan = ifaces.iter().find(|i| i.name == WIFI_IF && i.connection.as_deref() == Some(HOTSPOT_NAME));
        let active = wlan.is_some_and(|w| w.state == "connected");
        Hotspot {
            enabled: profile.as_ref().is_some_and(|p| p.autoconnect),
            active,
            ssid: profile.as_ref().map(|p| p.ssid.clone()).filter(|s| !s.is_empty()).unwrap_or_else(|| self.hotspot_default_ssid()),
            password: profile.and_then(|p| p.psk),
            address: wlan
                .filter(|_| active)
                .and_then(|w| w.addresses.iter().filter_map(|a| ip_of(a)).find(IpAddr::is_ipv4))
                .map(|a| a.to_string()),
        }
    }

    /// Switch the hotspot on or off, or change its name or password (D61). The profile is made
    /// at the first change, with a new random password unless one is given. On: the profile
    /// connects automatically, before saved networks, and is brought up now, which ends a Wi-Fi
    /// connection to a network. Off: it no longer connects automatically and is brought down;
    /// NetworkManager then joins a saved network. A new name or password while it runs brings it
    /// up again, so joined phones must join again. When it does not come up after being switched
    /// on, it stays off; one that was on stays on. When the profile cannot be read nothing is
    /// changed, nor when only its password cannot, unless the change brings one.
    pub async fn set_hotspot(&self, change: &HotspotChange) -> Result<()> {
        if let Some(s) = &change.ssid {
            check_hotspot_ssid(s)?;
        }
        if let Some(p) = &change.password {
            check_hotspot_password(p)?;
        }
        *lock(&self.hotspot_psk) = None;
        let profile = self
            .hotspot_profile()
            .await
            .map_err(|e| Error::Unavailable(format!("the hotspot's settings cannot be read, so nothing was changed; try again ({})", e.message())))?;
        let was_on = profile.as_ref().is_some_and(|p| p.autoconnect);
        let on = change.enabled.unwrap_or(was_on);
        if profile.is_none() && !on && change.ssid.is_none() && change.password.is_none() {
            return Ok(());
        }
        let old = profile.clone().unwrap_or_default();
        let ssid = change.ssid.clone().or_else(|| Some(old.ssid.clone()).filter(|s| !s.is_empty())).unwrap_or_else(|| self.hotspot_default_ssid());
        let psk = match (&change.password, &old.psk) {
            (Some(p), _) => p.clone(),
            (None, Some(p)) => p.clone(),
            // a password that cannot be read is not "no password": a new one here would lock out
            // every phone that knows the old one
            (None, None) if profile.is_some() => {
                return Err(Error::Unavailable("the hotspot's password cannot be read, so nothing was changed; try again, or set a password".into()));
            }
            (None, None) => smhub_auth::new_wifi_password()?,
        };
        let changed = profile.is_none() || ssid != old.ssid || old.psk.as_ref() != Some(&psk);
        let active = self.interfaces().await.iter().any(|i| i.name == WIFI_IF && i.connection.as_deref() == Some(HOTSPOT_NAME) && i.state != "disconnected");
        let mut cmd: Vec<String> = if profile.is_some() {
            vec!["connection".into(), "modify".into(), HOTSPOT_NAME.into()]
        } else {
            vec!["connection".into(), "add".into(), "type".into(), "wifi".into(), "ifname".into(), WIFI_IF.into(), "con-name".into(), HOTSPOT_NAME.into()]
        };
        cmd.extend(hotspot_args(&ssid, &psk, on));
        let refs: Vec<&str> = cmd.iter().map(String::as_str).collect();
        *lock(&self.hotspot_psk) = None;
        self.nmcli(&refs, NM_TIMEOUT).await?;
        if on && (!active || changed) {
            if let Err(e) = self.nmcli(&["connection", "up", HOTSPOT_NAME], UP_TIMEOUT).await {
                if !was_on {
                    let _ = self.nmcli(&["connection", "modify", HOTSPOT_NAME, "connection.autoconnect", "no"], NM_TIMEOUT).await;
                }
                let _ = self.nmcli(&["device", "set", WIFI_IF, "autoconnect", "yes"], NM_TIMEOUT).await;
                return Err(Error::Specific { code: "hotspot_failed", field: None, message: e.message().to_owned() });
            }
        } else if !on && active {
            self.nmcli(&["connection", "down", HOTSPOT_NAME], NM_TIMEOUT).await?;
            // a Disconnect earlier would keep the Wi-Fi from joining a saved network again
            let _ = self.nmcli(&["device", "set", WIFI_IF, "autoconnect", "yes"], NM_TIMEOUT).await;
        }
        Ok(())
    }

    /// Whether this hub can run a hotspot: the Wi-Fi device exists, its driver can be an access
    /// point, wpa_supplicant was built with access-point mode, and dnsmasq is there for
    /// NetworkManager's shared mode to hand out addresses. Any command missing or failing
    /// answers `false`.
    pub async fn hotspot_supported(&self) -> bool {
        if !self.has_program("dnsmasq") {
            return false;
        }
        if !self.nmcli(&["-t", "-f", "DEVICE,TYPE", "device"], NM_TIMEOUT).await.is_ok_and(|t| lists_wifi_device(&t, WIFI_IF)) {
            return false;
        }
        if !self.nmcli(&["-g", "WIFI-PROPERTIES.AP", "device", "show", WIFI_IF], NM_TIMEOUT).await.is_ok_and(|t| t.trim() == "yes") {
            return false;
        }
        let caps = self
            .exec(
                "dbus-send",
                &["--system", "--print-reply", "--dest=fi.w1.wpa_supplicant1", "/fi/w1/wpa_supplicant1", "org.freedesktop.DBus.Properties.Get", "string:fi.w1.wpa_supplicant1", "string:Capabilities"],
                Duration::from_secs(5),
            )
            .await;
        caps.is_ok_and(|o| o.ok() && supplicant_can_ap(&o.stdout))
    }

    pub async fn wifi_disconnect(&self) -> Result<()> {
        self.nmcli(&["device", "disconnect", WIFI_IF], NM_TIMEOUT).await.map(|_| ())
    }

    /// Delete a saved Wi-Fi connection.
    pub async fn wifi_forget(&self, name: &str) -> Result<()> {
        let saved = self.saved_wifi().await;
        if !saved.iter().any(|s| s.name == name) {
            return Err(Error::not_found("saved network"));
        }
        self.nmcli(&["connection", "delete", name], NM_TIMEOUT).await.map(|_| ())
    }

    fn wg_file(&self) -> std::path::PathBuf {
        self.p(&format!("{CONN_DIR}/{WG_NAME}.nmconnection"))
    }

    /// WireGuard settings from the `wg0` keyfile.
    pub fn wireguard(&self) -> Option<Wireguard> {
        let text = fsx::read_opt(&self.wg_file()).ok().flatten()?;
        let kf = parse_keyfile(&text);
        let empty = BTreeMap::new();
        let conn = kf.get("connection").unwrap_or(&empty);
        let wg = kf.get("wireguard").unwrap_or(&empty);
        let ipv4 = kf.get("ipv4").unwrap_or(&empty);
        let peer_section = kf.keys().find(|k| k.starts_with("wireguard-peer."));
        let peer = peer_section.and_then(|k| kf.get(k)).unwrap_or(&empty);
        let mut addresses = Vec::new();
        for (k, v) in ipv4 {
            if k.starts_with("address") {
                addresses.push(v.split(',').next().unwrap_or(v).to_owned());
            }
        }
        let private_key = wg.get("private-key").cloned().unwrap_or_default();
        let preshared_key = peer.get("preshared-key").cloned().unwrap_or_default();
        Some(Wireguard {
            addresses,
            private_key_set: !private_key.is_empty(),
            private_key,
            public_key: peer_section.and_then(|k| k.strip_prefix("wireguard-peer.")).unwrap_or("").to_owned(),
            endpoint: peer.get("endpoint").cloned().unwrap_or_default(),
            allowed_ips: list(peer.get("allowed-ips")),
            dns: list(ipv4.get("dns")),
            keepalive: peer.get("persistent-keepalive").and_then(|v| v.parse().ok()),
            preshared_key_set: !preshared_key.is_empty(),
            preshared_key,
            autoconnect: conn.get("autoconnect").is_none_or(|v| v != "false"),
        })
    }

    /// Write the `wg0` keyfile and load it into NetworkManager.
    pub async fn set_wireguard(&self, w: &Wireguard) -> Result<()> {
        let key_ok = |k: &str| k.len() == 44 && k.ends_with('=') && k.chars().all(|c| c.is_ascii_alphanumeric() || "+/=".contains(c));
        if !key_ok(&w.private_key) {
            return Err(Error::invalid("private_key", "a WireGuard key is 44 characters of base64"));
        }
        if !key_ok(&w.public_key) {
            return Err(Error::invalid("public_key", "a WireGuard key is 44 characters of base64"));
        }
        if !w.preshared_key.is_empty() && !key_ok(&w.preshared_key) {
            return Err(Error::invalid("preshared_key", "a WireGuard key is 44 characters of base64"));
        }
        if w.addresses.is_empty() || w.addresses.iter().any(|a| !valid_cidr(a, true)) {
            return Err(Error::invalid("addresses", "use an address with a prefix, e.g. 10.0.0.2/32"));
        }
        let ep = w.endpoint.rsplit_once(':');
        if ep.is_none_or(|(h, p)| h.is_empty() || p.parse::<u16>().is_err()) {
            return Err(Error::invalid("endpoint", "use host:port, e.g. vpn.example.com:51820"));
        }
        let allowed = if w.allowed_ips.is_empty() { vec!["0.0.0.0/0".to_owned()] } else { w.allowed_ips.clone() };
        if allowed.iter().any(|a| !valid_cidr(a, true)) {
            return Err(Error::invalid("allowed_ips", "use networks with a prefix, e.g. 10.0.0.0/24"));
        }
        if w.dns.iter().any(|d| !valid_cidr(d, false)) {
            return Err(Error::invalid("dns", "not an IP address"));
        }
        let uuid = fsx::read_opt(&self.wg_file())
            .ok()
            .flatten()
            .and_then(|t| parse_keyfile(&t).get("connection").and_then(|c| c.get("uuid").cloned()))
            .map_or_else(smhub_auth::new_uuid, Ok)?;
        let mut t = String::new();
        t.push_str(&format!("[connection]\nid={WG_NAME}\nuuid={uuid}\ntype=wireguard\nautoconnect={}\ninterface-name={WG_NAME}\n\n", w.autoconnect));
        t.push_str(&format!("[wireguard]\nprivate-key={}\n\n", w.private_key));
        t.push_str(&format!("[wireguard-peer.{}]\nendpoint={}\nallowed-ips={};\n", w.public_key, w.endpoint, allowed.join(";")));
        if let Some(k) = w.keepalive.filter(|k| *k > 0) {
            t.push_str(&format!("persistent-keepalive={k}\n"));
        }
        if !w.preshared_key.is_empty() {
            t.push_str(&format!("preshared-key={}\npreshared-key-flags=0\n", w.preshared_key));
        }
        t.push_str("\n[ipv4]\n");
        for (i, a) in w.addresses.iter().enumerate() {
            t.push_str(&format!("address{}={a}\n", i + 1));
        }
        if !w.dns.is_empty() {
            t.push_str(&format!("dns={};\n", w.dns.join(";")));
        }
        t.push_str("method=manual\n\n[ipv6]\naddr-gen-mode=default\nmethod=disabled\n");
        let file = self.wg_file();
        // NetworkManager ignores keyfiles others can read; the private key must never be readable
        fsx::write_atomic_private(&file, t.as_bytes(), 0o600)?;
        let path = file.to_string_lossy().into_owned();
        self.nmcli(&["connection", "load", &path], NM_TIMEOUT).await.map(|_| ())
    }

    pub async fn wireguard_active(&self) -> (bool, &'static str) {
        let ifaces = self.interfaces().await;
        match ifaces.iter().find(|i| i.name == WG_NAME) {
            Some(i) if i.state == "connected" => (true, "connected"),
            Some(i) if i.state == "connecting" => (false, "connecting"),
            _ => (false, "disconnected"),
        }
    }

    pub async fn wireguard_up(&self, up: bool) -> Result<()> {
        if up {
            self.nmcli(&["connection", "up", WG_NAME], UP_TIMEOUT).await.map(|_| ())
        } else {
            self.nmcli(&["connection", "down", WG_NAME], NM_TIMEOUT).await.map(|_| ())
        }
    }

    pub async fn wireguard_delete(&self) -> Result<()> {
        if self.connection_exists(WG_NAME).await {
            self.nmcli(&["connection", "delete", WG_NAME], NM_TIMEOUT).await?;
        }
        let _ = std::fs::remove_file(self.wg_file());
        Ok(())
    }
}

/// The two usual reasons a Wi-Fi join fails, as codes the UI translates; anything else as is.
fn wifi_failure(e: Error) -> Error {
    let m = e.message().to_ascii_lowercase();
    if m.contains("could not be found") || m.contains("no network with ssid") {
        Error::Specific { code: "wifi_not_found", field: Some("ssid"), message: e.message().to_owned() }
    } else if m.contains("secrets were required") || m.contains("(7)") || m.contains("4-way handshake") || m.contains("password") {
        Error::Specific { code: "wifi_wrong_password", field: Some("password"), message: e.message().to_owned() }
    } else {
        e
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn wifi_failures() {
        use super::*;
        let nf = wifi_failure(Error::Unavailable("Connection activation failed: The Wi-Fi network could not be found".into()));
        assert_eq!((nf.code(), nf.field()), ("wifi_not_found", Some("ssid")));
        let pw = wifi_failure(Error::Unavailable("Connection activation failed: (7) Secrets were required, but not provided".into()));
        assert_eq!((pw.code(), pw.field()), ("wifi_wrong_password", Some("password")));
        assert_eq!(wifi_failure(Error::Unavailable("other".into())).code(), "unavailable");
    }

    use super::*;

    #[test]
    fn terse() {
        assert_eq!(split_terse(r" :My\:Net:47:WPA2 WPA3:5320 MHz"), vec![" ", "My:Net", "47", "WPA2 WPA3", "5320 MHz"]);
    }

    #[test]
    fn devices() {
        let d = parse_devices("GENERAL.DEVICE:eth0\nGENERAL.TYPE:ethernet\nGENERAL.STATE:100 (connected)\nGENERAL.CONNECTION:eth0\nIP4.ADDRESS[1]:192.168.1.112/24\nIP4.GATEWAY:192.168.1.1\n\nGENERAL.DEVICE:lo\nGENERAL.TYPE:loopback\n\nGENERAL.DEVICE:wlan0\nGENERAL.TYPE:wifi\nGENERAL.STATE:30 (disconnected)\n");
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].state, "connected");
        assert_eq!(d[0].kind, "ethernet");
        assert_eq!(d[1].kind, "wifi");
        assert_eq!(d[0].addresses, vec!["192.168.1.112/24".to_owned()]);
    }

    #[test]
    fn duplex_from_sysfs() {
        let root = std::env::temp_dir().join(format!("smhub-duplex-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (name, text) in [("eth0", "full\n"), ("usb0", "unknown\n"), ("eth1", "half\n")] {
            std::fs::create_dir_all(root.join(format!("sys/class/net/{name}"))).unwrap_or_default();
            std::fs::write(root.join(format!("sys/class/net/{name}/duplex")), text).unwrap_or_default();
        }
        let sys = Sys::new(&root, None);
        assert_eq!(sys.duplex("eth0"), Some("full"));
        assert_eq!(sys.duplex("eth1"), Some("half"));
        assert_eq!(sys.duplex("usb0"), None);
        assert_eq!(sys.duplex("wlan0"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cidr() {
        assert!(valid_cidr("10.0.0.2/32", true));
        assert!(!valid_cidr("10.0.0.2", true));
        assert!(valid_cidr("fe80::1/64", true));
        assert!(!valid_cidr("10.0.0.300/24", true));
    }

    #[test]
    fn keyfile() {
        let k = parse_keyfile("[connection]\nid=wg0\n[wireguard-peer.ABC=]\nendpoint=h:1\nallowed-ips=0.0.0.0/0;\n");
        assert_eq!(k.get("wireguard-peer.ABC=").and_then(|p| p.get("endpoint")).map(String::as_str), Some("h:1"));
    }

    /// What `dbus-send` printed on a hub with OS 1.0.2 (wpa_supplicant 2.11 without AP mode),
    /// whitespace squeezed.
    const CAPS_NO_AP: &str = r#"method return time=1797558600.997809 sender=:1.4 -> destination=:1.79 serial=220 reply_serial=2 variant array [ string "pmf" string "ft" string "sha384" string "owe" string "suiteb192" string "wep_disabled" ]"#;

    #[test]
    fn supplicant_capabilities() {
        assert!(!supplicant_can_ap(CAPS_NO_AP));
        let multi = "method return time=1 sender=:1.4 -> destination=:1.9 serial=7 reply_serial=2\n   variant       array [\n         string \"ap\"\n         string \"mesh\"\n         string \"p2p\"\n         string \"pmf\"\n      ]\n";
        assert!(supplicant_can_ap(multi));
        assert!(supplicant_can_ap(&CAPS_NO_AP.replace(r#"string "ft""#, r#"string "ft" string "ap""#)));
        // only the element itself counts
        assert!(!supplicant_can_ap(r#"variant array [ string "ap-scan" string "wap" ]"#));
        assert!(!supplicant_can_ap(""));
    }

    #[test]
    fn wifi_device_listed() {
        assert!(lists_wifi_device("eth0:ethernet\nwlan0:wifi\np2p-dev-wlan0:wifi-p2p\nlo:loopback\n", "wlan0"));
        assert!(!lists_wifi_device("eth0:ethernet\np2p-dev-wlan0:wifi-p2p\nlo:loopback\n", "wlan0"));
        assert!(!lists_wifi_device("wlan0:ethernet\n", "wlan0"));
    }

    #[test]
    fn hotspot_profile_from_nmcli() {
        // as nmcli 1.56 prints it on a hub: values not escaped, ':' and '\' as they are
        let p = parse_hotspot_profile("802-11-wireless.ssid:Hub:Lab\n802-11-wireless-security.psk:test:pass\\word 9\nconnection.autoconnect:yes\n");
        assert_eq!(p, HotspotProfile { ssid: "Hub:Lab".into(), psk: Some("test:pass\\word 9".into()), autoconnect: true });
        assert!(!parse_hotspot_profile("connection.autoconnect:no\n").autoconnect);
        assert_eq!(parse_hotspot_profile("802-11-wireless.ssid:Hub\n").psk, None);
        assert_eq!(parse_hotspot_profile("802-11-wireless-security.psk:\n").psk.as_deref(), Some(""));
    }

    #[test]
    fn hotspot_password_from_the_key_file() {
        // as NetworkManager 1.56 writes it
        let file = |psk: &str| format!("[connection]\nid=smhub-hotspot\ntype=wifi\n\n[wifi]\nband=bg\nmode=ap\nssid=SMHUB-12CD\n\n[wifi-security]\nkey-mgmt=wpa-psk\n{psk}\n[ipv4]\nmethod=shared\n");
        for (line, want) in [
            ("psk=k7mq-3xtd-p9wa\n", Some("k7mq-3xtd-p9wa")),
            (r"psk=te\\st; x#y=z", Some(r"te\st; x#y=z")),
            (r"psk=a\\nb:c", Some(r"a\nb:c")),
            ("psk=[x] 12345678\n", Some("[x] 12345678")),
            (r"psk=\sone\ttwo\nthree\rfour\q", Some(" one\ttwo\nthree\rfour\\q")),
            ("psk=\n", None),
            ("psk-flags=1\n", None),
            ("", None),
        ] {
            assert_eq!(parse_hotspot_psk(&file(&format!("{line}\n"))).as_deref(), want, "{line}");
        }
        assert_eq!(parse_hotspot_psk("[802-11-wireless-security]\npsk=12345678\n").as_deref(), Some("12345678"));
        // a key of that name in another section is not the password
        assert_eq!(parse_hotspot_psk("[wifi]\npsk=12345678\n"), None);
    }

    #[test]
    fn hotspot_default_name() {
        assert_eq!(default_hotspot_ssid(Some("0123456789abcdef0123456789ab12cd"), Some("02:00:00:00:00:01")), "SMHUB-12CD");
        assert_eq!(default_hotspot_ssid(None, Some("02:00:00:00:a0:01")), "SMHUB-A001");
        assert_eq!(default_hotspot_ssid(Some(""), None), "SMHUB");
    }

    #[test]
    fn hotspot_names_and_passwords() {
        assert!(check_hotspot_ssid("SMHUB-12CD").is_ok());
        assert!(check_hotspot_ssid("Küche Hub").is_ok());
        assert!(check_hotspot_ssid(&"x".repeat(32)).is_ok());
        for bad in ["", " ", &"x".repeat(33), &"ü".repeat(17), " Hub", "Hub ", "a\tb"] {
            assert_eq!(check_hotspot_ssid(bad).err().and_then(|e| e.field().map(str::to_owned)).as_deref(), Some("ssid"), "{bad:?}");
        }
        assert!(check_hotspot_password("k7mq-3xtd-p9wa").is_ok());
        assert!(check_hotspot_password("12345678").is_ok());
        assert!(check_hotspot_password(&"x".repeat(63)).is_ok());
        assert!(check_hotspot_password("with space~!").is_ok());
        for bad in ["1234567", &"x".repeat(64), "pässwort1", "tab\there1", " leading1", "trailing1 "] {
            assert_eq!(check_hotspot_password(bad).err().and_then(|e| e.field().map(str::to_owned)).as_deref(), Some("password"), "{bad:?}");
        }
    }

    #[test]
    fn hotspot_channel_from_the_name() {
        // fixed values: a hub's channel must not move with an update
        assert_eq!(["SMHUB", "SMHUB-0000", "SMHUB-12CD", "SMHUB-A001", "Küche Hub"].map(hotspot_channel), ["11", "6", "11", "6", "1"]);
        let names = (0..=u16::MAX).map(|n| format!("SMHUB-{n:04X}")).chain((0..5000).map(|n| format!("Hub {n}")));
        let mut count = std::collections::BTreeMap::new();
        for name in names {
            *count.entry(hotspot_channel(&name)).or_insert(0_u32) += 1;
        }
        // only these three, each with about a third of the names
        assert_eq!(count.keys().copied().collect::<Vec<_>>(), ["1", "11", "6"]);
        assert!(count.values().all(|n| (21_000..26_000).contains(n)), "{count:?}");
    }

    #[test]
    fn hotspot_profile_settings() {
        assert!(HOTSPOT_RULE.contains(&format!(" iif {WIFI_IF} ")));
        let a = hotspot_args("SMHUB-12CD", "k7mq-3xtd-p9wa", true);
        let get = |k: &str| a.iter().position(|x| x == k).and_then(|i| a.get(i + 1)).map(String::as_str);
        assert_eq!(get("802-11-wireless.mode"), Some("ap"));
        assert_eq!(get("802-11-wireless.band"), Some("bg"));
        assert_eq!(get("802-11-wireless.channel"), Some(hotspot_channel("SMHUB-12CD")));
        assert_eq!(get("ipv4.method"), Some("shared"));
        assert_eq!(get("ipv6.method"), Some("disabled"));
        assert_eq!(get("wifi-sec.key-mgmt"), Some("wpa-psk"));
        assert_eq!((get("wifi-sec.proto"), get("wifi-sec.pairwise"), get("wifi-sec.group")), (Some("rsn"), Some("ccmp"), Some("ccmp")));
        assert_eq!(get("ipv4.routing-rules"), Some(if HOTSPOT_REACHES_UPLINK { "" } else { HOTSPOT_RULE }));
        assert_eq!((get("connection.autoconnect"), get("connection.autoconnect-priority")), (Some("yes"), Some("100")));
        assert_eq!(get("802-11-wireless.ssid"), Some("SMHUB-12CD"));
        assert_eq!(get("wifi-sec.psk"), Some("k7mq-3xtd-p9wa"));
        assert_eq!(hotspot_args("a", "b", false).get(1).map(String::as_str), Some("no"));
    }

    fn iface(name: &str, state: &'static str, addresses: &[&str]) -> Interface {
        Interface { name: name.into(), state, addresses: addresses.iter().map(|a| (*a).to_owned()).collect(), ..Default::default() }
    }

    #[test]
    fn request_over_an_interface() {
        let both = [iface("eth0", "connected", &["192.168.1.20/24"]), iface("wlan0", "connected", &["192.168.2.30/24", "fe80::1/64"])];
        let over = |host: Option<&str>, client: Option<&str>, ifaces: &[Interface]| arrives_over("wlan0", host, client, ifaces);
        // the browser asked for the Wi-Fi's address, with or without a port, also behind stunnel
        assert!(over(Some("192.168.2.30"), Some("192.168.2.77"), &both));
        assert!(over(Some("192.168.2.30:8080"), Some("127.0.0.1"), &both));
        assert!(over(Some("[fe80::1]:443"), None, &both));
        // the cable's address
        assert!(!over(Some("192.168.1.20"), Some("192.168.1.77"), &both));
        // a name: the browser's own address decides when only the Wi-Fi's network has it
        assert!(over(Some("smhub.local"), Some("192.168.2.77"), &both));
        assert!(!over(Some("smhub.local"), Some("192.168.1.77"), &both));
        assert!(!over(Some("smhub.local"), Some("127.0.0.1"), &both));
        assert!(!over(None, None, &both));
        // both on the same network: cannot be told, counts as not
        let same = [iface("eth0", "connected", &["192.168.1.20/24"]), iface("wlan0", "connected", &["192.168.1.30/24"])];
        assert!(!over(Some("smhub.local"), Some("192.168.1.77"), &same));
        assert!(over(Some("192.168.1.30"), Some("192.168.1.77"), &same));
        // a cable that is unplugged does not count as another way
        let unplugged = [iface("eth0", "unavailable", &["192.168.1.20/24"]), iface("wlan0", "connected", &["192.168.1.30/24"])];
        assert!(over(Some("smhub.local"), Some("192.168.1.77"), &unplugged));
        // a Wi-Fi that is not connected carries nothing
        let down = [iface("wlan0", "disconnected", &[])];
        assert!(!over(Some("192.168.1.30"), Some("192.168.1.77"), &down));
    }

    #[test]
    fn networks() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap_or(IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED));
        assert!(in_network(ip("10.42.0.7"), "10.42.0.1/24"));
        assert!(!in_network(ip("10.42.1.7"), "10.42.0.1/24"));
        assert!(in_network(ip("8.8.8.8"), "10.42.0.1/0"));
        assert!(in_network(ip("10.42.0.1"), "10.42.0.1/32"));
        assert!(in_network(ip("fe80::abcd"), "fe80::1/64"));
        assert!(!in_network(ip("fe80::abcd"), "10.42.0.1/24"));
        assert!(!in_network(ip("10.42.0.7"), "10.42.0.1"));
        assert_eq!(host_ip("10.42.0.1"), Some(ip("10.42.0.1")));
        assert_eq!(host_ip("smhub.local:80"), None);
    }

    /// A fake root with stand-ins for `nmcli`, `dbus-send` and `dnsmasq`. The `nmcli` stand-in
    /// writes every call to `calls`, answers the hotspot's profile from `profile`, the devices
    /// from `devices`, the connections from `connections`, and fails to bring the hotspot up
    /// while `up-fails` exists.
    #[cfg(unix)]
    fn fake_nm(name: &str) -> (Sys, std::path::PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("smhub-hotspot-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap_or_default();
        let d = root.display();
        let nmcli = format!(
            r#"#!/bin/sh
echo "$*" >> '{d}/calls'
case "$*" in
  *"connection show smhub-hotspot") [ -f '{d}/show-fails' ] && {{ echo "Error: Could not create NMClient object" >&2; exit "$(cat '{d}/show-fails')"; }}; [ -f '{d}/profile' ] && {{ [ "$1" != -s ] && grep -v psk '{d}/profile' && exit 0; [ -f '{d}/no-secrets' ] && exit 4; cat '{d}/profile'; exit 0; }}; echo "Error: smhub-hotspot - no such connection profile." >&2; exit 10 ;;
  "-t -f GENERAL.DEVICE"*) cat '{d}/devices' 2>/dev/null; exit 0 ;;
  "-t -f NAME,TYPE,AUTOCONNECT connection show") cat '{d}/connections' 2>/dev/null; exit 0 ;;
  "-g 802-11-wireless.ssid connection show "*) echo "${{*##* }}"; exit 0 ;;
  "-t -f DEVICE,TYPE device") printf 'eth0:ethernet\nwlan0:wifi\np2p-dev-wlan0:wifi-p2p\nlo:loopback\n'; exit 0 ;;
  "-g WIFI-PROPERTIES.AP device show wlan0") echo yes; exit 0 ;;
  "radio wifi") echo enabled; exit 0 ;;
  "connection up smhub-hotspot") [ -f '{d}/up-fails' ] && {{ echo "Error: Connection activation failed: access point mode is not supported by the supplicant" >&2; exit 4; }}; exit 0 ;;
esac
exit 0
"#
        );
        let scripts = [("nmcli", nmcli), ("dbus-send", format!("#!/bin/sh\ncat '{d}/caps'\n")), ("dnsmasq", "#!/bin/sh\n".to_owned())];
        for (n, text) in scripts {
            std::fs::write(bin.join(n), text).unwrap_or_default();
            std::fs::set_permissions(bin.join(n), std::fs::Permissions::from_mode(0o755)).unwrap_or_default();
        }
        (Sys::new(&root, Some(&bin)), root)
    }

    #[cfg(unix)]
    fn calls(root: &std::path::Path) -> Vec<String> {
        let t = std::fs::read_to_string(root.join("calls")).unwrap_or_default();
        let _ = std::fs::remove_file(root.join("calls"));
        t.lines().map(str::to_owned).collect()
    }

    /// NetworkManager's key file of the hotspot, with this password.
    #[cfg(unix)]
    fn key_file(root: &std::path::Path, psk: &str) {
        let dir = root.join(CONN_DIR.trim_start_matches('/'));
        std::fs::create_dir_all(&dir).unwrap_or_default();
        std::fs::write(dir.join("smhub-hotspot.nmconnection"), format!("[wifi-security]\npsk={psk}\n")).unwrap_or_default();
    }

    #[cfg(unix)]
    const ON_AIR: &str = "GENERAL.DEVICE:wlan0\nGENERAL.TYPE:wifi\nGENERAL.STATE:100 (connected)\nGENERAL.CONNECTION:smhub-hotspot\nIP4.ADDRESS[1]:10.42.0.1/24\n";
    #[cfg(unix)]
    const PROFILE_ON: &str = "802-11-wireless.ssid:SMHUB-12CD\n802-11-wireless-security.psk:k7mq-3xtd-p9wa\nconnection.autoconnect:yes\n";

    #[cfg(unix)]
    #[tokio::test]
    async fn hotspot_probe() {
        let (sys, root) = fake_nm("probe");
        std::fs::write(root.join("caps"), CAPS_NO_AP).unwrap_or_default();
        assert!(sys.has_program("dnsmasq"));
        assert!(!sys.has_program("no-such-program-here"));
        assert!(!sys.hotspot_supported().await);
        std::fs::write(root.join("caps"), CAPS_NO_AP.replace(r#"string "ft""#, r#"string "ap" string "ft""#)).unwrap_or_default();
        assert!(sys.hotspot_supported().await);
        // a supplicant that does not answer
        let _ = std::fs::remove_file(root.join("caps"));
        assert!(!sys.hotspot_supported().await);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn hotspot_switched_on_the_first_time() -> Result<()> {
        let (sys, root) = fake_nm("first");
        sys.set_hotspot(&HotspotChange { enabled: Some(true), ..Default::default() }).await?;
        let c = calls(&root);
        let add = c.iter().find(|l| l.starts_with("connection add ")).cloned().unwrap_or_default();
        assert!(add.starts_with("connection add type wifi ifname wlan0 con-name smhub-hotspot connection.autoconnect yes connection.autoconnect-priority 100 802-11-wireless.ssid SMHUB 802-11-wireless.mode ap 802-11-wireless.band bg 802-11-wireless.channel 11 ipv4.method shared"), "{add}");
        let psk = add.rsplit(' ').next().unwrap_or_default();
        assert!(psk.len() == 14 && psk.matches('-').count() == 2, "{psk}");
        assert_eq!(c.last().map(String::as_str), Some("connection up smhub-hotspot"));
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    /// Reading secrets makes NetworkManager report a change, which makes the daemon read again.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_hotspots_password_is_not_asked_for_again_and_again() -> Result<()> {
        let secrets = |c: &[String]| c.iter().filter(|l| l.split(' ').any(|a| a == "-s")).count();
        let (sys, root) = fake_nm("secrets");
        std::fs::write(root.join("profile"), PROFILE_ON).unwrap_or_default();
        std::fs::write(root.join("devices"), ON_AIR).unwrap_or_default();
        std::fs::write(root.join("connections"), "smhub-hotspot:802-11-wireless:yes\n").unwrap_or_default();
        // no key file: asked once, then known
        for _ in 0..4 {
            assert_eq!(sys.wifi().await.hotspot.password.as_deref(), Some("k7mq-3xtd-p9wa"));
        }
        assert_eq!(secrets(&calls(&root)), 1);
        // changed by the daemon: the kept answer is dropped
        sys.set_hotspot(&HotspotChange { password: Some("new password".into()), ..Default::default() }).await?;
        std::fs::write(root.join("profile"), PROFILE_ON.replace("k7mq-3xtd-p9wa", "new password")).unwrap_or_default();
        let _ = calls(&root);
        for _ in 0..3 {
            assert_eq!(sys.wifi().await.hotspot.password.as_deref(), Some("new password"));
        }
        assert_eq!(secrets(&calls(&root)), 1);
        // the profile is gone, and a later one has another password
        std::fs::write(root.join("connections"), "").unwrap_or_default();
        assert_eq!(sys.wifi().await.hotspot.password, None);
        std::fs::write(root.join("connections"), "smhub-hotspot:802-11-wireless:yes\n").unwrap_or_default();
        std::fs::write(root.join("profile"), PROFILE_ON).unwrap_or_default();
        assert_eq!(sys.wifi().await.hotspot.password.as_deref(), Some("k7mq-3xtd-p9wa"));
        // with the key file NetworkManager is never asked, whether the hotspot is on or off (its
        // profile stays), and a change made elsewhere is seen
        key_file(&root, "from the file");
        let _ = calls(&root);
        for (on, p) in [(true, "from the file"), (true, "changed by hand"), (false, "changed by hand")] {
            key_file(&root, p);
            if !on {
                std::fs::write(root.join("profile"), PROFILE_ON.replace("autoconnect:yes", "autoconnect:no")).unwrap_or_default();
                std::fs::write(root.join("devices"), "GENERAL.DEVICE:wlan0\nGENERAL.TYPE:wifi\nGENERAL.STATE:30 (disconnected)\n").unwrap_or_default();
            }
            let h = sys.wifi().await.hotspot;
            assert_eq!((h.enabled, h.active, h.password.as_deref()), (on, on, Some(p)));
        }
        // nor for a change: the password stays the one in the file
        for change in [HotspotChange { enabled: Some(true), ..Default::default() }, HotspotChange { ssid: Some("Kitchen".into()), ..Default::default() }] {
            sys.set_hotspot(&change).await?;
        }
        let c = calls(&root);
        assert_eq!(secrets(&c), 0);
        assert_eq!(c.iter().filter(|l| l.starts_with("connection modify ") && l.ends_with("wifi-sec.psk changed by hand")).count(), 2, "{c:?}");
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    /// A password that cannot be read must not be taken for a missing one: the hub would make a
    /// new one and lock out the phones that know the old one.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_password_that_cannot_be_read_is_not_replaced() -> Result<()> {
        let (sys, root) = fake_nm("unreadable");
        std::fs::write(root.join("profile"), PROFILE_ON).unwrap_or_default();
        std::fs::write(root.join("connections"), "smhub-hotspot:802-11-wireless:yes\n").unwrap_or_default();
        std::fs::write(root.join("no-secrets"), "").unwrap_or_default();
        let writes = |c: &[String]| c.iter().filter(|l| l.starts_with("connection modify") || l.starts_with("connection add") || l.starts_with("connection up")).count();
        // no key file and no answer: not known, and no change without a password of its own
        let h = sys.wifi().await.hotspot;
        assert_eq!((h.enabled, h.password), (true, None));
        for change in [HotspotChange { enabled: Some(false), ..Default::default() }, HotspotChange { ssid: Some("Kitchen".into()), ..Default::default() }] {
            let e = sys.set_hotspot(&change).await.err();
            assert_eq!(e.as_ref().map(Error::code), Some("unavailable"));
        }
        assert_eq!(writes(&calls(&root)), 0);
        // a change that brings one goes through
        sys.set_hotspot(&HotspotChange { password: Some("a new one".into()), ..Default::default() }).await?;
        assert!(calls(&root).iter().any(|l| l.starts_with("connection modify ") && l.ends_with("wifi-sec.psk a new one")));
        // NetworkManager answers again: nothing was kept from the time it did not
        std::fs::remove_file(root.join("no-secrets")).unwrap_or_default();
        sys.set_hotspot(&HotspotChange { ssid: Some("Kitchen".into()), ..Default::default() }).await?;
        assert!(calls(&root).iter().any(|l| l.contains(" 802-11-wireless.ssid Kitchen ") && l.ends_with("wifi-sec.psk k7mq-3xtd-p9wa")));
        // it answers without the password and without an error, as it does now and then: no more
        // known than before, and not kept
        std::fs::write(root.join("profile"), PROFILE_ON.replace("k7mq-3xtd-p9wa", "")).unwrap_or_default();
        assert_eq!(sys.wifi().await.hotspot.password, None);
        let _ = calls(&root);
        assert_eq!(sys.set_hotspot(&HotspotChange { enabled: Some(false), ..Default::default() }).await.err().as_ref().map(Error::code), Some("unavailable"));
        assert_eq!(writes(&calls(&root)), 0);
        std::fs::write(root.join("profile"), PROFILE_ON).unwrap_or_default();
        assert_eq!(sys.wifi().await.hotspot.password.as_deref(), Some("k7mq-3xtd-p9wa"));
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    /// Only nmcli's own "no such connection profile" means that there is none. After any other
    /// failure a change must not add a second hotspot beside the one that is there.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_profile_that_cannot_be_read_is_not_a_missing_one() -> Result<()> {
        let (sys, root) = fake_nm("show-fails");
        let writes = |c: &[String]| c.iter().filter(|l| !l.contains(" show")).cloned().collect::<Vec<_>>();
        std::fs::write(root.join("profile"), PROFILE_ON).unwrap_or_default();
        key_file(&root, "k7mq-3xtd-p9wa");
        // 1: no connection to NetworkManager, 3: nmcli's own time limit, 8: it does not run
        for code in ["1", "3", "8"] {
            std::fs::write(root.join("show-fails"), code).unwrap_or_default();
            for change in [
                HotspotChange { enabled: Some(true), ..Default::default() },
                HotspotChange { enabled: Some(false), ..Default::default() },
                HotspotChange { ssid: Some("Kitchen".into()), password: Some("a new one".into()), ..Default::default() },
            ] {
                let e = sys.set_hotspot(&change).await.err();
                assert_eq!(e.as_ref().map(Error::code), Some("unavailable"));
                assert!(e.is_some_and(|e| e.message().contains("nothing was changed") && e.message().contains("NMClient")));
            }
        }
        assert_eq!(writes(&calls(&root)), Vec::<String>::new());
        // it answers again: the profile that is there is changed, its password kept
        std::fs::remove_file(root.join("show-fails")).unwrap_or_default();
        sys.set_hotspot(&HotspotChange { ssid: Some("Kitchen".into()), ..Default::default() }).await?;
        let c = writes(&calls(&root));
        assert!(c.iter().any(|l| l.starts_with("connection modify smhub-hotspot ") && l.ends_with("wifi-sec.psk k7mq-3xtd-p9wa")), "{c:?}");
        assert!(!c.iter().any(|l| l.starts_with("connection add ")), "{c:?}");
        // and when there really is none, one is made
        std::fs::remove_file(root.join("profile")).unwrap_or_default();
        sys.set_hotspot(&HotspotChange { enabled: Some(true), ..Default::default() }).await?;
        assert!(writes(&calls(&root)).iter().any(|l| l.starts_with("connection add ")));
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn hotspot_that_does_not_come_up_stays_off() {
        let (sys, root) = fake_nm("fails");
        std::fs::write(root.join("profile"), PROFILE_ON.replace("autoconnect:yes", "autoconnect:no")).unwrap_or_default();
        std::fs::write(root.join("up-fails"), "").unwrap_or_default();
        let e = sys.set_hotspot(&HotspotChange { enabled: Some(true), ..Default::default() }).await.err();
        assert_eq!(e.as_ref().map(Error::code), Some("hotspot_failed"));
        assert!(e.is_some_and(|e| e.message().contains("not supported by the supplicant")));
        let c = calls(&root);
        assert!(c.iter().any(|l| l.starts_with("connection modify smhub-hotspot connection.autoconnect yes ") && l.ends_with("wifi-sec.psk k7mq-3xtd-p9wa")));
        let n = c.len();
        assert_eq!(&c[n - 3..], ["connection up smhub-hotspot", "connection modify smhub-hotspot connection.autoconnect no", "device set wlan0 autoconnect yes"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn hotspot_switched_off_and_changed() -> Result<()> {
        let (sys, root) = fake_nm("off");
        std::fs::write(root.join("profile"), PROFILE_ON).unwrap_or_default();
        std::fs::write(root.join("devices"), ON_AIR).unwrap_or_default();
        // a new password while it runs: saved, and brought up again
        sys.set_hotspot(&HotspotChange { password: Some("new password".into()), ..Default::default() }).await?;
        let c = calls(&root);
        assert!(c.iter().any(|l| l.starts_with("connection modify smhub-hotspot connection.autoconnect yes ") && l.ends_with("wifi-sec.psk new password")));
        assert_eq!(c.last().map(String::as_str), Some("connection up smhub-hotspot"));
        // the name stays, so does its channel; a profile from before gets it too
        assert!(c.iter().any(|l| l.contains(" 802-11-wireless.ssid SMHUB-12CD ") && l.contains(" 802-11-wireless.channel 11 ")));
        // a new name brings its own channel
        sys.set_hotspot(&HotspotChange { ssid: Some("Hub 1".into()), ..Default::default() }).await?;
        let c = calls(&root);
        assert!(c.iter().any(|l| l.contains(" 802-11-wireless.ssid Hub 1 ") && l.contains(" 802-11-wireless.channel 6 ")), "{c:?}");
        assert_eq!(c.last().map(String::as_str), Some("connection up smhub-hotspot"));
        // on again with nothing changed: nothing to bring up
        sys.set_hotspot(&HotspotChange { enabled: Some(true), ..Default::default() }).await?;
        assert!(!calls(&root).iter().any(|l| l.starts_with("connection up")));
        // off
        sys.set_hotspot(&HotspotChange { enabled: Some(false), ..Default::default() }).await?;
        let c = calls(&root);
        let n = c.len();
        assert!(c[n - 3].starts_with("connection modify smhub-hotspot connection.autoconnect no "));
        assert_eq!(&c[n - 2..], ["connection down smhub-hotspot", "device set wlan0 autoconnect yes"]);
        // off without a profile: nothing is made
        let _ = std::fs::remove_file(root.join("profile"));
        let _ = std::fs::remove_file(root.join("devices"));
        sys.set_hotspot(&HotspotChange { enabled: Some(false), ..Default::default() }).await?;
        assert_eq!(calls(&root), ["-t -f 802-11-wireless.ssid,connection.autoconnect connection show smhub-hotspot"]);
        // a bad password changes nothing
        assert!(sys.set_hotspot(&HotspotChange { password: Some("short".into()), ..Default::default() }).await.is_err());
        assert!(calls(&root).is_empty());
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn wifi_while_the_hotspot_runs() {
        let (sys, root) = fake_nm("state");
        std::fs::write(root.join("profile"), PROFILE_ON).unwrap_or_default();
        std::fs::write(root.join("devices"), ON_AIR).unwrap_or_default();
        std::fs::write(root.join("connections"), "smhub-hotspot:802-11-wireless:yes\nHome:802-11-wireless:yes\neth0:802-3-ethernet:yes\n").unwrap_or_default();
        let w = sys.wifi().await;
        assert_eq!(w.hotspot, Hotspot { enabled: true, active: true, ssid: "SMHUB-12CD".into(), password: Some("k7mq-3xtd-p9wa".into()), address: Some("10.42.0.1".into()) });
        assert!(w.current.is_none());
        assert_eq!(w.state, "disconnected");
        assert_eq!(w.saved.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Home"]);
        // never switched on: the default name, no password yet
        let _ = std::fs::remove_file(root.join("profile"));
        std::fs::write(root.join("devices"), "GENERAL.DEVICE:wlan0\nGENERAL.TYPE:wifi\nGENERAL.STATE:30 (disconnected)\n").unwrap_or_default();
        let w = sys.wifi().await;
        assert_eq!(w.hotspot, Hotspot { enabled: false, active: false, ssid: "SMHUB".into(), password: None, address: None });
        // joining a network switches the hotspot off first
        std::fs::write(root.join("profile"), PROFILE_ON).unwrap_or_default();
        let _ = calls(&root);
        assert!(sys.wifi_connect("Home", Some("password1"), "auto", false, &IpSettings { method: "auto".into(), ..Default::default() }).await.is_ok());
        let c = calls(&root);
        let off = c.iter().position(|l| l == "connection modify smhub-hotspot connection.autoconnect no");
        let up = c.iter().position(|l| l == "connection up Home");
        assert!(off.is_some() && off < up, "{c:?}");
        assert!(sys.wifi_connect(HOTSPOT_NAME, Some("password1"), "auto", false, &IpSettings::default()).await.is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
