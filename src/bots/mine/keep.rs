use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail, ensure};
use serde_json::{Map, Value, json};

use super::check;
use super::look::{Look, Pick, clean, suited};
use crate::bots::plugin::NAME;
use crate::bots::store::load_config;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bot {
    pub id: String,
    pub name: String,
    pub job: String,
    pub when: String,
    pub look: Look,
    pub session: String,
    pub wake: Option<String>,
    pub paused: bool,
    pub held: bool,
    pub wants: String,
    pub needs: Vec<String>,
    pub by: String,
    pub about: String,
    pub checker: String,
    pub(super) since: String,
}

pub fn folder(home: &Path) -> PathBuf {
    home.join("mybots")
}

fn file(home: &Path, id: &str) -> PathBuf {
    folder(home).join(id).join("bot.json")
}

pub fn write(path: &Path, data: &Value) -> anyhow::Result<()> {
    let into = path.parent().ok_or_else(|| anyhow!("no folder"))?;
    std::fs::create_dir_all(into)?;
    let new = into.join(format!(".{}.{}", std::process::id(), Pick::any().roll()));
    std::fs::write(&new, serde_json::to_string_pretty(data)?)?;
    std::fs::rename(&new, path)?;
    Ok(())
}

pub fn read(path: &Path) -> anyhow::Result<Map<String, Value>> {
    let said: Value = serde_json::from_str(&std::fs::read_to_string(path)?)?;
    said.as_object().cloned().ok_or_else(|| anyhow!("{} is not a JSON object", path.display()))
}

fn load(home: &Path, id: &str) -> Option<Bot> {
    let said = read(&file(home, id)).ok()?;
    let text = |key: &str| said.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
    let job = text("job");
    let usual = || suited(&job, &[], &mut Pick::of(id));
    let look = match said.get("look").and_then(Value::as_object) {
        Some(look) if look.contains_key("form") => clean(look, None).unwrap_or_else(|_| usual()),
        Some(look) => {
            let color = look.iter().filter(|(key, _)| *key == "color").map(|(k, v)| (k.clone(), v.clone())).collect();
            clean(&color, Some(&usual())).unwrap_or_else(|_| usual())
        }
        None => usual(),
    };
    let plain = |s: &String| s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
    Some(Bot {
        id: id.into(),
        name: Some(text("name")).filter(|n| !n.is_empty()).unwrap_or_else(|| id.into()),
        when: text("when"),
        wants: text("wants"),
        by: text("by"),
        about: text("about"),
        checker: text("checker"),
        needs: serde_json::from_value(said.get("needs").cloned().unwrap_or_default()).unwrap_or_default(),
        session: Some(text("session")).filter(plain).unwrap_or_default(),
        wake: Some(text("wake")).filter(|w| !w.is_empty()),
        paused: said.get("paused") == Some(&json!(true)),
        held: said.get("held") == Some(&json!(true)),
        since: Some(text("created_at")).filter(|s| !s.is_empty()).unwrap_or_else(|| text("made")),
        look,
        job,
    })
}

pub fn everyone(home: &Path) -> Vec<Bot> {
    let folders = std::fs::read_dir(folder(home)).into_iter().flatten().flatten();
    let names = folders.filter_map(|f| f.file_name().into_string().ok()).filter(|n| !n.starts_with('.'));
    let mut all: Vec<Bot> = names.filter_map(|id| load(home, &id)).collect();
    all.sort_by(|a, b| (&a.since, &a.id).cmp(&(&b.since, &b.id)));
    all
}

pub fn save(home: &Path, id: &str, changed: Value) -> anyhow::Result<()> {
    let mut said = read(&file(home, id))?;
    said.extend(changed.as_object().cloned().unwrap_or_default());
    write(&file(home, id), &Value::Object(said))
}

pub fn tidy(text: &str, most: usize) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(most).collect()
}

pub fn make(home: &Path, name: &str, job: &str, look: &Look) -> anyhow::Result<Bot> {
    let (name, job) = (tidy(name, 40), tidy(job, 400));
    ensure!(!name.is_empty(), "a bot needs a name");
    let others: Vec<Look> = everyone(home).into_iter().map(|b| b.look).collect();
    let look = clean(look, Some(&suited(&job, &others, &mut Pick::any())))?;
    let plain =
        name.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' }).collect::<String>();
    let base: String = plain.split_whitespace().collect::<Vec<_>>().join("-").chars().take(30).collect();
    let base = Some(base).filter(|b| !b.is_empty()).unwrap_or_else(|| "bot".into());
    std::fs::create_dir_all(folder(home))?;
    for n in 1..1000 {
        let id = if n == 1 { base.clone() } else { format!("{base}-{n}") };
        match std::fs::create_dir(folder(home).join(&id)) {
            Ok(()) => {
                let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, false);
                let said = json!({"version": 1, "id": id, "name": name, "created_at": now, "job": job, "look": look});
                write(&file(home, &id), &said)?;
                return load(home, &id).ok_or_else(|| anyhow!("it could not be read back"));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    bail!("there are too many bots called {name}")
}

pub fn remove(home: &Path, bot: &Bot) -> anyhow::Result<()> {
    if bot.wake.is_some() {
        run_at(home, bot, "")?;
    }
    let kept = folder(home).join(".removed");
    std::fs::create_dir_all(&kept)?;
    let now = chrono::Utc::now().timestamp_millis();
    Ok(std::fs::rename(folder(home).join(&bot.id), kept.join(format!("{}-{now}", bot.id)))?)
}

pub fn find(home: &Path, said: &str) -> anyhow::Result<Bot> {
    let all = everyone(home);
    let names = all.iter().map(|b| b.name.as_str()).collect::<Vec<_>>().join(", ");
    let found = all.iter().find(|b| [&b.id, &b.name].iter().any(|n| n.eq_ignore_ascii_case(said.trim())));
    found.cloned().ok_or_else(|| {
        anyhow!("no bot is called '{said}'. Bots: {}", if names.is_empty() { "none yet" } else { &names })
    })
}

pub fn program() -> PathBuf {
    for name in ["GRAY_BIN", "GRAY_EXE", "GRAY_GUI_GRAY_BIN"] {
        if let Some(path) = std::env::var_os(name).filter(|p| !p.is_empty()) {
            return path.into();
        }
    }
    let beside = user().join(".local/bin/gray");
    if beside.exists() { beside } else { "gray".into() }
}

pub fn user() -> PathBuf {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    home.map(PathBuf::from).filter(|p| p.is_dir()).unwrap_or_else(|| ".".into())
}

pub fn quiet(program: impl AsRef<std::ffi::OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut command = Command::new(program);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    command
}

pub struct Ran {
    pub ok: bool,
    pub out: String,
    pub err: String,
}

pub fn run(command: Command, input: Option<&str>, limit: Duration) -> anyhow::Result<Ran> {
    run_until(command, input, limit, &AtomicBool::new(false))
}

pub fn run_until(mut command: Command, input: Option<&str>, limit: Duration, stop: &AtomicBool) -> anyhow::Result<Ran> {
    command.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() });
    let mut child =
        command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("Gray could not be started")?;
    if let (Some(mut to), Some(input)) = (child.stdin.take(), input.map(str::to_string)) {
        std::thread::spawn(move || std::io::Write::write_all(&mut to, input.as_bytes()));
    }
    fn all(from: Option<impl Read + Send + 'static>) -> std::thread::JoinHandle<String> {
        std::thread::spawn(move || {
            let mut said = Vec::new();
            let _ = from.map(|mut f| f.read_to_end(&mut said));
            String::from_utf8_lossy(&said).into_owned()
        })
    }
    let (out, err) = (all(child.stdout.take()), all(child.stderr.take()));
    let until = Instant::now() + limit;
    let ended = loop {
        match child.try_wait()? {
            Some(ended) => break ended,
            None if Instant::now() > until || stop.load(Ordering::Relaxed) => {
                let _ = child.kill();
                let _ = child.wait();
                bail!("Gray took too long to answer");
            }
            None => std::thread::sleep(Duration::from_millis(15)),
        }
    };
    let text = |from: std::thread::JoinHandle<String>| from.join().unwrap_or_default();
    Ok(Ran { ok: ended.success(), out: text(out), err: text(err) })
}

fn gray(words: &[&str]) -> anyhow::Result<String> {
    let mut command = quiet(program());
    command.args(words).current_dir(user());
    let ran = run(command, None, Duration::from_secs(4))?;
    let said = [&ran.err, &ran.out].into_iter().find(|s| !s.trim().is_empty()).map_or("no reason given", |s| s.trim());
    if !ran.ok {
        let old = ["unrecognized subcommand", "unexpected argument"].iter().any(|s| said.contains(s));
        ensure!(!old, "this needs a newer Gray");
        bail!("{}", tidy(said.lines().next().unwrap_or_default().trim_start_matches("Error: "), 200));
    }
    Ok(format!("{}\n{}", ran.out, ran.err))
}

fn object(said: &str) -> anyhow::Result<Value> {
    let line = said.lines().find(|l| l.starts_with('{')).ok_or_else(|| anyhow!("Gray gave no answer"))?;
    Ok(serde_json::from_str(line)?)
}

impl Bot {
    pub fn chat_file(&self, home: &Path) -> PathBuf {
        home.join("sessions").join(format!("{}.jsonl", self.session))
    }

    pub fn has_chat(&self, home: &Path) -> bool {
        !self.session.is_empty() && self.chat_file(home).is_file()
    }

    pub fn chat(&self, home: &Path) -> anyhow::Result<String> {
        if self.has_chat(home) {
            return Ok(self.session.clone());
        }
        let said = object(&gray(&["sessions", "keep", "--new", "--name", &self.name, "--by", NAME])?)?;
        let session = said["session"].as_str().ok_or_else(|| anyhow!("Gray made no chat"))?;
        save(home, &self.id, json!({"session": session}))?;
        Ok(session.into())
    }
}

pub fn run_at(home: &Path, bot: &Bot, when: &str) -> anyhow::Result<String> {
    let (when, mut wake, mut note) = (tidy(when, 80), None, String::new());
    if !when.is_empty() {
        let chat = bot.chat(home)?;
        let job = ["cron", "add", &when, DO_IT, "--name", &bot.name, "--deliver", "origin"];
        let said = gray(&[&job[..], &["--origin-session", &chat]].concat())?;
        let added = said.lines().find_map(|l| l.strip_prefix("added ")?.split_whitespace().next());
        wake = Some(added.ok_or_else(|| anyhow!("Gray did not say that it was added"))?.to_string());
        if said.contains('⚠') {
            note = "It starts once the gateway runs: gray gateway install".into();
        }
    }
    save(home, &bot.id, json!({"when": when, "wake": wake, "paused": false, "held": false, "wants": ""}))?;
    let Some(old) = &bot.wake else { return Ok(note) };
    if let Err(e) = gray(&["cron", "remove", old]).map(drop)
        && !e.to_string().contains("unknown cron job")
    {
        save(
            home,
            &bot.id,
            json!({"when": bot.when, "wake": old, "paused": bot.paused, "held": bot.held, "wants": bot.wants}),
        )?;
        if let Some(wake) = &wake {
            gray(&["cron", "remove", wake])?;
        }
        return Err(e);
    }
    Ok(note)
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Today {
    pub most: u64,
    pub runs: u64,
    pub stopped: bool,
}

pub fn daily(home: &Path, bot: &Bot, most: Option<u64>) -> anyhow::Result<Today> {
    let (chat, most) = (bot.chat(home)?, most.map(|m| m.to_string()));
    let said = object(&gray(&[&["cron", "limit", &chat], most.as_deref().as_slice()].concat())?)?;
    let count = |key: &str| said[key].as_u64().unwrap_or_default();
    Ok(Today { most: count("per_day"), runs: count("runs"), stopped: said["stopped"] == true })
}

fn day() -> String {
    chrono::Local::now().date_naive().to_string()
}

pub fn save_today(home: &Path, all: &HashMap<String, Today>) -> anyhow::Result<()> {
    let all: Map<String, Value> = all.iter().map(|(id, t)| (id.clone(), json!([t.most, t.runs, t.stopped]))).collect();
    write(&folder(home).join(".today.json"), &json!({"day": day(), "bots": all}))
}

pub fn known_today(home: &Path) -> HashMap<String, Today> {
    let kept = read(&folder(home).join(".today.json")).unwrap_or_default();
    let all = kept.get("bots").filter(|_| kept.get("day") == Some(&json!(day()))).and_then(Value::as_object);
    let one = |said: &Value| Today {
        most: said[0].as_u64().unwrap_or_default(),
        runs: said[1].as_u64().unwrap_or_default(),
        stopped: said[2] == true,
    };
    all.into_iter().flatten().map(|(id, said)| (id.clone(), one(said))).collect()
}

pub fn pause(home: &Path, bot: &Bot, on: bool) -> anyhow::Result<()> {
    let Some(wake) = &bot.wake else { return Ok(()) };
    gray(&["cron", if on { "pause" } else { "resume" }, wake])?;
    save(home, &bot.id, json!({"paused": on, "held": on && bot.held}))
}

pub fn hold(home: &Path, bot: &Bot, on: bool) -> anyhow::Result<()> {
    if let Some(wake) = bot.wake.as_ref().filter(|_| !bot.paused) {
        gray(&["cron", if on { "pause" } else { "resume" }, wake])?;
    }
    save(home, &bot.id, json!({"held": on && bot.wake.is_some()}))
}

pub fn rename(home: &Path, bot: &Bot, name: &str) -> anyhow::Result<()> {
    save(home, &bot.id, json!({"name": name}))?;
    if bot.has_chat(home) {
        gray(&["sessions", "keep", &bot.session, "--name", name])?;
    }
    Ok(())
}

pub const DO_IT: &str = "Do your job now.";

pub const OLD: &str = "mybots";

pub fn take_over(home: &Path) {
    let own = everyone(home).into_iter().map(|b| b.session).filter(|s| !s.is_empty());
    let outside = load_config(home).unwrap_or_default().bots.into_values().map(|b| b.session_id);
    for session in own.chain(outside) {
        let path = home.join("sessions").join(format!("{session}.standing"));
        let Ok(mut said) = read(&path) else { continue };
        if said.get("by").and_then(Value::as_str).is_some_and(|by| [OLD, crate::PLUGIN_NAME].contains(&by)) {
            said.insert("by".into(), json!(NAME));
            if let Err(e) = write(&path, &Value::Object(said)) {
                log::warn!("the chat {session} was not taken over: {e}");
            }
        }
    }
}

pub fn has_old(home: &Path) -> bool {
    home.join("plugins").join(format!("{OLD}-manifest.json")).is_file()
}

pub fn drop_old() -> anyhow::Result<()> {
    gray(&["plugin", "remove", OLD]).map(drop)
}

pub fn brief(home: &Path, session: &str) -> Option<String> {
    let bot = everyone(home).into_iter().find(|b| !session.is_empty() && b.session == session)?;
    let job = if bot.job.is_empty() {
        "not set yet. Ask the person what it should be and save it with bot_change"
    } else {
        &bot.job
    };
    let when = if bot.when.is_empty() { String::new() } else { format!("You do it by yourself: {}.\n", bot.when) };
    Some(format!(
        "You are {}, one of the person's own bots (id {}), and this chat is yours for good.\nYour job: {job}\n{when}\
         A message that says \"Do your job now\" comes from your schedule, not from the person. They read your answer \
         later, so say what you found or did in a few lines, and when nothing needs them, say that in one. When they \
         have to decide something, end with one question, and under it two to four choices as a list, nothing after it.{}",
        bot.name,
        bot.id,
        bot.checker(home).map(|by| check::rule(&by)).unwrap_or_default()
    ))
}
