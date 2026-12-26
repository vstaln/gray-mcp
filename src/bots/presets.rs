use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::bots::store::{BotRecord, bots_dir};

const BUILT_IN: &str = include_str!("presets.json");
pub const OTHER: &str = "other";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Place {
    Computer,
    Online,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Wake {
    Events,
    Webhook,
    Checks,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Preset {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub place: Place,
    pub wake: Wake,
    pub steps: String,
    #[serde(default)]
    pub wake_steps: String,
}

pub fn all(home: &Path) -> Vec<Preset> {
    let mut presets: Vec<Preset> = serde_json::from_str(BUILT_IN).unwrap_or_default();
    let own: Vec<Preset> = std::fs::read_to_string(bots_dir(home).join("presets.json"))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    for preset in own {
        match presets.iter_mut().find(|p| p.id == preset.id) {
            Some(existing) => *existing = preset,
            None => {
                let at = presets.iter().position(|p| p.id == OTHER).unwrap_or(presets.len());
                presets.insert(at, preset);
            }
        }
    }
    presets
}

pub fn find(home: &Path, name: &str) -> Option<Preset> {
    let name = name.trim().to_ascii_lowercase();
    all(home).into_iter().find(|p| p.id == name || p.aliases.contains(&name))
}

pub fn of(home: &Path, bot: &BotRecord) -> Option<Preset> {
    let id = serde_json::to_value(&bot.kind).ok()?;
    find(home, id.as_str()?).or_else(|| find(home, OTHER))
}
