//! Speculative decoding: which local models can draft for a target (the same tokenizer, much
//! smaller), and which `--spec-type` values a build offers. Pure logic (reading GGUF headers and
//! running `--help` block: run them in a thread).
// the screens that use it come with the next release
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;

use crate::common::*;
use crate::preset::{self, Vocab};

/// llama.cpp accepts a draft whose vocabulary differs by at most this many tokens
/// (SPEC_VOCAB_MAX_SIZE_DIFFERENCE in common/speculative.cpp).
const VOCAB_SLACK: u64 = 128;
/// A draft bigger than this share of the target costs more than it saves.
const MAX_SHARE: f64 = 0.25;
/// The share drafts usually work best at.
const IDEAL_SHARE: f64 = 0.1;

/// A local model that can draft for the target.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub path: PathBuf,
    pub size: u64,
    /// its size over the target's
    pub share: f64,
    /// the same architecture family as the target (e.g. qwen3 for qwen3moe): drafts of the same
    /// family usually agree more often
    pub same_family: bool,
}

/// The tokenizers agree the way llama.cpp checks it: same tokenizer model and pre-tokenizer, a
/// vocabulary of about the same size.
pub fn compatible(target: &Vocab, draft: &Vocab) -> bool {
    !target.model.is_empty()
        && target.model == draft.model
        && target.pre == draft.pre
        && target.size > 0
        && target.size.abs_diff(draft.size) <= VOCAB_SLACK
}

/// "qwen3moe" → "qwen3", "qwen2vl" → "qwen2", "gemma3n" → "gemma3".
pub fn family(arch: &str) -> &str {
    let a = arch.trim_end_matches("moe").trim_end_matches("vl").trim_end_matches('_');
    a.trim_end_matches(|c: char| c.is_ascii_alphabetic() && a.chars().any(|d| d.is_ascii_digit()))
}

/// `models` (with their tokenizer and size) that can draft for a target with `vocab` and `size`:
/// compatible tokenizer, at most a quarter of its size. Best first: the same family, then the
/// share closest to a tenth.
pub fn rank(vocab: &Vocab, size: u64, models: &[(PathBuf, Vocab, u64)]) -> Vec<Candidate> {
    let mut out: Vec<Candidate> = models
        .iter()
        .filter(|(_, v, s)| *s > 0 && size > 0 && compatible(vocab, v))
        .map(|(p, v, s)| Candidate {
            path: p.clone(),
            size: *s,
            share: *s as f64 / size as f64,
            same_family: family(&v.arch) == family(&vocab.arch),
        })
        .filter(|c| c.share <= MAX_SHARE)
        .collect();
    let distance = |c: &Candidate| (c.share / IDEAL_SHARE).ln().abs();
    out.sort_by(|a, b| (!a.same_family).cmp(&!b.same_family).then(distance(a).total_cmp(&distance(b))));
    out
}

/// The models of `models` (e.g. `models::all_paths`) that can draft for `target`, best first.
/// Blocking: reads each header up to its vocabulary.
pub fn candidates(target: &Path, models: &[PathBuf]) -> Vec<Candidate> {
    let Some(vocab) = preset::gguf_vocab(target) else { return vec![] };
    let me = path_key(target);
    let known: Vec<(PathBuf, Vocab, u64)> = models
        .iter()
        .filter(|m| path_key(m) != me)
        .filter_map(|m| Some((m.clone(), preset::gguf_vocab(m)?, preset::model_size(m))))
        .collect();
    rank(&vocab, preset::model_size(target), &known)
}

/// The `--spec-type` values in a `--help` text: the list after the flag ("[none|ngram-mod|…]",
/// "none,draft-simple,…") or in its description. Empty = the build has no --spec-type.
pub fn spec_types(help: &str) -> Vec<String> {
    static RE_GROUP: LazyLock<Regex> = re!(r"[\[{(]([a-z0-9_|, -]+)[\]})]");
    static RE_WORD: LazyLock<Regex> = re!(r"^[a-z0-9][a-z0-9_-]*$");
    let mut lines = help.lines().skip_while(|l| !l.contains("--spec-type"));
    let Some(first) = lines.next() else { return vec![] };
    let after = &first[first.find("--spec-type").map_or(0, |i| i + "--spec-type".len())..];
    // the option's text: its line and the description lines under it
    let mut text = after.to_string();
    for l in lines.take_while(|l| !l.trim_start().starts_with('-')) {
        text += " ";
        text += l;
    }
    let listed = |s: &str| s.contains('|') || s.contains(',');
    let list = RE_GROUP
        .captures_iter(&text)
        .map(|m| m[1].to_string())
        .find(|g| listed(g))
        .or_else(|| after.split_whitespace().next().filter(|w| listed(w)).map(String::from))
        .unwrap_or_default();
    let mut out: Vec<String> = vec![];
    for w in list.split(['|', ',']).map(str::trim) {
        if RE_WORD.is_match(w) && !out.iter().any(|o| o == w) {
            out.push(w.to_string());
        }
    }
    out
}

/// The `--spec-type` values `llama-server` of this build offers (blocking: runs `--help`).
pub fn build_spec_types(server: &Path) -> Vec<String> {
    capture(Command::new(server).arg("--help"), Duration::from_secs(20))
        .map(|o| spec_types(&(o.stdout + &o.stderr)))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vocab(arch: &str, model: &str, size: u64) -> Vocab {
        Vocab { arch: arch.into(), model: model.into(), pre: "qwen2".into(), size, layers: 28 }
    }

    #[test]
    fn drafts_share_the_tokenizer_and_are_much_smaller() {
        const GB: u64 = 1 << 30;
        let target = vocab("qwen3moe", "gpt2", 151_936);
        let m = |name: &str, v: Vocab, size: u64| (PathBuf::from(name), v, size);
        let models = [
            m("qwen3-8b", vocab("qwen3", "gpt2", 151_936), 6 * GB), // too big: 25% of 20 GB is the limit
            m("qwen3-1.7b", vocab("qwen3", "gpt2", 151_936), 2 * GB), // 10%: the best
            m("qwen3-0.6b", vocab("qwen3", "gpt2", 151_669), GB / 2), // vocabulary within 128? no: 267 apart
            m("llama-1b", vocab("llama", "llama", 128_256), GB),    // another tokenizer
            m("other-2b", vocab("smollm", "gpt2", 151_936), 2 * GB), // same tokenizer, another family
            m("qwen3-4b", vocab("qwen3", "gpt2", 151_900), 4 * GB), // 20%
        ];
        let ranked = rank(&target, 20 * GB, &models);
        let names: Vec<_> = ranked.iter().map(|c| c.path.to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["qwen3-1.7b", "qwen3-4b", "other-2b"]);
        assert!(ranked[0].same_family && !ranked[2].same_family);
        assert_eq!(family("qwen3moe"), "qwen3");
        assert_eq!(family("qwen2vl"), "qwen2");
        assert_eq!(family("gemma3n"), "gemma3");
        assert_eq!(family("llama"), "llama");
        assert!(!compatible(&vocab("a", "", 1), &vocab("a", "", 1)), "no tokenizer model: can't tell");
    }

    #[test]
    fn spec_types_from_help() {
        let new = "--spec-type [none|ngram-cache|ngram-simple|ngram-map-k|ngram-mod|draft-mtp]\n\
                   \x20                 type of speculative decoding (default: none)\n\
                   --spec-draft-n-max N   tokens to draft";
        assert_eq!(spec_types(new), ["none", "ngram-cache", "ngram-simple", "ngram-map-k", "ngram-mod", "draft-mtp"]);
        assert_eq!(spec_types("--spec-type none,draft-simple,ngram-mod\n"), ["none", "draft-simple", "ngram-mod"]);
        // llama-server b13435
        let real = "--spec-type none,draft-simple,draft-eagle3,draft-mtp,ngram-simple,ngram-mod,ngram-cache\n\
                    \x20                                       comma-separated list of types of speculative decoding to use (default:\n\
                    \x20                                       none)\n";
        assert_eq!(spec_types(real)[..4], ["none", "draft-simple", "draft-eagle3", "draft-mtp"]);
        let described = "--spec-type TYPE    speculative decoding type\n\
                         \x20                  (one of: {none, eagle3, ngram-simple})\n-x  other";
        assert_eq!(spec_types(described), ["none", "eagle3", "ngram-simple"]);
        assert!(spec_types("-m FNAME  model path").is_empty());
    }
}
