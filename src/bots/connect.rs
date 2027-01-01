use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{anyhow, ensure};

use crate::bots::a2a;
use crate::bots::presets::{self, Place, Preset};
use crate::bots::service;
use crate::bots::setup::detect_tailscale_host;
use crate::bots::store::{
    BotRecord, BotsConfig, add_bot, bots_dir, load_config, now_secs, random_hex, rotate_bot, update_config,
    update_subscriptions, validate_bot_name, write_private,
};
use crate::bots::trial;
use crate::bots::tunnel;

const TIME_LIMIT: Duration = Duration::from_secs(90);
const ADDRESS_LIMIT: Duration = Duration::from_secs(45);
const FUNNEL_LIMIT: Duration = Duration::from_secs(10);
const RELOAD_LIMIT: Duration = Duration::from_secs(8);
const STEP_LIMIT: Duration = Duration::from_secs(30);

pub struct Found {
    pub installed: bool,
    pub automatic: bool,
}

pub fn found(_home: &Path, preset: &Preset) -> Found {
    let installed = preset.program.as_deref().is_some_and(|p| on_path(p).is_some());
    Found { installed, automatic: installed && !preset.connect.is_empty() }
}

fn on_path(program: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join(program)).find(|p| p.is_file())
}

pub async fn connect(home: &Path, raw_name: &str) -> anyhow::Result<String> {
    let deadline = Instant::now() + TIME_LIMIT;
    let name = validate_bot_name(raw_name)?;
    let cfg = load_config(home)?;
    let existing = cfg.bots.get(&name);
    let preset = match existing {
        Some(bot) => presets::of(home, bot),
        None => presets::find(home, &name).or_else(|| presets::find(home, presets::OTHER)),
    }
    .ok_or_else(|| anyhow!("No setup steps were found for this bot."))?;
    let title = if preset.id == presets::OTHER { name.clone() } else { preset.name.clone() };
    let connected = existing.is_some_and(|b| !moved(&cfg, b) && b.met());

    let mut token = None;
    if existing.is_none() {
        token = Some(add_bot(home, &name, None)?.raw_token);
    }
    if !service::listening(cfg.port) {
        service::start(home)?;
    }
    if connected {
        let unwoken = load_config(home)?
            .bots
            .get(&name)
            .is_some_and(|b| if preset.a2a.is_some() { b.a2a_url.is_none() } else { b.webhook_url.is_none() });
        if preset.connect_wake.is_empty() || !unwoken {
            return Ok(format!("{title} is already connected."));
        }
        return Ok(if set_up_wake(home, &preset, &name, "", deadline)? {
            format!("{title} was already connected, and Gray can now reach it.{}", restart(home, &name, &title).await)
        } else {
            format!(
                "{title} is already connected, but waking it still could not be set up; its setup steps say how to turn that on."
            )
        });
    }

    if preset.place == Place::Online {
        return online(home, &preset, &name, &title);
    }
    let found = found(home, &preset);
    if !found.automatic && !preset.message.is_empty() {
        let url = format!("http://127.0.0.1:{}/mcp", cfg.port);
        return hand_over(home, &preset, &name, &title, &url, None);
    }
    if !found.automatic {
        return Ok(format!(
            "Gray cannot connect {title} by itself, so follow the steps that `gray bots setup {name}` shows."
        ));
    }
    let token = match token {
        Some(t) => t,
        None => rotate_bot(home, &name)?.raw_token,
    };
    let url = format!("http://127.0.0.1:{}/mcp", cfg.port);
    let fill = |text: &str| text.replace("{url}", &url).replace("{token}", &token).replace("{name}", &name);
    let filled = |argv: &[String]| argv.iter().map(|a| fill(a)).collect::<Vec<_>>();

    for argv in &preset.before {
        let _ = run(home, &filled(argv), "", deadline);
    }
    for (i, argv) in preset.connect.iter().enumerate() {
        let input = preset.input.get(i).map_or_else(String::new, |t| fill(t));
        run(home, &filled(argv), &input, deadline)
            .map_err(|why| anyhow!("Connecting {title} failed at {}, which {why}.", step_name(argv)))?;
    }
    if preset.calls_in {
        ensure!(
            load_config(home)?.bots.get(&name).is_some_and(|b| b.last_seen_at.is_some()),
            "Connecting {title} failed at {}, because {title} did not reach Gray.",
            preset.connect.last().map_or_else(String::new, |a| step_name(a))
        );
    }

    let wake_note = if preset.connect_wake.is_empty() || set_up_wake(home, &preset, &name, &token, deadline)? {
        ""
    } else {
        " Gray cannot wake it yet; its setup steps say how to turn that on."
    };

    let asleep = restart(home, &name, &title).await;
    if !asleep.is_empty() {
        return Ok(format!("Gray is set up in {title}.{asleep}"));
    }
    Ok(if load_config(home)?.bots.get(&name).is_some_and(BotRecord::met) {
        let testing = trial::start(home, &name).await.unwrap_or(false);
        let testing = if testing { " Gray is testing both ways now." } else { "" };
        format!("{title} is connected.{testing}{wake_note}{}", preset.after)
    } else {
        format!("Gray added itself to {title}, which will show as connected when it first calls in.{wake_note}")
    })
}

async fn restart(home: &Path, name: &str, title: &str) -> String {
    let Some(bot) = load_config(home).ok().and_then(|mut cfg| cfg.bots.remove(name)) else { return String::new() };
    let until = Instant::now() + RELOAD_LIMIT;
    while a2a::online(&bot).await == Some(false) {
        if Instant::now() >= until {
            return format!(" Start {title}, or restart it if it was running, so that Gray can reach it.");
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    String::new()
}

fn set_up_wake(home: &Path, preset: &Preset, name: &str, token: &str, deadline: Instant) -> anyhow::Result<bool> {
    let secret = random_hex(32)?;
    let url = format!("http://127.0.0.1:{}/mcp", load_config(home)?.port);
    let mut wake_url = String::new();
    for (i, argv) in preset.connect_wake.iter().enumerate() {
        let input = preset.wake_input.get(i).map_or_else(String::new, |t| t.replace("{secret}", &secret));
        let filled: Vec<String> = argv
            .iter()
            .map(|a| {
                a.replace("{url}", &url)
                    .replace("{token}", token)
                    .replace("{name}", name)
                    .replace("{secret}", &secret)
                    .replace("{wake_url}", &wake_url)
            })
            .collect();
        let Ok(out) = run(home, &filled, &input, deadline) else {
            return Ok(false);
        };
        if let Some(found) = out.lines().find_map(|l| l.trim().strip_prefix("URL:")) {
            wake_url = found.trim().to_string();
        }
    }
    if let Some(address) = &preset.a2a {
        let keyed = preset.wake_input.iter().any(|t| t.contains("{secret}"));
        update_config(home, |cfg| {
            if let Some(bot) = cfg.bots.get_mut(name) {
                bot.a2a_url = Some(address.clone());
                bot.a2a_token = keyed.then_some(secret);
                bot.webhook_url = None;
            }
            Ok(())
        })?;
        return Ok(true);
    }
    if wake_url.is_empty() {
        return Ok(false);
    }
    let signed = preset.connect_wake.iter().flatten().any(|a| a.contains("{secret}"));
    update_config(home, |cfg| {
        if let Some(bot) = cfg.bots.get_mut(name) {
            bot.webhook_url = Some(wake_url);
            if signed {
                bot.webhook_secret = Some(secret);
            }
        }
        Ok(())
    })?;
    Ok(true)
}

fn step_name(argv: &[String]) -> String {
    let words: Vec<&str> = argv.iter().map(String::as_str).take_while(|a| !a.starts_with(['-', '{'])).take(3).collect();
    format!("`{}`", words.join(" "))
}

fn run(home: &Path, argv: &[String], input: &str, deadline: Instant) -> Result<String, String> {
    let program = argv.first().ok_or("is empty")?;
    let left = deadline.saturating_duration_since(Instant::now()).min(STEP_LIMIT);
    if left.is_zero() {
        return Err("there was no time left to run".into());
    }
    let program = on_path(program).ok_or("could not be found")?;
    let mut command = match on_path("setsid") {
        Some(setsid) => {
            let mut c = Command::new(setsid);
            c.arg(program);
            c
        }
        None => Command::new(program),
    };
    let io = |_: std::io::Error| "could not be run".to_string();
    let log = bots_dir(home).join(format!("connect-{}.log", std::process::id()));
    write_private(&log, b"").map_err(|_| "could not be run")?;
    let out = std::fs::OpenOptions::new().append(true).open(&log).map_err(io)?;
    let spawned = command
        .args(&argv[1..])
        .env_remove("GRAY_SESSION_ID")
        .stdin(Stdio::piped())
        .stdout(out.try_clone().map_err(io)?)
        .stderr(out)
        .spawn();
    let result = spawned.map_err(io).and_then(|mut child| {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(input.as_bytes());
        }
        let until = Instant::now() + left;
        loop {
            match child.try_wait().map_err(io)? {
                Some(status) if status.success() => return Ok(()),
                Some(_) => return Err("reported an error".to_string()),
                None if Instant::now() >= until => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("took too long".to_string());
                }
                None => std::thread::sleep(Duration::from_millis(50)),
            }
        }
    });
    let text = std::fs::read(&log).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    let _ = std::fs::remove_file(&log);
    result.map(|()| text)
}

pub fn moved(cfg: &BotsConfig, bot: &BotRecord) -> bool {
    bot.address.as_deref().is_some_and(|had| cfg.address().is_some_and(|now| now != had))
}

pub fn can_open_address() -> bool {
    tunnel::program().is_some()
}

fn open_address(home: &Path) -> anyhow::Result<String> {
    if let Some(url) = load_config(home)?.address() {
        return Ok(url.to_string());
    }
    let port = load_config(home)?.port.to_string();
    let funnel = ["tailscale", "funnel", "--bg", &port].map(String::from);
    if let Some(host) = detect_tailscale_host()
        && run(home, &funnel, "", Instant::now() + FUNNEL_LIMIT).is_ok()
    {
        return Ok(format!("https://{host}"));
    }
    ensure!(
        can_open_address(),
        "Gray needs a public address for online bots. Install cloudflared and try again, or save an address of your own under Connection settings."
    );
    update_config(home, |cfg| {
        cfg.tunnel = true;
        Ok(())
    })?;
    let until = Instant::now() + ADDRESS_LIMIT;
    while Instant::now() < until {
        if let Some(url) = load_config(home)?.address() {
            return Ok(url.to_string());
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    Err(anyhow!("Gray could not open a public address. Check the internet connection and try again."))
}

fn online(home: &Path, preset: &Preset, name: &str, title: &str) -> anyhow::Result<String> {
    let base = open_address(home)?;
    hand_over(home, preset, name, title, &format!("{base}/mcp"), Some(base.clone()))
}

fn hand_over(
    home: &Path,
    preset: &Preset,
    name: &str,
    title: &str,
    url: &str,
    address: Option<String>,
) -> anyhow::Result<String> {
    update_config(home, |cfg| {
        if let Some(bot) = cfg.bots.get_mut(name) {
            bot.address = address;
            bot.asked_at = Some(now_secs());
            bot.off = false;
            bot.last_seen_at = None;
            bot.oauth_tokens.clear();
        }
        Ok(())
    })?;
    trial::prepare(home, name)?;
    let message = preset.message.replace("{url}", url);
    let by_message = !message.is_empty();
    let text = if by_message { message.as_str() } else { url };
    let copied = copy(text);
    let coded = |s: &str| url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>().replace('+', "%20");
    let filled =
        preset.open_ready.as_ref().map(|u| u.replace("{message}", &coded(&message)).replace("{url}", &coded(url)));
    let site = |u: &str| u.starts_with("https://") || u.starts_with("grokbot://");
    let ready = filled.as_deref().filter(|u| site(u)).is_some_and(open);
    let opened = ready || preset.open.as_deref().filter(|u| site(u)).is_some_and(open);
    let what = if by_message { "a setup message" } else { "its address" };
    let mut said = match (ready, opened, copied) {
        (true, _, _) if by_message => {
            format!(
                "Gray opened {title} with the setup message typed. Press Send there. If it did not open or the box is empty, paste the message, which is copied too."
            )
        }
        (true, _, _) => format!("Gray opened {title} with its address filled in. {}", preset.paste),
        (_, true, true) if by_message => {
            format!("Gray copied {what} and opened {title}. Paste it in a chat and send it.")
        }
        (_, _, true) if by_message => format!("Gray copied {what}. Paste it in a chat with {title} and send it."),
        (_, true, true) => format!("Gray copied {what} and opened {title}. {}", preset.paste),
        (_, _, true) => format!("Gray copied {what}. Open {title}. {}", preset.paste),
        _ if by_message => {
            return Ok(format!(
                "Send this to {title}. When it asks to sign in, press Allow on Gray's Bots page.\n\n{message}"
            ));
        }
        _ => format!("Open {title}. Gray's address is {url} {}", preset.paste),
    };
    said.push_str(" When it asks to sign in, press Allow on Gray's Bots page.");
    Ok(said.replace("  ", " "))
}

pub fn turn_off(home: &Path, raw_name: &str) -> anyhow::Result<String> {
    let bot = rotate_bot(home, raw_name)?.record;
    let name = &bot.name;
    update_config(home, |cfg| {
        if let Some(bot) = cfg.bots.get_mut(name) {
            bot.last_seen_at = None;
            bot.a2a_url = None;
            bot.a2a_token = None;
            bot.webhook_url = None;
            bot.webhook_token = None;
            bot.webhook_secret = None;
            bot.asked_at = None;
            bot.tested_at = None;
            bot.off = true;
        }
        Ok(())
    })?;
    update_subscriptions(home, |subs| {
        subs.items.retain(|_, s| s.bot != *name);
        Ok(())
    })?;
    let preset = presets::of(home, &bot).filter(|p| p.place == Place::Computer && !p.turn_off.is_empty());
    let deadline = Instant::now() + STEP_LIMIT;
    let cleaned = preset.is_some_and(|p| {
        let input = |i: usize| p.turn_off_input.get(i).map_or("", String::as_str);
        p.turn_off.iter().enumerate().fold(true, |ok, (i, argv)| run(home, argv, input(i), deadline).is_ok() && ok)
    });
    let title = &bot.display_name;
    let rest = match cleaned {
        true => format!("Gray is also gone from {title}'s settings."),
        false => format!("{title} may still list Gray in its own settings, where you can remove it."),
    };
    Ok(format!("{title} is turned off. Neither can reach the other. {rest}"))
}

fn copy(text: &str) -> bool {
    let tools: [&[&str]; 5] =
        [&["wl-copy"], &["xclip", "-selection", "clipboard"], &["pbcopy"], &["clip.exe"], &["termux-clipboard-set"]];
    tools.iter().any(|argv| {
        let Ok(mut child) = Command::new(argv[0])
            .args(&argv[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            return false;
        };
        let written = child.stdin.take().is_some_and(|mut s| s.write_all(text.as_bytes()).is_ok());
        for _ in 0..40 {
            match child.try_wait() {
                Ok(Some(status)) => return written && status.success(),
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                Err(_) => return false,
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        false
    })
}

fn open(url: &str) -> bool {
    ["xdg-open", "open", "wslview", "termux-open-url"].iter().any(|program| {
        on_path(program).is_some_and(|path| {
            Command::new(path).arg(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().is_ok()
        })
    })
}
