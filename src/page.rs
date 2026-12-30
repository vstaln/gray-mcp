use std::collections::{BTreeMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use url::Url;

use crate::config::{self, ServerEntry, Source, Transport};
use crate::consent::ConsentStore;
use crate::doctor::{self, Level};
use crate::toolcache::{self, CachedTool, ToolCache};

const NOTE_TTL_SECS: u64 = 60;
const CHECK_LIMIT: Duration = Duration::from_secs(15);
const RELOAD_WAIT: Duration = Duration::from_secs(6);
static STATUS_WRITE: Mutex<()> = Mutex::new(());

const NO_CLIPBOARD: &str = "Gray could not use the clipboard. Install wl-clipboard or xclip, then try again.";
const ACCEPTED: &str = "Paste a web address starting with http:// or https://, a command line such as `npx -y some-server`, or JSON in the usual `mcpServers` form.";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct StatusFile {
    #[serde(default)]
    servers: BTreeMap<String, ServerStatus>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ServerStatus {
    identity: String,
    ok: bool,
    tools: usize,
    #[serde(default)]
    error: String,
    #[serde(default)]
    logs: Vec<String>,
    checked_at: u64,
}

struct CacheFacts {
    cache: ToolCache,
    mtime: u64,
}

struct Facts {
    cfg: config::Config,
    consent: ConsentStore,
    statuses: StatusFile,
    cache: CacheFacts,
}

struct Assessment {
    group: &'static str,
    detail: String,
    pending: bool,
    failed: bool,
    checked_at: Option<u64>,
    error: String,
    logs: Vec<String>,
    static_notes: Vec<String>,
}

pub fn declared() -> Value {
    json!({
        "id": "mcp",
        "title": "MCP servers",
        "description": "See and check the servers that give Gray extra tools",
        "icon": "plug",
        "argv": ["page"],
    })
}

pub async fn run(home: &Path, args: &[String]) -> anyhow::Result<()> {
    let head = args.first().map(String::as_str).unwrap_or("");
    let rest = args.get(1..).unwrap_or_default();
    let page = match head {
        "" => render_main(home),
        "show" => render_server(home, rest.first().map(String::as_str).unwrap_or_default()),
        _ => {
            match act(home, head, rest).await {
                Ok(note) => save_ui_note(home, &note),
                Err(e) => {
                    eprintln!("{}", sentence(home, &e));
                    std::process::exit(1);
                }
            }
            return Ok(());
        }
    };
    let page = page.unwrap_or_else(|e| json!({"version": 1, "about": sentence(home, &e), "tone": "warn"}));
    println!("{}", serde_json::to_string(&page)?);
    Ok(())
}

async fn act(home: &Path, head: &str, args: &[String]) -> anyhow::Result<String> {
    let arg = |at: usize| args.get(at).map(String::as_str).ok_or_else(|| anyhow!("that button sent no server name"));
    Ok(match head {
        "add" => prepare_add(home, &args.join(" "))?,
        "add-confirm" => confirm_add(home)?,
        "add-cancel" => {
            let _ = std::fs::remove_file(pending_path(home));
            "Nothing was added.".into()
        }
        "allow" => allow(home, arg(0)?).await?,
        "check" => check(home, arg(0)?).await?,
        "toggle" => toggle(home, arg(0)?).await?,
        "remove" => remove(home, arg(0)?).await?,
        "reload" => reload(home).await?,
        "copy" => copy_command(arg(0)?, arg(1)?)?,
        other => return Err(anyhow!("this page has no action called {other}")),
    })
}

fn facts(home: &Path) -> anyhow::Result<Facts> {
    let cwd = std::env::current_dir()?;
    let cfg = config::load(&cwd);
    let consent = ConsentStore::load(ConsentStore::default_path()?);
    let statuses = load_statuses(home);
    let cache = load_cache(home);
    Ok(Facts { cfg, consent, statuses, cache })
}

fn render_main(home: &Path) -> anyhow::Result<Value> {
    let facts = facts(home)?;
    let mut sections = note_section(home);
    if let Some(pending) = pending_section(home) {
        sections.push(pending);
    }
    let mut attention = Vec::new();
    let mut working = Vec::new();
    let mut off = Vec::new();
    for entry in &facts.cfg.servers {
        let seen = assess(entry, &facts);
        let row = server_row(entry, &seen);
        match seen.group {
            "attention" => attention.push(row),
            "off" => off.push(row),
            _ => working.push(row),
        }
    }
    if !attention.is_empty() {
        sections.push(json!({"id": "attention", "title": "Needs attention", "rows": attention}));
    }
    if !working.is_empty() {
        sections.push(json!({"id": "working", "title": "Working", "rows": working}));
    }
    if !off.is_empty() {
        sections.push(json!({"id": "off", "title": "Turned off", "rows": off}));
    }
    let empty = facts.cfg.servers.is_empty();
    if empty {
        sections.push(json!({
            "id": "add-help",
            "text": "Paste one above. Gray will show what will be added before anything is saved.",
        }));
    }
    let about = if empty {
        "An MCP server is a small helper that gives Gray extra tools."
    } else {
        "These helpers give Gray extra tools. Open one to check it or see what it offers."
    };
    Ok(json!({
        "version": 1,
        "title": "MCP servers",
        "about": about,
        "actions": [add_field()],
        "sections": sections,
    }))
}

fn render_server(home: &Path, name: &str) -> anyhow::Result<Value> {
    let facts = facts(home)?;
    let entry =
        facts.cfg.servers.iter().find(|s| s.name == name).ok_or_else(|| anyhow!("that server is no longer here"))?;
    let seen = assess(entry, &facts);
    let mut sections = note_section(home);
    sections.push(json!({
        "id": "status",
        "title": "Status",
        "text": status_text(&seen),
    }));
    sections.push(json!({
        "id": "where",
        "title": "Where it runs",
        "text": where_text(entry),
    }));
    let tools = cached_tools(entry, &facts.cache).unwrap_or_default();
    let rows: Vec<Value> = tools.iter().map(|tool| tool_row(&entry.name, tool)).collect();
    let empty = if seen.checked_at.is_some() {
        "This server did not offer any tools when it was last checked."
    } else {
        "No tool list is cached. Press Check now to ask the server."
    };
    sections.push(json!({
        "id": "tools",
        "title": "Tools",
        "rows": rows,
        "empty": empty,
    }));
    Ok(json!({
        "version": 1,
        "title": entry.name,
        "about": format!("{}.", seen.detail),
        "tone": if seen.group == "attention" { "warn" } else { "" },
        "actions": [
            {"label": "Check now", "primary": true, "argv": ["page", "check", entry.name]},
            {"label": "Reload", "argv": ["page", "reload"]},
            {"label": "Remove", "confirm": format!("Remove {} from your MCP settings?", entry.name), "argv": ["page", "remove", entry.name]},
        ],
        "sections": sections,
    }))
}

fn server_row(entry: &ServerEntry, seen: &Assessment) -> Value {
    let mut actions = Vec::new();
    if seen.pending {
        actions.push(json!({"label": "Allow", "primary": true, "argv": ["page", "allow", entry.name]}));
    }
    if seen.failed {
        actions.push(json!({"label": "Try again", "primary": true, "argv": ["page", "check", entry.name]}));
    }
    json!({
        "id": format!("server-{}", entry.name),
        "icon": "plug",
        "title": entry.name,
        "detail": seen.detail,
        "tone": if seen.group == "attention" { "warn" } else { "" },
        "open": ["page", "show", entry.name],
        "actions": actions,
        "on": !entry.disabled,
        "toggle": ["page", "toggle", entry.name],
    })
}

fn assess(entry: &ServerEntry, facts: &Facts) -> Assessment {
    let mut checked_at = None;
    let mut error = String::new();
    let mut logs = Vec::new();
    let mut static_notes = Vec::new();
    if entry.disabled {
        return Assessment {
            group: "off",
            detail: "Turned off".into(),
            pending: false,
            failed: false,
            checked_at,
            error,
            logs,
            static_notes,
        };
    }
    if waiting_for_permission(entry, &facts.consent) {
        return Assessment {
            group: "attention",
            detail: "Waiting for your permission".into(),
            pending: true,
            failed: false,
            checked_at,
            error,
            logs,
            static_notes,
        };
    }
    let stat = doctor::static_check(entry);
    static_notes = stat.notes.clone();
    let identity = toolcache::identity(entry);
    if stat.level == Level::Fail {
        if let Some(status) = facts.statuses.servers.get(&entry.name).filter(|s| s.identity == identity && !s.ok) {
            return Assessment {
                group: "attention",
                detail: plain_failure(entry, &status.error),
                pending: false,
                failed: true,
                checked_at: Some(status.checked_at),
                error: status.error.clone(),
                logs: status.logs.clone(),
                static_notes,
            };
        }
        let why = static_failure(&stat.notes);
        return Assessment {
            group: "attention",
            detail: plain_failure(entry, &why),
            pending: false,
            failed: true,
            checked_at,
            error: why,
            logs,
            static_notes,
        };
    }
    if let Some(status) = facts.statuses.servers.get(&entry.name).filter(|s| s.identity == identity) {
        checked_at = Some(status.checked_at);
        error = status.error.clone();
        logs = status.logs.clone();
        if status.ok {
            return Assessment {
                group: "working",
                detail: format!("Working · {}", tool_count(status.tools)),
                pending: false,
                failed: false,
                checked_at,
                error,
                logs,
                static_notes,
            };
        }
        return Assessment {
            group: "attention",
            detail: plain_failure(entry, &status.error),
            pending: false,
            failed: true,
            checked_at,
            error,
            logs,
            static_notes,
        };
    }
    if let Some(hit) = cache_hit(entry, &facts.cache) {
        checked_at = Some(hit.1);
        return Assessment {
            group: "working",
            detail: format!("{}, last checked {}", tool_count(hit.0), ago(hit.1, now_secs())),
            pending: false,
            failed: false,
            checked_at,
            error,
            logs,
            static_notes,
        };
    }
    Assessment {
        group: "working",
        detail: "Not checked yet".into(),
        pending: false,
        failed: false,
        checked_at,
        error,
        logs,
        static_notes,
    }
}

fn waiting_for_permission(entry: &ServerEntry, consent: &ConsentStore) -> bool {
    match &entry.source {
        Source::User => false,
        Source::Project(dir) => !consent.is_allowed(&ConsentStore::key(dir, &entry.name, &entry.raw)),
    }
}

fn add_field() -> Value {
    json!({
        "label": "Add server",
        "edit": "",
        "open": true,
        "hint": "Web address, command line, or mcpServers JSON",
        "argv": ["page", "add"],
    })
}

fn prepare_add(home: &Path, input: &str) -> anyhow::Result<String> {
    let entries = parse_add(input)?;
    let cfg = config::load(&std::env::current_dir()?);
    let mut seen = HashSet::new();
    for (name, _) in &entries {
        ensure!(!cfg.servers.iter().any(|s| s.name == *name), "you already have a server called {name}");
        ensure!(seen.insert(name.clone()), "the pasted JSON uses the name {name} twice");
    }
    let payload = json!({
        "created_at": now_secs(),
        "entries": entries.iter().map(|(name, entry)| json!({
            "name": name,
            "entry": entry,
            "summary": raw_summary(name, entry),
        })).collect::<Vec<_>>(),
    });
    write_private(&pending_path(home), serde_json::to_string_pretty(&payload)?.as_bytes())?;
    Ok(if entries.len() == 1 {
        "Check what will be added, then press Add server. Nothing runs from this step.".into()
    } else {
        format!(
            "Check the {} servers that will be added, then press Add server. Nothing runs from this step.",
            entries.len()
        )
    })
}

fn confirm_add(home: &Path) -> anyhow::Result<String> {
    let raw =
        std::fs::read_to_string(pending_path(home)).map_err(|_| anyhow!("there is nothing waiting to be added"))?;
    let pending: Value = serde_json::from_str(&raw)?;
    let entries = pending
        .get("entries")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("the waiting server could not be read"))?;
    ensure!(!entries.is_empty(), "there is nothing waiting to be added");
    let path = config::user_path()?;
    let mut doc = crate::cli::read_doc(&path)?;
    let cfg = config::load(&std::env::current_dir()?);
    let mut names = Vec::new();
    for item in entries {
        let name = item.get("name").and_then(Value::as_str).unwrap_or_default();
        let entry = item.get("entry").cloned().unwrap_or(Value::Null);
        ensure!(!name.is_empty(), "the waiting server has no name");
        ensure!(!cfg.servers.iter().any(|s| s.name == name), "you already have a server called {name}");
        validate_entry(name, &entry)?;
        doc = crate::cli::edit_add(doc, name, entry);
        names.push(name.to_string());
    }
    crate::cli::write_doc(&path, &doc)?;
    let _ = std::fs::remove_file(pending_path(home));
    let names = names.join(", ");
    Ok(if names.contains(',') {
        format!("Added {names}. They are in your MCP settings; press Reload when you want Gray to use them.")
    } else {
        format!("Added {names}. It is in your MCP settings; press Reload when you want Gray to use it.")
    })
}

fn pending_section(home: &Path) -> Option<Value> {
    let raw = std::fs::read_to_string(pending_path(home)).ok()?;
    let pending: Value = serde_json::from_str(&raw).ok()?;
    let entries = pending.get("entries")?.as_array()?;
    if entries.is_empty() {
        return None;
    }
    let mut lines = Vec::new();
    for item in entries {
        let name = item.get("name").and_then(Value::as_str).unwrap_or("server");
        let summary = item.get("summary").and_then(Value::as_str).unwrap_or("saved settings");
        lines.push(format!("- `{name}` — {summary}"));
    }
    let text = format!(
        "Gray will add:\n{}\n\nSecrets, headers and environment values stay hidden here. Nothing runs from the Add step.",
        lines.join("\n")
    );
    Some(json!({
        "id": "pending-add",
        "title": "Ready to add",
        "text": text,
        "actions": [
            {"label": "Add server", "primary": true, "confirm": "Add this to your MCP settings?", "argv": ["page", "add-confirm"]},
            {"label": "Cancel", "argv": ["page", "add-cancel"]},
        ],
    }))
}

fn parse_add(input: &str) -> anyhow::Result<Vec<(String, Value)>> {
    let input = input.trim();
    ensure!(!input.is_empty(), "the field is empty. {ACCEPTED}");
    if input.starts_with('{') {
        let root: Value =
            serde_json::from_str(input).map_err(|_| anyhow!("that JSON could not be read. {ACCEPTED}"))?;
        let map = root
            .get("mcpServers")
            .and_then(Value::as_object)
            .ok_or_else(|| anyhow!("the JSON has no `mcpServers` object. {ACCEPTED}"))?;
        ensure!(!map.is_empty(), "the `mcpServers` object is empty. {ACCEPTED}");
        let mut out = Vec::new();
        for (name, entry) in map {
            validate_entry(name, entry)?;
            out.push((name.clone(), entry.clone()));
        }
        return Ok(out);
    }
    if input.starts_with("http://") || input.starts_with("https://") {
        let url = Url::parse(input).map_err(|_| anyhow!("that web address could not be read. {ACCEPTED}"))?;
        ensure!(matches!(url.scheme(), "http" | "https"), "the web address must start with http:// or https://");
        let base = url
            .host_str()
            .and_then(|host| {
                let parts: Vec<&str> = host.split('.').filter(|p| !p.is_empty() && *p != "www").collect();
                parts.first().map(|p| p.to_string())
            })
            .unwrap_or_else(|| "server".into());
        let entry = json!({"url": input});
        validate_entry("server", &entry)?;
        return Ok(vec![(free_name(&base), entry)]);
    }
    let words = split_command(input).map_err(|e| anyhow!("{e} {ACCEPTED}"))?;
    ensure!(!words.is_empty(), "the field is empty. {ACCEPTED}");
    let mut entry = Map::new();
    entry.insert("command".into(), Value::String(words[0].clone()));
    if words.len() > 1 {
        entry.insert("args".into(), Value::Array(words[1..].iter().map(|word| json!(word)).collect()));
    }
    let entry = Value::Object(entry);
    validate_entry("server", &entry)?;
    let base = command_name(&words);
    Ok(vec![(free_name(&base), entry)])
}

fn validate_entry(name: &str, entry: &Value) -> anyhow::Result<()> {
    let mut servers = Map::new();
    servers.insert(name.to_string(), entry.clone());
    let mut root = Map::new();
    root.insert("mcpServers".into(), Value::Object(servers));
    let doc = Value::Object(root);
    let (_, warnings) = config::parse(&doc.to_string(), Source::User, &|key| std::env::var(key).ok());
    if let Some(warning) = warnings.first() {
        return Err(anyhow!("{warning}. {ACCEPTED}"));
    }
    Ok(())
}

fn free_name(base: &str) -> String {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let cfg = config::load(&cwd);
    let clean = clean_name(base);
    for n in 1..100 {
        let name = if n == 1 { clean.clone() } else { format!("{clean}-{n}") };
        if !cfg.servers.iter().any(|s| s.name == name) {
            return name;
        }
    }
    format!("server-{}", now_secs() % 100_000)
}

fn clean_name(raw: &str) -> String {
    let mut out: String =
        raw.trim().to_ascii_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    while out.contains("--") {
        out = out.replace("--", "-");
    }
    let out = out.trim_matches('-').chars().take(32).collect::<String>();
    if out.is_empty() { "server".into() } else { out }
}

fn command_name(words: &[String]) -> String {
    let first = words.first().map(String::as_str).unwrap_or("server");
    let launcher = matches!(first, "npx" | "uvx" | "bunx" | "pnpm" | "npm");
    if launcher && let Some(package) = words.iter().skip(1).find(|w| !w.starts_with('-')) {
        let last = package.rsplit('/').next().unwrap_or(package);
        let last = last.strip_suffix(".exe").unwrap_or(last);
        let last = match last.strip_prefix('@') {
            Some(rest) => rest,
            None => last,
        };
        let last = last.split('@').next().unwrap_or(last);
        return clean_name(last);
    }
    let base = Path::new(first).file_stem().and_then(|s| s.to_str()).unwrap_or(first);
    clean_name(base)
}

fn split_command(input: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote = None;
    let mut escape = false;
    for c in input.chars() {
        if escape {
            cur.push(c);
            escape = false;
            continue;
        }
        if c == '\\' && quote != Some('\'') {
            escape = true;
            continue;
        }
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else {
                cur.push(c);
            }
            continue;
        }
        if c == '\'' || c == '"' {
            quote = Some(c);
        } else if c.is_whitespace() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(c);
        }
    }
    if escape {
        cur.push('\\');
    }
    if quote.is_some() {
        return Err("a quote is not closed.".into());
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    Ok(out)
}

async fn allow(home: &Path, name: &str) -> anyhow::Result<String> {
    let facts = facts(home)?;
    let entry =
        facts.cfg.servers.iter().find(|s| s.name == name).ok_or_else(|| anyhow!("that server is no longer here"))?;
    let Source::Project(dir) = &entry.source else {
        return Err(anyhow!("{name} is in your own MCP settings, so it does not wait for permission"));
    };
    let mut store = ConsentStore::load(ConsentStore::default_path()?);
    store.allow(ConsentStore::key(dir, &entry.name, &entry.raw))?;
    let _ = request_reload(home)?;
    Ok(format!("Allowed {name}. Gray can start it now."))
}

async fn check(home: &Path, name: &str) -> anyhow::Result<String> {
    let facts = facts(home)?;
    let entry = facts
        .cfg
        .servers
        .iter()
        .find(|s| s.name == name)
        .ok_or_else(|| anyhow!("that server is no longer here"))?
        .clone();
    ensure!(!entry.disabled, "{name} is turned off. Turn it on before checking it.");
    ensure!(!waiting_for_permission(&entry, &facts.consent), "{name} is waiting for your permission.");
    let limit = entry.timeout.min(CHECK_LIMIT);
    let started = Instant::now();
    let found = probe(&entry, limit).await;
    let elapsed = started.elapsed();
    match found {
        ProbeResult::Ok { tools } => {
            cache_tools(home, &entry, &tools);
            record_reached(&entry, tools.len());
            let seconds = elapsed.as_secs_f64();
            Ok(format!("{name} is working. It offered {} in {:.2} seconds.", tool_count(tools.len()), seconds))
        }
        ProbeResult::Failed { error, logs } => {
            let (error, logs) = clean_failure(&entry, &error, logs);
            record_failed(&entry, &error, logs.clone());
            Ok(format!("{} in {:.2} seconds.", plain_failure(&entry, &error), elapsed.as_secs_f64()))
        }
    }
}

enum ProbeResult {
    Ok { tools: Vec<rmcp::model::Tool> },
    Failed { error: String, logs: Vec<String> },
}

async fn probe(entry: &ServerEntry, limit: Duration) -> ProbeResult {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let logs = std::sync::Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new()));
    let work = async {
        let client = crate::client::McpClient::connect_with_logs(entry, tx, logs.clone()).await?;
        let tools = client.list_tools().await?;
        client.close();
        Ok::<Vec<rmcp::model::Tool>, anyhow::Error>(tools)
    };
    match tokio::time::timeout(limit, work).await {
        Ok(Ok(tools)) => ProbeResult::Ok { tools },
        Ok(Err(e)) => ProbeResult::Failed { error: format!("{e:#}"), logs: log_lines(&logs) },
        Err(_) => ProbeResult::Failed {
            error: format!("did not answer within {} seconds", limit.as_secs().max(1)),
            logs: log_lines(&logs),
        },
    }
}

fn log_lines(logs: &std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<String>>>) -> Vec<String> {
    logs.lock().map(|lines| lines.iter().cloned().collect()).unwrap_or_default()
}

fn cache_tools(home: &Path, entry: &ServerEntry, tools: &[rmcp::model::Tool]) {
    let path = home.join("mcp-tools-cache.json");
    let mut taken = HashSet::new();
    let mut records = Vec::with_capacity(tools.len());
    for tool in tools {
        let name = crate::names::tool_name(&entry.name, &tool.name, &mut taken);
        let mut def = json!({
            "name": name,
            "description": tool.description.as_deref().unwrap_or(""),
            "parameters": crate::names::fix_schema(Some(tool.schema_as_json_value())),
        });
        if tool.annotations.as_ref().and_then(|a| a.read_only_hint) == Some(true) {
            def["read_only"] = json!(true);
        }
        records.push(CachedTool { mcp: name, raw: tool.name.to_string(), def });
    }
    let mut cache = ToolCache::load(&path);
    cache.set(&entry.name, toolcache::identity(entry), records);
    cache.save(&path);
}

async fn toggle(home: &Path, name: &str) -> anyhow::Result<String> {
    let entry = find_entry(home, name)?;
    let path = source_path(&entry)?;
    let mut doc = crate::cli::read_doc(&path)?;
    let server = doc
        .get_mut("mcpServers")
        .and_then(|m| m.get_mut(name))
        .and_then(Value::as_object_mut)
        .ok_or_else(|| anyhow!("{name} was not found in {}", path.display()))?;
    let turning_on = entry.disabled;
    if turning_on {
        server.remove("disabled");
    } else {
        server.insert("disabled".into(), json!(true));
    }
    crate::cli::write_doc(&path, &doc)?;
    let _ = request_reload(home)?;
    Ok(if turning_on { format!("Turned {name} on.") } else { format!("Turned {name} off. Gray will not start it.") })
}

async fn remove(home: &Path, name: &str) -> anyhow::Result<String> {
    let entry = find_entry(home, name)?;
    let path = source_path(&entry)?;
    let doc = crate::cli::read_doc(&path)?;
    crate::cli::write_doc(&path, &crate::cli::edit_remove(doc, name)?)?;
    let _ = request_reload(home)?;
    Ok(format!("Removed {name}."))
}

async fn reload(home: &Path) -> anyhow::Result<String> {
    let id = request_reload(home)?;
    let until = Instant::now() + RELOAD_WAIT;
    while Instant::now() < until {
        if reload_done(home, &id) {
            return Ok("Gray reloaded your MCP servers.".into());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok("Reload is queued. It will happen the next time Gray is running.".into())
}

fn find_entry(_home: &Path, name: &str) -> anyhow::Result<ServerEntry> {
    let cwd = std::env::current_dir()?;
    config::load(&cwd)
        .servers
        .into_iter()
        .find(|s| s.name == name)
        .ok_or_else(|| anyhow!("that server is no longer here"))
}

fn source_path(entry: &ServerEntry) -> anyhow::Result<PathBuf> {
    match &entry.source {
        Source::User => config::user_path(),
        Source::Project(dir) => Ok(config::project_path(dir)),
    }
}

fn copy_command(server: &str, tool: &str) -> anyhow::Result<String> {
    let command = kit_command(server, tool);
    ensure!(copy_to_clipboard(&command), NO_CLIPBOARD);
    Ok(format!("Copied {command}."))
}

fn tool_row(server: &str, tool: &CachedTool) -> Value {
    let description = first_sentence(tool.def.get("description").and_then(Value::as_str).unwrap_or_default());
    let command = kit_command(server, &tool.raw);
    let description = description.trim_end_matches(['.', '!', '?']);
    let detail = if description.is_empty() { command.clone() } else { format!("{description} · {command}") };
    json!({
        "id": format!("tool-{}", tool.raw),
        "title": tool.raw,
        "detail": detail,
        "actions": [
            {"label": "Copy", "icon": "copy", "argv": ["page", "copy", server, tool.raw]},
        ],
    })
}

fn kit_command(server: &str, tool: &str) -> String {
    format!("kit {} {}", shell_word(server), shell_word(tool))
}

fn shell_word(raw: &str) -> String {
    if !raw.is_empty()
        && raw.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | ':' | '@'))
    {
        return raw.to_string();
    }
    format!("'{}'", raw.replace('\'', "'\\''"))
}

fn status_text(seen: &Assessment) -> String {
    let mut lines = vec![format!("**Status:** {}", seen.detail)];
    lines.push(match seen.checked_at {
        Some(at) => format!("**Last checked:** {}", ago(at, now_secs())),
        None => "**Last checked:** never".into(),
    });
    if seen.failed && !seen.error.is_empty() {
        lines.push(format!("\n**Full reason:** {}", clean_visible(&seen.error)));
    }
    if !seen.static_notes.is_empty() && seen.static_notes.iter().any(|n| n != "disabled") {
        let notes: Vec<String> = seen.static_notes.iter().filter(|n| *n != "disabled").cloned().collect();
        if !notes.is_empty() {
            lines.push(format!("\n**Warnings:** {}", notes.join("; ")));
        }
    }
    if !seen.logs.is_empty() {
        lines.push(format!("\n**Recent log lines:**\n{}", literal_block(&seen.logs.join("\n"))));
    }
    lines.join("\n")
}

fn where_text(entry: &ServerEntry) -> String {
    let mut lines = Vec::new();
    match &entry.transport {
        Transport::Stdio { command, args, env, env_file } => {
            let mut words = vec![shell_word(command)];
            words.extend(mask_args(args));
            lines.push(format!("**Command:** `{}`", redact(entry, &words.join(" "))));
            if !env.is_empty() {
                let keys: Vec<String> = env.keys().map(|k| format!("`{k}=[hidden]`")).collect();
                lines.push(format!("**Environment:** {}", keys.join(", ")));
            }
            if let Some(file) = env_file {
                lines.push(format!("**Environment file:** `{}`", file));
            }
        }
        Transport::Http { url, headers } => {
            lines.push(format!("**Web address:** `{}`", redact(entry, &clean_url(url))));
            if !headers.is_empty() {
                let keys: Vec<String> = headers.keys().map(|k| format!("`{k}: [hidden]`")).collect();
                lines.push(format!("**Headers:** {}", keys.join(", ")));
            }
        }
    }
    match &entry.source {
        Source::User => lines.push("**Saved in:** your user MCP settings".into()),
        Source::Project(dir) => lines.push(format!("**Saved in:** `{}`", dir.join(".mcp.json").display())),
    }
    lines.join("\n")
}

fn mask_args(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut hide_next = false;
    for arg in args {
        if hide_next {
            out.push("[hidden]".into());
            hide_next = false;
            continue;
        }
        if let Some((key, value)) = arg.split_once('=') {
            let flag = key.trim_start_matches('-');
            if secretish(flag) && !value.is_empty() {
                out.push(format!("{key}=[hidden]"));
                continue;
            }
        }
        let flag = arg.trim_start_matches('-');
        if secretish(flag) {
            hide_next = true;
        }
        out.push(shell_word(arg));
    }
    out
}

fn clean_url(raw: &str) -> String {
    let Ok(mut url) = Url::parse(raw) else {
        return raw.to_string();
    };
    if !url.username().is_empty() {
        let _ = url.set_username("hidden");
    }
    if url.password().is_some() {
        let _ = url.set_password(Some("hidden"));
    }
    if url.query().is_some() {
        let query: Vec<(String, String)> =
            url.query_pairs().map(|(k, _)| (k.into_owned(), "[hidden]".into())).collect();
        url.set_query(None);
        {
            let mut pairs = url.query_pairs_mut();
            for (key, value) in query {
                pairs.append_pair(&key, &value);
            }
        }
    }
    url.to_string().replace("%5Bhidden%5D", "[hidden]")
}

fn raw_summary(_name: &str, entry: &Value) -> String {
    if let Some(url) = entry.get("url").and_then(Value::as_str) {
        let mut text = format!("web address `{}`", clean_url(url));
        if entry.get("headers").and_then(Value::as_object).is_some_and(|h| !h.is_empty()) {
            text.push_str(", with headers hidden");
        }
        return format!("uses the {text}");
    }
    let command = entry.get("command").and_then(Value::as_str).unwrap_or("command");
    let args: Vec<String> = entry
        .get("args")
        .and_then(Value::as_array)
        .map(|args| args.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    let mut words = vec![shell_word(command)];
    words.extend(mask_args(&args));
    let mut text = format!("runs the command `{}`", words.join(" "));
    if entry.get("env").and_then(Value::as_object).is_some_and(|e| !e.is_empty()) {
        text.push_str(", with environment values hidden");
    }
    text
}

fn cached_tools(entry: &ServerEntry, cache: &CacheFacts) -> Option<Vec<CachedTool>> {
    cache.cache.get(&entry.name, &toolcache::identity(entry)).cloned()
}

fn cache_hit(entry: &ServerEntry, cache: &CacheFacts) -> Option<(usize, u64)> {
    cache
        .cache
        .get_timed(&entry.name, &toolcache::identity(entry))
        .map(|(tools, checked_at)| (tools.len(), if checked_at == 0 { cache.mtime } else { checked_at }))
}

fn load_cache(home: &Path) -> CacheFacts {
    let path = home.join("mcp-tools-cache.json");
    let mtime = std::fs::metadata(&path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    CacheFacts { cache: ToolCache::load(&path), mtime }
}

fn load_statuses(home: &Path) -> StatusFile {
    std::fs::read_to_string(status_path(home))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save_statuses(home: &Path, statuses: &StatusFile) {
    let path = status_path(home);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(text) = serde_json::to_string_pretty(statuses) {
        let _ = std::fs::write(path, text + "\n");
    }
}

fn upsert_status(entry: &ServerEntry, ok: bool, tools: usize, error: String, logs: Vec<String>) {
    let Ok(home) = crate::gray_home() else {
        return;
    };
    let _write = STATUS_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let mut statuses = load_statuses(&home);
    statuses.servers.insert(
        entry.name.clone(),
        ServerStatus { identity: toolcache::identity(entry), ok, tools, error, logs, checked_at: now_secs() },
    );
    save_statuses(&home, &statuses);
}

pub(crate) fn record_reached(entry: &ServerEntry, tools: usize) {
    upsert_status(entry, true, tools, String::new(), Vec::new());
}

pub(crate) fn record_failed(entry: &ServerEntry, error: &str, logs: Vec<String>) {
    let (error, logs) = clean_failure(entry, error, logs);
    upsert_status(entry, false, 0, error, logs);
}

fn clean_failure(entry: &ServerEntry, error: &str, logs: Vec<String>) -> (String, Vec<String>) {
    let error = redact(entry, &clean_visible(error).chars().take(1200).collect::<String>());
    let logs: Vec<String> = logs
        .into_iter()
        .map(|line| redact(entry, &clean_visible(&line).chars().take(500).collect::<String>()))
        .filter(|line| !line.trim().is_empty())
        .rev()
        .take(5)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    (error, logs)
}

fn redact(entry: &ServerEntry, raw: &str) -> String {
    let mut out = raw.to_string();
    for secret in hidden_values(entry) {
        if !secret.is_empty() {
            out = out.replace(&secret, "[hidden]");
        }
    }
    out
}

fn hidden_values(entry: &ServerEntry) -> Vec<String> {
    let mut out = Vec::new();
    match &entry.transport {
        Transport::Stdio { args, env, env_file, .. } => {
            out.extend(env.values().filter(|value| !value.is_empty()).cloned());
            if let Some(file) = env_file {
                out.extend(env_file_secrets(file));
            }
            let mut hide_next = false;
            for arg in args {
                if hide_next {
                    out.push(arg.clone());
                    hide_next = false;
                    continue;
                }
                if let Some((key, value)) = arg.split_once('=') {
                    if secretish(key.trim_start_matches('-')) {
                        out.push(value.to_string());
                    }
                } else if secretish(arg.trim_start_matches('-')) {
                    hide_next = true;
                }
            }
        }
        Transport::Http { url, headers } => {
            out.extend(headers.values().cloned());
            if let Ok(parsed) = Url::parse(url) {
                if !parsed.username().is_empty() {
                    out.push(parsed.username().to_string());
                }
                if let Some(password) = parsed.password() {
                    out.push(password.to_string());
                }
                out.extend(parsed.query_pairs().map(|(_, v)| v.into_owned()));
            }
        }
    }
    out.sort_by_key(|v| std::cmp::Reverse(v.len()));
    out.dedup();
    out
}

fn env_file_secrets(path: &str) -> Vec<String> {
    let path = crate::config::expand_home(path);
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            let line = trimmed.strip_prefix("export ").unwrap_or(trimmed);
            let (_key, value) = line.split_once('=')?;
            Some(value.trim().to_string()).filter(|value| !value.is_empty())
        })
        .collect()
}

fn secretish(raw: &str) -> bool {
    let key = raw.to_ascii_lowercase();
    ["key", "token", "secret", "password", "authorization", "auth", "cookie", "credential"]
        .iter()
        .any(|word| key.contains(word))
}

fn static_failure(notes: &[String]) -> String {
    for note in notes {
        if let Some(command) = note.strip_prefix("command not found: ") {
            return format!("command `{command}` was not found");
        }
    }
    notes.first().cloned().unwrap_or_else(|| "it could not be checked".into())
}

fn plain_failure(entry: &ServerEntry, error: &str) -> String {
    let lower = error.to_ascii_lowercase();
    if lower.contains("unauthorized")
        || lower.contains("authentication")
        || lower.contains("sign in")
        || lower.contains("sign-in")
        || lower.contains("oauth")
        || lower.contains("401")
    {
        return "Sign-in needed".into();
    }
    if lower.contains("did not answer") || lower.contains("timed out") || lower.contains("timeout") {
        let first = error.lines().next().unwrap_or(error).trim();
        if first.starts_with("did not answer") {
            return format!("Did not answer within {}", first.trim_start_matches("did not answer within "));
        }
        return "Took too long to answer".into();
    }
    if (lower.contains("command not found")
        || (lower.contains("no such file or directory") && lower.contains("spawning")))
        && let Transport::Stdio { command, .. } = &entry.transport
    {
        return format!("Could not start: command `{command}` was not found");
    }
    let first = error.lines().next().unwrap_or(error).trim();
    let first = if first.is_empty() { "the server did not answer" } else { first };
    format!("Could not start: {}", short(first, 160))
}

fn first_sentence(raw: &str) -> String {
    let clean = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.is_empty() {
        return String::new();
    }
    let mut end = clean.len();
    let mut chars = clean.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if matches!(c, '.' | '!' | '?') && chars.peek().is_none_or(|(_, n)| n.is_whitespace()) {
            end = i + c.len_utf8();
            break;
        }
    }
    short(&clean[..end], 160)
}

fn short(raw: &str, most: usize) -> String {
    if raw.chars().count() <= most {
        return raw.to_string();
    }
    format!("{}\u{2026}", raw.chars().take(most).collect::<String>().trim_end())
}

fn clean_visible(raw: &str) -> String {
    raw.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect()
}

fn literal_block(raw: &str) -> String {
    let longest = raw.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}text\n{}\n{fence}", clean_visible(raw))
}

fn tool_count(n: usize) -> String {
    if n == 1 { "1 tool".into() } else { format!("{n} tools") }
}

fn sentence(home: &Path, e: &anyhow::Error) -> String {
    let said = short(&e.to_string().replace(&home.display().to_string(), "~/.gray").replace('`', ""), 400);
    let mut letters = said.chars();
    let first = letters.next().map(|c| c.to_ascii_uppercase()).into_iter();
    let mut said: String = first.chain(letters).collect();
    if !said.ends_with(['.', '!', '?', '\u{2026}']) {
        said.push('.');
    }
    said
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

fn ago(ts: u64, now: u64) -> String {
    if ts == 0 {
        return "never".into();
    }
    match now.saturating_sub(ts) / 60 {
        0 => "just now".into(),
        1 => "1 minute ago".into(),
        n @ 2..=59 => format!("{n} minutes ago"),
        60..=119 => "1 hour ago".into(),
        n @ 120..=1439 => format!("{} hours ago", n / 60),
        1440..=2879 => "1 day ago".into(),
        n => format!("{} days ago", n / 1440),
    }
}

fn note_path(home: &Path) -> PathBuf {
    home.join("mcp").join("ui-note.json")
}

fn pending_path(home: &Path) -> PathBuf {
    home.join("mcp").join("add-pending.json")
}

fn status_path(home: &Path) -> PathBuf {
    home.join("mcp").join("status.json")
}

pub(crate) fn reload_request_path(home: &Path) -> PathBuf {
    home.join("mcp").join("reload-request.json")
}

pub(crate) fn reload_done_path(home: &Path) -> PathBuf {
    home.join("mcp").join("reload-done.json")
}

fn request_reload(home: &Path) -> anyhow::Result<String> {
    let id = format!("{}-{}", now_secs(), std::process::id());
    let path = reload_request_path(home);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, serde_json::to_string(&json!({"id": id, "at": now_secs()}))?)?;
    Ok(id)
}

pub(crate) fn take_reload_request(home: &Path) -> Option<String> {
    let path = reload_request_path(home);
    let raw = std::fs::read_to_string(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    serde_json::from_str::<Value>(&raw)
        .ok()
        .and_then(|v| v.get("id").and_then(Value::as_str).map(str::to_string))
        .or(Some("reload".into()))
}

pub(crate) fn finish_reload(home: &Path, id: &str) {
    let path = reload_done_path(home);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, serde_json::to_string(&json!({"id": id, "at": now_secs()})).unwrap_or_default());
}

fn reload_done(home: &Path, id: &str) -> bool {
    let Ok(raw) = std::fs::read_to_string(reload_done_path(home)) else {
        return false;
    };
    serde_json::from_str::<Value>(&raw).ok().and_then(|v| v.get("id").and_then(Value::as_str).map(str::to_string))
        == Some(id.to_string())
}

fn save_ui_note(home: &Path, text: &str) {
    let payload = json!({"ts": now_secs(), "text": text});
    if let Ok(bytes) = serde_json::to_vec(&payload) {
        let _ = write_private(&note_path(home), &bytes);
    }
}

fn note_section(home: &Path) -> Vec<Value> {
    let note = load_ui_note(home);
    note.map(|text| json!({"id": "note", "rows": [{"id": "note", "title": text}]})).into_iter().collect()
}

fn load_ui_note(home: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(note_path(home)).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let ts = v.get("ts")?.as_u64()?;
    if now_secs().saturating_sub(ts) > NOTE_TTL_SECS {
        return None;
    }
    v.get("text")?.as_str().map(str::to_string)
}

fn write_private(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn copy_to_clipboard(text: &str) -> bool {
    let candidates: &[(&str, &[&str])] = &[
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--input"]),
        ("pbcopy", &[]),
    ];
    for (bin, args) in candidates {
        if let Ok(mut child) =
            Command::new(bin).args(*args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            if child.wait().is_ok_and(|s| s.success()) {
                return true;
            }
        }
    }
    false
}
