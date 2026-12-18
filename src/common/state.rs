//! The saved state (state.json): presets, profiles, settings; and private files.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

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
    /// local models list: the favorite models' paths (listed first)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub favorites: Vec<String>,
    /// model path -> the user's free-text tags (the list's / filter finds them)
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tags: BTreeMap<String, Vec<String>>,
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

/// Save the state, merged with what other Corral processes saved meanwhile (see `save_state_at`).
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
    let (state, problem) = read_state(path);
    remember(path, &state);
    (state, problem)
}

fn read_state(path: &Path) -> (State, Option<String>) {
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

// -- several processes, one state.json ----------------------------------------------------------
//
// TUIs, commands and services share the file. Each save is a 3-way merge under a lock file: what
// this process changed since it last read or wrote the file (its "seen" copy) goes over what is on
// disk now, entry by entry (a model's preset, a profile, a model's last use…), so two TUIs editing
// different presets both keep theirs; when both changed the same entry, the one saving wins.

/// The state as this process last read or wrote it, per file: the base of the merge.
static SEEN: Mutex<BTreeMap<PathBuf, Value>> = Mutex::new(BTreeMap::new());

fn remember(path: &Path, state: &State) {
    if let Ok(v) = serde_json::to_value(state) {
        lock(&SEEN).insert(path.to_path_buf(), v);
    }
}

/// How deep a field's maps merge entry by entry (0 = the whole value is one entry).
fn depth(field: &str) -> usize {
    match field {
        "presets" => 2, // model -> preset name
        "preset_sel" | "last_used" | "routers" | "tags" => 1,
        _ => 0,
    }
}

/// The 3-way merge of two states' JSON: `ours` (the saver's) and `disk` (saved meanwhile by
/// others) against `base` (what the saver had read). Fields the saver doesn't know (a newer
/// Corral's) stay as they are on disk.
pub fn merge_state_values(base: &Value, ours: &Value, disk: &Value) -> Value {
    let obj = |v: &Value| v.as_object().cloned().unwrap_or_default();
    let (b, o, d) = (obj(base), obj(ours), obj(disk));
    let mut out = Map::new();
    let keys: BTreeSet<&String> = b.keys().chain(o.keys()).chain(d.keys()).collect();
    for k in keys {
        let merged = if k == "model_dirs" || k == "favorites" {
            merge_list(b.get(k), o.get(k), d.get(k))
        } else {
            merge_entry(b.get(k), o.get(k), d.get(k), depth(k))
        };
        if let Some(v) = merged {
            out.insert(k.clone(), v);
        }
    }
    Value::Object(out)
}

/// One entry: a map `depth` levels deep merges key by key (missing = empty, emptied = gone);
/// a leaf is the saver's if it changed it, else the disk's (whose deletions count too).
fn merge_entry(b: Option<&Value>, o: Option<&Value>, d: Option<&Value>, depth: usize) -> Option<Value> {
    let leaf = || if o == b { d.cloned() } else { o.cloned() };
    if depth == 0 || o == b || d == b {
        return leaf();
    }
    let empty = Map::new();
    let map = |v: Option<&Value>| match v {
        None | Some(Value::Null) => Some(empty.clone()),
        Some(Value::Object(m)) => Some(m.clone()),
        Some(_) => None,
    };
    let (Some(bm), Some(om), Some(dm)) = (map(b), map(o), map(d)) else {
        return leaf(); // not a map after all: one entry
    };
    let keys: BTreeSet<&String> = bm.keys().chain(om.keys()).chain(dm.keys()).collect();
    let mut out = Map::new();
    for k in keys {
        if let Some(v) = merge_entry(bm.get(k), om.get(k), dm.get(k), depth - 1) {
            out.insert(k.clone(), v);
        }
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

/// A list kept as a set (the extra model folders, the favorites): the saver's, without what the disk dropped,
/// plus what the disk added.
fn merge_list(b: Option<&Value>, o: Option<&Value>, d: Option<&Value>) -> Option<Value> {
    if o == b || d == b {
        return if o == b { d.cloned() } else { o.cloned() };
    }
    let list = |v: Option<&Value>| v.and_then(Value::as_array).cloned().unwrap_or_default();
    let (bl, ol, dl) = (list(b), list(o), list(d));
    let mut out: Vec<Value> = ol.into_iter().filter(|v| dl.contains(v) || !bl.contains(v)).collect();
    for v in dl {
        if !bl.contains(&v) && !out.contains(&v) {
            out.push(v);
        }
    }
    (!out.is_empty()).then_some(Value::Array(out))
}

/// Write the state merged with the file's current content (see above) through a temporary file
/// of this process renamed over `path`: a crash or a full disk halfway leaves the previous file
/// whole, and two savers never share a temporary file. Private: presets hold API keys.
pub fn save_state_at(state: &State, path: &Path) -> Result<(), String> {
    let err = |e: String| trf!("can't save {}: {e}", "impossibile salvare {}: {e}", path.display());
    let ours_state = State { version: STATE_VERSION, ..state.clone() };
    let ours = serde_json::to_value(&ours_state).map_err(|e| err(e.to_string()))?;
    let _lock = StateLock::take(path);
    let base = lock(&SEEN).get(path).cloned();
    let merged = match (base, disk_value(path)) {
        (Some(base), Some(disk)) if disk != base => merge_state_values(&base, &ours, &disk),
        _ => ours.clone(), // nobody else saved since: ours as it is
    };
    let written: State = serde_json::from_value(merged.clone()).map_err(|e| err(e.to_string()))?;
    // the fields State doesn't know (a newer Corral's) go back as they were
    let mut out = serde_json::to_value(&written).map_err(|e| err(e.to_string()))?;
    if let (Some(out), Some(merged)) = (out.as_object_mut(), merged.as_object()) {
        for (k, v) in merged {
            if !KNOWN.contains(&k.as_str()) {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    let json = serde_json::to_string_pretty(&out).map_err(|e| err(e.to_string()))?;
    let tmp = temp_path(path);
    let wrote = write_private(&tmp, &json).and_then(|()| rename_over(&tmp, path));
    if let Err(e) = wrote {
        let _ = fs::remove_file(&tmp);
        return Err(err(e.to_string()));
    }
    // the caller's own state is the base of its next save: what it changes later is measured
    // from there, and what others saved and it never saw stays theirs
    remember(path, &ours_state);
    Ok(())
}

/// The fields of `State` (the others in the file belong to another version of Corral).
const KNOWN: [&str; 12] = [
    "version",
    "install",
    "presets",
    "preset_sel",
    "last_used",
    "model_dirs",
    "last_model",
    "routers",
    "news_seen",
    "feeds",
    "favorites",
    "tags",
];

/// What the file holds now, as `State` writes it plus the fields it doesn't know; None when
/// there's nothing readable (nothing to keep).
fn disk_value(path: &Path) -> Option<Value> {
    let text = fs::read_to_string(path).ok()?;
    let raw: Value = serde_json::from_str(&text).ok()?;
    let state: State = serde_json::from_value(raw.clone()).ok()?;
    let mut v = serde_json::to_value(&state).ok()?;
    if let (Some(v), Some(raw)) = (v.as_object_mut(), raw.as_object()) {
        for (k, x) in raw {
            if !KNOWN.contains(&k.as_str()) {
                v.insert(k.clone(), x.clone());
            }
        }
    }
    Some(v)
}

/// <path>.<pid>.<n>.tmp: this process's own, a new one for each save.
fn temp_path(path: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    path.with_extension(format!("json.{}.{n}.tmp", std::process::id()))
}

/// Windows refuses the rename for a moment while another program has the file open without
/// sharing it (an antivirus, a backup): a few tries.
fn rename_over(tmp: &Path, path: &Path) -> io::Result<()> {
    let mut tries = 0;
    loop {
        match fs::rename(tmp, path) {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied && tries < 10 => {
                tries += 1;
                thread::sleep(Duration::from_millis(20));
            }
            other => return other,
        }
    }
}

/// How long a save waits for another one to finish, and when a lock is left over from a process
/// that died: a save holds it for a few milliseconds.
const LOCK_WAIT: Duration = Duration::from_secs(2);
const LOCK_STALE: Duration = Duration::from_secs(10);

/// <path>.lock while a process reads, merges and writes the state (with its pid inside, for
/// whoever wonders whose it is). Not got within LOCK_WAIT: the save goes on without it, which
/// at worst loses the other's last change; the file stays whole either way.
struct StateLock(Option<PathBuf>);

impl StateLock {
    fn take(path: &Path) -> Self {
        let lock = path.with_extension("json.lock");
        let t0 = Instant::now();
        loop {
            match OpenOptions::new().write(true).create_new(true).open(&lock) {
                Ok(mut f) => {
                    // the pid and a number of this take: two locks never read the same (see `remove_stale`)
                    let _ = write!(f, "{} {}", std::process::id(), unique());
                    return Self(Some(lock));
                }
                // Windows: a lock being removed can't be created again for a moment (access denied)
                Err(e) if matches!(e.kind(), io::ErrorKind::AlreadyExists | io::ErrorKind::PermissionDenied) => {
                    let seen = fs::read_to_string(&lock).unwrap_or_default();
                    if lock_stale(&lock) {
                        remove_stale(&lock, &seen);
                        continue;
                    }
                    if t0.elapsed() >= LOCK_WAIT {
                        return Self(None);
                    }
                    thread::sleep(Duration::from_millis(15));
                }
                Err(_) => return Self(None), // no folder yet, read-only…: the write will say
            }
        }
    }
}

impl Drop for StateLock {
    fn drop(&mut self) {
        if let Some(p) = &self.0 {
            let _ = fs::remove_file(p);
        }
    }
}

/// A number no other call in this process gets (a counter and the clock).
pub(crate) fn unique() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    format!("{nanos}-{}", N.fetch_add(1, Ordering::Relaxed))
}

/// Remove the lock file `path` found stale with the content `seen`, and nothing newer: two
/// processes may find the same lock stale, and the slower one must not remove the lock the faster
/// one took meanwhile. The file is first moved aside, which only one of them can do; a lock that
/// isn't the stale one any more (someone else's new one) goes back where it was. Then the caller
/// tries to take the lock again.
pub(crate) fn remove_stale(path: &Path, seen: &str) {
    let aside = path.with_extension(format!("stale-{}-{}", std::process::id(), unique()));
    if fs::rename(path, &aside).is_err() {
        return; // gone already: someone else took it over
    }
    if fs::read_to_string(&aside).unwrap_or_default() != seen {
        // a fresh lock: back in its place, unless yet another one was taken there (then it's lost,
        // and its holder's save goes on as one without the lock would)
        let _ = fs::hard_link(&aside, path);
    }
    let _ = fs::remove_file(&aside);
}

fn lock_stale(lock: &Path) -> bool {
    let age = fs::metadata(lock).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
    age.is_some_and(|a| a >= LOCK_STALE)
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A folder of the test's own.
    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("corral-state-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn preset(k: &str, v: &str) -> Preset {
        Preset::from([(k.to_string(), v.to_string())])
    }

    /// What another process does: read the file, change it, write it (outside this one's memory).
    fn other_saves(path: &Path, change: impl FnOnce(&mut State)) {
        let mut s: State = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
        change(&mut s);
        fs::write(path, serde_json::to_string(&s).unwrap()).unwrap();
    }

    fn on_disk(path: &Path) -> State {
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn two_savers_keep_each_others_presets() {
        let d = dir("merge");
        let path = d.join("state.json");
        let mut first = State::default();
        first.presets.entry("/m/a.gguf".into()).or_default().insert("default".into(), preset("ctx", "4096"));
        first.presets.entry("/m/b.gguf".into()).or_default().insert("default".into(), preset("ctx", "8192"));
        save_state_at(&first, &path).unwrap();
        let (mut mine, _) = load_state_at(&path);

        // another TUI adds a preset to a.gguf, changes b's, adds a profile and a model folder
        other_saves(&path, |s| {
            s.presets.get_mut("/m/a.gguf").unwrap().insert("fast".into(), preset("ctx", "2048"));
            s.presets.get_mut("/m/b.gguf").unwrap().insert("default".into(), preset("ctx", "16384"));
            s.routers.insert("work".into(), crate::router::Profile::default());
            s.model_dirs.push("/theirs".into());
        });
        // this one adds another preset to a.gguf, changes b's too, and a folder of its own
        mine.presets.get_mut("/m/a.gguf").unwrap().insert("long".into(), preset("ctx", "32768"));
        mine.presets.get_mut("/m/b.gguf").unwrap().insert("default".into(), preset("ctx", "1024"));
        mine.model_dirs.push("/mine".into());
        save_state_at(&mine, &path).unwrap();

        let s = on_disk(&path);
        let a: Vec<&String> = s.presets["/m/a.gguf"].keys().collect();
        assert_eq!(a, ["default", "fast", "long"]); // different presets: both kept
        assert_eq!(s.presets["/m/b.gguf"]["default"]["ctx"], "1024"); // the same one: the saver wins
        assert!(s.routers.contains_key("work"));
        assert_eq!(s.model_dirs, ["/mine", "/theirs"]);
        assert_eq!(s.version, STATE_VERSION);

        // a later save of the same (stale) memory still keeps what the other saved
        save_state_at(&mine, &path).unwrap();
        assert!(on_disk(&path).presets["/m/a.gguf"].contains_key("fast"));
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn deletions_on_either_side() {
        let d = dir("delete");
        let path = d.join("state.json");
        let mut first = State::default();
        for m in ["/m/a.gguf", "/m/b.gguf", "/m/c.gguf"] {
            first.presets.entry(m.into()).or_default().insert("default".into(), preset("ctx", "4096"));
            first.last_used.insert(m.into(), "2026-12-18".into());
        }
        first.last_model = Some("/m/a.gguf".into());
        save_state_at(&first, &path).unwrap();
        let (mut mine, _) = load_state_at(&path);

        other_saves(&path, |s| {
            s.presets.remove("/m/a.gguf"); // they delete a, which this one didn't touch
            s.last_used.remove("/m/a.gguf");
            s.presets.get_mut("/m/c.gguf").unwrap().insert("default".into(), preset("ctx", "1")); // they edit c
            s.last_model = Some("/m/c.gguf".into());
        });
        mine.presets.remove("/m/b.gguf"); // this one deletes b, which they didn't touch
        mine.presets.remove("/m/c.gguf"); // and c, which they edited: the saver wins
        mine.last_used.clear();
        save_state_at(&mine, &path).unwrap();

        let s = on_disk(&path);
        assert!(s.presets.is_empty(), "{:?}", s.presets.keys().collect::<Vec<_>>());
        assert!(s.last_used.is_empty());
        assert_eq!(s.last_model.as_deref(), Some("/m/c.gguf")); // a field only they changed
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn merge_of_values() {
        let base = json!({"presets": {"m": {"default": {"ctx": "1"}}}, "feeds": ["a"]});
        let ours = json!({"presets": {"m": {"default": {"ctx": "2"}}}, "feeds": ["a", "b"]});
        let disk = json!({"presets": {"m": {"default": {"ctx": "1", "np": "4"}}}, "feeds": ["c"], "future": 7});
        let merged = merge_state_values(&base, &ours, &disk);
        // a preset is one entry (its values aren't mixed), a list too; unknown fields stay
        assert_eq!(merged, json!({"presets": {"m": {"default": {"ctx": "2"}}}, "feeds": ["a", "b"], "future": 7}));
        // a map emptied on one side and grown on the other: the other's new entries stay
        let base = json!({"last_used": {"a": "1"}});
        let ours = json!({});
        let disk = json!({"last_used": {"a": "1", "b": "2"}});
        assert_eq!(merge_state_values(&base, &ours, &disk), json!({"last_used": {"b": "2"}}));
    }

    #[test]
    fn favorites_and_tags_merge_per_model() {
        let base = json!({"favorites": ["/a"], "tags": {"/a": ["x"]}});
        let ours = json!({"favorites": ["/a", "/b"], "tags": {"/a": ["x"], "/b": ["mine"]}});
        let disk = json!({"favorites": ["/c"], "tags": {"/a": ["theirs"]}});
        // a favorite added on each side stays, one removed on disk goes; tags merge model by model
        assert_eq!(
            merge_state_values(&base, &ours, &disk),
            json!({"favorites": ["/b", "/c"], "tags": {"/a": ["theirs"], "/b": ["mine"]}})
        );
        let old: State = serde_json::from_str(r#"{"version": 2}"#).unwrap();
        assert!(old.favorites.is_empty() && old.tags.is_empty(), "a state from before has none");
    }

    #[test]
    fn unknown_fields_survive_a_save() {
        let d = dir("future");
        let path = d.join("state.json");
        fs::write(&path, r#"{"version": 2, "presets": {}, "from_the_future": {"x": 1}}"#).unwrap();
        let (mut s, problem) = load_state_at(&path);
        assert!(problem.is_none());
        s.last_model = Some("m".into());
        save_state_at(&s, &path).unwrap();
        let v: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!((v["from_the_future"]["x"].as_u64(), v["last_model"].as_str()), (Some(1), Some("m")));
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn known_fields_are_state_s() {
        let full = State {
            install: Some("i".into()),
            presets: BTreeMap::from([("m".into(), Named::new())]),
            preset_sel: BTreeMap::from([("m".into(), "x".into())]),
            last_used: BTreeMap::from([("m".into(), "x".into())]),
            model_dirs: vec!["d".into()],
            last_model: Some("m".into()),
            routers: BTreeMap::from([("r".into(), crate::router::Profile::default())]),
            news_seen: Some(1),
            feeds: Some(vec![]),
            favorites: vec!["m".into()],
            tags: BTreeMap::from([("m".into(), vec!["t".into()])]),
            ..State::default()
        };
        let v = serde_json::to_value(&full).unwrap();
        let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        let mut known = KNOWN.to_vec();
        keys.sort();
        known.sort();
        assert_eq!(keys, known, "KNOWN lists every field of State");
    }

    #[test]
    fn temp_files_and_the_lock() {
        let d = dir("lock");
        let path = d.join("state.json");
        // each save its own temporary file, named after this process
        let (t1, t2) = (temp_path(&path), temp_path(&path));
        assert_ne!(t1, t2);
        assert!(fname(&ps(&t1)).starts_with(&format!("state.json.{}.", std::process::id())));

        // a lock held by another save: this one waits for it, then takes it and lets it go
        let lock = d.join("state.json.lock");
        fs::write(&lock, "1").unwrap();
        let held = lock.clone();
        let release = thread::spawn(move || {
            thread::sleep(Duration::from_millis(150));
            fs::remove_file(held).unwrap();
        });
        let t0 = Instant::now();
        save_state_at(&State::default(), &path).unwrap();
        assert!(t0.elapsed() >= Duration::from_millis(100) && t0.elapsed() < LOCK_WAIT);
        release.join().unwrap();
        assert!(!lock.exists());

        // a lock left by a process that died: taken over at once
        fs::write(&lock, "1").unwrap();
        let old = std::time::SystemTime::now() - LOCK_STALE - Duration::from_secs(1);
        fs::File::options().write(true).open(&lock).unwrap().set_modified(old).unwrap();
        let t0 = Instant::now();
        save_state_at(&State::default(), &path).unwrap();
        assert!(t0.elapsed() < Duration::from_secs(1) && !lock.exists());

        // two savers found the same lock stale; the faster took it over: the slower one, still on its
        // way, doesn't remove the fresh lock (and nothing else is left behind)
        fs::write(&lock, "1 old").unwrap();
        fs::remove_file(&lock).unwrap();
        fs::write(&lock, "2 fresh").unwrap();
        remove_stale(&lock, "1 old");
        assert_eq!(fs::read_to_string(&lock).unwrap(), "2 fresh", "the fresh lock stays");
        remove_stale(&lock, "2 fresh");
        assert!(!lock.exists(), "the stale one it saw goes");
        remove_stale(&lock, "2 fresh"); // gone already: nothing to do

        // nothing left behind but the state
        let mut left: Vec<String> =
            fs::read_dir(&d).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["state.json"]);
        let _ = fs::remove_dir_all(d);
    }
}
