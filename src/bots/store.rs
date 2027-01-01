use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, anyhow, ensure};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD as B64_STD, URL_SAFE_NO_PAD as B64_URL};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::bots::wait::Wait;
use crate::bots::wake::Missed;
use crate::bots::{asks, presets, questions};

pub const ASKS_PER_DAY: usize = 20;
pub const DEFAULT_PORT: u16 = 7865;
pub const MAX_QUEUE_ITEMS: usize = 200;
pub const MAX_OAUTH_CLIENTS: usize = 100;
pub const MAX_PENDING_AUTH: usize = 100;
pub const APPROVED_PREFIX: &str = "[The owner of this computer read the request below and approved this one request.";
pub const PAIRING_TTL_SECS: u64 = 15 * 60;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthTokenRecord {
    pub id: String,
    pub client_id: String,
    pub access_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_hash: Option<String>,
    pub scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    pub expires_at: u64,
    pub created_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotRecord {
    pub name: String,
    pub kind: String,
    pub display_name: String,
    pub session_id: String,
    pub token_hash: String,
    pub pairing_hash: String,
    #[serde(default)]
    pub pairing_expires_at: u64,
    pub oauth_client_id: String,
    pub oauth_client_secret_hash: String,
    #[serde(default)]
    pub oauth_tokens: Vec<OAuthTokenRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub a2a_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub a2a_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_account: Option<String>,
    pub created_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tested_at: Option<u64>,
    #[serde(default)]
    pub off: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<u64>,
    #[serde(default)]
    pub news: bool,
    #[serde(default)]
    pub checks_itself: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<Wait>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missed: Option<Missed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reached: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub friends: Vec<String>,
}

impl BotRecord {
    pub fn unprove(&mut self) {
        self.tested_at = None;
        self.test_at = None;
        self.check_hash = None;
        self.checked_at = None;
        self.news = false;
        self.checks_itself = false;
        self.wait = None;
        self.missed = None;
        self.reached = None;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotsConfig {
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_url: Option<String>,
    #[serde(default)]
    pub tunnel: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_url: Option<String>,
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asks_per_day: Option<usize>,
    #[serde(default)]
    pub bots: BTreeMap<String, BotRecord>,
}

impl BotsConfig {
    pub fn own_address(&self) -> Option<&str> {
        self.public_url.as_deref().map(|u| u.trim().trim_end_matches('/')).filter(|u| !u.is_empty())
    }

    pub fn address(&self) -> Option<&str> {
        self.own_address().or(self.tailscale_url.as_deref()).or(self.tunnel_url.as_deref())
    }
}

fn default_port() -> u16 {
    DEFAULT_PORT
}

impl Default for BotsConfig {
    fn default() -> Self {
        Self {
            port: DEFAULT_PORT,
            public_url: None,
            tunnel: false,
            tunnel_url: None,
            tailscale_url: None,
            allowed_hosts: Vec::new(),
            asks_per_day: None,
            bots: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestStatus {
    Pending,
    Running,
    Done,
    Denied,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotRequest {
    pub id: String,
    pub bot: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    pub text: String,
    pub status: RequestStatus,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QueueState {
    #[serde(default)]
    pub requests: Vec<BotRequest>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventSubscription {
    pub id: String,
    pub bot: String,
    pub event: String,
    pub arguments: Value,
    pub callback_url: String,
    pub secret: String,
    pub expires_at: u64,
    pub created_at: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SubscriptionsState {
    #[serde(default)]
    pub items: BTreeMap<String, EventSubscription>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthClient {
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_name: Option<String>,
    #[serde(default)]
    pub redirect_uris: Vec<String>,
    #[serde(default = "default_auth_method")]
    pub token_endpoint_auth_method: String,
    pub created_at: u64,
}

fn default_auth_method() -> String {
    "none".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingAuth {
    pub id: String,
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_name: Option<String>,
    pub redirect_uri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    pub scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    pub code_challenge: String,
    pub code_challenge_method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_bot: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_hash: Option<String>,
    #[serde(default)]
    pub denied: bool,
    #[serde(default)]
    pub used: bool,
    pub created_at: u64,
    pub expires_at: u64,
}

impl PendingAuth {
    pub fn number(&self) -> String {
        let hash = sha256_bytes(self.id.as_bytes());
        format!("{:04}", u16::from_be_bytes([hash[0], hash[1]]) % 10_000)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OAuthState {
    #[serde(default)]
    pub clients: BTreeMap<String, OAuthClient>,
    #[serde(default)]
    pub pending: BTreeMap<String, PendingAuth>,
}

impl OAuthState {
    pub fn add_client(&mut self, cfg: &BotsConfig, client: OAuthClient) -> bool {
        while self.clients.len() >= MAX_OAUTH_CLIENTS {
            let oldest = self
                .clients
                .values()
                .filter(|c| !self.pending.values().any(|p| p.client_id == c.client_id))
                .filter(|c| !cfg.bots.values().flat_map(|b| &b.oauth_tokens).any(|t| t.client_id == c.client_id))
                .min_by_key(|c| c.created_at)
                .map(|c| c.client_id.clone());
            let Some(id) = oldest else {
                return false;
            };
            self.clients.remove(&id);
        }
        self.clients.insert(client.client_id.clone(), client);
        true
    }

    pub fn add_pending(&mut self, pending: PendingAuth) -> bool {
        self.pending.retain(|_, p| p.expires_at > pending.created_at && !p.used);
        while self.pending.len() >= MAX_PENDING_AUTH {
            let oldest = self
                .pending
                .values()
                .filter(|p| p.approved_bot.is_none())
                .min_by_key(|p| p.created_at)
                .map(|p| p.id.clone());
            let Some(id) = oldest else {
                return false;
            };
            self.pending.remove(&id);
        }
        self.pending.insert(pending.id.clone(), pending);
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthKind {
    StaticToken,
    OAuthToken,
}

pub fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

pub fn now_millis() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

pub fn random_bytes<const N: usize>() -> anyhow::Result<[u8; N]> {
    let mut buf = [0u8; N];
    getrandom::getrandom(&mut buf).map_err(|e| anyhow!("random generation failed: {e}"))?;
    Ok(buf)
}

pub fn random_token(prefix: &str, bytes: usize) -> anyhow::Result<String> {
    let mut buf = vec![0u8; bytes];
    getrandom::getrandom(&mut buf).map_err(|e| anyhow!("random generation failed: {e}"))?;
    Ok(format!("{prefix}{}", B64_URL.encode(&buf)))
}

pub fn random_hex(bytes: usize) -> anyhow::Result<String> {
    let mut buf = vec![0u8; bytes];
    getrandom::getrandom(&mut buf).map_err(|e| anyhow!("random generation failed: {e}"))?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

pub fn sha256_bytes(input: &[u8]) -> [u8; 32] {
    Sha256::digest(input).into()
}

pub fn sha256_hex(input: &str) -> String {
    sha256_bytes(input.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

pub fn sha256_b64url(input: &str) -> String {
    B64_URL.encode(sha256_bytes(input.as_bytes()))
}

pub fn ct_eq_str(a: &str, b: &str) -> bool {
    let da = sha256_bytes(a.as_bytes());
    let db = sha256_bytes(b.as_bytes());
    bool::from(da.ct_eq(&db))
}

pub fn hmac_sha256_b64(key: &[u8], payload: &[u8]) -> anyhow::Result<String> {
    type HmacSha256 = Hmac<Sha256>;
    let mut mac = HmacSha256::new_from_slice(key).map_err(|e| anyhow!("invalid hmac key: {e}"))?;
    mac.update(payload);
    Ok(B64_STD.encode(mac.finalize().into_bytes()))
}

pub fn hmac_sha256_hex(key: &[u8], payload: &[u8]) -> anyhow::Result<String> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).map_err(|e| anyhow!("invalid hmac key: {e}"))?;
    mac.update(payload);
    Ok(mac.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect())
}

pub fn decode_whsec(secret: &str) -> anyhow::Result<Vec<u8>> {
    let body = secret.strip_prefix("whsec_").ok_or_else(|| anyhow!("signing secret must start with whsec_"))?;
    let decoded = B64_STD
        .decode(body)
        .or_else(|_| B64_URL.decode(body))
        .map_err(|e| anyhow!("invalid base64 signing secret: {e}"))?;
    ensure!((24..=64).contains(&decoded.len()), "signing secret must decode to 24..=64 bytes, got {}", decoded.len());
    Ok(decoded)
}

pub fn validate_bot_name(raw: &str) -> anyhow::Result<String> {
    let name = raw.trim().to_ascii_lowercase();
    ensure!(!name.is_empty() && name.len() <= 32, "bot name must be 1..=32 characters");
    ensure!(
        name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_'),
        "bot name must use lowercase letters, digits, '-' or '_'"
    );
    ensure!(
        name.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric()),
        "bot name must start with a letter or digit"
    );
    Ok(name)
}

pub fn bots_dir(home: &Path) -> PathBuf {
    home.join("bots")
}

pub fn ensure_private_dir(dir: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("chmod 700 {}", dir.display()))?;
    }
    Ok(())
}

pub fn write_private(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    let suffix = random_hex(4).unwrap_or_else(|_| "tmp".into());
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("state");
    let tmp = path.with_file_name(format!(".{file_name}.{}.{suffix}.tmp", std::process::id()));
    {
        let mut f = std::fs::File::create(&tmp).with_context(|| format!("create {}", tmp.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))
                .with_context(|| format!("chmod 600 {}", tmp.display()))?;
        }
        f.write_all(bytes).with_context(|| format!("write {}", tmp.display()))?;
        f.sync_all().ok();
    }
    std::fs::rename(&tmp, path).with_context(|| format!("rename {} -> {}", tmp.display(), path.display()))?;
    Ok(())
}

fn load_json<T: Default + for<'de> Deserialize<'de>>(path: &Path) -> anyhow::Result<T> {
    match std::fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str(&raw).with_context(|| format!("parse {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

fn save_json<T: Serialize>(path: &Path, val: &T) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec_pretty(val)?;
    write_private(path, &bytes)
}

pub fn load_config(home: &Path) -> anyhow::Result<BotsConfig> {
    load_json(&bots_dir(home).join("bots.json"))
}

fn save_config(home: &Path, cfg: &BotsConfig) -> anyhow::Result<()> {
    save_json(&bots_dir(home).join("bots.json"), cfg)
}

pub fn load_queue(home: &Path) -> anyhow::Result<QueueState> {
    load_json(&bots_dir(home).join("queue.json"))
}

fn save_queue(home: &Path, state: &QueueState) -> anyhow::Result<()> {
    let mut trimmed = state.clone();
    if trimmed.requests.len() > MAX_QUEUE_ITEMS {
        let drop_n = trimmed.requests.len() - MAX_QUEUE_ITEMS;
        trimmed.requests.drain(0..drop_n);
    }
    save_json(&bots_dir(home).join("queue.json"), &trimmed)
}

pub fn lock(home: &Path, name: &str) -> anyhow::Result<std::fs::File> {
    let dir = bots_dir(home);
    ensure_private_dir(&dir)?;
    let path = dir.join(format!("{name}.lock"));
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path)?;
    file.lock().with_context(|| format!("lock {}", path.display()))?;
    Ok(file)
}

pub fn update_queue<T>(home: &Path, change: impl FnOnce(&mut QueueState) -> anyhow::Result<T>) -> anyhow::Result<T> {
    let _lock = lock(home, "queue.json")?;
    let mut queue = load_queue(home)?;
    let out = change(&mut queue)?;
    save_queue(home, &queue)?;
    Ok(out)
}

pub fn update_config<T>(home: &Path, change: impl FnOnce(&mut BotsConfig) -> anyhow::Result<T>) -> anyhow::Result<T> {
    let _lock = lock(home, "bots.json")?;
    let mut cfg = load_config(home)?;
    let out = change(&mut cfg)?;
    save_config(home, &cfg)?;
    Ok(out)
}

pub fn update_oauth<T>(home: &Path, change: impl FnOnce(&mut OAuthState) -> anyhow::Result<T>) -> anyhow::Result<T> {
    let _lock = lock(home, "oauth.json")?;
    let mut oauth = load_oauth(home)?;
    let out = change(&mut oauth)?;
    save_oauth(home, &oauth)?;
    Ok(out)
}

pub fn update_subscriptions<T>(
    home: &Path,
    change: impl FnOnce(&mut SubscriptionsState) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let _lock = lock(home, "subscriptions.json")?;
    let mut subs = load_subscriptions(home)?;
    let out = change(&mut subs)?;
    save_subscriptions(home, &subs)?;
    Ok(out)
}

pub fn load_subscriptions(home: &Path) -> anyhow::Result<SubscriptionsState> {
    load_json(&bots_dir(home).join("subscriptions.json"))
}

fn save_subscriptions(home: &Path, state: &SubscriptionsState) -> anyhow::Result<()> {
    save_json(&bots_dir(home).join("subscriptions.json"), state)
}

pub fn load_oauth(home: &Path) -> anyhow::Result<OAuthState> {
    load_json(&bots_dir(home).join("oauth.json"))
}

fn save_oauth(home: &Path, state: &OAuthState) -> anyhow::Result<()> {
    save_json(&bots_dir(home).join("oauth.json"), state)
}

pub struct CreatedBot {
    pub record: BotRecord,
    pub raw_token: String,
    pub raw_pairing_code: String,
    pub raw_client_secret: String,
}

pub fn add_bot(home: &Path, raw_name: &str, kind_override: Option<&str>) -> anyhow::Result<CreatedBot> {
    let name = validate_bot_name(raw_name)?;
    update_config(home, |cfg| {
        ensure!(!cfg.bots.contains_key(&name), "bot '{name}' already exists; remove or rotate it first");
        let named = presets::find(home, &name);
        let preset = match kind_override {
            Some(id) => Some(presets::find(home, id).ok_or_else(|| {
                let known: Vec<String> = presets::all(home).into_iter().map(|p| p.id).collect();
                anyhow!("There is no kind called '{id}'. The known kinds are {}.", known.join(", "))
            })?),
            None => named.clone(),
        };
        let kind = preset.as_ref().map_or_else(|| presets::OTHER.to_string(), |p| p.id.clone());
        let display_name = match &preset {
            Some(p) if p.id != presets::OTHER && named.as_ref().is_some_and(|n| n.id == p.id) => p.name.clone(),
            Some(p) if p.id != presets::OTHER => format!("{} ({name})", p.name),
            _ => name.clone(),
        };
        let session_id = format!("bot-{name}-{}", random_hex(4)?);
        let raw_token = random_token("gbot_", 32)?;
        let raw_pairing_code = random_token("pair_", 12)?;
        let oauth_client_id = format!("gray-bot-{name}-{}", random_hex(6)?);
        let raw_client_secret = random_token("gbcs_", 24)?;
        let record = BotRecord {
            name: name.clone(),
            kind,
            display_name: display_name.clone(),
            session_id: session_id.clone(),
            token_hash: sha256_hex(&raw_token),
            pairing_hash: sha256_hex(&raw_pairing_code),
            pairing_expires_at: now_secs() + PAIRING_TTL_SECS,
            oauth_client_id,
            oauth_client_secret_hash: sha256_hex(&raw_client_secret),
            oauth_tokens: Vec::new(),
            webhook_url: None,
            webhook_token: None,
            webhook_secret: None,
            a2a_url: None,
            a2a_token: None,
            api_key: None,
            api_account: None,
            created_at: now_secs(),
            last_seen_at: None,
            address: None,
            asked_at: None,
            tested_at: None,
            off: false,
            test_at: None,
            check_hash: None,
            checked_at: None,
            news: false,
            checks_itself: false,
            wait: None,
            missed: None,
            reached: None,
            friends: Vec::new(),
        };
        ensure_bot_session(home, &session_id, &display_name)?;
        cfg.bots.insert(name.clone(), record.clone());
        Ok(CreatedBot { record, raw_token, raw_pairing_code, raw_client_secret })
    })
}

impl BotRecord {
    pub fn met(&self) -> bool {
        self.direct() || self.signed_in()
    }

    pub fn direct(&self) -> bool {
        self.a2a_url.is_some() || self.api_key.is_some()
    }

    pub fn signed_in(&self) -> bool {
        self.last_seen_at.is_some() || self.oauth_tokens.iter().any(|t| t.expires_at > now_secs())
    }
}

pub fn rotate_bot(home: &Path, raw_name: &str) -> anyhow::Result<CreatedBot> {
    let name = validate_bot_name(raw_name)?;
    update_config(home, |cfg| {
        let bot = cfg.bots.get_mut(&name).ok_or_else(|| anyhow!("no bot named '{name}'"))?;
        let raw_token = random_token("gbot_", 32)?;
        let raw_pairing_code = random_token("pair_", 12)?;
        let raw_client_secret = random_token("gbcs_", 24)?;
        bot.token_hash = sha256_hex(&raw_token);
        bot.pairing_hash = sha256_hex(&raw_pairing_code);
        bot.pairing_expires_at = now_secs() + PAIRING_TTL_SECS;
        bot.oauth_client_secret_hash = sha256_hex(&raw_client_secret);
        bot.oauth_tokens.clear();
        bot.unprove();
        let record = bot.clone();
        Ok(CreatedBot { record, raw_token, raw_pairing_code, raw_client_secret })
    })
}

pub fn new_pairing_code(home: &Path, raw_name: &str) -> anyhow::Result<(BotRecord, String)> {
    let name = validate_bot_name(raw_name)?;
    update_config(home, |cfg| {
        let bot = cfg.bots.get_mut(&name).ok_or_else(|| anyhow!("no bot named '{name}'"))?;
        let raw = random_token("pair_", 12)?;
        bot.pairing_hash = sha256_hex(&raw);
        bot.pairing_expires_at = now_secs() + PAIRING_TTL_SECS;
        let record = bot.clone();
        Ok((record, raw))
    })
}

pub fn remove_bot(home: &Path, raw_name: &str) -> anyhow::Result<BotRecord> {
    let name = validate_bot_name(raw_name)?;
    let removed = update_config(home, |cfg| {
        for other in cfg.bots.values_mut() {
            other.friends.retain(|f| *f != name);
        }
        cfg.bots.remove(&name).ok_or_else(|| anyhow!("no bot named '{name}'"))
    })?;
    let _ = std::fs::remove_dir(bot_workdir(home, &removed.session_id));
    if !read_bot_transcript(home, &removed.session_id, 1).is_empty() {
        let _ = std::fs::remove_file(home.join("sessions").join(format!("{}.standing", removed.session_id)));
    }

    update_subscriptions(home, |subs| {
        subs.items.retain(|_, s| s.bot != name);
        Ok(())
    })?;

    update_oauth(home, |oauth| {
        oauth.pending.retain(|_, p| {
            p.approved_bot.as_deref() != Some(name.as_str()) && p.bot_hint.as_deref() != Some(name.as_str())
        });
        Ok(())
    })?;
    questions::forget(home, &name)?;
    asks::forget(home, &name)?;

    Ok(removed)
}

pub fn authenticate_bearer(cfg: &BotsConfig, raw_token: &str, now: u64) -> Option<(String, AuthKind)> {
    let digest = sha256_hex(raw_token);
    let mut matched: Option<(String, AuthKind)> = None;
    for bot in cfg.bots.values() {
        if ct_eq_str(&bot.token_hash, &digest) && matched.is_none() {
            matched = Some((bot.name.clone(), AuthKind::StaticToken));
        }
        for tok in &bot.oauth_tokens {
            if tok.expires_at > now && ct_eq_str(&tok.access_hash, &digest) && matched.is_none() {
                matched = Some((bot.name.clone(), AuthKind::OAuthToken));
            }
        }
    }
    matched
}

pub fn consume_pairing_code(bot: &mut BotRecord, raw_code: &str, now: u64) -> bool {
    let digest = sha256_hex(raw_code.trim());
    if bot.pairing_hash.is_empty() || bot.pairing_expires_at <= now || !ct_eq_str(&bot.pairing_hash, &digest) {
        return false;
    }
    bot.pairing_hash.clear();
    bot.pairing_expires_at = 0;
    true
}

pub fn visible_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        let hidden = (c.is_control() && !matches!(c, '\n' | '\t'))
            || matches!(c, '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}');
        if hidden {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out
}

pub fn bot_workdir(home: &Path, session_id: &str) -> PathBuf {
    bots_dir(home).join("work").join(session_id)
}

pub fn ensure_bot_session(home: &Path, session_id: &str, display_name: &str) -> anyhow::Result<()> {
    let cwd = bot_workdir(home, session_id);
    ensure_private_dir(&cwd)?;
    let dir = home.join("sessions");
    ensure_private_dir(&dir)?;
    let jsonl = dir.join(format!("{session_id}.jsonl"));
    if !jsonl.exists() {
        let header = json!({
            "version": 1,
            "id": session_id,
            "timestamp": now_millis(),
            "cwd": cwd.to_string_lossy(),
            "model": "",
        });
        write_private(&jsonl, format!("{header}\n").as_bytes())?;
    }
    let title_path = dir.join(format!("{session_id}.title"));
    write_private(&title_path, display_name.as_bytes())?;
    let kept = dir.join(format!("{session_id}.standing"));
    if !kept.exists() {
        write_private(&kept, br#"{"by":"bots"}"#)?;
    }
    Ok(())
}

pub fn append_session_message(home: &Path, session_id: &str, role: &str, text: &str) -> anyhow::Result<()> {
    let path = home.join("sessions").join(format!("{session_id}.jsonl"));
    let existing = std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    let mut last_id: Option<u64> = None;
    for line in existing.lines().skip(1) {
        if let Ok(v) = serde_json::from_str::<Value>(line)
            && let Some(eid) = v.get("entry_id").and_then(Value::as_u64)
        {
            last_id = Some(eid);
        }
    }
    let next_id = last_id.map_or(0, |n| n + 1);
    let row = json!({
        "entry_id": next_id,
        "parent_id": last_id,
        "timestamp": now_millis(),
        "message": {
            "role": role,
            "content": [{"type": "text", "text": text}]
        }
    });
    let mut f = std::fs::OpenOptions::new().append(true).open(&path)?;
    writeln!(f, "{row}")?;
    Ok(())
}

pub fn read_bot_transcript(home: &Path, session_id: &str, limit: usize) -> Vec<Value> {
    let path = home.join("sessions").join(format!("{session_id}.jsonl"));
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let mut entries: Vec<Value> = raw
        .lines()
        .skip(1)
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|row| {
            let msg = row.get("message")?;
            let role = msg.get("role")?.as_str()?;
            let text = msg
                .get("content")?
                .as_array()?
                .iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n");
            let text = match role {
                "assistant" => text.as_str(),
                "user" => unwrap_approved_prompt(&text)?,
                _ => return None,
            };
            if text.is_empty() {
                return None;
            }
            let ts = row.get("timestamp").and_then(Value::as_u64).unwrap_or(0);
            Some(json!({
                "role": role,
                "text": text,
                "timestamp_ms": ts,
            }))
        })
        .collect();
    if entries.len() > limit {
        let drop_n = entries.len() - limit;
        entries.drain(0..drop_n);
    }
    entries
}

pub fn unwrap_approved_prompt(text: &str) -> Option<&str> {
    let (_, rest) = text.strip_prefix(APPROVED_PREFIX)?.split_once("\nBEGIN ")?;
    let (mark, body) = rest.split_once('\n')?;
    Some(body.split_once(&format!("\nEND {mark}"))?.0)
}

pub fn canonical_json(v: &Value) -> String {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .into_iter()
                .map(|k| format!("{}:{}", serde_json::to_string(k).unwrap_or_default(), canonical_json(&map[k])))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(arr) => {
            let parts: Vec<String> = arr.iter().map(canonical_json).collect();
            format!("[{}]", parts.join(","))
        }
        _ => serde_json::to_string(v).unwrap_or_default(),
    }
}
