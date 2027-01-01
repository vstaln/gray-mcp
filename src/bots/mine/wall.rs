use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::ask::Asking;
use super::keep::{self, Bot, Today};
use super::look::{self, COLORS, Look, NAMES, Pick, clean, styled, suited, surprise, text, threaded, with};
use super::news::{self, Heard, State};
use super::pack::Pack;
use super::paint::{Card, partner, standing};
use super::shape::{Model, Part, model, parts_of};
use super::thread::{Loom, loom, strung};
use crate::bots::{data, page};

pub(super) const PANEL: f64 = 300.;
const REST: f64 = -28.;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shown {
    pub bot: Bot,
    pub outside: Option<Outside>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outside {
    pub name: String,
    pub status: String,
    pub asleep: String,
    pub heard: Heard,
}

impl std::ops::Deref for Shown {
    type Target = Bot;

    fn deref(&self) -> &Bot {
        &self.bot
    }
}

#[derive(Default)]
pub struct Found {
    pub far: Vec<Shown>,
    pub sign_ins: usize,
    pub on: bool,
    pub heard: HashMap<String, Heard>,
    pub today: HashMap<String, Today>,
    pub talks: HashMap<String, Vec<Value>>,
    pub note: Option<String>,
    pub saving: Option<(String, String)>,
    pub old: bool,
    bots: Vec<Bot>,
    near: Option<String>,
    nudged: bool,
}

#[derive(Clone)]
pub struct Shared(Arc<(Mutex<Found>, Condvar)>);

impl Shared {
    pub fn get(&self) -> MutexGuard<'_, Found> {
        self.0.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn nudge(&self) {
        self.get().nudged = true;
        self.0.1.notify_all();
    }

    fn rest(&self) {
        let found = self.get();
        if !found.nudged {
            drop(self.0.1.wait_timeout(found, Duration::from_secs(2)));
        }
    }

    fn apart(&self, what: &'static str, work: impl FnOnce() -> anyhow::Result<()> + Send + 'static) {
        let shared = self.clone();
        std::thread::spawn(move || {
            if let Err(e) = work() {
                shared.get().note = Some(keep::tidy(&format!("{what}: {e}"), 140));
            }
            shared.nudge();
        });
    }
}

fn looks_file(home: &Path) -> PathBuf {
    keep::folder(home).join(".outside.json")
}

fn outside_looks(home: &Path) -> serde_json::Map<String, Value> {
    keep::read(&looks_file(home)).unwrap_or_default()
}

fn outsiders(home: &Path, found: &Value) -> Vec<Shown> {
    let (mut looks, mut new, mut all) = (outside_looks(home), false, Vec::new());
    for bot in found["bots"].as_array().into_iter().flatten() {
        let text = |from: &Value| from.as_str().unwrap_or_default().to_string();
        let (name, title) = (text(&bot["name"]), text(&bot["title"]));
        if !looks.contains_key(&name) {
            let mut others: Vec<Look> = keep::everyone(home).into_iter().map(|b| b.look).collect();
            others.extend(looks.values().filter_map(|l| l.as_object().cloned()));
            looks.insert(name.clone(), json!(suited(&title, &others, &mut Pick::of(&name))));
            new = true;
        }
        let place = match text(&bot["lives_in"]) {
            p if p == title => "its own app".into(),
            p if p.is_empty() || p == "Another bot" => "another app".into(),
            p => p,
        };
        let last = &bot["last"];
        let count = |key: &str| bot[key].as_u64().unwrap_or_default() > 0;
        let state = match () {
            () if count("needs_you") => State::Needs,
            () if count("working") => State::Works,
            () if last["state"] == "failed" => State::Failed,
            () => State::Calm,
        };
        let said = last["answer"].as_str().or(last["text"].as_str()).unwrap_or_default();
        let yours = last["answer"].is_null() && last["from"] == "You" || last["asks_you"] == true;
        let said = match last["state"] == "needs_you" {
            true => format!("Asks {}: {said}", text(&last["to"])),
            false if yours && !said.is_empty() => format!("You: {said}"),
            false => said.to_string(),
        };
        let at = last["answered_at"].as_i64().or(last["at"].as_i64()).unwrap_or_default() * 1000;
        let look = looks[&name].as_object().and_then(|l| clean(l, None).ok()).unwrap_or_default();
        all.push(Shown {
            bot: Bot {
                id: format!("out:{name}"),
                name: title,
                job: format!("Lives in {place}. What it asks your bots waits for you."),
                look,
                ..Bot::default()
            },
            outside: Some(Outside {
                name,
                status: text(&bot["status"]),
                asleep: text(&bot["asleep"]),
                heard: Heard { text: news::plain(&said), at, from: 0, state },
            }),
        });
    }
    if new && let Err(e) = keep::write(&looks_file(home), &Value::Object(looks)) {
        log::warn!("the looks of outside bots were not kept: {e}");
    }
    all
}

fn found(home: &Path, said: &Value, shared: &Shared) {
    let (far, sign_ins, old) = (outsiders(home, said), page::sign_ins(home), keep::has_old(home));
    let mut found = shared.get();
    (found.far, found.on, found.sign_ins, found.old) = (far, said["on"] == true, sign_ins, old);
}

fn listen(home: &Path, shared: &Shared) {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
    let (mut counted, mut looked) = (None::<Instant>, None::<Instant>);
    let due = |last: Option<Instant>, secs| last.is_none_or(|l| l.elapsed() > Duration::from_secs(secs));
    loop {
        let (bots, near, nudged) = {
            let mut found = shared.get();
            let nudged = std::mem::take(&mut found.nudged);
            (found.bots.clone(), found.near.clone(), nudged)
        };
        if let Ok(heard) = news::news(home, &bots) {
            shared.get().heard = heard;
        }
        if near.is_some() || nudged || due(looked, 10) {
            looked = Some(Instant::now());
            if let Ok(said) = rt.block_on(data::all(home, None)) {
                found(home, &said, shared);
            }
            if let Some(name) = near
                && let Ok(said) = rt.block_on(data::all(home, Some(&name)))
                && let Some(chat) = said["bots"][0]["chat"].as_array()
            {
                shared.get().talks.insert(name, chat.clone());
            }
        }
        if nudged || due(counted, 15) {
            counted = Some(Instant::now());
            for bot in bots.iter().filter(|b| !b.when.is_empty() && b.has_chat(home)) {
                let today = keep::daily(home, bot, None);
                let mut found = shared.get();
                match today {
                    Ok(today) => found.today.insert(bot.id.clone(), today),
                    Err(_) => found.today.remove(&bot.id),
                };
            }
            let today = shared.get().today.clone();
            if let Err(e) = keep::save_today(home, &today) {
                log::warn!("today's runs were not kept: {e}");
            }
        }
        shared.rest();
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Field {
    Name,
    Job,
    When,
    Most,
    Wish,
    Color,
    Say,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Act {
    Open(String),
    Nothing,
    TurnOn,
    Wall,
    Change,
    Chat,
    Pause,
    Start,
    Share,
    New,
    Connect,
    Settings,
    DropOld,
    Turn,
    Tab(&'static str),
    Set(&'static str, String),
    Checker(String),
    Shuffle,
    Undo,
    All,
    Type(Field),
    AskAi,
    Stop,
    Say,
    Answer(&'static str, String),
    Tap(String, String),
    Remove,
}

#[derive(Clone, Copy, PartialEq)]
pub enum View {
    Wall,
    Change,
    Talk,
}

pub struct Wall {
    pub home: PathBuf,
    pub shared: Shared,
    pub bots: Vec<Shown>,
    pub view: View,
    pub on: Option<String>,
    pub tab: &'static str,
    pub chat: Option<String>,
    pub able: bool,
    pub edit: Option<Field>,
    pub typed: String,
    pub wish: String,
    pub drafts: HashMap<String, String>,
    pub answered: HashSet<String>,
    pub undo: HashMap<String, Vec<Look>>,
    pub asking: Option<Asking>,
    pub note: String,
    pub sure: Option<String>,
    pub scroll: f64,
    pub most: f64,
    pub side: f64,
    pub side_most: f64,
    pub mouse: (f64, f64),
    hits: Vec<([f64; 4], Act)>,
    pub out: Vec<String>,
    pub wide: f64,
    full: f64,
    pub tall: f64,
    pub dark: bool,
    pub now: f64,
    step: f64,
    still: bool,
    pub turn: f64,
    speed: f64,
    until: Option<f64>,
    grip: Option<f64>,
    leans: HashMap<String, f64>,
    moves: bool,
    touched: f64,
    looked: f64,
    open: Option<String>,
    sub: Option<Vec<String>>,
    models: HashMap<String, Rc<Model>>,
    looms: HashMap<(String, bool), Rc<Loom>>,
    cards: HashMap<String, String>,
}

impl Wall {
    pub fn new(home: &Path) -> Self {
        let shared = Shared(Arc::default());
        Self {
            home: home.into(),
            shared,
            bots: Vec::new(),
            view: View::Wall,
            on: None,
            tab: "form",
            chat: None,
            able: true,
            edit: None,
            typed: String::new(),
            wish: String::new(),
            drafts: HashMap::new(),
            answered: HashSet::new(),
            undo: HashMap::new(),
            asking: None,
            note: String::new(),
            sure: None,
            scroll: 0.,
            most: 0.,
            side: 0.,
            side_most: 0.,
            mouse: (-1., -1.),
            hits: Vec::new(),
            out: Vec::new(),
            wide: 0.,
            full: 0.,
            tall: 0.,
            dark: false,
            now: 0.,
            step: 0.,
            still: false,
            turn: REST - 200.,
            speed: 0.,
            until: Some(REST),
            grip: None,
            leans: HashMap::new(),
            moves: false,
            touched: 0.,
            looked: -1.,
            open: None,
            sub: None,
            models: HashMap::new(),
            looms: HashMap::new(),
            cards: HashMap::new(),
        }
    }

    fn read(&mut self, now: bool) {
        if !now && self.now - self.looked < 0.5 {
            return;
        }
        self.looked = self.now;
        let before = self.bot().map(|b| b.look.clone());
        let own = keep::everyone(&self.home);
        let mut found = self.shared.get();
        let far = found.far.clone();
        found.near = self.far().map(|o| o.name.clone()).filter(|_| self.view == View::Talk);
        if found.bots != own {
            found.bots = own.clone();
            found.nudged = true;
        }
        if let Some(note) = found.note.take() {
            self.note = note;
        }
        drop(found);
        self.bots = own.into_iter().map(|bot| Shown { bot, outside: None }).chain(far).collect();
        if self.bot().is_none() {
            self.on = self.bots.first().map(|b| b.id.clone());
        } else if before.is_some_and(|b| self.bot().is_some_and(|now| now.look != b)) {
            self.swing();
        }
    }

    pub fn bot(&self) -> Option<&Shown> {
        self.bots.iter().find(|b| Some(&b.id) == self.on.as_ref())
    }

    pub fn far(&self) -> Option<&Outside> {
        self.bot()?.outside.as_ref()
    }

    fn wear(&mut self, bot: &Shown, look: &Look) {
        let kept = match &bot.outside {
            None => keep::save(&self.home, &bot.id, json!({"look": look})),
            Some(out) => {
                let mut looks = outside_looks(&self.home);
                looks.insert(out.name.clone(), json!(look));
                for far in self.shared.get().far.iter_mut().filter(|f| f.id == bot.id) {
                    far.bot.look = look.clone();
                }
                keep::write(&looks_file(&self.home), &Value::Object(looks))
            }
        };
        if let Err(e) = kept {
            self.note = format!("Could not save: {e}");
        }
    }

    fn change(&mut self, look: Look) {
        let Some(bot) = self.bot().cloned().filter(|b| b.look != look) else { return };
        self.undo.entry(bot.id.clone()).or_default().push(bot.look.clone());
        self.wear(&bot, &look);
        self.read(true);
    }

    fn save(&mut self, changed: Value) {
        let Some(id) = self.bot().map(|b| b.id.clone()) else { return };
        if let Err(e) = keep::save(&self.home, &id, changed) {
            self.note = format!("Could not save: {e}");
        }
        self.read(true);
    }

    fn act(&mut self, act: Act) {
        if act != Act::Remove {
            self.sure = None;
        }
        if !matches!(act, Act::Type(_)) && !matches!(self.edit, None | Some(Field::Wish | Field::Color)) {
            self.finish();
        }
        if !matches!(act, Act::Type(_) | Act::AskAi | Act::Say) {
            self.edit = None;
        }
        let whole = self.chat.is_some().then(String::new);
        match act {
            Act::Open(id) => {
                self.on = Some(id);
                self.enter();
            }
            Act::Chat => self.enter(),
            Act::Wall => {
                (self.view, self.open, self.scroll) = (View::Wall, whole, 0.);
                self.note.clear();
            }
            Act::Change => (self.view, self.open, self.scroll, self.until) = (View::Change, whole, 0., Some(REST)),
            Act::Connect => self.sub = Some(words(&["bots", "page", "connections"])),
            Act::Settings => {
                self.sub = self.far().map(|o| words(&["bots", "page", "show", &o.name]));
            }
            Act::TurnOn => self.tell(&["page", "start"]),
            Act::DropOld => {
                self.shared.get().old = false;
                self.shared.apart("Could not remove it", keep::drop_old);
            }
            Act::New => {
                let free: Vec<&str> =
                    NAMES.iter().copied().filter(|n| self.bots.iter().all(|b| b.name != *n)).collect();
                let name = *Pick::any().one(if free.is_empty() { &NAMES } else { &free });
                match keep::make(&self.home, name, "", &Look::new()) {
                    Ok(bot) => self.on = Some(bot.id),
                    Err(e) => self.note = format!("Could not save: {e}"),
                }
                self.read(true);
                (self.view, self.open, self.scroll) = (View::Change, whole, 0.);
                self.swing();
            }
            Act::Turn => (self.grip, self.until, self.speed) = (Some(self.mouse.0), None, 0.),
            Act::Tab(tab) => self.tab = tab,
            Act::Answer(what, id) => {
                self.answered.insert(id.clone());
                self.tell(&[what, &id]);
            }
            Act::Tap(id, said) => {
                self.answered.insert(id.clone());
                self.tell(&["answer", &id, "--", &said]);
            }
            _ => self.act_on(act),
        }
    }

    fn act_on(&mut self, act: Act) {
        let Some(bot) = self.bot().cloned() else { return };
        match act {
            Act::Pause => {
                let (home, own) = (self.home.clone(), bot.bot);
                self.shared.apart("Could not do that", move || keep::pause(&home, &own, !own.paused));
            }
            Act::Start => {
                (self.edit, self.typed) = (Some(Field::When), bot.wants.clone());
                self.finish();
            }
            Act::Share => {
                self.note = match Pack::of(&bot, "", &[], "").and_then(|p| p.save(None)) {
                    Ok(path) => {
                        format!("Done. It is {}. Send it to anyone, and they ask Gray to add it.", path.display())
                    }
                    Err(e) => keep::tidy(&format!("{e:#}"), 200),
                }
            }
            Act::Set(key, value) => self.change(with(&bot.look, key, &value)),
            Act::Checker(id) => {
                let now = if bot.checker == id { String::new() } else { id };
                self.save(json!({"checker": now}));
            }
            Act::Shuffle => {
                let keep = [("style", styled(&bot.look)), ("room", text(&bot.look, "room"))];
                let said = keep.into_iter().map(|(k, v)| (k.to_string(), json!(v))).collect();
                if let Ok(look) = clean(&said, Some(&surprise(&mut Pick::any()))) {
                    self.change(look);
                }
            }
            Act::Undo => {
                if let Some(look) = self.undo.get_mut(&bot.id).and_then(Vec::pop) {
                    self.wear(&bot, &look);
                    self.read(true);
                }
            }
            Act::All => {
                for other in self.bots.clone().iter().filter(|b| b.id != bot.id) {
                    let look = with(&with(&other.look, "style", styled(&bot.look)), "room", text(&bot.look, "room"));
                    if look != other.look {
                        self.undo.entry(other.id.clone()).or_default().push(other.look.clone());
                        self.wear(other, &look);
                    }
                }
                self.read(true);
            }
            Act::Type(field) if self.edit != Some(field) => {
                self.finish();
                self.edit = Some(field);
                self.typed = match field {
                    Field::Wish => self.wish.clone(),
                    Field::Say => self.drafts.get(&bot.id).cloned().unwrap_or_default(),
                    Field::Color => text(&bot.look, "color").into(),
                    Field::Name => bot.name.clone(),
                    Field::Job => bot.job.clone(),
                    Field::When => bot.when.clone(),
                    Field::Most => String::new(),
                };
            }
            Act::AskAi => self.ask(&bot),
            Act::Say => self.say(&bot),
            Act::Stop => {
                if let Some(asking) = &self.asking {
                    asking.stop();
                }
            }
            Act::Remove if self.sure.as_ref() != Some(&bot.id) => self.sure = Some(bot.id.clone()),
            Act::Remove => {
                self.sure = None;
                match keep::remove(&self.home, &bot) {
                    Ok(()) => (self.on, self.view) = (None, View::Wall),
                    Err(e) => self.note = format!("Could not remove it: {e}"),
                }
                self.read(true);
            }
            _ => {}
        }
    }

    fn enter(&mut self) {
        let Some(bot) = self.bot().cloned() else { return };
        self.scroll = 0.;
        self.note.clear();
        if bot.outside.is_some() {
            (self.view, self.open) = (View::Talk, self.chat.is_some().then(String::new));
            self.act(Act::Type(Field::Say));
            self.read(true);
            return self.shared.nudge();
        }
        if !self.able {
            self.view = View::Change;
            self.note = "Update Gray to talk to your bots here.".into();
            return;
        }
        match bot.chat(&self.home) {
            Ok(chat) => (self.view, self.open) = (View::Wall, Some(chat)),
            Err(e) => (self.view, self.note) = (View::Change, format!("Could not open its chat: {e}")),
        }
        self.read(true);
    }

    fn say(&mut self, bot: &Shown) {
        let Some(out) = &bot.outside else { return };
        let typed = if self.edit == Some(Field::Say) { std::mem::take(&mut self.typed) } else { String::new() };
        let draft = self.drafts.remove(&bot.id).unwrap_or_default();
        let text = if typed.is_empty() { draft } else { typed };
        (self.edit, self.scroll) = (Some(Field::Say), 0.);
        if !text.trim().is_empty() {
            match self.question(&out.name) {
                Some(id) => {
                    self.answered.insert(id.clone());
                    self.tell(&["answer", &id, "--", text.trim()]);
                }
                None => self.tell(&["send", &out.name, "--", text.trim()]),
            }
        }
    }

    pub fn question(&self, name: &str) -> Option<String> {
        let found = self.shared.get();
        let open = |m: &&Value| m["asks_you"] == true && m["state"] == "needs_you";
        let id = found.talks.get(name)?.iter().rev().find(open)?["id"].as_str()?.to_string();
        (!self.answered.contains(&id)).then_some(id)
    }

    fn tell(&mut self, said: &[&str]) {
        self.note.clear();
        let (said, shared, home) = (words(said), self.shared.clone(), self.home.clone());
        self.shared.apart("That did not work", move || {
            let mut command = keep::quiet(std::env::current_exe()?);
            command.arg("bots").args(said).env("GRAY_HOME", home).stdin(std::process::Stdio::null());
            command.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped());
            #[cfg(unix)]
            std::os::unix::process::CommandExt::process_group(&mut command, 0);
            let child = command.spawn()?;
            std::thread::sleep(Duration::from_millis(400));
            shared.nudge();
            let ended = child.wait_with_output()?;
            let why = String::from_utf8_lossy(&ended.stderr).into_owned();
            let why = why.lines().next().unwrap_or("no reason given").trim_start_matches("Error: ").to_string();
            anyhow::ensure!(ended.status.success(), "{why}");
            Ok(())
        });
    }

    fn finish(&mut self) {
        let (Some(field), Some(bot)) = (self.edit.take(), self.bot().cloned()) else { return };
        let (home, own, typed) = (self.home.clone(), bot.bot.clone(), std::mem::take(&mut self.typed));
        let said = keep::tidy(&typed, 400);
        match field {
            Field::Wish => self.wish = typed,
            Field::Say => drop(self.drafts.insert(bot.id.clone(), typed)),
            Field::Name if !said.is_empty() && said != bot.name => {
                let name = keep::tidy(&said, 40);
                if let Err(e) = keep::rename(&home, &own, &name) {
                    self.note = format!("Could not rename its chat: {e}");
                }
                self.read(true);
            }
            Field::Job => self.save(json!({"job": said, "about": ""})),
            Field::When if said != bot.when && self.shared.get().saving.is_none() => {
                let shared = self.shared.clone();
                shared.get().saving = Some((bot.id.clone(), said.clone()));
                std::thread::spawn(move || {
                    let note = match keep::run_at(&home, &own, &said) {
                        Ok(note) if !note.is_empty() => note,
                        Ok(_) if said.is_empty() => "Done. It works only when you ask.".into(),
                        Ok(_) => "Done. It works by itself from now on.".into(),
                        Err(e) => keep::tidy(&format!("Could not set when it works: {e}"), 140),
                    };
                    let mut found = shared.get();
                    (found.note, found.saving) = (Some(note), None);
                    drop(found);
                    shared.nudge();
                });
            }
            Field::Most => {
                if let Some(most) = said.parse().ok().filter(|m| *m > 0) {
                    let shared = self.shared.clone();
                    self.shared.apart("Could not change the limit", move || {
                        let today = keep::daily(&home, &own, Some(most))?;
                        shared.get().today.insert(own.id, today);
                        Ok(())
                    });
                }
            }
            Field::Color => match look::color(&said) {
                Some(color) => self.change(with(&bot.look, "color", &color)),
                None => self.note = "A color looks like #ff8b3d.".into(),
            },
            _ => {}
        }
    }

    fn ask(&mut self, bot: &Shown) {
        let wish = if self.edit == Some(Field::Wish) { self.typed.clone() } else { self.wish.clone() };
        let wish = keep::tidy(&wish, 600);
        if wish.is_empty() || self.asking.is_some() {
            return;
        }
        (self.edit, self.wish) = (None, String::new());
        self.note.clear();
        self.asking = Some(Asking::start(&bot.id, &bot.name, &bot.job, &bot.look, &wish));
    }

    fn key(&mut self, event: &Value) {
        let pasted = event["paste"].as_str().map(|p| p.split_whitespace().collect::<Vec<_>>().join(" "));
        let said = match (&pasted, event["down"] == true) {
            (Some(pasted), _) => pasted.as_str(),
            (None, true) => event["text"].as_str().unwrap_or_default(),
            (None, false) => return,
        };
        let plain = !said.is_empty() && !said.chars().any(char::is_control);
        if self.edit.is_none() && self.view == View::Talk && plain && self.far().is_some() {
            self.act(Act::Type(Field::Say));
        }
        let Some(field) = self.edit else { return };
        match event["key"].as_str() {
            Some("enter") => match field {
                Field::Say => self.act(Act::Say),
                Field::Wish => self.act(Act::AskAi),
                _ => self.finish(),
            },
            Some("backspace") => drop(self.typed.pop()),
            _ if plain && (field != Field::Most || said.chars().all(|c| c.is_ascii_digit())) => {
                let most = match field {
                    Field::Name => 40,
                    Field::Job => 400,
                    Field::When => 80,
                    Field::Most => 3,
                    Field::Wish => 600,
                    Field::Color => 9,
                    Field::Say => 4000,
                };
                self.typed = self.typed.chars().chain(said.chars()).take(most).collect();
            }
            _ => {}
        }
    }

    fn heard(&mut self, events: &[Value]) {
        for event in events {
            let kind = event["mouse"].as_str().unwrap_or_default();
            if matches!(kind, "move" | "down" | "up") {
                self.mouse = (event["x"].as_f64().unwrap_or(-1.), event["y"].as_f64().unwrap_or(-1.));
            }
            match kind {
                "move" => {
                    if let Some(grip) = self.grip {
                        let far = self.mouse.0 - grip;
                        self.grip = (event["held"] == true || event["held"].is_string()).then_some(self.mouse.0);
                        if self.grip.is_some() {
                            (self.turn, self.speed) = (self.turn + far * 0.6, far * 6.);
                        }
                    }
                }
                "up" => self.grip = None,
                "wheel" => {
                    let by = event["dy"].as_f64().unwrap_or_default();
                    let listed = self.chat.is_some() || self.view == View::Wall;
                    if listed || self.view == View::Talk && self.mouse.0 < self.panel() {
                        self.side = (self.side - by).clamp(0., self.side_most);
                        continue;
                    }
                    let by = if self.view == View::Talk && self.chat.is_none() { -by } else { by };
                    self.scroll = (self.scroll - by).clamp(0., self.most.max(0.));
                }
                "down" if event["button"] == "left" => match self.under() {
                    Some(act) => self.act(act),
                    None => self.finish(),
                },
                _ if !event["key"].is_null() || !event["paste"].is_null() => self.key(event),
                _ => {}
            }
        }
    }

    pub fn panel(&self) -> f64 {
        if self.wide < 680. { 160. } else { PANEL }
    }

    fn under(&self) -> Option<Act> {
        self.hits.iter().rev().find(|(at, _)| self.over(*at)).map(|(_, act)| act.clone())
    }

    fn over(&self, [x, y, w, h]: [f64; 4]) -> bool {
        let (mx, my) = self.mouse;
        x <= mx && mx <= x + w && y <= my && my <= y + h
    }

    pub fn hit(&mut self, x: f64, y: f64, w: f64, h: f64, act: Act) -> bool {
        self.hits.push(([x, y, w, h], act));
        self.over([x, y, w, h])
    }

    fn swing(&mut self) {
        (self.turn, self.speed, self.until) = (REST - 110., 0., Some(REST));
    }

    fn turned(&mut self, busy: bool) {
        let step = self.step;
        if self.grip.is_some() {
            self.speed *= (-step * 12.).exp();
        } else if busy && !self.still {
            (self.turn, self.until) = (self.turn + step * 50., None);
        } else if let Some(until) = self.until {
            self.turn += (until - self.turn) * (1. - (-step * 3.2).exp());
            if self.still || (until - self.turn).abs() < 0.5 {
                (self.turn, self.until) = (until, None);
            }
        } else if self.speed.abs() > 4. && !self.still {
            self.turn += self.speed * step;
            self.speed *= (-step * 2.5).exp();
        } else {
            self.speed = 0.;
            return;
        }
        self.moves = self.grip.is_none();
    }

    pub fn lean(&mut self, id: &str, x: f64, size: f64, over: bool) -> f64 {
        let aim = if over && !self.still { REST + (self.mouse.0 - x - size / 2.) / size * 90. } else { REST };
        let now = self.leans.get(id).copied().unwrap_or(REST);
        let mut now = now + (aim - now) * (1. - (-self.step * 9.).exp());
        if (aim - now).abs() < 0.6 {
            now = aim
        } else {
            self.moves = true
        }
        self.leans.insert(id.into(), now);
        now.round()
    }

    fn drawn(&mut self, look: &Look, card: &Card) -> String {
        let said = json!(look).to_string();
        if threaded(look) {
            let fine = card.fine;
            let loom = self.looms.entry((said, fine)).or_insert_with(|| Rc::new(loom(look, fine)));
            return strung(look, loom, card);
        }
        let shape = self.models.entry(said).or_insert_with(|| {
            let parts: Vec<Part> = parts_of(look);
            Rc::new(model(&parts))
        });
        standing(look, &shape.clone(), card)
    }

    pub fn card(&mut self, look: &Look, x: f64, y: f64, w: f64, h: f64, turn: Option<f64>) {
        let card = Card { x, y, w, h, turn: turn.unwrap_or(REST), dark: self.dark, fine: false };
        let key = format!("{x:.1} {y:.1} {w:.1} {h:.1} {:.1} {} {}", card.turn, self.dark, json!(look));
        if self.cards.len() > 400 {
            self.cards.clear();
        }
        if !self.cards.contains_key(&key) {
            let drawn = self.drawn(look, &card);
            self.cards.insert(key.clone(), drawn);
        }
        self.out.push(self.cards[&key].clone());
    }

    pub fn stage(&mut self, look: &Look, x: f64, y: f64, w: f64, h: f64) {
        self.hit(x, y, w, h, Act::Turn);
        let card = Card { x, y, w: w.round(), h: h.round(), turn: self.turn, dark: self.dark, fine: true };
        let key = format!("large {x:.1} {y:.1} {w:.1} {h:.1} {:.1} {} {}", self.turn, self.dark, json!(look));
        if !self.cards.contains_key(&key) {
            self.cards.retain(|k, _| !k.starts_with("large"));
            let drawn = self.drawn(look, &card);
            self.cards.insert(key.clone(), drawn);
        }
        self.out.push(self.cards[&key].clone());
    }

    pub fn frame(&mut self, ask: &Value) -> String {
        let num = |key: &str| ask[key].as_f64().unwrap_or_default();
        self.step = (num("time") - self.now).clamp(0., 0.1);
        (self.now, self.still, self.moves) = (num("time"), ask["still"] == true, false);
        (self.wide, self.tall, self.dark) = (num("width"), num("height"), ask["dark"] == true);
        self.able = ask.get("chat").is_some();
        let events = ask["events"].as_array().cloned().unwrap_or_default();
        self.heard(&events);
        self.read(false);
        if let Some(said) = self.asking.as_ref().and_then(Asking::answer)
            && let Some(asked) = self.asking.take()
        {
            match said {
                Ok(look) if self.bots.iter().any(|b| b.id == asked.bot) => {
                    self.on = Some(asked.bot);
                    self.change(look);
                    self.note = "Done. Undo brings the old look back.".into();
                }
                Err(why) if !asked.stopped.load(std::sync::atomic::Ordering::Relaxed) => self.note = why,
                _ => {}
            }
        }
        self.out.clear();
        self.hits.clear();
        self.chat = ask["chat"].as_str().map(str::to_string);
        let mut to = String::new();
        if let Some(open) = self.open.take() {
            let beside = if self.chat.is_some() { self.wide } else { self.panel() };
            to = format!(r#""open":{},"beside":{beside},"#, json!(open));
            (self.wide, self.chat) = match open.is_empty() {
                true => (if self.full > 0. { self.full } else { self.wide }, None),
                false => (beside, Some(open)),
            };
        } else if self.chat.is_none() {
            self.full = self.wide;
        }
        let here = self.bots.iter().find(|b| self.chat.as_ref().is_some_and(|c| *c == b.session)).cloned();
        if let Some(here) = here.as_ref().filter(|_| self.view == View::Wall) {
            self.on = Some(here.id.clone());
        }
        let busy = self.asking.as_ref().is_some_and(|a| Some(&a.bot) == self.on.as_ref());
        self.turned(busy);
        match (here, self.view, self.bot().cloned()) {
            (Some(here), ..) => self.pane(&here, self.wide),
            (None, View::Change, Some(bot)) => self.edited(&bot),
            (None, View::Talk, Some(bot)) if bot.outside.is_some() => self.talk(&bot),
            _ => self.wall(),
        }
        let waits = self.asking.is_some() || self.shared.get().saving.is_some();
        if !events.is_empty() || self.moves || waits {
            self.touched = self.now;
        }
        let fps = match () {
            () if self.moves => 30.,
            () if waits => 4.,
            () if self.now - self.touched < 20. || self.view == View::Talk => 1.,
            () => 0.25,
        };
        if let Some(sub) = self.sub.take() {
            to += &format!(r#""page":{},"#, json!(sub));
        }
        format!(r#"{{{to}"fps":{fps},"draw":[{}]}}"#, self.out.join(","))
    }
}

pub(super) fn words(said: &[&str]) -> Vec<String> {
    said.iter().map(|s| s.to_string()).collect()
}

pub fn live(home: &Path) -> anyhow::Result<()> {
    let mut wall = Wall::new(home);
    keep::take_over(home);
    let (at, shared) = (home.to_path_buf(), wall.shared.clone());
    shared.get().heard = news::known(home);
    shared.get().today = keep::known_today(home);
    if let Ok(said) = data::known(home) {
        found(home, &said, &shared);
    }
    std::thread::spawn(move || listen(&at, &shared));
    let mut out = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        writeln!(out, "{}", wall.frame(&serde_json::from_str(&line?)?))?;
        out.flush()?;
    }
    if let Some(asking) = &wall.asking {
        asking.stop();
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

pub fn glance(home: &Path, page: &mut Value, waiting: &[String]) {
    page["live"] = json!({"argv": ["bots", "live"], "fill": true});
    let bots = keep::everyone(home);
    let heard = news::news(home, &bots).unwrap_or_default();
    let needs = bots.iter().filter(|b| heard.get(&b.id).is_some_and(|h| h.state == State::Needs));
    let mut names: Vec<&str> = needs.map(|b| b.name.as_str()).collect();
    names.extend(waiting.iter().map(String::as_str));
    if !names.is_empty() {
        let needs = if names.len() == 1 { "needs" } else { "need" };
        page["badge"] = json!(names.len());
        page["badge_text"] = json!(format!("{} {needs} you", names.len()));
        page["notice"] = json!(format!("{} {needs} you", names[..names.len().min(2)].join(" and ")));
    }
}

pub(super) fn bright(look: &Look) -> String {
    Some(text(look, "accent")).filter(|a| !a.is_empty()).map_or_else(|| partner(text(look, "color")), str::to_string)
}

pub(super) const TINTS: usize = COLORS.len();
