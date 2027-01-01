use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, ensure};
use serde_json::{Value, json};

use super::keep;
use super::look::{Look, clean};
use super::tools::guide;

pub struct Asking {
    pub bot: String,
    pub stopped: Arc<AtomicBool>,
    done: Arc<Mutex<Option<Result<Look, String>>>>,
}

pub(super) fn picked(said: &str) -> Option<Value> {
    let (mut found, mut at) = (None, 0);
    while let Some(next) = said[at..].find('{') {
        at += next;
        let mut read = serde_json::Deserializer::from_str(&said[at..]).into_iter::<Value>();
        match read.next() {
            Some(Ok(value)) => {
                at += read.byte_offset();
                found = Some(value);
            }
            _ => at += 1,
        }
    }
    found
}

fn design(ask: &str, before: &Look, stopped: &AtomicBool) -> anyhow::Result<Look> {
    let work = std::env::temp_dir().join(format!("gray-bots-{}", std::process::id()));
    std::fs::create_dir_all(&work)?;
    let mut command = keep::quiet(keep::program());
    command.args(["--bare", "--max-requests", "1", "--max-wall-secs", "150", "-p", "-"]).current_dir(&work);
    command.env("GRAY_SESSION_ORIGIN", crate::bots::plugin::NAME);
    let ran = keep::run_until(command, Some(ask), Duration::from_secs(180), stopped);
    let _ = std::fs::remove_dir_all(&work);
    let ran = ran?;
    let said = picked(&ran.out).filter(|_| ran.ok).ok_or_else(|| {
        let why = [&ran.err, &ran.out].into_iter().find_map(|s| s.trim().lines().last().map(str::to_string));
        anyhow!("{}", why.unwrap_or_else(|| "no answer".into()))
    })?;
    let said = said["look"].as_object().or(said.as_object()).cloned().unwrap_or_default();
    ensure!(!said.is_empty(), "the answer was empty");
    clean(&said, Some(before))
}

impl Asking {
    pub fn start(id: &str, name: &str, job: &str, look: &Look, wish: &str) -> Self {
        let job = if job.is_empty() { "not set" } else { job };
        let ask = format!(
            "Design how a bot looks. Its name is '{name}' and its job is '{job}'.\n\n{}\n\nIts look now:\n{}\n\n\
             The person asked: {wish}\n\nChange what they asked for and keep the rest. When it has parts and they \
             change, give the whole list again. Run no commands. Answer with the JSON of the look and nothing else.",
            guide(),
            json!(look)
        );
        let (stopped, done) = (Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(None)));
        let (stop, made, before) = (stopped.clone(), done.clone(), look.clone());
        std::thread::spawn(move || {
            let said = design(&ask, &before, &stop).map_err(|e| keep::tidy(&format!("That did not work: {e}"), 160));
            *made.lock().unwrap_or_else(|e| e.into_inner()) = Some(said);
        });
        Self { bot: id.into(), stopped, done }
    }

    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
    }

    pub fn answer(&self) -> Option<Result<Look, String>> {
        self.done.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}
