use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow, ensure};
use serde_json::{Map, Value, json};

use super::keep::{self, Bot, tidy};
use super::look::{Look, clean};
use crate::bots::store::visible_text;

const MARK: &str = "gray_bot";
const MOST: u64 = 64 * 1024;
const HUB: &str = "essentials";
const MOVED: [&str; 12] = [
    "memory", "search", "comms", "recall", "connect", "git", "git-flow", "context", "session", "prompt", "tasks", "mcp",
];
const KEYS: [&str; 8] = [MARK, "name", "about", "job", "look", "when", "needs", "by"];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pack {
    pub name: String,
    pub about: String,
    pub job: String,
    pub when: String,
    pub needs: Vec<String>,
    pub by: String,
    pub look: Look,
}

impl Pack {
    pub fn of(bot: &Bot, about: &str, needs: &[String], by: &str) -> anyhow::Result<Self> {
        let mut needs = if needs.is_empty() { bot.needs.clone() } else { needs.to_vec() };
        let when = if bot.when.is_empty() { &bot.wants } else { &bot.when };
        if !when.is_empty() && !needs.iter().any(|n| n == "gateway") {
            needs.push("gateway".into());
        }
        let said = json!({MARK: 1, "name": bot.name, "about": if about.is_empty() { &bot.about } else { about }, "job": bot.job, "look": bot.look,
            "when": when, "needs": needs, "by": by});
        Self::open(&said).with_context(|| format!("{} can't be shared yet", bot.name))
    }

    pub fn read(path: &Path) -> anyhow::Result<Self> {
        let size = std::fs::metadata(path).with_context(|| format!("no file at {}", path.display()))?.len();
        ensure!(size <= MOST, "{} is too big to be a shared bot", path.display());
        let said = std::fs::read_to_string(path).context("it is not text")?;
        Self::open(&serde_json::from_str(&said).context("it is not a shared bot")?)
    }

    pub fn open(said: &Value) -> anyhow::Result<Self> {
        let said =
            said.as_object().filter(|s| s.contains_key(MARK)).ok_or_else(|| anyhow!("it is not a shared bot"))?;
        ensure!(said[MARK] == 1, "it was made with a newer Gray. Update the Bots plugin first");
        if let Some(extra) = said.keys().find(|k| !KEYS.contains(&k.as_str())) {
            anyhow::bail!("it holds '{}', which a shared bot can't", visible_text(&tidy(extra, 40)));
        }
        let needs = said.get("needs").and_then(Value::as_array).cloned().unwrap_or_default();
        let needs: Option<Vec<String>> = needs.iter().map(|n| n.as_str().map(str::to_string)).collect();
        let needs = needs.filter(|n| n.len() <= 8 && n.iter().all(|n| plugin(n)));
        let needs = needs.map(|all| {
            let mut now: Vec<String> = Vec::new();
            for need in all {
                let need = if MOVED.contains(&need.as_str()) { HUB.into() } else { need };
                if !now.contains(&need) {
                    now.push(need);
                }
            }
            now
        });
        let look = said.get("look").and_then(Value::as_object).cloned().unwrap_or_default();
        let pack = Self {
            name: line(said, "name", 40)?,
            about: line(said, "about", 140)?,
            job: line(said, "job", 400)?,
            when: line(said, "when", 80)?,
            by: line(said, "by", 40)?,
            needs: needs.ok_or_else(|| anyhow!("what it needs is not a list of plugins"))?,
            look: if look.is_empty() { look } else { clean(&look, None).context("its look can't be drawn")? },
        };
        ensure!(!pack.name.is_empty(), "it has no name");
        ensure!(!pack.job.is_empty(), "it has no job");
        let first = pack.when.chars().next();
        ensure!(first.is_none_or(|c| c.is_alphanumeric() || c == '*'), "when it works is not a time");
        Ok(pack)
    }

    pub fn json(&self) -> Value {
        let mut said = json!({MARK: 1, "name": self.name, "job": self.job});
        for (key, value) in [("about", &self.about), ("when", &self.when), ("by", &self.by)] {
            if !value.is_empty() {
                said[key] = json!(value);
            }
        }
        if !self.needs.is_empty() {
            said["needs"] = json!(self.needs);
        }
        if !self.look.is_empty() {
            said["look"] = json!(self.look);
        }
        said
    }

    pub fn save(&self, to: Option<&Path>) -> anyhow::Result<PathBuf> {
        let name: String =
            self.name.to_lowercase().chars().filter(|c| c.is_ascii_alphanumeric() || *c == ' ').collect();
        let name = name.split_whitespace().collect::<Vec<_>>().join("-");
        let name = if name.is_empty() { "bot".into() } else { name };
        let path = match to {
            Some(to) if !to.is_dir() => to.to_path_buf(),
            to => {
                let down = keep::user().join("Downloads");
                let into = to.map(Path::to_path_buf).unwrap_or(if down.is_dir() { down } else { keep::user() });
                let free = |n: &usize| {
                    let n = if *n == 1 { String::new() } else { format!("-{n}") };
                    into.join(format!("{name}{n}.bot.json"))
                };
                (1..1000).find(|n| !free(n).exists()).map(|n| free(&n)).ok_or_else(|| anyhow!("no free name"))?
            }
        };
        ensure!(!path.exists(), "{} is there already", path.display());
        keep::write(&path, &self.json())?;
        Ok(path)
    }

    pub fn add(&self, home: &Path) -> anyhow::Result<Bot> {
        let bot = keep::make(home, &self.name, &self.job, &self.look)?;
        keep::save(
            home,
            &bot.id,
            json!({"about": self.about, "wants": self.when, "needs": self.needs, "by": self.by}),
        )?;
        keep::find(home, &bot.id)
    }

    pub fn told(&self, home: &Path) -> String {
        let mut said = self.name.clone();
        if !self.by.is_empty() {
            said += &format!(", by {} (not checked by Gray)", self.by);
        }
        if !self.about.is_empty() {
            said += &format!("\n{}", self.about);
        }
        said += &format!("\n\nIts job, all of it: {}\n", self.job);
        if !self.when.is_empty() {
            said += &format!("It wants to work by itself: {}. That stays off until you turn it on.\n", self.when);
        }
        let missing = missing(home, &self.needs);
        if !missing.is_empty() {
            said += &format!("It needs plugins you don't have: {}.\n", missing.join(", "));
        }
        said + "It can do what you can on this computer, like any bot of yours.\n"
    }
}

fn line(said: &Map<String, Value>, key: &str, most: usize) -> anyhow::Result<String> {
    let text = match said.get(key) {
        None | Some(Value::Null) => return Ok(String::new()),
        Some(Value::String(text)) => tidy(text, most + 1),
        Some(_) => anyhow::bail!("its {key} is not text"),
    };
    ensure!(text.chars().count() <= most, "its {key} is longer than {most} letters");
    ensure!(visible_text(&text) == text, "its {key} holds letters that can't be seen");
    if let Some(what) = private(&text) {
        anyhow::bail!("its {key} holds {what}. Take that out first");
    }
    Ok(text)
}

fn plugin(name: &str) -> bool {
    (1..=40).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn private(text: &str) -> Option<&'static str> {
    let edge = |c: char| matches!(c, ',' | '.' | ';' | ':' | '"' | '\'' | '(' | ')' | '<' | '>');
    text.split_whitespace().map(|w| w.trim_matches(edge)).find_map(|word| {
        let home = ["/home/", "/Users/", ":\\Users\\"].iter().any(|p| word.contains(p));
        let mail = word.split_once('@').is_some_and(|(who, at)| !who.is_empty() && at.contains('.'));
        let key = ["sk-", "ghp_", "gho_", "github_pat_", "xox", "AKIA", "AIza", "glpat-"];
        let digits = word.chars().filter(char::is_ascii_digit).count();
        let letters = word.chars().filter(char::is_ascii_alphabetic).count();
        let long = word.len() >= 24 && digits >= 4 && letters >= 4 && !word.contains('/');
        match () {
            () if home => Some("a folder on your computer"),
            () if mail => Some("an email address"),
            () if long || word.len() >= 16 && key.iter().any(|k| word.contains(k)) => Some("what looks like a key"),
            () => None,
        }
    })
}

pub fn missing(home: &Path, needs: &[String]) -> Vec<String> {
    let dir = home.join("plugins");
    let lock = keep::read(&dir.join("lock.json")).unwrap_or_default();
    let on = lock.get("plugins").and_then(Value::as_object).into_iter().flatten().filter(|(_, p)| p["enabled"] == true);
    let have: Vec<(&String, Vec<Value>)> = on
        .map(|(name, _)| {
            let manifest = keep::read(&dir.join(format!("{name}-manifest.json"))).unwrap_or_default();
            (name, manifest.get("parts").and_then(Value::as_array).cloned().unwrap_or_default())
        })
        .collect();
    let here = |n: &String| have.iter().any(|(name, parts)| *name == n || parts.iter().any(|p| p["name"] == json!(n)));
    needs.iter().filter(|n| !here(n)).cloned().collect()
}
