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
    if bot.kind.local() {
        return format!(
            "Added '{}'. It runs on this computer, so no public address or tunnel is needed.\nEvery message from it waits for your approval in Gray.\n\n1. Start Gray's bot server: press Start on the Bots page, or run `gray bots serve --port {}`.\n\n2. {}\nThis token is shown once. `gray bots rotate {}` makes a new one.\n",
            bot.display_name,
            cfg.port,
            local_steps(cfg, bot, Some(raw_token)),
            bot.name
        );
    }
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

fn local_steps(cfg: &BotsConfig, bot: &BotRecord, raw_token: Option<&str>) -> String {
    let url = format!("http://127.0.0.1:{}/mcp", cfg.port);
    let token = raw_token.unwrap_or("YOUR_TOKEN");
    let how = match bot.kind {
        BotKind::Hermes => format!(
            "Connect Hermes: run `hermes mcp add gray --url {url}`, say yes when it asks about authentication, and paste this token:\n   {token}\n   Then start a new Hermes chat or run /reload mcp."
        ),
        BotKind::Mausbot => format!(
            "Connect OpenMausBot: open Apps > MCP servers > Add MCP server, paste this line, then press Add:\n   claude mcp add --transport http gray {url} --header \"Authorization: Bearer {token}\""
        ),
        BotKind::Openclaw => format!(
            "Connect OpenClaw: run this command:\n   openclaw mcp add gray --url {url} --transport streamable-http --header \"Authorization=Bearer {token}\""
        ),
        _ => format!(
            "Connect {}: add a custom MCP server with these details:\n   URL:    {url}\n   Header: Authorization: Bearer {token}",
            bot.kind.label()
        ),
    };
    format!(
        "{how}\n\n3. Ask it to message Gray. Approve the message on the Bots page, then ask it to read Gray's reply.\n"
    )
}

pub fn format_setup_instructions(cfg: &BotsConfig, bot: &BotRecord) -> String {
    if bot.kind.local() {
        return format!(
            "1. Start Gray's bot server: press Start on the Bots page, or run `gray bots serve --port {}`.\n\n2. {}\nTokens are stored hashed, so YOUR_TOKEN can't be filled in here. `gray bots rotate {}` makes a new one and prints these steps with it.\n",
            cfg.port,
            local_steps(cfg, bot, None),
            bot.name
        );
    }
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
        BotKind::Muse => format!(
            "4. Connect Meta Muse:\n\
             - In a Muse chat, ask: Connect to my custom MCP server at {mcp_url}\n\
             - Approve the sign-in it shows; on Gray's page, {pairing_hint}.\n\
             - Muse has no documented way for Gray to message it first; it calls `bot_read_replies`.\n"
        ),
        BotKind::Manus => format!(
            "4. Connect Manus:\n\
             - Open Connectors, add a Custom MCP server and enter {mcp_url}\n\
             - Sign in when asked ({pairing_hint}), or use the header `{bearer_hint}`.\n\
             - Manus picks up replies by calling `bot_read_replies`.\n"
        ),
        _ => format!(
            "4. Connect your MCP client:\n\
             - Streamable HTTP MCP URL: {mcp_url}\n\
             - Authentication: OAuth 2.1 (PKCE S256 + DCR/CIMD; {pairing_hint}) OR HTTP header `{bearer_hint}`.\n\
             - Optional outbound webhook: `gray bots webhook {} <WEBHOOK_URL> --token <TOKEN>`.\n",
            bot.name
        ),
    }
}
