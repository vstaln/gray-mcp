use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use serde_json::Value;

use super::{keep, news};

const TAIL: u64 = 1 << 20;
const SCHEDULED: &str = "[Cron delivery: ";
const BACKGROUND: &str = "[gateway · system ·";

pub fn told(home: &Path, session: &str) -> Option<String> {
    let bot = keep::everyone(home).into_iter().find(|b| !session.is_empty() && b.session == session)?;
    let (scheduled, open) = last(&bot.chat_file(home))?;
    if scheduled && open {
        let held =
            bot.held || keep::hold(home, &bot, true).map_err(|e| log::warn!("{} did not wait: {e}", bot.id)).is_ok();
        let still = if held { " Your schedule stands still until they answer." } else { "" };
        return Some(format!(
            "The question you asked last still waits for the person, so do no work in this run.{still} Say only the \
             same question again, with the same choices, and nothing else."
        ));
    }
    if scheduled {
        return None;
    }
    if bot.held
        && let Err(e) = keep::hold(home, &bot, false)
    {
        log::warn!("the schedule of {} did not go on: {e}", bot.id);
        return Some(format!(
            "Your schedule stood still while your question waited, and could not be started again: {e}. Tell the \
             person that Resume on the Bots page starts it."
        ));
    }
    open.then(|| {
        "You stopped to ask the person something. If this message answers it, go on with that job from where you \
         stopped, with what you already found, and finish it. If it does not, answer it, and ask again only if you \
         still need to know."
            .into()
    })
}

fn by_itself(text: &str) -> bool {
    let mut lines = text.lines().map(str::trim);
    let rest = lines.find(|l| !(l.is_empty() || *l == keep::DO_IT || l.starts_with(SCHEDULED)));
    text.starts_with(SCHEDULED) && rest.is_none_or(|l| l.starts_with(BACKGROUND))
}

fn last(chat: &Path) -> Option<(bool, bool)> {
    let mut file = std::fs::File::open(chat).ok()?;
    let long = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(long.saturating_sub(TAIL))).ok()?;
    let mut kept = Vec::new();
    file.read_to_end(&mut kept).ok()?;
    let kept = String::from_utf8_lossy(&kept);
    let mut scheduled = None;
    for line in kept.lines().rev() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else { continue };
        let said = &entry["message"];
        let parts = said["content"].as_array().into_iter().flatten();
        let text: Vec<&str> = parts.filter(|p| p["type"] == "text").filter_map(|p| p["text"].as_str()).collect();
        let text = text.join("\n");
        if text.trim().is_empty() || said["injected"] == true {
            continue;
        }
        match (said["role"].as_str(), scheduled) {
            (Some("user"), None) => scheduled = Some(by_itself(&text)),
            (Some("user"), Some(_)) if !by_itself(&text) => break,
            (Some("assistant"), Some(now)) => return Some((now, news::waits(&text))),
            (Some("assistant"), None) => return None,
            _ => {}
        }
    }
    Some((scheduled?, false))
}
