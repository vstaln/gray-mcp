use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use crate::bots::presets;
use crate::bots::store::{BotsConfig, bots_dir, load_config, update_config, write_private};

const LOOK_EVERY: Duration = Duration::from_secs(1);
const RETRY_AFTER: Duration = Duration::from_secs(5);

pub fn program() -> Option<PathBuf> {
    let name = if cfg!(windows) { "cloudflared.exe" } else { "cloudflared" };
    std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join(name)).find(|p| p.is_file())
}

fn wanted(home: &Path, cfg: &BotsConfig) -> bool {
    cfg.tunnel && cfg.own_address().is_none() && cfg.bots.values().any(|b| !presets::is_local(home, b))
}

fn save(home: &Path, url: Option<String>) {
    let _ = update_config(home, |cfg| {
        cfg.tunnel_url = url;
        Ok(())
    });
}

fn address_in(line: &str) -> Option<String> {
    let rest = &line[line.find("https://")?..];
    let url = rest.split(|c: char| c.is_whitespace() || c == '|').next()?;
    (url.ends_with(".trycloudflare.com") && !url.contains("//api.")).then(|| url.to_string())
}

pub async fn keep(home: PathBuf, port: u16) {
    save(&home, None);
    loop {
        if load_config(&home).is_ok_and(|cfg| wanted(&home, &cfg)) {
            if let Err(e) = hold(&home, port).await {
                eprintln!("public address: {e:#}");
            }
            save(&home, None);
            tokio::time::sleep(RETRY_AFTER).await;
        }
        tokio::time::sleep(LOOK_EVERY).await;
    }
}

async fn hold(home: &Path, port: u16) -> anyhow::Result<()> {
    let program = program().ok_or_else(|| anyhow::anyhow!("cloudflared was not found"))?;
    let settings = bots_dir(home).join("cloudflared.yml");
    write_private(&settings, b"no-autoupdate: true\n")?;
    let mut child = Command::new(program)
        .arg("--config")
        .arg(&settings)
        .args(["tunnel", "--no-autoupdate", "--url", &format!("http://127.0.0.1:{port}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let Some(said) = child.stderr.take() else { return Ok(()) };
    let mut lines = BufReader::new(said).lines();
    let mut look = tokio::time::interval(LOOK_EVERY);
    let mut url = None;
    loop {
        tokio::select! {
            line = lines.next_line() => {
                let Some(line) = line? else { return Ok(()) };
                url = address_in(&line).or(url);
                if line.contains("Registered tunnel connection") && url.is_some() {
                    save(home, url.take());
                }
            }
            _ = look.tick() => {
                if load_config(home).is_ok_and(|cfg| !wanted(home, &cfg)) {
                    let _ = child.kill().await;
                    return Ok(());
                }
            }
        }
    }
}
