use std::path::Path;
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::bots::presets::{self, Place};
use crate::bots::store::{BotRecord, BotsConfig, PAIRING_TTL_SECS};

const ASKED_AGAIN: Duration = Duration::from_secs(30);

pub fn detect_tailscale_host() -> Option<String> {
    static KNOWN: Mutex<Option<(Instant, Option<String>)>> = Mutex::new(None);
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, host)) = known.as_ref()
        && at.elapsed() < ASKED_AGAIN
    {
        return host.clone();
    }
    let host = ask_tailscale();
    *known = Some((Instant::now(), host.clone()));
    host
}

fn ask_tailscale() -> Option<String> {
    let out = Command::new("tailscale").args(["status", "--json"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let parsed: Value = serde_json::from_slice(&out.stdout).ok()?;
    let dns = parsed.pointer("/Self/DNSName")?.as_str()?.trim().trim_end_matches('.');
    if dns.is_empty() { None } else { Some(dns.to_string()) }
}

pub fn effective_public_url(cfg: &BotsConfig) -> (String, bool) {
    if let Some(url) = cfg.address() {
        return (url.to_string(), true);
    }
    if let Some(ts) = detect_tailscale_host() {
        return (format!("https://{ts}"), true);
    }
    ("https://<your-public-https-host>".into(), false)
}

pub fn tunnel_commands(port: u16) -> (String, String) {
    (format!("tailscale funnel --bg {port}"), format!("cloudflared tunnel --url http://127.0.0.1:{port}"))
}

fn steps(home: &Path, cfg: &BotsConfig, bot: &BotRecord, token: Option<&str>, code: Option<&str>) -> String {
    let Some(preset) = presets::of(home, bot) else {
        return "No setup steps were found for this bot.\n".into();
    };
    let mut out = String::new();
    let url = if preset.place == Place::Computer {
        format!("http://127.0.0.1:{}/mcp", cfg.port)
    } else {
        let (base, known) = effective_public_url(cfg);
        let (funnel, cloudflare) = tunnel_commands(cfg.port);
        if known {
            out.push_str("This bot is online, so it reaches Gray through your public address.\n\n");
            format!("{base}/mcp")
        } else {
            out.push_str(&format!(
                "This bot is online and Gray has no public address yet, so the bot cannot reach Gray. Start a tunnel with `{funnel}` or `{cloudflare}`, then save its address with `gray bots url ADDRESS`. `gray bots connect {}` can do both for you.\n\n",
                bot.name
            ));
            "(your public address)/mcp".into()
        }
    };
    let new_token = format!("(run `gray bots rotate {}` to get a new token)", bot.name);
    let new_code = format!("(run `gray bots pair {}` to get a new code)", bot.name);
    let fill = |text: &str| {
        text.replace("{url}", &url)
            .replace("{token}", token.unwrap_or(&new_token))
            .replace("{code}", code.unwrap_or(&new_code))
            .replace("{name}", &bot.name)
    };
    out.push_str(&fill(&preset.steps));
    out.push('\n');
    if token.is_some() && preset.steps.contains("{token}") {
        out.push_str(&format!("\nThe token is shown only once. `gray bots rotate {}` makes a new one.\n", bot.name));
    }
    if code.is_some() && preset.steps.contains("{code}") {
        out.push_str(&format!(
            "\nThe pairing code works once and lasts {} minutes. `gray bots pair {}` makes a new one.\n",
            PAIRING_TTL_SECS / 60,
            bot.name
        ));
    }
    if !preset.wake_steps.is_empty() {
        out.push_str(&format!("\n{}\n", fill(&preset.wake_steps)));
    }
    out
}

pub fn format_add_instructions(
    cfg: &BotsConfig,
    bot: &BotRecord,
    raw_token: &str,
    raw_pairing_code: &str,
    raw_client_secret: &str,
) -> String {
    let home = crate::gray_home().unwrap_or_default();
    let mut out = format!(
        "Added {}. Every message from it waits for your approval in Gray.\n\nFirst start Gray's bot server with `gray bots start`, or press Start on the Bots page.\n\n{}",
        bot.display_name,
        steps(&home, cfg, bot, Some(raw_token), Some(raw_pairing_code))
    );
    if !presets::is_local(&home, bot) {
        out.push_str(&format!(
            "\nIf the bot asks for a client ID and secret, use {} and {raw_client_secret}. The secret is shown only once.\n",
            bot.oauth_client_id
        ));
    }
    out
}

pub fn format_setup_instructions(cfg: &BotsConfig, bot: &BotRecord) -> String {
    let home = crate::gray_home().unwrap_or_default();
    format!("How to connect {}.\n\n{}", bot.display_name, steps(&home, cfg, bot, None, None))
}
