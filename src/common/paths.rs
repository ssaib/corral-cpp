//! The data folder and what's in it: where it is, the logs.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use super::*;

/// Data root (state.json, installs/, models/, logs/): $CORRAL_HOME, else the pre-rename
/// $LLAMA_MANAGER_HOME, else ~/.corral (or ~/.llama-manager when only that one exists).
pub static BASE: LazyLock<PathBuf> = LazyLock::new(|| {
    if cfg!(test) {
        // the fake ssh's other computer (see `fake::host`)
        if let Some(dir) = env::var_os("CORRAL_FAKE_BASE") {
            return PathBuf::from(dir);
        }
        // tests never touch the real data: an empty folder of their own, one per test run. Emptied
        // first: Windows reuses pids, and a folder an older run left would bring its models along
        let run = env::temp_dir().join(format!("corral-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&run);
        let dir = run.join("data");
        let _ = fs::create_dir_all(&dir);
        return dir;
    }
    let env_dir = env::var_os("CORRAL_HOME").or_else(|| env::var_os("LLAMA_MANAGER_HOME"));
    let p = env_dir.map_or_else(|| data_dir(&home()), PathBuf::from);
    std::path::absolute(&p).unwrap_or(p)
});

pub fn data_dir(home: &Path) -> PathBuf {
    let (new, old) = (home.join(".corral"), home.join(".llama-manager"));
    if !new.exists() && old.is_dir() { old } else { new }
}

pub fn home() -> PathBuf {
    if cfg!(test) {
        // tests see an empty home of their own: no ~/.ssh/config hosts, no model caches
        let dir = BASE.parent().map_or_else(env::temp_dir, Path::to_path_buf).join("home");
        let _ = fs::create_dir_all(&dir);
        return dir;
    }
    env::home_dir().unwrap_or_default()
}

/// The logs folder, readable by its owner only: a server's log starts with its command line, and
/// a verbose one holds the requests it served. Made private the first time it's asked for, which
/// also closes a folder an older Corral left open.
pub fn logs() -> PathBuf {
    static PRIVATE: LazyLock<()> = LazyLock::new(|| {
        let dir = BASE.join("logs");
        let _ = fs::create_dir_all(&dir);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        }
    });
    LazyLock::force(&PRIVATE);
    BASE.join("logs")
}

/// logs/*.log, newest first: (path, size, modified).
pub fn log_files() -> Vec<(PathBuf, u64, std::time::SystemTime)> {
    let mut v: Vec<_> = fs::read_dir(logs())
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".log"))
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            Some((e.path(), m.len(), m.modified().ok()?))
        })
        .collect();
    v.sort_by_key(|f| std::cmp::Reverse(f.2));
    v
}

/// Keep the newest `keep` logs of each kind (llama-*.log, build-*.log, …: the part before the first '-').
pub fn rotate_logs(keep: usize) {
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for (p, ..) in log_files() {
        let name = fname(&ps(&p)).to_string();
        let n = seen.entry(name.split('-').next().unwrap_or("").to_string()).or_default();
        *n += 1;
        if *n > keep {
            let _ = fs::remove_file(&p);
        }
    }
}
