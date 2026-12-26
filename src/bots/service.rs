use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use anyhow::{anyhow, ensure};

use crate::bots::store::{bots_dir, ensure_private_dir, load_config, write_private};

const NAME: &str = "gray-bots";

enum Supervisor {
    Runit(PathBuf),
    Systemd(PathBuf),
    None,
}

fn user_home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

fn detect() -> Supervisor {
    let runit = || {
        Supervisor::Runit(
            std::env::var_os("SVDIR").map(PathBuf::from).unwrap_or_else(|| user_home().join(".config/service")),
        )
    };
    let systemd = || {
        let base =
            std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| user_home().join(".config"));
        Supervisor::Systemd(base.join("systemd/user"))
    };
    match std::env::var("GRAY_BOTS_SUPERVISOR").as_deref() {
        Ok("runit") => return runit(),
        Ok("systemd") => return systemd(),
        Ok("none") => return Supervisor::None,
        _ => {}
    }
    let pid1 = std::fs::read_to_string("/proc/1/comm").unwrap_or_default();
    let usable_systemd =
        || find_in_path("systemctl").is_some() && succeeds("systemctl", &["--user", "show-environment"]);
    match pid1.trim() {
        "runit" | "runsvdir" => runit(),
        "systemd" if usable_systemd() => systemd(),
        _ if find_in_path("sv").is_some() => runit(),
        _ if usable_systemd() => systemd(),
        _ => Supervisor::None,
    }
}

fn find_in_path(cmd: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join(cmd)).find(|p| p.is_file())
}

fn run(program: &str, args: &[&str]) -> std::io::Result<Output> {
    Command::new(program).args(args).stdin(Stdio::null()).output()
}

fn succeeds(program: &str, args: &[&str]) -> bool {
    run(program, args).is_ok_and(|o| o.status.success())
}

fn checked(program: &str, args: &[&str]) -> anyhow::Result<()> {
    let out = run(program, args)?;
    ensure!(
        out.status.success(),
        "{program} {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(())
}

fn definition(sup: &Supervisor) -> Option<PathBuf> {
    match sup {
        Supervisor::Runit(dir) => Some(dir.join(NAME).join("run")),
        Supervisor::Systemd(dir) => Some(dir.join(format!("{NAME}.service"))),
        Supervisor::None => None,
    }
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn unit_quote(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"").replace('%', "%%")
}

fn home_line(sup: &Supervisor, home: &Path) -> String {
    let home = home.display().to_string();
    match sup {
        Supervisor::Systemd(_) => format!("Environment=\"GRAY_HOME={}\"\n", unit_quote(&home)),
        _ => format!("export GRAY_HOME={}\n", shell_quote(&home)),
    }
}

fn installed(sup: &Supervisor, home: &Path) -> bool {
    definition(sup)
        .and_then(|path| std::fs::read_to_string(path).ok())
        .is_some_and(|body| body.contains(&home_line(sup, home)))
}

pub fn always_on(home: &Path) -> bool {
    installed(&detect(), home)
}

fn pid_path(home: &Path) -> PathBuf {
    bots_dir(home).join("server.pid")
}

fn serving(pid: u32) -> Option<u32> {
    let out = run("ps", &["-ww", "-o", "args=", "-p", &pid.to_string()]).ok()?;
    String::from_utf8_lossy(&out.stdout).contains("bots serve").then_some(pid)
}

fn detached_pid(home: &Path) -> Option<u32> {
    serving(std::fs::read_to_string(pid_path(home)).ok()?.trim().parse().ok()?)
}

fn supervised_pid(sup: &Supervisor, home: &Path) -> Option<u32> {
    if !installed(sup, home) {
        return None;
    }
    let raw = match sup {
        Supervisor::Runit(dir) => std::fs::read_to_string(dir.join(NAME).join("supervise/pid")).ok()?,
        Supervisor::Systemd(_) => {
            let out = run("systemctl", &["--user", "show", "-p", "MainPID", "--value", NAME]).ok()?;
            String::from_utf8_lossy(&out.stdout).into_owned()
        }
        Supervisor::None => return None,
    };
    serving(raw.trim().parse().ok().filter(|p| *p > 0)?)
}

pub fn owned_pid(home: &Path) -> Option<u32> {
    supervised_pid(&detect(), home).or_else(|| detached_pid(home))
}

fn wait_until(mut done: impl FnMut() -> bool, tries: u32) -> bool {
    for _ in 0..tries {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    done()
}

fn gray_program() -> anyhow::Result<PathBuf> {
    std::env::var_os("GRAY_BIN")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| find_in_path("gray"))
        .ok_or_else(|| anyhow!("Gray's own program was not found, so the always-on service cannot be set up."))
}

fn kill(pid: u32) -> anyhow::Result<()> {
    checked("kill", &[&pid.to_string()])
}

fn install(sup: &Supervisor, home: &Path) -> anyhow::Result<()> {
    let gray = gray_program()?;
    let path = std::env::var("PATH").unwrap_or_default();
    let log = bots_dir(home).join("server.log");
    match sup {
        Supervisor::Runit(dir) => {
            let service = dir.join(NAME);
            std::fs::create_dir_all(&service)?;
            let script = format!(
                "#!/bin/sh\n{}export PATH={}\nexport GRAY_BIN={gray}\ncd \"$HOME\"\nexec {gray} bots serve >>{} 2>&1\n",
                home_line(sup, home),
                shell_quote(&path),
                shell_quote(&log.display().to_string()),
                gray = shell_quote(&gray.display().to_string()),
            );
            let file = service.join("run");
            std::fs::write(&file, script)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755))?;
            }
            let _ = std::fs::remove_file(service.join("down"));
            let service = service.display().to_string();
            ensure!(wait_until(|| succeeds("sv", &["up", &service]), 75), "runit did not pick up the service");
        }
        Supervisor::Systemd(dir) => {
            std::fs::create_dir_all(dir)?;
            let gray = unit_quote(&gray.display().to_string());
            let unit = format!(
                "[Unit]\nDescription=Gray bot server\n\n[Service]\n{}Environment=\"PATH={}\"\nEnvironment=\"GRAY_BIN={gray}\"\nExecStart=\"{gray}\" bots serve\nRestart=always\nRestartSec=2\n\n[Install]\nWantedBy=default.target\n",
                home_line(sup, home),
                unit_quote(&path),
            );
            std::fs::write(dir.join(format!("{NAME}.service")), unit)?;
            checked("systemctl", &["--user", "daemon-reload"])?;
            checked("systemctl", &["--user", "enable", NAME])?;
            checked("systemctl", &["--user", "restart", NAME])?;
        }
        Supervisor::None => {}
    }
    Ok(())
}

fn uninstall(sup: &Supervisor) -> anyhow::Result<()> {
    match sup {
        Supervisor::Runit(dir) => {
            let service = dir.join(NAME);
            let _ = run("sv", &["-w", "10", "down", &service.display().to_string()]);
            std::fs::remove_dir_all(&service)?;
        }
        Supervisor::Systemd(dir) => {
            checked("systemctl", &["--user", "disable", "--now", NAME])?;
            std::fs::remove_file(dir.join(format!("{NAME}.service")))?;
            let _ = run("systemctl", &["--user", "daemon-reload"]);
        }
        Supervisor::None => {}
    }
    Ok(())
}

pub fn start(home: &Path) -> anyhow::Result<String> {
    let port = load_config(home)?.port;
    let sup = detect();
    ensure_private_dir(&bots_dir(home))?;
    let address = format!("Bots on this computer can connect to http://127.0.0.1:{port}/mcp.");
    if matches!(sup, Supervisor::None) {
        start_detached(home, port)?;
        return Ok(format!("Started. {address} It will not start again by itself after a restart."));
    }
    ensure!(
        installed(&sup, home) || !definition(&sup).is_some_and(|p| p.exists()),
        "The always-on service already belongs to another Gray folder. Stop it there first."
    );
    if let Some(pid) = detached_pid(home) {
        kill(pid)?;
        let _ = std::fs::remove_file(pid_path(home));
        wait_until(|| !listening(port), 25);
    }
    ensure!(!listening(port) || supervised_pid(&sup, home).is_some(), "port {port} is already in use");
    let started = install(&sup, home).and_then(|()| {
        ensure!(
            wait_until(|| supervised_pid(&sup, home).is_some() && listening(port), 50),
            "the bot server did not start"
        );
        Ok(())
    });
    if let Err(e) = started {
        let _ = uninstall(&sup);
        return Err(e);
    }
    let mut said = format!("Started. {address} It starts again by itself after a restart.");
    if matches!(sup, Supervisor::Systemd(_))
        && run("loginctl", &["show-user", "--property=Linger"])
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("Linger=no"))
    {
        said.push_str(" It stops when you sign out unless you run `loginctl enable-linger`.");
    }
    Ok(said)
}

fn start_detached(home: &Path, port: u16) -> anyhow::Result<()> {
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
            return Ok(());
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
    let sup = detect();
    if installed(&sup, home) {
        uninstall(&sup)?;
    } else {
        let pid = detached_pid(home).ok_or_else(|| anyhow!("the server was started elsewhere; stop it there"))?;
        kill(pid)?;
    }
    let _ = std::fs::remove_file(pid_path(home));
    Ok("Stopped. Bots can't reach Gray until you start it again.".into())
}

pub fn listening(port: u16) -> bool {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(80)).is_ok()
}
