//! Local GGUF models: where they are (Corral's folders, extra folders, the llama.cpp / Hugging Face
//! caches, LM Studio), deleting them, checking Hugging Face for a newer file, preset export/import
//! and orphaned presets. Pure logic (blocking: run network and hashing in a thread).

use std::collections::HashSet;
use std::env;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::preset::{self, FIELDS, RE_SPLIT};
use crate::{common::*, hub};

pub mod disk;
pub mod draft;

pub struct Local {
    pub path: PathBuf,
    pub source: &'static str,
    /// where it sits, for display ("org/repo", a folder)
    pub folder: String,
    pub size: u64,
    /// Corral's own folders and the ones the user added: files we may delete
    pub managed: bool,
}

fn cache_home() -> PathBuf {
    env_dir("XDG_CACHE_HOME").unwrap_or_else(|| home().join(".cache"))
}

fn env_dir(k: &str) -> Option<PathBuf> {
    env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// huggingface_hub's home ($HF_HOME, else ~/.cache/huggingface): the token and the hub cache.
pub fn hf_home() -> PathBuf {
    env_dir("HF_HOME").unwrap_or_else(|| cache_home().join("huggingface"))
}

/// Hugging Face hub cache, the way huggingface_hub (and llama.cpp's -hf since late 2025) find it.
pub fn hf_cache() -> PathBuf {
    env_dir("HF_HUB_CACHE").or_else(|| env_dir("HUGGINGFACE_HUB_CACHE")).unwrap_or_else(|| hf_home().join("hub"))
}

/// llama.cpp's own cache ($LLAMA_CACHE; older -hf downloads went to the platform cache dir).
pub fn llama_cache() -> PathBuf {
    if let Some(p) = env::var_os("LLAMA_CACHE").filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    if cfg!(windows) {
        env::var_os("LOCALAPPDATA")
            .map_or_else(|| home().join("AppData").join("Local"), PathBuf::from)
            .join("llama.cpp")
    } else if cfg!(target_os = "macos") {
        home().join("Library").join("Caches").join("llama.cpp")
    } else {
        cache_home().join("llama.cpp")
    }
}

/// (source label, folder, managed) in scan order: a file found twice keeps the first source.
pub fn sources(state: &State) -> Vec<(&'static str, PathBuf, bool)> {
    let mut v: Vec<_> = preset::model_dirs().into_iter().map(|d| ("corral", d, true)).collect();
    v.extend(state.model_dirs.iter().map(|d| (tr!("folder", "cartella"), expand(d), true)));
    v.push(("llama.cpp", llama_cache(), false));
    v.push(("HF cache", hf_cache(), false));
    v.push(("LM Studio", home().join(".lmstudio").join("models"), false));
    v.push(("LM Studio", home().join(".cache").join("lm-studio").join("models"), false));
    v
}

/// A model file a scan shows: not an mmproj, and the first part of a split model.
pub fn is_main(p: &Path) -> bool {
    let name = fname(&ps(p)).to_lowercase();
    !name.contains("mmproj") && RE_SPLIT.captures(&name).is_none_or(|m| &m[1] == "00001")
}

/// The main GGUF files under `root` (see `is_main`), sorted: the one walk every scan makes.
pub fn main_ggufs(root: &Path) -> Vec<PathBuf> {
    let mut found = vec![];
    preset::walk(root, &mut found);
    found.retain(|p| is_main(p));
    found.sort();
    found
}

/// Every main GGUF in every source of the state (Corral's folders, the added ones, the llama.cpp
/// and Hugging Face caches, LM Studio).
pub fn scan(state: &State) -> Vec<Local> {
    scan_sources(&sources(state))
}

/// `scan` over the given sources (as `sources` lists them); a file reached twice (the HF cache
/// links snapshots to blobs) is listed once, under the first source.
pub fn scan_sources(sources: &[(&'static str, PathBuf, bool)]) -> Vec<Local> {
    let mut out = vec![];
    let mut seen = HashSet::new();
    for (source, root, managed) in sources {
        for p in main_ggufs(root) {
            if !seen.insert(fs::canonicalize(&p).unwrap_or_else(|_| p.clone())) {
                continue;
            }
            let folder = folder_label(root, &p);
            out.push(Local { size: preset::model_size(&p), folder, path: p, source, managed: *managed });
        }
    }
    out
}

/// Every model the Models screen shows, as paths: what the pickers (router profile, agent recipes,
/// draft model, LoRA) offer.
pub fn all_paths(state: &State) -> Vec<PathBuf> {
    scan(state).into_iter().map(|m| m.path).collect()
}

/// "org/repo" for repo-shaped folders (models--org--repo, org__repo), else the folder under the root.
fn folder_label(root: &Path, p: &Path) -> String {
    let rel = p.parent().and_then(|d| d.strip_prefix(root).ok()).map(ps).unwrap_or_default();
    let first = rel.split(['/', '\\']).next().unwrap_or("");
    if let Some(r) = first.strip_prefix("models--") {
        return r.replacen("--", "/", 1);
    }
    if root == hub::models_dir()
        && let Some((org, name)) = first.split_once("__")
    {
        return format!("{org}/{name}");
    }
    if rel.is_empty() { short(&ps(root)) } else { rel }
}

/// All the files of a model: the parts of a split GGUF, else just the file.
pub fn parts(p: &Path) -> Vec<PathBuf> {
    let name = fname(&ps(p)).to_string();
    if !RE_SPLIT.is_match(&name) {
        return vec![p.to_path_buf()];
    }
    let stem = RE_SPLIT.replace(&name, "").into_owned();
    let dir = p.parent().unwrap_or(Path::new("."));
    let mut v: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|f| {
            let n = fname(&ps(f)).to_string();
            RE_SPLIT.is_match(&n) && RE_SPLIT.replace(&n, "") == stem
        })
        .collect();
    v.sort();
    v
}

/// Flags of llama-server (and keys of a router's INI, the same without dashes) whose value is a
/// model file; a LoRA can carry ":scale" and come in a comma-separated list.
const MODEL_FLAGS: &[&str] =
    &["m", "model", "mm", "mmproj", "md", "model-draft", "spec-draft-model", "lora", "lora-scaled"];

/// The model files a command line names, the models of its router INI (--models-preset) included.
/// A flag's value is the next word or follows "=" (`--model=/m/x.gguf`); only the LoRA flags take
/// a comma-separated list (a comma is a legal character of any other file name).
pub fn files_of(cmd: &[String]) -> Vec<PathBuf> {
    let mut out = vec![];
    let mut add = |key: &str, v: &str| {
        if !MODEL_FLAGS.contains(&key) {
            return;
        }
        let lora = key.starts_with("lora");
        let items: Vec<&str> = if lora { v.split(',').collect() } else { vec![v] };
        for item in items.into_iter().map(str::trim).filter(|s| !s.is_empty()) {
            let file = match item.rsplit_once(':') {
                Some((f, scale)) if lora && scale.parse::<f64>().is_ok() => f,
                _ => item,
            };
            out.push(PathBuf::from(file));
        }
    };
    for (i, arg) in cmd.iter().enumerate() {
        if !arg.starts_with('-') {
            continue;
        }
        let (key, value) = match arg.split_once('=') {
            Some((k, v)) => (k.trim_start_matches('-'), Some(v)),
            None => (arg.trim_start_matches('-'), cmd.get(i + 1).map(String::as_str)),
        };
        let Some(value) = value else { continue };
        if key == "models-preset" {
            for line in fs::read_to_string(value).unwrap_or_default().lines() {
                if let Some((k, v)) = line.split_once('=') {
                    add(k.trim(), v.trim());
                }
            }
        } else {
            add(key, value);
        }
    }
    out
}

/// A running server uses `model` (any of its parts): as its model, mmproj, draft or LoRA, or as a
/// model of a router's INI, or among `served`, the models a router serves that its command line
/// doesn't name. Deleting or replacing it now fails on Windows and pulls the file from under the
/// server elsewhere.
pub fn in_use_with(model: &Path, running_cmds: &[Vec<String>], served: &[PathBuf]) -> bool {
    let mine: HashSet<PathBuf> = parts(model).iter().chain([&model.to_path_buf()]).map(|p| path_key(p)).collect();
    running_cmds.iter().flat_map(|c| files_of(c)).chain(served.iter().cloned()).any(|f| mine.contains(&path_key(&f)))
}

// -- favorites, tags, search ---------------------------------------------------------------------

pub fn is_favorite(state: &State, model: &Path) -> bool {
    state.favorites.contains(&ps(model))
}

/// Star or unstar `model`; true = it is a favorite now. The caller saves the state.
pub fn toggle_favorite(state: &mut State, model: &Path) -> bool {
    let key = ps(model);
    let was = state.favorites.contains(&key);
    if was {
        state.favorites.retain(|f| *f != key);
    } else {
        state.favorites.push(key);
    }
    !was
}

pub fn tags_of<'a>(state: &'a State, model: &Path) -> &'a [String] {
    state.tags.get(&ps(model)).map_or(&[], Vec::as_slice)
}

/// Set `model`'s tags from what the user typed (commas or spaces between them; a leading # is
/// dropped, the same tag once); none left = no tags. The caller saves the state.
pub fn set_tags(state: &mut State, model: &Path, text: &str) {
    let mut tags: Vec<String> = vec![];
    for t in text.split([',', ' ', ';']).map(|t| t.trim().trim_start_matches('#')).filter(|t| !t.is_empty()) {
        if !tags.iter().any(|x| x.eq_ignore_ascii_case(t)) {
            tags.push(t.to_string());
        }
    }
    if tags.is_empty() {
        state.tags.remove(&ps(model));
    } else {
        state.tags.insert(ps(model), tags);
    }
}

/// The list's filter: every word of `query` is in the model's file name, folder, source, quant or
/// one of its tags (case doesn't matter; "" = every model).
pub fn matches(state: &State, m: &Local, query: &str) -> bool {
    let name = fname(&ps(&m.path)).to_lowercase();
    let quant = hub::quant_of(&name).unwrap_or_default().to_lowercase();
    let mut hay = vec![name, m.folder.to_lowercase(), m.source.to_lowercase(), quant];
    hay.extend(tags_of(state, &m.path).iter().map(|t| t.to_lowercase()));
    query.to_lowercase().split_whitespace().all(|w| hay.iter().any(|h| h.contains(w.trim_start_matches('#'))))
}

/// The order the list shows `models` in: favorites first, otherwise as found; only the ones
/// matching `query`. Indexes into `models`.
pub fn listed(state: &State, models: &[Local], query: &str) -> Vec<usize> {
    let mut v: Vec<usize> = (0..models.len()).filter(|&i| matches(state, &models[i], query)).collect();
    v.sort_by_key(|&i| !is_favorite(state, &models[i].path)); // stable: the scan's order within each
    v
}

pub fn total_size(models: &[Local]) -> u64 {
    models.iter().map(|m| m.size).sum()
}

/// What deleting `model` removes: its files, plus the mmproj files next to it that no other model
/// in that folder and no other model's preset needs.
pub fn delete_plan(state: &State, model: &Path, all: &[Local]) -> Vec<PathBuf> {
    let dir = model.parent();
    let others_here = all.iter().any(|m| m.path != model && m.path.parent() == dir);
    let used_elsewhere = |mm: &Path| {
        state
            .presets
            .iter()
            .filter(|(k, _)| Path::new(k.as_str()) != model)
            .any(|(_, named)| named.values().any(|p| p.get("mmproj").is_some_and(|v| Path::new(v) == mm)))
    };
    let mut v = parts(model);
    if !others_here {
        v.extend(preset::mmprojs_near(model).into_iter().filter(|mm| !used_elsewhere(mm)));
    }
    v
}

/// Delete the files of `plan` and forget the model's presets / last use; an emptied repo folder
/// under models/ goes too.
pub fn delete(state: &mut State, model: &Path, plan: &[PathBuf]) -> Result<(), String> {
    for f in plan {
        fs::remove_file(f).map_err(|e| format!("{}: {e}", f.display()))?;
    }
    forget(state, &ps(model));
    if let Some(dir) = model.parent().filter(|d| d.starts_with(hub::models_dir()) && *d != hub::models_dir()) {
        let left: Vec<_> = fs::read_dir(dir).into_iter().flatten().flatten().collect();
        if left.iter().all(|e| e.file_name().to_string_lossy().starts_with('.')) {
            let _ = fs::remove_dir_all(dir);
        }
    }
    save_state(state)
}

fn forget(state: &mut State, model: &str) {
    state.presets.remove(model);
    state.preset_sel.remove(model);
    state.last_used.remove(model);
    state.favorites.retain(|f| f != model);
    state.tags.remove(model);
    if state.last_model.as_deref() == Some(model) {
        state.last_model = None;
    }
}

/// Models with saved presets / last use / a star / tags whose file is gone.
pub fn orphans(state: &State) -> Vec<String> {
    let keys = state.presets.keys().chain(state.last_used.keys()).chain(state.preset_sel.keys());
    let keys = keys.chain(&state.favorites).chain(state.tags.keys());
    let mut v: Vec<String> = keys.filter(|k| !Path::new(k.as_str()).exists()).cloned().collect();
    v.sort();
    v.dedup();
    v
}

pub fn drop_orphans(state: &mut State) -> Result<usize, String> {
    let o = orphans(state);
    for m in &o {
        forget(state, m);
    }
    save_state(state).map(|()| o.len())
}

// -- updates ------------------------------------------------------------------------------

pub fn sha256_file(p: &Path) -> Result<String, String> {
    let mut f = File::open(p).map_err(|e| e.to_string())?;
    let mut h = Sha256::new();
    let mut buf = vec![0; 1 << 20];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(format!("{:x}", h.finalize()))
}

/// The Hugging Face repo a file under models/<org>__<name>/ came from, with its folder and repo path.
pub fn hf_origin(model: &Path) -> Option<(String, PathBuf, String)> {
    let rel = model.strip_prefix(hub::models_dir()).ok()?;
    let mut comps = rel.components();
    let dir = hub::models_dir().join(comps.next()?);
    let file = comps.map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/");
    Some((hub::origin(&dir)?.repo, dir, file))
}

pub enum Update {
    Same,
    /// files that differ (or vanished) on Hugging Face
    Changed(Vec<String>),
}

/// Compare `model` (all its parts) with the repo it was downloaded from: size first, then sha256
/// (the one saved at download; otherwise the local file is hashed once and the result saved).
/// Blocking: run it in a thread.
pub fn check_update(model: &Path) -> Result<(String, Update), String> {
    let (repo, dir, _) = hf_origin(model).ok_or(tr!(
        "not downloaded by Corral: I don't know which repo it comes from",
        "non scaricato da Corral: non so da quale repo viene"
    ))?;
    let remote = hub::remote_files(&repo)?;
    let mut o = hub::origin(&dir).unwrap_or_default();
    o.repo = repo.clone();
    let mut changed = vec![];
    for part in parts(model) {
        let Some((_, _, file)) = hf_origin(&part) else { continue };
        let Some((size, sha)) = remote.get(&file) else {
            changed.push(trf!("{file} (no longer in the repo)", "{file} (non più nel repo)"));
            continue;
        };
        let local = fs::metadata(&part).map_or(0, |m| m.len());
        if local != *size {
            changed.push(file);
            continue;
        }
        if sha.is_empty() {
            continue; // not an LFS file: the size is all we have
        }
        let mine = match o.sha256.get(&file) {
            Some(s) => s.clone(),
            None => {
                let s = sha256_file(&part)?;
                o.sha256.insert(file.clone(), s.clone());
                s
            }
        };
        if !mine.eq_ignore_ascii_case(sha) {
            changed.push(file);
        }
    }
    hub::save_origin(&dir, &o);
    Ok((repo, if changed.is_empty() { Update::Same } else { Update::Changed(changed) }))
}

// -- preset files -----------------------------------------------------------------------------

/// Write preset `name` of `model` (values that differ from the defaults) as JSON to `dest`.
/// Without the API key: an exported preset is made to be shared.
pub fn export_preset(state: &State, model: &Path, name: &str, dest: &Path) -> Result<(), String> {
    let mut values = state.presets.get(&ps(model)).and_then(|n| n.get(name)).cloned().unwrap_or_default();
    values.remove("api_key");
    let doc = serde_json::json!({
        "corral_preset": 1,
        "name": name,
        "model": fname(&ps(model)),
        "values": values,
    });
    fs::write(dest, serde_json::to_string_pretty(&doc).unwrap_or_default())
        .map_err(|e| format!("{}: {e}", dest.display()))
}

/// Default export file name: ~/<model alias>-<preset>.preset.json
pub fn export_path(model: &Path, name: &str) -> PathBuf {
    let clean = |s: &str| -> String {
        s.chars().map(|c| if c.is_alphanumeric() || "-_.".contains(c) { c } else { '_' }).collect()
    };
    home().join(format!("{}-{}.preset.json", clean(&preset::base_alias(model)), clean(name)))
}

/// A preset file's (name, values): Corral's export, or a bare {key: value} object. Unknown keys and
/// values llama-server would refuse are dropped. Returns also how many were dropped.
pub fn parse_preset(text: &str, fallback_name: &str) -> Result<(String, Preset, usize), String> {
    let v: serde_json::Value =
        serde_json::from_str(text).map_err(|e| trf!("invalid JSON: {e}", "JSON non valido: {e}"))?;
    let values = if v.get("values").is_some() { &v["values"] } else { &v };
    let obj = values
        .as_object()
        .ok_or(tr!("the file holds no object of parameters", "il file non contiene un oggetto di parametri"))?;
    let name = v["name"].as_str().filter(|n| !n.trim().is_empty()).unwrap_or(fallback_name).trim().to_string();
    let mut out = Preset::new();
    let mut dropped = 0;
    for (k, val) in obj {
        let s = match val {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Number(n) => n.to_string(),
            serde_json::Value::Bool(b) => (if *b { "on" } else { "off" }).into(),
            _ => String::new(),
        };
        if FIELDS.iter().any(|f| f.key == k) && preset::check(k, &s).is_ok() {
            out.insert(k.clone(), s);
        } else {
            dropped += 1;
        }
    }
    Ok((name, out, dropped))
}

/// Preset values that change more than how the model runs: arbitrary flags, who can reach the
/// server, its key, other computers, endpoints that let clients change the server (POST /props)
/// or read others' prompts (/slots) and its activity (/metrics). An imported preset shows them
/// before they're saved; the endpoints only when they turn on.
pub const SENSITIVE: &[&str] = &["extra", "host", "api_key", "rpc", "props", "slots", "metrics"];
/// The SENSITIVE switches: only "on" opens something.
const SENSITIVE_SWITCHES: &[&str] = &["props", "slots", "metrics"];

/// `value` of `key` must be shown and confirmed before an import saves it.
fn sensitive(key: &str, value: &str) -> bool {
    !value.is_empty()
        && (PATH_KEYS.contains(&key)
            || (SENSITIVE.contains(&key) && (!SENSITIVE_SWITCHES.contains(&key) || value == "on")))
}
/// Preset values that are files of this computer.
pub const PATH_KEYS: &[&str] = &["mmproj", "draft", "lora", "chat_template_file"];

/// A preset file read for import, not saved yet (see `read_import`).
#[derive(Debug, Default)]
pub struct Imported {
    /// free for this model ("name", else "name 2", …)
    pub name: String,
    pub values: Preset,
    /// values left out: unknown keys and values llama-server would refuse
    pub dropped: usize,
    /// (key, value) of the values to show and confirm: SENSITIVE keys and paths
    pub sensitive: Vec<(String, String)>,
    /// paths left out because they don't exist on this computer, as messages for the user
    pub missing: Vec<String>,
}

/// Read a preset file for `model` without saving anything: the UI shows `sensitive` and `missing`,
/// then `add_import` saves it once confirmed.
pub fn read_import(state: &State, model: &Path, file: &Path) -> Result<Imported, String> {
    let text = fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let stem = fname(&ps(file)).trim_end_matches(".json").trim_end_matches(".preset").to_string();
    let (name, mut values, dropped) = parse_preset(&text, &stem)?;
    let mut imp = Imported { name: unique(&name, &preset::preset_names(state, model)), dropped, ..Default::default() };
    for key in PATH_KEYS {
        if let Some(v) = values.get(*key).filter(|v| !v.is_empty() && !expand(v).exists()) {
            imp.missing.push(trf!(
                "{key}: {v} isn't on this computer: left out",
                "{key}: {v} non c'è su questo computer: tralasciato"
            ));
            values.remove(*key);
        }
    }
    imp.sensitive = values.iter().filter(|(k, v)| sensitive(k, v)).map(|(k, v)| (k.clone(), v.clone())).collect();
    imp.values = values;
    Ok(imp)
}

/// Save an import as a new preset of `model`. The model keeps running with the preset it had: an
/// imported one is used only once chosen. Writes state.json.
pub fn add_import(state: &mut State, model: &Path, imp: &Imported) -> Result<(), String> {
    let name = imp.name.trim();
    if name.is_empty() {
        return Err(tr!("the name can't be empty", "il nome non può essere vuoto").into());
    }
    if state.presets.get(&ps(model)).is_some_and(|n| n.contains_key(name)) {
        return Err(trf!("a preset \"{name}\" already exists", "esiste già un preset \"{name}\""));
    }
    // pin the current one: a new name could sort first and take over (and the virtual "default" of a
    // model with no saved preset would vanish)
    let current = preset::preset_name(state, model);
    let named = state.presets.entry(ps(model)).or_default();
    named.entry(current.clone()).or_default();
    named.insert(name.into(), imp.values.clone());
    preset::select_preset(state, model, &current);
    save_state(state)
}

/// Import a preset file for `model` as a new preset (name made unique), without selecting it and
/// without its sensitive values (see `SENSITIVE`; they count as dropped): what can't be shown and
/// confirmed isn't taken. The screens that confirm use `read_import` + `add_import`.
#[allow(dead_code)] // for a non-interactive import; the presets screen confirms instead
pub fn import_preset(state: &mut State, model: &Path, file: &Path) -> Result<(String, usize), String> {
    let mut imp = read_import(state, model, file)?;
    let before = imp.values.len();
    imp.values.retain(|k, v| PATH_KEYS.contains(&k.as_str()) || !sensitive(k, v));
    let dropped = imp.dropped + imp.missing.len() + before - imp.values.len();
    add_import(state, model, &imp)?;
    Ok((imp.name, dropped))
}

/// `name`, or "name 2", "name 3"… when taken.
pub fn unique(name: &str, taken: &[String]) -> String {
    let free = |n: &String| !taken.contains(n);
    std::iter::once(name.to_string()).chain((2..).map(|i| format!("{name} {i}"))).find(free).unwrap_or_default()
}

/// Short summary of a preset's changed values: "ctx=32768 ngl=all".
pub fn summary(values: &Preset) -> String {
    values.iter().filter(|(k, _)| *k != "api_key").map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(p: &str, folder: &str) -> Local {
        Local { path: PathBuf::from(p), source: "corral", folder: folder.into(), size: 1, managed: true }
    }

    #[test]
    fn favorites_tags_and_the_filter() {
        let mut s = State::default();
        let all = [
            local("/m/Qwen3-8B-Q4_K_M.gguf", "unsloth/Qwen3-8B-GGUF"),
            local("/m/gemma-3-12b-it-Q8_0.gguf", "ggml-org/gemma-3-12b-it-GGUF"),
            local("/m/Coder-30B-Q4_K_M.gguf", "bartowski/Coder"),
        ];
        assert_eq!(listed(&s, &all, ""), [0, 1, 2]);
        assert!(toggle_favorite(&mut s, &all[2].path));
        assert_eq!(listed(&s, &all, ""), [2, 0, 1], "favorites first, the rest as found");
        set_tags(&mut s, &all[1].path, "#vision, chat  vision;");
        assert_eq!(tags_of(&s, &all[1].path), ["vision", "chat"]);
        assert_eq!(listed(&s, &all, "VISION"), [1]);
        assert_eq!(listed(&s, &all, "q4_k_m"), [2, 0], "by quant");
        assert_eq!(listed(&s, &all, "unsloth 8b"), [0], "every word, folder too");
        assert_eq!(listed(&s, &all, "#chat"), [1]);
        assert!(listed(&s, &all, "nothing-like-it").is_empty());
        set_tags(&mut s, &all[1].path, " , ");
        assert!(s.tags.is_empty(), "no tags left: no entry");
        assert!(!toggle_favorite(&mut s, &all[2].path));
        assert!(s.favorites.is_empty());
    }

    #[test]
    fn a_deleted_model_loses_its_star_and_tags() {
        let mut s = State::default();
        let gone = Path::new("/nonexistent/corral-test/Gone-Q4_0.gguf");
        toggle_favorite(&mut s, gone);
        set_tags(&mut s, gone, "old");
        assert_eq!(orphans(&s), [ps(gone)]);
        forget(&mut s, &ps(gone));
        assert!(s.favorites.is_empty() && s.tags.is_empty() && orphans(&s).is_empty());
    }
}
