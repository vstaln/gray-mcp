use std::path::{Path, PathBuf};

use serde_json::Value;

pub struct Own {
    pub id: String,
    pub name: String,
    pub session: String,
}

pub fn all(home: &Path) -> Vec<Own> {
    let folders = std::fs::read_dir(home.join("mybots")).into_iter().flatten().flatten();
    folders.filter_map(|f| read(&f.path())).collect()
}

fn read(folder: &Path) -> Option<Own> {
    let id = folder.file_name()?.to_str().filter(|n| !n.starts_with('.'))?.to_string();
    let said = json(&folder.join("bot.json"))?;
    let text = |key: &str| said[key].as_str().unwrap_or_default().to_string();
    let name = Some(text("name")).filter(|n| !n.is_empty()).unwrap_or_else(|| id.clone());
    let session = text("session");
    let plain = session.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
    Some(Own { id, name, session: if plain { session } else { String::new() } })
}

pub fn find(home: &Path, said: &str) -> Option<Own> {
    all(home).into_iter().find(|o| o.id.eq_ignore_ascii_case(said.trim()) || o.name.eq_ignore_ascii_case(said.trim()))
}

pub fn of_session(home: &Path, session: &str) -> Option<Own> {
    all(home).into_iter().find(|o| !session.is_empty() && o.session == session)
}

impl Own {
    pub fn standing(&self, home: &Path) -> Value {
        json(&home.join("sessions").join(format!("{}.standing", self.session))).unwrap_or_default()
    }

    pub fn folder(&self, home: &Path) -> Option<PathBuf> {
        let chat = std::fs::read_to_string(home.join("sessions").join(format!("{}.jsonl", self.session))).ok()?;
        let header: Value = serde_json::from_str(chat.lines().next()?).ok()?;
        Some(PathBuf::from(header["cwd"].as_str()?)).filter(|p| p.is_dir())
    }
}

fn json(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}
