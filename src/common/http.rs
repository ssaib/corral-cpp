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
    agent_with(proxy, Duration::from_secs(60))
}

fn agent_with(proxy: Option<ureq::Proxy>, read: Duration) -> ureq::Agent {
    let b = ureq::AgentBuilder::new()
        .user_agent("corral")
        .timeout_connect(Duration::from_secs(30))
        .timeout_read(read)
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

/// How long a streamed answer may stay silent: a router loading a big model, or several answers
/// sharing one CPU over a long prompt, can send nothing for minutes before the first token.
pub const STREAM_SILENCE: Duration = Duration::from_secs(30 * 60);

/// `HTTP` for streamed answers (the arena, the speculative benchmark): see `STREAM_SILENCE`.
pub static HTTP_STREAM: LazyLock<ureq::Agent> = LazyLock::new(|| agent_with(None, STREAM_SILENCE));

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
        Err(ureq::Error::Status(416, r)) => {
            // the part is already whole (a rename that failed last time): check it and move it in
            let total = r.header("Content-Range").and_then(|v| v.strip_prefix("bytes */")?.trim().parse::<u64>().ok());
            if total == Some(have) {
                let mut hash = Sha256::new();
                let mut f = File::open(&part)?;
                let mut buf = vec![0; 1 << 20];
                let mut seen = 0;
                loop {
                    let n = f.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    hash.update(&buf[..n]);
                    seen += n as u64;
                    if !on(Dl::Verify(seen, have)) {
                        return Err(cancelled().into());
                    }
                }
                drop(f);
                if sha256.is_none_or(|w| w.eq_ignore_ascii_case(&format!("{:x}", hash.finalize()))) {
                    return finish(&part, dest, &etag_file).map_err(Into::into);
                }
            }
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
    let got = format!("{:x}", hash.finalize());
    if let Some(want) = sha256
        && !want.eq_ignore_ascii_case(&got)
    {
        fs::remove_file(&part)?;
        let _ = fs::remove_file(&etag_file);
        return Err(io::Error::other(tr!(
            "corrupt file (different sha256), deleted: try again",
            "file corrotto (sha256 diverso), cancellato: riprova"
        ))
        .into());
    }
    finish(&part, dest, &etag_file).map_err(Into::into)
}

/// Move a verified part over `dest`; its ETag goes only once that worked. When `dest` can't be
/// replaced (on Windows: a model a running server has open) the part and its ETag stay, so the
/// next try only checks them instead of downloading again.
fn finish(part: &Path, dest: &Path, etag_file: &Path) -> io::Result<()> {
    if let Err(e) = rename_patient(part, dest) {
        return Err(io::Error::new(
            e.kind(),
            trf!(
                "can't replace {}: the model is in use by a running server: stop it and retry ({e})",
                "impossibile sostituire {}: il modello è in uso da un server attivo: fermalo e riprova ({e})",
                fname(&ps(dest))
            ),
        ));
    }
    let _ = fs::remove_file(etag_file);
    Ok(())
}

/// `fs::rename`, which on Windows tries again for about two seconds when access is denied: an
/// antivirus scanning a file just written holds it for a moment. A file a server keeps open still
/// fails, only later.
pub fn rename_patient(from: &Path, to: &Path) -> io::Result<()> {
    patient(|| fs::rename(from, to))
}

/// `fs::remove_dir_all`, as patient as `rename_patient`: an exe that has just exited stays locked
/// for a moment on Windows.
pub fn remove_dir_patient(dir: &Path) -> io::Result<()> {
    patient(|| fs::remove_dir_all(dir))
}

fn patient(f: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    let waits: &[u64] = if cfg!(windows) { &[50, 100, 200, 400, 800] } else { &[] };
    retry_denied(f, waits)
}

/// `f`, tried again after each of `waits_ms` while it fails with "access denied".
pub fn retry_denied(mut f: impl FnMut() -> io::Result<()>, waits_ms: &[u64]) -> io::Result<()> {
    let mut waits = waits_ms.iter();
    loop {
        match f() {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => match waits.next() {
                Some(ms) => std::thread::sleep(Duration::from_millis(*ms)),
                None => return Err(e),
            },
            r => return r,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::*;

    /// "access denied" (a file of an exe that just exited, still locked on Windows) is tried again
    /// after each wait; any other error, or no waits left, is the answer.
    #[test]
    fn removing_retries_access_denied_only() {
        use std::io::{Error, ErrorKind};
        let mut calls = 0;
        let r = retry_denied(
            || {
                calls += 1;
                if calls < 3 { Err(Error::from(ErrorKind::PermissionDenied)) } else { Ok(()) }
            },
            &[1, 1, 1],
        );
        assert!(r.is_ok() && calls == 3, "{r:?} after {calls}");
        let mut calls = 0;
        let r = retry_denied(
            || {
                calls += 1;
                Err(Error::from(ErrorKind::NotFound))
            },
            &[1, 1],
        );
        assert_eq!((r.unwrap_err().kind(), calls), (ErrorKind::NotFound, 1));
        let mut calls = 0;
        let r = retry_denied(
            || {
                calls += 1;
                Err(Error::from(ErrorKind::PermissionDenied))
            },
            &[1, 1],
        );
        assert_eq!((r.unwrap_err().kind(), calls), (ErrorKind::PermissionDenied, 3));
    }

    /// Serves `body` with ETag "v1", Range honoured only when If-Range matches; a range past the
    /// end answers 416 with Content-Range "bytes */len", like Hugging Face's CDN.
    fn serve(body: &'static str) -> String {
        let srv = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{}/f", srv.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut c in srv.incoming().flatten() {
                let (mut req, mut b) = (Vec::new(), [0; 1]);
                while !req.ends_with(b"\r\n\r\n") && c.read(&mut b).unwrap_or(0) == 1 {
                    req.push(b[0]);
                }
                let req = String::from_utf8_lossy(&req).to_lowercase();
                let from = req
                    .split("range: bytes=")
                    .nth(1)
                    .and_then(|r| r.split('-').next()?.parse::<usize>().ok())
                    .filter(|_| req.contains("if-range: \"v1\""));
                let head = |code: &str, extra: &str, len: usize| {
                    format!("HTTP/1.1 {code}\r\nETag: \"v1\"\r\n{extra}Content-Length: {len}\r\n\r\n")
                };
                let out = match from {
                    Some(n) if n >= body.len() => {
                        head("416 Range Not Satisfiable", &format!("Content-Range: bytes */{}\r\n", body.len()), 0)
                    }
                    Some(n) => head("206 Partial", "", body.len() - n) + &body[n..],
                    None => head("200 OK", "", body.len()) + body,
                };
                let _ = c.write_all(out.as_bytes());
            }
        });
        url
    }

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = env::temp_dir().join(format!("corral-http-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    const SHA: &str = "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9"; // "hello world"

    #[test]
    fn a_failed_rename_keeps_the_part_and_its_etag() {
        let url = serve("hello world");
        let dir = tmp("rename");
        let (dest, part, etag) = (dir.join("m.gguf"), dir.join("m.gguf.part"), dir.join("m.gguf.part.etag"));
        // a destination that can't be replaced (here a non-empty folder; on Windows also a model
        // a running server has mapped)
        fs::create_dir_all(dest.join("busy")).unwrap();
        let err = download(ureq::get(&url), &dest, 0, Some(SHA), &mut |_| true).unwrap_err().to_string();
        assert!(err.contains("in uso") || err.contains("in use"), "{err}");
        assert!(part.is_file() && etag.is_file(), "the downloaded data stays for the next try");
        // once the file is free the next try finishes from the part: no second download
        fs::remove_dir_all(&dest).unwrap();
        let mut got = 0;
        download(ureq::get(&url), &dest, 0, Some(SHA), &mut |p| {
            if let Dl::Get(n, _) = p {
                got = got.max(n);
            }
            true
        })
        .unwrap();
        assert_eq!(fs::read_to_string(&dest).unwrap(), "hello world");
        assert!(!part.exists() && !etag.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_complete_part_with_a_bad_hash_starts_over() {
        let url = serve("hello world");
        let dir = tmp("bad416");
        let (dest, part, etag) = (dir.join("m"), dir.join("m.part"), dir.join("m.part.etag"));
        fs::write(&part, "HELLO WORLD").unwrap(); // full length, wrong bytes
        fs::write(&etag, "\"v1\"").unwrap();
        download(ureq::get(&url), &dest, 0, Some(SHA), &mut |_| true).unwrap();
        assert_eq!(fs::read_to_string(&dest).unwrap(), "hello world");
        assert!(!part.exists() && !etag.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
