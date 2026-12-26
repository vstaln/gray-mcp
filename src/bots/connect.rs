use std::path::Path;

use crate::bots::presets::Preset;

pub struct Found {
    pub installed: bool,
    pub automatic: bool,
}

pub fn found(_home: &Path, preset: &Preset) -> Found {
    let installed = preset.program.as_deref().is_some_and(|p| on_path(p).is_some());
    Found { installed, automatic: installed && !preset.connect.is_empty() }
}

fn on_path(program: &str) -> Option<std::path::PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join(program)).find(|p| p.is_file())
}

pub fn connect(_home: &Path, _name: &str) -> anyhow::Result<String> {
    anyhow::bail!("Connecting with one click is not ready yet.")
}
