use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{anyhow, ensure};
use serde_json::{Value, json};
use url::Url;

use crate::bots::api;
use crate::bots::asks::{self, Ask, AskStatus};
use crate::bots::cli::{approve_oauth_request, deny_oauth_request, deny_request, redirect_host, send_outbound_message};
use crate::bots::connect::{self, Found};
use crate::bots::deliver::webhook_client;
use crate::bots::fixed;
use crate::bots::link::{self, Stage};
use crate::bots::mine;
use crate::bots::own;
use crate::bots::presets::{self, OTHER, Place, Preset, Wake};
use crate::bots::questions;
use crate::bots::service;
use crate::bots::setup::effective_public_url;
use crate::bots::store::{
    BotRecord, BotRequest, BotsConfig, OAuthState, PAIRING_TTL_SECS, PendingAuth, RequestStatus, add_bot, bots_dir,
    load_config, load_oauth, load_queue, new_pairing_code, now_secs, remove_bot, rotate_bot, update_config,
    validate_bot_name, visible_text, write_private,
};
use crate::bots::wait;
use crate::bots::wake;

const NOTE_TTL_SECS: u64 = 60;
const APPROVE_WAIT: Duration = Duration::from_secs(3);
const CONNECT_WAIT: Duration = Duration::from_secs(15);
const SEND_WAIT: Duration = Duration::from_secs(15);
const RECENT: usize = 8;
const NO_CLIPBOARD: &str = "Gray could not use the clipboard. Install wl-clipboard or xclip, then try again.";

pub fn declared() -> Value {
    json!({
        "id": "bots",
        "title": "Bots",
        "description": "Your own bots and the bots of other apps, each with its own chat",
        "icon": "bot",
        "argv": ["bots", "page"],
    })
}

pub async fn run(home: &Path, args: &[String]) -> anyhow::Result<()> {
    let head = args.first().map(String::as_str).unwrap_or("");
    let rest = args.get(1..).unwrap_or_default();
    let page = match head {
        "" => render_main(home).map(|mut page| {
            mine::wall::glance(home, &mut page, &waiting_on(home));
            page
        }),
        "connections" => render_main(home).map(|mut page| {
            page["title"] = json!("Connect a bot");
            page
        }),
        "sign-in" => render_signin(home, rest.first().map(String::as_str).unwrap_or_default()),
        "show" => render_bot(home, rest.first().map(String::as_str).unwrap_or_default()),
        _ => {
            match act(home, head, rest).await {
                Ok(note) => save_ui_note(home, &note),
                Err(e) => {
                    eprintln!("{}", sentence(home, &e));
                    std::process::exit(1);
                }
            }
            return Ok(());
        }
    };
    let page = page.unwrap_or_else(|e| json!({"version": 1, "about": sentence(home, &e), "tone": "warn"}));
    println!("{}", serde_json::to_string(&page)?);
    Ok(())
}

async fn act(home: &Path, head: &str, args: &[String]) -> anyhow::Result<String> {
    let arg = |at: usize| args.get(at).map(String::as_str).ok_or_else(|| anyhow!("that button sent no bot or message"));
    Ok(match head {
        "add" => add(home, arg(0)?)?,
        "add-named" => {
            let name = named(&args.join(" "));
            ensure!(!name.is_empty(), "use at least one letter from a to z, or a digit, in the name");
            add(home, &name)?
        }
        "connect" => connect_apart(home, "connect-now", arg(0)?)?,
        "connect-wake" => connect_apart(home, "connect-wake-now", arg(0)?)?,
        "connect-now" | "connect-wake-now" => {
            let name = arg(0)?;
            if head == "connect-now" && load_config(home)?.bots.contains_key(name) {
                forget_seen(home, name)?;
            }
            match connect::connect(home, name).await {
                Ok(said) => said,
                Err(e) => {
                    save_ui_note(home, &sentence(home, &e));
                    std::process::exit(1);
                }
            }
        }
        "start" => {
            service::start(home).map_err(|e| anyhow!("bots could not be turned on: {e}"))?;
            "Connections are on. Each message from a bot of another app waits for your approval.".into()
        }
        "stop" => {
            service::stop(home).map_err(|e| anyhow!("bots could not be turned off: {e}"))?;
            "Connections are off. Bots of other apps cannot reach Gray until you turn them on again.".into()
        }
        "remove" => format!("Removed {}. It can no longer reach Gray.", remove_bot(home, arg(0)?)?.display_name),
        "turn-off" => connect::turn_off(home, arg(0)?)?,
        "test" => {
            let title = bot_named(&load_config(home)?, arg(0)?)?.display_name.clone();
            match link::test(home, arg(0)?).await? {
                true => format!("Testing {title}. The result shows here in a moment."),
                false if copy_to_clipboard(link::ASK_IT) => {
                    format!("Gray copied a message. Send it to {title}, and the result shows here.")
                }
                false => format!("Send this to {title}: {}", link::ASK_IT),
            }
        }
        "copy-steps" => copy_steps(home, arg(0)?)?,
        "copy-code" => {
            let (bot, code) = new_pairing_code(home, arg(0)?)?;
            ensure!(copy_to_clipboard(&code), NO_CLIPBOARD);
            format!(
                "Copied a new pairing code for {}. It works once, within {} minutes.",
                bot.display_name,
                PAIRING_TTL_SECS / 60
            )
        }
        "copy-local" => {
            ensure!(copy_to_clipboard(&local_url(&load_config(home)?)), NO_CLIPBOARD);
            "Copied the address for bots on this computer.".into()
        }
        "copy-public" => {
            let (base, known) = effective_public_url(&load_config(home)?);
            ensure!(known, "there is no public address to copy yet");
            ensure!(copy_to_clipboard(&format!("{base}/mcp")), NO_CLIPBOARD);
            "Copied the public address.".into()
        }
        "set-address" => {
            let raw = args.join("");
            let raw = raw.trim();
            let full = if raw.contains("://") { raw.to_string() } else { format!("https://{raw}") };
            let clean = full.trim_end_matches('/').trim_end_matches("/mcp").trim_end_matches('/');
            let parsed = Url::parse(clean).map_err(|_| anyhow!("that is not a web address"))?;
            ensure!(parsed.scheme() == "https", "the public address must start with https://");
            ensure!(
                parsed.host_str().is_some_and(|h| h.contains('.')) && parsed.username().is_empty(),
                "that is not a public web address"
            );
            set_public(home, Some(clean.to_string()))?;
            "Saved the public address. Press Connect again on each online bot.".into()
        }
        "fixed-on" => fixed::turn_on(home)?,
        "get-tailscale" => match connect::open(fixed::SITE) {
            true => {
                "Gray opened Tailscale's download page. Sign in to Tailscale on this computer, then come back.".into()
            }
            false => format!("Get Tailscale from {}", fixed::SITE),
        },
        "clear-address" => {
            fixed::turn_off(home)?;
            set_public(home, None)?;
            "Closed the public address. Online bots cannot reach Gray until you connect one again.".into()
        }
        "wake-address" => {
            let url = pasted()?;
            webhook_client(&url).await.map_err(|_| {
                anyhow!("what you copied is not an address Gray can use; copy the https:// address and try again")
            })?;
            let name = edit_bot(home, arg(0)?, |bot| {
                bot.webhook_url = Some(url);
                bot.webhook_token = None;
                bot.webhook_secret = None;
            })?;
            format!("Saved the address for {name}. If it came with a key, copy the key and press Save copied key.")
        }
        "wake-key" => {
            let key = pasted()?;
            ensure!(
                !key.contains("://") && !key.contains(char::is_whitespace) && key.len() <= 4096,
                "what you copied does not look like a key; copy the key and try again"
            );
            let bot = bot_named(&load_config(home)?, arg(0)?)?.clone();
            let fixed = preset_of(home, &bot)?.wake_url;
            let name = edit_bot(home, arg(0)?, |bot| {
                bot.webhook_token = Some(key);
                bot.webhook_url = fixed.or(bot.webhook_url.take());
            })?;
            format!("Saved the key for {name}.")
        }
        "key" => api::save(home, arg(0)?, &pasted()?).await?,
        "key-page" => {
            let bot = bot_named(&load_config(home)?, arg(0)?)?.clone();
            let keys = preset_of(home, &bot)?.service.map(|s| s.keys).unwrap_or_default();
            match connect::open(&keys) {
                true => format!("Gray opened {}'s page for keys.", bot.display_name),
                false => format!("Open {keys}"),
            }
        }
        "key-clear" => {
            api::forget(home, arg(0)?)?;
            "Gray forgot the key. You can also delete it on the site you made it on.".into()
        }
        "wake-clear" => {
            let name = edit_bot(home, arg(0)?, |bot| {
                bot.webhook_url = None;
                bot.webhook_token = None;
                bot.webhook_secret = None;
            })?;
            format!("Gray no longer wakes {name}.")
        }
        "approve" => approve(home, arg(0)?)?,
        "deny" => {
            deny_request(home, arg(0)?)?;
            "Denied the message. Gray did nothing with it.".into()
        }
        "approve-auth" => {
            let name = bot_named(&load_config(home)?, arg(1)?)?.display_name.clone();
            approve_oauth_request(home, arg(0)?, arg(1)?)?;
            format!("Allowed {name}. Your browser finishes the rest.")
        }
        "deny-auth" => {
            deny_oauth_request(home, arg(0)?)?;
            "Denied the sign-in.".into()
        }
        "pair" | "unpair" => {
            let (one, two) = link::pair(home, arg(0)?, arg(1)?, head == "pair")?;
            if head == "pair" {
                format!("{one} and {two} can now ask each other questions.")
            } else {
                format!("{one} and {two} can no longer talk to each other.")
            }
        }
        "answer" => questions::answer(home, arg(0)?, &args[1..].join(" ")).await?,
        "send" => send(home, arg(0)?, &args[1..].join(" ")).await?,
        other => return Err(anyhow!("this page has no action called {other}")),
    })
}

fn add(home: &Path, name: &str) -> anyhow::Result<String> {
    let name = validate_bot_name(name)?;
    ensure!(
        !load_config(home)?.bots.contains_key(&name),
        "you already have a bot called {name}; open it to connect it again"
    );
    if let Some(preset) = presets::find(home, &name).filter(|p| p.service.is_some()) {
        add_bot(home, &name, None)?;
        return Ok(format!("Added {}. Open it to give Gray a key.", preset.name));
    }
    let sent = presets::find(home, &name).or_else(|| presets::find(home, OTHER)).is_some_and(|p| !p.message.is_empty());
    if sent {
        return connect_apart(home, "connect-now", &name);
    }
    let made = add_bot(home, &name, None)?;
    let cfg = load_config(home)?;
    let (bot, preset) = (&made.record, preset_of(home, &made.record)?);
    let title = &bot.display_name;
    let steps = private_steps(&cfg, bot, &preset, &made.raw_token, &made.raw_pairing_code);
    if !copy_to_clipboard(&steps) {
        return Ok(format!(
            "Added {title}, but its steps could not be copied. Install wl-clipboard or xclip, then open {title} and press Copy new steps."
        ));
    }
    let on = service::listening(cfg.port) || service::start(home).is_ok();
    let first = if on { "" } else { "Turn connections on first. " };
    if preset.copy.is_some() {
        return Ok(format!("Copied a private setup line for {title}. {first}{}", preset.paste));
    }
    Ok(format!(
        "Added {title} and copied its setup steps. {first}Paste them somewhere private, because they include a secret, and follow them."
    ))
}

fn copy_steps(home: &Path, name: &str) -> anyhow::Result<String> {
    let cfg = load_config(home)?;
    let bot = bot_named(&cfg, name)?;
    let preset = preset_of(home, bot)?;
    ensure!(!needs_address(&cfg, &preset), "{} needs a public address first", bot.display_name);
    let (token, code) = if preset.steps.contains("{token}") {
        let made = rotate_bot(home, name)?;
        forget_seen(home, &bot.name)?;
        (made.raw_token, made.raw_pairing_code)
    } else {
        (String::new(), new_pairing_code(home, name)?.1)
    };
    ensure!(copy_to_clipboard(&private_steps(&cfg, bot, &preset, &token, &code)), NO_CLIPBOARD);
    if preset.copy.is_some() {
        return Ok(format!("Copied a new private setup line for {}. {}", bot.display_name, preset.paste));
    }
    Ok(format!(
        "Copied new steps for {}. Paste them somewhere private, because they include a secret, and follow them.",
        bot.display_name
    ))
}

fn connect_apart(home: &Path, action: &str, name: &str) -> anyhow::Result<String> {
    let title = match load_config(home)?.bots.get(name) {
        Some(bot) => bot.display_name.clone(),
        None => presets::find(home, name).map_or_else(|| name.to_string(), |p| p.name),
    };
    let _ = std::fs::remove_file(note_path(home));
    let ended = run_apart(home, &["bots", "page", action, name], CONNECT_WAIT)?;
    let said = load_ui_note(home);
    match ended {
        Some(true) => Ok(said.unwrap_or_else(|| format!("Gray asked {title} to connect."))),
        Some(false) => {
            let why = said.unwrap_or_else(|| "It stopped early.".into());
            Err(anyhow!("{why} Try again, or follow the manual steps."))
        }
        None => Ok(format!("Still setting up {title}. This page will show when it connects.")),
    }
}

fn run_apart(home: &Path, args: &[&str], wait: Duration) -> anyhow::Result<Option<bool>> {
    let mut command = Command::new(std::env::current_exe()?);
    command.args(args).env("GRAY_HOME", home).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command.spawn().map_err(|_| anyhow!("Gray could not start the work"))?;
    let until = std::time::Instant::now() + wait;
    while std::time::Instant::now() < until {
        if let Some(ended) = child.try_wait()? {
            return Ok(Some(ended.success()));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(None)
}

fn approve(home: &Path, id: &str) -> anyhow::Result<String> {
    let find = || -> anyhow::Result<BotRequest> {
        let found = load_queue(home)?.requests.into_iter().find(|r| r.id == id);
        found.ok_or_else(|| anyhow!("that message is no longer here"))
    };
    let request = find()?;
    ensure!(request.status == RequestStatus::Pending, "that message was already handled");
    let name = bot_named(&load_config(home)?, &request.bot)?.display_name.clone();
    let chat = request.to.as_deref().and_then(|id| own::find(home, id)).map_or_else(|| name.clone(), |o| o.name);
    match run_apart(home, &["bots", "approve", id], APPROVE_WAIT)? {
        Some(true) => Ok(format!("Approved. The answer is in the {chat} chat.")),
        Some(false) if find()?.status == RequestStatus::Pending => {
            Err(anyhow!("the chat it goes to is open or busy; close it, then approve this again"))
        }
        Some(false) => {
            let why = find()?.error.unwrap_or_else(|| "it stopped early".into());
            Err(anyhow!("Gray could not answer {name}: {why}"))
        }
        None => Ok(format!("Approved. Gray is working on it, and the answer will appear in the {chat} chat.")),
    }
}

async fn send(home: &Path, name: &str, text: &str) -> anyhow::Result<String> {
    let cfg = load_config(home)?;
    let bot = bot_named(&cfg, name)?;
    let title = &bot.display_name;
    if bot.direct() {
        return Ok(match tokio::time::timeout(SEND_WAIT, send_outbound_message(home, name, text)).await {
            Ok(answer) => answer.map(|_| format!("{title} answered."))?,
            Err(_) => format!("{title} is working on it. Its answer will appear here."),
        });
    }
    let wakes = bot.webhook_url.is_some() || link::subscribed(home, bot) || wait::waiting(bot);
    let later = format!("{title} will see it the next time it checks.");
    let Ok(done) = tokio::time::timeout(SEND_WAIT, send_outbound_message(home, name, text)).await else {
        return Ok(format!("Saved your message, but {title} did not respond in time. {later}"));
    };
    Ok(match done?.contains("failed") {
        true => format!("Saved your message, but Gray could not wake {title}. {later}"),
        false if wakes => format!("Sent your message to {title}."),
        false => format!("Saved your message. {later}"),
    })
}

fn render_main(home: &Path) -> anyhow::Result<Value> {
    let cfg = load_config(home)?;
    let queue = load_queue(home)?.requests;
    let asked = asks::load(home);
    let running = service::listening(cfg.port);
    let any = !cfg.bots.is_empty();
    let kinds: Vec<(&BotRecord, Option<Preset>)> = cfg.bots.values().map(|b| (b, presets::of(home, b))).collect();
    let online = kinds.iter().any(|(_, p)| p.as_ref().is_some_and(|p| p.place == Place::Online));

    let waiting = waiting_rows(home, &cfg, &queue, None)?;
    let asking = cfg.bots.values().filter(|b| questions::open(home, &b.name).is_some()).count();
    let badge = waiting.len() + asking;
    let mut sections = note_section(home);
    sections.push(json!({"id": "waiting", "title": "Waiting for you", "rows": waiting}));

    let bots: Vec<Value> = kinds
        .iter()
        .map(|(bot, preset)| {
            let (mut detail, warn) = state(home, &cfg, bot, preset.as_ref(), &queue);
            let (test, _) = tested(home, bot);
            detail.push_str(&test);
            for ask in asked.iter().filter(|a| a.bot == bot.name && a.status == AskStatus::Waiting && !is_test(a)) {
                detail.push_str(&format!("\nNo answer yet to \u{201c}{}\u{201d}", short(&ask.text, 120)));
            }
            let show = ["bots", "page", "show", &bot.name];
            let ready = preset.as_ref().filter(|p| !needs_address(&cfg, p));
            let automatic = ready.is_some_and(|p| connect::found(home, p).automatic);
            let far = ready.is_some_and(|p| p.place == Place::Online);
            let moved = connect::moved(&cfg, bot);
            let actions = match (bot.met() && !moved, automatic) {
                (false, _) if preset.as_ref().is_some_and(|p| p.service.is_some()) => {
                    json!([{"label": "Add its key", "page": show}])
                }
                (false, _) if far => json!([
                    online_button(&cfg, if moved { "Connect again" } else if bot.asked_at.is_none() { "Connect" } else { "Open it again" }, &bot.name, moved || bot.asked_at.is_none()),
                    {"label": "Details", "page": show},
                ]),
                (true, _) if bot.direct() => json!([{"label": "Talk", "page": show}]),
                (true, _) => {
                    json!([{"label": "Open chat", "session": bot.session_id}, {"label": "Details", "page": show}])
                }
                (false, true) => json!([
                    connect_button(if bot.off { "Connect" } else { "Try again" }, &bot.name, &bot.display_name, !bot.off),
                    {"label": "Manual steps", "page": show},
                ]),
                (false, false) => json!([{"label": "How to connect", "page": show}]),
            };
            json!({
                "id": format!("bot-{}", bot.name),
                "logo": logo(preset.as_ref()),
                "icon": "bot",
                "title": bot.display_name,
                "detail": detail,
                "tone": if warn { "warn" } else { "" },
                "open": show,
                "actions": actions,
            })
        })
        .collect();
    sections.push(json!({"id": "bots", "title": "Your bots", "rows": bots}));

    let added = |p: &Preset| kinds.iter().any(|(b, of)| b.name == p.id || of.as_ref().is_some_and(|of| of.id == p.id));
    let mut offers: Vec<(Preset, Found)> = presets::all(home)
        .into_iter()
        .filter(|p| p.id == OTHER || !added(p))
        .map(|p| {
            let found = connect::found(home, &p);
            (p, found)
        })
        .collect();
    offers.sort_by_key(|(p, found)| (p.id == OTHER, !found.installed));
    let offers: Vec<Value> = offers.iter().map(|(p, found)| offer_row(&cfg, p, found)).collect();
    sections.push(json!({"id": "add", "title": "Add a bot", "fold": any, "rows": offers}));

    if any || running {
        let mut rows = vec![json!({
            "id": "local",
            "title": "Address on this computer",
            "detail": local_url(&cfg),
            "actions": [{"label": "Copy address", "argv": ["bots", "page", "copy-local"]}],
        })];
        let known = online && effective_public_url(&cfg).1;
        if online {
            rows.insert(0, public_row(&cfg, known));
        }
        if online && cfg.own_address().is_none() && cfg.tailscale_url.is_none() && (!known || cfg.tunnel_url.is_some())
        {
            rows.insert(0, fixed_row());
        }
        sections.push(json!({
            "id": "settings",
            "title": "Connection settings",
            "fold": !online || known,
            "rows": rows,
        }));
    }

    let (about, tone) = match (running, any) {
        (false, true) => ("Connections are off, so bots of other apps cannot reach Gray.", "warn"),
        (true, true) if service::always_on(home) => {
            ("Connections are on, and stay on after a restart. Gray acts on a message only after you approve it.", "")
        }
        (true, true) => {
            ("Connections are on until this computer restarts. Gray acts on a message only after you approve it.", "")
        }
        _ => (
            "Let other AI assistants send messages to Gray. Gray acts on a message only after you approve it. Add a bot to begin.",
            "",
        ),
    };
    let actions = match (running, any) {
        (false, true) => json!([{"label": "Turn on", "primary": true, "argv": ["bots", "page", "start"]}]),
        (true, _) if service::owned_pid(home).is_some() => {
            json!([{"label": "Turn off", "argv": ["bots", "page", "stop"]}])
        }
        _ => json!([]),
    };
    let mut page = json!({"version": 1, "about": about, "tone": tone, "actions": actions, "sections": sections});
    if badge > 0 {
        page["badge"] = json!(badge);
        page["notice"] = json!(match badge {
            1 => "A bot is waiting for you.".to_string(),
            n => format!("{n} things from bots are waiting for you."),
        });
    }
    Ok(page)
}

fn logo(preset: Option<&Preset>) -> Option<String> {
    preset.and_then(|p| p.logo.clone())
}

fn offer_row(cfg: &BotsConfig, p: &Preset, found: &Found) -> Value {
    let blocked = needs_address(cfg, p);
    let detail = match p.place {
        _ if p.id == OTHER => "Any other assistant that can connect to tools",
        _ if p.service.is_some() => "Online, with your own key",
        Place::Computer if found.installed => "Found on this computer",
        Place::Computer if p.program.is_none() => "Runs on this computer",
        Place::Computer => "Not found on this computer",
        Place::Online if blocked => "Online, needs a public address",
        Place::Online => "Online",
    };
    let action = if p.id == OTHER {
        json!({"label": "Connect", "edit": "", "hint": "A short name for the bot", "save": "Connect", "argv": ["bots", "page", "add-named"]})
    } else if p.place == Place::Online && !blocked && p.service.is_none() {
        online_button(cfg, "Connect", &p.id, false)
    } else if found.automatic {
        connect_button("Connect", &p.id, &p.name, found.installed)
    } else {
        json!({"label": "Connect", "argv": ["bots", "page", "add", p.id]})
    };
    let icon = if p.id == OTHER { "plus" } else { "bot" };
    json!({"id": format!("add-{}", p.id), "logo": logo(Some(p)), "icon": icon, "title": p.name, "detail": detail, "actions": [action]})
}

fn online_button(cfg: &BotsConfig, label: &str, name: &str, primary: bool) -> Value {
    let mut button = json!({"label": label, "primary": primary, "argv": ["bots", "page", "connect", name]});
    if !effective_public_url(cfg).1 {
        button["confirm"] = json!("Open a public address to Gray?");
    }
    button
}

fn connect_button(label: &str, name: &str, title: &str, primary: bool) -> Value {
    json!({
        "label": label,
        "primary": primary,
        "confirm": format!("Add Gray to {title}'s settings?"),
        "argv": ["bots", "page", "connect", name],
    })
}

fn public_row(cfg: &BotsConfig, known: bool) -> Value {
    let set = |label: &str| set_address(label, false);
    if cfg.public_url.as_deref().is_some_and(|u| !u.trim().is_empty()) {
        return json!({
            "id": "public",
            "title": "Public address",
            "detail": "Saved. Online bots use it to reach Gray.",
            "actions": [
                {"label": "Copy address", "argv": ["bots", "page", "copy-public"]},
                set("Change"),
                {"label": "Remove", "confirm": "Remove the address?", "argv": ["bots", "page", "clear-address"]},
            ],
        });
    }
    if let Some(url) = &cfg.tailscale_url {
        return json!({
            "id": "public",
            "title": "Fixed address",
            "detail": format!("On, through Tailscale. {url} stays the same after a restart."),
            "actions": [
                {"label": "Copy address", "argv": ["bots", "page", "copy-public"]},
                {"label": "Turn off", "confirm": "Cut off online bots?", "argv": ["bots", "page", "clear-address"]},
            ],
        });
    }
    if cfg.tunnel_url.is_some() {
        return json!({
            "id": "public",
            "title": "Public address",
            "detail": "Open. It changes when bots or this computer restart, and online bots must then be connected again.",
            "actions": [
                {"label": "Copy address", "argv": ["bots", "page", "copy-public"]},
                set("Use my own"),
                {"label": "Close", "confirm": "Cut off online bots?", "argv": ["bots", "page", "clear-address"]},
            ],
        });
    }
    if !known && connect::can_open_address() {
        return json!({
            "id": "public",
            "title": "Public address",
            "detail": "Closed. Gray opens one when you connect an online bot.",
            "actions": [set("Use my own")],
        });
    }
    let detail = match known {
        true => "Gray uses the Tailscale address that is open on this computer.",
        false => "Not set, so online bots cannot reach Gray yet. Turn on a fixed address, or set one of your own.",
    };
    json!({
        "id": "public",
        "title": "Public address",
        "detail": detail,
        "tone": if known { "" } else { "warn" },
        "actions": [set_address(if known { "Use another" } else { "Set my own" }, false)],
    })
}

fn fixed_row() -> Value {
    let action = match fixed::installed() {
        true => {
            json!({"label": "Turn on", "primary": true, "confirm": "Open a public address to Gray?", "argv": ["bots", "page", "fixed-on"]})
        }
        false => json!({"label": "Get Tailscale", "argv": ["bots", "page", "get-tailscale"]}),
    };
    json!({
        "id": "fixed",
        "title": "Fixed address",
        "detail": "Off. With Tailscale, the address stays the same after a restart, so online bots stay connected. Tailscale is free for personal use and needs an account.",
        "actions": [action],
    })
}

fn set_address(label: &str, primary: bool) -> Value {
    json!({
        "label": label,
        "primary": primary,
        "edit": "",
        "hint": "https://",
        "save": "Save",
        "argv": ["bots", "page", "set-address"],
    })
}

fn render_bot(home: &Path, raw_name: &str) -> anyhow::Result<Value> {
    let cfg = load_config(home)?;
    let Ok(bot) = bot_named(&cfg, raw_name) else {
        return Ok(json!({
            "version": 1,
            "title": "Bot removed",
            "about": "This bot is no longer connected to Gray. Go back to Bots to add another.",
        }));
    };
    let preset = preset_of(home, bot)?;
    let queue = load_queue(home)?.requests;
    let running = service::listening(cfg.port);
    let title = &bot.display_name;
    let (mut about, mut warn) = state(home, &cfg, bot, Some(&preset), &queue);
    let (test, bad) = tested(home, bot);
    about.push_str(&test);
    warn |= bad;
    let apart = preset.service.is_some() && !bot.signed_in() && bot.a2a_url.is_none();
    if !running && !apart {
        about.push_str(" Connections are off, so it cannot reach Gray.");
    }

    let mut sections = note_section(home);
    let waiting = waiting_rows(home, &cfg, &queue, Some(&bot.name))?;
    sections.push(json!({"id": "waiting", "title": "Waiting for you", "rows": waiting}));
    let connect = connect_section(home, &cfg, bot, &preset, running);
    let keyed = preset.service.is_some();
    if !bot.met() && !keyed {
        sections.push(connect.clone());
    }
    sections.push(reach_section(home, bot, &preset));
    let others: Vec<Value> =
        cfg.bots.values().filter(|b| b.name != bot.name).map(|b| friend_row(home, bot, b)).collect();
    if !others.is_empty() {
        sections.push(json!({
            "id": "friends",
            "title": format!("Bots {title} can talk to"),
            "text": "Linked bots can ask each other questions without your approval. You can read what they said on each bot's page.",
            "rows": others,
        }));
    }

    let now = now_secs();
    let mut asked: Vec<Ask> = asks::load(home).into_iter().filter(|a| a.bot == bot.name && !is_test(a)).collect();
    asked.reverse();
    asked.sort_by_key(|a| std::cmp::Reverse(a.created_at));
    let asked: Vec<Value> = asked.iter().take(RECENT).map(|a| ask_row(a, now)).collect();
    sections.push(json!({
        "id": "asks",
        "title": "Conversation",
        "empty": format!("Nobody has asked {title} anything yet."),
        "rows": asked,
    }));
    let past: Vec<Value> = queue
        .iter()
        .rev()
        .filter(|r| r.bot == bot.name && r.status != RequestStatus::Pending)
        .take(RECENT)
        .map(|r| past_row(home, r, now))
        .collect();
    sections.push(json!({"id": "past", "title": format!("Messages from {title}"), "rows": past}));
    if (keyed && !preset.paste.is_empty()) || (!keyed && bot.met()) {
        sections.push(connect);
    }

    let mut actions = vec![
        json!({"label": "Open chat", "primary": running && bot.met(), "session": bot.session_id}),
        json!({"label": "Send a message", "edit": "", "hint": format!("Your message to {title}"), "save": "Send", "argv": ["bots", "page", "send", bot.name]}),
        json!({"label": "Remove", "confirm": "Remove it and end its access?", "argv": ["bots", "page", "remove", bot.name]}),
    ];
    if bot.direct() {
        actions.remove(0);
        actions[0]["primary"] = json!(running || apart);
    }
    if (bot.off || apart) && !bot.met() {
        actions.drain(..actions.len() - 1);
    }
    if bot.met() {
        let at = actions.len() - 1;
        actions.insert(at, json!({"label": "Turn off", "confirm": "Stop it and Gray from reaching each other?", "argv": ["bots", "page", "turn-off", bot.name]}));
        let mut test = json!({"label": if link::stage(home, bot) == Stage::Done { "Test again" } else { "Test" }, "argv": ["bots", "page", "test", bot.name]});
        if bot.api_key.is_some() {
            test["confirm"] = json!("This uses a little of your plan there. Test?");
        }
        actions.insert(at, test);
    }
    if !running && !apart {
        actions.insert(0, json!({"label": "Turn connections on", "primary": true, "argv": ["bots", "page", "start"]}));
    }
    Ok(json!({
        "version": 1,
        "title": title,
        "about": about,
        "tone": if warn || !running { "warn" } else { "" },
        "actions": actions,
        "sections": sections,
    }))
}

fn connect_section(home: &Path, cfg: &BotsConfig, bot: &BotRecord, preset: &Preset, running: bool) -> Value {
    let title = &bot.display_name;
    let blocked = needs_address(cfg, preset);
    let (token, code) = (preset.steps.contains("{token}"), preset.steps.contains("{code}"));
    if preset.place == Place::Online && !blocked {
        let keyed = preset.service.is_some();
        let again = (if keyed { bot.signed_in() } else { bot.met() }) && !connect::moved(cfg, bot);
        let actions = if again { Vec::new() } else { vec![online_button(cfg, "Connect", &bot.name, true)] };
        let rest = preset.steps.lines().skip_while(|l| !l.starts_with("When Gray asks")).skip(1).map(ended);
        let by_message = !preset.message.is_empty();
        let steps: Vec<String> = [
            match (by_message, preset.open_ready.is_some()) {
                (true, true) => {
                    format!("Press Connect. Gray opens {title} with a setup message typed, and copies it too.")
                }
                (true, false) => format!("Press Connect. Gray copies a setup message and opens {title}."),
                (false, true) => format!("Press Connect. Gray opens {title} with its address filled in."),
                (false, false) => format!("Press Connect. Gray copies its address and opens {title}."),
            },
            if by_message { format!("Send the message. {title} sets itself up.") } else { preset.paste.clone() },
            "When it asks you to sign in, press Allow on the Bots page if both show the same number.".to_string(),
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .chain(rest)
        .collect();
        return json!({
            "id": "connect",
            "title": if keyed { format!("Let {title} write to Gray too") } else { format!("How to connect {title}") },
            "text": match again {
                true => format!("{title} is connected."),
                false if keyed => format!("Not needed for asking {title}. With it, {title} can also ask Gray and your own bots, and you approve each message.\n\n{}", listed(&steps)),
                false => listed(&steps),
            },
            "actions": actions,
        });
    }
    if preset.service.is_some() {
        let text = match bot.signed_in() {
            true => format!("{title} is connected, but it needs Gray's public address to reach it."),
            false => format!(
                "Not needed for asking {title}. With it, {title} can also ask Gray and your own bots, and you approve each message. It needs a public address, which Connection settings on the Bots page can turn on."
            ),
        };
        return json!({"id": "connect", "title": format!("Let {title} write to Gray too"), "text": text, "actions": [set_address("Set my own address", false)]});
    }
    let mut steps = Vec::new();
    if !running {
        steps.push("Press Turn connections on, above.".to_string());
    }
    if blocked {
        steps.push("Set a public address. Connection settings, on the Bots page, explains how to get one.".to_string());
    }
    let secret = if token { "token" } else { "pairing code" };
    steps.push(format!("Press Copy new steps. It copies the steps below with a new {secret} filled in."));
    let url = if preset.place == Place::Online { "the address you copied".into() } else { local_url(cfg) };
    let shown: String = preset.steps.lines().map(ended).collect::<Vec<_>>().join("\n");
    let shown = shown
        .replace(
            "the address {url}",
            if preset.place == Place::Online { "the address you copied" } else { "the address {url}" },
        )
        .replace("the pairing code {code}", "the pairing code you copied")
        .replace("this token: {token}", "the token you copied");
    steps.extend(filled(&shown, &bot.name, &url, "[the token you copied]", "[the pairing code you copied]"));

    let mut actions = Vec::new();
    let automatic = !blocked && connect::found(home, preset).automatic;
    if automatic {
        actions.push(connect_button(
            match (bot.met(), bot.off) {
                (true, _) => "Connect again",
                (_, true) => "Connect",
                _ => "Try again",
            },
            &bot.name,
            title,
            !bot.met(),
        ));
    }
    let by_message = !automatic && !preset.message.is_empty();
    if by_message {
        actions.push(json!({"label": "Copy setup message", "primary": !bot.met(), "argv": ["bots", "page", "connect", bot.name]}));
    }
    if blocked {
        actions.push(set_address("Set public address", true));
    } else {
        let mut copy = json!({"label": "Copy new steps", "primary": !bot.met() && !automatic && !by_message, "argv": ["bots", "page", "copy-steps", bot.name]});
        if token {
            copy["confirm"] = json!("The old token will stop working. Copy?");
        }
        actions.push(copy);
        if code {
            actions.push(json!({"label": "Copy only a pairing code", "argv": ["bots", "page", "copy-code", bot.name]}));
        }
    }
    json!({
        "id": "connect",
        "title": format!("How to connect {title}"),
        "text": match (automatic, by_message) {
            (true, _) => format!("Gray can do this for you. To do it by hand instead:\n\n{}", listed(&steps)),
            (_, true) => format!(
                "Press Copy setup message and send it to {title}, which sets itself up. When it asks you to sign in, press Allow on the Bots page if both show the same number.\n\nTo do it by hand instead:\n\n{}",
                listed(&steps)
            ),
            _ => listed(&steps),
        },
        "actions": actions,
    })
}

fn reach_section(home: &Path, bot: &BotRecord, preset: &Preset) -> Value {
    let title = &bot.display_name;
    let checks = format!("{title} sees Gray's messages when it next checks for them.");
    let name = &bot.name;
    let mut actions = Vec::new();
    if let Some(service) = preset.service.as_ref().filter(|_| bot.a2a_url.is_none()) {
        let text = match bot.api_key.is_some() {
            true => format!(
                "Gray asks {title} with your key and gets its answers back. Each new question uses your plan there. The key stays on this computer."
            ),
            false => {
                actions.push(json!({"label": "Open the page for keys", "argv": ["bots", "page", "key-page", name]}));
                actions.push(
                    json!({"label": "Save what I copied", "primary": true, "argv": ["bots", "page", "key", name]}),
                );
                let steps: Vec<String> = service.steps.lines().map(str::to_string).collect();
                listed(&steps)
            }
        };
        if bot.api_key.is_some() || bot.api_account.is_some() {
            actions.push(json!({"label": "Forget the key", "confirm": "Forget the key?", "argv": ["bots", "page", "key-clear", name]}));
        }
        return json!({"id": "reach", "title": format!("How Gray reaches {title}"), "text": text, "actions": actions});
    }
    if bot.a2a_url.is_some() {
        let text = "Gray talks to it directly and gets its answers back. If it is offline, Gray sends what your bots asked it once it is back.";
        return json!({"id": "reach", "title": format!("How Gray reaches {title}"), "text": text, "actions": []});
    }
    let task = bot.webhook_url.as_deref().is_some_and(|u| u.contains("/v1/claude_code/routines/"));
    let mut text = if wait::waiting(bot) {
        format!("{title} is waiting for Gray, so it answers within about a minute.")
    } else if task {
        format!("Gray starts a Claude scheduled task as soon as there is a message, and it answers for {title}.")
    } else if bot.webhook_url.is_some() {
        format!("Gray wakes {title} as soon as there is a message for it.")
    } else if bot.check_hash.is_some() {
        match link::checking(bot) {
            true => format!("{title} asks Gray for news about once a minute."),
            false => format!("{title} was given a check to install, but Gray has not heard from it recently."),
        }
    } else if bot.wait.is_some() {
        format!(
            "{title} has stopped waiting for Gray, so it only answers when it checks in. In your chat with it, say: Set up Gray."
        )
    } else if link::subscribed(home, bot) {
        format!("{title} asked to hear about new messages, so Gray tells it right away.")
    } else {
        match preset.wake {
            Wake::Events => {
                format!("{checks} Once it subscribes to messages from Gray, it hears about them right away.")
            }
            Wake::Webhook if !preset.wake_steps.is_empty() => format!("{checks} There is also a faster way."),
            Wake::Webhook => checks,
            Wake::Checks => format!("{checks} Gray cannot wake it, so an answer can take a while."),
        }
    };
    let covered = wait::waiting(bot) && bot.webhook_url.is_none();
    if preset.wake == Wake::Webhook && !preset.wake_steps.is_empty() && !covered {
        let by_command = preset.wake_steps.contains("`gray bots ");
        if bot.webhook_url.is_none() {
            let mut steps: Vec<String> =
                preset.wake_steps.lines().map(|line| line.replace("{name}", &bot.name)).collect();
            if preset.wake_url.is_some() {
                steps.push("Copy the key and press Save copied key.".into());
            } else if !by_command {
                steps.push("To do that, copy the address and press Save copied address. Then copy the key and press Save copied key.".into());
            }
            let steps = if steps.len() == 1 { steps.remove(0) } else { listed(&steps) };
            text = format!("{text}\n\n{steps}");
            if bot.met() && !preset.connect_wake.is_empty() {
                actions.push(json!({
                    "label": "Let Gray wake it",
                    "confirm": format!("Change {title}'s settings?"),
                    "argv": ["bots", "page", "connect-wake", name],
                }));
            }
        } else if !by_command && bot.webhook_token.is_none() {
            text.push_str(" No key is saved. If the address came with one, copy it and press Save copied key.");
        }
        if !by_command {
            if preset.wake_url.is_none() {
                actions.push(json!({"label": "Save copied address", "argv": ["bots", "page", "wake-address", name]}));
            }
            if bot.webhook_url.is_some() || preset.wake_url.is_some() {
                actions.push(json!({"label": "Save copied key", "argv": ["bots", "page", "wake-key", name]}));
            }
        }
    }
    if bot.webhook_url.is_some() {
        actions.push(json!({"label": "Stop waking it", "confirm": "Forget its address and key?", "argv": ["bots", "page", "wake-clear", name]}));
    }
    json!({"id": "reach", "title": format!("How Gray reaches {title}"), "text": text, "actions": actions})
}

fn open_sign_ins(oauth: &OAuthState) -> impl Iterator<Item = &PendingAuth> {
    let now = now_secs();
    oauth.pending.values().filter(move |p| !p.used && !p.denied && p.approved_bot.is_none() && p.expires_at > now)
}

pub fn sign_ins(home: &Path) -> usize {
    load_oauth(home).map_or(0, |oauth| open_sign_ins(&oauth).count())
}

fn waiting_on(home: &Path) -> Vec<String> {
    let bots = load_config(home).map(|cfg| cfg.bots).unwrap_or_default();
    let named = |id: &str| bots.get(id).map_or_else(|| id.to_string(), |b| b.display_name.clone());
    let queue = load_queue(home).map(|q| q.requests).unwrap_or_default();
    let mut names: Vec<String> =
        queue.iter().filter(|r| r.status == RequestStatus::Pending).map(|r| named(&r.bot)).collect();
    if let Ok(oauth) = load_oauth(home) {
        names.extend(open_sign_ins(&oauth).map(|p| p.bot_hint.as_deref().map_or_else(|| redirect_host(p), named)));
    }
    names.extend(bots.values().filter(|b| questions::open(home, &b.name).is_some()).map(|b| b.display_name.clone()));
    names.sort();
    names.dedup();
    names
}

fn waiting_rows(home: &Path, cfg: &BotsConfig, queue: &[BotRequest], only: Option<&str>) -> anyhow::Result<Vec<Value>> {
    let now = now_secs();
    let mut rows = Vec::new();
    for bot in cfg.bots.values().filter(|b| only.is_some_and(|o| o == b.name)) {
        rows.extend(questions::open(home, &bot.name).map(|q| questions::row(home, &q, bot)));
    }
    let messages = queue.iter().filter(|r| r.status == RequestStatus::Pending && only.is_none_or(|b| b == r.bot));
    for r in messages {
        let from = cfg.bots.get(&r.bot).map_or(r.bot.as_str(), |b| b.display_name.as_str());
        rows.push(json!({
            "id": format!("req-{}", r.id),
            "logo": cfg.bots.get(&r.bot).and_then(|b| logo(presets::of(home, b).as_ref())),
            "icon": "message",
            "title": match r.to.as_deref().and_then(|id| own::find(home, id)) {
                Some(own) => format!("{from} asks {}", own.name),
                None => format!("Message from {from}"),
            },
            "detail": format!("Sent {}, request {}", ago(r.created_at, now), r.id),
            "text": literal_block(&r.text),
            "tone": "warn",
            "actions": [
                {"label": "Approve", "primary": true, "argv": ["bots", "page", "approve", r.id]},
                {"label": "Deny", "argv": ["bots", "page", "deny", r.id]},
            ]
        }));
    }
    let oauth = load_oauth(home)?;
    let signins =
        open_sign_ins(&oauth).filter(|p| only.is_none_or(|b| p.bot_hint.as_deref().is_none_or(|hint| hint == b)));
    for p in signins {
        let targets: Vec<&str> = match (p.bot_hint.as_deref(), only) {
            (Some(name), _) | (None, Some(name)) => vec![name],
            (None, None) => cfg.bots.keys().map(String::as_str).collect(),
        };
        let host = redirect_host(p);
        let hinted = p.bot_hint.as_ref().and_then(|name| cfg.bots.get(name));
        let bare = host.split(':').next().unwrap_or_default();
        let expected = hinted.and_then(|b| presets::of(home, b)).is_some_and(|p| p.signs_in_from(bare));
        let mut actions: Vec<Value> = targets
            .iter()
            .map(|name| {
                let shown = cfg.bots.get(*name).map_or(*name, |b| b.display_name.as_str());
                json!({
                    "label": if targets.len() == 1 { "Allow".to_string() } else { format!("Allow as {shown}") },
                    "primary": targets.len() == 1,
                    "argv": ["bots", "page", "approve-auth", p.id, name],
                })
            })
            .collect();
        actions.push(json!({"label": "Deny", "argv": ["bots", "page", "deny-auth", p.id]}));
        actions.push(json!({"label": "Details", "page": ["bots", "page", "sign-in", p.id]}));
        rows.push(json!({
            "id": format!("auth-{}", p.id),
            "logo": hinted.and_then(|b| logo(presets::of(home, b).as_ref())),
            "icon": "globe",
            "title": format!("{} wants to connect", hinted.map_or(host.as_str(), |b| b.display_name.as_str())),
            "detail": format!(
                "Allow it only if your browser shows {}. Asked {}.",
                p.number(),
                ago(p.created_at, now)
            ),
            "text": who_asks(p, bare, hinted.map_or("the bot", |b| &b.display_name), expected),
            "tone": "warn",
            "actions": actions,
        }));
    }
    Ok(rows)
}

fn who_asks(p: &PendingAuth, host: &str, title: &str, expected: bool) -> String {
    let plain = |c: &char| c.is_alphanumeric() || matches!(c, ' ' | '.' | '-');
    let name: String = p.client_name.as_deref().unwrap_or_default().chars().filter(plain).take(40).collect();
    let name = match name.trim() {
        "" => "It gives no name".to_string(),
        name => format!("It calls itself {name}"),
    };
    let from = match host {
        _ if expected => format!("It signs in from {host}, which belongs to {title}."),
        "127.0.0.1" | "localhost" | "[" => format!("{name}, which Gray cannot check. It signs in on this computer."),
        _ => format!("{name}, which Gray cannot check. It signs in from {host}."),
    };
    format!(
        "{from} It will be able to send Gray messages, read its own conversation with Gray and answer Gray's questions. It cannot see your other chats, and Gray acts on a message only after you approve it."
    )
}

fn render_signin(home: &Path, id: &str) -> anyhow::Result<Value> {
    let cfg = load_config(home)?;
    let oauth = load_oauth(home)?;
    let Some(p) = oauth.pending.get(id) else {
        return Ok(json!({"version": 1, "title": "Sign-in", "about": "This sign-in has ended."}));
    };
    Ok(json!({
        "version": 1,
        "title": "Sign-in details",
        "about": "What the bot sent when it asked to connect. Gray cannot check the name it gives.",
        "sections": [{"id": "raw", "text": literal_block(&signin(&cfg, p))}],
    }))
}

fn signin(cfg: &BotsConfig, p: &PendingAuth) -> String {
    let line = |s: &str| visible_text(&s.replace(['\n', '\t'], " "));
    let bot = match p.bot_hint.as_deref() {
        Some(name) => cfg.bots.get(name).map_or_else(|| line(name), |b| b.display_name.clone()),
        None => "it did not say".into(),
    };
    format!(
        "Calls itself:    {} (Gray cannot check this)\nIts id:          {}\nAccess goes to:  {}\nConnects as:     {bot}\nAsks for:        {}",
        line(p.client_name.as_deref().unwrap_or("no name given")),
        line(&p.client_id),
        redirect_host(p),
        line(&p.scope),
    )
}

fn state(
    home: &Path,
    cfg: &BotsConfig,
    bot: &BotRecord,
    preset: Option<&Preset>,
    queue: &[BotRequest],
) -> (String, bool) {
    let own = || queue.iter().filter(|r| r.bot == bot.name);
    if own().any(|r| r.status == RequestStatus::Pending) {
        return ("Waiting for your approval".into(), true);
    }
    if let Some(question) = questions::open(home, &bot.name) {
        return (format!("Asks you: {}", short(&question.text, 120)), true);
    }
    if !bot.met() && bot.off {
        return ("Turned off.".into(), false);
    }
    if !bot.met() && preset.is_some_and(|p| p.service.is_some()) {
        return ("Not connected yet. Gray needs a key from you.".into(), false);
    }
    if !bot.met() {
        return match preset.is_some_and(|p| needs_address(cfg, p)) {
            true => ("Not connected yet. It needs a public address first.".into(), true),
            false if bot.asked_at.is_some() && preset.is_some_and(|p| !p.message.is_empty()) => (
                format!(
                    "Not connected yet. Send the setup message to {}, and press Allow here when it asks to sign in.",
                    bot.display_name
                ),
                false,
            ),
            false if preset.is_some_and(|p| p.place == Place::Online && !p.message.is_empty()) => {
                ("Not connected yet. Press Connect to begin.".into(), false)
            }
            false if preset.is_some_and(|p| p.place == Place::Online && !p.paste.is_empty()) => {
                (format!("Not connected yet. {}", preset.map_or("", |p| p.paste.as_str())), false)
            }
            false => (format!("Not connected yet. Waiting to hear from {}.", bot.display_name), false),
        };
    }
    if connect::moved(cfg, bot) {
        return (
            format!("Gray's public address changed, so {} cannot reach it. Connect it again.", bot.display_name),
            true,
        );
    }
    let seen = match bot.last_seen_at {
        Some(at) => format!("last seen {}", ago(at, now_secs())),
        None => "not seen yet".into(),
    };
    let known = if bot.api_key.is_some() && !bot.signed_in() { "Gray has your key" } else { "Signed in" };
    let seen = if bot.signed_in() || bot.a2a_url.is_some() { format!(", {seen}") } else { String::new() };
    let seen = match link::stage(home, bot) {
        Stage::Done => match wake::asleep(home, bot) {
            Some(why) => return (format!("Connected{seen}.\n{why}"), true),
            None => format!("Connected{seen}."),
        },
        Stage::Testing => format!("{known}{seen}. Waiting for {} to answer a test.", bot.display_name),
        Stage::Failed => return (format!("{known}{seen}. {} did not answer the test.", bot.display_name), true),
        Stage::Untested | Stage::WakeMissing => format!("{known}{seen}. Not tested yet."),
    };
    match own().next_back().map(|r| r.status) {
        Some(RequestStatus::Running) => (format!("{seen} Gray is working on its message."), false),
        Some(RequestStatus::Failed) => (format!("{seen} Gray could not answer its last message."), true),
        _ => (seen, false),
    }
}

fn ask_row(ask: &Ask, now: u64) -> Value {
    let detail = match ask.status {
        AskStatus::Waiting if ask.held => {
            format!("{} asked {}. Gray sends it when the bot is back", ask.asker(), ago(ask.created_at, now))
        }
        AskStatus::Waiting => format!("{} asked {}, no answer yet", ask.asker(), ago(ask.created_at, now)),
        AskStatus::Answered => format!("{} asked, answered {}", ask.asker(), ago(ask.updated_at, now)),
        AskStatus::Cancelled => format!("Cancelled {}", ago(ask.updated_at, now)),
        AskStatus::Failed => visible_text(ask.error.as_deref().unwrap_or("No answer")),
    };
    let title = short(&ask.text, 200);
    let mut text = Vec::new();
    if title.ends_with('\u{2026}') {
        text.push(literal_block(&ask.text));
    }
    if let Some(answer) = &ask.answer {
        text.push(literal_block(answer));
    }
    json!({"id": format!("ask-{}", ask.id), "title": title, "detail": detail, "text": text.join("\n\n")})
}

fn friend_row(home: &Path, bot: &BotRecord, other: &BotRecord) -> Value {
    let linked = bot.friends.contains(&other.name);
    let action = if linked {
        json!({"label": "Unlink", "argv": ["bots", "page", "unpair", bot.name, other.name]})
    } else {
        json!({
            "label": "Link",
            "confirm": format!("Let {} and {} talk without asking you?", bot.display_name, other.display_name),
            "argv": ["bots", "page", "pair", bot.name, other.name],
        })
    };
    json!({
        "id": format!("friend-{}", other.name),
        "logo": logo(presets::of(home, other).as_ref()),
        "icon": "bot",
        "title": other.display_name,
        "detail": if linked { "Linked" } else { "Not linked" },
        "actions": [action],
    })
}

fn past_row(home: &Path, r: &BotRequest, now: u64) -> Value {
    let when = ago(r.updated_at, now);
    let detail = match r.status {
        RequestStatus::Pending => "Waiting for your approval".into(),
        RequestStatus::Running => "Gray is working on it".into(),
        RequestStatus::Done => format!("Gray answered {when}"),
        RequestStatus::Denied => format!("You denied it {when}"),
        RequestStatus::Failed => {
            let why = r.error.clone().unwrap_or_else(|| "it stopped early".into());
            format!("Gray could not answer {when}. {}", sentence(home, &anyhow!(why)))
        }
    };
    json!({
        "id": format!("past-{}", r.id),
        "title": short(&r.text, 200),
        "detail": detail,
        "tone": if r.status == RequestStatus::Failed { "warn" } else { "" },
    })
}

fn is_test(ask: &Ask) -> bool {
    ask.test.is_some()
}

fn tested(home: &Path, bot: &BotRecord) -> (String, bool) {
    match link::outcome(home, bot).filter(|_| bot.met()) {
        Some(t) if t.state == "testing" => (format!("\n{}", t.text), false),
        Some(t) => {
            let when = ago(bot.test_at.unwrap_or_default(), now_secs());
            (format!("\n{} Tested {when}.", t.text), t.state != "both")
        }
        None => (String::new(), false),
    }
}

fn needs_address(cfg: &BotsConfig, preset: &Preset) -> bool {
    preset.place == Place::Online && !effective_public_url(cfg).1 && !connect::can_open_address()
}

fn bot_named<'a>(cfg: &'a BotsConfig, raw_name: &str) -> anyhow::Result<&'a BotRecord> {
    let name = raw_name.trim().to_ascii_lowercase();
    cfg.bots.get(&name).ok_or_else(|| anyhow!("that bot is no longer here"))
}

fn preset_of(home: &Path, bot: &BotRecord) -> anyhow::Result<Preset> {
    presets::of(home, bot).ok_or_else(|| anyhow!("Gray has no setup steps for {}", bot.display_name))
}

fn set_public(home: &Path, url: Option<String>) -> anyhow::Result<()> {
    update_config(home, |cfg| {
        cfg.public_url = url;
        cfg.tunnel = false;
        Ok(())
    })
}

fn edit_bot(home: &Path, name: &str, change: impl FnOnce(&mut BotRecord)) -> anyhow::Result<String> {
    update_config(home, |cfg| {
        let bot = cfg.bots.get_mut(name).ok_or_else(|| anyhow!("that bot is no longer here"))?;
        change(bot);
        Ok(bot.display_name.clone())
    })
}

fn forget_seen(home: &Path, name: &str) -> anyhow::Result<()> {
    edit_bot(home, name, |bot| {
        bot.last_seen_at = None;
        bot.a2a_url = None;
        bot.a2a_token = None;
    })
    .map(drop)
}

fn named(raw: &str) -> String {
    let kept: String = raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_whitespace() { '-' } else { c })
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .collect();
    kept.trim_matches(['-', '_']).chars().take(32).collect()
}

fn local_url(cfg: &BotsConfig) -> String {
    format!("http://127.0.0.1:{}/mcp", cfg.port)
}

fn filled(steps: &str, name: &str, url: &str, token: &str, code: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in steps.lines().filter(|l| !l.trim().is_empty()) {
        let line = line.replace("{url}", url).replace("{token}", token).replace("{code}", code).replace("{name}", name);
        match out.last_mut() {
            Some(last) if line.starts_with('`') => last.push_str(&format!("\n\n   {line}")),
            _ => out.push(line),
        }
    }
    out
}

fn listed(steps: &[String]) -> String {
    let lines: Vec<String> = steps.iter().enumerate().map(|(i, step)| format!("{}. {step}", i + 1)).collect();
    lines.join("\n")
}

fn private_steps(cfg: &BotsConfig, bot: &BotRecord, preset: &Preset, token: &str, code: &str) -> String {
    let url = match preset.place {
        Place::Computer => local_url(cfg),
        Place::Online => format!("{}/mcp", effective_public_url(cfg).0),
    };
    if let Some(copy) = &preset.copy {
        return filled(copy, &bot.name, &url, token, code).join("\n");
    }
    let mut out = format!(
        "Connect {} to Gray\nKeep this private: it lets the bot reach Gray.\n\n{}\n",
        bot.display_name,
        listed(&filled(&preset.steps, &bot.name, &url, token, code))
    );
    if preset.steps.contains("{code}") {
        out.push_str(&format!("\nThe pairing code works once, within {} minutes.\n", PAIRING_TTL_SECS / 60));
    }
    out
}

fn ended(line: &str) -> String {
    let line = line.trim_end();
    match line.is_empty() || line.ends_with(['.', ':', '`', '!', '?']) {
        true => line.to_string(),
        false => format!("{line}."),
    }
}

fn short(raw: &str, most: usize) -> String {
    let line = visible_text(raw).split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= most {
        return line;
    }
    format!("{}\u{2026}", line.chars().take(most).collect::<String>().trim_end())
}

fn sentence(home: &Path, e: &anyhow::Error) -> String {
    let said = short(&e.to_string().replace(&home.display().to_string(), "~/.gray").replace('`', ""), 400);
    let said = match said.strip_prefix("parse ") {
        Some(file) => format!("Gray could not read {file}. The file is damaged, so repair it or move it away"),
        None => said,
    };
    let mut letters = said.chars();
    let first = letters.next().map(|c| c.to_ascii_uppercase()).into_iter();
    let mut said: String = first.chain(letters).collect();
    if !said.ends_with(['.', '!', '?', '\u{2026}']) {
        said.push('.');
    }
    said
}

fn literal_block(raw: &str) -> String {
    let text = visible_text(raw);
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}text\n{text}\n{fence}")
}

fn ago(ts: u64, now: u64) -> String {
    match now.saturating_sub(ts) / 60 {
        0 => "just now".into(),
        1 => "1 minute ago".into(),
        n @ 2..=59 => format!("{n} minutes ago"),
        60..=119 => "1 hour ago".into(),
        n @ 120..=1439 => format!("{} hours ago", n / 60),
        1440..=2879 => "1 day ago".into(),
        n => format!("{} days ago", n / 1440),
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

fn note_section(home: &Path) -> Vec<Value> {
    let note = load_ui_note(home);
    note.map(|text| json!({"id": "note", "rows": [{"id": "note", "title": text}]})).into_iter().collect()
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

fn pasted() -> anyhow::Result<String> {
    let candidates: &[(&str, &[&str])] = &[
        ("wl-paste", &["--no-newline"]),
        ("xclip", &["-selection", "clipboard", "-o"]),
        ("xsel", &["--clipboard", "--output"]),
        ("pbpaste", &[]),
    ];
    for (bin, args) in candidates {
        if let Ok(out) = Command::new(bin).args(*args).stdin(Stdio::null()).stderr(Stdio::null()).output()
            && out.status.success()
        {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            ensure!(!text.is_empty(), "the clipboard is empty; copy it first, then try again");
            return Ok(text);
        }
    }
    Err(anyhow!(NO_CLIPBOARD))
}
