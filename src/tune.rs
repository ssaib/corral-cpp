//! «ottimizza»: three presets of one model sized for this computer, from how much memory they
//! take: lite leaves a quarter of the VRAM free, normal is balanced, max takes the longest context
//! that fits. Each is sized by llama-fit-params, measured with llama-bench, then saved as the
//! model's presets "lite", "normal" and "max".

use std::path::Path;

use crate::common::*;
use crate::installs::Install;
use crate::preset::{self, Fit};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tier {
    Lite,
    Normal,
    Max,
}

pub const TIERS: [Tier; 3] = [Tier::Lite, Tier::Normal, Tier::Max];

impl Tier {
    /// Also the name of the preset it's saved as.
    pub fn name(self) -> &'static str {
        match self {
            Tier::Lite => "lite",
            Tier::Normal => "normal",
            Tier::Max => "max",
        }
    }

    pub fn desc(self) -> &'static str {
        match self {
            Tier::Lite => tr!(
                "little memory: leaves a quarter of the VRAM free for other things",
                "poca memoria: lascia un quarto della VRAM libero per altro"
            ),
            Tier::Normal => tr!(
                "balanced: up to 32k of context, all on the GPU if it fits",
                "bilanciato: fino a 32k di contesto, tutto in GPU se ci sta"
            ),
            Tier::Max => tr!(
                "the longest context that fits, faster prompts",
                "il contesto più lungo che entra, prompt più veloci"
            ),
        }
    }

    pub(crate) fn color(self) -> u32 {
        match self {
            Tier::Lite => CYAN,
            Tier::Normal => LOAD,
            Tier::Max => SRV,
        }
    }
}

/// The preset keys a tier decides; the rest of `base` (alias, port, sampling, device…) stays.
const TUNED: [&str; 15] = [
    "ctx",
    "ngl",
    "ts",
    "ot",
    "fit",
    "fit_target",
    "fit_ctx",
    "fa",
    "ctk",
    "ctv",
    "batch",
    "ubatch",
    "np",
    "cpu_moe",
    "n_cpu_moe",
];

/// A quarter of the VRAM of the biggest GPU, in steps of 256 MiB and at least the auto-fit's own
/// default margin (1024 MiB).
pub fn quarter(vram_mib: u64) -> u64 {
    let steps = (vram_mib / 4 + 128) / 256;
    (steps * 256).max(1024)
}

/// How to size a tier: the presets to try in order (the first that llama-fit-params keeps whole
/// in VRAM wins, else the last one that fits at all) and the longest context it may keep.
#[derive(Clone)]
pub struct Plan {
    pub attempts: Vec<Preset>,
    pub max_ctx: Option<u32>,
}

/// The plan of `tier` over `base`. The attempts leave the context ("0", the model's own) and the
/// layers in VRAM to the auto-fit, which lowers them to what fits; `fit_ctx` is how far it may
/// lower the context before it moves layers to the CPU instead. A full-precision KV cache comes
/// first, then q8_0 (half the memory for the same context, with a negligible loss).
/// `train_ctx`: the model's training context (0 = unknown); `vram_mib`: its biggest GPU.
pub fn plan(tier: Tier, base: &Preset, train_ctx: u32, vram_mib: u64) -> Plan {
    let mut start = base.clone();
    for f in preset::FIELDS.iter().filter(|f| TUNED.contains(&f.key)) {
        start.insert(f.key.into(), f.default.into());
    }
    let capped = |n: u32| if train_ctx > 0 { n.min(train_ctx) } else { n };
    let attempt = |kv: &str, min_ctx: Option<u32>, extra: &[(&str, String)]| {
        let mut p = start.clone();
        p.insert("ctk".into(), kv.into());
        p.insert("ctv".into(), kv.into());
        // a quantized V cache needs flash attention; a full one leaves it to llama.cpp (not every
        // backend has it for every model)
        p.insert("fa".into(), if kv == "f16" { "auto" } else { "on" }.into());
        if let Some(n) = min_ctx {
            p.insert("fit_ctx".into(), n.to_string());
        }
        for (k, v) in extra {
            p.insert(k.to_string(), v.clone());
        }
        p
    };
    match tier {
        // a fixed short context, and a quarter of the VRAM left alone: layers go to the CPU if needed
        Tier::Lite => {
            let mut extra = vec![("ctx", capped(8192).to_string()), ("np", "1".to_string())];
            if vram_mib > 0 {
                extra.push(("fit_target", quarter(vram_mib).to_string()));
            }
            Plan { attempts: vec![attempt("q8_0", None, &extra)], max_ctx: None }
        }
        // 32k, all in VRAM if a quantized cache or a shorter context gets it there
        Tier::Normal => {
            let n = capped(32768);
            let short = capped(8192);
            let attempts =
                vec![attempt("f16", Some(n), &[]), attempt("q8_0", Some(n), &[]), attempt("q8_0", Some(short), &[])];
            Plan { attempts, max_ctx: Some(n) }
        }
        // the longest context that fits, a small margin, bigger batches for faster prompts
        Tier::Max => {
            let extra = [("ubatch", "1024".to_string()), ("fit_target", "512".to_string())];
            let mut attempts = vec![];
            if train_ctx > 0 {
                attempts.push(attempt("f16", Some(train_ctx), &extra)); // the whole context, full precision
            }
            attempts.push(attempt("q8_0", None, &extra));
            Plan { attempts, max_ctx: None }
        }
    }
}

/// llama-fit-params kept the whole model in VRAM: no layer and no tensor moved to the CPU.
/// `layers`: the model's blocks (0 = unknown); llama.cpp counts one more, the output layer.
pub fn all_on_gpu(p: &Preset, layers: u32) -> bool {
    let ot = p.get("ot").map_or("", String::as_str);
    let ngl = p.get("ngl").map_or("", String::as_str);
    let every_layer = match ngl {
        "" | "auto" | "all" => true,
        n => layers > 0 && n.parse::<u32>().is_ok_and(|n| n > layers),
    };
    every_layer && ot.is_empty()
}

static RE_PROJECTED: std::sync::LazyLock<regex::Regex> =
    re!(r"projected to use (\d+) MiB of device memory vs\. (\d+) MiB of free device memory");

/// The VRAM llama-fit-params expects the settings to take, and the free VRAM, in MiB.
pub fn projected(fit: &Fit) -> Option<(u64, u64)> {
    let m = fit.verdict.iter().rev().find_map(|l| RE_PROJECTED.captures(l))?;
    Some((m[1].parse().ok()?, m[2].parse().ok()?))
}

/// Why llama-fit-params gave up, in one line.
fn failure(fit: &Fit) -> String {
    let last = fit.tail.iter().rev().find(|l| !l.trim().is_empty());
    let no_fit =
        tr!("llama-fit-params can't make it fit in memory", "llama-fit-params non riesce a farlo entrare in memoria");
    last.map_or(no_fit.into(), |l| clip(l.trim(), 120))
}

/// The values of a tier: each attempt through llama-fit-params (see `plan`), the context cut to
/// the plan's longest, then one more pass with everything fixed for the VRAM it takes.
/// Blocking: about a second per pass.
pub fn fit_tier(
    inst: &Install,
    model: &Path,
    plan: &Plan,
    layers: u32,
) -> Result<(Preset, Option<(u64, u64)>), String> {
    let mut chosen: Option<Preset> = None;
    let mut error = String::from(tr!("no attempts", "nessun tentativo"));
    for p in &plan.attempts {
        let fit = preset::fit_params(inst, model, p)?;
        if !fit.ok {
            error = failure(&fit);
            continue;
        }
        let mut fitted = p.clone();
        preset::apply_fit(&mut fitted, &fit.fitted);
        let whole = all_on_gpu(&fitted, layers);
        chosen = Some(fitted);
        if whole {
            break;
        }
    }
    let Some(mut fitted) = chosen else { return Err(error) };
    let ctx: u32 = fitted.get("ctx").and_then(|c| c.parse().ok()).unwrap_or(0);
    if let Some(max) = plan.max_ctx
        && (ctx == 0 || ctx > max)
    {
        fitted.insert("ctx".into(), max.to_string()); // less context only frees memory
    }
    fitted.insert("fit_ctx".into(), String::new()); // the context is fixed now
    let check = preset::fit_params(inst, model, &fitted)?;
    if !check.ok {
        return Err(failure(&check));
    }
    Ok((fitted, projected(&check)))
}

/// Store the tiers as presets of `model`, replacing ones with the same name, and select `chosen`.
/// A model with no saved preset yet keeps its "default" next to them.
pub fn save(state: &mut State, model: &Path, tiers: &[(Tier, &Preset)], chosen: Tier) -> Result<(), String> {
    if !state.presets.contains_key(&ps(model)) {
        let current = preset::get_preset(state, model);
        preset::put_named(state, model, DEFAULT_PRESET, &current);
    }
    for (tier, p) in tiers {
        preset::put_named(state, model, tier.name(), p);
    }
    preset::select_preset(state, model, chosen.name());
    save_state(state)
}
