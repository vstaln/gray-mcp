use std::io::{BufRead, IsTerminal, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::bots::{cli, deliver, mine, models, page, tools};

pub const NAME: &str = "bots";

const COMPLETION: &[(&str, &str)] = &[
    ("list", "every bot of another app and how it is connected"),
    ("connect", "connect a bot in one step"),
    ("test", "test whether Gray and a bot reach each other"),
    ("send", "send a message to a bot"),
    ("approvals", "what is waiting for your approval"),
    ("start", "let bots of other apps reach Gray"),
    ("stop", "stop bots of other apps from reaching Gray"),
];

pub fn manifest() -> Value {
    json!({
        "name": NAME,
        "version": env!("CARGO_PKG_VERSION"),
        "protocol": crate::PROTOCOL,
        "tools": [],
        "description": "bots of your own that work by themselves, and bots of other apps, on one page",
        "commands": ["/bots"],
        "completion": COMPLETION
            .iter()
            .map(|(arg, description)| json!({"arg": arg, "description": description}))
            .collect::<Vec<_>>(),
        "capabilities": ["provider.credentials"],
        "providers": [models::declared()],
        "hooks": ["agent/before_start"],
        "pages": [page::declared()],
    })
}

pub fn main() -> anyhow::Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "manifest") {
        println!("{}", manifest());
        return Ok(());
    }
    let rt = tokio::runtime::Runtime::new()?;
    if crate::is_sidecar_invocation(&args, std::io::stdin().is_terminal()) {
        rt.block_on(serve());
        rt.shutdown_timeout(Duration::from_millis(800));
        return Ok(());
    }
    if args.first().is_none_or(|a| a != NAME) {
        args.insert(0, NAME.into());
    }
    rt.block_on(crate::cli::run(args))
}

fn write(out: &Mutex<std::io::Stdout>, frame: &Value) {
    let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
    if let Err(e) = writeln!(out, "{frame}").and_then(|()| out.flush())
        && e.kind() != std::io::ErrorKind::BrokenPipe
    {
        log::warn!("stdout write failed: {e}");
    }
}

async fn serve() {
    let (tx, mut frames) = mpsc::unbounded_channel::<Value>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok).filter(|l| !l.trim().is_empty()) {
            let sent = match serde_json::from_str(&line) {
                Ok(frame) => tx.send(frame).is_ok(),
                Err(e) => {
                    log::warn!("skipping non-JSON frame: {e}");
                    true
                }
            };
            if !sent {
                break;
            }
        }
    });
    let out = Arc::new(Mutex::new(std::io::stdout()));
    while let Some(frame) = frames.recv().await {
        if frame["method"] == "plugin/shutdown" {
            break;
        }
        let out = out.clone();
        tokio::spawn(async move {
            let Some(method) = frame["method"].as_str() else { return };
            let said = answer(method, &frame["params"]).await;
            let Some(id) = frame.get("id") else { return };
            let reply = match said {
                Some(result) => json!({"id": id, "result": result}),
                None => {
                    json!({"id": id, "error": {"code": -32601, "message": format!("method not found: {method}")}})
                }
            };
            write(&out, &reply);
        });
    }
}

async fn answer(method: &str, params: &Value) -> Option<Value> {
    let session = params["session"]["id"].as_str();
    Some(match method {
        "plugin/init" => json!({}),
        "plugin/manifest" => manifest(),
        "plugin/tools" => {
            let mut all = tools::defs();
            all.extend(mine::tools::defs());
            json!({"tools": all})
        }
        "tool/call" => {
            let name = params["name"].as_str().unwrap_or_default();
            let args = params.get("args").cloned().unwrap_or_else(|| json!({}));
            match tools::call(name, &args, session).await {
                Some(out) => out,
                None => own(name, args, session).await.unwrap_or_else(
                    || json!({"content": format!("There is no tool called {name}."), "is_error": true}),
                ),
            }
        }
        "agent/before_start" => {
            let (home, session) = (crate::gray_home().ok(), session.unwrap_or_default().to_string());
            let said = tokio::task::spawn_blocking(move || {
                let home = home?;
                Some((mine::keep::brief(&home, &session)?, mine::wait::told(&home, &session)))
            });
            let (brief, waits) = said.await.ok().flatten().unzip();
            let rules = brief.as_ref().and_then(|_| deliver::asked_rules());
            let text: Vec<String> = brief.into_iter().chain(rules).chain(waits.flatten()).collect();
            json!({"text": text.join("\n\n")})
        }
        "command/run" => {
            let argv = params["argv"].as_array().into_iter().flatten();
            let argv: Vec<String> = argv.filter_map(Value::as_str).map(str::to_string).collect();
            json!({"text": cli::run_slash(&argv).await})
        }
        _ if method.starts_with("provider/") => models::handle(method, params)
            .await
            .unwrap_or_else(|e| json!({"error": {"code": "unavailable", "message": e.to_string()}})),
        _ => return None,
    })
}

async fn own(name: &str, args: Value, session: Option<&str>) -> Option<Value> {
    let (name, session, home) = (name.to_string(), session.map(str::to_string), crate::gray_home().ok()?);
    let call = move || mine::tools::call(&home, &name, &args, session.as_deref());
    tokio::task::spawn_blocking(call).await.ok().flatten()
}
