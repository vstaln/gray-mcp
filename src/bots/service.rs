use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{anyhow, ensure};

use crate::bots::store::{bots_dir, load_config, write_private};

fn pid_path(home: &Path) -> PathBuf {
    bots_dir(home).join("server.pid")
}

pub fn owned_pid(home: &Path) -> Option<u32> {
    let pid: u32 = std::fs::read_to_string(pid_path(home)).ok()?.trim().parse().ok()?;
    let out = Command::new("ps").args(["-ww", "-o", "args=", "-p", &pid.to_string()]).output().ok()?;
    let args = String::from_utf8_lossy(&out.stdout).into_owned();
    args.contains("bots serve").then_some(pid)
}

pub fn start(home: &Path) -> anyhow::Result<String> {
    let port = load_config(home)?.port;
    ensure!(!listening(port), "port {port} is already in use");
    let log = std::fs::File::create(bots_dir(home).join("server.log"))?;
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args(["bots", "serve", "--port", &port.to_string()])
        .env("GRAY_HOME", home)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command.spawn()?;
    for _ in 0..50 {
        if listening(port) {
            write_private(&pid_path(home), child.id().to_string().as_bytes())?;
            return Ok(format!("Started. Bots on this computer can connect to http://127.0.0.1:{port}/mcp."));
        }
        if child.try_wait()?.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let said = std::fs::read_to_string(bots_dir(home).join("server.log")).unwrap_or_default();
    Err(anyhow!("the bot server did not start: {}", said.trim()))
}

pub fn stop(home: &Path) -> anyhow::Result<String> {
    let pid = owned_pid(home).ok_or_else(|| anyhow!("the server was started elsewhere; stop it there"))?;
    let ended = Command::new("kill").arg(pid.to_string()).status()?;
    ensure!(ended.success(), "could not stop the bot server (process {pid})");
    let _ = std::fs::remove_file(pid_path(home));
    Ok("Stopped. Bots can't reach Gray until you start it again.".into())
}

pub fn listening(port: u16) -> bool {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(80)).is_ok()
}
