//! HTTP handlers of API v2 (contract `api/openapi.yaml`).

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use smhub_model::Error;
use smhub_model::hardware::{RadioMode, RadioSlot};
use smhub_model::time::now_unix;
use smhub_store::{bool_str, parse_bool};

use crate::apps;
use crate::error::ApiResult;
use crate::resources;
use crate::state::{AppState, OpHandle, Operation, lock};

fn op_response(op: Option<Operation>) -> Response {
    (StatusCode::ACCEPTED, Json(json!(op))).into_response()
}

// ---------------------------------------------------------------- system

pub async fn health() -> Json<Value> {
    Json(json!({ "status": "ok" }))
}

pub async fn system(State(hub): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(resources::system(&hub).await?))
}

/// The first-run setup was finished or skipped: it is not offered again, on any browser.
pub async fn setup_done(State(hub): State<AppState>) -> ApiResult<StatusCode> {
    hub.store.run(|db| db.set_meta("setup", "done")).await?;
    hub.setup_needed.store(false, std::sync::atomic::Ordering::Relaxed);
    hub.publish_later(&["system"]);
    Ok(StatusCode::NO_CONTENT)
}

pub async fn restart_seen(State(hub): State<AppState>) -> ApiResult<StatusCode> {
    crate::boots::seen(&hub).await?;
    hub.publish_later(&["system"]);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct PowerQuery {
    #[serde(default)]
    force: bool,
}

/// Refuses a restart or power-off while an operation that it would leave unfinished runs,
/// unless the request says `force`. The hub's own button does not ask.
fn power_allowed(hub: &AppState, q: &PowerQuery) -> ApiResult<()> {
    match hub.power_blocker() {
        Some(kind) if !q.force => Err(Error::Busy(format!("{kind} is still running and would be left unfinished")).into()),
        _ => Ok(()),
    }
}

pub async fn reboot(State(hub): State<AppState>, Query(q): Query<PowerQuery>) -> ApiResult<StatusCode> {
    power_allowed(&hub, &q)?;
    crate::boots::planned(&hub).await;
    crate::hw::event(&hub, "power");
    let sys = hub.sys.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(800)).await;
        if let Err(e) = sys.reboot().await {
            tracing::error!("reboot: {e}");
        }
    });
    Ok(StatusCode::ACCEPTED)
}

pub async fn shutdown(State(hub): State<AppState>, Query(q): Query<PowerQuery>) -> ApiResult<StatusCode> {
    power_allowed(&hub, &q)?;
    crate::boots::planned(&hub).await;
    crate::hw::event(&hub, "power");
    let sys = hub.sys.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(800)).await;
        if let Err(e) = sys.poweroff().await {
            tracing::error!("poweroff: {e}");
        }
    });
    Ok(StatusCode::ACCEPTED)
}

pub async fn metrics(State(hub): State<AppState>) -> Json<Value> {
    Json(serde_json::to_value(hub.sys.metrics()).unwrap_or(Value::Null))
}

/// The "Live details" setting in the daemon's own file: "on"; off when absent.
const LIVE_DETAILS: &str = "live_details";

/// At start: whether the metrics also read the traffic and the programs.
pub async fn load_live_details(hub: &AppState) -> smhub_model::Result<()> {
    let on = hub.store.run(|db| Ok(db.meta(LIVE_DETAILS)?.as_deref() == Some("on"))).await?;
    hub.sys.set_live_details(on);
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricsPatch {
    live_details: bool,
}

pub async fn metrics_patch(State(hub): State<AppState>, Json(b): Json<MetricsPatch>) -> ApiResult<Json<Value>> {
    let on = b.live_details;
    hub.store.run(move |db| db.set_meta(LIVE_DETAILS, if on { "on" } else { "off" })).await?;
    hub.sys.set_live_details(on);
    hub.publish_later(&["metrics"]);
    Ok(metrics(State(hub)).await)
}

pub async fn services(State(hub): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(resources::services(&hub).await?))
}

pub async fn service_action(State(hub): State<AppState>, Path((name, action)): Path<(String, String)>) -> ApiResult<Json<Value>> {
    if name == "smhub-services" {
        return Err(Error::Forbidden("the hub's own service is controlled by the hub".into()).into());
    }
    // Tailscale is an app the user may stop on purpose (from its app page); the system
    // services in the list have no such page.
    if action == "stop" && name != "tailscale" && smhub_sys::services::ACCESS_SERVICES.contains(&name.as_str()) {
        return Err(Error::Forbidden(format!("stopping {name} would cut off access to the hub; restart it instead")).into());
    }
    hub.sys.service_action(&name, &action).await?;
    hub.publish_later(&["services", "apps"]);
    let all = resources::services(&hub).await?;
    let one = all["services"].as_array().and_then(|a| a.iter().find(|s| s["name"] == name.as_str()).cloned());
    Ok(Json(one.unwrap_or_else(|| json!({ "name": name, "state": "unknown", "autostart": false, "kind": "system" }))))
}

pub async fn operations(State(hub): State<AppState>) -> Json<Value> {
    Json(json!({ "operations": hub.operations() }))
}

pub async fn operation(State(hub): State<AppState>, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    Ok(Json(json!(hub.operation(&id).ok_or_else(|| Error::not_found("operation"))?)))
}

// ---------------------------------------------------------------- apps

pub async fn apps_list(State(hub): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(apps::list(&hub).await?))
}

pub async fn app_detail(State(hub): State<AppState>, Path(name): Path<String>) -> ApiResult<Json<Value>> {
    Ok(Json(apps::detail(&hub, &name).await?))
}

#[derive(Deserialize)]
pub struct AppFlags {
    autostart: Option<bool>,
    watchdog: Option<bool>,
    sidebar: Option<bool>,
}

pub async fn app_patch(State(hub): State<AppState>, Path(name): Path<String>, Json(b): Json<AppFlags>) -> ApiResult<Json<Value>> {
    apps::set_flags(&hub, &name, b.autostart, b.watchdog, b.sidebar).await?;
    hub.publish_later(&["apps", "services"]);
    Ok(Json(apps::detail(&hub, &name).await?))
}

pub async fn app_settings(State(hub): State<AppState>, Path(name): Path<String>, Json(b): Json<Map<String, Value>>) -> ApiResult<Json<Value>> {
    Ok(Json(apps::save_settings(&hub, &name, b).await?))
}

fn run_opkg(hub: &AppState, kind: &'static str, target: Option<String>, args: Vec<String>) -> ApiResult<Response> {
    let op = hub.start_op(kind, target.clone())?;
    let h2 = Arc::clone(hub);
    tokio::spawn(async move {
        op.progress(None, Some(match kind {
            "apps_refresh" => "updating_lists",
            "app_remove" => "removing",
            _ => "installing",
        }));
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let expected = match kind {
            "app_install" | "app_upgrade" => apps::offered(&h2, target.as_deref()),
            "apps_upgrade" => apps::offered(&h2, None),
            _ => Vec::new(),
        };
        let mut r = h2.sys.opkg(&refs, Duration::from_secs(1800)).await;
        let community = match (&r, kind) {
            (Ok(()), "apps_refresh") => crate::community::check(&h2).await,
            (Ok(()), "apps_upgrade") => crate::community::upgrade_all(&h2).await,
            _ => Ok(()),
        };
        if let Err(e) = &r {
            let tail = h2.sys.opkg_log_tail(4);
            r = Err(Error::internal(format!("{}\n{tail}", e.message())));
        } else {
            r = community.and_then(|()| apps::check_changed(&h2.sys.installed_packages(), &expected));
        }
        apps::after_change(&h2, target.as_deref()).await;
        op.finish(&r);
    });
    let id = op_id_snapshot(hub, kind);
    Ok(op_response(id))
}

fn op_id_snapshot(hub: &AppState, kind: &str) -> Option<Operation> {
    hub.operations().into_iter().rev().find(|o| o.kind == kind && o.state == "running")
}

/// Install or update an app of the community list.
fn run_community(hub: &AppState, kind: &'static str, app: smhub_sys::community::CommunityApp) -> ApiResult<Response> {
    let name = app.name.clone();
    let op = hub.start_op(kind, Some(name.clone()))?;
    let h2 = Arc::clone(hub);
    tokio::spawn(async move {
        op.progress(None, Some("installing"));
        let r = crate::community::install(&h2, app).await;
        apps::after_change(&h2, Some(&name)).await;
        op.finish(&r);
    });
    Ok(op_response(op_id_snapshot(hub, kind)))
}

#[derive(serde::Deserialize)]
pub struct Language {
    #[serde(default)]
    lang: String,
}

pub async fn community_apps(State(hub): State<AppState>, Query(q): Query<Language>) -> ApiResult<Json<Value>> {
    Ok(Json(crate::community::list(&hub, &q.lang).await?))
}

/// The icon of an app that is not installed. Its name changes with its content.
pub async fn community_icon(State(hub): State<AppState>, Path(file): Path<String>) -> ApiResult<Response> {
    let icon = format!("icons/{file}");
    let ct = smhub_sys::community::icon_type(&icon).ok_or_else(|| Error::not_found("icon"))?;
    let data = hub.sys.community_icon(&icon).await?;
    Ok(([(header::CONTENT_TYPE, ct), (header::CACHE_CONTROL, "max-age=31536000, immutable"), (header::X_CONTENT_TYPE_OPTIONS, "nosniff"), ICON_POLICY], data).into_response())
}

/// An icon may come from anybody: opened by itself it runs nothing and loads nothing.
const ICON_POLICY: (axum::http::HeaderName, &str) = (header::CONTENT_SECURITY_POLICY, "default-src 'none'; style-src 'unsafe-inline'");

pub async fn apps_refresh(State(hub): State<AppState>) -> ApiResult<Response> {
    run_opkg(&hub, "apps_refresh", None, vec!["update".into()])
}

pub async fn apps_upgrade(State(hub): State<AppState>) -> ApiResult<Response> {
    run_opkg(&hub, "apps_upgrade", None, vec!["upgrade".into()])
}

pub async fn app_action(State(hub): State<AppState>, Path((name, action)): Path<(String, String)>) -> ApiResult<Response> {
    smhub_sys::packages::check_package(&name)?;
    let system = apps::SYSTEM_PACKAGES.contains(&name.as_str());
    if matches!(action.as_str(), "install" | "upgrade") && hub.sys.package(&name).is_none_or(|p| p.feed == smhub_sys::community::FEED) {
        let app = crate::community::find(&hub, &name).await?;
        return run_community(&hub, if action == "install" { "app_install" } else { "app_upgrade" }, app);
    }
    if matches!(action.as_str(), "install" | "upgrade") {
        if let Some(v) = apps::needs_os(&hub, &name) {
            return Err(Error::Conflict(format!("{name} needs hub version {v} or newer")).into());
        }
    }
    match action.as_str() {
        "install" => {
            if hub.sys.package(&name).is_none() {
                return Err(Error::not_found(format!("app {name}")).into());
            }
            run_opkg(&hub, "app_install", Some(name.clone()), vec!["install".into(), name])
        }
        "upgrade" => run_opkg(&hub, "app_upgrade", Some(name.clone()), vec!["upgrade".into(), name]),
        "remove" => {
            if system {
                return Err(Error::Forbidden("this package is part of the hub".into()).into());
            }
            run_opkg(&hub, "app_remove", Some(name.clone()), vec!["remove".into(), name])
        }
        "start" | "stop" | "restart" => {
            if name == "smhub-services" {
                return Err(Error::Forbidden("the hub's own service is controlled by the hub".into()).into());
            }
            apps::service(&hub, &name, &action).await?;
            hub.publish_later(&["apps", "services"]);
            Ok(Json(apps::detail(&hub, &name).await?).into_response())
        }
        "reset" => {
            apps::reset(&hub, &name).await?;
            hub.publish_later(&["apps", "services"]);
            Ok(Json(apps::detail(&hub, &name).await?).into_response())
        }
        _ => Err(Error::not_found("action").into()),
    }
}

pub async fn app_changelog(State(hub): State<AppState>, Path(name): Path<String>) -> ApiResult<Response> {
    let text = hub.sys.package_changelog(&name).ok_or_else(|| Error::not_found("changelog"))?;
    Ok(([(header::CONTENT_TYPE, "text/markdown; charset=utf-8")], text).into_response())
}

pub async fn app_icon(State(hub): State<AppState>, Path(name): Path<String>) -> ApiResult<Response> {
    let path = hub.sys.package_icon(&name, "icon").ok_or_else(|| Error::not_found("icon"))?;
    let data = tokio::fs::read(&path).await.map_err(Error::from)?;
    let ct = match path.extension().and_then(|e| e.to_str()) {
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        _ => "application/octet-stream",
    };
    Ok((
        [(header::CONTENT_TYPE, ct), (header::CACHE_CONTROL, "max-age=3600"), (header::X_CONTENT_TYPE_OPTIONS, "nosniff"), (header::CONTENT_SECURITY_POLICY, "default-src 'none'; style-src 'unsafe-inline'")],
        data,
    )
        .into_response())
}

pub async fn app_tailscale(State(hub): State<AppState>, Path(name): Path<String>) -> ApiResult<Json<Value>> {
    if name != "tailscale" || !hub.sys.installed_packages().contains_key("tailscale") {
        return Err(Error::not_found("Tailscale is not installed").into());
    }
    Ok(Json(serde_json::to_value(hub.sys.tailscale().await).unwrap_or(Value::Null)))
}

#[derive(Deserialize, Default)]
pub struct TsBody {
    auth_key: Option<String>,
}

pub async fn app_tailscale_action(State(hub): State<AppState>, Path((name, action)): Path<(String, String)>, body: Option<Json<TsBody>>) -> ApiResult<Json<Value>> {
    if name != "tailscale" || !hub.sys.installed_packages().contains_key("tailscale") {
        return Err(Error::not_found("Tailscale is not installed").into());
    }
    match action.as_str() {
        "login" => {
            let key = body.and_then(|b| b.0.auth_key).unwrap_or_default();
            if !hub.sys.services().await.get("tailscale").is_some_and(|s| *s == smhub_sys::services::State::Started) {
                let _ = hub.sys.service_action("tailscale", "start").await;
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            hub.sys.tailscale_login(&key).await?;
        }
        "logout" => hub.sys.tailscale_logout().await?,
        _ => return Err(Error::not_found("action").into()),
    }
    Ok(Json(serde_json::to_value(hub.sys.tailscale().await).unwrap_or(Value::Null)))
}

pub async fn app_thread(State(hub): State<AppState>, Path(name): Path<String>) -> ApiResult<Json<Value>> {
    if name != "openthread" || !hub.sys.installed_packages().contains_key("openthread") {
        return Err(Error::not_found("OpenThread is not installed").into());
    }
    let out = hub.sys.exec("curl", &["-s", "-m", "2", "-H", "Accept: application/json", "http://localhost:8081/node"], Duration::from_secs(4)).await?;
    let v: Value = serde_json::from_str(&out.stdout).map_err(|_| Error::Unavailable("the Thread border router does not answer".into()))?;
    Ok(Json(v))
}

// ---------------------------------------------------------------- network

pub async fn network(State(hub): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(resources::network(&hub).await?))
}

pub async fn ethernet(State(hub): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(serde_json::to_value(hub.sys.ethernet().await?).unwrap_or(Value::Null)))
}

#[derive(Deserialize)]
pub struct IpBody {
    method: Option<String>,
    addresses: Option<Vec<String>>,
    gateway: Option<String>,
    dns: Option<Vec<String>>,
    mtu: Option<u32>,
    autoconnect: Option<bool>,
}

impl IpBody {
    fn into_settings(self, base: smhub_sys::network::IpSettings) -> smhub_sys::network::IpSettings {
        smhub_sys::network::IpSettings {
            method: self.method.unwrap_or(base.method),
            addresses: self.addresses.unwrap_or(base.addresses),
            gateway: self.gateway.or(base.gateway).filter(|g| !g.is_empty()),
            dns: self.dns.unwrap_or(base.dns),
            mtu: self.mtu.or(base.mtu),
            autoconnect: self.autoconnect.unwrap_or(base.autoconnect),
        }
    }
}

pub async fn ethernet_patch(State(hub): State<AppState>, Json(b): Json<IpBody>) -> ApiResult<Json<Value>> {
    let base = hub.sys.ethernet().await?;
    let s = b.into_settings(base);
    if s.method != "auto" && s.method != "manual" {
        return Err(Error::invalid("method", "use auto or manual").into());
    }
    let page: Vec<(String, String)> = vec![
        ("ip_method".into(), s.method.clone()),
        ("addresses".into(), serde_json::to_string(&s.addresses).unwrap_or_default()),
        ("gateway".into(), s.gateway.clone().unwrap_or_default()),
        ("dns".into(), serde_json::to_string(&s.dns).unwrap_or_default()),
        ("mtu".into(), s.mtu.map(|m| m.to_string()).unwrap_or_default()),
        ("auto_connect_on_boot".into(), if s.autoconnect { "True".into() } else { "False".into() }),
        ("connection".into(), "eth0".into()),
    ];
    let r = hub.sys.set_ethernet(&s).await?;
    hub.store.run(move |db| db.save_page_settings("ethernet", "Ethernet Settings", &page)).await?;
    hub.publish_later(&["network"]);
    Ok(Json(serde_json::to_value(r).unwrap_or(Value::Null)))
}

pub async fn wifi(State(hub): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(resources::wifi(&hub).await?))
}

#[derive(Deserialize)]
pub struct WifiPatch {
    enabled: Option<bool>,
    hotspot: Option<HotspotPatch>,
}

#[derive(Deserialize)]
pub struct HotspotPatch {
    enabled: Option<bool>,
    ssid: Option<String>,
    password: Option<String>,
}

/// The Wi-Fi radio and the hotspot (D61). The whole change is checked first: the hotspot's name
/// and password, whether this hub can run one, and whether switching it on would end the Wi-Fi
/// connection this request came through.
pub async fn wifi_patch(State(hub): State<AppState>, headers: HeaderMap, Json(b): Json<WifiPatch>) -> ApiResult<Json<Value>> {
    use smhub_sys::network::{self, HOTSPOT_NAME, WIFI_IF};
    if let Some(h) = &b.hotspot {
        if let Some(s) = &h.ssid {
            network::check_hotspot_ssid(s)?;
        }
        if let Some(p) = &h.password {
            network::check_hotspot_password(p)?;
        }
        let makes = h.enabled == Some(true) || h.ssid.is_some() || h.password.is_some();
        if makes && !resources::features(&hub).await["hotspot"].as_bool().unwrap_or(false) {
            return Err(Error::NotSupported("this hub's Wi-Fi cannot run a hotspot".into()).into());
        }
        if h.enabled == Some(true) {
            let ifaces = hub.sys.interfaces().await;
            let client = ifaces.iter().any(|i| i.name == WIFI_IF && i.connection.as_deref() != Some(HOTSPOT_NAME));
            let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
            if client && network::arrives_over(WIFI_IF, header("host"), header("x-real-ip"), &ifaces) {
                return Err(Error::Specific {
                    code: "hotspot_over_wifi",
                    field: None,
                    message: "this request came over the hub's Wi-Fi connection, which the hotspot would end".into(),
                }
                .into());
            }
        }
    }
    if let Some(on) = b.enabled {
        hub.sys.set_wifi_radio(on).await?;
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    if let Some(h) = b.hotspot {
        let change = network::HotspotChange { enabled: h.enabled, ssid: h.ssid, password: h.password };
        if let Err(e) = hub.sys.set_hotspot(&change).await {
            // a failed start has changed the Wi-Fi too: pages see how it is now
            hub.publish_later(&["network", "wifi"]);
            return Err(e.into());
        }
    }
    hub.publish_later(&["network", "wifi"]);
    Ok(Json(resources::wifi(&hub).await?))
}

pub async fn wifi_scan(State(hub): State<AppState>) -> ApiResult<StatusCode> {
    hub.sys.wifi_rescan().await?;
    *lock(&hub.wifi_scanned) = Some(now_unix());
    let h2 = Arc::clone(&hub);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(4)).await;
        h2.publish("wifi").await;
    });
    Ok(StatusCode::ACCEPTED)
}

#[derive(Deserialize)]
pub struct WifiConnect {
    ssid: String,
    password: Option<String>,
    #[serde(default)]
    security: Option<String>,
    #[serde(default)]
    hidden: bool,
    ip: Option<IpBody>,
}

pub async fn wifi_connect(State(hub): State<AppState>, Json(b): Json<WifiConnect>) -> ApiResult<Json<Value>> {
    let base = smhub_sys::network::IpSettings { method: "auto".into(), autoconnect: true, ..Default::default() };
    let ip = b.ip.map_or(base.clone(), |i| i.into_settings(base));
    let security = b.security.unwrap_or_else(|| "auto".into());
    hub.sys.wifi_connect(&b.ssid, b.password.as_deref(), &security, b.hidden, &ip).await?;
    let ssid = b.ssid.clone();
    let page: Vec<(String, String)> = vec![
        ("ssid".into(), ssid),
        ("hidden_network".into(), if b.hidden { "True".into() } else { "False".into() }),
        ("security".into(), security),
        ("ip_method".into(), if ip.method == "manual" { "STATIC".into() } else { "AUTO".into() }),
    ];
    hub.store.run(move |db| db.save_page_settings("wifi", "Wi-Fi", &page)).await?;
    hub.publish_later(&["network", "wifi"]);
    Ok(Json(resources::wifi(&hub).await?))
}

pub async fn wifi_disconnect(State(hub): State<AppState>) -> ApiResult<Json<Value>> {
    hub.sys.wifi_disconnect().await?;
    hub.publish_later(&["network", "wifi"]);
    Ok(Json(resources::wifi(&hub).await?))
}

/// Query parameters by name.
type Params = Query<std::collections::HashMap<String, String>>;

/// A required query parameter, exactly as sent. Values from outside the hub (a Wi-Fi name, a
/// broker user name, a key fingerprint) travel in the query: the hub's nginx decodes `%2F` in a
/// path before passing the request on, which would split such a value (API conventions).
fn param(q: &std::collections::HashMap<String, String>, key: &str) -> smhub_model::Result<String> {
    q.get(key).filter(|v| !v.is_empty()).cloned().ok_or_else(|| Error::invalid(key, "missing"))
}

pub async fn wifi_forget(State(hub): State<AppState>, Query(q): Params) -> ApiResult<StatusCode> {
    hub.sys.wifi_forget(&param(&q, "name")?).await?;
    hub.publish_later(&["network", "wifi"]);
    Ok(StatusCode::NO_CONTENT)
}

pub async fn vpn(State(hub): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(resources::vpn(&hub).await?))
}

#[derive(Deserialize)]
pub struct WgPatch {
    addresses: Option<Vec<String>>,
    private_key: Option<String>,
    public_key: Option<String>,
    endpoint: Option<String>,
    allowed_ips: Option<Vec<String>>,
    dns: Option<Vec<String>>,
    keepalive: Option<Option<u32>>,
    preshared_key: Option<Option<String>>,
    autoconnect: Option<bool>,
}

pub async fn vpn_patch(State(hub): State<AppState>, Json(b): Json<WgPatch>) -> ApiResult<Json<Value>> {
    let mut w = hub.sys.wireguard().unwrap_or_default();
    if let Some(v) = b.addresses {
        w.addresses = v;
    }
    if let Some(v) = b.private_key.filter(|k| !k.is_empty()) {
        w.private_key = v.trim().to_owned();
    }
    if let Some(v) = b.public_key {
        w.public_key = v.trim().to_owned();
    }
    if let Some(v) = b.endpoint {
        w.endpoint = v.trim().to_owned();
    }
    if let Some(v) = b.allowed_ips {
        w.allowed_ips = v;
    }
    if let Some(v) = b.dns {
        w.dns = v;
    }
    if let Some(v) = b.keepalive {
        w.keepalive = v;
    }
    if let Some(v) = b.preshared_key {
        w.preshared_key = v.unwrap_or_default().trim().to_owned();
    }
    if let Some(v) = b.autoconnect {
        w.autoconnect = v;
    }
    hub.sys.set_wireguard(&w).await?;
    let page: Vec<(String, String)> = vec![
        ("autoconnect".into(), if w.autoconnect { "True".into() } else { "False".into() }),
        ("addresses".into(), serde_json::to_string(&w.addresses).unwrap_or_default()),
        ("endpoint_address".into(), w.endpoint.clone()),
        ("public_key".into(), w.public_key.clone()),
        ("allowed_ips".into(), serde_json::to_string(&w.allowed_ips).unwrap_or_default()),
        ("keepalive".into(), w.keepalive.map(|k| k.to_string()).unwrap_or_else(|| "None".into())),
    ];
    hub.store.run(move |db| db.save_page_settings("wireguard", "WireGuard VPN", &page)).await?;
    hub.publish_later(&["vpn", "network"]);
    Ok(Json(resources::vpn(&hub).await?))
}

pub async fn vpn_delete(State(hub): State<AppState>) -> ApiResult<StatusCode> {
    hub.sys.wireguard_delete().await?;
    hub.publish_later(&["vpn", "network"]);
    Ok(StatusCode::NO_CONTENT)
}

pub async fn vpn_action(State(hub): State<AppState>, Path(action): Path<String>) -> ApiResult<Json<Value>> {
    match action.as_str() {
        "connect" => hub.sys.wireguard_up(true).await?,
        "disconnect" => hub.sys.wireguard_up(false).await?,
        _ => return Err(Error::not_found("action").into()),
    }
    hub.publish_later(&["vpn", "network"]);
    Ok(Json(resources::vpn(&hub).await?))
}

pub async fn lte(State(hub): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(resources::lte(&hub).await?))
}

#[derive(Deserialize)]
pub struct LteBody {
    apn: Option<String>,
    autostart: Option<bool>,
    led: Option<bool>,
}

pub async fn lte_patch(State(hub): State<AppState>, Json(b): Json<LteBody>) -> ApiResult<Json<Value>> {
    let mut page = Vec::new();
    if let Some(a) = &b.apn {
        if a.len() > 64 || a.contains(char::is_whitespace) {
            return Err(Error::invalid("apn", "an APN has no spaces").into());
        }
        page.push(("apn".to_owned(), a.clone()));
    }
    if let Some(a) = b.autostart {
        hub.sys.set_package_flag("lte", "autostart", a)?;
        page.push(("start_on_boot".to_owned(), bool_str(a)));
    }
    if let Some(l) = b.led {
        page.push(("led_control".to_owned(), if l { "False".into() } else { "True".into() }));
        if hub.sys.model().lte_slot {
            let _ = hub.sys.modem_led(l).await;
        }
    }
    hub.store.run(move |db| db.save_page_settings("lte", "LTE Settings", &page)).await?;
    *lock(&hub.modem) = None;
    Ok(Json(resources::lte(&hub).await?))
}

pub async fn lte_action(State(hub): State<AppState>, Path(action): Path<String>) -> ApiResult<Json<Value>> {
    match action.as_str() {
        "power" => hub.sys.modem_pulse("on").await?,
        "reset" => hub.sys.modem_pulse("reset").await?,
        "connect" | "disconnect" | "refresh" => {}
        _ => return Err(Error::not_found("action").into()),
    }
    *lock(&hub.modem) = None;
    *lock(&hub.features) = None;
    if action == "power" || action == "reset" {
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    hub.publish_later(&["lte"]);
    Ok(Json(resources::lte(&hub).await?))
}

// ---------------------------------------------------------------- radios

pub async fn radios(State(hub): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(resources::radios(&hub).await?))
}

#[derive(Deserialize)]
pub struct ModeQuery {
    mode: String,
}

fn slot_of(hub: &AppState, index: u8) -> ApiResult<RadioSlot> {
    Ok(hub.sys.model().radios.iter().find(|r| r.index == index).cloned().ok_or_else(|| Error::not_found("radio"))?)
}

fn mode_for(slot: &RadioSlot, m: &str) -> ApiResult<RadioMode> {
    let mode = RadioMode::parse(m).ok_or_else(|| Error::invalid("mode", "unknown radio mode"))?;
    if !smhub_model::hardware::ModelInfo::modes_for(slot).contains(&mode) {
        return Err(Error::invalid("mode", "this radio cannot run that mode").into());
    }
    Ok(mode)
}

pub async fn radio_firmware(State(hub): State<AppState>, Path(index): Path<u8>, Query(q): Query<ModeQuery>) -> ApiResult<Json<Value>> {
    let slot = slot_of(&hub, index)?;
    let mode = mode_for(&slot, &q.mode)?;
    let list = hub.sys.radio_firmware(&slot, mode).await?;
    Ok(Json(serde_json::to_value(list).unwrap_or(Value::Null)))
}

#[derive(Deserialize)]
pub struct FlashBody {
    mode: String,
    version: String,
    ieee: Option<String>,
}

pub async fn radio_flash(State(hub): State<AppState>, Path(index): Path<u8>, Json(b): Json<FlashBody>) -> ApiResult<Response> {
    let slot = slot_of(&hub, index)?;
    let mode = mode_for(&slot, &b.mode)?;
    if let Some(i) = b.ieee.as_deref().filter(|i| !i.is_empty()) {
        let hex = i.replace(':', "");
        if hex.len() != 16 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(Error::invalid("ieee", "use 16 hexadecimal digits").into());
        }
        if mode.is_zwave() {
            return Err(Error::invalid("ieee", "Z-Wave radios have no IEEE address to set").into());
        }
    }
    if !hub.sys.radio_helper_ready() {
        return Err(Error::Unavailable("the radio flashing helper is not installed on this hub".into()).into());
    }
    let list = hub.sys.radio_firmware(&slot, mode).await?;
    let fw = list.into_iter().find(|f| f.version == b.version).ok_or_else(|| Error::invalid("version", "this firmware version is not offered"))?;
    // what the radio runs now, as the last flash through the hub (or 1.x) saved it
    let page = hub.store.run(|db| db.page_settings("radios")).await?;
    let before = resources::saved_mode(&page, index);
    let op = hub.start_op("radio_flash", Some(index.to_string()))?;
    let partners = hub.sys.radio_partners(&slot);
    let h2 = Arc::clone(&hub);
    let ieee = b.ieee.filter(|i| !i.is_empty());
    tokio::spawn(async move {
        let file = h2.sys.firmware_cache(index);
        op.progress(Some(0.0), Some("downloading"));
        let mut r = tokio::select! {
            r = h2.sys.radio_download(&fw, &file) => r,
            () = h2.stop_signal() => Err(Error::Unavailable("the hub's service is stopping; the flash was stopped".into())),
        };
        let mut left_stopped = false;
        if r.is_ok() {
            let holder = h2.sys.service_holding(&slot.port);
            if let Some(svc) = &holder {
                // read at the next start if the daemon stops before starting it again
                if let Err(e) = h2.sys.radio_service_stopped(index, svc) {
                    tracing::warn!("radio {index}: cannot note that {svc} is stopped: {e}");
                }
                op.progress(None, Some("stopping"));
                let _ = h2.sys.service_action(svc, "stop").await;
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            let others = pause_radio_apps(&h2, &op, &partners, holder.as_deref()).await;
            op.progress(Some(0.0), Some("preparing"));
            // the helper has ended when this returns, also on a time limit or at shutdown
            r = h2
                .sys
                .radio_flash(&slot, &file, ieee.as_deref(), |p, s| op.progress(p, s.as_deref()), h2.stop_signal())
                .await;
            if !partners.is_empty() {
                // the flash took the other radio on this reset line into its bootloader too, where
                // it would stay: let the new firmware finish its first start, then restart both
                tokio::time::sleep(Duration::from_secs(2)).await;
                if let Err(e) = h2.sys.radio_reset(&slot).await {
                    tracing::warn!("radio {index}: restarting the radios after the flash: {e}");
                }
            }
            if let Some(svc) = &holder {
                if !RadioMode::holder_starts_again(before, mode, r.is_ok()) {
                    // the app cannot use the radio with this firmware: it stays stopped, also at
                    // the next start; its autostart setting is not changed
                    let kind = mode.server_mode();
                    tracing::info!("radio {index}: now runs {kind} firmware; {svc} stays stopped");
                    h2.sys.radio_service_settled(index);
                    left_stopped = true;
                } else if h2.stopping_now() {
                    tracing::warn!("radio {index}: the daemon is stopping; {svc} starts again at its next start");
                } else {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    op.progress(None, Some("starting"));
                    if let Err(e) = h2.sys.service_action(svc, "start").await {
                        tracing::warn!("radio {index}: starting {svc} again: {e}");
                    }
                    h2.sys.radio_service_settled(index);
                }
            }
            let _ = resume_radio_apps(&h2, &others).await;
            if r.is_ok() {
                let i = index - 1;
                let vals = vec![
                    (format!("mode{i}"), mode.legacy_type().to_string()),
                    (format!("version{i}"), fw.version.clone()),
                    (format!("ieee{i}"), ieee.clone().unwrap_or_default()),
                ];
                if let Err(e) = h2.store.run(move |db| db.save_page_settings("radios", "Radio Settings", &vals)).await {
                    tracing::warn!("radios page: {e}");
                }
            }
        }
        let _ = std::fs::remove_file(&file);
        if left_stopped {
            // the result: the app that used the radio was left stopped, as it cannot use it now
            op.progress(None, Some("left_stopped"));
        }
        op.finish(&r);
        h2.publish_later(&["radios", "services", "apps"]);
    });
    Ok(op_response(op_id_snapshot(&hub, "radio_flash")))
}

/// The service that uses a radio: the one holding its port, else an installed app whose serial
/// port setting is this port and whose service runs or crashed. The second covers an app that
/// restarts in a loop because the radio stopped answering: it holds the port only for moments.
async fn radio_user(hub: &AppState, port: &str) -> Option<String> {
    if let Some(s) = hub.sys.service_holding(port) {
        return Some(s);
    }
    let apps: Vec<String> = hub.sys.installed_packages().into_keys().collect();
    let p = port.to_owned();
    let using = hub
        .store
        .run(move |db| {
            let mut out = Vec::new();
            for name in apps {
                if let Some(row) = db.app(&name)? {
                    if db.app_settings(row.id)?.get("serial_port").is_some_and(|v| *v == p) {
                        out.push(name);
                    }
                }
            }
            Ok(out)
        })
        .await
        .unwrap_or_default();
    let states = hub.sys.services().await;
    using.into_iter().map(|name| smhub_sys::services::service_for_package(hub.sys.package_schema(&name).as_ref(), &name)).find(|svc| {
        states.get(svc.as_str()).is_some_and(|s| matches!(s, smhub_sys::services::State::Started | smhub_sys::services::State::Crashed))
    })
}

/// Stop the apps that use these radios and note each one, so that the next start of the daemon
/// starts it again if the daemon ends in between. `stopped` is an app that is stopped already.
async fn pause_radio_apps(hub: &AppState, op: &OpHandle, radios: &[RadioSlot], stopped: Option<&str>) -> Vec<(u8, String)> {
    let mut out: Vec<(u8, String)> = Vec::new();
    for radio in radios {
        let Some(svc) = radio_user(hub, &radio.port).await else { continue };
        if stopped == Some(svc.as_str()) || out.iter().any(|(_, s)| *s == svc) {
            continue;
        }
        if let Err(e) = hub.sys.radio_service_stopped(radio.index, &svc) {
            tracing::warn!("radio {}: cannot note that {svc} is stopped: {e}", radio.index);
        }
        op.progress(None, Some("stopping"));
        let _ = hub.sys.service_action(&svc, "stop").await;
        out.push((radio.index, svc));
    }
    out
}

/// Start the apps again that [`pause_radio_apps`] stopped. While the daemon stops, its next start
/// does it.
async fn resume_radio_apps(hub: &AppState, apps: &[(u8, String)]) -> Result<(), Error> {
    let mut result = Ok(());
    for (index, svc) in apps {
        if hub.stopping_now() {
            tracing::warn!("radio {index}: the daemon is stopping; {svc} starts again at its next start");
            continue;
        }
        let started = hub.sys.service_action(svc, "start").await;
        hub.sys.radio_service_settled(*index);
        if let Err(e) = started {
            tracing::warn!("radio {index}: starting {svc} again: {e}");
            result = result.and(Err(e));
        }
    }
    result
}

/// Restart a radio's chip, and with it the one on the same reset line, if the board has such. The
/// apps that use them are stopped first and started again, also by the next start of the daemon if
/// the daemon ends in between.
pub async fn radio_reset(State(hub): State<AppState>, Path(index): Path<u8>) -> ApiResult<Response> {
    let slot = slot_of(&hub, index)?;
    let op = hub.start_op("radio_reset", Some(index.to_string()))?;
    let mut radios = vec![slot.clone()];
    radios.extend(hub.sys.radio_partners(&slot));
    let h2 = Arc::clone(&hub);
    tokio::spawn(async move {
        let apps = pause_radio_apps(&h2, &op, &radios, None).await;
        if !apps.is_empty() {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        op.progress(None, Some("resetting"));
        let mut r = h2.sys.radio_reset(&slot).await;
        if !apps.is_empty() {
            op.progress(None, Some("starting"));
            r = r.and(resume_radio_apps(&h2, &apps).await);
        }
        match &r {
            Ok(()) => tracing::info!("radio {index} restarted"),
            Err(e) => tracing::warn!("radio {index}: restart: {e}"),
        }
        op.finish(&r);
        h2.publish_later(&["radios", "services", "apps"]);
    });
    Ok(op_response(op_id_snapshot(&hub, "radio_reset")))
}

// ---------------------------------------------------------------- updates

pub async fn updates(State(hub): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(resources::updates(&hub).await?))
}

#[derive(Deserialize)]
pub struct UpdatesPatch {
    channel: Option<String>,
    auto_update: Option<bool>,
}

pub async fn updates_patch(State(hub): State<AppState>, Json(b): Json<UpdatesPatch>) -> ApiResult<Json<Value>> {
    let mut page = Vec::new();
    if let Some(c) = &b.channel {
        if c != "stable" && c != "dev" {
            return Err(Error::invalid("channel", "use stable or dev").into());
        }
        hub.sys.set_app_channel(c)?;
        page.push(("os_update_channel".to_owned(), if c == "dev" { "development".into() } else { "stable".into() }));
    }
    if let Some(a) = b.auto_update {
        page.push(("auto_update".to_owned(), if a { "True".into() } else { "False".into() }));
    }
    hub.store.run(move |db| db.save_page_settings("updates", "Update Settings", &page)).await?;
    if b.channel.is_some() {
        let h2 = Arc::clone(&hub);
        tokio::spawn(async move {
            let ch = resources::channel(&h2);
            h2.sys.os_releases(ch, true).await;
            h2.publish("updates").await;
        });
    }
    hub.publish_later(&["apps"]);
    Ok(Json(resources::updates(&hub).await?))
}

pub async fn updates_check(State(hub): State<AppState>) -> ApiResult<Json<Value>> {
    let ch = resources::channel(&hub);
    hub.sys.os_releases(ch, true).await;
    *lock(&hub.updates_checked) = Some(now_unix());
    hub.publish_later(&["updates"]);
    Ok(Json(resources::updates(&hub).await?))
}

#[derive(Deserialize)]
pub struct Version {
    version: String,
}

/// RAUC's progress messages ("Checking bundle", "Copying image to rootfs.1", ...) as the
/// operation step names of the API.
fn rauc_step(message: &str) -> &'static str {
    let m = message.to_ascii_lowercase();
    if m.contains("download") || m.contains("fetch") {
        "downloading"
    } else if m.contains("check") || m.contains("verif") || m.contains("signature") {
        "verifying"
    } else if m.contains("copy") || m.contains("writ") || m.contains("updating slot") {
        "writing"
    } else if m.contains("determin") || m.contains("mount") || m.contains("prepar") {
        "preparing"
    } else {
        "installing"
    }
}

pub async fn os_install(State(hub): State<AppState>, Json(b): Json<Version>) -> ApiResult<Response> {
    let ch = resources::channel(&hub);
    let releases = hub.sys.os_releases(ch, false).await;
    let rel = releases.releases.into_iter().find(|r| r.version == b.version).ok_or_else(|| Error::invalid("version", "this release is not offered"))?;
    let op = hub.start_op("os_update", Some(rel.version.clone()))?;
    let h2 = Arc::clone(&hub);
    tokio::spawn(async move {
        op.progress(Some(0.0), Some("preparing"));
        let r = h2.sys.rauc_install(&rel.bundle_url, &rel.version, |p, s| op.progress(Some(f64::from(p)), Some(rauc_step(&s)))).await;
        if r.is_ok() {
            op.reboot_needed();
        }
        op.finish(&r);
        h2.publish_later(&["updates"]);
    });
    Ok(op_response(op_id_snapshot(&hub, "os_update")))
}

// ---------------------------------------------------------------- settings

pub async fn general(State(hub): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(json!({
        "hostname": hub.sys.hostname(),
        "timezone": hub.sys.timezone(),
        "sdcard_config": hub.sys.p("/mnt/user/.sdcard-config-enabled").exists(),
    })))
}

#[derive(Deserialize)]
pub struct GeneralBody {
    hostname: Option<String>,
    timezone: Option<String>,
    sdcard_config: Option<bool>,
}

pub async fn general_patch(State(hub): State<AppState>, Json(b): Json<GeneralBody>) -> ApiResult<Json<Value>> {
    let mut page = Vec::new();
    if let Some(z) = &b.timezone {
        if *z != hub.sys.timezone() && !hub.sys.settable(z) {
            return Err(Error::invalid("timezone", "unknown time zone").into());
        }
    }
    if let Some(h) = &b.hostname {
        hub.sys.set_hostname(h.trim()).await?;
        page.push(("hostname".to_owned(), h.trim().to_owned()));
    }
    if let Some(z) = &b.timezone {
        let z = hub.sys.set_timezone(z)?;
        crate::hw::zone_changed(&hub);
        page.push(("timezone".to_owned(), z));
    }
    if let Some(s) = b.sdcard_config {
        let flag = hub.sys.p("/mnt/user/.sdcard-config-enabled");
        if s {
            smhub_sys::fsx::write_plain(&flag, b"")?;
        } else {
            let _ = std::fs::remove_file(&flag);
        }
        page.push(("sdcard-config".to_owned(), if s { "True".into() } else { "False".into() }));
    }
    hub.store.run(move |db| db.save_page_settings("general", "General Settings", &page)).await?;
    hub.publish_later(&["system", "network"]);
    general(State(hub)).await
}

pub async fn timezones(State(hub): State<AppState>) -> Json<Value> {
    Json(json!(hub.sys.timezones()))
}

async fn mqtt_json(hub: &AppState) -> Value {
    let m = hub.sys.mqtt();
    let state = hub.sys.services().await.get("mosquitto").copied().unwrap_or(smhub_sys::services::State::Stopped);
    let mut v = serde_json::to_value(&m).unwrap_or(Value::Null);
    if let Some(o) = v.as_object_mut() {
        o.insert("users".into(), json!(hub.sys.mqtt_users()));
        o.insert("state".into(), json!(state));
    }
    v
}

pub async fn mqtt(State(hub): State<AppState>) -> Json<Value> {
    Json(mqtt_json(&hub).await)
}

#[derive(Deserialize)]
pub struct BridgeBody {
    enabled: Option<bool>,
    connection: Option<String>,
    address: Option<String>,
    username: Option<String>,
    password: Option<Option<String>>,
    topics: Option<Vec<String>>,
    clean_session: Option<bool>,
}

#[derive(Deserialize)]
pub struct MqttBody {
    port: Option<u16>,
    allow_external: Option<bool>,
    allow_anonymous: Option<bool>,
    bridge: Option<BridgeBody>,
}

pub async fn mqtt_patch(State(hub): State<AppState>, Json(b): Json<MqttBody>) -> ApiResult<Json<Value>> {
    let mut m = hub.sys.mqtt();
    if let Some(p) = b.port {
        m.port = p;
    }
    if let Some(v) = b.allow_external {
        m.allow_external = v;
    }
    if let Some(v) = b.allow_anonymous {
        m.allow_anonymous = v;
    }
    if let Some(br) = b.bridge {
        if let Some(v) = br.enabled {
            m.bridge.enabled = v;
        }
        if let Some(v) = br.connection {
            m.bridge.connection = v;
        }
        if let Some(v) = br.address {
            m.bridge.address = v;
        }
        if let Some(v) = br.username {
            m.bridge.username = v;
        }
        if let Some(v) = br.password {
            m.bridge.password = v.unwrap_or_default();
        }
        if let Some(v) = br.topics {
            m.bridge.topics = v.into_iter().map(|t| t.trim().to_owned()).filter(|t| !t.is_empty()).collect();
        }
        if let Some(v) = br.clean_session {
            m.bridge.clean_session = v;
        }
    }
    let saved = hub.sys.set_mqtt(&m).await;
    hub.publish_later(&["services"]);
    let page = saved?;
    hub.store.run(move |db| db.save_page_settings("mqtt", "Mosquitto MQTT Broker", &page)).await?;
    Ok(Json(mqtt_json(&hub).await))
}

#[derive(Deserialize)]
pub struct Credentials {
    username: String,
    password: String,
}

async fn restart_mosquitto(hub: &AppState) {
    if hub.sys.service_exists("mosquitto") {
        let _ = hub.sys.service_action("mosquitto", "restart").await;
    }
}

pub async fn mqtt_user_add(State(hub): State<AppState>, Json(b): Json<Credentials>) -> ApiResult<Json<Value>> {
    hub.sys.mqtt_add_user(b.username.trim(), &b.password)?;
    restart_mosquitto(&hub).await;
    Ok(Json(mqtt_json(&hub).await))
}

pub async fn mqtt_user_delete(State(hub): State<AppState>, Query(q): Params) -> ApiResult<Json<Value>> {
    hub.sys.mqtt_delete_user(&param(&q, "username")?)?;
    restart_mosquitto(&hub).await;
    Ok(Json(mqtt_json(&hub).await))
}

pub async fn usb(State(hub): State<AppState>) -> Json<Value> {
    let configured = hub.sys.usb_mode();
    let now = hub.sys.usb_role_now().unwrap_or_else(|| configured.clone());
    Json(json!({
        "mode": now,
        "pending_mode": if now != configured { Some(configured) } else { None },
        "devices": hub.sys.usb_devices().await,
    }))
}

#[derive(Deserialize)]
pub struct UsbBody {
    mode: String,
}

pub async fn usb_patch(State(hub): State<AppState>, Json(b): Json<UsbBody>) -> ApiResult<Json<Value>> {
    hub.sys.set_usb_mode(&b.mode)?;
    let m = b.mode.clone();
    hub.store.run(move |db| db.save_page_settings("usb", "USB Settings", &[("usb_mode".into(), m)])).await?;
    tokio::time::sleep(Duration::from_millis(800)).await;
    *lock(&hub.features) = None;
    Ok(usb(State(hub)).await)
}

async fn ssh_json(hub: &AppState) -> Value {
    let a = hub.sys.ssh_access();
    let state = hub.sys.services().await.get("sshd").copied().unwrap_or(smhub_sys::services::State::Stopped);
    json!({
        "password_auth": a.password_auth,
        "root_login": a.root_login,
        "pubkey_auth": a.pubkey_auth,
        "state": state,
        "keys": hub.sys.ssh_keys(),
    })
}

pub async fn ssh(State(hub): State<AppState>) -> Json<Value> {
    Json(ssh_json(&hub).await)
}

/// Root login as the API takes it: one of the three states, or a boolean (on / off) as 2.0.4
/// took it.
#[derive(Deserialize)]
#[serde(untagged)]
pub enum RootLoginBody {
    State(smhub_sys::ssh::RootLogin),
    Switch(bool),
}

#[derive(Deserialize)]
pub struct SshBody {
    password_auth: Option<bool>,
    root_login: Option<RootLoginBody>,
    pubkey_auth: Option<bool>,
}

pub async fn ssh_patch(State(hub): State<AppState>, Json(b): Json<SshBody>) -> ApiResult<Json<Value>> {
    use smhub_sys::ssh::RootLogin;
    let root = b.root_login.map(|r| match r {
        RootLoginBody::State(s) => s,
        RootLoginBody::Switch(true) => RootLogin::On,
        RootLoginBody::Switch(false) => RootLogin::Off,
    });
    {
        let _one = hub.ssh.lock().await;
        let current = hub.sys.ssh_access();
        smhub_sys::ssh::check_ssh_change(&current, b.password_auth, root, b.pubkey_auth, hub.sys.ssh_usable_keys())?;
        hub.sys.set_ssh_access(b.password_auth, root, b.pubkey_auth).await?;
    }
    Ok(Json(ssh_json(&hub).await))
}

#[derive(Deserialize)]
pub struct KeyBody {
    key: String,
}

pub async fn ssh_key_add(State(hub): State<AppState>, Json(b): Json<KeyBody>) -> ApiResult<Json<Value>> {
    {
        let _one = hub.ssh.lock().await;
        hub.sys.ssh_add_key(&b.key)?;
    }
    Ok(Json(ssh_json(&hub).await))
}

pub async fn ssh_key_delete(State(hub): State<AppState>, Query(q): Params) -> ApiResult<Json<Value>> {
    let fingerprint = param(&q, "fingerprint")?;
    {
        let _one = hub.ssh.lock().await;
        hub.sys.ssh_delete_key(&fingerprint)?;
    }
    Ok(Json(ssh_json(&hub).await))
}

async fn serial_json(hub: &AppState) -> Value {
    let state = hub.sys.services().await.get("ser2net").copied().unwrap_or(smhub_sys::services::State::Stopped);
    let model = hub.sys.model();
    let mut available: Vec<Value> = Vec::new();
    for r in &model.radios {
        available.push(json!({ "path": r.port, "label": format!("{} ({})", r.chip, r.index), "in_use_by": hub.sys.service_holding(&r.port).filter(|s| s != "ser2net") }));
    }
    for p in hub.sys.usb_serial_ports() {
        available.push(json!({ "path": p, "label": null, "in_use_by": hub.sys.service_holding(&p).filter(|s| s != "ser2net") }));
    }
    let ports = hub.sys.ser2net_ports();
    let open = hub.sys.tcp_listening(&ports.iter().map(|p| p.tcp_port).collect::<Vec<_>>());
    let ports: Vec<Value> = ports
        .iter()
        .map(|p| json!({ "device": p.device, "tcp_port": p.tcp_port, "baud": p.baud, "listening": open.contains(&p.tcp_port) }))
        .collect();
    json!({
        // started and stopped with POST /services/ser2net/{action}
        "service": "ser2net",
        "autostart": hub.sys.package_flag("ser2net", "autostart") || hub.sys.service_autostart("ser2net"),
        "state": state,
        "ports": ports,
        "available_ports": available,
    })
}

/// After a restart, how long a save waits for ser2net to open its ports, so that its answer
/// shows whether ser2net took the file (OpenRC counts it as started either way).
const SERIAL_SETTLE: Duration = Duration::from_secs(2);

pub async fn serial(State(hub): State<AppState>) -> Json<Value> {
    Json(serial_json(&hub).await)
}

pub async fn serial_patch(State(hub): State<AppState>, Json(b): Json<Value>) -> ApiResult<Json<Value>> {
    let ports: Option<Vec<smhub_sys::ser2net::Port>> = match b.get("ports") {
        Some(Value::Array(a)) => {
            if a.len() > smhub_sys::ser2net::MAX_PORTS {
                return Err(Error::invalid("ports", format!("share at most {} ports", smhub_sys::ser2net::MAX_PORTS)).into());
            }
            let mut v = Vec::new();
            for p in a {
                let device = p.get("device").and_then(Value::as_str).unwrap_or("").to_owned();
                let tcp_port = p.get("tcp_port").and_then(Value::as_u64).and_then(|n| u16::try_from(n).ok()).unwrap_or(0);
                let baud = p.get("baud").and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok()).unwrap_or(115_200);
                v.push(smhub_sys::ser2net::Port { device, tcp_port, baud });
            }
            Some(v)
        }
        None => None,
        _ => return Err(Error::invalid("ports", "must be a list").into()),
    };
    let autostart = b.get("autostart").and_then(Value::as_bool);
    let mut page = Vec::new();
    if let Some(ports) = &ports {
        let old = hub.sys.set_ser2net_ports(ports)?;
        page.push(("ports".to_owned(), old));
        if ports.is_empty() {
            let _ = hub.sys.service_action("ser2net", "stop").await;
            let _ = hub.sys.set_package_autostart("ser2net", false).await;
        } else if hub.sys.service_exists("ser2net") && hub.sys.service_action("ser2net", "restart").await.is_ok() {
            let want: Vec<u16> = ports.iter().map(|p| p.tcp_port).collect();
            let until = tokio::time::Instant::now() + SERIAL_SETTLE;
            while hub.sys.tcp_listening(&want).len() < want.len() && tokio::time::Instant::now() < until {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
    if let Some(a) = autostart {
        if ports.as_ref().is_none_or(|p| !p.is_empty()) {
            hub.sys.set_package_autostart("ser2net", a).await?;
        }
        page.push(("start_on_boot".to_owned(), bool_str(a)));
    }
    hub.store.run(move |db| db.save_page_settings("ser2net", "Serial Bridge", &page)).await?;
    hub.publish_later(&["services"]);
    Ok(Json(serial_json(&hub).await))
}

async fn esphome_json(hub: &AppState) -> ApiResult<Value> {
    let page = hub.store.run(|db| db.page_settings("esphome")).await?;
    let b = |k: &str, default: bool| page.get(k).map_or(default, |v| parse_bool(v));
    let key = page.get("encryption_key").cloned().unwrap_or_else(|| smhub_sys::rtos::FACTORY_KEY_B64.to_owned());
    let state = hub.sys.services().await.get("smhub-broker").copied().unwrap_or(smhub_sys::services::State::Stopped);
    Ok(json!({
        "available": hub.sys.esphome_available(),
        "ambient_light": b("ambient_light", true),
        "buzzer": b("buzzer", true),
        "user_i2c": b("user_i2c", true),
        "bluetooth_proxy_mode": match page.get("bluetooth_proxy_mode").map(String::as_str) {
            Some("off") => "off",
            Some("bluez" | "proxy") => "proxy",
            _ => "hci",
        },
        "encryption_key": key,
        "state": state,
        "restart_needed": false,
    }))
}

pub async fn esphome(State(hub): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(esphome_json(&hub).await?))
}

#[derive(Deserialize)]
pub struct EsphomeBody {
    ambient_light: Option<bool>,
    buzzer: Option<bool>,
    user_i2c: Option<bool>,
    bluetooth_proxy_mode: Option<String>,
    encryption_key: Option<String>,
}

pub async fn esphome_patch(State(hub): State<AppState>, Json(b): Json<EsphomeBody>) -> ApiResult<Json<Value>> {
    let mut page: Vec<(String, String)> = Vec::new();
    let mut overlays: Vec<(&str, bool)> = Vec::new();
    for (k, v) in [("ambient_light", b.ambient_light), ("buzzer", b.buzzer), ("user_i2c", b.user_i2c)] {
        if let Some(v) = v {
            overlays.push((k, v));
            page.push((k.to_owned(), bool_str(v)));
        }
    }
    let bt = b.bluetooth_proxy_mode.map(|m| if m == "proxy" { "bluez".to_owned() } else { m });
    if let Some(m) = &bt {
        if !matches!(m.as_str(), "off" | "hci" | "bluez") {
            return Err(Error::invalid("bluetooth_proxy_mode", "use off, hci or proxy").into());
        }
    }
    if let Some(k) = &b.encryption_key {
        use base64::Engine;
        let ok = base64::engine::general_purpose::STANDARD.decode(k.trim()).is_ok_and(|d| d.len() == 32);
        if !ok {
            return Err(Error::invalid("encryption_key", "the key must be 32 bytes in base64").into());
        }
    }
    let overlays_changed = hub.sys.set_overlays(&overlays)?;
    let mut patched = false;
    if let Some(k) = &b.encryption_key {
        patched = hub.sys.patch_esphome_key(k)?;
        page.push(("encryption_key".to_owned(), k.trim().to_owned()));
    }
    let mut restart = patched;
    if let Some(m) = &bt {
        restart |= hub.sys.set_bt_mode(m)?;
        page.push(("bluetooth_proxy_mode".to_owned(), m.clone()));
    }
    hub.store.run(move |db| db.save_page_settings("esphome", "ESPHome", &page)).await?;
    if restart && hub.sys.service_exists("smhub-broker") {
        if let Err(e) = hub.sys.service_action("smhub-broker", "restart").await {
            tracing::warn!("smhub-broker restart: {e}");
        }
    }
    if patched {
        // the hub's own connection to ESPHome needs the new key
        crate::hw::esp::start(&hub).await;
    }
    let mut v = esphome_json(&hub).await?;
    if let Some(o) = v.as_object_mut() {
        o.insert("restart_needed".into(), Value::Bool(overlays_changed));
    }
    Ok(Json(v))
}

pub async fn esphome_restart(State(hub): State<AppState>) -> ApiResult<Json<Value>> {
    hub.sys.service_action("smhub-broker", "restart").await?;
    Ok(Json(esphome_json(&hub).await?))
}

/// Apply the stored ESPHome settings at start, as the old backend did (only changes act).
pub async fn esphome_sync(hub: &AppState) {
    let Ok(page) = hub.store.run(|db| db.page_settings("esphome")).await else { return };
    if page.is_empty() || !hub.sys.esphome_available() {
        return;
    }
    let overlays: Vec<(&str, bool)> = ["ambient_light", "buzzer", "user_i2c", "adc1", "adc2"]
        .into_iter()
        .filter_map(|k| page.get(k).map(|v| (k, parse_bool(v))))
        .collect();
    if let Err(e) = hub.sys.set_overlays(&overlays) {
        tracing::warn!("overlays: {e}");
    }
    let mut restart = false;
    if let Some(k) = page.get("encryption_key").filter(|k| !k.is_empty()) {
        match hub.sys.patch_esphome_key(k) {
            Ok(p) => restart |= p,
            Err(e) => tracing::warn!("ESPHome key: {e}"),
        }
    }
    if let Some(m) = page.get("bluetooth_proxy_mode") {
        match hub.sys.set_bt_mode(m) {
            Ok(c) => restart |= c,
            Err(e) => tracing::warn!("Bluetooth mode: {e}"),
        }
    }
    if restart && hub.sys.service_exists("smhub-broker") {
        let _ = hub.sys.service_action("smhub-broker", "restart").await;
    }
}

/// The extra folders saved in the backup settings, as 1.x and 2.x store them.
fn extra_dirs_of(page: &std::collections::BTreeMap<String, String>) -> Vec<String> {
    page.get("extra_dirs")
        .map(|s| serde_json::from_str::<Vec<String>>(s).unwrap_or_else(|_| s.split([',', ' ']).filter(|x| !x.is_empty()).map(str::to_owned).collect()))
        .unwrap_or_default()
}

/// The extra folders saved in this hub's backup settings (a restore may write into them, D60).
pub async fn saved_extra_dirs(hub: &AppState) -> smhub_model::Result<Vec<String>> {
    let page = hub.store.run(|db| db.page_settings("backups")).await?;
    Ok(extra_dirs_of(&page))
}

pub async fn backup_settings(State(hub): State<AppState>) -> ApiResult<Json<Value>> {
    let page = hub.store.run(|db| db.page_settings("backups")).await?;
    let extra = extra_dirs_of(&page);
    Ok(Json(json!({ "include_home": page.get("include_home").is_some_and(|v| parse_bool(v)), "extra_dirs": extra })))
}

#[derive(Deserialize)]
pub struct BackupBody {
    include_home: Option<bool>,
    extra_dirs: Option<Vec<String>>,
}

pub async fn backup_settings_patch(State(hub): State<AppState>, Json(b): Json<BackupBody>) -> ApiResult<Json<Value>> {
    let mut page = Vec::new();
    if let Some(h) = b.include_home {
        page.push(("include_home".to_owned(), if h { "True".into() } else { "False".into() }));
    }
    if let Some(e) = &b.extra_dirs {
        if e.iter().any(|d| !d.starts_with('/') || d.contains("..")) {
            return Err(Error::invalid("extra_dirs", "use absolute folder paths").into());
        }
        page.push(("extra_dirs".to_owned(), e.join(",")));
    }
    hub.store.run(move |db| db.save_page_settings("backups", "Backup Settings", &page)).await?;
    backup_settings(State(hub)).await
}

// ---------------------------------------------------------------- logs

pub async fn logs(State(hub): State<AppState>) -> Json<Value> {
    let installed: Vec<String> = hub.sys.installed_packages().into_keys().collect();
    Json(json!(hub.sys.logs(&installed)))
}

#[derive(Deserialize)]
pub struct TailQuery {
    lines: Option<usize>,
    filter: Option<String>,
}

pub async fn log_tail(State(hub): State<AppState>, Path(name): Path<String>, Query(q): Query<TailQuery>) -> ApiResult<Json<Value>> {
    let sys = hub.sys.clone();
    let lines = q.lines.unwrap_or(500).clamp(1, 5000);
    if !hub.sys.log_path(&name)?.exists() && log_expected(&hub, &name) {
        return Ok(Json(json!({ "lines": [] })));
    }
    let v = tokio::task::spawn_blocking(move || sys.log_tail(&name, lines, q.filter.as_deref()))
        .await
        .map_err(|e| Error::internal(e.to_string()))??;
    Ok(Json(json!({ "lines": v })))
}

/// The log is the hub's own or an installed package's, so a missing file means "nothing yet".
pub fn log_expected(hub: &AppState, name: &str) -> bool {
    let installed: Vec<String> = hub.sys.installed_packages().into_keys().collect();
    hub.sys.log_expected(name, &installed)
}

pub async fn log_download(State(hub): State<AppState>, Path(name): Path<String>) -> ApiResult<Response> {
    let path = hub.sys.log_path(&name)?;
    let f = tokio::fs::File::open(&path).await.map_err(|_| Error::not_found("log"))?;
    let body = Body::from_stream(tokio_util_stream(f));
    let file = format!("attachment; filename=\"{}.log\"", name.replace('/', "-"));
    let mut r = (StatusCode::OK, body).into_response();
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
    if let Ok(v) = HeaderValue::from_str(&file) {
        r.headers_mut().insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(r)
}

/// A file as a stream of chunks, without loading it into memory.
pub fn tokio_util_stream<R: tokio::io::AsyncRead + Unpin + Send + 'static>(
    mut r: R,
) -> impl futures_util::Stream<Item = std::io::Result<Bytes>> + Send {
    use tokio::io::AsyncReadExt;
    async_stream(move |tx| async move {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match r.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    if tx.send(Ok(Bytes::copy_from_slice(&buf[..n]))).await.is_err() {
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(e)).await;
                    break;
                }
            }
        }
    })
}

/// A tiny channel-backed stream (no extra crate): the producer runs as a task.
pub fn async_stream<F, Fut>(f: F) -> impl futures_util::Stream<Item = std::io::Result<Bytes>> + Send
where
    F: FnOnce(tokio::sync::mpsc::Sender<std::io::Result<Bytes>>) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let (tx, mut rx) = tokio::sync::mpsc::channel::<std::io::Result<Bytes>>(4);
    tokio::spawn(f(tx));
    futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A hub of this model and board revision whose two radios are each used by a running app,
    /// with stand-ins for the commands; every call of one is a line in `calls`.
    fn hub(tag: &str, model: &str, rev: &str) -> Result<(std::path::PathBuf, AppState), Error> {
        let root = std::env::temp_dir().join(format!("smhub-routes-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let eeprom = root.join("sys/bus/i2c/devices/1-0050");
        for d in ["bin", "etc/init.d", "run/openrc/started", "opt/smhub-services/flasher"] {
            std::fs::create_dir_all(root.join(d))?;
        }
        std::fs::create_dir_all(&eeprom)?;
        let mut e = vec![0u8; 46];
        e[0] = 1;
        e[1..=model.len()].copy_from_slice(model.as_bytes());
        e[32..32 + rev.len()].copy_from_slice(rev.as_bytes());
        std::fs::write(eeprom.join("eeprom"), e)?;
        std::fs::write(root.join("opt/smhub-services/flasher/radio-flash.py"), "")?;
        for (app, pid, port) in [("zigbee2mqtt", 121, "ttyS1"), ("otbr", 122, "ttyS2")] {
            std::fs::write(root.join("etc/init.d").join(app), "")?;
            std::fs::write(root.join("run/openrc/started").join(app), "")?;
            std::fs::create_dir_all(root.join("run/openrc/daemons").join(app))?;
            std::fs::write(root.join("run/openrc/daemons").join(app).join("001"), format!("pidfile=/run/{app}.pid\n"))?;
            std::fs::write(root.join(format!("run/{app}.pid")), pid.to_string())?;
            let fd = root.join(format!("proc/{pid}/fd"));
            std::fs::create_dir_all(&fd)?;
            std::fs::write(root.join(format!("proc/{pid}/stat")), format!("{pid} ({app}) S 1 1"))?;
            std::os::unix::fs::symlink(format!("/dev/{port}"), fd.join("3"))?;
        }
        let r = root.display();
        let bin = root.join("bin");
        for (name, body) in [
            ("rc-service", ""),
            ("gpioset", ""),
            ("gpioget", "echo 1"),
            ("python3", "echo '{\"step\":\"done\"}'"),
            ("curl", "case \"$*\" in *\" -o \"*) : ;; *) echo '[{\"rev\":\"7\",\"type\":\"0\",\"link\":\"https://example.com/7.hex\"}]' ;; esac"),
        ] {
            let note = if name == "curl" { String::new() } else { format!("echo \"{name} $*\" | cut -c1-45 >> {r}/calls\n") };
            crate::testing::script(&bin.join(name), &format!("#!/bin/sh\n{note}{body}\n"))?;
        }
        let up = smhub_store::Upgrade { zigbee_adapter: "zstack", rtos_key: "" };
        let store = smhub_store::Store::open(&root.join("backend.db"), &root.join("smhubd.db"), &up)?;
        let sys = Arc::new(smhub_sys::Sys::new(&root, Some(bin.as_path())));
        let hub = crate::state::Hub::new(sys, store, crate::state::Config { version: "test".into(), upload_dir: root.join("up") });
        Ok((root, hub))
    }

    /// The calls once the operation has ended, at most 30 seconds later.
    async fn calls(root: &std::path::Path, hub: &AppState, kind: &str) -> Vec<String> {
        for _ in 0..1500 {
            if !hub.running_op(kind) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let text = std::fs::read_to_string(root.join("calls")).unwrap_or_default();
        text.lines().map(|l| if l.starts_with("python3") { "flash".to_owned() } else { l.to_owned() }).collect()
    }

    /// On the Nano MR4 of revision 0.97 a flash of one radio takes the other into its bootloader:
    /// the other one's app stops too, both radios restart afterwards, and both apps run again.
    #[tokio::test]
    async fn a_flash_restarts_the_radio_on_the_same_reset_line() -> Result<(), Error> {
        let (root, hub) = hub("shared", "nanomr4", "0.97")?;
        let body = FlashBody { mode: "zigbee_coordinator".into(), version: "7".into(), ieee: None };
        assert!(radio_flash(State(Arc::clone(&hub)), Path(1), Json(body)).await.is_ok());
        assert!(hub.start_op("radio_flash", Some("2".into())).is_err(), "it would cut the running flash off");
        assert!(hub.start_op("radio_reset", Some("2".into())).is_err());
        assert_eq!(
            calls(&root, &hub, "radio_flash").await,
            [
                "rc-service zigbee2mqtt stop",
                "rc-service otbr stop",
                "flash",
                "gpioset -t 0 -c gpiochip2 12=1 11=0",
                "gpioset -t 0 -c gpiochip2 11=1",
                "rc-service zigbee2mqtt start",
                "rc-service otbr start",
            ]
        );
        assert!(hub.sys.radio_leftovers().is_empty(), "no app is left to start");
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    /// Every other board has a reset line for each radio: the other radio and its app are left alone.
    #[tokio::test]
    async fn a_flash_leaves_a_radio_with_its_own_reset_line_alone() -> Result<(), Error> {
        let (root, hub) = hub("own", "nanomr4", "1.03")?;
        let body = FlashBody { mode: "zigbee_coordinator".into(), version: "7".into(), ieee: None };
        assert!(radio_flash(State(Arc::clone(&hub)), Path(1), Json(body)).await.is_ok());
        assert!(hub.start_op("radio_reset", Some("2".into())).is_ok());
        assert_eq!(calls(&root, &hub, "radio_flash").await, ["rc-service zigbee2mqtt stop", "flash", "rc-service zigbee2mqtt start"]);
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    /// Restarting one radio restarts the other on the same line: both apps stop and start.
    #[tokio::test]
    async fn a_restart_stops_the_apps_of_both_radios() -> Result<(), Error> {
        let (root, hub) = hub("restart", "nanomr4", "0.97")?;
        assert!(radio_reset(State(Arc::clone(&hub)), Path(2)).await.is_ok());
        assert_eq!(
            calls(&root, &hub, "radio_reset").await,
            [
                "rc-service otbr stop",
                "rc-service zigbee2mqtt stop",
                "gpioset -t 0 -c gpiochip2 12=1 11=0",
                "gpioset -t 0 -c gpiochip2 11=1",
                "gpioget --numeric -c gpiochip2 11",
                "gpioget --numeric -c gpiochip2 12",
                "rc-service otbr start",
                "rc-service zigbee2mqtt start",
            ]
        );
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }
}
