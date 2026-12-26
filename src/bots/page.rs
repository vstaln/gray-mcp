use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{anyhow, ensure};
use serde_json::{Value, json};
use url::Url;

use crate::bots::cli::{
    approve_oauth_request, approve_request, deny_oauth_request, deny_request, describe_auth, redirect_host,
    send_outbound_message,
};
use crate::bots::service;
use crate::bots::setup::{effective_public_url, format_add_instructions, format_setup_instructions, tunnel_commands};
use crate::bots::store::{
    BotRecord, PAIRING_TTL_SECS, RequestStatus, add_bot, bots_dir, load_config, load_oauth, load_queue,
    load_subscriptions, new_pairing_code, now_secs, remove_bot, rotate_bot, update_config, validate_bot_name,
    visible_text, write_private,
};

const NOTE_TTL_SECS: u64 = 20;

pub fn declared() -> Value {
    json!({
        "id": "bots",
        "title": "Bots",
        "description": "Let other AI assistants message Gray, with your approval",
        "icon": "bot",
        "argv": ["bots", "page"],
    })
}

pub async fn run(home: &Path, args: &[String]) -> anyhow::Result<()> {
    let head = args.first().map(String::as_str).unwrap_or("");
    match head {
        "" => {
            let page = render_main(home)?;
            println!("{}", serde_json::to_string(&page)?);
        }
        "show" => {
            let name = args.get(1).ok_or_else(|| anyhow!("missing bot name"))?;
            let page = render_bot(home, name)?;
            println!("{}", serde_json::to_string(&page)?);
        }
        "add" => {
            let raw = args[1..].join(" ");
            let name = raw
                .split_whitespace()
                .next()
                .ok_or_else(|| anyhow!("enter a bot name, such as hermes, mausbot, dots or duet"))?;
            let created = add_bot(home, name, None)?;
            let cfg = load_config(home)?;
            let full = format_add_instructions(
                &cfg,
                &created.record,
                &created.raw_token,
                &created.raw_pairing_code,
                &created.raw_client_secret,
            );
            let note = if copy_to_clipboard(&full) {
                format!("Added '{}' and copied one-time setup + credentials to clipboard.", created.record.display_name)
            } else {
                format!(
                    "Added '{}'. Clipboard unavailable; run `gray bots rotate {}` in terminal to print fresh credentials.",
                    created.record.display_name, created.record.name
                )
            };
            save_ui_note(home, &note);
        }
        "start" => save_ui_note(home, &service::start(home)?),
        "stop" => save_ui_note(home, &service::stop(home)?),
        "remove" => {
            let name = args.get(1).ok_or_else(|| anyhow!("missing bot name"))?;
            let removed = remove_bot(home, name)?;
            save_ui_note(home, &format!("Removed '{}' and revoked all credentials.", removed.display_name));
        }
        "copy-setup" => {
            let name = validate_bot_name(args.get(1).ok_or_else(|| anyhow!("missing bot name"))?)?;
            let cfg = load_config(home)?;
            let bot = cfg.bots.get(&name).ok_or_else(|| anyhow!("no bot named '{name}'"))?;
            let text = format_setup_instructions(&cfg, bot);
            if copy_to_clipboard(&text) {
                save_ui_note(home, &format!("Copied setup for '{}' to clipboard.", bot.display_name));
            } else {
                return Err(anyhow!(
                    "no clipboard utility found (tried wl-copy, xclip, xsel, pbcopy); run `gray bots setup {name}`"
                ));
            }
        }
        "rotate-copy" => {
            let name = args.get(1).ok_or_else(|| anyhow!("missing bot name"))?;
            let rotated = rotate_bot(home, name)?;
            let cfg = load_config(home)?;
            let text = format_add_instructions(
                &cfg,
                &rotated.record,
                &rotated.raw_token,
                &rotated.raw_pairing_code,
                &rotated.raw_client_secret,
            );
            if copy_to_clipboard(&text) {
                save_ui_note(
                    home,
                    &format!(
                        "Rotated '{}' credentials and copied fresh setup to clipboard.",
                        rotated.record.display_name
                    ),
                );
            } else {
                return Err(anyhow!(
                    "rotated credentials, but no clipboard utility found; run `gray bots rotate {}` in terminal",
                    rotated.record.name
                ));
            }
        }
        "copy-local" => {
            let url = format!("http://127.0.0.1:{}/mcp", load_config(home)?.port);
            ensure!(copy_to_clipboard(&url), "clipboard unavailable; the address is {url}");
            save_ui_note(home, &format!("Copied {url}."));
        }
        "copy-funnel" => {
            let cfg = load_config(home)?;
            let (funnel, _) = tunnel_commands(cfg.port);
            if copy_to_clipboard(&funnel) {
                save_ui_note(home, &format!("Copied `{funnel}` to clipboard."));
            } else {
                return Err(anyhow!("clipboard unavailable; run `{funnel}` in your terminal"));
            }
        }
        "set-url" => {
            let raw = args[1..].join(" ").trim().to_string();
            if raw.is_empty() || raw.eq_ignore_ascii_case("clear") {
                update_config(home, |cfg| {
                    cfg.public_url = None;
                    Ok(())
                })?;
                save_ui_note(home, "Cleared custom public HTTPS URL.");
            } else {
                let parsed = Url::parse(&raw)?;
                ensure!(parsed.scheme() == "https", "URL must start with https://");
                ensure!(parsed.host_str().is_some(), "URL must include a hostname");
                let clean = raw.trim_end_matches('/').to_string();
                update_config(home, |cfg| {
                    cfg.public_url = Some(clean.clone());
                    Ok(())
                })?;
                save_ui_note(home, &format!("Saved public HTTPS URL {clean}."));
            }
        }
        "pair-copy" => {
            let name = args.get(1).ok_or_else(|| anyhow!("missing bot name"))?;
            let (bot, code) = new_pairing_code(home, name)?;
            if copy_to_clipboard(&code) {
                save_ui_note(
                    home,
                    &format!(
                        "Copied a new pairing code for '{}'. It works once and expires in {} minutes.",
                        bot.display_name,
                        PAIRING_TTL_SECS / 60
                    ),
                );
            } else {
                return Err(anyhow!("no clipboard utility found; run `gray bots pair {}` in a terminal", bot.name));
            }
        }
        "approve" => {
            let id = args.get(1).ok_or_else(|| anyhow!("missing request id"))?;
            let _ = approve_request(home, id).await?;
            save_ui_note(home, &format!("Approved request {id} and sent reply."));
        }
        "deny" => {
            let id = args.get(1).ok_or_else(|| anyhow!("missing request id"))?;
            let _ = deny_request(home, id)?;
            save_ui_note(home, &format!("Denied request {id}."));
        }
        "approve-auth" => {
            let auth_id = args.get(1).ok_or_else(|| anyhow!("missing auth id"))?;
            let bot = args.get(2).ok_or_else(|| anyhow!("missing bot name"))?;
            let _ = approve_oauth_request(home, auth_id, bot)?;
            save_ui_note(home, &format!("Approved OAuth login for '{bot}'. Click Approve in the browser."));
        }
        "deny-auth" => {
            let auth_id = args.get(1).ok_or_else(|| anyhow!("missing auth id"))?;
            let _ = deny_oauth_request(home, auth_id)?;
            save_ui_note(home, &format!("Denied OAuth login {auth_id}."));
        }
        "send" => {
            let name = args.get(1).ok_or_else(|| anyhow!("missing bot name"))?;
            let msg = args[2..].join(" ");
            let summary = send_outbound_message(home, name, &msg).await?;
            save_ui_note(home, &summary);
        }
        other => return Err(anyhow!("unknown bots page action '{other}'")),
    }
    Ok(())
}

fn render_main(home: &Path) -> anyhow::Result<Value> {
    let cfg = load_config(home)?;
    let queue = load_queue(home).unwrap_or_default();
    let oauth = load_oauth(home).unwrap_or_default();
    let subs = load_subscriptions(home).unwrap_or_default();
    let now = now_secs();
    let running = service::listening(cfg.port);
    let (base_url, known_url) = effective_public_url(&cfg);
    let (funnel_cmd, cf_cmd) = tunnel_commands(cfg.port);

    let pending_msgs: Vec<_> = queue.requests.iter().filter(|r| r.status == RequestStatus::Pending).collect();
    let pending_auth: Vec<_> = oauth
        .pending
        .values()
        .filter(|p| !p.used && !p.denied && p.approved_bot.is_none() && p.expires_at > now)
        .collect();
    let badge = pending_msgs.len() + pending_auth.len();

    let mut sections = Vec::new();

    if let Some(note) = load_ui_note(home) {
        sections.push(json!({
            "title": "Status",
            "rows": [{
                "id": "ui-note",
                "title": note,
                "detail": "just now",
                "tone": "ok",
            }]
        }));
    }

    if !pending_msgs.is_empty() || !pending_auth.is_empty() {
        let mut rows = Vec::new();
        for r in &pending_msgs {
            let bot_label = cfg.bots.get(&r.bot).map(|b| b.display_name.as_str()).unwrap_or(&r.bot);
            rows.push(json!({
                "id": format!("req-{}", r.id),
                "title": format!("Message from {bot_label}"),
                "detail": format!("Waiting for approval ({})", ago(r.created_at, now)),
                "text": literal_block(&r.text),
                "tone": "warn",
                "actions": [
                    {"label": "Approve", "primary": true, "argv": ["bots", "page", "approve", r.id]},
                    {"label": "Deny", "argv": ["bots", "page", "deny", r.id]},
                ]
            }));
        }
        for p in &pending_auth {
            let targets: Vec<&str> = match p.bot_hint.as_deref() {
                Some(name) => vec![name],
                None => cfg.bots.keys().map(String::as_str).collect(),
            };
            let host = redirect_host(p);
            let mut actions = Vec::new();
            for target_bot in targets {
                actions.push(json!({
                    "label": format!("Approve for {target_bot}"),
                    "primary": true,
                    "confirm": format!("Give {host} access as {target_bot}?"),
                    "argv": ["bots", "page", "approve-auth", p.id, target_bot],
                }));
            }
            actions.push(json!({
                "label": "Deny",
                "argv": ["bots", "page", "deny-auth", p.id],
            }));
            rows.push(json!({
                "id": format!("auth-{}", p.id),
                "title": format!("Sign-in request returning to {host}"),
                "detail": format!("Waiting for approval ({})", ago(p.created_at, now)),
                "text": literal_block(&describe_auth(&cfg, p)),
                "tone": "warn",
                "actions": actions,
            }));
        }
        sections.push(json!({
            "title": "Pending approvals",
            "rows": rows,
        }));
    }

    let bot_rows: Vec<Value> = cfg
        .bots
        .values()
        .map(|bot| {
            let pending = queue
                .requests
                .iter()
                .filter(|r| r.bot == bot.name && r.status == RequestStatus::Pending)
                .count();
            let oauth_n = bot.oauth_tokens.iter().filter(|t| t.expires_at > now).count();
            let sub_n = subs
                .items
                .values()
                .filter(|s| s.bot == bot.name && s.expires_at > now)
                .count();
            let mut parts = vec![
                "approval required".to_string(),
                if oauth_n > 0 {
                    format!("signed in ({oauth_n})")
                } else if bot.last_seen_at.is_some() {
                    "connected".to_string()
                } else {
                    "not connected yet".to_string()
                },
            ];
            if sub_n > 0 {
                parts.push(format!("MCP Events active ({sub_n})"));
            } else if bot.webhook_url.is_some() {
                parts.push("webhook push set".to_string());
            } else {
                parts.push(crate::bots::presets::wake_summary(home, bot).to_string());
            }
            if let Some(seen) = bot.last_seen_at {
                parts.push(format!("seen {}", ago(seen, now)));
            }
            if pending > 0 {
                parts.push(format!("{pending} pending"));
            }
            json!({
                "id": format!("bot-{}", bot.name),
                "title": bot.display_name,
                "detail": parts.join(" · "),
                "chat": bot.session_id,
                "tone": if pending > 0 { "warn" } else if oauth_n > 0 && running { "ok" } else { "" },
                "open": ["bots", "page", "show", bot.name],
                "actions": [
                    {"label": "Open chat", "session": bot.session_id},
                    {"label": "Copy setup", "icon": "copy", "argv": ["bots", "page", "copy-setup", bot.name]},
                    {"label": "Remove", "confirm": "Remove this bot and revoke its credentials?", "argv": ["bots", "page", "remove", bot.name]},
                ]
            })
        })
        .collect();

    sections.push(json!({
        "title": "Connected bots",
        "empty": "No bots added yet. Click Add bot and enter its name, such as hermes, mausbot, dots or duet.",
        "rows": bot_rows,
    }));

    let endpoint_status = if running {
        format!("Listening on 127.0.0.1:{}", cfg.port)
    } else {
        "Bots can't reach Gray until you start it".to_string()
    };
    sections.push(json!({
        "title": "Server",
        "fold": !cfg.bots.is_empty() && running && (known_url || cfg.bots.values().all(|b| crate::bots::presets::is_local(home, b))),
        "rows": [
            {
                "id": "srv-status",
                "title": if running { "Running" } else { "Stopped" },
                "detail": endpoint_status,
                "tone": if running { "ok" } else { "warn" },
                "actions": [match (running, service::owned_pid(home)) {
                    (false, _) => json!({"label": "Start", "primary": true, "argv": ["bots", "page", "start"]}),
                    (true, Some(_)) => json!({"label": "Stop", "argv": ["bots", "page", "stop"]}),
                    (true, None) => json!({"label": "Copy address", "icon": "copy", "argv": ["bots", "page", "copy-local"]}),
                }],
            },
            {
                "id": "public-url",
                "title": format!("Public address: {base_url}/mcp"),
                "detail": if known_url { "Only for online assistants. Run the tunnel yourself; Gray never opens one." } else { "Only for online assistants. Start one of these, then set the address above." },
                "text": format!("Preferred (Tailscale Funnel): {funnel_cmd}\nAlternative (Cloudflare):     {cf_cmd}"),
                "actions": [
                    {"label": "Copy funnel cmd", "icon": "copy", "argv": ["bots", "page", "copy-funnel"]},
                ]
            }
        ]
    }));

    let mut page = json!({
        "version": 1,
        "about": "Let other AI assistants message Gray. Every message waits for your approval. Hermes, OpenMausBot, OpenBot and OpenClaw connect on this computer; ChatGPT, Claude, Grok, Muse and Manus also need a public address.",
        "actions": [
            {
                "label": "Add bot",
                "primary": true,
                "edit": "",
                "hint": "hermes, mausbot, openbot, openclaw, dots, duet, grok, muse, manus, or any name",
                "save": "Add",
                "argv": ["bots", "page", "add"],
            },
            {
                "label": "Set HTTPS URL",
                "edit": cfg.public_url.clone().unwrap_or_default(),
                "hint": "https://your-host.ts.net (or clear)",
                "save": "Save",
                "argv": ["bots", "page", "set-url"],
            }
        ],
        "sections": sections,
    });
    if badge > 0 {
        page["badge"] = json!(badge);
        page["notice"] = json!(format!("{badge} bot approval{} waiting in Gray", if badge == 1 { "" } else { "s" }));
    }
    Ok(page)
}

fn render_bot(home: &Path, raw_name: &str) -> anyhow::Result<Value> {
    let name = validate_bot_name(raw_name)?;
    let cfg = load_config(home)?;
    let bot = cfg.bots.get(&name).ok_or_else(|| anyhow!("no bot named '{name}'"))?;
    let setup = format_setup_instructions(&cfg, bot);
    Ok(json!({
        "version": 1,
        "title": bot.display_name,
        "about": format!("Bot '{}' ({}) — isolated session {}", bot.name, crate::bots::presets::label(home, bot), bot.session_id),
        "actions": [
            {"label": "Open chat", "primary": true, "session": bot.session_id},
            {"label": "Copy setup", "icon": "copy", "argv": ["bots", "page", "copy-setup", bot.name]},
            {"label": "New pairing code", "icon": "copy", "argv": ["bots", "page", "pair-copy", bot.name]},
            {"label": "Rotate & copy credentials", "confirm": "Revoke existing credentials and copy new ones?", "argv": ["bots", "page", "rotate-copy", bot.name]},
            {"label": "Message bot", "edit": "", "hint": "Message to post in this bot's chat (pushed if supported)", "save": "Send", "argv": ["bots", "page", "send", bot.name]},
            {"label": "Remove", "confirm": "Remove this bot and revoke its access?", "argv": ["bots", "page", "remove", bot.name]},
        ],
        "sections": [
            {
                "title": "Safety & delivery",
                "rows": [
                    {
                        "id": "policy",
                        "title": "Approval required",
                        "detail": "Every message from this bot waits for your approval on this computer.",
                    },
                    {
                        "id": "push",
                        "title": "Outbound initiation",
                        "detail": push_detail(home, bot),
                    }
                ]
            },
            {
                "title": "Setup instructions",
                "rows": [{
                    "id": "setup",
                    "title": format!("How to connect {}", bot.display_name),
                    "text": setup,
                }]
            }
        ]
    }))
}

fn literal_block(raw: &str) -> String {
    let text = visible_text(raw);
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}text\n{text}\n{fence}")
}

fn push_detail(home: &Path, bot: &BotRecord) -> String {
    if let Some(u) = &bot.webhook_url {
        format!("Webhook configured: {u}")
    } else {
        crate::bots::presets::wake_summary(home, bot).to_string()
    }
}

fn ago(ts: u64, now: u64) -> String {
    match now.saturating_sub(ts) / 60 {
        0 => "just now".into(),
        n @ 1..=59 => format!("{n} min ago"),
        n @ 60..=1439 => format!("{} h ago", n / 60),
        n => format!("{} d ago", n / 1440),
    }
}

fn note_path(home: &Path) -> PathBuf {
    bots_dir(home).join("ui-note.json")
}

fn save_ui_note(home: &Path, text: &str) {
    let payload = json!({"ts": now_secs(), "text": text});
    if let Ok(bytes) = serde_json::to_vec(&payload) {
        let _ = write_private(&note_path(home), &bytes);
    }
}

fn load_ui_note(home: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(note_path(home)).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let ts = v.get("ts")?.as_u64()?;
    if now_secs().saturating_sub(ts) > NOTE_TTL_SECS {
        return None;
    }
    v.get("text")?.as_str().map(str::to_string)
}

fn copy_to_clipboard(text: &str) -> bool {
    let candidates: &[(&str, &[&str])] = &[
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--input"]),
        ("pbcopy", &[]),
    ];
    for (bin, args) in candidates {
        if let Ok(mut child) =
            Command::new(bin).args(*args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            if child.wait().is_ok_and(|s| s.success()) {
                return true;
            }
        }
    }
    false
}
