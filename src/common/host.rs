//! The few host facts std doesn't expose: free RAM, free disk, local time.

#[cfg(target_os = "linux")]
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(windows)]
#[repr(C)]
struct MemoryStatusEx {
    len: u32,
    load: u32,
    total_phys: u64,
    avail_phys: u64,
    total_pagefile: u64,
    avail_pagefile: u64,
    total_virtual: u64,
    avail_virtual: u64,
    avail_extended: u64,
}

#[cfg(windows)]
#[repr(C)]
#[derive(Default)]
struct WinTime {
    year: u16,
    month: u16,
    weekday: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    millis: u16,
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GlobalMemoryStatusEx(m: *mut MemoryStatusEx) -> i32;
    fn GetDiskFreeSpaceExW(dir: *const u16, avail: *mut u64, total: *mut u64, free: *mut u64) -> i32;
    fn GetLocalTime(t: *mut WinTime);
    #[allow(dead_code)] // API for the screens, not wired yet
    fn GetFileInformationByHandle(file: *mut std::ffi::c_void, info: *mut FileInfo) -> i32;
}

#[cfg(windows)]
#[repr(C)]
#[derive(Default)]
#[allow(dead_code)] // API for the screens, not wired yet
struct FileInfo {
    attributes: u32,
    times: [u32; 6], // creation, last access, last write
    volume: u32,
    size_high: u32,
    size_low: u32,
    links: u32,
    index_high: u32,
    index_low: u32,
}

/// The identity of a file: (volume, file number). Two paths with the same one are the same file
/// (hard links, or a link followed); the same volume is what a hard link needs.
#[cfg(unix)]
#[allow(dead_code)] // API for the screens, not wired yet
pub fn file_id(p: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(p).ok()?;
    Some((m.dev(), m.ino()))
}

#[cfg(windows)]
#[allow(dead_code)] // API for the screens, not wired yet
pub fn file_id(p: &Path) -> Option<(u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    let f = std::fs::File::open(p).ok()?;
    let mut info = FileInfo::default();
    let ok = unsafe { GetFileInformationByHandle(f.as_raw_handle().cast(), &mut info) };
    (ok != 0).then(|| (u64::from(info.volume), (u64::from(info.index_high) << 32) | u64::from(info.index_low)))
}

#[cfg(not(any(unix, windows)))]
#[allow(dead_code)] // API for the screens, not wired yet
pub fn file_id(_: &Path) -> Option<(u64, u64)> {
    None
}

/// RAM the OS could hand out now, in bytes (0 = unknown).
#[cfg(target_os = "linux")]
pub fn ram_available() -> u64 {
    fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|s| {
            s.lines().find_map(|l| l.strip_prefix("MemAvailable:")?.split_whitespace().next()?.parse::<u64>().ok())
        })
        .map_or(0, |kib| kib * 1024)
}

#[cfg(target_os = "macos")]
pub fn ram_available() -> u64 {
    use std::process::Command;
    use std::time::Duration;

    use super::capture;

    // psutil's "available" = free_count + inactive; vm_stat prints free_count minus the speculative pages
    let Ok(out) = capture(&mut Command::new("vm_stat"), Duration::from_secs(5)) else {
        return 0;
    };
    let page = out.stdout.split("page size of ").nth(1).and_then(|s| s.split_whitespace().next()?.parse().ok());
    let pages = |k: &str| {
        out.stdout
            .lines()
            .find_map(|l| l.strip_prefix(k)?.trim().trim_end_matches('.').parse::<u64>().ok())
            .unwrap_or(0)
    };
    (pages("Pages free:") + pages("Pages speculative:") + pages("Pages inactive:")) * page.unwrap_or(4096)
}

#[cfg(windows)]
pub fn ram_available() -> u64 {
    let mut m: MemoryStatusEx = unsafe { std::mem::zeroed() };
    m.len = size_of::<MemoryStatusEx>() as u32;
    if unsafe { GlobalMemoryStatusEx(&mut m) } != 0 { m.avail_phys } else { 0 }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub fn ram_available() -> u64 {
    0
}

/// Free space for the current user on the volume holding `p`.
#[cfg(unix)]
#[allow(clippy::useless_conversion)] // field widths differ between Linux and macOS
// ponytail: macOS statvfs block counts are 32-bit, so a volume with > 16 TiB free may read low; use statfs
// there if that ever matters
pub fn disk_free(p: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::statvfs(c.as_ptr(), &mut s) } == 0).then(|| u64::from(s.f_bavail) * u64::from(s.f_frsize))
}

#[cfg(windows)]
pub fn disk_free(p: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = p.as_os_str().encode_wide().chain([0]).collect();
    let mut avail = 0;
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, std::ptr::null_mut(), std::ptr::null_mut()) };
    (ok != 0).then_some(avail)
}

/// Local wall clock: [year, month, day, hour, minute, second].
#[cfg(unix)]
fn local_now() -> [i32; 6] {
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&libc::time(std::ptr::null_mut()), &mut tm) };
    [tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec]
}

#[cfg(windows)]
fn local_now() -> [i32; 6] {
    let mut t = WinTime::default();
    unsafe { GetLocalTime(&mut t) };
    [t.year, t.month, t.day, t.hour, t.minute, t.second].map(i32::from)
}

/// Seconds since 1970 (run files, caches, news dates).
pub fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// "%F %T"
pub fn stamp() -> String {
    let [y, mo, d, h, mi, s] = local_now();
    format!("{y}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
}

/// "%H:%M:%S"
pub fn clock() -> String {
    let [.., h, mi, s] = local_now();
    format!("{h:02}:{mi:02}:{s:02}")
}

/// "%Y%m%d-%H%M%S", for file names
pub fn file_stamp() -> String {
    let [y, mo, d, h, mi, s] = local_now();
    format!("{y}{mo:02}{d:02}-{h:02}{mi:02}{s:02}")
}
