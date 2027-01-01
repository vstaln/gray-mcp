use std::io::{IsTerminal, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail, ensure};
use clap::Subcommand;
use url::Url;

use crate::bots::a2a::{self, YOU};
use crate::bots::api;
use crate::bots::asks::{self, AskStatus};
use crate::bots::connect;
use crate::bots::data;
use crate::bots::deliver::{push_reply_to_bot, run_bot_turn, webhook_client};
use crate::bots::fixed;
use crate::bots::http;
use crate::bots::mine::{keep, pack::Pack};
use crate::bots::own;
use crate::bots::page;
use crate::bots::presets;
use crate::bots::questions;
use crate::bots::service;
use crate::bots::setup::{effective_public_url, format_add_instructions, format_setup_instructions, tunnel_commands};
use crate::bots::store::{
    ASKS_PER_DAY, BotRequest, BotsConfig, PAIRING_TTL_SECS, PendingAuth, RequestStatus, add_bot, load_config,
    load_oauth, load_queue, load_subscriptions, new_pairing_code, now_secs, remove_bot, rotate_bot, update_config,
    update_oauth, update_queue, validate_bot_name, visible_text,
};

use crate::bots::link;

const TEST_WAIT: Duration = Duration::from_secs(180);

#[derive(Subcommand, Debug)]
pub enum BotsCmd {
    #[command(about = "Add a bot under any name and show how to connect it")]
    Add {
        #[arg(help = "A short name for the bot")]
        name: String,
        #[arg(long, help = "Use the setup steps of a known kind, such as hermes")]
        kind: Option<String>,
        #[arg(long, help = "Change the port the bot server uses")]
        port: Option<u16>,
    },
    #[command(about = "Save one of your own bots as a file to send to someone")]
    Share {
        #[arg(help = "Its name")]
        name: String,
        #[arg(help = "A folder or file; your Downloads folder if left out")]
        to: Option<std::path::PathBuf>,
        #[arg(long, default_value = "", help = "What it does, in one short sentence")]
        about: String,
        #[arg(long, value_delimiter = ',', help = "Plugins it can't work without")]
        needs: Vec<String>,
        #[arg(long, default_value = "", help = "The name to show as its maker")]
        by: String,
    },
    #[command(about = "Add a bot that someone shared with you")]
    Take {
        #[arg(help = "The .bot.json file")]
        file: std::path::PathBuf,
        #[arg(long, help = "Do not ask to confirm")]
        yes: bool,
    },
    #[command(about = "List your bots")]
    List {
        #[arg(help = "Only this bot, with its chat")]
        name: Option<String>,
        #[arg(long, help = "As JSON, for a page that shows them")]
        json: bool,
    },
    #[command(about = "Remove a bot and take away its access")]
    Remove {
        #[arg(help = "The bot's name")]
        name: String,
    },
    #[command(about = "Give a bot a new token and cancel the old one")]
    Rotate {
        #[arg(help = "The bot's name")]
        name: String,
    },
    #[command(about = "Show how to connect a bot")]
    Setup {
        #[arg(help = "The bot's name")]
        name: String,
    },
    #[command(about = "Show or save the public address for online bots")]
    Url {
        #[arg(help = "An https address that leads to this computer")]
        url: Option<String>,
        #[arg(long, help = "Use a Tailscale address, which stays the same")]
        tailscale: bool,
        #[arg(long, help = "Forget the saved address")]
        clear: bool,
    },
    #[command(about = "Make a new one-time pairing code")]
    Pair {
        #[arg(help = "The bot's name")]
        name: String,
    },
    #[command(about = "Set the address Gray calls to wake a bot")]
    Webhook {
        #[arg(help = "The bot's name")]
        name: String,
        #[arg(help = "A public https address, or an http address on this computer")]
        url: Option<String>,
        #[arg(long, help = "Token sent in the Authorization header")]
        token: Option<String>,
        #[arg(long, help = "Secret used to sign what Gray sends")]
        secret: Option<String>,
        #[arg(long, help = "Stop waking this bot")]
        clear: bool,
    },
    #[command(about = "Set the A2A address where Gray talks to a bot")]
    Reach {
        #[arg(help = "The bot's name")]
        name: String,
        #[arg(help = "Its address, for example http://127.0.0.1:9900")]
        url: Option<String>,
        #[arg(long, help = "The key it gave Gray")]
        token: Option<String>,
        #[arg(long, help = "Forget the address and the key")]
        clear: bool,
    },
    #[command(about = "Save your key for an online service, such as Devin, read from standard input")]
    Key {
        #[arg(help = "The bot's name")]
        name: String,
        #[arg(long, help = "Forget the key")]
        clear: bool,
    },
    #[command(about = "Show or set how many times a day one chat may ask outside bots")]
    Limit {
        #[arg(value_parser = clap::value_parser!(u8).range(0..=100), help = "A number up to 100; 0 stops them")]
        times: Option<u8>,
    },
    #[command(about = "Show who asked which outside bot for what")]
    Asks,
    #[command(about = "Connect a bot in one step")]
    Connect {
        #[arg(help = "The bot's name, for example hermes")]
        name: String,
    },
    #[command(about = "Test whether Gray and a bot reach each other")]
    Test {
        #[arg(help = "The bot's name")]
        name: String,
    },
    #[command(about = "Turn a bot off, so that it and Gray cannot reach each other")]
    Off {
        #[arg(help = "The bot's name")]
        name: String,
    },
    #[command(about = "Start the bot server and keep it running")]
    Start,
    #[command(about = "Stop the bot server and keep it stopped")]
    Stop,
    #[command(about = "Run the bot server in this terminal")]
    Serve {
        #[arg(long, help = "Port to listen on")]
        port: Option<u16>,
        #[arg(long, help = "Public address to use for this run")]
        public_url: Option<String>,
    },
    #[command(about = "Show what is waiting for your approval")]
    Approvals,
    #[command(about = "Approve one message from a bot")]
    Approve {
        #[arg(help = "The id shown by approvals")]
        request_id: String,
    },
    #[command(about = "Answer a question that a bot asked you")]
    Answer {
        #[arg(help = "The question's id")]
        id: String,
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        text: Vec<String>,
    },
    #[command(about = "Turn down one message from a bot")]
    Deny {
        #[arg(help = "The id shown by approvals")]
        request_id: String,
    },
    #[command(about = "Approve a bot's sign-in")]
    ApproveAuth {
        #[arg(help = "The id shown by approvals")]
        auth_id: String,
        #[arg(help = "The bot to sign in as")]
        bot: Option<String>,
        #[arg(long, help = "Do not ask to confirm")]
        yes: bool,
    },
    #[command(about = "Turn down a bot's sign-in")]
    DenyAuth {
        #[arg(help = "The id shown by approvals")]
        auth_id: String,
    },
    #[command(about = "Send a message to a bot")]
    Send {
        #[arg(help = "The bot's name")]
        name: String,
        #[arg(required = true, trailing_var_arg = true, help = "The message")]
        message: Vec<String>,
    },
    #[command(about = "Carry one question to a bot", hide = true)]
    Deliver { id: String },
    #[command(about = "Draws the Bots page while it is open", hide = true)]
    Live,
    #[command(about = "Used by the Bots page", hide = true)]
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
                update_config(&home, |cfg| {
                    cfg.port = p;
                    Ok(())
                })?;
            }
            let created = add_bot(&home, &name, kind.as_deref())?;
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
        BotsCmd::Share { name, to, about, needs, by } => {
            let pack = Pack::of(&keep::find(&home, &name)?, &about, &needs, &by)?;
            println!("Saved {}. It holds this and nothing else:\n", pack.save(to.as_deref())?.display());
            println!("{}", serde_json::to_string_pretty(&pack.json())?);
        }
        BotsCmd::Take { file, yes } => {
            let pack = Pack::read(&file)?;
            println!("{}", pack.told(&home));
            if !yes {
                confirm("Add it?")?;
            }
            println!("Added {}. It is on the Bots page.", pack.add(&home)?.name);
        }
        BotsCmd::List { name, json } if json || name.is_some() => {
            println!("{}", data::all(&home, name.as_deref()).await?);
        }
        BotsCmd::List { .. } => {
            print!("{}", format_list(&home).await?);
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
        BotsCmd::Url { url, tailscale, clear } => {
            let cfg = load_config(&home)?;
            if tailscale {
                println!("{}", fixed::turn_on(&home)?);
                return Ok(());
            }
            if clear {
                fixed::turn_off(&home)?;
                update_config(&home, |cfg| {
                    cfg.public_url = None;
                    cfg.tunnel = false;
                    Ok(())
                })?;
                println!("Cleared configured public URL.");
                return Ok(());
            }
            match url {
                Some(raw) => {
                    let parsed = Url::parse(raw.trim()).context("invalid URL")?;
                    ensure!(parsed.scheme() == "https", "public URL must use https://");
                    ensure!(parsed.host_str().is_some(), "public URL must include a host");
                    let clean = raw.trim().trim_end_matches('/').to_string();
                    update_config(&home, |cfg| {
                        cfg.public_url = Some(clean.clone());
                        Ok(())
                    })?;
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
        BotsCmd::Webhook { name, url, token, secret, clear } => {
            let name = validate_bot_name(&name)?;
            if let Some(raw) = url.as_deref().filter(|_| !clear) {
                webhook_client(raw).await?;
            }
            if !clear && url.is_none() {
                return Err(anyhow!("Give the address that wakes the bot, or use --clear."));
            }
            update_config(&home, |cfg| {
                let bot = cfg.bots.get_mut(&name).ok_or_else(|| anyhow!("no bot named '{name}'"))?;
                bot.webhook_url = url.filter(|_| !clear);
                bot.webhook_token = token.filter(|t| !clear && !t.is_empty());
                bot.webhook_secret = secret.filter(|t| !clear && !t.is_empty());
                Ok(())
            })?;
            if clear {
                println!("Gray no longer wakes '{name}'.");
            } else {
                println!("Saved. Gray will now wake '{name}' when it has something for it.");
            }
        }
        BotsCmd::Reach { name, url, token, clear } => {
            let name = validate_bot_name(&name)?;
            if let Some(raw) = url.as_deref().filter(|_| !clear) {
                webhook_client(raw).await?;
            }
            ensure!(clear || url.is_some(), "Give the address of the bot, or use --clear.");
            let bot = update_config(&home, |cfg| {
                let bot = cfg.bots.get_mut(&name).ok_or_else(|| anyhow!("no bot named '{name}'"))?;
                bot.a2a_url = url.filter(|_| !clear);
                bot.a2a_token = token.filter(|t| !clear && !t.is_empty());
                Ok(bot.clone())
            })?;
            println!(
                "{}",
                match a2a::online(&bot).await {
                    None => format!("Gray no longer talks to '{name}' directly."),
                    Some(true) => format!("Saved. '{name}' is online."),
                    Some(false) => "Saved, but no A2A bot answers there right now.".into(),
                }
            );
        }
        BotsCmd::Key { name, clear } => {
            let name = validate_bot_name(&name)?;
            if clear {
                api::forget(&home, &name)?;
                println!("Gray no longer has a key for '{name}'.");
                return Ok(());
            }
            if let Some(service) = presets::of(&home, &link::record(&home, &name)?).and_then(|p| p.service) {
                eprintln!("{}\n{}\n\nPaste one line and press Enter:", service.steps, service.keys);
            }
            let mut given = String::new();
            std::io::stdin().read_line(&mut given)?;
            println!("{}", api::save(&home, &name, &given).await?);
        }
        BotsCmd::Limit { times } => {
            let limit = update_config(&home, |cfg| {
                cfg.asks_per_day = times.map(usize::from).or(cfg.asks_per_day);
                Ok(cfg.asks_per_day.unwrap_or(ASKS_PER_DAY))
            })?;
            println!(
                "One chat or bot may ask outside bots {limit} times a day. What you send yourself does not count."
            );
        }
        BotsCmd::Asks => {
            for a in asks::load(&home) {
                let state = serde_json::to_value(a.status)?;
                let text = visible_text(&a.text).split_whitespace().collect::<Vec<_>>().join(" ");
                let state = state.as_str().unwrap_or_default();
                println!("{} -> {} ({state}): {}", a.asker(), a.bot, text.chars().take(120).collect::<String>());
            }
        }
        BotsCmd::Deliver { id } => a2a::deliver(&home, &id).await?,
        BotsCmd::Connect { name } => println!("{}", connect::connect(&home, &name).await?),
        BotsCmd::Test { name } => test(&home, &name).await?,
        BotsCmd::Off { name } => println!("{}", connect::turn_off(&home, &name)?),
        BotsCmd::Start => println!("{}", service::start(&home)?),
        BotsCmd::Stop => println!("{}", service::stop(&home)?),
        BotsCmd::Serve { port, public_url } => {
            let mut cfg = load_config(&home)?;
            let effective_port = port.unwrap_or(cfg.port);
            if cfg.port != effective_port {
                cfg.port = effective_port;
                let _ = update_config(&home, |cfg| {
                    cfg.port = effective_port;
                    Ok(())
                });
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
        BotsCmd::Answer { id, text } => println!("{}", questions::answer(&home, &id, &text.join(" ")).await?),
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
                confirm("Approve this sign-in?")?;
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
        BotsCmd::Live => {
            tokio::task::spawn_blocking(move || crate::bots::mine::wall::live(&home)).await??;
        }
        BotsCmd::Page { args } => {
            page::run(&home, &args).await?;
        }
    }
    Ok(())
}

fn confirm(what: &str) -> anyhow::Result<()> {
    ensure!(std::io::stdin().is_terminal(), "not approved; run this in a terminal to confirm, or add --yes");
    print!("{what} [y/N] ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    ensure!(matches!(answer.trim(), "y" | "Y" | "yes"), "not approved");
    Ok(())
}

pub async fn format_list(home: &Path) -> anyhow::Result<String> {
    let cfg = load_config(home)?;
    if cfg.bots.is_empty() {
        return Ok("No bots yet. Add one by name, for example `gray bots add hermes` or `gray bots add dots`.\n".into());
    }
    let queue = load_queue(home).unwrap_or_default();
    let subs = load_subscriptions(home).unwrap_or_default();
    let now = now_secs();
    let mut out = String::new();
    for bot in cfg.bots.values() {
        let pending = queue.requests.iter().filter(|r| r.bot == bot.name && r.status == RequestStatus::Pending).count();
        let wake = if let Some(online) = a2a::online(bot).await {
            if online { "is online" } else { "is offline right now" }
        } else if bot.api_key.is_some() {
            "is asked with your key"
        } else if subs.items.values().any(|s| s.bot == bot.name && s.expires_at > now) {
            "is told about new messages"
        } else if bot.webhook_url.is_some() {
            "is woken by Gray"
        } else {
            presets::wake_summary(home, bot)
        };
        let seen = if bot.met() { "has connected" } else { "has not connected yet" };
        out.push_str(&format!(
            "{} ({}): {seen}, {wake}, {pending} waiting for approval.\n",
            bot.name,
            presets::label(home, bot)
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
        "Number:        {} (must match the page in your browser)\nClient name:   {} (chosen by the caller, not verified)\nClient id:     {}\nRedirect host: {}\nRequested bot: {bot}\nScope:         {}",
        p.number(),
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
        return Ok("Nothing is waiting for your approval.\n".into());
    }
    let mut out = String::new();
    if !pending_msgs.is_empty() {
        out.push_str("Messages from bots:\n");
        for r in pending_msgs {
            let to = r.to.as_deref().map(|id| format!(" for your bot {id}")).unwrap_or_default();
            out.push_str(&format!("  {}  [{}]{to}  full message:\n", r.id, r.bot));
            for line in visible_text(&r.text).lines() {
                out.push_str(&format!("    | {line}\n"));
            }
            out.push_str(&format!("    approve: gray bots approve {}   |   deny: gray bots deny {}\n", r.id, r.id));
        }
    }
    if !pending_auth.is_empty() {
        out.push_str("Sign-ins:\n");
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
    let (bot, to, text) = update_queue(home, |queue| {
        let item = queue
            .requests
            .iter_mut()
            .find(|r| r.id == request_id)
            .ok_or_else(|| anyhow!("no request with id '{request_id}'"))?;
        ensure!(item.status == RequestStatus::Pending, "request '{request_id}' is not pending");
        let cfg = load_config(home)?;
        let bot = cfg.bots.get(&item.bot).cloned().ok_or_else(|| anyhow!("bot '{}' no longer exists", item.bot))?;
        if let Some(id) = &item.to {
            let own = own::find(home, id).ok_or_else(|| anyhow!("your bot '{id}' is gone"))?;
            ensure!(!own.session.is_empty(), "{} has no chat yet; open it once first", own.name);
            ensure!(own.standing(home)["paused"] != true, "{} is paused", own.name);
        }
        item.status = RequestStatus::Running;
        item.updated_at = now_secs();
        Ok((bot, item.to.clone(), item.text.clone()))
    })?;

    let own = to.and_then(|id| own::find(home, &id));
    let outcome = run_bot_turn(home, &bot, own.as_ref(), &text).await;
    let busy = outcome.as_ref().is_err_and(|e| e.to_string().contains("already open in another process"));
    update_queue(home, |queue| {
        let item = queue
            .requests
            .iter_mut()
            .find(|r| r.id == request_id)
            .ok_or_else(|| anyhow!("request '{request_id}' vanished during execution"))?;
        match &outcome {
            Ok(reply) => {
                item.status = RequestStatus::Done;
                item.reply = Some(reply.clone());
                item.error = None;
            }
            Err(_) if busy => item.status = RequestStatus::Pending,
            Err(e) => {
                item.status = RequestStatus::Failed;
                item.error = Some(e.to_string());
            }
        }
        item.updated_at = now_secs();
        Ok(())
    })?;
    let who = own.as_ref().map_or(&bot.display_name, |o| &o.name);
    ensure!(!busy, "{who}'s chat is open or busy. Close it, then approve this again.");
    let reply = outcome.map_err(|e| anyhow!("request {request_id} failed: {e}"))?;
    let notes = if bot.a2a_url.is_some() {
        let said = format!(
            "This is the answer to what you asked {}:\n\n{text}\n\nAnswer:\n\n{reply}",
            own.as_ref().map_or("Gray", |o| &o.name)
        );
        a2a::start(&asks::create(home, &bot.name, &said, None, None)?)?;
        vec![format!("sent to {}", bot.display_name)]
    } else {
        push_reply_to_bot(home, &bot, &reply).await
    };
    let push_note = if notes.is_empty() {
        format!("The answer is in {who}'s chat.")
    } else {
        format!("The answer is in {who}'s chat; {}.", notes.join("; "))
    };
    Ok(format!("Approved {request_id} for '{}'.\n{push_note}\n\n{reply}", bot.name))
}

pub fn serving(home: &Path, bot: &str, session: &str) -> anyhow::Result<bool> {
    let own = own::of_session(home, session).map(|o| o.id);
    let same = load_config(home)?.bots.get(bot).is_some_and(|b| b.session_id == session);
    let fresh = |r: &BotRequest| now_secs().saturating_sub(r.updated_at) < 600;
    let running = load_queue(home)?.requests;
    Ok(running.iter().any(|r| {
        r.bot == bot
            && r.status == RequestStatus::Running
            && fresh(r)
            && if r.to.is_some() { r.to == own } else { same }
    }))
}

pub fn deny_request(home: &Path, request_id: &str) -> anyhow::Result<String> {
    let bot = update_queue(home, |queue| {
        let item = queue
            .requests
            .iter_mut()
            .find(|r| r.id == request_id)
            .ok_or_else(|| anyhow!("no request with id '{request_id}'"))?;
        ensure!(item.status == RequestStatus::Pending, "request '{request_id}' is not pending");
        item.status = RequestStatus::Denied;
        item.updated_at = now_secs();
        Ok(item.bot.clone())
    })?;
    Ok(format!("Denied request {request_id} from '{bot}'."))
}

pub fn approve_oauth_request(home: &Path, auth_id: &str, raw_bot: &str) -> anyhow::Result<String> {
    let bot_name = validate_bot_name(raw_bot)?;
    let cfg = load_config(home)?;
    ensure!(cfg.bots.contains_key(&bot_name), "no bot named '{bot_name}'");
    update_oauth(home, |oauth| {
        let pending = oauth.pending.get_mut(auth_id).ok_or_else(|| anyhow!("no pending OAuth request '{auth_id}'"))?;
        ensure!(
            !pending.used && !pending.denied && pending.expires_at > now_secs(),
            "OAuth request expired or already handled"
        );
        pending.approved_bot = Some(bot_name.clone());
        Ok(())
    })?;
    Ok(format!("Approved OAuth login {auth_id} for bot '{bot_name}'. The browser window finishes by itself."))
}

pub fn deny_oauth_request(home: &Path, auth_id: &str) -> anyhow::Result<String> {
    update_oauth(home, |oauth| {
        let pending = oauth.pending.get_mut(auth_id).ok_or_else(|| anyhow!("no pending OAuth request '{auth_id}'"))?;
        pending.denied = true;
        Ok(())
    })?;
    Ok(format!("Denied OAuth login {auth_id}."))
}

pub async fn send_outbound_message(home: &Path, raw_name: &str, message: &str) -> anyhow::Result<String> {
    let name = validate_bot_name(raw_name)?;
    let trimmed = message.trim();
    ensure!(!trimmed.is_empty(), "message must not be empty");
    let cfg = load_config(home)?;
    let bot = cfg.bots.get(&name).cloned().ok_or_else(|| anyhow!("no bot named '{name}'"))?;
    if bot.direct() {
        return talk(home, &name, trimmed).await;
    }
    let ask = asks::create(home, &name, trimmed, Some(YOU), None)?;
    let told = format!("{trimmed}\n\nAnswer with the bot_answer tool on the Gray server. The ask_id is {}.", ask.id);
    let notes = push_reply_to_bot(home, &bot, &told).await;
    if notes.is_empty() {
        Ok(format!(
            "Saved message to '{}' ({}). No active push subscription or webhook is configured; the bot will pick it up next time it calls bot_read_replies.",
            bot.display_name, bot.session_id
        ))
    } else {
        Ok(format!("Saved message to '{}' ({}) and pushed: {}.", bot.display_name, bot.session_id, notes.join("; ")))
    }
}

async fn talk(home: &Path, name: &str, text: &str) -> anyhow::Result<String> {
    let ask = asks::create(home, name, text, Some(YOU), asks::conversation(home, name, Some(YOU)))?;
    a2a::start(&ask)?;
    loop {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let now = asks::load(home).into_iter().find(|a| a.id == ask.id).ok_or_else(|| anyhow!("it was removed"))?;
        let said = visible_text(now.answer.as_deref().unwrap_or_default());
        match now.status {
            AskStatus::Waiting => {}
            AskStatus::Answered => return Ok(said),
            _ => {
                let why = now.error.unwrap_or_else(|| "It was cancelled.".into());
                bail!("{}", format!("{why} {said}").trim_end())
            }
        }
    }
}

async fn test(home: &Path, raw_name: &str) -> anyhow::Result<()> {
    let name = validate_bot_name(raw_name)?;
    if !link::test(home, &name).await? {
        println!("Send this to the bot within {} minutes:\n\n{}\n", TEST_WAIT.as_secs() / 60, link::ASK_IT);
    }
    let until = Instant::now() + TEST_WAIT;
    loop {
        let found = load_config(home)?.bots.get(&name).and_then(|bot| link::outcome(home, bot));
        let found = found.ok_or_else(|| anyhow!("the test was called off"))?;
        if found.state != "testing" || Instant::now() >= until {
            println!("{}", found.text);
            return Ok(());
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

pub async fn run_slash(argv: &[String]) -> String {
    let home = match crate::gray_home() {
        Ok(h) => h,
        Err(e) => return format!("bots: {e}"),
    };
    let head = argv.first().map(String::as_str).unwrap_or("");
    let res: anyhow::Result<String> = match head {
        "" | "list" => format_list(&home).await,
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
