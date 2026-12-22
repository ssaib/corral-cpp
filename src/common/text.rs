//! String helpers: widths, clipping, sizes, paths as text, shell words.

use std::path::{MAIN_SEPARATOR, Path, PathBuf};

use super::*;

pub fn len(s: &str) -> usize {
    s.chars().count() // ponytail: one column per char; fine for model names and the glyphs used here
}

pub fn clip(s: &str, n: usize) -> String {
    if len(s) <= n { s.to_string() } else { s.chars().take(n.saturating_sub(1)).chain(['…']).collect() }
}

pub fn size(n: u64) -> String {
    let mut n = n as f64;
    for unit in ["B", "KiB", "MiB"] {
        if n < 1024.0 {
            return if unit == "MiB" { format!("{n:.1} {unit}") } else { format!("{n:.0} {unit}") };
        }
        n /= 1024.0;
    }
    format!("{n:.1} GiB")
}

// -- paths & strings ----------------------------------------------------------------------------

pub fn ps(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Last component of a local or repo path.
pub fn fname(s: &str) -> &str {
    s.rsplit(['/', '\\']).next().unwrap_or(s)
}

/// Paths relative to the data dir (and its parent) for display.
pub fn short(s: &str) -> String {
    let mut s = s.to_string();
    for root in [Some(BASE.as_path()), BASE.parent()].into_iter().flatten() {
        s = s.replace(&format!("{}{MAIN_SEPARATOR}", root.display()), "");
    }
    s
}

pub fn expand(p: &str) -> PathBuf {
    let p = match p.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
            home().join(rest.trim_start_matches(['/', '\\']))
        }
        _ => PathBuf::from(p),
    };
    std::path::absolute(&p).unwrap_or(p)
}

/// shlex.split: blanks separate words, '…' is literal, "…" honours \" and \\; outside quotes a
/// backslash escapes the next char. On Windows, where it is a path separator, only \" is special
/// (as for CommandLineToArgvW), so "\\nas\share" stays a UNC path.
pub fn shell_split(s: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new(); // the word being read
    let mut word = false; // a word has started (also an empty one: '')
    let mut quote = None; // the quote we are inside of
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match (quote, c) {
            (None, c) if c.is_whitespace() => {
                if word {
                    out.push(std::mem::take(&mut cur));
                    word = false;
                }
            }
            (None, '\'' | '"') => {
                quote = Some(c);
                word = true;
            }
            (Some(q), c) if c == q => quote = None,
            (Some('"'), '\\') if it.peek() == Some(&'"') || (it.peek() == Some(&'\\') && !cfg!(windows)) => {
                cur.extend(it.next())
            }
            (None, '\\') if !cfg!(windows) => {
                cur.extend(it.next());
                word = true;
            }
            (_, c) => {
                cur.push(c);
                word = true;
            }
        }
    }
    if word {
        out.push(cur);
    }
    out
}

/// shlex.join, for display and logs.
pub fn shell_join(args: &[String]) -> String {
    let safe = |a: &String| !a.is_empty() && a.chars().all(|c| c.is_alphanumeric() || "@%+=:,./-_".contains(c));
    args.iter()
        .map(|a| if safe(a) { a.clone() } else { format!("'{}'", a.replace('\'', r#"'"'"'"#)) })
        .collect::<Vec<_>>()
        .join(" ")
}

/// One URL path segment: everything but RFC 3986's unreserved characters percent-encoded (a '/'
/// too: a branch like refs/pr/1 is a single segment).
pub fn url_segment(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out += &format!("%{b:02X}");
        }
    }
    out
}

/// A '/'-separated path with each segment encoded (see `url_segment`).
pub fn url_path(p: &str) -> String {
    p.split('/').map(url_segment).collect::<Vec<_>>().join("/")
}

/// A path to compare with another: absolute, resolved when it exists, case-insensitive on Windows.
pub fn path_key(p: &Path) -> PathBuf {
    let p = std::fs::canonicalize(p).or_else(|_| std::path::absolute(p)).unwrap_or_else(|_| p.to_path_buf());
    if cfg!(windows) { PathBuf::from(ps(&p).to_lowercase()) } else { p }
}

// -- dates -----------------------------------------------------------------------------------------

/// Days since 1970-01-01 of a proleptic Gregorian date (H. Hinnant's days_from_civil).
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// (year, month, day) of a day count since 1970-01-01 (civil_from_days).
pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// "now", "5 min ago", "3 h ago", "2 d ago", then the date (yyyy-mm-dd, or dd/mm/yy in Italian;
/// UTC): the one way Corral says how long ago something happened (news, logs, last use).
pub fn ago(now: u64, t: u64) -> String {
    if t == 0 {
        return "—".into();
    }
    match now.saturating_sub(t) {
        0..60 => tr!("now", "ora").into(),
        d @ 60..3600 => trf!("{} min ago", "{} min fa", d / 60),
        d @ 3600..86_400 => trf!("{} h ago", "{} h fa", d / 3600),
        d @ 86_400..604_800 => trf!("{} d ago", "{} g fa", d / 86_400),
        _ => {
            let (y, m, d) = civil_from_days((t / 86_400) as i64);
            if crate::lang::italian() { format!("{d:02}/{m:02}/{:02}", y % 100) } else { format!("{y}-{m:02}-{d:02}") }
        }
    }
}
