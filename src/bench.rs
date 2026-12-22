//! llama-bench with a preset's memory settings (pp512 / tg128), and the results history in
//! <data>/bench.jsonl: one line per run, shown for every quantization of the same model so
//! quantizations and settings can be compared.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::common::*;
use crate::installs::{self, Install};

#[derive(Clone, Serialize, Deserialize)]
pub struct Record {
    pub date: String,
    pub model: String,
    pub install: String,
    pub args: String, // the preset-derived llama-bench arguments
    pub pp: f64,      // prompt processing, tokens/s
    pub tg: f64,      // generation, tokens/s
    /// the preset's name ("" = runs from before it was saved, or not from a preset)
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub preset: String,
    /// llama.cpp's build as `installs::version` shows it ("" = before it was saved: see `build_of`)
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub build: String,
}

pub fn history_path() -> PathBuf {
    BASE.join("bench.jsonl")
}

/// llama-bench arguments from the preset; only what differs from llama-bench's defaults. Its
/// lists use other separators than llama-server: '/' between devices and split ratios, ';'
/// between tensor overrides (a ',' would mean another test to run).
pub fn params(p: &Preset) -> Vec<String> {
    let v = |k: &str| p.get(k).map_or("", String::as_str);
    let mut out: Vec<String> = vec![];
    match v("ngl") {
        "" | "auto" => {}
        "all" => out.extend(["-ngl".into(), "999".into()]),
        n => out.extend(["-ngl".into(), n.into()]),
    }
    let plain = [
        ("fa", "-fa", "auto"),
        ("ctk", "-ctk", "f16"),
        ("ctv", "-ctv", "f16"),
        ("threads", "-t", "-1"),
        ("batch", "-b", ""),
        ("ubatch", "-ub", ""),
        ("n_cpu_moe", "-ncmoe", ""),
    ];
    for (k, flag, default) in plain {
        if !v(k).is_empty() && v(k) != default {
            out.extend([flag.into(), v(k).into()]);
        }
    }
    if !v("device").is_empty() {
        out.extend(["-dev".into(), v("device").replace(',', "/")]);
    }
    if !v("ts").is_empty() {
        out.extend(["-ts".into(), v("ts").replace(',', "/")]);
    }
    let mut overrides: Vec<String> = vec![];
    if v("cpu_moe") == "on" {
        overrides.push(crate::preset::OT_PRESETS[0].0.into()); // what --cpu-moe does
    }
    if !v("ot").is_empty() {
        overrides.push(v("ot").replace(',', ";"));
    }
    if !overrides.is_empty() {
        out.extend(["-ot".into(), overrides.join(";")]);
    }
    if v("kv_offload") == "off" {
        out.extend(["-nkvo".into(), "1".into()]);
    }
    out
}

/// `params` for this computer. With the layers on GPU left on auto an older llama-bench (no -fitt)
/// tries them all and runs out of memory on a model bigger than the VRAM: then llama-fit-params
/// sizes them first (and, for MoE models, which experts stay in RAM). A llama-bench with -fitt
/// fits by itself, with the preset's margin. Blocking: about a second.
pub fn fitted_params(inst: &Install, model: &Path, p: &Preset) -> Result<Vec<String>, String> {
    let auto = matches!(p.get("ngl").map_or("", String::as_str), "" | "auto");
    if !auto || p.get("fit").is_some_and(|f| f == "off") {
        return Ok(params(p)); // the layers are set, or the server too would load them all
    }
    let help = capture(Command::new(installs::binary(inst, "llama-bench")).arg("--help"), Duration::from_secs(20))
        .map(|o| o.stdout + &o.stderr)
        .unwrap_or_default();
    if let Some(args) = self_fit(p, &help) {
        return Ok(args);
    }
    let refuse = |why: String| {
        trf!(
            "layers on GPU on auto, which this llama-bench can't size: {why} · set them in the preset",
            "layer su GPU su auto, che questo llama-bench non sa dimensionare: {why} · impostali nel preset"
        )
    };
    let fit = crate::preset::fit_params(inst, model, p).map_err(refuse)?;
    if !fit.ok {
        let last = fit.tail.iter().rev().find(|l| !l.trim().is_empty()).cloned().unwrap_or_default();
        return Err(refuse(clip(last.trim(), 100)));
    }
    let mut fitted = p.clone();
    crate::preset::apply_fit(&mut fitted, &fit.fitted);
    Ok(params(&fitted))
}

/// `params` plus -fitt (the preset's margin, else llama.cpp's 1024 MiB) when llama-bench's `help`
/// has it; None = it can't fit by itself.
pub fn self_fit(p: &Preset, help: &str) -> Option<Vec<String>> {
    if !help.contains("--fit-target") {
        return None;
    }
    // llama-bench separates per-device values with '/'
    let margin = p.get("fit_target").filter(|v| !v.is_empty()).map_or("1024".to_string(), |v| v.replace(',', "/"));
    let mut args = params(p);
    args.extend(["-fitt".into(), margin]);
    Some(args)
}

/// pp / tg tokens/s from llama-bench's `-o jsonl` lines.
pub fn parse(lines: &[String]) -> Option<(f64, f64)> {
    let (mut pp, mut tg) = (None, None);
    for v in lines.iter().filter_map(|l| serde_json::from_str::<Value>(l).ok()) {
        let ts = v["avg_ts"].as_f64();
        match (v["n_prompt"].as_u64(), v["n_gen"].as_u64()) {
            (Some(p), Some(0)) if p > 0 => pp = ts,
            (Some(0), Some(g)) if g > 0 => tg = ts,
            _ => {}
        }
    }
    Some((pp?, tg?))
}

/// The build llama-bench's jsonl lines name ("build_number", "build_commit"), as `installs::version`
/// shows it.
pub fn build_in(lines: &[String]) -> Option<String> {
    let v = lines.iter().find_map(|l| serde_json::from_str::<Value>(l).ok())?;
    let commit = v["build_commit"].as_str().unwrap_or("");
    match v["build_number"].as_u64() {
        Some(n) if n > 1 => Some(format!("b{n} · {commit}")),
        _ => (!commit.is_empty()).then(|| commit.to_string()),
    }
}

pub fn history() -> Vec<Record> {
    let text = fs::read_to_string(history_path()).unwrap_or_default();
    text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

fn append(r: &Record) -> Result<(), String> {
    let mut f = OpenOptions::new().create(true).append(true).open(history_path()).map_err(|e| e.to_string())?;
    writeln!(f, "{}", serde_json::to_string(r).unwrap_or_default()).map_err(|e| e.to_string())
}

/// llama-bench for `model` with `args`: pp512 and tg128, 3 runs each.
pub fn command(inst: &Install, model: &Path, args: &[String]) -> Vec<String> {
    let mut c = vec![ps(&installs::binary(inst, "llama-bench")), "-m".into(), ps(model)];
    c.extend(["-p", "512", "-n", "128", "-r", "3", "-o", "jsonl"].map(String::from));
    c.extend(args.iter().cloned());
    c
}

/// llama-bench once (see `command`), its output in logs/; the record isn't saved yet.
fn run(
    inst: &Install,
    model: &Path,
    args: &[String],
    cancel: &AtomicBool,
    on_line: &mut dyn FnMut(String),
) -> Result<Record, String> {
    let cmd = command(inst, model, args);
    if !Path::new(&cmd[0]).is_file() {
        return Err(trf!(
            "this install has no llama-bench ({})",
            "questa installazione non ha llama-bench ({})",
            cmd[0]
        ));
    }
    let log = logs().join(format!("bench-{}.log", file_stamp()));
    let mut json = vec![];
    run_logged(&cmd, &BASE, &log, cancel, &mut |l| {
        if l.starts_with('{') {
            json.push(l);
        } else {
            on_line(l);
        }
    })?;
    let Some((pp, tg)) = parse(&json) else {
        return Err(trf!("no results · log: {}", "nessun risultato · log: {}", log.display()));
    };
    let rec = Record {
        date: stamp(),
        model: ps(model),
        install: inst.name.clone(),
        args: args.join(" "),
        pp,
        tg,
        preset: String::new(),
        build: build_in(&json).unwrap_or_default(),
    };
    Ok(rec)
}

/// `measure` with preset `name`'s values `p`: the layers on auto are sized first (see
/// `fitted_params`), and the record keeps the preset's name and the build, for `compare`.
pub fn measure_preset(
    inst: &Install,
    model: &Path,
    name: &str,
    p: &Preset,
    cancel: &AtomicBool,
    on_line: &mut dyn FnMut(String),
) -> Result<Record, String> {
    let args = fitted_params(inst, model, p)?;
    let mut rec = run(inst, model, &args, cancel, on_line)?;
    rec.preset = name.into();
    if rec.build.is_empty() {
        rec.build = installs::version(inst);
    }
    append(&rec)?;
    Ok(rec)
}

// -- comparisons ---------------------------------------------------------------------------------------

/// The build a record ran on: saved since Corral 0.7; for older records the tag in a release
/// install's name (rel-b1234-… → "b1234"), else the install's name.
pub fn build_of(r: &Record) -> String {
    if !r.build.is_empty() {
        return r.build.clone();
    }
    r.install.strip_prefix("rel-").and_then(|t| t.split('-').next()).map_or(r.install.clone(), String::from)
}

/// The build number in "b1234 · abc" / "b1234" (None = a source build's commit, an install name).
fn build_no(b: &str) -> Option<u64> {
    installs::tag_no(b.split(' ').next().unwrap_or(""))
}

/// The runs of one setup on one build: their averages.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub build: String,
    pub runs: usize,
    pub pp: f64,
    pub tg: f64,
    /// the date of the latest run
    pub last: String,
}

/// One setup (a model file with the same llama-bench arguments) across the builds it ran on,
/// oldest build first.
#[derive(Clone, Debug, PartialEq)]
pub struct Setup {
    pub model: String,
    /// the model without its quantization (`preset::base_alias`): what compares quantizations
    pub family: String,
    pub quant: String,
    pub preset: String,
    pub args: String,
    pub rows: Vec<Row>,
}

impl Setup {
    /// The newest build against the one before, in percent: (pp, tg); None with a single build.
    pub fn change(&self) -> Option<(f64, f64)> {
        let [.., before, now] = &self.rows[..] else { return None };
        Some((pct(before.pp, now.pp), pct(before.tg, now.tg)))
    }
}

/// The history grouped by model family, then quantization and preset, each setup across builds
/// (builds by number; others in the order they were first run). Shows whether an update made a
/// setup faster or slower, and how quantizations and presets of a model compare.
pub fn compare(history: &[Record]) -> Vec<Setup> {
    let mut setups: Vec<Setup> = vec![];
    for r in history {
        let model = Path::new(&r.model);
        let preset = if r.preset.is_empty() { "?".to_string() } else { r.preset.clone() };
        let i = match setups.iter().position(|s| s.model == r.model && s.args == r.args) {
            Some(i) => i,
            None => {
                setups.push(Setup {
                    model: r.model.clone(),
                    family: crate::preset::base_alias(model),
                    quant: crate::hub::quant_of(&r.model).unwrap_or_default(),
                    preset,
                    args: r.args.clone(),
                    rows: vec![],
                });
                setups.len() - 1
            }
        };
        let s = &mut setups[i];
        if s.preset == "?" && !r.preset.is_empty() {
            s.preset = r.preset.clone();
        }
        let build = build_of(r);
        match s.rows.iter_mut().find(|row| row.build == build) {
            Some(row) => {
                let n = row.runs as f64;
                row.pp = (row.pp * n + r.pp) / (n + 1.0);
                row.tg = (row.tg * n + r.tg) / (n + 1.0);
                row.runs += 1;
                row.last = r.date.clone();
            }
            None => s.rows.push(Row { build, runs: 1, pp: r.pp, tg: r.tg, last: r.date.clone() }),
        }
    }
    for s in &mut setups {
        // stable: builds without a number keep the order they were first run in
        s.rows.sort_by_key(|row| build_no(&row.build).unwrap_or(u64::MAX));
    }
    setups.sort_by(|a, b| (&a.family, &a.quant, &a.preset, &a.args).cmp(&(&b.family, &b.quant, &b.preset, &b.args)));
    setups
}

/// The change from `a` to `b`, in percent (0 when `a` is 0).
pub fn pct(a: f64, b: f64) -> f64 {
    if a > 0.0 { (b - a) / a * 100.0 } else { 0.0 }
}

/// The setups of model `family`, each on its newest build: how its quantizations and presets
/// compare today.
pub fn latest<'a>(setups: &'a [Setup], family: &str) -> Vec<(&'a Setup, &'a Row)> {
    setups.iter().filter(|s| s.family == family).filter_map(|s| Some((s, s.rows.last()?))).collect()
}

// -- speculative decoding --------------------------------------------------------------------------

/// What the before/after run asks: code, where drafts guess right most often, at temperature 0
/// so both runs write the same answer.
pub const SPEC_PROMPT: &str = "Write a Python function that parses a CSV file of orders (id, customer, amount, date) \
     and returns the total amount per customer per month, with type hints and a docstring.";

/// The request of each run (see `SPEC_PROMPT`).
pub fn spec_options() -> crate::arena::Options {
    crate::arena::Options { system: String::new(), temperature: Some(0.0), max_tokens: 256, together: true }
}

/// The preset speculates: a draft model, or a --spec-type that needs none (n-grams, MTP).
pub fn speculates(p: &Preset) -> bool {
    let v = |k: &str| p.get(k).map_or("", String::as_str);
    !v("draft").is_empty() || !matches!(v("spec_type"), "" | "none")
}

/// The preset with speculative decoding off: the run to compare with.
pub fn without_draft(p: &Preset) -> Preset {
    let mut out = p.clone();
    for k in ["draft", "spec_type", "ngld", "draft_max", "draft_min"] {
        out.insert(k.into(), String::new());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(quant: &str, builds: &[(&str, f64)]) -> Setup {
        let rows = builds
            .iter()
            .map(|(b, tg)| Row { build: b.to_string(), runs: 1, pp: 100.0, tg: *tg, last: String::new() })
            .collect();
        Setup {
            model: format!("/m/M-{quant}.gguf"),
            family: "M".into(),
            quant: quant.into(),
            preset: "normal".into(),
            args: String::new(),
            rows,
        }
    }

    #[test]
    fn the_newest_build_of_each_setup() {
        let setups = [setup("Q4_K_M", &[("b1", 40.0), ("b2", 44.0)]), setup("Q8_0", &[("b2", 30.0)])];
        let l = latest(&setups, "M");
        assert_eq!(
            l.iter().map(|(s, r)| (s.quant.as_str(), r.tg)).collect::<Vec<_>>(),
            [("Q4_K_M", 44.0), ("Q8_0", 30.0)]
        );
        assert!(latest(&setups, "Other").is_empty());
        assert_eq!(pct(40.0, 44.0), 10.0);
        assert_eq!(pct(0.0, 44.0), 0.0);
    }

    #[test]
    fn speculation_on_and_off() {
        let p: Preset = [("draft", "/m/small.gguf"), ("spec_type", "draft-simple"), ("ngl", "all")]
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        assert!(speculates(&p));
        let off = without_draft(&p);
        assert!(!speculates(&off));
        assert_eq!((off["draft"].as_str(), off["ngl"].as_str()), ("", "all"));
        let ngram: Preset = [("spec_type".to_string(), "ngram-mod".to_string())].into();
        assert!(speculates(&ngram));
        let none: Preset = [("spec_type".to_string(), "none".to_string())].into();
        assert!(!speculates(&none));
        assert_eq!(spec_options().temperature, Some(0.0));
    }
}
