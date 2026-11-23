//! The saved state (state.json): presets, profiles, settings; and private files.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::*;

pub type Preset = BTreeMap<String, String>;
/// A model's presets by name.
pub type Named = BTreeMap<String, Preset>;

pub const STATE_VERSION: u32 = 2;

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct State {
    /// 2 = named presets; missing (1) = one flat preset per model, read as "default"
    #[serde(default)]
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install: Option<String>,
    /// model path -> preset name -> values that differ from the defaults
    #[serde(default, deserialize_with = "named_presets")]
    pub presets: BTreeMap<String, Named>,
    /// model path -> name of the preset in use (missing = the first one)
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub preset_sel: BTreeMap<String, String>,
    /// model path -> stamp() of the last server start
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub last_used: BTreeMap<String, String>,
    /// extra folders scanned for GGUF files
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_dirs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_model: Option<String>,
    /// multi-model profiles (llama-server router mode) by name
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub routers: BTreeMap<String, crate::router::Profile>,
    /// news screen: unix time of the last visit (newer items are marked), the RSS/Atom feeds
    /// (None = the defaults)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub news_seen: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feeds: Option<Vec<String>>,
}

pub const DEFAULT_PRESET: &str = "default";

/// Reads both layouts: {model: {name: {k: v}}} and the old flat {model: {k: v}}.
fn named_presets<'de, D: serde::Deserializer<'de>>(d: D) -> Result<BTreeMap<String, Named>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Entry {
        Named(Named),
        Flat(Preset),
    }
    let raw: BTreeMap<String, Entry> = Deserialize::deserialize(d)?;
    Ok(raw
        .into_iter()
        .map(|(model, e)| match e {
            Entry::Named(n) => (model, n),
            Entry::Flat(p) => (model, Named::from([(DEFAULT_PRESET.to_string(), p)])),
        })
        .collect())
}

pub fn load_state() -> (State, Option<String>) {
    load_state_at(&BASE.join("state.json"))
}

pub fn save_state(state: &State) -> Result<(), String> {
    #[cfg(test)]
    if !crate::fake::persist() {
        return Ok(()); // the screens' tests keep the state in memory: see `fake::disk`
    }
    save_state_at(state, &BASE.join("state.json"))
}

/// The state in `path`, or the defaults on the first run. A file that can't be read is moved
/// aside to <path>.bad (the next save would overwrite it) and the message says so.
pub fn load_state_at(path: &Path) -> (State, Option<String>) {
    if !path.exists() {
        return (State::default(), None);
    }
    let read = fs::read_to_string(path).map_err(|e| e.to_string());
    match read.and_then(|text| serde_json::from_str(&text).map_err(|e| e.to_string())) {
        Ok(state) => (state, None),
        Err(e) => {
            let bad = path.with_extension("json.bad");
            let _ = fs::rename(path, &bad);
            let msg = trf!(
                "state.json unreadable ({e}): moved to {}, starting again from the defaults",
                "state.json illeggibile ({e}): spostato in {}, riparto dai default",
                bad.display()
            );
            (State::default(), Some(msg))
        }
    }
}

/// Write the state through a temporary file renamed over `path`: a crash or a full disk halfway
/// leaves the previous file whole instead of a truncated one. Private: presets hold API keys.
pub fn save_state_at(state: &State, path: &Path) -> Result<(), String> {
    let tmp = path.with_extension("json.tmp");
    let err = |e: String| trf!("can't save {}: {e}", "impossibile salvare {}: {e}", path.display());
    let json = serde_json::to_string_pretty(&State { version: STATE_VERSION, ..state.clone() })
        .map_err(|e| err(e.to_string()))?;
    write_private(&tmp, &json).and_then(|()| fs::rename(&tmp, path)).map_err(|e| err(e.to_string()))
}

/// Write a file only its owner can read (unix: mode 600), for anything holding an API key.
/// Windows: left to the folder's permissions (the user profile is private by default).
pub fn write_private(path: &Path, text: &str) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600); // a new file is private from the start
    let mut file = options.open(path)?;
    #[cfg(unix)]
    {
        // an existing file keeps its old mode on open: set it before writing the secret
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(text.as_bytes())
}
