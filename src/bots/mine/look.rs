use std::collections::HashSet;

use anyhow::{anyhow, bail, ensure};
use serde_json::{Map, Value, json};

pub type Look = Map<String, Value>;

pub const COLORS: [(&str, &str); 13] = [
    ("brick", "#c2492e"),
    ("coral", "#ee6a50"),
    ("ochre", "#d99a26"),
    ("sun", "#f4c430"),
    ("moss", "#5f8f4e"),
    ("pine", "#2f7560"),
    ("sea", "#2a8fa3"),
    ("cobalt", "#3559b8"),
    ("plum", "#8a4a86"),
    ("rose", "#e0719a"),
    ("bone", "#d8cdb8"),
    ("cement", "#a5a29a"),
    ("coal", "#3b3c42"),
];
pub const CHOICES: [(&str, &[&str]); 8] = [
    ("form", &["disc", "hopper", "tower", "fan", "steps", "arch", "cliff", "drum", "ring", "stack", "ball", "cross"]),
    ("mark", &["eye", "slot", "door", "gem", "windows", "bar", "dot", "none"]),
    ("top", &["none", "crane", "fins", "horn", "cube", "mast", "slab", "dish"]),
    ("foot", &["block", "legs", "blade", "stairs", "cone", "flat"]),
    ("room", &["yard", "plaster", "tint", "bold", "dusk", "tiles", "night", "slate"]),
    ("style", &["concrete", "thread"]),
    ("weave", &["crossed", "close", "open", "twisted"]),
    ("stand", &["plinth", "tripod", "pins"]),
];
pub const NAMES: [&str; 20] = [
    "Pip", "Juno", "Moss", "Biscuit", "Nova", "Tofu", "Scout", "Pixel", "Olive", "Ziggy", "Waffle", "Comet", "Bean",
    "Echo", "Maple", "Gizmo", "Plum", "Rusty", "Dot", "Kiwi",
];
pub const MOST_PARTS: usize = 24;
const MOST_SIDES: usize = 420;
const JOBS: [(&str, [&str; 4]); 8] = [
    ("mail|inbox|letter|messag|reply|write|post|news|digest", ["hopper", "slot", "none", "legs"]),
    ("remind|calendar|schedul|daily|morning|time|plan|week", ["fan", "dot", "none", "block"]),
    ("build|code|deploy|ship|test|fix|bug|pull request|release", ["tower", "door", "crane", "flat"]),
    ("watch|monitor|alert|check|guard|track|price", ["disc", "eye", "none", "block"]),
    ("research|find|search|dig|read|learn|summar", ["steps", "gem", "none", "flat"]),
    ("money|invoice|budget|bill|pay|tax|shop|buy|order", ["stack", "bar", "cube", "flat"]),
    ("clean|sort|file|tidy|backup|archive|store", ["arch", "windows", "slab", "flat"]),
    ("talk|chat|call|support|help|answer|team", ["ring", "none", "horn", "stairs"]),
];

pub struct Pick(u64);

impl Pick {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn of(seed: &str) -> Self {
        Self(seed.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)))
    }

    pub fn any() -> Self {
        Self(getrandom_u64())
    }

    pub fn roll(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let a = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let b = (a ^ (a >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        b ^ (b >> 31)
    }

    pub fn unit(&mut self) -> f64 {
        (self.roll() >> 11) as f64 / (1u64 << 53) as f64
    }

    pub fn between(&mut self, low: f64, high: f64) -> f64 {
        low + (high - low) * self.unit()
    }

    pub fn below(&mut self, most: usize) -> usize {
        (self.unit() * most as f64) as usize
    }

    pub fn one<'a, T>(&mut self, of: &'a [T]) -> &'a T {
        &of[self.below(of.len())]
    }
}

fn getrandom_u64() -> u64 {
    let mut raw = [0; 8];
    let _ = getrandom::getrandom(&mut raw);
    u64::from_ne_bytes(raw)
}

pub fn choices(key: &str) -> &'static [&'static str] {
    CHOICES.iter().find(|c| c.0 == key).map_or(&[], |c| c.1)
}

pub fn text<'a>(look: &'a Look, key: &str) -> &'a str {
    look.get(key).and_then(Value::as_str).unwrap_or_default()
}

pub fn styled(look: &Look) -> &str {
    Some(text(look, "style")).filter(|s| !s.is_empty()).unwrap_or("concrete")
}

pub fn threaded(look: &Look) -> bool {
    styled(look) == "thread"
}

pub fn color(said: &str) -> Option<String> {
    let said = said.trim().to_lowercase();
    if let Some((_, hex)) = COLORS.iter().find(|c| c.0 == said) {
        return Some(hex.to_string());
    }
    let hex = said.strip_prefix('#').unwrap_or(&said);
    if !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        3 => Some(hex.chars().fold("#".into(), |out, c| format!("{out}{c}{c}"))),
        6 => Some(format!("#{hex}")),
        _ => None,
    }
}

fn number(said: &Value, low: f64, high: f64) -> anyhow::Result<f64> {
    let n = said.as_f64().filter(|n| n.is_finite()).ok_or_else(|| anyhow!("{said} is not a number"))?;
    Ok((n.clamp(low, high) * 100.).round() / 100.)
}

fn three(said: &Value, low: f64, high: f64, what: &str) -> anyhow::Result<[f64; 3]> {
    let all = said.as_array().filter(|a| a.len() == 3).ok_or_else(|| anyhow!("{what} is three numbers"))?;
    Ok([number(&all[0], low, high)?, number(&all[1], low, high)?, number(&all[2], low, high)?])
}

pub fn sides(shape: &str) -> Option<usize> {
    Some(match shape {
        "block" => 6,
        "wedge" => 5,
        "disc" | "drum" => 26,
        "ball" => 60,
        _ => return None,
    })
}

fn solids(said: &Value) -> anyhow::Result<Value> {
    let all = said.as_array().filter(|a| a.len() <= MOST_PARTS);
    let all = all.ok_or_else(|| anyhow!("parts is a list of at most {MOST_PARTS}"))?;
    let (mut out, mut many, mut whole) = (Vec::new(), 0, all.is_empty());
    for part in all {
        let shape = part["shape"].as_str().unwrap_or_default();
        many += sides(shape).ok_or_else(|| anyhow!("a part has a shape: block, wedge, disc, drum, ball"))?;
        let mut kept = json!({
            "shape": shape,
            "at": three(&part["at"], -60., 120., "at")?,
            "size": three(&part["size"], 1., 120., "size")?,
        });
        if part["turn"].as_array().is_some_and(|t| !t.is_empty()) {
            let turn = three(&part["turn"], -360., 360., "turn")?;
            if turn != [0.; 3] {
                kept["turn"] = json!(turn);
            }
        }
        if !part["narrow"].is_null() {
            kept["narrow"] = json!(number(&part["narrow"], 0.02, 3.)?);
        }
        match part["cut"] == true {
            true => kept["cut"] = json!(true),
            false => whole = true,
        }
        let paint = part["paint"].as_str().filter(|p| !p.is_empty()).unwrap_or("body");
        match paint {
            "body" => {}
            "accent" | "dark" | "light" => kept["paint"] = json!(paint),
            _ => kept["paint"] = json!(color(paint).ok_or_else(|| anyhow!("'{paint}' is not a color"))?),
        }
        out.push(kept);
    }
    ensure!(whole, "there is nothing to cut from");
    ensure!(many <= MOST_SIDES, "that has too many round parts");
    Ok(json!(out))
}

fn frames(said: &Value) -> anyhow::Result<Value> {
    let all = said.as_array().filter(|a| a.len() <= MOST_PARTS);
    let all = all.ok_or_else(|| anyhow!("strung is a list of at most {MOST_PARTS}"))?;
    let (mut out, mut names, mut many) = (Vec::<Value>::new(), HashSet::new(), 0);
    let or = |v: &Value, other: Value| if v.is_null() { other } else { v.clone() };
    let name = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_string);
    for part in all {
        let kind = part["shape"].as_str().unwrap_or_default();
        let mut kept = match kind {
            "hoop" => {
                let size = match &part["size"] {
                    Value::Array(both) if both.len() >= 2 => [both[0].clone(), both[1].clone()],
                    one if one.is_number() => [one.clone(), one.clone()],
                    _ => bail!("size of a hoop is how far it reaches from its middle"),
                };
                let arc = or(&part["arc"], json!([0, 360]));
                let arc = arc.as_array().filter(|a| a.len() >= 2);
                let arc = arc.ok_or_else(|| anyhow!("arc is where a hoop starts and ends, in degrees"))?;
                json!({
                    "at": three(&part["at"], -60., 120., "at")?,
                    "size": [number(&size[0], 0.5, 60.)?, number(&size[1], 0.5, 60.)?],
                    "turn": three(&or(&part["turn"], json!([0, 0, 0])), -360., 360., "turn")?,
                    "arc": [number(&arc[0], -360., 720.)?, number(&arc[1], -360., 720.)?],
                })
            }
            "bar" => json!({
                "from": three(&part["from"], -60., 120., "from")?,
                "to": three(&part["to"], -60., 120., "to")?,
            }),
            "threads" => {
                let (start, end) = (name(&part["from"]), name(&part["to"]));
                ensure!(
                    names.contains(&start) && names.contains(&end),
                    "threads go from one named hoop or bar to another that comes before them"
                );
                let count = number(&or(&part["count"], json!(60)), 2., 120.)? as usize;
                many += count;
                json!({
                    "from": start, "to": end, "count": count,
                    "twist": number(&or(&part["twist"], json!(0)), -360., 360.)?,
                    "times": number(&or(&part["times"], json!(1)), -6., 6.)?,
                })
            }
            "ball" => json!({"at": three(&part["at"], -60., 120., "at")?, "size": number(&part["size"], 0.5, 40.)?}),
            "block" => json!({
                "at": three(&part["at"], -60., 120., "at")?,
                "size": three(&part["size"], 1., 120., "size")?,
            }),
            _ => bail!("a part in thread has a shape: hoop, bar, threads, ball or block"),
        };
        if matches!(kind, "hoop" | "bar") {
            let called = Some(&part["name"]).filter(|n| !n.is_null()).map_or_else(|| out.len().to_string(), name);
            let called: String = called.chars().take(20).collect();
            kept["name"] = json!(called);
            names.insert(called);
        }
        if let Some(paint) = part["paint"].as_str().filter(|p| matches!(*p, "body" | "accent")) {
            kept["paint"] = json!(paint);
        }
        kept["shape"] = json!(kind);
        out.push(kept);
    }
    ensure!(many <= 400, "that has too many threads");
    Ok(json!(out))
}

fn plain() -> Look {
    let said =
        json!({"form": "disc", "mark": "eye", "top": "none", "foot": "block", "room": "yard", "color": "#c2492e"});
    said.as_object().cloned().unwrap_or_default()
}

pub fn clean(said: &Look, before: Option<&Look>) -> anyhow::Result<Look> {
    let mut look = before.cloned().unwrap_or_else(plain);
    for (key, value) in said {
        if value.is_null() || value == "" {
            continue;
        }
        if key == "parts" {
            look.insert(key.clone(), solids(value)?);
        } else if key == "strung" {
            look.insert(key.clone(), frames(value)?);
        } else if let Some((_, those)) = CHOICES.iter().find(|c| c.0 == key) {
            let value = value.as_str().unwrap_or_default().trim().to_lowercase();
            ensure!(
                those.contains(&value.as_str()) || key == "form" && value == "own",
                "{key} is one of {}",
                those.join(", ")
            );
            look.insert(key.clone(), json!(value));
        } else if matches!(key.as_str(), "color" | "accent") {
            let found = value
                .as_str()
                .and_then(color)
                .ok_or_else(|| anyhow!("{key} is #rrggbb or one of {}", COLORS.map(|c| c.0).join(", ")))?;
            look.insert(key.clone(), json!(found));
        }
    }
    let has = |key: &str| match said.get(key) {
        Some(Value::Array(all)) => !all.is_empty(),
        Some(Value::String(text)) => !text.is_empty(),
        _ => false,
    };
    if has("parts") {
        look.insert("form".into(), json!("own"));
    }
    if text(&look, "form") == "own" {
        ensure!(look.get("parts").and_then(Value::as_array).is_some_and(|p| !p.is_empty()), "form own needs parts");
    } else {
        look.remove("parts");
    }
    if has("strung") {
        look.insert("style".into(), json!("thread"));
    } else if has("form") {
        look.remove("strung");
    }
    if (has("style") || has("strung")) && !has("room") {
        let to = match (threaded(&look), text(&look, "room")) {
            (true, "yard") => Some("slate"),
            (false, "slate") => Some("yard"),
            _ => None,
        };
        if let Some(to) = to {
            look.insert("room".into(), json!(to));
        }
    }
    Ok(look)
}

pub fn with(look: &Look, key: &str, value: &str) -> Look {
    let said = Look::from_iter([(key.to_string(), json!(value))]);
    clean(&said, Some(look)).unwrap_or_else(|_| look.clone())
}

pub fn surprise(pick: &mut Pick) -> Look {
    let mut look = plain();
    for (key, those) in CHOICES.iter().filter(|c| c.0 != "style") {
        look.insert(key.to_string(), json!(pick.one(those)));
    }
    if pick.unit() < 0.4 {
        look.insert("top".into(), json!("none"));
    }
    let (one, two) = (pick.one(&COLORS).1, pick.one(&COLORS).1);
    look.insert("color".into(), json!(one));
    if (super::paint::light(one) - super::paint::light(two)).abs() >= 0.15 {
        look.insert("accent".into(), json!(two));
    }
    look
}

fn about(job: &str, words: &str) -> bool {
    words.split('|').any(|word| {
        job.match_indices(word).any(|(at, _)| !job[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_'))
    })
}

pub fn suited(job: &str, others: &[Look], pick: &mut Pick) -> Look {
    let (job, mut look) = (job.to_lowercase(), surprise(pick));
    let free = |form: &str| others.iter().all(|o| text(o, "form") != form);
    if let Some((_, shape)) = JOBS.iter().find(|(words, shape)| free(shape[0]) && about(&job, words)) {
        for (key, value) in ["form", "mark", "top", "foot"].iter().zip(shape) {
            look.insert(key.to_string(), json!(value));
        }
    } else {
        let all = choices("form");
        let left: Vec<&str> = all.iter().copied().filter(|f| free(f)).collect();
        look.insert("form".into(), json!(pick.one(if left.is_empty() { all } else { &left })));
    }
    let left: Vec<&str> =
        COLORS.iter().map(|c| c.1).filter(|c| others.iter().all(|o| text(o, "color") != *c)).collect();
    look.insert("color".into(), json!(if left.is_empty() { pick.one(&COLORS).1 } else { pick.one(&left) }));
    for key in ["accent", "weave", "stand"] {
        look.remove(key);
    }
    look.insert("room".into(), json!("yard"));
    if !others.is_empty() && others.iter().all(threaded) { with(&look, "style", "thread") } else { look }
}
