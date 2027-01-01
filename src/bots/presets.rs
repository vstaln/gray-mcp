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
pub struct Service {
    pub speaks: String,
    pub url: String,
    pub keys: String,
    pub steps: String,
    #[serde(default)]
    pub account: bool,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_url: Option<String>,
    #[serde(default)]
    pub waits: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connect: Vec<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub before: Vec<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub input: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connect_wake: Vec<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wake_input: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub a2a: Option<String>,
    #[serde(default)]
    pub calls_in: bool,
    #[serde(default)]
    pub after: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hosts: Vec<String>,
    #[serde(default)]
    pub paste: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub wake_tell: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_ready: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub turn_off: Vec<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub turn_off_input: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<Service>,
}

impl Preset {
    pub fn signs_in_from(&self, host: &str) -> bool {
        let own = self.open.as_deref().and_then(|u| url::Url::parse(u).ok());
        let own = own.as_ref().and_then(|u| u.host_str());
        let under = |of: &str| host == of || host.strip_suffix(of).is_some_and(|rest| rest.ends_with('.'));
        own.into_iter().chain(self.hosts.iter().map(String::as_str)).any(under)
    }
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
    find(home, &bot.kind).or_else(|| find(home, OTHER))
}

pub fn label(home: &Path, bot: &BotRecord) -> String {
    of(home, bot).map_or_else(|| "Another bot".into(), |p| p.name)
}

pub fn is_local(home: &Path, bot: &BotRecord) -> bool {
    of(home, bot).is_none_or(|p| p.place == Place::Computer)
}

pub fn wake_summary(home: &Path, bot: &BotRecord) -> &'static str {
    match of(home, bot).map(|p| p.wake) {
        Some(Wake::Events) => "can be told about new messages once it subscribes",
        Some(Wake::Webhook) => "can be woken once you add its wake address",
        _ => "checks for messages itself",
    }
}
