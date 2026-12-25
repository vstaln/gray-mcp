use std::io::{IsTerminal, Write};
use std::path::Path;

use anyhow::{Context, anyhow, ensure};
use clap::Subcommand;
use url::Url;

use crate::bots::deliver::{push_reply_to_bot, run_bot_turn, validate_public_https_url};
use crate::bots::http;
use crate::bots::page;
use crate::bots::setup::{effective_public_url, format_add_instructions, format_setup_instructions, tunnel_commands};
use crate::bots::store::{
    BotKind, BotsConfig, PAIRING_TTL_SECS, PendingAuth, RequestStatus, add_bot, append_session_message,
    ensure_bot_session, load_config, load_oauth, load_queue, load_subscriptions, new_pairing_code, now_secs,
    remove_bot, rotate_bot, save_config, save_oauth, save_queue, validate_bot_name, visible_text,
};

#[derive(Subcommand, Debug)]
pub enum BotsCmd {
    Add {
        name: String,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        port: Option<u16>,
    },
    List,
    Remove {
        name: String,
    },
    Rotate {
        name: String,
    },
    Setup {
        name: String,
    },
    Url {
        url: Option<String>,
        #[arg(long)]
        clear: bool,
    },
    Pair {
        name: String,
    },
    Webhook {
        name: String,
        url: Option<String>,
        #[arg(long)]
        token: Option<String>,
        #[arg(long)]
        clear: bool,
    },
    Serve {
        #[arg(long)]
        port: Option<u16>,
        #[arg(long)]
        public_url: Option<String>,
    },
    Approvals,
    Approve {
        request_id: String,
    },
    Deny {
        request_id: String,
    },
    ApproveAuth {
        auth_id: String,
        bot: Option<String>,
        #[arg(long)]
        yes: bool,
    },
    DenyAuth {
        auth_id: String,
    },
    Send {
        name: String,
        #[arg(required = true, trailing_var_arg = true)]
        message: Vec<String>,
    },
    Page {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

pub async fn run(cmd: BotsCmd) -> anyhow::Result<()> {
    let home = crate::gray_home()?;
    match cmd {
        BotsCmd::Add { name, kind, port } => {
            if let Some(p) = port {
                let mut cfg = load_config(&home)?;
                cfg.port = p;
                save_config(&home, &cfg)?;
            }
            let kind_override = kind.as_deref().map(BotKind::parse_opt).transpose()?;
            let created = add_bot(&home, &name, kind_override)?;
            let cfg = load_config(&home)?;
            print!(
                "{}",
                format_add_instructions(
                    &cfg,
                    &created.record,
                    &created.raw_token,
                    &created.raw_pairing_code,
                    &created.raw_client_secret,
                )
            );
        }
        BotsCmd::List => {
            print!("{}", format_list(&home)?);
        }
        BotsCmd::Remove { name } => {
            let removed = remove_bot(&home, &name)?;
            println!(
                "Removed bot '{}' ({}). All static tokens, OAuth tokens, and event subscriptions were revoked immediately.",
                removed.name, removed.display_name
            );
        }
        BotsCmd::Rotate { name } => {
            let rotated = rotate_bot(&home, &name)?;
            let cfg = load_config(&home)?;
            println!(
                "Rotated credentials for '{}' (previous tokens and OAuth sessions revoked).\n",
                rotated.record.name
            );
            print!(
                "{}",
                format_add_instructions(
                    &cfg,
                    &rotated.record,
                    &rotated.raw_token,
                    &rotated.raw_pairing_code,
                    &rotated.raw_client_secret,
                )
            );
        }
        BotsCmd::Setup { name } => {
            let name = validate_bot_name(&name)?;
            let cfg = load_config(&home)?;
            let bot = cfg.bots.get(&name).ok_or_else(|| anyhow!("no bot named '{name}'"))?;
            print!("{}", format_setup_instructions(&cfg, bot));
        }
        BotsCmd::Url { url, clear } => {
            let mut cfg = load_config(&home)?;
            if clear {
                cfg.public_url = None;
                save_config(&home, &cfg)?;
                println!("Cleared configured public URL.");
                return Ok(());
            }
            match url {
                Some(raw) => {
                    let parsed = Url::parse(raw.trim()).context("invalid URL")?;
                    ensure!(parsed.scheme() == "https", "public URL must use https://");
                    ensure!(parsed.host_str().is_some(), "public URL must include a host");
                    let clean = raw.trim().trim_end_matches('/').to_string();
                    cfg.public_url = Some(clean.clone());
                    save_config(&home, &cfg)?;
                    println!("Saved public HTTPS URL: {clean}");
                    println!("MCP endpoint URL: {clean}/mcp");
                }
                None => {
                    let (effective, known) = effective_public_url(&cfg);
                    let (funnel, cf) = tunnel_commands(cfg.port);
                    println!("Endpoint URL: {effective}/mcp{}", if known { "" } else { " (not configured yet)" });
                    println!("Preferred tunnel: {funnel}");
                    println!("Alternative:      {cf}");
                }
            }
        }
        BotsCmd::Pair { name } => {
            let (bot, code) = new_pairing_code(&home, &name)?;
            println!(
                "Pairing code for '{}': {code}\nIt works once and expires in {} minutes. Any earlier code for this bot no longer works.",
                bot.name,
                PAIRING_TTL_SECS / 60
            );
        }
        BotsCmd::Webhook { name, url, token, clear } => {
            let name = validate_bot_name(&name)?;
            let mut cfg = load_config(&home)?;
            let bot = cfg.bots.get_mut(&name).ok_or_else(|| anyhow!("no bot named '{name}'"))?;
            if clear {
                bot.webhook_url = None;
                bot.webhook_token = None;
                save_config(&home, &cfg)?;
                println!("Cleared outbound webhook for '{name}'.");
                return Ok(());
            }
            let raw_url = url.ok_or_else(|| anyhow!("provide a public https:// webhook URL or --clear"))?;
            let _ = validate_public_https_url(&raw_url).await?;
            bot.webhook_url = Some(raw_url.clone());
            bot.webhook_token = token.filter(|t| !t.is_empty());
            save_config(&home, &cfg)?;
            println!("Saved outbound webhook for '{name}' -> {raw_url}");
        }
        BotsCmd::Serve { port, public_url } => {
            let mut cfg = load_config(&home)?;
            let effective_port = port.unwrap_or(cfg.port);
            if cfg.port != effective_port {
                cfg.port = effective_port;
                let _ = save_config(&home, &cfg);
            }
            http::serve(home, effective_port, public_url).await?;
        }
        BotsCmd::Approvals => {
            print!("{}", format_approvals(&home)?);
        }
        BotsCmd::Approve { request_id } => {
            let out = approve_request(&home, &request_id).await?;
            println!("{out}");
        }
        BotsCmd::Deny { request_id } => {
            let out = deny_request(&home, &request_id)?;
            println!("{out}");
        }
        BotsCmd::ApproveAuth { auth_id, bot, yes } => {
            let cfg = load_config(&home)?;
            let oauth = load_oauth(&home)?;
            let pending = oauth.pending.get(&auth_id).ok_or_else(|| anyhow!("no pending OAuth request '{auth_id}'"))?;
            let bot = bot.or_else(|| pending.bot_hint.clone()).ok_or_else(|| {
                anyhow!("this sign-in did not ask for a bot; name one: gray bots approve-auth {auth_id} <bot>")
            })?;
            println!("{}\nApproving gives it access as: {bot}", describe_auth(&cfg, pending));
            if !yes {
                ensure!(
                    std::io::stdin().is_terminal(),
                    "not approved; run this in a terminal to confirm, or add --yes"
                );
                print!("Approve this sign-in? [y/N] ");
                std::io::stdout().flush()?;
                let mut answer = String::new();
                std::io::stdin().read_line(&mut answer)?;
                ensure!(matches!(answer.trim(), "y" | "Y" | "yes"), "not approved");
            }
            println!("{}", approve_oauth_request(&home, &auth_id, &bot)?);
        }
        BotsCmd::DenyAuth { auth_id } => {
            let out = deny_oauth_request(&home, &auth_id)?;
            println!("{out}");
        }
        BotsCmd::Send { name, message } => {
            let text = message.join(" ");
            let out = send_outbound_message(&home, &name, &text).await?;
            println!("{out}");
        }
        BotsCmd::Page { args } => {
            page::run(&home, &args).await?;
        }
    }
    Ok(())
}

pub fn format_list(home: &Path) -> anyhow::Result<String> {
    let cfg = load_config(home)?;
    if cfg.bots.is_empty() {
        return Ok(
            "No bots yet. Add one by name, for example `gray bots add hermes` or `gray bots add dots`.\n".into()
        );
    }
    let queue = load_queue(home).unwrap_or_default();
    let subs = load_subscriptions(home).unwrap_or_default();
    let now = now_secs();
    let (base, _) = effective_public_url(&cfg);
    let mut out = format!("MCP endpoint: {base}/mcp (local bind 127.0.0.1:{})\n\n", cfg.port);
    for bot in cfg.bots.values() {
        let pending = queue.requests.iter().filter(|r| r.bot == bot.name && r.status == RequestStatus::Pending).count();
        let active_oauth = bot.oauth_tokens.iter().filter(|t| t.expires_at > now).count();
        let active_subs = subs.items.values().filter(|s| s.bot == bot.name && s.expires_at > now).count();
        let push = if active_subs > 0 {
            format!("MCP Events ({active_subs} active)")
        } else if bot.webhook_url.is_some() {
            "webhook configured".into()
        } else {
            bot.kind.push_summary().into()
        };
        out.push_str(&format!(
            "{:<14} {:<16} oauth={} pending={} push=[{}] session={}\n",
            bot.name,
            bot.kind.label(),
            active_oauth,
            pending,
            push,
            bot.session_id
        ));
    }
    Ok(out)
}

pub fn redirect_host(p: &PendingAuth) -> String {
    Url::parse(&p.redirect_uri)
        .ok()
        .and_then(|u| u.host_str().map(|h| u.port().map_or_else(|| h.to_string(), |n| format!("{h}:{n}"))))
        .unwrap_or_else(|| "unknown".into())
}

pub fn describe_auth(cfg: &BotsConfig, p: &PendingAuth) -> String {
    let one_line = |s: &str| visible_text(&s.replace(['\n', '\t'], " "));
    let bot = match p.bot_hint.as_deref() {
        Some(name) => cfg.bots.get(name).map_or_else(|| name.to_string(), |b| format!("{} ({name})", b.display_name)),
        None => "none named".into(),
    };
    format!(
        "Client name:   {} (chosen by the caller, not verified)\nClient id:     {}\nRedirect host: {}\nRequested bot: {bot}\nScope:         {}",
        one_line(p.client_name.as_deref().unwrap_or("none given")),
        one_line(&p.client_id),
        redirect_host(p),
        one_line(&p.scope),
    )
}

pub fn format_approvals(home: &Path) -> anyhow::Result<String> {
    let cfg = load_config(home)?;
    let queue = load_queue(home)?;
    let oauth = load_oauth(home)?;
    let now = now_secs();
    let pending_msgs: Vec<_> = queue.requests.iter().filter(|r| r.status == RequestStatus::Pending).collect();
    let pending_auth: Vec<_> = oauth
        .pending
        .values()
        .filter(|p| !p.used && !p.denied && p.approved_bot.is_none() && p.expires_at > now)
        .collect();
    if pending_msgs.is_empty() && pending_auth.is_empty() {
        return Ok("No pending bot messages or OAuth logins.\n".into());
    }
    let mut out = String::new();
    if !pending_msgs.is_empty() {
        out.push_str("Pending bot messages:\n");
        for r in pending_msgs {
            out.push_str(&format!("  {}  [{}]  full message:\n", r.id, r.bot));
            for line in visible_text(&r.text).lines() {
                out.push_str(&format!("    | {line}\n"));
            }
            out.push_str(&format!("    approve: gray bots approve {}   |   deny: gray bots deny {}\n", r.id, r.id));
        }
    }
    if !pending_auth.is_empty() {
        out.push_str("Pending OAuth logins:\n");
        for p in pending_auth {
            let hint = p.bot_hint.as_deref().unwrap_or("<bot>");
            out.push_str(&format!("  {}\n", p.id));
            for line in describe_auth(&cfg, p).lines() {
                out.push_str(&format!("    | {line}\n"));
            }
            out.push_str(&format!(
                "    approve: gray bots approve-auth {} {hint}   |   deny: gray bots deny-auth {}\n",
                p.id, p.id
            ));
        }
    }
    Ok(out)
}

pub async fn approve_request(home: &Path, request_id: &str) -> anyhow::Result<String> {
    let mut queue = load_queue(home)?;
    let idx = queue
        .requests
        .iter()
        .position(|r| r.id == request_id)
        .ok_or_else(|| anyhow!("no request with id '{request_id}'"))?;
    ensure!(
        queue.requests[idx].status == RequestStatus::Pending,
        "request '{}' is not pending",
        queue.requests[idx].id
    );
    let req_id = queue.requests[idx].id.clone();
    let bot_name = queue.requests[idx].bot.clone();
    let text = queue.requests[idx].text.clone();

    let cfg = load_config(home)?;
    let bot = cfg.bots.get(&bot_name).cloned().ok_or_else(|| anyhow!("bot '{bot_name}' no longer exists"))?;

    queue.requests[idx].status = RequestStatus::Running;
    queue.requests[idx].updated_at = now_secs();
    save_queue(home, &queue)?;

    let outcome = run_bot_turn(home, &bot, &text).await;
    let mut queue = load_queue(home)?;
    let Some(item) = queue.requests.iter_mut().find(|r| r.id == req_id) else {
        return Err(anyhow!("request '{req_id}' vanished during execution"));
    };
    match outcome {
        Ok(reply) => {
            item.status = RequestStatus::Done;
            item.reply = Some(reply.clone());
            item.error = None;
            item.updated_at = now_secs();
            save_queue(home, &queue)?;
            let notes = push_reply_to_bot(home, &bot, &reply).await;
            let push_note = if notes.is_empty() {
                format!("Reply stored in '{}' chat ({}).", bot.display_name, bot.session_id)
            } else {
                format!("Reply stored in '{}' chat ({}); {}.", bot.display_name, bot.session_id, notes.join("; "))
            };
            Ok(format!("Approved {req_id} for '{bot_name}'.\n{push_note}\n\n{reply}"))
        }
        Err(e) => {
            item.status = RequestStatus::Failed;
            item.error = Some(e.to_string());
            item.updated_at = now_secs();
            save_queue(home, &queue)?;
            Err(anyhow!("request {req_id} failed: {e}"))
        }
    }
}

pub fn deny_request(home: &Path, request_id: &str) -> anyhow::Result<String> {
    let mut queue = load_queue(home)?;
    let item = queue
        .requests
        .iter_mut()
        .find(|r| r.id == request_id)
        .ok_or_else(|| anyhow!("no request with id '{request_id}'"))?;
    ensure!(item.status == RequestStatus::Pending, "request '{request_id}' is not pending");
    item.status = RequestStatus::Denied;
    item.updated_at = now_secs();
    let bot = item.bot.clone();
    save_queue(home, &queue)?;
    Ok(format!("Denied request {request_id} from '{bot}'."))
}

pub fn approve_oauth_request(home: &Path, auth_id: &str, raw_bot: &str) -> anyhow::Result<String> {
    let bot_name = validate_bot_name(raw_bot)?;
    let cfg = load_config(home)?;
    ensure!(cfg.bots.contains_key(&bot_name), "no bot named '{bot_name}'");
    let mut oauth = load_oauth(home)?;
    let pending = oauth.pending.get_mut(auth_id).ok_or_else(|| anyhow!("no pending OAuth request '{auth_id}'"))?;
    ensure!(
        !pending.used && !pending.denied && pending.expires_at > now_secs(),
        "OAuth request expired or already handled"
    );
    pending.approved_bot = Some(bot_name.clone());
    save_oauth(home, &oauth)?;
    Ok(format!("Approved OAuth login {auth_id} for bot '{bot_name}'. Click Approve in the browser window to finish."))
}

pub fn deny_oauth_request(home: &Path, auth_id: &str) -> anyhow::Result<String> {
    let mut oauth = load_oauth(home)?;
    let pending = oauth.pending.get_mut(auth_id).ok_or_else(|| anyhow!("no pending OAuth request '{auth_id}'"))?;
    pending.denied = true;
    save_oauth(home, &oauth)?;
    Ok(format!("Denied OAuth login {auth_id}."))
}

pub async fn send_outbound_message(home: &Path, raw_name: &str, message: &str) -> anyhow::Result<String> {
    let name = validate_bot_name(raw_name)?;
    let trimmed = message.trim();
    ensure!(!trimmed.is_empty(), "message must not be empty");
    let cfg = load_config(home)?;
    let bot = cfg.bots.get(&name).cloned().ok_or_else(|| anyhow!("no bot named '{name}'"))?;
    ensure_bot_session(home, &bot.session_id, &bot.display_name)?;
    append_session_message(home, &bot.session_id, "assistant", trimmed)?;
    let notes = push_reply_to_bot(home, &bot, trimmed).await;
    if notes.is_empty() {
        Ok(format!(
            "Saved message to '{}' ({}). No active push subscription or webhook is configured; the bot will pick it up next time it calls bot_read_replies.",
            bot.display_name, bot.session_id
        ))
    } else {
        Ok(format!("Saved message to '{}' ({}) and pushed: {}.", bot.display_name, bot.session_id, notes.join("; ")))
    }
}

pub async fn run_slash(argv: &[String]) -> String {
    let home = match crate::gray_home() {
        Ok(h) => h,
        Err(e) => return format!("bots: {e}"),
    };
    let head = argv.first().map(String::as_str).unwrap_or("");
    let res: anyhow::Result<String> = match head {
        "" | "list" => format_list(&home),
        "approvals" => format_approvals(&home),
        "approve" => match argv.get(1) {
            Some(id) => approve_request(&home, id).await,
            None => Err(anyhow!("usage: /bots approve <id>; /bots approvals shows each waiting message in full")),
        },
        "deny" => match argv.get(1) {
            Some(id) => deny_request(&home, id),
            None => Err(anyhow!("usage: /bots deny <request_id>")),
        },
        "send" if argv.len() >= 3 => {
            send_outbound_message(&home, &argv[1], &argv[2..].join(" ")).await
        }
        "setup" => match argv.get(1) {
            Some(name) => {
                let name = match validate_bot_name(name) {
                    Ok(n) => n,
                    Err(e) => return format!("bots: {e}"),
                };
                match load_config(&home) {
                    Ok(cfg) => match cfg.bots.get(&name) {
                        Some(bot) => Ok(format_setup_instructions(&cfg, bot)),
                        None => Err(anyhow!("no bot named '{name}'")),
                    },
                    Err(e) => Err(e),
                }
            }
            None => Err(anyhow!("usage: /bots setup <name>")),
        },
        _ => Ok(
            "Usage: /bots [list | approvals | approve <id> | deny <id> | setup <name> | send <name> <message>]\nRun `gray bots add <hermes|mausbot|dots|duet|grok|name>` or `gray bots serve` in your terminal to manage credentials and start the HTTP server."
                .into(),
        ),
    };
    match res {
        Ok(s) => s,
        Err(e) => format!("bots: {e}"),
    }
}
