use chrono::{DateTime, Datelike, Local, TimeZone};
use serde_json::{Value, json};

use super::look::{COLORS, choices, color, styled, text, threaded, with};
use super::news::{Heard, State};
use super::pack::missing;
use super::wall::{Act, Field, PANEL, Shown, TINTS, Wall, bright};

const LETTER: f64 = 0.53;

fn short(text: &str, wide: f64, size: f64) -> String {
    let most = ((wide / (size * LETTER)) as usize).max(1);
    if text.chars().count() <= most {
        return text.into();
    }
    let cut: String = text.chars().take(most - 1).collect();
    format!("{}…", cut.trim_end())
}

fn wrap(text: &str, wide: f64, size: f64, most: usize) -> Vec<String> {
    let (mut lines, mut line) = (Vec::new(), String::new());
    for word in text.split_whitespace() {
        if !line.is_empty() && (line.chars().count() + word.chars().count() + 1) as f64 > wide / (size * LETTER) {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    lines.push(line);
    if lines.len() > most {
        let rest = lines.split_off(most - 1).join(" ");
        lines.push(rest);
    }
    lines.iter().map(|l| short(l, wide, size)).collect()
}

fn paper(text: &str, wide: f64, size: f64) -> Vec<String> {
    let most = ((wide / (size * LETTER)) as usize).max(8);
    let mut lines = Vec::new();
    for said in text.trim().lines() {
        let said = said.trim_end().trim_start_matches('#').replace("**", "").replace("```", "");
        let inner = said.trim_start();
        let pad = &said[..said.len() - inner.len()];
        let said = match inner.strip_prefix("- ").or(inner.strip_prefix("* ")) {
            Some(rest) => format!("{pad}• {rest}"),
            None => said,
        };
        let mut line = String::new();
        for word in said.split(' ') {
            let mut word: Vec<char> = word.chars().collect();
            while word.len() > most {
                if !line.is_empty() {
                    lines.push(std::mem::take(&mut line));
                }
                lines.push(word.drain(..most).collect());
            }
            if !line.is_empty() && line.chars().count() + word.len() + 1 > most {
                lines.push(std::mem::take(&mut line));
            } else if !line.is_empty() {
                line.push(' ');
            }
            line.extend(word);
        }
        lines.push(line);
        if lines.len() > 400 {
            break;
        }
    }
    lines
}

fn local(millis: i64) -> DateTime<Local> {
    Local.timestamp_millis_opt(millis).single().unwrap_or_default()
}

fn ago(at: i64) -> String {
    if at == 0 {
        return String::new();
    }
    let (then, now) = (local(at), Local::now());
    match (now.date_naive() - then.date_naive()).num_days() {
        ..=0 => then.format("%H:%M").to_string(),
        1 => "Yesterday".into(),
        _ => format!("{} {}", then.day(), then.format("%b")),
    }
}

impl Wall {
    fn put(&mut self, shape: Value) {
        self.out.push(shape.to_string());
    }

    fn write(&mut self, x: f64, y: f64, size: f64, text: &str, tint: &str, side: &str) {
        self.put(json!(["text", tenth(x), tenth(y), size, tint, text, side]));
    }

    fn label(&mut self, x: f64, y: f64, size: f64, text: &str, tint: &str) {
        self.write(x, y, size, text, tint, "left");
    }

    fn fill(&mut self, x: f64, y: f64, w: f64, h: f64, tint: &str) {
        self.put(json!(["rect", tenth(x), tenth(y), tenth(w), tenth(h), tint, 0]));
    }

    fn line(&mut self, tint: &str, dots: &[f64]) {
        self.put(json!(["line", tint, 1.5, dots]));
    }

    fn strong(&mut self, x: f64, y: f64, w: f64, text: &str, act: Act) {
        let over = self.hit(x, y, w, 34., act);
        self.fill(x, y, w, 34., if over { "accent" } else { "accent:0.88" });
        self.write(x + w / 2., y + 9., 13., text, "page", "center");
    }

    fn button(&mut self, x: f64, y: f64, w: f64, text: &str, act: Act, tint: &str) {
        let over = self.hit(x, y, w, 34., act);
        self.fill(x, y, w, 34., if over { "text:0.12" } else { "text:0.06" });
        self.write(x + w / 2., y + 9., 13., text, tint, "center");
    }

    fn off(&mut self, x: f64, y: f64, w: f64, text: &str) {
        self.fill(x, y, w, 34., "text:0.06");
        self.write(x + w / 2., y + 9., 13., text, "mute:0.5", "center");
    }

    fn latest(&self, bot: &Shown) -> Heard {
        match &bot.outside {
            Some(out) => out.heard.clone(),
            None => self.shared.get().heard.get(&bot.id).cloned().unwrap_or_default(),
        }
    }

    fn stands(&self, bot: &Shown) -> (String, &'static str, u8) {
        let heard = self.latest(bot);
        match heard.state {
            State::Needs => return ("Needs you".into(), "page", 3),
            State::Works => return ("Working".into(), "text", 2),
            State::Stuck => return ("Stopped midway".into(), "warn", 1),
            State::Failed => return ("No answer".into(), "warn", 1),
            State::Calm => {}
        }
        match bot.outside.as_ref().map(|o| o.status.as_str()) {
            Some("offline") => return ("Offline".into(), "mute", 0),
            Some("not_connected") => return ("Not connected".into(), "mute", 0),
            _ => {}
        }
        if bot.paused {
            return ("Paused".into(), "mute", 0);
        }
        if !bot.when.is_empty() && self.shared.get().today.get(&bot.id).is_some_and(|t| t.stopped) {
            return ("Done for today".into(), "mute", 0);
        }
        (ago(heard.at), "mute", 0)
    }

    pub(super) fn wall(&mut self) {
        let (pad, gap) = (16., 16.);
        let inner = self.wide - pad * 2.;
        let across = (((inner + gap) / (216. + gap)) as usize).clamp(1, 5);
        let w = (inner - gap * (across - 1) as f64) / across as f64;
        let high = (w * 0.96).round();
        let mut top = pad - self.scroll;
        let old = self.shared.get().old;
        if old {
            self.fill(pad, top, inner, 50., "text:0.06");
            let said = "My bots is part of this page now, and your bots came along. The old plugin can go.";
            self.label(pad + 14., top + 17., 13., &short(said, inner - 170., 13.), "text");
            self.button(pad + inner - 138., top + 8., 130., "Remove the old", Act::DropOld, "text");
            top += 66.;
        }
        if !self.note.is_empty() {
            let note = short(&self.note, inner, 13.);
            self.label(pad, top, 13., &note, "warn");
            top += 30.;
        }
        let mut those = self.bots.clone();
        those.sort_by_key(|b| (std::cmp::Reverse(self.stands(b).2), std::cmp::Reverse(self.latest(b).at)));
        let (sign_ins, closed) = {
            let found = self.shared.get();
            (found.sign_ins, !found.on && !found.far.is_empty())
        };
        let connect = match () {
            () if sign_ins > 0 => "One wants to connect. See if its number matches.",
            () if closed => "Connections are off, so none can reach Gray. Turn them on here.",
            () => "One from another app, like Hermes, OpenClaw or Dots.",
        };
        let connect = Tile::Add("Connect a bot", connect, Act::Connect, sign_ins > 0);
        let add = Tile::Add("New bot", "Give it a name and a job.", Act::New, false);
        let bots = those.iter().map(Tile::Bot);
        let tiles: Vec<Tile> = match sign_ins > 0 {
            true => std::iter::once(connect).chain(bots).chain([add]).collect(),
            false => bots.chain([add, connect]).collect(),
        };
        let rows = tiles.len().div_ceil(across);
        for (i, tile) in tiles.into_iter().enumerate() {
            let (x, y) = (pad + (i % across) as f64 * (w + gap), top + (i / across) as f64 * (high + 108.));
            let low = y + high + 12.;
            match tile {
                Tile::Add(title, about, act, needs) => {
                    let over = self.hit(x, y, w, high + 88., act);
                    self.fill(x, y, w, high, if over { "text:0.1" } else { "text:0.06" });
                    let (mx, my) = (x + w / 2., y + high / 2.);
                    self.fill(mx - 15., my - 1.5, 30., 3., "text");
                    self.fill(mx - 1.5, my - 15., 3., 30., "text");
                    self.label(x, low, 16., title, "text");
                    if needs {
                        self.flag(x + w, low);
                    }
                    for (k, line) in wrap(about, w, 13., 3).iter().enumerate() {
                        let tint = if needs { "text" } else { "mute" };
                        self.label(x, low + 24. + k as f64 * 18., 13., line, tint);
                    }
                }
                Tile::Bot(bot) => {
                    let over = self.hit(x, y, w, high + 88., Act::Open(bot.id.clone()));
                    let turn = self.lean(&bot.id, x, w, over);
                    if y < self.tall && y + high > 0. {
                        self.card(&bot.look, x, y, w, high, Some(turn));
                        if bot.outside.is_some() {
                            self.fill(x + 8., y + 8., 58., 20., "page");
                            self.write(x + 37., y + 11., 11., "Outside", "text", "center");
                        }
                    }
                    let (word, tint, needs) = self.stands(bot);
                    let wide = word.chars().count() as f64 * 6.6;
                    match needs {
                        3 => self.flag(x + w, low),
                        _ => self.write(x + w, low + 3., 12., &word, tint, "right"),
                    }
                    self.label(x, low, 16., &short(&bot.name, w - wide - 22., 16.), "text");
                    let heard = self.latest(bot).text;
                    let said = [&heard, &bot.about, &bot.job].into_iter().find(|s| !s.is_empty());
                    let said = said.map_or("It has no job yet.", String::as_str);
                    for (k, line) in wrap(said, w, 13., 3).iter().enumerate() {
                        let tint = if needs == 3 { "text" } else { "mute" };
                        self.label(x, low + 24. + k as f64 * 18., 13., line, tint);
                    }
                }
            }
        }
        self.most = (top + self.scroll + rows as f64 * (high + 108.) - self.tall).max(0.);
        self.scroll = self.scroll.min(self.most);
    }

    fn flag(&mut self, right: f64, y: f64) {
        let wide = 59.4;
        self.fill(right - wide - 16., y - 1., wide + 16., 22., "accent");
        self.write(right - wide / 2. - 8., y + 2., 12., "Needs you", "page", "center");
    }

    fn back(&mut self, x: f64, y: f64) {
        if self.hit(x - 8., y - 6., 92., 28., Act::Wall) {
            self.fill(x - 8., y - 6., 92., 28., "text:0.06");
        }
        self.line("text", &[x + 5., y + 4., x + 1., y + 8., x + 5., y + 12.]);
        self.label(x + 14., y, 13., "All bots", "text");
    }

    pub(super) fn one(&mut self, bot: &Shown, w: f64) {
        let pad = 16.;
        let inner = w - pad * 2.;
        self.fill(w - 1., 0., 1., self.tall, "line");
        self.back(pad, 16.);
        let high = inner.min(self.tall * 0.4);
        self.stage(&bot.look, pad, 48., inner, high);
        let mut y = 48. + high + 16.;
        self.label(pad, y, 22., &short(&bot.name, inner, 22.), "text");
        y += 36.;
        let job = if bot.job.is_empty() { "It has no job yet." } else { &bot.job };
        for line in wrap(job, inner, 13., 4) {
            self.label(pad, y, 13., &line, "mute");
            y += 19.;
        }
        y += 10.;
        let today = self.shared.get().today.get(&bot.id).copied().unwrap_or_default();
        let mut facts = Vec::new();
        match &bot.outside {
            Some(out) if out.status == "not_connected" => facts.push(("Now", "not connected".to_string())),
            Some(out) => facts.push(("Now", out.status.clone())),
            None if bot.paused => facts.push(("Works", "paused".into())),
            None if bot.when.is_empty() => {
                facts.push(("Works", "when you ask".into()));
                if !bot.wants.is_empty() {
                    facts.push(("Off", bot.wants.clone()));
                }
            }
            None => {
                facts.push(("Works", bot.when.clone()));
                if today.most > 0 {
                    let word = if today.stopped { "stopped, after" } else { "ran" };
                    facts.push(("Today", format!("{word} {} of {} times", today.runs, today.most)));
                }
            }
        }
        let missing = missing(&self.home, &bot.needs);
        if !missing.is_empty() {
            facts.push(("Needs", missing.join(", ")));
        }
        for (title, said) in facts {
            self.label(pad, y, 13., title, "mute");
            self.label(pad + 54., y, 13., &short(&said, inner - 54., 13.), "text");
            y += 22.;
        }
        y += 10.;
        self.button(pad, y, 84., "Change", Act::Change, "text");
        if bot.outside.is_some() {
            self.button(pad + 92., y, 92., "Settings", Act::Settings, "text");
        } else if bot.wake.is_some() {
            self.button(pad + 92., y, 84., if bot.paused { "Resume" } else { "Pause" }, Act::Pause, "text");
        } else if !bot.wants.is_empty() {
            self.button(pad + 92., y, 84., "Turn on", Act::Start, "text");
        }
        if !self.note.is_empty() {
            for (k, line) in wrap(&self.note.clone(), inner, 12., 3).iter().enumerate() {
                self.label(pad, y + 44. + k as f64 * 17., 12., line, "warn");
            }
        }
        let size = (inner - 32.) / 5.;
        let top = self.tall - 16. - size;
        if top > y + 44. {
            let others: Vec<Shown> = self.bots.iter().filter(|b| b.id != bot.id).take(5).cloned().collect();
            for (i, other) in others.iter().enumerate() {
                let x = pad + i as f64 * (size + 8.);
                let over = self.hit(x, top, size, size, Act::Open(other.id.clone()));
                self.card(&other.look, x, top, size, size, None);
                if over || self.stands(other).2 == 3 {
                    self.fill(x, top - 5., size, 3., if over { "text" } else { "accent" });
                }
            }
        }
        if bot.outside.is_none() {
            self.scroll = 0.;
        }
    }

    pub(super) fn talk(&mut self, bot: &Shown) {
        let Some(out) = &bot.outside else { return };
        self.one(bot, PANEL);
        let size = 13.4;
        let room = self.wide - PANEL;
        let wide = (room - 48.).min(560.);
        let left = PANEL + (room - wide) / 2.;
        let field = self.edit == Some(Field::Say);
        let typed = if field { self.typed.clone() } else { self.drafts.get(&bot.id).cloned().unwrap_or_default() };
        let mut lines = Vec::new();
        if !typed.is_empty() {
            lines = paper(&format!("{typed}{}", if field { "▏" } else { "" }), wide - 32., size);
            lines.drain(..lines.len().saturating_sub(6));
        }
        let high = lines.len().max(1) as f64 * 21. + 65.;
        let foot = self.tall - 16. - high;
        let chat = self.shared.get().talks.get(&out.name).cloned();
        let at = |said: &Value| local(said["at"].as_i64().unwrap_or_default() * 1000);
        let mut y = foot - 20. + self.scroll;
        let all = chat.as_deref().unwrap_or_default();
        for (i, said) in all.iter().enumerate().rev() {
            y = self.said(said, bot, [left, y, wide, foot], size);
            let day = at(said).date_naive();
            if i == 0 || at(&all[i - 1]).date_naive() != day {
                y -= 24.;
                if 0. < y && y < foot - 20. {
                    let today = day == Local::now().date_naive();
                    let day = if today { "Today".into() } else { day.format("%-d %B").to_string() };
                    self.write(PANEL + room / 2., y, 11., &day, "mute", "center");
                }
            }
            y -= 18.;
        }
        self.most = (self.scroll - y + 16.).max(0.);
        self.scroll = self.scroll.min(self.most);
        let fresh = out.status == "not_connected";
        if all.is_empty() && (chat.is_some() || fresh) {
            let hint = match fresh {
                true => format!("{} is not connected yet.", bot.name),
                false => format!("Say something to {}, or wait until it asks one of your bots.", bot.name),
            };
            self.write(PANEL + room / 2., foot / 2., 14., &short(&hint, room - 32., 14.), "mute", "center");
            if fresh {
                self.strong(PANEL + room / 2. - 60., foot / 2. + 34., 120., "Set it up", Act::Settings);
            }
        }
        self.fill(PANEL, foot - 1., room, self.tall - foot + 1., "page");
        self.hit(left, foot, wide, high, Act::Type(Field::Say));
        self.fill(left, foot, wide, high, "text:0.06");
        for (k, line) in lines.iter().enumerate() {
            self.label(left + 16., foot + 16. + k as f64 * 21., size, line, "text");
        }
        if typed.is_empty() {
            let hint = match self.question(&out.name) {
                Some(_) => format!("Answer {}", bot.name),
                None => format!("Message {}", bot.name),
            };
            let hint = short(&hint, wide - 32., size);
            self.label(left + 16., foot + 16., size, &hint, "mute");
            if field {
                self.fill(left + 15., foot + 15., 2., 18., "accent");
            }
        }
        let (x, y, some) = (left + wide - 34., foot + high - 34., !typed.trim().is_empty());
        let over = self.hit(x, y, 26., 26., Act::Say);
        self.fill(
            x,
            y,
            26.,
            26.,
            if some {
                "text"
            } else if over {
                "text:0.14"
            } else {
                "text:0.1"
            },
        );
        let ink = if some { "page" } else { "mute" };
        self.line(ink, &[x + 13., y + 19., x + 13., y + 7.]);
        self.line(ink, &[x + 8., y + 12., x + 13., y + 7., x + 18., y + 12.]);
    }

    fn aside(&mut self, text: &str, tint: &str, right: bool, [x, y, w, foot]: [f64; 4]) -> f64 {
        let y = y - 22.;
        if -22. < y && y < foot {
            let side = if right { "right" } else { "left" };
            self.write(if right { x + w } else { x }, y, 12., &short(text, w, 12.), tint, side);
        }
        y
    }

    fn words(&mut self, text: &str, own: bool, clock: &str, [x, y, w, foot]: [f64; 4], size: f64) -> f64 {
        let step = 21.;
        let wide = if own { w * 0.8 - 28. } else { w - 60. };
        let lines = paper(text, wide, size);
        let tall = lines.len() as f64 * step;
        let (mut left, mut top) = (x, y - tall);
        if own {
            let most = lines.iter().map(|l| l.chars().count()).max().unwrap_or_default() as f64;
            let span = (most * size * 0.535).min(wide) + 28.;
            (left, top) = (x + w - span + 14., y - tall - 9.);
            if top - 9. < foot && y > 0. {
                self.fill(left - 14., top - 9., span, tall + 18., "text:0.06");
            }
        }
        for (k, line) in lines.iter().enumerate() {
            let at = top + k as f64 * step;
            if -step < at && at < foot {
                self.label(left, at, size, line, "text");
            }
        }
        if !clock.is_empty() && -step < top && top < foot {
            self.write(x + w, top + 2., 11., clock, "mute", "right");
        }
        if own { top - 9. } else { top }
    }

    fn said(&mut self, said: &Value, bot: &Shown, [x, mut y, w, foot]: [f64; 4], size: f64) -> f64 {
        let text = |key: &str| said[key].as_str().unwrap_or_default();
        let (from, state, id) = (text("from"), text("state"), text("id").to_string());
        let other = if text("to").is_empty() { "Gray" } else { text("to") };
        let mine = from != bot.name;
        let clock = |key: &str| {
            let at = said[key].as_i64().or(said["at"].as_i64()).unwrap_or_default();
            local(at * 1000).format("%H:%M").to_string()
        };
        let asks = state == "needs_you" && !self.answered.contains(&id);
        if asks && said["asks_you"] == true {
            let choices: Vec<&str> =
                said["choices"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            for (k, choice) in choices.iter().enumerate().rev() {
                y -= 34.;
                let wide = (choice.chars().count() as f64 * 7.6 + 28.).clamp(84., w);
                if -34. < y && y < foot {
                    let (shown, act) = (short(choice, wide - 20., 13.), Act::Tap(id.clone(), choice.to_string()));
                    match k {
                        0 => self.strong(x, y, wide, &shown, act),
                        _ => self.button(x, y, wide, &shown, act, "text"),
                    }
                }
                y -= 6.;
            }
            y -= 6.;
        } else if asks {
            y -= 34.;
            if -34. < y && y < foot {
                self.strong(x, y, 96., "Approve", Act::Answer("approve", id.clone()));
                self.button(x + 104., y, 84., "Deny", Act::Answer("deny", id), "text");
            }
            y -= 12.;
        } else {
            let under = match state {
                "working" | "needs_you" => {
                    Some((format!("{} is working on it", if mine { &bot.name } else { other }), "mute"))
                }
                "stopped" => Some((format!("{} waits for your answer", bot.name), "mute")),
                "waiting" => Some((format!("{} reads it the next time it looks at Gray", bot.name), "mute")),
                "denied" => Some(("You said no to this.".into(), "mute")),
                "failed" if !text("error").is_empty() => Some((text("error").into(), "warn")),
                "failed" if mine => Some(("It did not answer.".into(), "warn")),
                "failed" => Some(("It did not work.".into(), "warn")),
                _ => None,
            };
            if let Some((under, tint)) = under {
                y = self.aside(&under, tint, false, [x, y, w, foot]) - 6.;
            }
        }
        if !text("answer").is_empty() {
            let clock = if mine { clock("answered_at") } else { String::new() };
            y = self.words(text("answer"), !mine, &clock, [x, y, w, foot], size);
            if !mine {
                let who = if said["asks_you"] == true { "You" } else { other };
                y = self.aside(&format!("{who} answered"), "mute", true, [x, y, w, foot]);
            }
            y -= 14.;
        }
        y = self.words(text("text"), mine, &if mine { String::new() } else { clock("at") }, [x, y, w, foot], size);
        if said["says"] == true {
            return y;
        }
        if !mine {
            let tint = if asks { "accent" } else { "mute" };
            y = self.aside(&format!("{} asks {other}", bot.name), tint, false, [x, y, w, foot]);
        } else if !matches!(from, "You" | "") {
            y = self.aside(&format!("{from} asks {}", bot.name), "mute", true, [x, y, w, foot]);
        }
        y
    }

    pub(super) fn edited(&mut self, bot: &Shown) {
        let pad = 16.;
        self.back(pad, 16. - self.scroll);
        let (inner, y) = (self.wide - pad * 2., 48. - self.scroll);
        let side = inner >= 660.;
        let stage = if side { (inner * 0.4).min(400.) } else { inner };
        let low = self.facts(bot, pad, y, stage, if side { stage } else { stage.min(320.) });
        let low = match side {
            true => low.max(self.choices(bot, pad + stage + 28., y, inner - stage - 28.)),
            false => self.choices(bot, pad, low + 20., inner),
        };
        self.most = (low + self.scroll - self.tall + pad).max(0.);
        self.scroll = self.scroll.min(self.most);
    }

    fn field(&mut self, x: f64, y: f64, w: f64, h: f64, field: Option<Field>) -> bool {
        let Some(field) = field else { return false };
        let on = self.edit == Some(field);
        if self.hit(x - 6., y - 4., w, h, Act::Type(field)) || on {
            self.fill(x - 6., y - 4., w, h, if on { "text:0.08" } else { "text:0.05" });
        }
        on
    }

    fn facts(&mut self, bot: &Shown, x: f64, y: f64, w: f64, h: f64) -> f64 {
        self.stage(&bot.look, x, y, w, h);
        if self.asking.as_ref().is_some_and(|a| a.bot == bot.id) {
            self.fill(x + w / 2. - 52., y + 16., 104., 30., "page:0.9");
            let dots = ".".repeat(1 + (self.now * 2.) as usize % 3);
            self.label(x + w / 2. - 30., y + 23., 13., &format!("Casting{dots}"), "text");
        }
        let own = |field: Field| bot.outside.is_none().then_some(field);
        let mut y = y + h + 14.;
        let room = w - 104.;
        let field = self.field(x, y, room, 32., own(Field::Name));
        let name = if field { format!("{}▏", self.typed) } else { short(&bot.name, room - 12., 19.) };
        self.label(x, y, 19., &name, "text");
        self.strong(x + w - 96., y - 4., 96., "Open chat", Act::Chat);
        y += 38.;
        let job = match (self.edit == Some(Field::Job), bot.job.is_empty()) {
            (true, _) => format!("{}▏", self.typed),
            (false, true) => "Add what this bot does".into(),
            (false, false) => bot.job.clone(),
        };
        let lines = wrap(&job, w - 4., 13., 4);
        let field = self.field(x, y, w + 12., lines.len() as f64 * 19. + 8., own(Field::Job));
        for line in lines {
            self.label(x, y, 13., &line, if field { "text" } else { "mute" });
            y += 19.;
        }
        y += 4.;
        if bot.outside.is_none() {
            y = self.work(bot, x, y, w);
        }
        y += 8.;
        let third = (w - 16.) / 3.;
        self.button(x, y, third, "Shuffle", Act::Shuffle, "text");
        if self.undo.get(&bot.id).is_some_and(|u| !u.is_empty()) {
            self.button(x + third + 8., y, third, "Undo", Act::Undo, "text");
        } else {
            self.off(x + third + 8., y, third, "Undo");
        }
        let last = x + third * 2. + 16.;
        match (bot.outside.is_some(), self.sure.as_ref() == Some(&bot.id)) {
            (true, _) => self.button(last, y, third, "Settings", Act::Settings, "text"),
            (_, true) => self.button(last, y, third, "Sure?", Act::Remove, "del"),
            (_, false) => self.button(last, y, third, "Remove", Act::Remove, "text"),
        }
        if bot.outside.is_none() {
            y += 42.;
            self.button(x, y, w, "Share as a file", Act::Share, "text");
        }
        y + 34.
    }

    fn work(&mut self, bot: &Shown, x: f64, mut y: f64, w: f64) -> f64 {
        let field = self.field(x, y, w + 12., 27., Some(Field::When));
        let saving = self.shared.get().saving.clone().filter(|(id, _)| *id == bot.id);
        let when = match saving {
            Some((_, when)) if when.is_empty() => "Only when you ask (saving…)".into(),
            Some((_, when)) => format!("{when} (saving…)"),
            None if field && self.typed.is_empty() => "▏every 1h, daily 9am, weekdays 9:00".into(),
            None if field => format!("{}▏", self.typed),
            None if bot.when.is_empty() && !bot.wants.is_empty() => format!("Off: {}", bot.wants),
            None if bot.when.is_empty() => "Works only when you ask".into(),
            None => short(&bot.when, w, 13.),
        };
        self.label(x, y, 13., &when, if field || !bot.when.is_empty() { "text" } else { "mute" });
        y += 25.;
        let today = self.shared.get().today.get(&bot.id).copied().unwrap_or_default();
        if bot.when.is_empty() && !bot.wants.is_empty() {
            self.button(x + w - 84., y - 32., 84., "Turn on", Act::Start, "text");
        }
        let missing = missing(&self.home, &bot.needs);
        if !missing.is_empty() {
            let said = format!("Needs plugins you don't have: {}", missing.join(", "));
            self.label(x, y, 13., &short(&said, w, 13.), "warn");
            y += 25.;
        }
        if bot.when.is_empty() || today.most == 0 {
            return y;
        }
        let field = self.field(x, y, w + 12., 27., Some(Field::Most));
        let most = if field { format!("{}▏", self.typed) } else { today.most.to_string() };
        let said = match today.stopped {
            true => format!("Stopped for today, after {} runs. Limit: {most} a day", today.runs),
            false => format!("Up to {most} runs a day, {} so far today", today.runs),
        };
        let tint = if field {
            "text"
        } else if today.stopped {
            "warn"
        } else {
            "mute"
        };
        self.label(x, y, 13., &short(&said, w, 13.), tint);
        y + 25.
    }

    fn choices(&mut self, bot: &Shown, x: f64, mut y: f64, w: f64) -> f64 {
        let (field, busy) = (self.edit == Some(Field::Wish), self.asking.is_some());
        self.hit(x, y, w - 98., 42., Act::Type(Field::Wish));
        self.fill(x, y, w - 98., 42., if field { "text:0.1" } else { "text:0.06" });
        let (said, tint) = match (field, self.wish.is_empty()) {
            (true, _) => {
                let all: Vec<char> = self.typed.chars().collect();
                let from = all.len().saturating_sub(((w - 126.) / 7.4) as usize);
                (format!("{}▏", all[from..].iter().collect::<String>()), "text")
            }
            (false, false) => (short(&self.wish, w - 126., 14.), "text"),
            (false, true) => (short("Describe a look: a lighthouse, a heavy toaster", w - 116., 14.), "mute"),
        };
        self.label(x + 14., y + 13., 14., &said, tint);
        let over = self.hit(x + w - 90., y, 90., 42., if busy { Act::Stop } else { Act::AskAi });
        let back = if busy {
            "text:0.12"
        } else if over {
            "accent"
        } else {
            "accent:0.88"
        };
        self.fill(x + w - 90., y, 90., 42., back);
        let (word, tint) = if busy { ("Stop", "text") } else { ("Ask AI", "page") };
        self.write(x + w - 45., y + 13., 14., word, tint, "center");
        y += 50.;
        if !self.note.is_empty() {
            let tint = if self.note.starts_with("Done") { "mute" } else { "warn" };
            self.label(x + 2., y, 13., &short(&self.note.clone(), w, 13.), tint);
        }
        y += 28.;
        let thread = threaded(&bot.look);
        let tabs: &[&'static str] = match thread {
            true => &["form", "color", "weave", "stand", "room", "style"],
            false => &["form", "color", "mark", "top", "foot", "room", "style"],
        };
        let now = if tabs.contains(&self.tab) { self.tab } else { "form" };
        let across = if w >= 460. { tabs.len() } else { 4 };
        let each = w / across as f64;
        for (i, tab) in tabs.iter().enumerate() {
            let (tx, ty) = (x + (i % across) as f64 * each, y + (i / across) as f64 * 36.);
            let on = now == *tab;
            if self.hit(tx, ty, each - 4., 32., Act::Tab(tab)) || on {
                self.fill(tx, ty, each - 4., 32., if on { "text:0.12" } else { "text:0.05" });
            }
            let tint = if on { "text" } else { "mute" };
            self.write(tx + (each - 4.) / 2., ty + 8., 13., &capital(tab), tint, "center");
        }
        y += ((tabs.len() - 1) / across + 1) as f64 * 36. + 12.;
        if now == "color" {
            return self.colors(bot, x, y, w);
        }
        let strung = bot.look.contains_key("strung");
        let own = text(&bot.look, "form") == "own" && matches!(now, "mark" | "top" | "foot");
        if own || strung && matches!(now, "weave" | "stand") {
            let said = short("This one has its own shape. Pick a form to use these.", w, 13.);
            self.label(x + 2., y + 6., 13., &said, "mute");
            return y + 40.;
        }
        let those = choices(now);
        let across = (((w + 10.) / 112.) as usize).clamp(2, 4);
        let size = (w + 10.) / across as f64 - 10.;
        let high = size.min(128.);
        for (i, value) in those.iter().enumerate() {
            let (cx, cy) = (x + (i % across) as f64 * (size + 10.), y + (i / across) as f64 * (high + 34.));
            let is = Some(text(&bot.look, now)).filter(|v| !v.is_empty()).unwrap_or(those[0]);
            let on = is == *value && !(now == "form" && strung);
            let over = self.hit(cx, cy, size, high + 24., Act::Set(now, value.to_string()));
            if on || over {
                self.fill(cx - 3., cy - 3., size + 6., high + 6., if on { "accent" } else { "text:0.18" });
                self.fill(cx - 1., cy - 1., size + 2., high + 2., "page");
            }
            if cy < self.tall && cy + high > 0. {
                self.card(&with(&bot.look, now, value), cx, cy, size, high, None);
            }
            let tint = if on { "text" } else { "mute" };
            self.write(cx + size / 2., cy + high + 7., 12., &capital(value), tint, "center");
        }
        y += ((those.len() - 1) / across + 1) as f64 * (high + 34.);
        if now == "style" && self.bots.len() > 1 {
            let same = self.bots.iter().all(|b| styled(&b.look) == styled(&bot.look));
            match same {
                true => self.off(x, y + 4., 190., "Use for all my bots"),
                false => self.button(x, y + 4., 190., "Use for all my bots", Act::All, "text"),
            }
            y += 44.;
        }
        y
    }

    fn colors(&mut self, bot: &Shown, x: f64, mut y: f64, w: f64) -> f64 {
        let titles = if threaded(&bot.look) { ["Thread", "Second thread"] } else { ["Concrete", "Bright part"] };
        let base = text(&bot.look, "color").to_string();
        for (key, title, now) in [("color", titles[0], base.clone()), ("accent", titles[1], bright(&bot.look))] {
            self.label(x, y, 13., title, "mute");
            y += 26.;
            let (mut size, mut gap) = (42f64, 10f64);
            if w >= 440. {
                size = size.min((w + 8.) / TINTS as f64 - 8.);
                gap = ((w - size * TINTS as f64) / (TINTS - 1) as f64 - 0.1).min(14.);
            }
            let across = (((w + gap) / (size + gap)) as usize).max(1);
            for (i, (_, tint)) in COLORS.iter().enumerate() {
                let (cx, cy) = (x + (i % across) as f64 * (size + gap), y + (i / across) as f64 * (size + gap));
                let on = now == *tint;
                if self.hit(cx, cy, size, size, Act::Set(key, tint.to_string())) || on {
                    self.fill(cx - 3., cy - 3., size + 6., size + 6., if on { "text" } else { "text:0.25" });
                    self.fill(cx - 1., cy - 1., size + 2., size + 2., "page");
                }
                self.fill(cx + 1., cy + 1., size - 2., size - 2., tint);
            }
            y += ((TINTS - 1) / across + 1) as f64 * (size + gap) + 14.;
        }
        let field = self.edit == Some(Field::Color);
        self.label(x, y, 13., "Any other color", "mute");
        y += 24.;
        self.hit(x, y, 130., 36., Act::Type(Field::Color));
        self.fill(x, y, 130., 36., if field { "text:0.1" } else { "text:0.06" });
        let shown = if field { color(&self.typed).unwrap_or_else(|| base.clone()) } else { base.clone() };
        self.fill(x + 12., y + 10., 16., 16., &shown);
        self.label(x + 38., y + 10., 14., &if field { format!("{}▏", self.typed) } else { base }, "text");
        y + 36.
    }
}

enum Tile<'a> {
    Bot(&'a Shown),
    Add(&'static str, &'static str, Act, bool),
}

fn capital(word: &str) -> String {
    let mut all = word.chars();
    all.next().map_or_else(String::new, |c| c.to_uppercase().chain(all).collect())
}

fn tenth(v: f64) -> f64 {
    (v * 10.).round() / 10.
}
