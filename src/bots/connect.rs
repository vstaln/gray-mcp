use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{anyhow, ensure};

use crate::bots::presets::{self, Place, Preset};
use crate::bots::service;
use crate::bots::setup::detect_tailscale_host;
use crate::bots::store::{
    BotRecord, BotsConfig, add_bot, bots_dir, load_config, now_secs, random_hex, rotate_bot, update_config,
    validate_bot_name, write_private,
};
use crate::bots::tunnel;

const TIME_LIMIT: Duration = Duration::from_secs(90);
const ADDRESS_LIMIT: Duration = Duration::from_secs(45);
const FUNNEL_LIMIT: Duration = Duration::from_secs(10);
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

pub fn connect(home: &Path, raw_name: &str) -> anyhow::Result<String> {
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
    let connected = existing.is_some_and(|b| {
        !moved(&cfg, b) && (b.last_seen_at.is_some() || b.oauth_tokens.iter().any(|t| t.expires_at > now_secs()))
    });

    let mut token = None;
    if existing.is_none() {
        token = Some(add_bot(home, &name, None)?.raw_token);
    }
    if !service::listening(cfg.port) {
        service::start(home)?;
    }
    if connected {
        let unwoken = load_config(home)?.bots.get(&name).is_some_and(|b| b.webhook_url.is_none());
        if preset.connect_wake.is_empty() || !unwoken {
            return Ok(format!("{title} is already connected."));
        }
        return Ok(if set_up_wake(home, &preset, &name, "", deadline)? {
            format!("{title} was already connected, and Gray can now wake it.")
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

    let seen = load_config(home)?.bots.get(&name).is_some_and(|b| b.last_seen_at.is_some());
    Ok(if seen {
        format!("{title} is connected.{wake_note}{}", preset.after)
    } else {
        format!("Gray added itself to {title}, which will show as connected when it first calls in.{wake_note}")
    })
}

fn set_up_wake(home: &Path, preset: &Preset, name: &str, token: &str, deadline: Instant) -> anyhow::Result<bool> {
    let secret = random_hex(32)?;
    let url = format!("http://127.0.0.1:{}/mcp", load_config(home)?.port);
    let mut wake_url = String::new();
    for argv in &preset.connect_wake {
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
        let Ok(out) = run(home, &filled, "", deadline) else {
            return Ok(false);
        };
        if let Some(found) = out.lines().find_map(|l| l.trim().strip_prefix("URL:")) {
            wake_url = found.trim().to_string();
        }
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
    update_config(home, |cfg| {
        if let Some(bot) = cfg.bots.get_mut(name) {
            bot.address = Some(base.clone());
            bot.asked_at = Some(now_secs());
            bot.last_seen_at = None;
            bot.oauth_tokens.clear();
            bot.unprove();
        }
        Ok(())
    })?;
    let url = format!("{base}/mcp");
    let said = preset.say.replace("{url}", &url);
    let copied = copy(if said.is_empty() { &url } else { &said });
    if !said.is_empty() {
        let first = match (copied, opened(preset)) {
            (true, true) => format!("Gray copied what to say and opened {title}."),
            (true, false) => format!("Gray copied what to say. Open {title}."),
            (false, _) => format!("In {title}, say: {said}"),
        };
        return Ok(format!("{first} {} Then press Allow on Gray's Bots page.", preset.paste).replace("  ", " "));
    }
    let first = match (copied, opened(preset)) {
        (true, true) => format!("Gray copied its address and opened {title}."),
        (true, false) => format!("Gray copied its address. Open {title}."),
        (false, true) => format!("Gray opened {title}. Its address is {url}"),
        (false, false) => format!("Open {title}. Gray's address is {url}"),
    };
    Ok(format!("{first} {} Then press Allow on Gray's Bots page.", preset.paste).replace("  ", " "))
}

fn opened(preset: &Preset) -> bool {
    preset.open.as_deref().filter(|u| u.starts_with("https://")).is_some_and(open)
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
