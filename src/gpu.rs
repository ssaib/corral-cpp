//! The GPUs and what their drivers report, for the dashboards and for other computers' Corral:
//! nvidia-smi (Linux, Windows), amdgpu's sysfs counters (Linux), an Apple GPU's IOAccelerator
//! statistics (macOS).

#[cfg(target_os = "linux")]
use std::fs;
#[cfg(target_os = "linux")]
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::common::*;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Gpu {
    /// the computer it's in, for one lent over RPC ("" = this one, or the one asked)
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub host: String,
    pub name: String,
    pub used: u64, // MiB
    pub total: u64,
    // what the driver reports besides the memory (None = not reported)
    pub busy: Option<u32>, // utilization, %
    pub temp: Option<u32>, // °C
    pub watts: Option<u32>,
}

impl Gpu {
    /// "87% · 65°C · 310 W": the parts the driver reports ("" = none).
    pub fn load(&self) -> String {
        let mut parts = vec![];
        if let Some(b) = self.busy {
            parts.push(format!("{b}%"));
        }
        if let Some(t) = self.temp {
            parts.push(format!("{t}°C"));
        }
        if let Some(w) = self.watts {
            parts.push(format!("{w} W"));
        }
        parts.join(" · ")
    }
}

/// nvidia-smi's CSV for --query-gpu=name,memory.used,memory.total,utilization.gpu,
/// temperature.gpu,power.draw (a field it can't read is "[N/A]").
pub fn parse_nvidia(csv: &str) -> Vec<Gpu> {
    let mut out = vec![];
    for line in csv.lines() {
        // from the right: the name is the only field that could hold a comma
        let fields: Vec<&str> = line.rsplitn(6, ',').map(str::trim).collect();
        if let [watts, temp, busy, total, used, name] = fields[..] {
            out.push(Gpu {
                host: String::new(),
                name: name.into(),
                used: used.parse().unwrap_or(0),
                total: total.parse().unwrap_or(0),
                busy: busy.parse().ok(),
                temp: temp.parse().ok(),
                watts: watts.parse::<f64>().ok().map(|w| w.round() as u32),
            });
        }
    }
    out
}

/// An amdgpu card from its sysfs folder (/sys/class/drm/cardN/device); None = not amdgpu.
#[cfg(target_os = "linux")]
fn amd_gpu(name: &str, device: &Path) -> Option<Gpu> {
    let number = |p: PathBuf| fs::read_to_string(p).ok()?.trim().parse::<u64>().ok();
    let used = number(device.join("mem_info_vram_used"))?;
    let total = number(device.join("mem_info_vram_total"))?;
    // the sensors: millidegrees and microwatts (power1_average on older kernels)
    let hwmon = fs::read_dir(device.join("hwmon")).into_iter().flatten().flatten().next().map(|e| e.path());
    let sensor = |file: &str| hwmon.as_ref().and_then(|h| number(h.join(file)));
    let watts = sensor("power1_input").or_else(|| sensor("power1_average"));
    Some(Gpu {
        host: String::new(),
        name: format!("amdgpu {name}"),
        used: used >> 20,
        total: total >> 20,
        busy: number(device.join("gpu_busy_percent")).map(|b| b as u32),
        temp: sensor("temp1_input").map(|t| (t / 1000) as u32),
        watts: watts.map(|w| (w / 1_000_000) as u32),
    })
}

/// Apple GPUs, from `ioreg -r -d 1 -w 0 -c IOAccelerator`: one for each accelerator that reports
/// its statistics. They share the computer's memory (`memory`, bytes), which is their total.
#[cfg(any(target_os = "macos", test))]
pub fn parse_ioreg(text: &str, memory: u64) -> Vec<Gpu> {
    let mut out = vec![];
    for entry in text.split("+-o ").skip(1) {
        let value = |key: &str| {
            let prefix = format!("\"{key}\" = ");
            entry.lines().find_map(|l| l.trim().strip_prefix(&prefix).map(str::to_string))
        };
        // {"Device Utilization %"=14,"In use system memory"=360022016,...}
        let Some(stats) = value("PerformanceStatistics") else { continue };
        let stat = |key: &str| {
            let (_, rest) = stats.split_once(&format!("\"{key}\"="))?;
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            digits.parse::<u64>().ok()
        };
        let Some(used) = stat("In use system memory") else { continue };
        let model = value("model").map(|m| m.trim_matches(['<', '>', '"']).to_string());
        out.push(Gpu {
            host: String::new(),
            name: model.unwrap_or_else(|| "Apple GPU".into()),
            used: used >> 20,
            total: memory >> 20,
            busy: stat("Device Utilization %").map(|b| b as u32),
            temp: None,
            watts: None,
        });
    }
    out
}

/// This Mac's GPUs (see `parse_ioreg`).
#[cfg(target_os = "macos")]
fn apple_gpus() -> Vec<Gpu> {
    let args = ["-r", "-d", "1", "-w", "0", "-c", "IOAccelerator"];
    let Ok(out) = capture(Command::new("ioreg").args(args), Duration::from_secs(5)) else {
        return vec![];
    };
    let mut memory: u64 = 0;
    let mut size = std::mem::size_of::<u64>();
    let name = c"hw.memsize".as_ptr();
    unsafe { libc::sysctlbyname(name, (&raw mut memory).cast(), &mut size, std::ptr::null_mut(), 0) };
    parse_ioreg(&out.stdout, memory)
}

/// GPUs: nvidia-smi (Linux/Windows), amdgpu's sysfs counters (Linux), Apple's GPUs (macOS). Also
/// the MiB that process `pid` holds (NVIDIA only).
pub(crate) fn gpus(pid: u32) -> (Vec<Gpu>, Option<u64>) {
    let mut out = vec![];
    let mut mine = None;
    if which("nvidia-smi").is_some() {
        let q = |a: &str| {
            capture(Command::new("nvidia-smi").args([a, "--format=csv,noheader,nounits"]), Duration::from_secs(5))
                .map_or(String::new(), |o| o.stdout)
        };
        out = parse_nvidia(&q("--query-gpu=name,memory.used,memory.total,utilization.gpu,temperature.gpu,power.draw"));
        let apps = q("--query-compute-apps=pid,used_memory");
        let used = apps.lines().filter_map(|l| l.split_once(',')).filter(|(p, _)| p.trim() == pid.to_string());
        mine = used.map(|(_, m)| m.trim().parse::<u64>().unwrap_or(0)).reduce(|a, b| a + b);
    }
    #[cfg(target_os = "linux")]
    for e in fs::read_dir("/sys/class/drm").into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let card = name.starts_with("card") && !name.contains('-'); // card1, not its card1-DP-1 outputs
        if card && let Some(g) = amd_gpu(&name, &e.path().join("device")) {
            out.push(g);
        }
    }
    #[cfg(target_os = "macos")]
    out.extend(apple_gpus());
    (out, mine)
}
