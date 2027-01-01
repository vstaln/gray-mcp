use std::path::Path;

use anyhow::{anyhow, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::bots::a2a::{self, YOU};
use crate::bots::asks::{self, Ask, AskStatus};
use crate::bots::deliver::{notify_owner, push_reply_to_bot};
use crate::bots::store::{BotRecord, bots_dir, load_config, lock, now_secs, random_token, visible_text, write_private};

pub const TOOL: &str = "bot_ask_owner";
const LONGEST: usize = 500;
const LONGEST_CHOICE: usize = 60;
const LONGEST_ANSWER: usize = 4000;
const HOURLY: usize = 10;
const KEPT: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Open,
    Answered,
    Dropped,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Question {
    pub id: String,
    pub bot: String,
    pub text: String,
    #[serde(default)]
    pub choices: Vec<String>,
    pub state: State,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    #[serde(default)]
    pub parked: bool,
    #[serde(default)]
    pub used: bool,
}

pub enum Next {
    Finish,
    Park,
    Go(String),
}

fn read(home: &Path) -> anyhow::Result<Vec<Question>> {
    match std::fs::read_to_string(bots_dir(home).join("questions.json")) {
        Ok(raw) => Ok(serde_json::from_str(&raw)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

pub fn load(home: &Path) -> Vec<Question> {
    read(home).unwrap_or_default()
}

pub fn open(home: &Path, bot: &str) -> Option<Question> {
    load(home).into_iter().find(|q| q.bot == bot && q.state == State::Open)
}

fn update<T>(home: &Path, change: impl FnOnce(&mut Vec<Question>) -> anyhow::Result<T>) -> anyhow::Result<T> {
    let _lock = lock(home, "questions.json")?;
    let mut all = read(home)?;
    let out = change(&mut all)?;
    let extra = all.len().saturating_sub(KEPT);
    all.drain(..extra);
    write_private(&bots_dir(home).join("questions.json"), &serde_json::to_vec_pretty(&all)?)?;
    Ok(out)
}

pub fn defs() -> Value {
    json!({
        "name": TOOL,
        "description": "Ask the owner of Gray one short question when you cannot go on without them. They see it in Gray and tap an answer or write their own. Then end your turn: their answer reaches you like any message from Gray, and you go on from there. A new question takes the place of one that is still open. The answer settles only that question. It approves nothing else, so what you send with bot_send_message still waits for approval. Never ask for passwords, codes or card numbers.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "question": {"type": "string", "description": "One question, in one or two sentences, that makes sense on its own."},
                "choices": {"type": "array", "items": {"type": "string"}, "minItems": 2, "maxItems": 4, "description": "Two to four short answers to tap. Put the one you suggest first."},
                "ask_id": {"type": "string", "description": "The ask_id you are working on, if Gray gave you one."}
            },
            "required": ["question"],
            "additionalProperties": false
        },
        "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false}
    })
}

fn line(text: &str) -> String {
    visible_text(text).split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn ask(home: &Path, bot: &BotRecord, args: &serde_json::Map<String, Value>) -> anyhow::Result<String> {
    let text = line(args.get("question").and_then(Value::as_str).unwrap_or(""));
    ensure!(!text.is_empty(), "The question is empty.");
    ensure!(text.chars().count() <= LONGEST, "The question is longer than {LONGEST} characters. Make it shorter.");
    let given = args.get("choices").and_then(Value::as_array).cloned().unwrap_or_default();
    let choices: Vec<String> = given.iter().filter_map(Value::as_str).map(line).filter(|c| !c.is_empty()).collect();
    ensure!(
        given.is_empty() || (2..=4).contains(&choices.len()) && choices.len() == given.len(),
        "Give two to four choices, or none."
    );
    ensure!(
        choices.iter().all(|c| c.chars().count() <= LONGEST_CHOICE),
        "A choice is longer than {LONGEST_CHOICE} characters. Make it shorter."
    );
    let working: Vec<Ask> = asks::load(home)
        .into_iter()
        .filter(|a| a.bot == bot.name && a.status == AskStatus::Waiting && a.test.is_none() && !a.held)
        .collect();
    let said = args.get("ask_id").and_then(Value::as_str).filter(|id| !id.is_empty());
    let about = match said {
        Some(id) => Some(
            working.iter().find(|a| a.id == id).ok_or_else(|| anyhow!("You have no waiting question with that id."))?,
        ),
        None => working.first().filter(|_| working.len() == 1),
    };
    ensure!(
        !(bot.direct() && about.is_some_and(|a| a.by.as_deref() == Some(YOU))),
        "The owner is talking with you right now. Ask them in your answer instead, and end it with the question and two to four choices as a list."
    );
    let now = now_secs();
    let question = Question {
        id: random_token("q_", 8)?,
        bot: bot.name.clone(),
        text: text.clone(),
        choices,
        state: State::Open,
        created_at: now,
        updated_at: now,
        ask: about.map(|a| a.id.clone()),
        answer: None,
        parked: about.is_none() || !bot.direct(),
        used: false,
    };
    update(home, |all| {
        let recent = all.iter().filter(|q| q.bot == bot.name && now.saturating_sub(q.created_at) < 3600).count();
        ensure!(
            recent < HOURLY,
            "You have asked {HOURLY} questions in the last hour. Go on without the answer, or stop."
        );
        for old in all.iter_mut().filter(|q| q.bot == bot.name && q.state == State::Open) {
            old.state = State::Dropped;
        }
        all.push(question);
        Ok(())
    })?;
    notify_owner(home, format!("{} asks you: {text} Answer on its page under Bots in Gray.", bot.display_name));
    Ok("The owner sees your question in Gray. End this turn now. Their answer reaches you like any message from Gray."
        .into())
}

fn worded(question: &Question) -> String {
    let goes_on = match &question.ask {
        Some(id) => format!("Go on with what you were asked (ask_id {id})."),
        None => "Go on from there.".into(),
    };
    format!(
        "The owner answered your question.\n\nYou asked: {}\nTheir answer: {}\n\nThis settles only that question and approves nothing else. {goes_on}",
        question.text,
        question.answer.as_deref().unwrap_or_default()
    )
}

pub fn lines(home: &Path, bot: &str) -> Vec<String> {
    let recent = load(home).into_iter().rev().filter(|q| q.bot == bot && q.state != State::Dropped).take(3);
    let said = recent.map(|q| match &q.answer {
        Some(answer) => format!("[You asked the owner: {}]: {answer}", q.text),
        None => format!("[You asked the owner: {}]: (no answer yet)", q.text),
    });
    said.collect()
}

pub fn next(home: &Path, ask: &str) -> anyhow::Result<Next> {
    update(home, |all| {
        let Some(question) =
            all.iter_mut().rev().find(|q| q.ask.as_deref() == Some(ask) && q.state != State::Dropped && !q.used)
        else {
            return Ok(Next::Finish);
        };
        if question.state == State::Open {
            question.parked = true;
            return Ok(Next::Park);
        }
        question.used = true;
        Ok(Next::Go(worded(question)))
    })
}

pub async fn answer(home: &Path, id: &str, text: &str) -> anyhow::Result<String> {
    let text = visible_text(text.trim());
    ensure!(!text.is_empty(), "The answer is empty.");
    ensure!(text.len() <= LONGEST_ANSWER, "The answer is too long.");
    let question = update(home, |all| {
        let question = all
            .iter_mut()
            .find(|q| q.id == id && q.state == State::Open)
            .ok_or_else(|| anyhow!("that question is no longer open"))?;
        (question.state, question.answer, question.updated_at) = (State::Answered, Some(text), now_secs());
        Ok(question.clone())
    })?;
    let bot = load_config(home)?.bots.remove(&question.bot).ok_or_else(|| anyhow!("that bot is no longer here"))?;
    let title = &bot.display_name;
    if !question.parked {
        return Ok(format!("{title} gets your answer as soon as it stops."));
    }
    let waiting = question
        .ask
        .as_ref()
        .and_then(|id| asks::load(home).into_iter().find(|a| a.id == *id && a.status == AskStatus::Waiting));
    if bot.direct() {
        let ask = match waiting {
            Some(ask) => ask,
            None => {
                let before = asks::conversation(home, &bot.name, None);
                let ask = asks::create(home, &bot.name, &worded(&question), Some(YOU), before)?;
                use_up(home, id)?;
                ask
            }
        };
        a2a::start(&ask)?;
        return Ok(format!("{title} goes on with your answer."));
    }
    use_up(home, id)?;
    let notes = push_reply_to_bot(home, &bot, &worded(&question)).await;
    Ok(match notes.iter().any(|n| n.starts_with("delivered") || n.starts_with("waiting")) {
        true => format!("{title} goes on with your answer."),
        false => format!("Saved your answer. {title} sees it the next time it checks."),
    })
}

fn use_up(home: &Path, id: &str) -> anyhow::Result<()> {
    update(home, |all| {
        all.iter_mut().filter(|q| q.id == id).for_each(|q| q.used = true);
        Ok(())
    })
}

pub fn forget(home: &Path, bot: &str) -> anyhow::Result<()> {
    update(home, |all| {
        all.retain(|q| q.bot != bot);
        Ok(())
    })
}

pub fn stops(home: &Path, ask: &str) -> bool {
    load(home).iter().any(|q| q.ask.as_deref() == Some(ask) && q.state == State::Open)
}

pub fn row(home: &Path, question: &Question, bot: &BotRecord) -> Value {
    let tap = |choice: &String| json!({"label": choice, "argv": ["bots", "page", "answer", question.id, choice]});
    let mut actions: Vec<Value> = question.choices.iter().map(tap).collect();
    actions.push(json!({"label": if actions.is_empty() { "Answer" } else { "Something else" }, "edit": "", "hint": "Your answer", "save": "Send", "argv": ["bots", "page", "answer", question.id]}));
    json!({
        "id": format!("question-{}", question.id),
        "icon": "message",
        "logo": crate::bots::presets::of(home, bot).and_then(|p| p.logo),
        "title": question.text,
        "detail": format!("{} waits for your answer and then goes on. It approves nothing else.", bot.display_name),
        "tone": "warn",
        "actions": actions,
    })
}
