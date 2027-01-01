use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, ensure};
use serde_json::Value;

use crate::bots::connect::{on_path, open};
use crate::bots::setup::detect_tailscale_host;
use crate::bots::store::{bots_dir, load_config, update_config, write_private};

pub const SITE: &str = "https://tailscale.com/download";
const PORTS: [u16; 3] = [443, 8443, 10000];
const LIMIT: Duration = Duration::from_secs(60);
const ALLOW: &str = "https://login.tailscale.com/";

pub fn installed() -> bool {
    on_path(if cfg!(windows) { "tailscale.exe" } else { "tailscale" }).is_some()
}

fn served() -> Value {
    let out = Command::new("tailscale").args(["serve", "status", "--json"]).stdin(Stdio::null()).output();
    out.ok().and_then(|o| serde_json::from_slice(&o.stdout).ok()).unwrap_or_default()
}

fn target(served: &Value, host: &str, port: u16) -> Option<String> {
    served["Web"][format!("{host}:{port}")]["Handlers"]["/"]["Proxy"].as_str().map(str::to_string)
}

fn address(host: &str, port: u16) -> String {
    if port == 443 { format!("https://{host}") } else { format!("https://{host}:{port}") }
}

pub fn opened(local: u16) -> Option<String> {
    let host = detect_tailscale_host()?;
    let served = served();
    let ours = |port: &u16| {
        target(&served, &host, *port) == Some(format!("http://127.0.0.1:{local}"))
            && served["AllowFunnel"][format!("{host}:{port}")] == true
    };
    PORTS.into_iter().find(ours).map(|port| address(&host, port))
}

pub fn turn_on(home: &Path) -> anyhow::Result<String> {
    ensure!(installed(), "Tailscale is not on this computer yet. Get it from {SITE}");
    let host = detect_tailscale_host().ok_or_else(|| anyhow!("Open Tailscale and sign in first, then try again."))?;
    let local = load_config(home)?.port;
    let url = match opened(local) {
        Some(url) => url,
        None => {
            let served = served();
            let free = |port: &u16| {
                served["TCP"][port.to_string()].is_null()
                    || target(&served, &host, *port) == Some(format!("http://127.0.0.1:{local}"))
            };
            let port = PORTS.into_iter().find(free).ok_or_else(|| {
                anyhow!("Tailscale already uses all three ports that can be public on this computer.")
            })?;
            if let Some(ask) = funnel(home, &[&format!("--https={port}"), "--bg", "--yes", &local.to_string()])? {
                let said = if open(&ask) { "It is open in your browser.".to_string() } else { format!("Open {ask}") };
                return Ok(format!(
                    "Tailscale asks you once to allow public addresses. {said} Then turn this on again."
                ));
            }
            address(&host, port)
        }
    };
    update_config(home, |cfg| {
        cfg.tailscale_url = Some(url.clone());
        cfg.tunnel = false;
        Ok(())
    })?;
    Ok(format!("Online bots can reach Gray at {url}. This address stays the same after a restart."))
}

pub fn turn_off(home: &Path) -> anyhow::Result<()> {
    let cfg = load_config(home)?;
    let Some(url) = &cfg.tailscale_url else { return Ok(()) };
    if opened(cfg.port).as_ref() == Some(url) {
        let port = url::Url::parse(url)?.port().unwrap_or(443);
        funnel(home, &[&format!("--https={port}"), "off"])?;
        ensure!(opened(cfg.port).as_ref() != Some(url), "Tailscale did not close the address. Try again.");
    }
    update_config(home, |cfg| {
        cfg.tailscale_url = None;
        Ok(())
    })
}

fn funnel(home: &Path, args: &[&str]) -> anyhow::Result<Option<String>> {
    let log = bots_dir(home).join(format!("tailscale-{}.log", std::process::id()));
    write_private(&log, b"")?;
    let out = std::fs::OpenOptions::new().append(true).open(&log)?;
    let mut command = Command::new("tailscale");
    command.arg("funnel").args(args).stdin(Stdio::null()).stdout(out.try_clone()?).stderr(out);
    let mut child = command.spawn()?;
    let until = Instant::now() + LIMIT;
    let ended = loop {
        let said = std::fs::read_to_string(&log).unwrap_or_default();
        let ask = said.split_whitespace().find(|w| w.starts_with(ALLOW)).map(str::to_string);
        let status = child.try_wait()?;
        if ask.is_some() || status.is_some() || Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            break (ask, status, said);
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let _ = std::fs::remove_file(&log);
    match ended {
        (Some(ask), _, _) => Ok(Some(ask)),
        (_, Some(status), _) if status.success() => Ok(None),
        (_, None, _) => bail!("Tailscale took too long. Try again."),
        (_, _, said) => {
            let why: String = said.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("").chars().take(200).collect();
            bail!("Tailscale could not open the address: {why}")
        }
    }
}
