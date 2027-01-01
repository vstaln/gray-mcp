//! gray-mcp: MCP client and server for the gray agent harness.
//!
//! Client side: servers from `~/.gray/mcp.json` and `<cwd>/.mcp.json`
//! become gray tools named `mcp__<server>__<tool>`, published live over
//! plugin protocol 1.3. Server side: `gray mcp serve` is a stdio MCP server
//! exposing gray itself (`gray_prompt`, `gray_sessions`, `gray_session_read`).

use std::path::PathBuf;

pub mod bots;
pub mod cli;
pub mod client;
pub mod config;
pub mod consent;
pub mod convert;
pub mod doctor;
pub mod hub;
pub mod names;
pub mod server;
pub mod sidecar;
pub mod slim;
pub mod toolcache;

struct StderrLog;

impl log::Log for StderrLog {
    fn enabled(&self, meta: &log::Metadata) -> bool {
        meta.level() <= log::Level::Warn
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            eprintln!("{} {}", record.level(), record.args());
        }
    }

    fn flush(&self) {}
}

pub fn quiet_log() {
    static LOG: StderrLog = StderrLog;
    let _ = log::set_logger(&LOG);
    log::set_max_level(log::LevelFilter::Warn);
}

/// Manifest name: the host forwards `gray mcp ...` to this binary.
pub const PLUGIN_NAME: &str = "mcp";
/// Wire protocol version (1.3: live tools + media replies; implies 1.1).
pub const PROTOCOL: &str = "1.3";
/// Slash commands claimed in the TUI.
pub const COMMANDS: &[&str] = &["/mcp"];
/// Subcommands offered for shell/TUI completion, with the hint each shows.
pub const COMPLETION: &[(&str, &str)] = &[
    ("list", "list the configured mcp servers"),
    ("add", "add a server and its tools"),
    ("remove", "drop a server"),
    ("allow", "choose which server tools may run"),
    ("tools", "every tool the servers expose"),
    ("doctor", "why a server or tool is failing"),
    ("serve", "run gray itself as an mcp server"),
];

/// The `plugin/manifest` reply. Tools are deliberately empty: the live set
/// arrives through `plugin/tools`.
pub fn manifest() -> serde_json::Value {
    serde_json::json!({
        "name": PLUGIN_NAME,
        "version": env!("CARGO_PKG_VERSION"),
        "protocol": PROTOCOL,
        "tools": [],
        "description": "connect MCP servers and their tools",
        "commands": COMMANDS,
        "completion": COMPLETION
            .iter()
            .map(|(arg, description)| serde_json::json!({"arg": arg, "description": description}))
            .collect::<Vec<_>>(),
        "capabilities": ["host.ask"],
        "hooks": [],
    })
}

/// No arguments and a piped stdin means the host spawned us as a sidecar;
/// anything else is the `gray mcp …` CLI.
pub fn is_sidecar_invocation(args: &[String], stdin_is_tty: bool) -> bool {
    args.is_empty() && !stdin_is_tty
}

/// `~/.gray`, overridable with `GRAY_HOME` (same resolution as gray-recall).
pub fn gray_home() -> anyhow::Result<PathBuf> {
    gray_home_from(
        std::env::var_os("GRAY_HOME").map(|v| v.to_string_lossy().into_owned()),
        std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(|v| v.to_string_lossy().into_owned()),
    )
}

fn gray_home_from(gray_home: Option<String>, home: Option<String>) -> anyhow::Result<PathBuf> {
    gray_home
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| home.filter(|h| !h.is_empty()).map(|h| PathBuf::from(h).join(".gray")))
        .ok_or_else(|| anyhow::anyhow!("cannot resolve home: set GRAY_HOME or HOME/USERPROFILE"))
}

#[cfg(test)]
mod lib_tests;
