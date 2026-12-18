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
