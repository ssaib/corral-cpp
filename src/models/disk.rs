//! Disk space taken by models: how much each source holds, the same file kept in several places
//! (and joining the copies with a hard link), models not used for a while. Pure logic (hashing is
//! slow on big files: run it in a thread).

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::{Local, sha256_file, sources};
use crate::common::*;

/// What one source holds.
#[derive(Clone, Debug, PartialEq)]
pub struct Usage {
    /// as `models::sources` names it (Corral's folders, an added folder, llama.cpp, HF cache, LM Studio)
    pub source: &'static str,
    pub bytes: u64,
    /// GGUF files (every part, mmproj files too)
    pub files: usize,
}

/// Every GGUF file under the sources (parts and mmproj too), each with the source it was found in;
/// one file reached twice (the HF cache's snapshots link to its blobs) counts once, in the first.
pub fn gguf_files(sources: &[(&'static str, PathBuf, bool)]) -> Vec<(&'static str, PathBuf)> {
    let mut seen = HashSet::new();
    let mut out = vec![];
    for (source, root, _) in sources {
        let mut found = vec![];
        crate::preset::walk(root, &mut found);
        found.sort();
        for p in found {
            let id = file_id(&p).map_or_else(|| (0, 0, path_key(&p)), |(v, i)| (v, i, PathBuf::new()));
            if seen.insert(id) {
                out.push((*source, p));
            }
        }
    }
    out
}

/// Space used per source, in the order of `sources` (sources with the same name, like LM Studio's
/// two folders, together).
pub fn usage(sources: &[(&'static str, PathBuf, bool)]) -> Vec<Usage> {
    let mut out: Vec<Usage> = sources
        .iter()
        .map(|s| s.0)
        .fold(vec![], |mut v: Vec<&'static str>, s| {
            if !v.contains(&s) {
                v.push(s);
            }
            v
        })
        .into_iter()
        .map(|source| Usage { source, bytes: 0, files: 0 })
        .collect();
    for (source, p) in gguf_files(sources) {
        if let Some(u) = out.iter_mut().find(|u| u.source == source) {
            u.bytes += fs::metadata(&p).map_or(0, |m| m.len());
            u.files += 1;
        }
    }
    out
}

/// `usage` of the state's sources.
#[allow(dead_code)] // the disk screen reads the sources once for usage and the rest
pub fn usage_of(state: &State) -> Vec<Usage> {
    usage(&sources(state))
}

/// sha256 of a file's size, first MiB and last MiB: tells different files of the same size apart
/// without reading gigabytes. Equal = very likely the same file (`same_content` makes sure).
pub fn quick_hash(p: &Path) -> Result<String, String> {
    const MIB: u64 = 1 << 20;
    let err = |e: std::io::Error| format!("{}: {e}", p.display());
    let mut f = File::open(p).map_err(err)?;
    let len = f.metadata().map_err(err)?.len();
    let mut h = Sha256::new();
    h.update(len.to_le_bytes());
    let mut buf = vec![0; MIB as usize];
    for start in [0, len.saturating_sub(MIB)] {
        f.seek(SeekFrom::Start(start)).map_err(err)?;
        let n = (&mut f).take(MIB).read(&mut buf).map_err(err)?;
        h.update(&buf[..n]);
    }
    Ok(format!("{:x}", h.finalize()))
}

/// Groups of files that hold the same bytes in different places (not links to one file): same
/// size and same `quick_hash`. Biggest savings first; within a group, in the order given (put the
/// copy to keep first, e.g. Corral's own).
pub fn duplicates(files: &[PathBuf]) -> Vec<Vec<PathBuf>> {
    let mut by_size: BTreeMap<u64, Vec<&PathBuf>> = BTreeMap::new();
    let mut ids = HashSet::new();
    for f in files {
        // the same file reached twice (a link) is no copy
        if file_id(f).is_some_and(|id| !ids.insert(id)) {
            continue;
        }
        if let Some(m) = fs::metadata(f).ok().filter(|m| m.len() > 0) {
            by_size.entry(m.len()).or_default().push(f);
        }
    }
    let mut groups: Vec<(u64, Vec<PathBuf>)> = vec![];
    for (size, same) in by_size.into_iter().filter(|(_, v)| v.len() > 1) {
        let mut by_hash: Vec<(String, Vec<PathBuf>)> = vec![];
        for f in same {
            let Ok(h) = quick_hash(f) else { continue };
            match by_hash.iter_mut().find(|(k, _)| *k == h) {
                Some((_, v)) => v.push(f.clone()),
                None => by_hash.push((h, vec![f.clone()])),
            }
        }
        groups.extend(by_hash.into_iter().filter(|(_, v)| v.len() > 1).map(|(_, v)| (size * (v.len() as u64 - 1), v)));
    }
    groups.sort_by_key(|g| std::cmp::Reverse(g.0));
    groups.into_iter().map(|g| g.1).collect()
}

/// The whole of both files hashed: the check before one replaces the other. Blocking (reads both).
pub fn same_content(a: &Path, b: &Path) -> Result<bool, String> {
    let size = |p: &Path| fs::metadata(p).map(|m| m.len()).map_err(|e| format!("{}: {e}", p.display()));
    Ok(size(a)? == size(b)? && sha256_file(a)? == sha256_file(b)?)
}

/// Models not started from Corral for `days` days: (path, days since the last start; None = never
/// started from Corral), longest unused first. `now`: unix seconds.
pub fn unused(state: &State, models: &[Local], days: u64, now: u64) -> Vec<(PathBuf, Option<u64>)> {
    let today = (now / 86_400) as i64;
    let mut out: Vec<(PathBuf, Option<u64>)> = models
        .iter()
        .map(|m| {
            let last = state.last_used.get(&ps(&m.path)).and_then(|s| stamp_day(s));
            (m.path.clone(), last.map(|d| today.saturating_sub(d).max(0) as u64))
        })
        .filter(|(_, d)| d.is_none_or(|d| d >= days))
        .collect();
    out.sort_by_key(|(_, d)| std::cmp::Reverse(d.unwrap_or(u64::MAX)));
    out
}

/// The day (since 1970) of a `stamp()` ("2026-12-18 10:00:00", local time: a day is close enough).
fn stamp_day(s: &str) -> Option<i64> {
    let mut it = s.split([' ', 'T']).next()?.split('-').map(|x| x.parse::<i64>().ok());
    let (y, m, d) = (it.next()??, it.next()??, it.next()??);
    ((1..=12).contains(&m) && (1..=31).contains(&d)).then(|| days_from_civil(y, m, d))
}

/// Replace `dup` with a hard link to `keep`, freeing `dup`'s space: both must hold the same bytes
/// (hashed in full first) and sit on the same volume. Ok = bytes freed. Blocking.
pub fn dedup(keep: &Path, dup: &Path) -> Result<u64, String> {
    // a link in a cache (HF snapshots) is replaced by its target
    let real = |p: &Path| fs::canonicalize(p).map_err(|e| format!("{}: {e}", p.display()));
    let (keep, dup) = (real(keep)?, real(dup)?);
    let (Some(a), Some(b)) = (file_id(&keep), file_id(&dup)) else {
        return Err(tr!("can't read the files' identity", "impossibile leggere l'identità dei file").into());
    };
    if a == b {
        return Err(tr!("they are already the same file", "sono già lo stesso file").into());
    }
    if a.0 != b.0 {
        return Err(tr!(
            "on different disks a hard link can't join them: delete one copy instead",
            "su dischi diversi un hard link non può unirli: cancella una delle copie"
        )
        .into());
    }
    if !same_content(&keep, &dup)? {
        return Err(tr!("the contents differ: nothing done", "i contenuti sono diversi: non faccio nulla").into());
    }
    let freed = fs::metadata(&dup).map_or(0, |m| m.len());
    let tmp = dup.with_file_name(format!(".{}.corral-link", fname(&ps(&dup))));
    let _ = fs::remove_file(&tmp);
    fs::hard_link(&keep, &tmp).map_err(|e| {
        trf!("this file system can't make the hard link: {e}", "questo file system non sa fare l'hard link: {e}")
    })?;
    if let Err(e) = fs::rename(&tmp, &dup) {
        let _ = fs::remove_file(&tmp);
        return Err(trf!(
            "can't replace {} (in use by a running server?): {e}",
            "impossibile sostituire {} (in uso da un server attivo?): {e}",
            dup.display()
        ));
    }
    Ok(freed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = BASE.parent().unwrap().join(format!("w3-disk-{tag}"));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn write(p: &Path, bytes: &[u8]) -> PathBuf {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, bytes).unwrap();
        p.to_path_buf()
    }

    #[test]
    fn space_per_source_and_copies() {
        let d = tmp("usage");
        let big: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
        let mut changed = big.clone();
        changed[1_500_000] ^= 1; // same size, same ends: only the full hash tells
        let a = write(&d.join("corral").join("A-Q4_K_M.gguf"), &big);
        let b = write(&d.join("hf").join("blob").join("A-Q4_K_M.gguf"), &big);
        let c = write(&d.join("lms").join("A-Q4_K_M.gguf"), &changed);
        write(&d.join("hf").join("mmproj-F16.gguf"), b"mm");
        write(&d.join("hf").join("README.md"), b"not a model");
        let sources = [
            ("corral", d.join("corral"), true),
            ("HF cache", d.join("hf"), false),
            ("LM Studio", d.join("lms"), false),
        ];
        let u = usage(&sources);
        assert_eq!(u[0], Usage { source: "corral", bytes: 3_000_000, files: 1 });
        assert_eq!((u[1].bytes, u[1].files), (3_000_002, 2));
        let files: Vec<PathBuf> = gguf_files(&sources).into_iter().map(|f| f.1).collect();
        let groups = duplicates(&files);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].len(), 3, "the quick hash can't tell the changed byte in the middle");
        assert!(same_content(&a, &b).unwrap() && !same_content(&a, &c).unwrap());
        // a hard link joins the real copies; the changed one is refused
        assert!(dedup(&a, &c).unwrap_err().contains("diversi"));
        match dedup(&a, &b) {
            Ok(freed) => {
                assert_eq!(freed, 3_000_000);
                assert_eq!(file_id(&a), file_id(&b));
                assert_eq!(fs::read(&b).unwrap(), big);
                assert!(dedup(&a, &b).unwrap_err().contains("già"));
                let files: Vec<PathBuf> = gguf_files(&sources).into_iter().map(|f| f.1).collect();
                assert_eq!(duplicates(&files).len(), 1, "a and c still look alike, a and b are one file now");
                assert_eq!(usage(&sources)[1].files, 1, "the linked file counts once");
            }
            Err(e) => panic!("hard link on the test folder: {e}"),
        }
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn models_not_used_for_a_while() {
        let local =
            |p: &str| Local { path: PathBuf::from(p), source: "corral", folder: String::new(), size: 1, managed: true };
        let models = [local("/m/a.gguf"), local("/m/b.gguf"), local("/m/c.gguf")];
        let mut s = State::default();
        s.last_used.insert("/m/a.gguf".into(), "2026-12-17 23:00:00".into());
        s.last_used.insert("/m/b.gguf".into(), "2026-10-01 08:00:00".into());
        let now = (days_from_civil(2026, 12, 18) * 86_400 + 3600) as u64;
        let old = unused(&s, &models, 30, now);
        assert_eq!(old, [(PathBuf::from("/m/c.gguf"), None), (PathBuf::from("/m/b.gguf"), Some(78))]);
        assert_eq!(unused(&s, &models, 0, now).len(), 3);
        assert_eq!(stamp_day("bad"), None);
    }
}
