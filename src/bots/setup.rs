use std::process::Command;

use serde_json::Value;

use crate::bots::store::{BotKind, BotRecord, BotsConfig, PAIRING_TTL_SECS};

pub fn detect_tailscale_host() -> Option<String> {
    let out = Command::new("tailscale").args(["status", "--json"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let parsed: Value = serde_json::from_slice(&out.stdout).ok()?;
    let dns = parsed.pointer("/Self/DNSName")?.as_str()?.trim().trim_end_matches('.');
    if dns.is_empty() { None } else { Some(dns.to_string()) }
}

pub fn effective_public_url(cfg: &BotsConfig) -> (String, bool) {
    if let Some(url) = cfg.public_url.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
        return (url.trim_end_matches('/').to_string(), true);
    }
    if let Some(ts) = detect_tailscale_host() {
        return (format!("https://{ts}"), true);
    }
    ("https://<your-public-https-host>".into(), false)
}

pub fn tunnel_commands(port: u16) -> (String, String) {
    (format!("tailscale funnel --bg {port}"), format!("cloudflared tunnel --url http://127.0.0.1:{port}"))
}

pub fn format_add_instructions(
    cfg: &BotsConfig,
    bot: &BotRecord,
    raw_token: &str,
    raw_pairing_code: &str,
    raw_client_secret: &str,
) -> String {
    let (base, known_url) = effective_public_url(cfg);
    let mcp_url = format!("{base}/mcp");
    let (funnel_cmd, cf_cmd) = tunnel_commands(cfg.port);
    let mut out = String::new();
    out.push_str(&format!("Added bot '{}' ({})\n", bot.name, bot.display_name));
    out.push_str(&format!("Gray chat: {} (session id: {})\n", bot.display_name, bot.session_id));
    out.push_str("Approval: every message from this bot waits for your approval on this computer.\n\n");

    out.push_str("1. Start the local MCP server (binds 127.0.0.1 only):\n");
    out.push_str(&format!("   gray bots serve --port {}\n\n", cfg.port));

    out.push_str("2. Expose it over public HTTPS (run ONE of these yourself; Gray never opens tunnels):\n");
    out.push_str(&format!("   Preferred (Tailscale Funnel): {funnel_cmd}\n"));
    out.push_str(&format!("   Alternative (Cloudflare):     {cf_cmd}\n"));
    if !known_url {
        out.push_str("   After starting your tunnel, save its HTTPS URL: gray bots url https://<host>\n");
    }
    out.push('\n');

    out.push_str("3. Save these credentials now (stored hashed on disk, not shown again):\n");
    out.push_str(&format!("   OAuth pairing code:  {raw_pairing_code}\n"));
    out.push_str(&format!(
        "                        (works once, expires in {} minutes; `gray bots pair {}` prints a fresh one)\n",
        PAIRING_TTL_SECS / 60,
        bot.name
    ));
    match bot.kind {
        BotKind::Dots => {
            out.push_str(&format!(
                "   Static Bearer token: {raw_token} (for local CLI/SDK testing; ChatGPT custom MCP uses OAuth)\n"
            ));
        }
        _ => {
            out.push_str(&format!("   Bearer token:        {raw_token}\n"));
        }
    }
    out.push_str(&format!("   OAuth Client ID:     {}\n", bot.oauth_client_id));
    out.push_str(&format!("   OAuth Client Secret: {raw_client_secret}\n\n"));

    out.push_str(&vendor_steps(bot, &mcp_url, Some(raw_token), Some(raw_pairing_code)));
    out
}

pub fn format_setup_instructions(cfg: &BotsConfig, bot: &BotRecord) -> String {
    let (base, _) = effective_public_url(cfg);
    let mcp_url = format!("{base}/mcp");
    let (funnel_cmd, cf_cmd) = tunnel_commands(cfg.port);
    let mut out = String::new();
    out.push_str(&format!("Bot '{}' ({})\n", bot.name, bot.display_name));
    out.push_str(&format!("Endpoint URL: {mcp_url}\n"));
    out.push_str(&format!("Local server: gray bots serve --port {}\n", cfg.port));
    out.push_str(&format!("Tailscale Funnel: {funnel_cmd}\n"));
    out.push_str(&format!("Cloudflare Tunnel: {cf_cmd}\n"));
    out.push_str(&format!("OAuth Client ID: {}\n\n", bot.oauth_client_id));
    out.push_str(&vendor_steps(bot, &mcp_url, None, None));
    out.push_str("\nCredentials are stored hashed and cannot be printed again. Run `gray bots rotate ");
    out.push_str(&bot.name);
    out.push_str("` to issue a new token, or `gray bots pair ");
    out.push_str(&bot.name);
    out.push_str("` for a fresh pairing code.\n");
    out
}

fn vendor_steps(bot: &BotRecord, mcp_url: &str, raw_token: Option<&str>, raw_pairing_code: Option<&str>) -> String {
    let pairing_hint = raw_pairing_code.map(|c| format!("enter pairing code `{c}`")).unwrap_or_else(|| {
        format!(
            "enter a pairing code from `gray bots pair {}` or approve locally via `gray bots approvals` / Bots page",
            bot.name
        )
    });
    let bearer_hint = raw_token
        .map(|t| format!("Authorization: Bearer {t}"))
        .unwrap_or_else(|| "Authorization: Bearer <your saved token>".into());
    match bot.kind {
        BotKind::Dots => format!(
            "4. Connect OpenAI Dots in ChatGPT (web):\n\
             - Open ChatGPT Plugins -> '+' -> Add custom MCP server.\n\
             - Name: Gray\n\
             - Server URL: {mcp_url}\n\
             - Authentication: OAuth (ChatGPT custom MCP does not accept static API keys; DCR, CIMD, and PKCE S256 are supported automatically).\n\
             - Review the risk notice and click Create as a plugin, then install/connect it.\n\
             - When the browser opens Gray's approval page, {pairing_hint}.\n\
             - Push replies (MCP Events): tell your dot to subscribe to Gray's `message.created` event so Gray can notify it when a reply is ready.\n"
        ),
        BotKind::Duet => format!(
            "4. Connect Claude Duet on claude.ai:\n\
             - Open claude.ai -> Connectors -> Add -> Add custom connector.\n\
             - Name: Gray\n\
             - Remote MCP server URL: {mcp_url}\n\
             - Authentication (choose one):\n\
               * OAuth (recommended; CIMD/DCR + PKCE S256 automatic) -> when prompted, {pairing_hint}.\n\
               * Or API key / Request headers -> header `{bearer_hint}` (never put tokens in the URL).\n\
             - Claude Duet automatically uses custom connectors added on your claude.ai account.\n\
             - Replies: Anthropic does not document an inbound push/webhook API for Duet; Duet picks up replies by calling `bot_read_replies`.\n"
        ),
        BotKind::Grok => format!(
            "4. Connect Grok Bot:\n\
             - Add a custom remote MCP connector in Grok Bot.\n\
             - Server URL: {mcp_url}\n\
             - Authentication (choose one):\n\
               * OAuth 2.1 (DCR/CIMD + PKCE S256 automatic) -> when prompted, {pairing_hint}.\n\
               * Or static Bearer header `{bearer_hint}`.\n\
             - Optional push (let Gray message Grok Bot first): ask Grok Bot to create a routine with a Webhook trigger, copy its URL and Bearer token, and run:\n\
               gray bots webhook {} <WEBHOOK_URL> --token <WEBHOOK_BEARER_TOKEN>\n",
            bot.name
        ),
        BotKind::Other => format!(
            "4. Connect your MCP client:\n\
             - Streamable HTTP MCP URL: {mcp_url}\n\
             - Authentication: OAuth 2.1 (PKCE S256 + DCR/CIMD; {pairing_hint}) OR HTTP header `{bearer_hint}`.\n\
             - Optional outbound webhook: `gray bots webhook {} <WEBHOOK_URL> --token <TOKEN>`.\n",
            bot.name
        ),
    }
}
