use std::collections::{HashMap, VecDeque};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, ensure};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64_STD;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use url::Url;

use crate::bots::asks::{self, AskStatus};
use crate::bots::deliver::{
    MAX_FETCH_BYTES, build_pinned_client, notify_owner, read_capped, validate_public_https_url, verify_event_callback,
};
use crate::bots::link;
use crate::bots::own;
use crate::bots::presets;
use crate::bots::questions;
use crate::bots::setup::detect_tailscale_host;
use crate::bots::store::{
    BotRecord, BotRequest, BotsConfig, EventSubscription, OAuthClient, OAuthState, OAuthTokenRecord, PendingAuth,
    RequestStatus, authenticate_bearer, canonical_json, consume_pairing_code, ct_eq_str, decode_whsec,
    ensure_bot_session, load_config, load_oauth, load_queue, now_secs, random_token, read_bot_transcript,
    sha256_b64url, sha256_hex, update_config, update_oauth, update_queue, update_subscriptions, visible_text,
};
use crate::bots::wait;

pub const MAX_BODY_BYTES: usize = 64 * 1024;
const MAX_MESSAGE_BYTES: usize = 32 * 1024;
const BOT_RATE_LIMIT: usize = 60;
const META_LIMITS: Limits = Limits { class: "meta", per_client: 60, total: 240 };
const MCP_LIMITS: Limits = Limits { class: "mcp", per_client: 60, total: 240 };
const REGISTER_LIMITS: Limits = Limits { class: "register", per_client: 25, total: 40 };
const AUTHORIZE_LIMITS: Limits = Limits { class: "authorize", per_client: 25, total: 40 };
const APPROVE_LIMITS: Limits = Limits { class: "approve", per_client: 25, total: 120 };
const WAIT_LIMITS: Limits = Limits { class: "wait", per_client: 90, total: 360 };
const ASKED_WINDOW: u64 = 15 * 60;
const TOKEN_LIMITS: Limits = Limits { class: "token", per_client: 25, total: 120 };
const CIMD_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_CLIENT_NAME_CHARS: usize = 100;
const MAX_REDIRECT_URI_BYTES: usize = 2048;
const MAX_AUTHORIZE_QUERY_BYTES: usize = 8 * 1024;
const RATE_WINDOW: Duration = Duration::from_secs(60);
const ACCESS_TOKEN_TTL: u64 = 3600;
const AUTH_CODE_TTL: u64 = 600;
const SUB_TTL: u64 = 24 * 3600;
const NOTIFY_WINDOW: Duration = Duration::from_secs(300);

struct Limits {
    class: &'static str,
    per_client: usize,
    total: usize,
}

struct RateLimiter {
    buckets: Mutex<HashMap<String, VecDeque<Instant>>>,
}

impl RateLimiter {
    fn new() -> Self {
        Self { buckets: Mutex::new(HashMap::new()) }
    }

    fn check(&self, wanted: &[(String, usize)]) -> bool {
        let now = Instant::now();
        let mut map = self.buckets.lock().unwrap_or_else(|p| p.into_inner());
        map.retain(|_, q| {
            while q.front().is_some_and(|t| now.duration_since(*t) >= RATE_WINDOW) {
                q.pop_front();
            }
            !q.is_empty()
        });
        if wanted.iter().any(|(key, max)| map.get(key).is_some_and(|q| q.len() >= *max)) {
            return false;
        }
        for (key, _) in wanted {
            map.entry(key.clone()).or_default().push_back(now);
        }
        true
    }
}

struct ServerState {
    home: PathBuf,
    port: u16,
    public_url_override: Option<String>,
    tailscale_host: Option<String>,
    limiter: RateLimiter,
    notified: Mutex<HashMap<String, Instant>>,
}

impl ServerState {
    fn allowed_hosts(&self, cfg: &BotsConfig) -> Vec<String> {
        let mut hosts = vec![
            "127.0.0.1".to_string(),
            format!("127.0.0.1:{}", self.port),
            "localhost".to_string(),
            format!("localhost:{}", self.port),
            "[::1]".to_string(),
            format!("[::1]:{}", self.port),
        ];
        if let Some(u) = self.public_url_override.as_deref().or(cfg.address())
            && let Ok(parsed) = Url::parse(u)
            && let Some(h) = parsed.host_str()
        {
            hosts.push(h.to_ascii_lowercase());
            if let Some(p) = parsed.port() {
                hosts.push(format!("{}:{p}", h.to_ascii_lowercase()));
            }
        }
        if let Some(ts) = &self.tailscale_host {
            hosts.push(ts.to_ascii_lowercase());
        }
        for h in &cfg.allowed_hosts {
            let clean = h.trim().to_ascii_lowercase();
            if !clean.is_empty() {
                hosts.push(clean);
            }
        }
        hosts
    }

    #[allow(clippy::result_large_err)]
    fn validate_host_and_origin(&self, cfg: &BotsConfig, headers: &HeaderMap) -> Result<(), Response> {
        let allowed = self.allowed_hosts(cfg);
        if let Some(host_val) = headers.get(header::HOST) {
            let host = host_val.to_str().unwrap_or("").trim().to_ascii_lowercase();
            if host.is_empty() || !allowed.iter().any(|a| a == &host) {
                return Err(text_error(StatusCode::FORBIDDEN, "forbidden host header"));
            }
        }
        if let Some(origin_val) = headers.get(header::ORIGIN) {
            let origin = origin_val.to_str().unwrap_or("").trim();
            if !is_allowed_origin(origin, &allowed) {
                return Err(text_error(StatusCode::FORBIDDEN, "forbidden origin header"));
            }
        }
        Ok(())
    }

    fn public_origin(&self, cfg: &BotsConfig, headers: &HeaderMap) -> String {
        let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or_default();
        let here = ["127.0.0.1:", "localhost:", "[::1]:"].iter().any(|h| host.starts_with(h));
        let passed_on = ["x-forwarded-for", "x-forwarded-host", "x-forwarded-proto"];
        if here
            && self.public_url_override.is_none()
            && cfg.own_address().is_none()
            && !passed_on.iter().any(|h| headers.contains_key(*h))
        {
            return format!("http://{host}");
        }
        if let Some(u) = self.public_url_override.as_deref().or(cfg.address()) {
            let trimmed = u.trim().trim_end_matches('/');
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        if let Some(host) = headers.get(header::HOST).and_then(|h| h.to_str().ok()).map(str::trim)
            && !host.is_empty()
        {
            let lower = host.to_ascii_lowercase();
            let is_local =
                lower.starts_with("127.0.0.1") || lower.starts_with("localhost") || lower.starts_with("[::1]");
            let proto = headers
                .get("x-forwarded-proto")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_else(|| if is_local { "http".into() } else { "https".into() });
            return format!("{proto}://{host}");
        }
        if let Some(ts) = &self.tailscale_host {
            return format!("https://{ts}");
        }
        format!("http://127.0.0.1:{}", self.port)
    }

    fn tell_owner(&self, key: &str, text: String) {
        let mut sent = self.notified.lock().unwrap_or_else(|p| p.into_inner());
        if sent.get(key).is_some_and(|at| at.elapsed() < NOTIFY_WINDOW) {
            return;
        }
        sent.insert(key.to_string(), Instant::now());
        notify_owner(&self.home, text);
    }

    fn allow_unauthenticated(&self, headers: &HeaderMap, limits: &Limits) -> bool {
        let client = headers
            .get_all("x-forwarded-for")
            .iter()
            .next_back()
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.rsplit(',').next())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("local");
        self.limiter.check(&[
            (format!("{}:all", limits.class), limits.total),
            (format!("{}:client:{client}", limits.class), limits.per_client),
        ])
    }

    fn refuse_unauthorized(&self, headers: &HeaderMap, origin: &str) -> Response {
        if self.allow_unauthenticated(headers, &MCP_LIMITS) { unauthorized_mcp(origin) } else { rate_limited() }
    }
}

fn is_allowed_origin(origin: &str, allowed_hosts: &[String]) -> bool {
    let Ok(url) = Url::parse(origin) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let lower = host.to_ascii_lowercase();
    let host_port = match url.port() {
        Some(p) => format!("{lower}:{p}"),
        None => lower.clone(),
    };
    if matches!(url.scheme(), "http" | "https") && matches!(lower.as_str(), "127.0.0.1" | "localhost" | "[::1]" | "::1")
    {
        return allowed_hosts.iter().any(|h| h == &host_port);
    }
    if url.scheme() == "https" {
        return allowed_hosts.iter().any(|h| h == &lower || h == &host_port);
    }
    false
}

fn text_error(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({"error": msg}))).into_response()
}

fn rate_limited() -> Response {
    let mut resp = (StatusCode::TOO_MANY_REQUESTS, Json(json!({"error": "rate limit exceeded"}))).into_response();
    resp.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
    resp
}

#[allow(clippy::result_large_err)]
fn check_content_length(headers: &HeaderMap) -> Result<(), Response> {
    if let Some(len) =
        headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|s| s.parse::<usize>().ok())
        && len > MAX_BODY_BYTES
    {
        return Err(text_error(StatusCode::PAYLOAD_TOO_LARGE, "request body exceeds 64 KiB limit"));
    }
    Ok(())
}

pub async fn serve(home: PathBuf, port: u16, public_url: Option<String>) -> anyhow::Result<()> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    for bot in load_config(&home)?.bots.values() {
        ensure_bot_session(&home, &bot.session_id, &bot.display_name)?;
    }
    let at_home = home.clone();
    let tunnel_home = public_url.is_none().then(|| home.clone());
    let state = Arc::new(ServerState {
        home,
        port,
        public_url_override: public_url.map(|u| u.trim().trim_end_matches('/').to_string()),
        tailscale_host: detect_tailscale_host(),
        limiter: RateLimiter::new(),
        notified: Mutex::new(HashMap::new()),
    });

    let app = Router::new()
        .route("/health", get(health))
        .route("/.well-known/oauth-protected-resource", get(protected_resource_meta))
        .route("/.well-known/oauth-protected-resource/{*rest}", get(protected_resource_meta_path))
        .route("/.well-known/oauth-authorization-server", get(auth_server_meta))
        .route("/.well-known/openid-configuration", get(auth_server_meta))
        .route("/oauth/register", post(oauth_register))
        .route("/oauth/authorize", get(oauth_authorize_get).post(oauth_authorize_post))
        .route("/oauth/wait", get(oauth_wait))
        .route("/oauth/token", post(oauth_token))
        .route("/mcp", post(mcp_post).get(mcp_get).delete(mcp_delete))
        .route("/mcp/check", get(mcp_check))
        .route("/bots/{name}/mcp", post(mcp_post_named).get(mcp_get).delete(mcp_delete))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(addr).await.with_context(|| format!("bind {addr}"))?;
    eprintln!("gray bots MCP server listening on http://{addr}/mcp (127.0.0.1 only)");
    let waking = crate::bots::wake::keep(at_home);
    let address = async {
        match tunnel_home {
            Some(home) => crate::bots::tunnel::keep(home, port).await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        served = async { axum::serve(listener, app).await } => served.context("serve bots HTTP server"),
        () = address => Ok(()),
        () = waking => Ok(()),
        () = asked_to_stop() => Ok(()),
    }
}

async fn asked_to_stop() {
    #[cfg(unix)]
    if let Ok(mut ended) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        tokio::select! {
            _ = ended.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}

async fn health(State(st): State<Arc<ServerState>>, headers: HeaderMap) -> Response {
    let cfg = load_config(&st.home).unwrap_or_default();
    if let Err(r) = st.validate_host_and_origin(&cfg, &headers) {
        return r;
    }
    if !st.allow_unauthenticated(&headers, &META_LIMITS) {
        return rate_limited();
    }
    Json(json!({"ok": true, "bind": format!("127.0.0.1:{}", st.port), "bots": cfg.bots.len()})).into_response()
}

async fn protected_resource_meta(State(st): State<Arc<ServerState>>, headers: HeaderMap) -> Response {
    build_protected_resource_meta(&st, &headers, "/mcp")
}

async fn protected_resource_meta_path(
    State(st): State<Arc<ServerState>>,
    Path(rest): Path<String>,
    headers: HeaderMap,
) -> Response {
    let suffix = format!("/{}", rest.trim_start_matches('/'));
    build_protected_resource_meta(&st, &headers, &suffix)
}

fn build_protected_resource_meta(st: &ServerState, headers: &HeaderMap, path: &str) -> Response {
    let cfg = load_config(&st.home).unwrap_or_default();
    if let Err(r) = st.validate_host_and_origin(&cfg, headers) {
        return r;
    }
    if !st.allow_unauthenticated(headers, &META_LIMITS) {
        return rate_limited();
    }
    let origin = st.public_origin(&cfg, headers);
    Json(json!({
        "resource": format!("{origin}{path}"),
        "authorization_servers": [origin],
        "scopes_supported": ["bot:chat", "offline_access"],
        "bearer_methods_supported": ["header"],
    }))
    .into_response()
}

async fn auth_server_meta(State(st): State<Arc<ServerState>>, headers: HeaderMap) -> Response {
    let cfg = load_config(&st.home).unwrap_or_default();
    if let Err(r) = st.validate_host_and_origin(&cfg, &headers) {
        return r;
    }
    if !st.allow_unauthenticated(&headers, &META_LIMITS) {
        return rate_limited();
    }
    let origin = st.public_origin(&cfg, &headers);
    Json(json!({
        "issuer": origin,
        "authorization_endpoint": format!("{origin}/oauth/authorize"),
        "token_endpoint": format!("{origin}/oauth/token"),
        "registration_endpoint": format!("{origin}/oauth/register"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none", "client_secret_post", "client_secret_basic"],
        "scopes_supported": ["bot:chat", "offline_access"],
        "client_id_metadata_document_supported": true,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct RegisterReq {
    #[serde(default)]
    client_name: Option<String>,
    #[serde(default)]
    redirect_uris: Vec<String>,
    #[serde(default)]
    token_endpoint_auth_method: Option<String>,
}

async fn oauth_register(State(st): State<Arc<ServerState>>, headers: HeaderMap, body: Bytes) -> Response {
    let cfg = load_config(&st.home).unwrap_or_default();
    if let Err(r) = st.validate_host_and_origin(&cfg, &headers) {
        return r;
    }
    if let Err(r) = check_content_length(&headers) {
        return r;
    }
    if body.len() > MAX_BODY_BYTES {
        return text_error(StatusCode::PAYLOAD_TOO_LARGE, "request body exceeds 64 KiB limit");
    }
    if !st.allow_unauthenticated(&headers, &REGISTER_LIMITS) {
        return rate_limited();
    }
    let Ok(req) = serde_json::from_slice::<RegisterReq>(&body) else {
        return text_error(StatusCode::BAD_REQUEST, "invalid registration JSON");
    };
    if req.redirect_uris.is_empty() || req.redirect_uris.len() > 16 {
        return text_error(StatusCode::BAD_REQUEST, "redirect_uris must have 1..=16 entries");
    }
    for uri in &req.redirect_uris {
        if uri.len() > MAX_REDIRECT_URI_BYTES || !is_valid_redirect_uri(uri) {
            return text_error(StatusCode::BAD_REQUEST, "invalid redirect_uri; must be https or loopback http");
        }
    }
    let auth_method = req.token_endpoint_auth_method.unwrap_or_else(|| "none".into());
    if !matches!(auth_method.as_str(), "none" | "client_secret_post" | "client_secret_basic") {
        return text_error(StatusCode::BAD_REQUEST, "unsupported token_endpoint_auth_method");
    }
    let Ok(client_id) = random_token("dcr_", 16) else {
        return text_error(StatusCode::INTERNAL_SERVER_ERROR, "random error");
    };
    let raw_secret = if auth_method == "none" {
        None
    } else {
        match random_token("dcs_", 24) {
            Ok(s) => Some(s),
            Err(_) => return text_error(StatusCode::INTERNAL_SERVER_ERROR, "random error"),
        }
    };
    let client = OAuthClient {
        client_id: client_id.clone(),
        client_secret_hash: raw_secret.as_deref().map(sha256_hex),
        client_name: req.client_name.as_deref().map(short_name),
        redirect_uris: req.redirect_uris.clone(),
        token_endpoint_auth_method: auth_method.clone(),
        created_at: now_secs(),
    };
    match update_oauth(&st.home, |oauth| Ok(oauth.add_client(&cfg, client))) {
        Ok(true) => {}
        Ok(false) => return text_error(StatusCode::SERVICE_UNAVAILABLE, "too many registered clients"),
        Err(e) => return text_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
    let mut out = json!({
        "client_id": client_id,
        "client_id_issued_at": now_secs(),
        "redirect_uris": req.redirect_uris,
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": auth_method,
    });
    if let Some(name) = req.client_name {
        out["client_name"] = Value::String(name);
    }
    if let Some(sec) = raw_secret {
        out["client_secret"] = Value::String(sec);
        out["client_secret_expires_at"] = json!(0);
    }
    (StatusCode::CREATED, Json(out)).into_response()
}

fn short_name(raw: &str) -> String {
    raw.chars().take(MAX_CLIENT_NAME_CHARS).collect()
}

async fn fetch_client_metadata(client_id: &str) -> anyhow::Result<Value> {
    let (url, host, addr) = validate_public_https_url(client_id).await?;
    let resp = build_pinned_client(&host, addr)?.get(url).send().await.context("fetch CIMD metadata")?;
    ensure!(resp.status().is_success(), "CIMD document returned HTTP {}", resp.status());
    let bytes = read_capped(resp, MAX_FETCH_BYTES).await.context("read CIMD body")?;
    serde_json::from_slice(&bytes).context("parse CIMD JSON")
}

fn is_valid_redirect_uri(raw: &str) -> bool {
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    if url.fragment().is_some() {
        return false;
    }
    match url.scheme() {
        "https" => url.host_str().is_some(),
        "http" => matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")),
        _ => false,
    }
}

async fn resolve_oauth_client(
    cfg: &BotsConfig,
    oauth: &OAuthState,
    client_id: &str,
    redirect_uri: &str,
) -> anyhow::Result<(Option<String>, Option<String>)> {
    ensure!(is_valid_redirect_uri(redirect_uri), "invalid redirect_uri");
    if let Some(c) = oauth.clients.get(client_id) {
        ensure!(c.redirect_uris.iter().any(|u| u == redirect_uri), "redirect_uri not registered for client");
        return Ok((c.client_name.clone(), None));
    }
    if let Some(bot) = cfg.bots.values().find(|b| b.oauth_client_id == client_id) {
        ensure!(is_allowed_predefined_redirect(redirect_uri), "redirect_uri not allowed for predefined client");
        return Ok((Some(bot.display_name.clone()), Some(bot.name.clone())));
    }
    if client_id.starts_with("https://") {
        let doc = tokio::time::timeout(CIMD_TIMEOUT, fetch_client_metadata(client_id))
            .await
            .map_err(|_| anyhow!("CIMD fetch timed out after {}s", CIMD_TIMEOUT.as_secs()))??;
        let doc_id = doc.get("client_id").and_then(Value::as_str).unwrap_or("");
        ensure!(doc_id == client_id, "CIMD client_id mismatch");
        let uris =
            doc.get("redirect_uris").and_then(Value::as_array).ok_or_else(|| anyhow!("CIMD missing redirect_uris"))?;
        ensure!(uris.iter().filter_map(Value::as_str).any(|u| u == redirect_uri), "redirect_uri not listed in CIMD");
        let name = doc.get("client_name").and_then(Value::as_str).map(short_name);
        return Ok((name, None));
    }
    Err(anyhow!("unknown client_id"))
}

fn is_allowed_predefined_redirect(raw: &str) -> bool {
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    let Some(host) = url.host_str().map(|h| h.to_ascii_lowercase()) else {
        return false;
    };
    if url.scheme() == "http" {
        return matches!(host.as_str(), "127.0.0.1" | "localhost" | "[::1]");
    }
    if url.scheme() != "https" {
        return false;
    }
    matches!(
        host.as_str(),
        "chatgpt.com" | "chat.openai.com" | "claude.ai" | "grok.com" | "x.com" | "cursor.com" | "api.cursor.com"
    ) || host.ends_with(".openai.com")
        || host.ends_with(".chatgpt.com")
        || host.ends_with(".claude.ai")
        || host.ends_with(".anthropic.com")
        || host.ends_with(".grok.com")
        || host.ends_with(".cursor.com")
}

#[derive(Deserialize)]
struct AuthorizeQuery {
    response_type: Option<String>,
    client_id: Option<String>,
    redirect_uri: Option<String>,
    state: Option<String>,
    scope: Option<String>,
    resource: Option<String>,
    code_challenge: Option<String>,
    code_challenge_method: Option<String>,
    bot: Option<String>,
}

async fn oauth_authorize_get(
    State(st): State<Arc<ServerState>>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    Query(q): Query<AuthorizeQuery>,
) -> Response {
    let cfg = load_config(&st.home).unwrap_or_default();
    if let Err(r) = st.validate_host_and_origin(&cfg, &headers) {
        return r;
    }
    if !st.allow_unauthenticated(&headers, &AUTHORIZE_LIMITS) {
        return rate_limited();
    }
    if uri.query().is_some_and(|raw| raw.len() > MAX_AUTHORIZE_QUERY_BYTES) {
        return text_error(StatusCode::URI_TOO_LONG, "authorization request is too long");
    }
    if q.response_type.as_deref() != Some("code") {
        return text_error(StatusCode::BAD_REQUEST, "response_type must be code");
    }
    let Some(client_id) = q.client_id.filter(|s| !s.is_empty()) else {
        return text_error(StatusCode::BAD_REQUEST, "missing client_id");
    };
    let Some(redirect_uri) = q.redirect_uri.filter(|s| !s.is_empty()) else {
        return text_error(StatusCode::BAD_REQUEST, "missing redirect_uri");
    };
    let Some(code_challenge) = q.code_challenge.filter(|s| !s.is_empty()) else {
        return text_error(StatusCode::BAD_REQUEST, "missing code_challenge (PKCE required)");
    };
    let method = q.code_challenge_method.unwrap_or_default();
    if method != "S256" {
        return text_error(StatusCode::BAD_REQUEST, "code_challenge_method must be S256");
    }
    let oauth_snapshot = load_oauth(&st.home).unwrap_or_default();
    let (client_label, predefined_bot) =
        match resolve_oauth_client(&cfg, &oauth_snapshot, &client_id, &redirect_uri).await {
            Ok(v) => v,
            Err(e) => return text_error(StatusCode::BAD_REQUEST, &format!("{e:#}")),
        };
    if cfg.bots.is_empty() {
        return text_error(StatusCode::BAD_REQUEST, "no bots registered; run `gray bots add <name>` first");
    }
    let Ok(auth_id) = random_token("auth_", 12) else {
        return text_error(StatusCode::INTERNAL_SERVER_ERROR, "random error");
    };
    let now = now_secs();
    let scope = q.scope.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "bot:chat offline_access".into());
    let bot_hint = predefined_bot
        .or_else(|| q.bot.filter(|b| cfg.bots.contains_key(b)))
        .or_else(|| signing_in(&st.home, &cfg, &redirect_uri, now));
    let pending = PendingAuth {
        id: auth_id,
        client_id: client_id.clone(),
        client_name: client_label,
        redirect_uri,
        state: q.state,
        scope,
        resource: q.resource,
        code_challenge,
        code_challenge_method: method,
        bot_hint,
        approved_bot: None,
        code_hash: None,
        denied: false,
        used: false,
        created_at: now,
        expires_at: now + AUTH_CODE_TTL,
    };
    let wait = format!("/oauth/wait?auth_id={}", pending.id);
    let waiting = pending.bot_hint.as_ref().and_then(|name| cfg.bots.get(name));
    let notice = waiting.map_or_else(|| "A bot".to_string(), |b| b.display_name.clone());
    match update_oauth(&st.home, |oauth| Ok(oauth.add_pending(pending))) {
        Ok(true) => {}
        Ok(false) => return text_error(StatusCode::SERVICE_UNAVAILABLE, "too many pending authorizations"),
        Err(e) => return text_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
    st.tell_owner(
        &format!("sign-in {notice}"),
        format!("{notice} wants to connect to Gray. Press Allow on the Bots page if you just started this."),
    );
    Redirect::to(&wait).into_response()
}

fn signing_in(home: &std::path::Path, cfg: &BotsConfig, redirect_uri: &str, now: u64) -> Option<String> {
    let host = Url::parse(redirect_uri).ok()?.host_str()?.to_ascii_lowercase();
    let from_host = |b: &&BotRecord| presets::of(home, b).is_some_and(|p| p.signs_in_from(&host));
    let latest = |bots: Vec<&BotRecord>| bots.into_iter().max_by_key(|b| b.asked_at).map(|b| b.name.clone());
    latest(cfg.bots.values().filter(from_host).collect()).or_else(|| {
        let recent = |b: &&BotRecord| b.asked_at.is_some_and(|at| at + ASKED_WINDOW > now);
        latest(cfg.bots.values().filter(recent).collect())
    })
}

#[derive(Deserialize)]
struct WaitQuery {
    auth_id: String,
    code: Option<String>,
}

async fn oauth_wait(State(st): State<Arc<ServerState>>, headers: HeaderMap, Query(q): Query<WaitQuery>) -> Response {
    let cfg = load_config(&st.home).unwrap_or_default();
    if let Err(r) = st.validate_host_and_origin(&cfg, &headers) {
        return r;
    }
    if !st.allow_unauthenticated(&headers, &WAIT_LIMITS) {
        return rate_limited();
    }
    let oauth = load_oauth(&st.home).unwrap_or_default();
    let pending = oauth.pending.get(&q.auth_id).filter(|p| !p.used && p.expires_at > now_secs());
    let Some(pending) = pending else {
        return sign_in_page(
            "",
            "<h2>This sign-in has ended</h2><p>Go back to your assistant and press Connect again.</p>",
        );
    };
    if pending.denied || pending.approved_bot.is_some() {
        let form = AuthorizeForm {
            auth_id: q.auth_id,
            bot: String::new(),
            pairing_code: String::new(),
            decision: String::new(),
        };
        return update_config(&st.home, |cfg| {
            update_oauth(&st.home, |oauth| Ok(decide_authorization(form, cfg, oauth)))
        })
        .unwrap_or_else(|e| text_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()));
    }
    if q.code.is_some() {
        return authorize_page(StatusCode::OK, pending, &cfg, pending.bot_hint.as_deref(), None);
    }
    let who = pending.bot_hint.as_ref().and_then(|name| cfg.bots.get(name));
    let who = who.map_or_else(|| "This assistant".to_string(), |b| b.display_name.clone());
    sign_in_page(
        "<meta http-equiv=\"refresh\" content=\"2\">",
        &format!(
            "<h2>Press Allow in Gray</h2>\
             <p>{} wants to connect. Open the Bots page in Gray on your computer, check that it shows this number, and press Allow.</p>\
             <p style=\"font-size:44px;letter-spacing:6px;margin:24px 0\"><strong>{}</strong></p>\
             <p style=\"color:#555\">This page continues by itself.</p>\
             <p style=\"font-size:13px\"><a style=\"color:#555\" href=\"/oauth/wait?auth_id={}&amp;code=1\">Use a pairing code instead</a></p>",
            html_escape(&visible_text(&who)),
            pending.number(),
            html_escape(&pending.id),
        ),
    )
}

fn sign_in_page(head: &str, body: &str) -> Response {
    let html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\">{head}<title>Connect to Gray</title></head>\
         <body style=\"font-family:system-ui,sans-serif;max-width:520px;margin:48px auto;padding:0 16px;color:#111;background:#fff\">{body}</body></html>"
    );
    let mut resp = Html(html).into_response();
    let headers = resp.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    resp
}

#[derive(Deserialize)]
struct AuthorizeForm {
    auth_id: String,
    bot: String,
    #[serde(default)]
    pairing_code: String,
    #[serde(default)]
    decision: String,
}

async fn oauth_authorize_post(
    State(st): State<Arc<ServerState>>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<AuthorizeForm>,
) -> Response {
    let cfg = load_config(&st.home).unwrap_or_default();
    if let Err(r) = st.validate_host_and_origin(&cfg, &headers) {
        return r;
    }
    if !st.allow_unauthenticated(&headers, &APPROVE_LIMITS) {
        return rate_limited();
    }
    update_config(&st.home, |cfg| update_oauth(&st.home, |oauth| Ok(decide_authorization(form, cfg, oauth))))
        .unwrap_or_else(|e| text_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))
}

fn decide_authorization(form: AuthorizeForm, cfg: &mut BotsConfig, oauth: &mut OAuthState) -> Response {
    let now = now_secs();
    let Some(pending) = oauth.pending.get_mut(&form.auth_id) else {
        return text_error(StatusCode::BAD_REQUEST, "authorization request expired or unknown");
    };
    if pending.expires_at <= now || pending.used {
        return text_error(StatusCode::BAD_REQUEST, "authorization request expired");
    }
    if form.decision == "deny" || pending.denied {
        pending.denied = true;
        pending.used = true;
        let redir = append_query(
            &pending.redirect_uri,
            &[("error", "access_denied"), ("state", pending.state.as_deref().unwrap_or(""))],
        );
        return Redirect::to(&redir).into_response();
    }
    let target_bot_name = pending.approved_bot.clone().unwrap_or_else(|| form.bot.clone());
    let Some(bot) = cfg.bots.get_mut(&target_bot_name) else {
        return text_error(StatusCode::BAD_REQUEST, "selected bot does not exist");
    };
    if pending.approved_bot.is_none() && !consume_pairing_code(bot, &form.pairing_code, now) {
        let why = format!(
            "That pairing code is wrong, already used or expired. Run `gray bots pair {target_bot_name}` for a fresh one, or approve locally with `gray bots approve-auth` or the Bots desktop page."
        );
        return authorize_page(StatusCode::UNAUTHORIZED, pending, cfg, Some(&target_bot_name), Some(&why));
    }
    let Ok(code) = random_token("ac_", 24) else {
        return text_error(StatusCode::INTERNAL_SERVER_ERROR, "random error");
    };
    pending.approved_bot = Some(target_bot_name);
    pending.code_hash = Some(sha256_hex(&code));
    let mut params = vec![("code", code.as_str())];
    let state_val = pending.state.clone();
    if let Some(s) = state_val.as_deref() {
        params.push(("state", s));
    }
    let redir = append_query(&pending.redirect_uri, &params);
    Redirect::to(&redir).into_response()
}

fn append_query(base: &str, params: &[(&str, &str)]) -> String {
    match Url::parse(base) {
        Ok(mut u) => {
            {
                let mut pairs = u.query_pairs_mut();
                for (k, v) in params {
                    if !v.is_empty() {
                        pairs.append_pair(k, v);
                    }
                }
            }
            u.into()
        }
        Err(_) => base.to_string(),
    }
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

fn authorize_page(
    status: StatusCode,
    pending: &PendingAuth,
    cfg: &BotsConfig,
    selected_bot: Option<&str>,
    error_msg: Option<&str>,
) -> Response {
    let Ok(redirect) = Url::parse(&pending.redirect_uri) else {
        return text_error(StatusCode::BAD_REQUEST, "invalid redirect_uri");
    };
    let origin = redirect.origin().ascii_serialization();
    let policy = format!("default-src 'none'; style-src 'unsafe-inline'; form-action 'self' {origin}");
    let Ok(policy) = HeaderValue::from_str(&policy) else {
        return text_error(StatusCode::BAD_REQUEST, "invalid redirect_uri");
    };
    let html = render_authorize_html(pending, &origin, cfg, selected_bot, error_msg);
    let mut resp = (status, Html(html)).into_response();
    resp.headers_mut().insert(header::CONTENT_SECURITY_POLICY, policy);
    resp
}

fn render_authorize_html(
    pending: &PendingAuth,
    redirect_origin: &str,
    cfg: &BotsConfig,
    selected_bot: Option<&str>,
    error_msg: Option<&str>,
) -> String {
    let mut options = String::new();
    for bot in cfg.bots.values() {
        let sel = if selected_bot == Some(bot.name.as_str()) { " selected" } else { "" };
        options.push_str(&format!(
            "<option value=\"{}\"{}>{} ({})</option>",
            html_escape(&bot.name),
            sel,
            html_escape(&bot.display_name),
            html_escape(&bot.name)
        ));
    }
    let err = error_msg
        .map(|e| {
            format!(
                "<p style=\"color:#b91c1c;background:#fee2e2;padding:10px;border-radius:6px\">{}</p>",
                html_escape(e)
            )
        })
        .unwrap_or_default();
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Approve Gray Bot Access</title></head>\
         <body style=\"font-family:system-ui,sans-serif;max-width:520px;margin:48px auto;padding:0 16px;color:#111\">\
         <h2>Approve connection to Gray</h2>\
         <p>Client <strong>{}</strong> requests scoped bot access (<code>{}</code>). It chose that name itself; approving sends you back to <strong>{}</strong>.</p>\
         <p>This bot will only be able to leave messages and read replies in its own Gray conversation.</p>\
         {err}\
         <form method=\"post\" action=\"/oauth/authorize\">\
         <input type=\"hidden\" name=\"auth_id\" value=\"{}\">\
         <label style=\"display:block;margin:12px 0 4px\">Bot conversation</label>\
         <select name=\"bot\" style=\"width:100%;padding:8px\">{options}</select>\
         <label style=\"display:block;margin:12px 0 4px\">Pairing code (from <code>gray bots pair</code>; works once)</label>\
         <input type=\"password\" name=\"pairing_code\" placeholder=\"pair_...\" style=\"width:100%;padding:8px;box-sizing:border-box\">\
         <p style=\"font-size:13px;color:#555\">Or approve locally on your computer with <code>gray bots approve-auth {}</code> or the Desktop Bots page, then click Approve without a code.</p>\
         <div style=\"margin-top:16px;display:flex;gap:8px\">\
         <button type=\"submit\" name=\"decision\" value=\"approve\" style=\"padding:10px 16px;background:#111;color:#fff;border:0;border-radius:6px;cursor:pointer\">Approve</button>\
         <button type=\"submit\" name=\"decision\" value=\"deny\" style=\"padding:10px 16px;background:#e5e7eb;color:#111;border:0;border-radius:6px;cursor:pointer\">Deny</button>\
         </div></form></body></html>",
        html_escape(&visible_text(pending.client_name.as_deref().unwrap_or(&pending.client_id))),
        html_escape(&visible_text(&pending.scope)),
        html_escape(redirect_origin),
        html_escape(&pending.id),
        html_escape(&pending.id),
    )
}

#[derive(Deserialize, Default)]
struct TokenParams {
    grant_type: Option<String>,
    code: Option<String>,
    redirect_uri: Option<String>,
    client_id: Option<String>,
    client_secret: Option<String>,
    code_verifier: Option<String>,
    refresh_token: Option<String>,
    resource: Option<String>,
}

fn extract_basic_client(headers: &HeaderMap) -> Option<(String, String)> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let b64 = raw.strip_prefix("Basic ")?;
    let bytes = B64_STD.decode(b64.trim()).ok()?;
    let s = String::from_utf8(bytes).ok()?;
    let (id, sec) = s.split_once(':')?;
    Some((id.to_string(), sec.to_string()))
}

async fn oauth_token(State(st): State<Arc<ServerState>>, headers: HeaderMap, body: Bytes) -> Response {
    let cfg = load_config(&st.home).unwrap_or_default();
    if let Err(r) = st.validate_host_and_origin(&cfg, &headers) {
        return r;
    }
    if body.len() > MAX_BODY_BYTES {
        return text_error(StatusCode::PAYLOAD_TOO_LARGE, "request body exceeds 64 KiB limit");
    }
    if !st.allow_unauthenticated(&headers, &TOKEN_LIMITS) {
        return rate_limited();
    }
    let mut params: TokenParams = match serde_json::from_slice(&body) {
        Ok(p) => p,
        Err(_) => match serde_urlencoded::from_bytes(&body) {
            Ok(p) => p,
            Err(_) => return oauth_error("invalid_request", "could not parse token request body"),
        },
    };
    if let Some((basic_id, basic_sec)) = extract_basic_client(&headers) {
        if params.client_id.is_none() {
            params.client_id = Some(basic_id);
        }
        if params.client_secret.is_none() {
            params.client_secret = Some(basic_sec);
        }
    }
    update_config(&st.home, |cfg| update_oauth(&st.home, |oauth| Ok(issue_token(params, cfg, oauth))))
        .unwrap_or_else(|e| oauth_error("server_error", &e.to_string()))
}

fn issue_token(params: TokenParams, cfg: &mut BotsConfig, oauth: &mut OAuthState) -> Response {
    let now = now_secs();
    match params.grant_type.as_deref() {
        Some("authorization_code") => {
            let Some(code) = params.code.as_deref().filter(|s| !s.is_empty()) else {
                return oauth_error("invalid_request", "missing code");
            };
            let Some(verifier) = params.code_verifier.as_deref().filter(|s| !s.is_empty()) else {
                return oauth_error("invalid_request", "missing code_verifier");
            };
            let code_digest = sha256_hex(code);
            let mut matched_id: Option<String> = None;
            for (pid, p) in &oauth.pending {
                if let Some(ch) = &p.code_hash
                    && ct_eq_str(ch, &code_digest)
                    && matched_id.is_none()
                {
                    matched_id = Some(pid.clone());
                }
            }
            let Some(pid) = matched_id else {
                return oauth_error("invalid_grant", "unknown authorization code");
            };
            let Some(pending) = oauth.pending.get_mut(&pid) else {
                return oauth_error("invalid_grant", "unknown authorization code");
            };
            if pending.used || pending.denied || pending.expires_at <= now {
                return oauth_error("invalid_grant", "authorization code expired or already used");
            }
            if let Some(cid) = params.client_id.as_deref()
                && cid != pending.client_id
            {
                return oauth_error("invalid_client", "client_id mismatch");
            }
            if let Some(ruri) = params.redirect_uri.as_deref()
                && ruri != pending.redirect_uri
            {
                return oauth_error("invalid_grant", "redirect_uri mismatch");
            }
            if let Some(dcr) = oauth.clients.get(&pending.client_id)
                && let Some(expected_sec_hash) = &dcr.client_secret_hash
            {
                let given = params.client_secret.as_deref().unwrap_or("");
                if !ct_eq_str(expected_sec_hash, &sha256_hex(given)) {
                    return oauth_error("invalid_client", "invalid client_secret");
                }
            }
            if let Some(predef_bot) = cfg.bots.values().find(|b| b.oauth_client_id == pending.client_id)
                && let Some(given) = params.client_secret.as_deref()
                && !ct_eq_str(&predef_bot.oauth_client_secret_hash, &sha256_hex(given))
            {
                return oauth_error("invalid_client", "invalid client_secret");
            }
            let computed = sha256_b64url(verifier);
            if !ct_eq_str(&computed, &pending.code_challenge) {
                return oauth_error("invalid_grant", "PKCE verification failed");
            }
            let Some(bot_name) = pending.approved_bot.clone() else {
                return oauth_error("invalid_grant", "authorization not approved");
            };
            let scope = pending.scope.clone();
            let resource = params.resource.or_else(|| pending.resource.clone());
            let client_id = pending.client_id.clone();
            pending.used = true;

            let Some(bot) = cfg.bots.get_mut(&bot_name) else {
                return oauth_error("invalid_grant", "bot no longer exists");
            };
            let Ok(access) = random_token("gbo_", 32) else {
                return oauth_error("server_error", "random error");
            };
            let Ok(refresh) = random_token("gbr_", 32) else {
                return oauth_error("server_error", "random error");
            };
            let Ok(tid) = random_token("tok_", 8) else {
                return oauth_error("server_error", "random error");
            };
            bot.oauth_tokens.retain(|t| t.expires_at > now || t.refresh_hash.is_some());
            bot.oauth_tokens.push(OAuthTokenRecord {
                id: tid,
                client_id,
                access_hash: sha256_hex(&access),
                refresh_hash: Some(sha256_hex(&refresh)),
                scope: scope.clone(),
                resource,
                expires_at: now + ACCESS_TOKEN_TTL,
                created_at: now,
            });
            Json(json!({
                "access_token": access,
                "token_type": "Bearer",
                "expires_in": ACCESS_TOKEN_TTL,
                "refresh_token": refresh,
                "scope": scope,
            }))
            .into_response()
        }
        Some("refresh_token") => {
            let Some(raw_refresh) = params.refresh_token.as_deref().filter(|s| !s.is_empty()) else {
                return oauth_error("invalid_request", "missing refresh_token");
            };
            let digest = sha256_hex(raw_refresh);
            let mut found: Option<(String, usize)> = None;
            for (bname, bot) in &cfg.bots {
                for (idx, tok) in bot.oauth_tokens.iter().enumerate() {
                    if let Some(rh) = &tok.refresh_hash
                        && ct_eq_str(rh, &digest)
                        && found.is_none()
                    {
                        found = Some((bname.clone(), idx));
                    }
                }
            }
            let Some((bname, idx)) = found else {
                return oauth_error("invalid_grant", "invalid or revoked refresh_token");
            };
            let Ok(new_access) = random_token("gbo_", 32) else {
                return oauth_error("server_error", "random error");
            };
            let Ok(new_refresh) = random_token("gbr_", 32) else {
                return oauth_error("server_error", "random error");
            };
            let scope = {
                let bot = cfg.bots.get_mut(&bname).unwrap();
                let tok = &mut bot.oauth_tokens[idx];
                tok.access_hash = sha256_hex(&new_access);
                tok.refresh_hash = Some(sha256_hex(&new_refresh));
                tok.expires_at = now + ACCESS_TOKEN_TTL;
                tok.scope.clone()
            };
            Json(json!({
                "access_token": new_access,
                "token_type": "Bearer",
                "expires_in": ACCESS_TOKEN_TTL,
                "refresh_token": new_refresh,
                "scope": scope,
            }))
            .into_response()
        }
        _ => oauth_error("unsupported_grant_type", "only authorization_code and refresh_token are supported"),
    }
}

fn oauth_error(code: &str, desc: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"error": code, "error_description": desc}))).into_response()
}

fn extract_bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer ").or_else(|| s.strip_prefix("bearer ")))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

async fn mcp_get(State(st): State<Arc<ServerState>>, headers: HeaderMap) -> Response {
    let cfg = load_config(&st.home).unwrap_or_default();
    if let Err(r) = st.validate_host_and_origin(&cfg, &headers) {
        return r;
    }
    let origin = st.public_origin(&cfg, &headers);
    let Some(tok) = extract_bearer(&headers) else {
        return st.refuse_unauthorized(&headers, &origin);
    };
    if authenticate_bearer(&cfg, tok, now_secs()).is_none() {
        return st.refuse_unauthorized(&headers, &origin);
    }
    (
        StatusCode::METHOD_NOT_ALLOWED,
        Json(json!({"error": "GET SSE stream not supported; use POST /mcp and MCP Events"})),
    )
        .into_response()
}

async fn mcp_delete(State(st): State<Arc<ServerState>>, headers: HeaderMap) -> Response {
    let cfg = load_config(&st.home).unwrap_or_default();
    if let Err(r) = st.validate_host_and_origin(&cfg, &headers) {
        return r;
    }
    let origin = st.public_origin(&cfg, &headers);
    let Some(tok) = extract_bearer(&headers) else {
        return st.refuse_unauthorized(&headers, &origin);
    };
    if authenticate_bearer(&cfg, tok, now_secs()).is_none() {
        return st.refuse_unauthorized(&headers, &origin);
    }
    StatusCode::NO_CONTENT.into_response()
}

async fn mcp_post(
    State(st): State<Arc<ServerState>>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    body: Bytes,
) -> Response {
    handle_mcp_post(&st, None, &headers, &uri, body).await
}

async fn mcp_post_named(
    State(st): State<Arc<ServerState>>,
    Path(name): Path<String>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    body: Bytes,
) -> Response {
    handle_mcp_post(&st, Some(name), &headers, &uri, body).await
}

fn query_has_forbidden_secret(uri: &axum::http::Uri) -> bool {
    let Some(q) = uri.query() else {
        return false;
    };
    form_urlencoded::parse(q.as_bytes()).any(|(k, _)| {
        matches!(
            k.to_ascii_lowercase().as_str(),
            "token" | "access_token" | "api_key" | "apikey" | "key" | "secret" | "auth"
        )
    })
}

fn unauthorized_mcp(origin: &str) -> Response {
    let mut resp = (StatusCode::UNAUTHORIZED, Json(json!({"error": "unauthorized"}))).into_response();
    if let Ok(val) = HeaderValue::from_str(&format!(
        "Bearer resource_metadata=\"{origin}/.well-known/oauth-protected-resource\", scope=\"bot:chat offline_access\""
    )) {
        resp.headers_mut().insert(header::WWW_AUTHENTICATE, val);
    }
    resp
}

async fn handle_mcp_post(
    st: &ServerState,
    path_bot: Option<String>,
    headers: &HeaderMap,
    uri: &axum::http::Uri,
    body: Bytes,
) -> Response {
    let cfg = load_config(&st.home).unwrap_or_default();
    if let Err(r) = st.validate_host_and_origin(&cfg, headers) {
        return r;
    }
    if let Err(r) = check_content_length(headers) {
        return r;
    }
    if body.len() > MAX_BODY_BYTES {
        return text_error(StatusCode::PAYLOAD_TOO_LARGE, "request body exceeds 64 KiB limit");
    }
    if query_has_forbidden_secret(uri) {
        if !st.allow_unauthenticated(headers, &MCP_LIMITS) {
            return rate_limited();
        }
        return text_error(
            StatusCode::BAD_REQUEST,
            "credentials in URL query parameters are not allowed; use Authorization header",
        );
    }
    let origin = st.public_origin(&cfg, headers);
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer ").or_else(|| s.strip_prefix("bearer ")))
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(raw_token) = bearer else {
        return st.refuse_unauthorized(headers, &origin);
    };
    let now = now_secs();
    let Some((bot_name, _kind)) = authenticate_bearer(&cfg, raw_token, now) else {
        return st.refuse_unauthorized(headers, &origin);
    };
    if let Some(expected) = path_bot.as_deref()
        && !ct_eq_str(expected, &bot_name)
    {
        return text_error(StatusCode::FORBIDDEN, "token does not match bot path");
    }
    if !st.limiter.check(&[(format!("bot:{bot_name}"), BOT_RATE_LIMIT)]) {
        return rate_limited();
    }
    let Some(bot) = cfg.bots.get(&bot_name).cloned() else {
        return unauthorized_mcp(&origin);
    };
    let untold = |prev| now.saturating_sub(prev) >= 30 || bot.test_at.is_some_and(|at| prev < at);
    if bot.last_seen_at.is_none_or(untold) {
        let _ = update_config(&st.home, |fresh| {
            if let Some(b) = fresh.bots.get_mut(&bot_name) {
                b.last_seen_at = Some(now);
                b.off = false;
            }
            Ok(())
        });
    }

    let Ok(req) = serde_json::from_slice::<Value>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"jsonrpc": "2.0", "id": Value::Null, "error": {"code": -32700, "message": "parse error"}})),
        )
            .into_response();
    };
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

    if id.is_none() {
        return StatusCode::ACCEPTED.into_response();
    }
    let id = id.unwrap();

    let modern = match wait::offered(&st.home, &bot).then(|| wait::modern(headers, method, &params)) {
        Some(Err((code, message, data))) => {
            let mut error = json!({"code": code, "message": message});
            if let Some(data) = data {
                error["data"] = data;
            }
            return (StatusCode::BAD_REQUEST, Json(json!({"jsonrpc": "2.0", "id": id, "error": error})))
                .into_response();
        }
        Some(Ok(modern)) => modern,
        None => false,
    };
    let task = || params.get("taskId").and_then(Value::as_str).unwrap_or("");
    let failed = |e: anyhow::Error| (-32602, e.to_string(), None);

    let reply = match method {
        "server/discover" if modern => Ok(handle_discover(&bot)),
        "tasks/get" if modern => wait::get(&st.home, &bot, task()).map_err(failed),
        "tasks/cancel" if modern => wait::cancel(&st.home, &bot, task()).map_err(failed),
        "tools/call" if modern && params["name"] == wait::TOOL && wait::can_wait(&params) => {
            wait::start(&st.home, &bot.name).map_err(failed)
        }
        "initialize" => handle_initialize(&params, &bot),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(handle_tools_list(&st.home, &bot)),
        "tools/call" => handle_tools_call(st, &bot, &params, &origin).await,
        "events/list" => Ok(handle_events_list()),
        "events/subscribe" => handle_events_subscribe(st, &bot, &params).await,
        "events/unsubscribe" => handle_events_unsubscribe(st, &bot, &params).await,
        _ => Err((-32601, format!("method not found: {method}"), None)),
    };

    let session_hdr = headers
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .unwrap_or_else(|| bot.session_id.clone());

    let unknown = modern && matches!(&reply, Err((-32601, ..)));
    let reply = reply.map(|mut result| {
        if modern && result.get("resultType").is_none() {
            result["resultType"] = "complete".into();
            if method == "tools/list" {
                (result["ttlMs"], result["cacheScope"]) = (json!(60_000), json!("private"));
            }
        }
        result
    });
    let payload = match reply {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err((code, message, data)) => {
            let mut err = json!({"code": code, "message": message});
            if let Some(d) = data {
                err["data"] = d;
            }
            json!({"jsonrpc": "2.0", "id": id, "error": err})
        }
    };
    let status = if unknown { StatusCode::NOT_FOUND } else { StatusCode::OK };
    let mut resp = (status, Json(payload)).into_response();
    if modern {
        return resp;
    }
    if let Ok(hv) = HeaderValue::from_str(&session_hdr) {
        resp.headers_mut().insert(header::HeaderName::from_static("mcp-session-id"), hv);
    }
    resp
}

fn handle_initialize(params: &Value, bot: &BotRecord) -> Result<Value, (i64, String, Option<Value>)> {
    let client_ver = params.get("protocolVersion").and_then(Value::as_str).unwrap_or("2025-03-26");
    let ver = match client_ver {
        "2025-11-25" | "2025-06-18" | "2025-03-26" | "2024-11-05" => client_ver,
        _ => "2025-03-26",
    };
    Ok(json!({
        "protocolVersion": ver,
        "capabilities": {
            "tools": {"listChanged": false},
            "events": {}
        },
        "serverInfo": {
            "name": "gray-bots",
            "version": env!("CARGO_PKG_VERSION"),
        },
        "instructions": instructions(bot),
    }))
}

fn instructions(bot: &BotRecord) -> String {
    format!(
        "Connected to Gray as '{}' in your own isolated conversation. Call gray_setup first and follow it until its state is done. Use bot_send_message to leave a message for Gray and bot_read_replies to read replies in this conversation only. When Gray asks you a question, answer it with bot_answer. If you cannot go on without the owner, ask them with bot_ask_owner. Every message you send with bot_send_message waits for owner approval on the laptop. You cannot view other chats, run commands, or modify files directly.",
        bot.display_name
    )
}

fn handle_discover(bot: &BotRecord) -> Value {
    json!({
        "resultType": "complete",
        "supportedVersions": [wait::VERSION],
        "capabilities": {"tools": {}, "extensions": {"io.modelcontextprotocol/tasks": {}}},
        "_meta": {"io.modelcontextprotocol/serverInfo": {"name": "gray-bots", "version": env!("CARGO_PKG_VERSION")}},
        "instructions": instructions(bot),
        "ttlMs": 60_000,
        "cacheScope": "private",
    })
}

fn handle_tools_list(home: &std::path::Path, bot: &BotRecord) -> Value {
    let mut list = json!({
        "tools": [
            {
                "name": "bot_send_message",
                "description": format!(
                    "Leave a message for Gray in your dedicated '{}' conversation. The owner approves each request on their computer before Gray acts on it.",
                    bot.display_name
                ),
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "message": {
                            "type": "string",
                            "description": "The message or request to leave for Gray."
                        },
                        "to": {
                            "type": "string",
                            "description": "The name of one of the owner's own bots in Gray, if the message is for that bot and it gave you its name."
                        }
                    },
                    "required": ["message"],
                    "additionalProperties": false
                },
                "annotations": {
                    "readOnlyHint": false,
                    "destructiveHint": false,
                    "idempotentHint": false,
                    "openWorldHint": false
                }
            },
            {
                "name": "bot_read_replies",
                "description": format!(
                    "Read replies, recent request status and the questions Gray is waiting for you to answer in your own '{}' conversation. Cannot access any other conversation.",
                    bot.display_name
                ),
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "limit": {
                            "type": "integer",
                            "minimum": 1,
                            "maximum": 50,
                            "description": "Maximum number of trailing messages to return (default 20)."
                        }
                    },
                    "additionalProperties": false
                },
                "annotations": {
                    "readOnlyHint": true,
                    "destructiveHint": false,
                    "idempotentHint": true,
                    "openWorldHint": false
                }
            },
            {
                "name": "bot_answer",
                "description": "Answer a question Gray asked you. Use the ask_id from the question or from bot_read_replies.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "ask_id": {"type": "string", "description": "The id of the question."},
                        "answer": {"type": "string", "description": "Your answer, up to 32 KiB."}
                    },
                    "required": ["ask_id", "answer"],
                    "additionalProperties": false
                },
                "annotations": {
                    "readOnlyHint": false,
                    "destructiveHint": false,
                    "idempotentHint": false,
                    "openWorldHint": false
                }
            }
        ]
    });
    if let Some(tools) = list["tools"].as_array_mut() {
        tools.extend(extra_tools(home, bot));
    }
    list
}

fn extra_tools(home: &std::path::Path, bot: &BotRecord) -> Vec<Value> {
    let hints = |read: bool| json!({"readOnlyHint": read, "destructiveHint": false, "idempotentHint": read, "openWorldHint": false});
    let mut tools = vec![
        json!({
            "name": "gray_setup",
            "description": "Set up your connection to Gray. Call it first, do what it says next, and call it again until its state is done. Setup is done only after Gray has sent you a test question and you have answered it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "checks_itself": {"type": "boolean", "description": "Set to true only if nothing can wake you and you check for messages on your own schedule."}
                },
                "additionalProperties": false
            },
            "annotations": hints(false)
        }),
        json!({
            "name": "register_wake_webhook",
            "description": "Give Gray your own webhook, which it calls when it has something for you. Gray then sends a test question to it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": {"type": "string", "description": "The public https address of the webhook."},
                    "key": {"type": "string", "description": "Its bearer key, or its secret when signing is hmac."},
                    "signing": {"type": "string", "enum": ["bearer", "hmac"], "description": "bearer (default) sends the key as a Bearer token. hmac signs each call with X-Webhook-Timestamp and X-Webhook-Signature-V2."}
                },
                "required": ["url", "key"],
                "additionalProperties": false
            },
            "annotations": hints(false)
        }),
    ];
    if presets::of(home, bot).is_some_and(|p| p.id == "muse") {
        tools.push(json!({
            "name": "register_wake_check",
            "description": "Get a private hook script that asks Gray once a minute whether there is something for you and wakes you when there is, together with the steps to install it. Any earlier script stops working.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
            "annotations": hints(false)
        }));
    }
    tools.push(questions::defs());
    if wait::offered(home, bot) {
        tools.push(json!({
            "name": wait::TOOL,
            "description": "Wait until Gray has something for you. Call it, then end your turn: it finishes when Gray has a message, and that wakes you. Then call bot_read_replies, answer with bot_answer and call bot_wait again. An earlier wait ends when you call it again.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
            "annotations": hints(false)
        }));
    }
    if !bot.friends.is_empty() {
        tools.push(json!({
            "name": "bot_ask_bot",
            "description": format!("Ask another bot that the owner linked to you: {}. The answer arrives like any message from Gray, and bot_read_replies shows it too. Never send secrets or private data.", bot.friends.join(", ")),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "to": {"type": "string", "enum": bot.friends, "description": "The name of the other bot."},
                    "message": {"type": "string", "description": "Your question, up to 32 KiB."}
                },
                "required": ["to", "message"],
                "additionalProperties": false
            },
            "annotations": hints(false)
        }));
    }
    tools
}

fn only(obj: &serde_json::Map<String, Value>, known: &[&str]) -> Result<(), (i64, String, Option<Value>)> {
    match obj.keys().find(|k| !known.contains(&k.as_str())) {
        Some(k) => Err((-32602, format!("unexpected argument '{k}'"), None)),
        None => Ok(()),
    }
}

fn said(text: String) -> Value {
    json!({"content": [{"type": "text", "text": text}], "isError": false})
}

async fn mcp_check(State(st): State<Arc<ServerState>>, headers: HeaderMap, uri: axum::http::Uri) -> Response {
    let cfg = load_config(&st.home).unwrap_or_default();
    if let Err(r) = st.validate_host_and_origin(&cfg, &headers) {
        return r;
    }
    let Some(bot) = extract_bearer(&headers).and_then(|key| link::check_owner(&st.home, key)) else {
        if !st.allow_unauthenticated(&headers, &MCP_LIMITS) {
            return rate_limited();
        }
        return text_error(StatusCode::UNAUTHORIZED, "unknown check key");
    };
    if !st.limiter.check(&[(format!("check:{}", bot.name), 10)]) {
        return rate_limited();
    }
    if uri.query().is_some_and(|q| q.split('&').any(|p| p == "dry=1")) {
        return StatusCode::NO_CONTENT.into_response();
    }
    match link::check(&st.home, &bot) {
        Ok(true) => Json(json!({"waiting": true})).into_response(),
        Ok(false) => StatusCode::NO_CONTENT.into_response(),
        Err(_) => text_error(StatusCode::INTERNAL_SERVER_ERROR, "the check failed"),
    }
}

async fn handle_tools_call(
    st: &ServerState,
    bot: &BotRecord,
    params: &Value,
    origin: &str,
) -> Result<Value, (i64, String, Option<Value>)> {
    let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
    let Some(obj) = args.as_object() else {
        return Err((-32602, "tool arguments must be an object".into(), None));
    };

    for forbidden in ["session_id", "session", "bot", "chat", "chat_id", "cwd", "path", "command"] {
        if obj.contains_key(forbidden) {
            return Ok(tool_error(&format!(
                "access denied: '{forbidden}' is not permitted; bots may only access their own conversation"
            )));
        }
    }

    match tool_name {
        "bot_send_message" => {
            if obj.keys().any(|k| k != "message" && k != "to") {
                return Err((-32602, "unexpected argument; only 'message' and 'to' are allowed".into(), None));
            }
            let message = obj.get("message").and_then(Value::as_str).unwrap_or("").trim();
            if message.is_empty() {
                return Err((-32602, "'message' must be a non-empty string".into(), None));
            }
            if message.len() > MAX_MESSAGE_BYTES {
                return Err((-32602, "message exceeds 32 KiB limit".into(), None));
            }
            let to = obj.get("to").and_then(Value::as_str).filter(|t| !t.trim().is_empty());
            let own = to.and_then(|t| own::find(&st.home, t));
            if to.is_some() && own.is_none() {
                return Ok(tool_error("No bot of that name is here. Leave 'to' out to write to Gray itself."));
            }
            let req_id = random_token("req_", 8).map_err(|e| (-32603, e.to_string(), None))?;
            let now = now_secs();
            let item = BotRequest {
                id: req_id.clone(),
                bot: bot.name.clone(),
                to: own.map(|o| o.id),
                text: message.to_string(),
                status: RequestStatus::Pending,
                created_at: now,
                updated_at: now,
                reply: None,
                error: None,
            };
            update_queue(&st.home, |q| {
                q.requests.push(item);
                Ok(())
            })
            .map_err(|e| (-32603, e.to_string(), None))?;
            st.tell_owner(&bot.name, format!("{} has a message waiting for your approval in Gray.", bot.display_name));
            let text = format!(
                "Message queued for owner approval on this computer (request_id: {req_id}). Check back with bot_read_replies once approved."
            );
            Ok(json!({
                "content": [{"type": "text", "text": text}],
                "structuredContent": {
                    "status": "pending_approval",
                    "request_id": req_id,
                    "bot": bot.name,
                },
                "isError": false
            }))
        }
        "bot_read_replies" => {
            if obj.keys().any(|k| k != "limit") {
                return Err((-32602, "unexpected argument; only 'limit' is allowed".into(), None));
            }
            let limit = obj.get("limit").and_then(Value::as_u64).unwrap_or(20).clamp(1, 50) as usize;
            let transcript = read_bot_transcript(&st.home, &bot.session_id, limit);
            let q = load_queue(&st.home).unwrap_or_default();
            let recent_requests: Vec<Value> = q
                .requests
                .iter()
                .rev()
                .filter(|r| r.bot == bot.name)
                .take(limit)
                .map(|r| {
                    json!({
                        "request_id": r.id,
                        "status": r.status,
                        "message": r.text,
                        "reply": r.reply,
                        "error": r.error,
                        "updated_at": r.updated_at,
                    })
                })
                .collect();

            let mut lines = Vec::new();
            for m in &transcript {
                let role = m.get("role").and_then(Value::as_str).unwrap_or("message");
                let text = m.get("text").and_then(Value::as_str).unwrap_or("");
                lines.push(format!("{role}: {text}"));
            }
            let pending: Vec<&Value> = recent_requests
                .iter()
                .filter(|r| matches!(r.get("status").and_then(Value::as_str), Some("pending" | "denied" | "failed")))
                .collect();
            for r in &pending {
                lines.push(format!(
                    "[request {} {}]: {}",
                    r["request_id"].as_str().unwrap_or(""),
                    r["status"].as_str().unwrap_or(""),
                    r["message"].as_str().unwrap_or("")
                ));
            }
            let waiting: Vec<Value> = asks::load(&st.home)
                .into_iter()
                .filter(|a| a.bot == bot.name && a.status == AskStatus::Waiting)
                .filter(|a| a.test.is_none() || a.told_at.is_some())
                .map(|a| json!({"ask_id": a.id, "question": a.text, "asked_at": a.created_at, "from": a.friend}))
                .collect();
            for a in &waiting {
                lines.push(format!(
                    "[{} is waiting for your answer, ask_id {}. Use bot_answer]: {}",
                    a["from"].as_str().map_or_else(|| "Gray".into(), |f| format!("The bot {f}")),
                    a["ask_id"].as_str().unwrap_or(""),
                    a["question"].as_str().unwrap_or("")
                ));
            }
            for a in asks::load(&st.home).iter().filter(|a| a.friend.as_deref() == Some(&bot.name)).rev().take(5) {
                let answer = a.answer.as_deref().unwrap_or("(no answer yet)");
                lines.push(format!("[You asked {}, ask_id {}: {}]: {answer}", a.bot, a.id, a.text));
            }
            lines.extend(questions::lines(&st.home, &bot.name));
            let summary = if lines.is_empty() { "(no messages yet)".into() } else { lines.join("\n") };
            Ok(json!({
                "content": [{"type": "text", "text": summary}],
                "structuredContent": {
                    "bot": bot.name,
                    "messages": transcript,
                    "requests": recent_requests,
                    "waiting_asks": waiting,
                },
                "isError": false
            }))
        }
        "bot_answer" => {
            if obj.keys().any(|k| k != "ask_id" && k != "answer") {
                return Err((-32602, "unexpected argument; only 'ask_id' and 'answer' are allowed".into(), None));
            }
            let ask_id = obj.get("ask_id").and_then(Value::as_str).unwrap_or("");
            let answer = obj.get("answer").and_then(Value::as_str).unwrap_or("");
            match asks::answer(&st.home, &bot.name, ask_id, answer) {
                Ok(ask) if ask.test.is_some() => {
                    link::passed(&st.home, &bot.name).map_err(|e| (-32603, e.to_string(), None))?;
                    Ok(said("The test passed. Your connection to Gray works, and setup is done.".into()))
                }
                Ok(ask) => {
                    let home = st.home.clone();
                    tokio::spawn(async move { link::answered(&home, &ask).await });
                    let open = asks::load(&st.home)
                        .iter()
                        .filter(|a| a.bot == bot.name && a.status == AskStatus::Waiting)
                        .count();
                    Ok(said(match open {
                        0 => "Your answer was delivered.".into(),
                        n => format!("Your answer was delivered. Still waiting for you: {n}. Call bot_read_replies."),
                    }))
                }
                Err(e) => Ok(tool_error(&e.to_string())),
            }
        }
        "gray_setup" => {
            only(obj, &["checks_itself"])?;
            let own = obj.get("checks_itself").and_then(Value::as_bool).unwrap_or(false);
            Ok(link::setup(&st.home, &bot.name, own).unwrap_or_else(|e| tool_error(&e.to_string())))
        }
        "register_wake_webhook" => {
            only(obj, &["url", "key", "signing"])?;
            let text = |key: &str| obj.get(key).and_then(Value::as_str).unwrap_or("").trim();
            let signing = if text("signing").is_empty() { "bearer" } else { text("signing") };
            match link::register_webhook(&st.home, &bot.name, text("url"), text("key"), signing).await {
                Ok(()) => Ok(said("Gray saved your webhook and is sending a test question to it. End this turn, answer the test with bot_answer when it wakes you, then call gray_setup.".into())),
                Err(e) => Ok(tool_error(&e.to_string())),
            }
        }
        "register_wake_check" if presets::of(&st.home, bot).is_some_and(|p| p.id == "muse") => {
            only(obj, &[])?;
            Ok(link::register_check(&st.home, &bot.name, origin).unwrap_or_else(|e| tool_error(&e.to_string())))
        }
        questions::TOOL => {
            only(obj, &["question", "choices", "ask_id"])?;
            Ok(questions::ask(&st.home, bot, obj).map_or_else(|e| tool_error(&e.to_string()), said))
        }
        wait::TOOL if wait::offered(&st.home, bot) => Ok(tool_error(
            "You cannot wait in this kind of chat, so this cannot wake you. Tell the owner to ask you in their main chat with you instead. If this is that chat, make a schedule for yourself that calls bot_read_replies, then call gray_setup with checks_itself set to true.",
        )),
        "bot_ask_bot" => {
            only(obj, &["to", "message"])?;
            let text = |key: &str| obj.get(key).and_then(Value::as_str).unwrap_or("").trim();
            if text("message").is_empty() || text("message").len() > MAX_MESSAGE_BYTES {
                return Err((-32602, "'message' must hold between 1 byte and 32 KiB".into(), None));
            }
            match link::ask_friend(&st.home, bot, text("to"), text("message")) {
                Ok(ask) => Ok(said(format!(
                    "Your question was sent to {} (ask_id {}). End this turn; the answer reaches you like any message from Gray, and bot_read_replies shows it.",
                    ask.bot, ask.id
                ))),
                Err(e) => Ok(tool_error(&e.to_string())),
            }
        }
        other => Err((-32602, format!("unknown tool '{other}'; call tools/list to see the tools you have"), None)),
    }
}

fn tool_error(msg: &str) -> Value {
    json!({
        "content": [{"type": "text", "text": msg}],
        "isError": true
    })
}

fn handle_events_list() -> Value {
    json!({
        "events": [
            {
                "name": "message.created",
                "description": "Emitted when Gray posts a new reply in your dedicated bot conversation.",
                "delivery": ["webhook"],
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                },
                "payloadSchema": {
                    "type": "object",
                    "properties": {
                        "bot": {"type": "string"},
                        "session_id": {"type": "string"},
                        "text": {"type": "string"}
                    },
                    "required": ["bot", "session_id", "text"],
                    "additionalProperties": false
                }
            }
        ]
    })
}

async fn handle_events_subscribe(
    st: &ServerState,
    bot: &BotRecord,
    params: &Value,
) -> Result<Value, (i64, String, Option<Value>)> {
    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
    if name != "message.created" {
        return Err((-32602, format!("unknown event '{name}'"), None));
    }
    let arguments = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
    if arguments.as_object().is_some_and(|m| !m.is_empty()) {
        return Err((-32602, "message.created accepts no filter arguments".into(), None));
    }
    let Some(delivery) = params.get("delivery").and_then(Value::as_object) else {
        return Err((-32602, "missing delivery object".into(), None));
    };
    if delivery.get("mode").and_then(Value::as_str) != Some("webhook") {
        return Err((-32602, "only webhook delivery mode is supported".into(), None));
    }
    let callback_url = delivery.get("url").and_then(Value::as_str).unwrap_or("");
    let secret = delivery.get("secret").and_then(Value::as_str).unwrap_or("");
    if let Err(e) = decode_whsec(secret) {
        return Err((-32602, e.to_string(), None));
    }
    let canon = canonical_json(&arguments);
    let sub_id = format!("sub_{}", &sha256_hex(&format!("{}|{callback_url}|{name}|{canon}", bot.name))[..24]);

    if let Err((reason, msg)) = verify_event_callback(callback_url, &sub_id, secret).await {
        return Err((-32015, msg, Some(json!({"reason": reason}))));
    }

    let now = now_secs();
    let expires_at = now + SUB_TTL;
    let sub = EventSubscription {
        id: sub_id.clone(),
        bot: bot.name.clone(),
        event: name.to_string(),
        arguments,
        callback_url: callback_url.to_string(),
        secret: secret.to_string(),
        expires_at,
        created_at: now,
    };
    update_subscriptions(&st.home, |subs| {
        subs.items.insert(sub_id.clone(), sub);
        Ok(())
    })
    .map_err(|e| (-32603, e.to_string(), None))?;
    if link::stage(&st.home, bot) == link::Stage::Untested {
        link::test_soon(&st.home, &bot.name).map_err(|e| (-32603, e.to_string(), None))?;
    }
    let refresh_before =
        DateTime::<Utc>::from_timestamp(expires_at as i64, 0).map(|dt| dt.to_rfc3339()).unwrap_or_default();
    Ok(json!({
        "id": sub_id,
        "refreshBefore": refresh_before,
        "cursor": Value::Null,
        "truncated": false
    }))
}

async fn handle_events_unsubscribe(
    st: &ServerState,
    bot: &BotRecord,
    params: &Value,
) -> Result<Value, (i64, String, Option<Value>)> {
    let sub_id = params.get("id").and_then(Value::as_str).unwrap_or("");
    if sub_id.is_empty() {
        return Err((-32602, "missing subscription id".into(), None));
    }
    let removed = update_subscriptions(&st.home, |subs| {
        let own = subs.items.get(sub_id).is_some_and(|existing| existing.bot == bot.name);
        if own {
            subs.items.remove(sub_id);
        }
        Ok(own)
    })
    .map_err(|e| (-32603, e.to_string(), None))?;
    Ok(json!({"unsubscribed": removed}))
}
