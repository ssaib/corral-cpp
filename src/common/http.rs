//! HTTP: the shared agent, proxies, JSON requests and resumable, verified downloads.

use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};

use super::*;

fn agent(proxy: Option<ureq::Proxy>) -> ureq::Agent {
    let b = ureq::AgentBuilder::new()
        .user_agent("corral")
        .timeout_connect(Duration::from_secs(30))
        .timeout_read(Duration::from_secs(60))
        .redirect_auth_headers(ureq::RedirectAuthHeaders::SameHost)
        .try_proxy_from_env(false);
    match proxy {
        Some(p) => b.proxy(p),
        None => b,
    }
    .build()
}

/// Direct agent, never proxied: for the local server (127.0.0.1 / localhost).
pub static HTTP: LazyLock<ureq::Agent> = LazyLock::new(|| agent(None));

/// Internet agents for http:// and https:// URLs, each through its proxy from the environment
/// when there is one.
// ponytail: ureq 2 speaks http:// and socks:// proxies only; an https:// proxy URL is ignored (direct).
static VIA_HTTP: LazyLock<ureq::Agent> = LazyLock::new(|| proxied(false));
static VIA_HTTPS: LazyLock<ureq::Agent> = LazyLock::new(|| proxied(true));

fn proxied(https: bool) -> ureq::Agent {
    let env = |k: &str| env::var(k).ok();
    agent(proxy_env(https, &env).and_then(|p| ureq::Proxy::new(p).ok()))
}

/// curl's rules: https URLs use HTTPS_PROXY then ALL_PROXY, http URLs HTTP_PROXY then ALL_PROXY;
/// upper or lower case (lower first, like curl).
pub fn proxy_env(https: bool, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let names: &[&str] = if https { &["https_proxy", "HTTPS_PROXY"] } else { &["http_proxy", "HTTP_PROXY"] };
    names.iter().chain(&["all_proxy", "ALL_PROXY"]).find_map(|k| env(k).filter(|v| !v.trim().is_empty()))
}

/// NO_PROXY: comma-separated hosts or domain suffixes ("example.com", ".example.com", "*" = all);
/// loopback is always direct.
pub fn no_proxy(host: &str, list: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    if host == "localhost" || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback()) {
        return true;
    }
    list.split(',').map(|e| e.trim().trim_start_matches("*.").trim_start_matches('.').to_ascii_lowercase()).any(|e| {
        let e = e.split(':').next().unwrap_or("");
        e == "*" || (!e.is_empty() && (host == e || host.ends_with(&format!(".{e}"))))
    })
}

/// GET to the Internet, honouring HTTPS_PROXY / HTTP_PROXY / ALL_PROXY / NO_PROXY.
pub fn get(url: &str) -> ureq::Request {
    #[cfg(test)]
    let url = crate::fake::local(url); // tests never reach the Internet
    #[cfg(test)]
    let url = url.as_str();
    let https = url.starts_with("https:");
    let host = url.split("://").nth(1).unwrap_or("").split(['/', '?']).next().unwrap_or("");
    let host = host.rsplit('@').next().unwrap_or(host);
    let host = if host.starts_with('[') {
        host.split(']').next().unwrap_or(host)
    } else {
        host.split(':').next().unwrap_or(host)
    };
    let list = env::var("no_proxy").or_else(|_| env::var("NO_PROXY")).unwrap_or_default();
    let agent: &ureq::Agent = if no_proxy(host, &list) {
        &HTTP
    } else if https {
        &VIA_HTTPS
    } else {
        &VIA_HTTP
    };
    agent.get(url)
}

pub fn get_json<T: DeserializeOwned>(req: ureq::Request) -> Result<T, String> {
    req.call().map_err(|e| e.to_string())?.into_json().map_err(|e| e.to_string())
}

/// Download progress, reported about 10 times a second.
pub enum Dl {
    /// resuming: hashing the part already on disk (bytes hashed, part size)
    Verify(u64, u64),
    /// receiving (bytes on disk, total; 0 = unknown)
    Get(u64, u64),
}

/// Download `req` into `dest` through `dest.part` (resumed when present), reporting to `on`;
/// `on` returning false cancels (the .part stays for the next try).
/// `expected` > 0 and an existing file of that size = nothing to do (not re-hashed).
/// The resume sends If-Range with the ETag saved in `dest.part.etag`: a changed remote file
/// comes back whole (200) instead of being appended. `sha256` (hex) is checked at the end;
/// on mismatch the file is deleted.
#[allow(clippy::result_large_err)] // cold path; callers match on the status code
pub fn download(
    req: ureq::Request,
    dest: &Path,
    expected: u64,
    sha256: Option<&str>,
    on: &mut dyn FnMut(Dl) -> bool,
) -> Result<(), ureq::Error> {
    if expected > 0 && fs::metadata(dest).is_ok_and(|m| m.len() == expected) {
        return Ok(());
    }
    let cancelled = || io::Error::new(io::ErrorKind::Interrupted, tr!("cancelled", "annullato"));
    let part = dest.with_file_name(format!("{}.part", fname(&ps(dest))));
    let etag_file = dest.with_file_name(format!("{}.part.etag", fname(&ps(dest))));
    let etag = fs::read_to_string(&etag_file).unwrap_or_default();
    // no validator = no way to tell the remote file is the same one: start over
    let have = if etag.is_empty() { 0 } else { fs::metadata(&part).map_or(0, |m| m.len()) };
    let ranged =
        if have > 0 { req.clone().set("Range", &format!("bytes={have}-")).set("If-Range", &etag) } else { req.clone() };
    let resp = match ranged.call() {
        Err(ureq::Error::Status(416, _)) => {
            fs::remove_file(&part)?;
            let _ = fs::remove_file(&etag_file);
            return download(req, dest, expected, sha256, on);
        }
        r => r?,
    };
    let start = if resp.status() == 206 { have } else { 0 };
    if start == 0 {
        match resp.header("ETag") {
            Some(e) => fs::write(&etag_file, e)?,
            None => {
                let _ = fs::remove_file(&etag_file);
            }
        }
    }
    let total = resp.header("Content-Length").and_then(|v| v.parse::<u64>().ok()).map_or(expected, |n| n + start);
    let mut hash = Sha256::new();
    let mut buf = vec![0; 1 << 20];
    let mut last = Instant::now(); // last progress report
    let mut f = if start > 0 {
        // resuming: the part already on disk goes into the hash first
        let mut old = File::open(&part)?.take(start);
        let mut seen = 0;
        on(Dl::Verify(0, start));
        loop {
            let n = old.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
            seen += n as u64;
            if last.elapsed() >= Duration::from_millis(100) {
                if !on(Dl::Verify(seen, start)) {
                    return Err(cancelled().into());
                }
                last = Instant::now();
            }
        }
        OpenOptions::new().append(true).open(&part)?
    } else {
        File::create(&part)?
    };
    let mut body = resp.into_reader();
    let mut done = start;
    on(Dl::Get(done, total));
    loop {
        let n = body.read(&mut buf)?;
        if n == 0 {
            break;
        }
        f.write_all(&buf[..n])?;
        hash.update(&buf[..n]);
        done += n as u64;
        if last.elapsed() >= Duration::from_millis(100) {
            if !on(Dl::Get(done, total)) {
                return Err(cancelled().into());
            }
            last = Instant::now();
        }
    }
    on(Dl::Get(done, total));
    if total > 0 && done < total {
        return Err(
            io::Error::new(io::ErrorKind::UnexpectedEof, tr!("download interrupted", "download interrotto")).into()
        );
    }
    drop(f);
    let _ = fs::remove_file(&etag_file);
    let got = format!("{:x}", hash.finalize());
    if let Some(want) = sha256
        && !want.eq_ignore_ascii_case(&got)
    {
        fs::remove_file(&part)?;
        return Err(io::Error::other(tr!(
            "corrupt file (different sha256), deleted: try again",
            "file corrotto (sha256 diverso), cancellato: riprova"
        ))
        .into());
    }
    fs::rename(&part, dest)?;
    Ok(())
}
