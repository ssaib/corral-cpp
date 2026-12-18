//! Will it fit now? A model's need per device against the memory free at this moment (the
//! fleet's devices); if not, which loaded router models to unload first (the least recently used,
//! never a pinned or a busy one), or the lighter preset that would fit.
//!
//! A need comes from the best source at hand: what the router measured for a model it loaded
//! once (`need_measured`), llama-fit-params for a model and preset (`need_from_fit`), or the
//! file's size (`need_from_size`, a rough guess: weights plus a little for the context).

// the control room's launch planner (tui/control.rs), not wired yet
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::Path;

use serde::Serialize;

use crate::fleet::{Dev, Fleet, Kind, MemSource, State, dev_of};
use crate::router::Status;

/// What a model needs, in bytes per device.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Need {
    pub per_dev: BTreeMap<Dev, u64>,
    pub source: MemSource,
    /// its layers may spread over every GPU (`Dev::Gpus` is then checked against all of them)
    pub split: bool,
}

/// Room kept free on each device, bytes: llama.cpp's own fit leaves 1 GiB per GPU.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Margins {
    pub gpu: u64,
    pub ram: u64,
}

impl Default for Margins {
    fn default() -> Self {
        Self { gpu: 512 << 20, ram: 1 << 30 }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum Verdict {
    Fits,
    /// after unloading these items (keys), in this order
    AfterUnloading {
        unload: Vec<String>,
    },
    /// bytes missing per device even with every candidate unloaded; the lighter preset that
    /// would fit (and what to unload for it), if any
    NoRoom {
        short: BTreeMap<Dev, u64>,
        lighter: Option<(String, Vec<String>)>,
    },
}

/// A loaded router model that could make room.
#[derive(Clone, Debug)]
struct Candidate {
    key: String,
    idle: u64,
    frees: BTreeMap<Dev, u64>,
}

fn candidates(fleet: &Fleet) -> Vec<Candidate> {
    let mut out: Vec<Candidate> = fleet
        .items
        .iter()
        .filter(|i| i.kind == Kind::Model && i.host.is_empty() && !i.pinned)
        .filter(|i| matches!(i.state, State::Ready | State::Sleeping))
        .filter(|i| i.processing.unwrap_or(0) == 0 && i.queue.unwrap_or(0) == 0)
        .map(|i| Candidate {
            key: i.key.clone(),
            idle: i.idle_s.or(i.uptime_s).unwrap_or(u64::MAX),
            frees: i.memory.iter().filter_map(|m| Some((m.dev, m.bytes?))).fold(BTreeMap::new(), |mut acc, (d, b)| {
                *acc.entry(d).or_default() += b;
                acc
            }),
        })
        .filter(|c| !c.frees.is_empty())
        .collect();
    out.sort_by(|a, b| b.idle.cmp(&a.idle).then_with(|| a.key.cmp(&b.key)));
    out
}

/// Free bytes per device now, the margins taken off.
fn free(fleet: &Fleet, m: Margins) -> BTreeMap<Dev, i128> {
    let mut out = BTreeMap::new();
    for d in &fleet.devices {
        let (Some(dev), Some(free)) = (d.dev, d.free_mib) else { continue };
        let margin = if dev == Dev::Ram { m.ram } else { m.gpu };
        out.insert(dev, i128::from(free << 20) - i128::from(margin));
    }
    out
}

/// Missing bytes per device (> 0 only). A need on `Gpus` takes every GPU's free room when it can
/// split, else the GPU with the most.
fn shortfall(need: &Need, free: &BTreeMap<Dev, i128>) -> BTreeMap<Dev, u64> {
    let gpus: Vec<i128> = free.iter().filter(|(d, _)| matches!(d, Dev::Gpu(_))).map(|(_, f)| *f).collect();
    let mut out = BTreeMap::new();
    for (&dev, &bytes) in &need.per_dev {
        let room = match dev {
            Dev::Gpus if need.split => gpus.iter().map(|f| (*f).max(0)).sum(),
            Dev::Gpus => gpus.iter().copied().max().unwrap_or(0),
            d => free.get(&d).copied().unwrap_or(0),
        };
        let missing = i128::from(bytes) - room;
        if missing > 0 {
            out.insert(dev, missing as u64);
        }
    }
    out
}

/// The candidates to unload, least recently used first, until `need` fits; None: even all of
/// them aren't enough.
fn make_room(need: &Need, mut free: BTreeMap<Dev, i128>, cands: &[Candidate]) -> Option<Vec<String>> {
    let mut picked = vec![];
    for c in cands {
        let short = shortfall(need, &free);
        if short.is_empty() {
            break;
        }
        // only one that frees memory where some is missing
        let helps = c
            .frees
            .keys()
            .any(|d| short.contains_key(d) || (short.contains_key(&Dev::Gpus) && matches!(d, Dev::Gpu(_))));
        if !helps {
            continue;
        }
        for (d, b) in &c.frees {
            *free.entry(*d).or_default() += i128::from(*b);
        }
        picked.push(c.key.clone());
    }
    shortfall(need, &free).is_empty().then_some(picked)
}

/// Does `need` fit in what `fleet` has free now? `lighter`: the model's lighter presets (name,
/// need), the preferred first.
pub fn plan(need: &Need, fleet: &Fleet, lighter: &[(String, Need)], m: Margins) -> Verdict {
    let free_now = free(fleet, m);
    let short = shortfall(need, &free_now);
    if short.is_empty() {
        return Verdict::Fits;
    }
    let cands = candidates(fleet);
    if let Some(unload) = make_room(need, free_now.clone(), &cands) {
        return Verdict::AfterUnloading { unload };
    }
    let all_free = cands.iter().fold(free_now.clone(), |mut f, c| {
        for (d, b) in &c.frees {
            *f.entry(*d).or_default() += i128::from(*b);
        }
        f
    });
    let short = shortfall(need, &all_free);
    let lighter = lighter.iter().find_map(|(name, n)| Some((name.clone(), make_room(n, free_now.clone(), &cands)?)));
    Verdict::NoRoom { short, lighter }
}

/// What the router measured a model needs: once loaded (`effective`), else at the largest
/// context it may get (`max`), else the smallest.
pub fn need_measured(s: &Status) -> Option<Need> {
    let mem = s.memory.as_ref()?;
    let u = mem.effective.as_ref().or(mem.max.as_ref()).or(mem.min.as_ref())?;
    let mut per_dev = BTreeMap::new();
    for d in &u.devices {
        *per_dev.entry(dev_of(&d.kind, &d.name)).or_default() += d.bytes();
    }
    (!per_dev.is_empty()).then_some(Need { per_dev, source: MemSource::Measured, split: false })
}

/// llama-fit-params' projection for a preset (see `tune::projected`): MiB of device memory, on
/// the GPUs it may use.
pub fn need_from_fit(fit: &crate::preset::Fit, split: bool) -> Option<Need> {
    let (used_mib, _) = crate::tune::projected(fit)?;
    Some(Need { per_dev: BTreeMap::from([(Dev::Gpus, used_mib << 20)]), source: MemSource::Estimated, split })
}

/// A guess from the file alone: its size on the GPUs (all layers there), 10% more and 512 MiB for
/// the context and the compute buffers.
pub fn need_from_size(model: &Path, split: bool) -> Option<Need> {
    let size = crate::preset::model_size(model);
    (size > 0).then(|| Need {
        per_dev: BTreeMap::from([(Dev::Gpus, size + size / 10 + (512 << 20))]),
        source: MemSource::Estimated,
        split,
    })
}

/// The tuned presets of a model lighter than `current` (lite < normal < max), the closest first.
pub fn lighter_presets(state: &crate::common::State, model: &Path, current: &str) -> Vec<String> {
    let names = crate::preset::preset_names(state, model);
    let tiers: Vec<&str> = crate::tune::TIERS.iter().map(|t| t.name()).collect();
    let Some(at) = tiers.iter().position(|t| *t == current) else {
        // not a tuned one: any tuned preset may be lighter, the lightest last
        return tiers.iter().rev().filter(|t| names.iter().any(|n| n == *t)).map(|t| t.to_string()).collect();
    };
    tiers[..at].iter().rev().filter(|t| names.iter().any(|n| n == *t)).map(|t| t.to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::{Device, Item, Mem};

    const GIB: u64 = 1 << 30;

    fn model(key: &str, idle: u64, gib: u64) -> Item {
        Item {
            key: key.into(),
            kind: Kind::Model,
            state: State::Ready,
            idle_s: Some(idle),
            memory: vec![Mem { dev: Dev::Gpu(0), bytes: Some(gib * GIB), source: MemSource::Measured }],
            ..Item::default()
        }
    }

    fn fleet(items: Vec<Item>, free_gib: &[u64], ram_free_gib: u64) -> Fleet {
        let mut devices: Vec<Device> = free_gib
            .iter()
            .enumerate()
            .map(|(i, f)| Device { dev: Some(Dev::Gpu(i)), free_mib: Some(f * 1024), ..Device::default() })
            .collect();
        devices.push(Device { dev: Some(Dev::Ram), free_mib: Some(ram_free_gib * 1024), ..Device::default() });
        Fleet { items, devices, ..Fleet::default() }
    }

    fn need(dev: Dev, gib: u64) -> Need {
        Need { per_dev: BTreeMap::from([(dev, gib * GIB)]), source: MemSource::Measured, split: false }
    }

    const NO_MARGIN: Margins = Margins { gpu: 0, ram: 0 };

    #[test]
    fn it_fits_or_room_is_made_least_recently_used_first() {
        let items = vec![model("1/old", 3600, 4), model("1/recent", 10, 6), model("1/older", 7200, 2)];
        let f = fleet(items, &[3], 16);
        assert_eq!(plan(&need(Dev::Gpu(0), 2), &f, &[], NO_MARGIN), Verdict::Fits);
        assert_eq!(
            plan(&need(Dev::Gpu(0), 4), &f, &[], NO_MARGIN),
            Verdict::AfterUnloading { unload: vec!["1/older".into()] }
        );
        assert_eq!(
            plan(&need(Dev::Gpu(0), 8), &f, &[], NO_MARGIN),
            Verdict::AfterUnloading { unload: vec!["1/older".into(), "1/old".into()] }
        );
        // the margin counts
        let tight = Margins { gpu: 512 << 20, ram: 0 };
        assert_eq!(
            plan(&need(Dev::Gpu(0), 3), &f, &[], tight),
            Verdict::AfterUnloading { unload: vec!["1/older".into()] }
        );
    }

    #[test]
    fn never_a_pinned_a_busy_or_a_remote_model() {
        let mut pinned = model("1/pinned", 9999, 8);
        pinned.pinned = true;
        let mut busy = model("1/busy", 9999, 8);
        busy.processing = Some(1);
        let mut there = model("2/there", 9999, 8);
        there.host = "box".into();
        let f = fleet(vec![pinned, busy, there, model("1/small", 5, 1)], &[1], 16);
        let v = plan(&need(Dev::Gpu(0), 4), &f, &[], NO_MARGIN);
        assert_eq!(v, Verdict::NoRoom { short: BTreeMap::from([(Dev::Gpu(0), 2 * GIB)]), lighter: None });
    }

    #[test]
    fn the_lighter_preset_that_would_fit() {
        let f = fleet(vec![model("1/a", 100, 2)], &[2], 16);
        let lighter = [("normal".to_string(), need(Dev::Gpu(0), 6)), ("lite".to_string(), need(Dev::Gpu(0), 3))];
        let v = plan(&need(Dev::Gpu(0), 10), &f, &lighter, NO_MARGIN);
        assert_eq!(
            v,
            Verdict::NoRoom {
                short: BTreeMap::from([(Dev::Gpu(0), 6 * GIB)]),
                lighter: Some(("lite".into(), vec!["1/a".into()]))
            }
        );
    }

    #[test]
    fn several_gpus_and_the_ram() {
        let f = fleet(vec![model("1/a", 100, 3)], &[4, 6], 2);
        let any_gpu = |gib: u64, split: bool| Need { split, ..need(Dev::Gpus, gib) };
        assert_eq!(plan(&any_gpu(6, false), &f, &[], NO_MARGIN), Verdict::Fits, "the GPU with the most room");
        assert_eq!(plan(&any_gpu(9, true), &f, &[], NO_MARGIN), Verdict::Fits, "split over both");
        assert_eq!(
            plan(&any_gpu(9, false), &f, &[], NO_MARGIN),
            Verdict::NoRoom { short: BTreeMap::from([(Dev::Gpus, 2 * GIB)]), lighter: None }
        );
        assert_eq!(
            plan(&any_gpu(12, true), &f, &[], NO_MARGIN),
            Verdict::AfterUnloading { unload: vec!["1/a".into()] }
        );
        let mut both = need(Dev::Gpu(1), 5);
        both.per_dev.insert(Dev::Ram, 3 * GIB);
        assert_eq!(
            plan(&both, &f, &[], NO_MARGIN),
            Verdict::NoRoom { short: BTreeMap::from([(Dev::Ram, GIB)]), lighter: None }
        );
    }

    #[test]
    fn needs_from_the_router_and_from_the_file() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{"data":[{"id":"a","status":{"value":"unloaded"},"memory":{"status":"measured",
              "min":{"n_ctx":2048,"devices":[{"kind":"device","name":"CUDA0","model":100,"context":10,"compute":5}]},
              "max":{"n_ctx":8192,"devices":[{"kind":"device","name":"CUDA0","model":100,"context":40,"compute":5},
                {"kind":"host","name":"Host","model":7,"context":0,"compute":1}]}}},
              {"id":"b","status":{"value":"unloaded"}}]}"#,
        )
        .unwrap();
        let s = crate::router::parse_models(&v);
        let n = need_measured(&s[0]).unwrap();
        assert_eq!(n.per_dev, BTreeMap::from([(Dev::Gpu(0), 145), (Dev::Ram, 8)]), "the largest context");
        assert_eq!(need_measured(&s[1]), None);
        let file = crate::common::BASE.join(format!("need-{}.gguf", std::process::id()));
        std::fs::write(&file, vec![0u8; 1000]).unwrap();
        let n = need_from_size(&file, true).unwrap();
        assert_eq!((n.per_dev[&Dev::Gpus], n.source, n.split), (1100 + (512 << 20), MemSource::Estimated, true));
        let _ = std::fs::remove_file(&file);
        assert!(need_from_size(Path::new("/no/such.gguf"), false).is_none());
        let fit = crate::preset::Fit {
            ok: true,
            breakdown: vec![],
            verdict: vec!["projected to use 9000 MiB of device memory vs. 11000 MiB of free device memory".into()],
            tail: vec![],
            fitted: String::new(),
        };
        assert_eq!(need_from_fit(&fit, false).unwrap().per_dev[&Dev::Gpus], 9000 << 20);
    }

    #[test]
    fn lighter_tuned_presets() {
        let mut state = crate::common::State::default();
        let m = Path::new("/m/X-Q4_K_M.gguf");
        for name in ["lite", "max", "mine"] {
            crate::preset::put_named(&mut state, m, name, &Default::default());
        }
        assert_eq!(lighter_presets(&state, m, "max"), ["lite"], "no normal saved");
        assert!(lighter_presets(&state, m, "lite").is_empty());
        assert_eq!(lighter_presets(&state, m, "mine"), ["max", "lite"], "not a tuned one: the heaviest first");
    }
}
