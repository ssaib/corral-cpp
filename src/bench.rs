//! llama-bench with a preset's memory settings (pp512 / tg128), and the results history in
//! <data>/bench.jsonl: one line per run, shown for every quantization of the same model so
//! quantizations and settings can be compared.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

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

/// Run llama-bench (see `command`) with its output in logs/, and add the result to the history.
/// Blocking: run it in a thread. `on_line` gets its progress lines; `cancel` stops it.
pub fn measure(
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
    let rec = Record { date: stamp(), model: ps(model), install: inst.name.clone(), args: args.join(" "), pp, tg };
    append(&rec)?;
    Ok(rec)
}
