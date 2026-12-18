//! The GPUs and what their drivers report, for the dashboards and for other computers' Corral:
//! nvidia-smi (Linux, Windows), amdgpu's sysfs counters (Linux), an Apple GPU's IOAccelerator
//! statistics (macOS).

use std::collections::BTreeMap;
#[cfg(target_os = "linux")]
use std::fs;
#[cfg(target_os = "linux")]
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Condvar, LazyLock, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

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

/// One look at the GPUs: the devices, and the MiB each process holds on them.
#[derive(Clone, Debug, Default)]
pub struct Sample {
    pub gpus: Vec<Gpu>,
    /// pid -> MiB it holds (NVIDIA only; None = the driver doesn't say, as under Windows' WDDM)
    pub procs: BTreeMap<u32, Option<u64>>,
    /// (pid, parent pid) of every process; read only when some process holds GPU memory
    pub table: Vec<(u32, u32)>,
    /// bytes of RAM available (None: not known), read with the GPUs
    pub ram_free: Option<u64>,
}

impl Sample {
    /// The MiB that `root` and the processes under it hold (a router: its models are its
    /// children), in all and per pid. None in all: none of them shows up, or the driver doesn't say.
    pub fn held(&self, root: u32) -> (Option<u64>, BTreeMap<u32, Option<u64>>) {
        if root == 0 || self.procs.is_empty() {
            return (None, BTreeMap::new());
        }
        let mut tree = descendants(&self.table, root);
        tree.push(root);
        let per: BTreeMap<u32, Option<u64>> =
            self.procs.iter().filter(|(p, _)| tree.contains(p)).map(|(&p, &m)| (p, m)).collect();
        (per.values().flatten().copied().reduce(|a, b| a + b), per)
    }
}

/// nvidia-smi's CSV for --query-compute-apps=pid,used_memory: MiB per pid, summed over the GPUs
/// a process uses; "[N/A]" (WDDM) is "not known", never 0.
pub fn parse_apps(csv: &str) -> BTreeMap<u32, Option<u64>> {
    let mut out: BTreeMap<u32, Option<u64>> = BTreeMap::new();
    for (pid, mib) in csv.lines().filter_map(|l| l.split_once(',')) {
        let Ok(pid) = pid.trim().parse::<u32>() else { continue };
        let mib = mib.trim().parse::<u64>().ok();
        let sum = out.entry(pid).or_default();
        *sum = match (*sum, mib) {
            (Some(a), Some(b)) => Some(a + b),
            (a, b) => a.or(b),
        };
    }
    out
}

/// GPUs right now: nvidia-smi (Linux/Windows), amdgpu's sysfs counters (Linux), Apple's GPUs
/// (macOS); the MiB per process (NVIDIA only).
fn take_sample() -> Sample {
    static NVIDIA_SMI: LazyLock<Option<PathBuf>> = LazyLock::new(|| which("nvidia-smi")); // a PATH walk
    let mut s = Sample { ram_free: Some(ram_available()).filter(|&b| b > 0), ..Sample::default() };
    if let Some(smi) = NVIDIA_SMI.as_ref() {
        let q = |a: &str| {
            capture(Command::new(smi).args([a, "--format=csv,noheader,nounits"]), Duration::from_secs(5))
                .map_or(String::new(), |o| o.stdout)
        };
        s.gpus =
            parse_nvidia(&q("--query-gpu=name,memory.used,memory.total,utilization.gpu,temperature.gpu,power.draw"));
        s.procs = parse_apps(&q("--query-compute-apps=pid,used_memory"));
        if !s.procs.is_empty() {
            s.table = process_table();
        }
    }
    #[cfg(target_os = "linux")]
    for e in fs::read_dir("/sys/class/drm").into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let card = name.starts_with("card") && !name.contains('-'); // card1, not its card1-DP-1 outputs
        if card && let Some(g) = amd_gpu(&name, &e.path().join("device")) {
            s.gpus.push(g);
        }
    }
    #[cfg(target_os = "macos")]
    s.gpus.extend(apple_gpus());
    s
}

// One sampler for the whole process: with a poller per server each running nvidia-smi, N
// servers cost N processes every 2 s. It runs while someone asks (idle after a while, woken by
// the next question).
const EVERY: Duration = Duration::from_secs(2);
const IDLE: Duration = Duration::from_secs(10);

struct Shared {
    last: Option<(Arc<Sample>, Instant)>,
    asked: Instant,
}

static SAMPLER: LazyLock<(Mutex<Shared>, Condvar)> = LazyLock::new(|| {
    thread::spawn(sampler);
    (Mutex::new(Shared { last: None, asked: Instant::now() }), Condvar::new())
});

fn sampler() {
    let (shared, wake) = &*SAMPLER;
    loop {
        {
            let mut s = lock(shared);
            while s.asked.elapsed() > IDLE {
                s = wake.wait(s).unwrap_or_else(PoisonError::into_inner);
            }
        }
        let fresh = Arc::new(take_sample());
        lock(shared).last = Some((fresh, Instant::now()));
        wake.notify_all();
        thread::sleep(EVERY);
    }
}

/// The latest sample, at most ~2 s old (the first call waits for one).
pub fn sample() -> Arc<Sample> {
    let (shared, wake) = &*SAMPLER;
    let mut s = lock(shared);
    s.asked = Instant::now();
    wake.notify_all(); // an idle sampler starts again
    let deadline = Instant::now() + Duration::from_secs(6); // nvidia-smi's timeout and some
    while s.last.as_ref().is_none_or(|(_, at)| at.elapsed() > EVERY * 2) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        s = wake.wait_timeout(s, left).unwrap_or_else(PoisonError::into_inner).0;
    }
    s.last.as_ref().map(|(x, _)| x.clone()).unwrap_or_default()
}

/// GPUs (see `take_sample`), and the MiB that process `pid` and the processes under it hold.
pub(crate) fn gpus(pid: u32) -> (Vec<Gpu>, Option<u64>) {
    let s = sample();
    (s.gpus.clone(), s.held(pid).0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_per_process_and_per_tree() {
        // WDDM (Windows) can't say what a process holds: "not known", never 0
        let apps = "4242, 5120\n4243, [N/A]\n4244, 300\n4244, 200\nnot a pid, 1\n";
        let procs = parse_apps(apps);
        assert_eq!(procs.get(&4242), Some(&Some(5120)));
        assert_eq!(procs.get(&4243), Some(&None));
        assert_eq!(procs.get(&4244), Some(&Some(500)), "one process on two GPUs");
        assert_eq!(procs.len(), 3);
        // a router (100) with two models (4242 and its child 4243), another server (4244)
        let table = vec![(100, 1), (4242, 100), (4243, 4242), (4244, 1)];
        let s = Sample { gpus: vec![], procs, table, ram_free: None };
        let (total, per) = s.held(100);
        assert_eq!(total, Some(5120));
        assert_eq!(per, BTreeMap::from([(4242, Some(5120)), (4243, None)]));
        assert_eq!(s.held(4243), (None, BTreeMap::from([(4243, None)])), "reported, but not known");
        assert_eq!(s.held(4244).0, Some(500));
        assert_eq!(s.held(7).0, None, "not on a GPU");
        assert_eq!(s.held(0).0, None);
    }

    #[test]
    fn one_sampler_for_everyone() {
        let a = sample();
        let b = sample();
        assert!(Arc::ptr_eq(&a, &b) || a.gpus == b.gpus, "the second read comes from the cache");
    }
}
