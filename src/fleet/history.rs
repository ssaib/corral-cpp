//! What each model did, minute by minute, kept for weeks: requests, tokens in and out, the
//! average speeds, errors, the most memory it held. The Corral in charge of a server feeds a
//! `Recorder` its running totals (from the log, see `dashboard::Counters`); each minute with
//! some activity becomes a line of <data>/history/<yyyy-mm>.jsonl (UTC months). Only the last
//! `MONTHS` files are kept, and a file stops growing at `FILE_MAX`; `summary` reads them back for
//! "the last 24 hours / 7 days / 30 days" of every model.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::common::*;
use crate::dashboard::Counters;

/// Monthly files kept: the current one and two before, enough for 30 days on any day.
const MONTHS: usize = 3;
const FILE_MAX: u64 = 64 << 20;

pub fn dir() -> PathBuf {
    BASE.join("history")
}

/// One model's minute.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Minute {
    /// unix time of the minute's start
    pub t: u64,
    pub server: String,
    /// the router's model id ("" = a single server: the server is the model)
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    pub req: u64,
    /// prompt tokens read, tokens generated
    pub tin: u64,
    pub tout: u64,
    /// the milliseconds spent on them (speeds: tokens / ms)
    pub pms: f64,
    pub gms: f64,
    pub err: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_mib: Option<u64>,
}

impl Minute {
    fn busy(&self) -> bool {
        self.req > 0 || self.tout > 0 || self.tin > 0 || self.err > 0
    }
}

/// Running totals in, minutes out.
#[derive(Default)]
pub struct Recorder {
    minute: u64,
    last: BTreeMap<(String, String), Counters>,
    open: BTreeMap<(String, String), Minute>,
}

impl Recorder {
    /// The totals of (`server`, `model`) at unix time `now`, and the MiB it holds now. Returns the
    /// minutes that ended before `now` (only those with some activity).
    pub fn observe(&mut self, now: u64, server: &str, model: &str, totals: &Counters, mib: Option<u64>) -> Vec<Minute> {
        let done = self.roll(now);
        let key = (server.to_string(), model.to_string());
        let before = self.last.insert(key.clone(), totals.clone()).unwrap_or_default();
        // totals that went back: the server started again, its count with it
        let d = if totals.requests < before.requests || totals.gen_tokens < before.gen_tokens {
            totals.clone()
        } else {
            totals.minus(&before)
        };
        let m = self.open.entry(key).or_insert_with(|| Minute {
            t: self.minute,
            server: server.into(),
            model: model.into(),
            ..Minute::default()
        });
        m.req += d.requests;
        m.tin += d.prompt_tokens;
        m.tout += d.gen_tokens;
        m.pms += d.prompt_ms;
        m.gms += d.gen_ms;
        m.err += d.errors;
        m.peak_mib = m.peak_mib.max(mib);
        done
    }

    /// What (`server`, `model`) had done before this Corral started watching it (an adopted server's
    /// log read back): the next `observe` counts only what comes after.
    pub fn seed(&mut self, server: &str, model: &str, totals: &Counters) {
        self.last.insert((server.to_string(), model.to_string()), totals.clone());
    }

    /// Close the minute if `now` is in another one.
    pub fn roll(&mut self, now: u64) -> Vec<Minute> {
        let minute = now / 60 * 60;
        if minute == self.minute {
            return vec![];
        }
        self.minute = minute;
        std::mem::take(&mut self.open).into_values().filter(Minute::busy).collect()
    }
}

/// Days since 1970-01-01 to (year, month, day), proleptic Gregorian (H. Hinnant's algorithm).
pub fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// "2026-12": the (UTC) month of unix time `t`.
pub fn month(t: u64) -> String {
    let (y, m, _) = civil((t / 86_400) as i64);
    format!("{y:04}-{m:02}")
}

/// Append `minutes` to their month's file in `dir`; files beyond the last `MONTHS` go.
pub fn append(dir: &Path, minutes: &[Minute]) -> std::io::Result<()> {
    if minutes.is_empty() {
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    let mut by_month: BTreeMap<String, String> = BTreeMap::new();
    for m in minutes {
        let line = serde_json::to_string(m).map_err(std::io::Error::other)?;
        let text = by_month.entry(month(m.t)).or_default();
        text.push_str(&line);
        text.push('\n');
    }
    for (month, text) in by_month {
        let path = dir.join(format!("{month}.jsonl"));
        if fs::metadata(&path).is_ok_and(|m| m.len() >= FILE_MAX) {
            continue; // a month that big: its first part says enough
        }
        OpenOptions::new().create(true).append(true).open(&path)?.write_all(text.as_bytes())?;
    }
    let mut files = month_files(dir);
    while files.len() > MONTHS {
        let _ = fs::remove_file(files.remove(0));
    }
    Ok(())
}

/// The yyyy-mm.jsonl files in `dir`, oldest first.
fn month_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            name.len() == 13 && name.ends_with(".jsonl") && name.as_bytes()[4] == b'-'
        })
        .collect();
    files.sort();
    files
}

/// How far back a summary looks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Span {
    Day,
    Week,
    Month,
}

impl Span {
    pub fn secs(self) -> u64 {
        match self {
            Span::Day => 86_400,
            Span::Week => 7 * 86_400,
            Span::Month => 30 * 86_400,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Span::Day => tr!("last 24 hours", "ultime 24 ore"),
            Span::Week => tr!("last 7 days", "ultimi 7 giorni"),
            Span::Month => tr!("last 30 days", "ultimi 30 giorni"),
        }
    }
}

/// A model over a span.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Summary {
    pub server: String,
    pub model: String,
    pub requests: u64,
    pub tokens_in: u64,
    pub tokens_out: u64,
    /// prompt and generation tokens per second while it worked (None: nothing measured)
    pub prompt_tps: Option<f64>,
    pub gen_tps: Option<f64>,
    pub errors: u64,
    pub peak_mib: Option<u64>,
    /// minutes with some activity, and the last one (unix time)
    pub active_minutes: u64,
    pub last: u64,
}

/// Every model's activity in `dir` over the `span` before `now`, the busiest first.
pub fn summary(dir: &Path, now: u64, span: Span) -> Vec<Summary> {
    let from = now.saturating_sub(span.secs());
    let first_month = month(from);
    let mut acc: BTreeMap<(String, String), (Summary, f64, f64)> = BTreeMap::new();
    for path in month_files(dir) {
        let name = path.file_stem().and_then(|n| n.to_str()).unwrap_or("");
        if name < first_month.as_str() {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap_or_default();
        for m in text.lines().filter_map(|l| serde_json::from_str::<Minute>(l).ok()) {
            if m.t < from || m.t > now {
                continue;
            }
            let (s, pms, gms) = acc.entry((m.server.clone(), m.model.clone())).or_insert_with(|| {
                (Summary { server: m.server.clone(), model: m.model.clone(), ..Summary::default() }, 0.0, 0.0)
            });
            s.requests += m.req;
            s.tokens_in += m.tin;
            s.tokens_out += m.tout;
            s.errors += m.err;
            s.peak_mib = s.peak_mib.max(m.peak_mib);
            s.active_minutes += 1;
            s.last = s.last.max(m.t);
            *pms += m.pms;
            *gms += m.gms;
        }
    }
    let rate = |tokens: u64, ms: f64| (ms > 0.0).then(|| tokens as f64 * 1000.0 / ms);
    let mut out: Vec<Summary> = acc
        .into_values()
        .map(|(mut s, pms, gms)| {
            (s.prompt_tps, s.gen_tps) = (rate(s.tokens_in, pms), rate(s.tokens_out, gms));
            s
        })
        .collect();
    out.sort_by(|a, b| b.requests.cmp(&a.requests).then_with(|| a.server.cmp(&b.server)).then(a.model.cmp(&b.model)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn totals(requests: u64, gen_tokens: u64) -> Counters {
        Counters {
            requests,
            prompt_tokens: requests * 100,
            prompt_ms: requests as f64 * 50.0,
            gen_tokens,
            gen_ms: gen_tokens as f64 * 20.0,
            errors: 0,
        }
    }

    #[test]
    fn dates_of_unix_times() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(19_723), (2024, 1, 1));
        assert_eq!(civil(19_782), (2024, 2, 29), "a leap day");
        assert_eq!(civil(-1), (1969, 12, 31));
        assert_eq!(month(1_797_592_574), "2026-12");
        assert_eq!(month(1_798_761_599), "2026-12", "the last second of 2026");
        assert_eq!(month(1_798_761_600), "2027-01");
    }

    #[test]
    fn minutes_from_running_totals() {
        let mut r = Recorder::default();
        let t = 1_797_592_560; // a minute's start
        assert!(r.observe(t, "chat", "", &totals(0, 0), Some(100)).is_empty());
        assert!(r.observe(t + 10, "chat", "", &totals(2, 40), Some(300)).is_empty());
        assert!(r.observe(t + 20, "coding", "coder", &totals(5, 500), None).is_empty());
        assert!(r.observe(t + 30, "coding", "idle", &totals(7, 70), None).is_empty());
        let done = r.observe(t + 61, "chat", "", &totals(3, 50), Some(200));
        assert_eq!(done.len(), 3, "{done:?}");
        let chat = done.iter().find(|m| m.server == "chat").unwrap();
        assert_eq!((chat.t, chat.req, chat.tout, chat.gms, chat.peak_mib), (t, 2, 40, 800.0, Some(300)));
        // the first sight of a model counts everything it did so far
        assert_eq!(done.iter().find(|m| m.model == "coder").map(|m| m.req), Some(5));
        // nothing new for "idle" in the next minute: no line
        assert!(r.observe(t + 125, "coding", "idle", &totals(7, 70), None).iter().all(|m| m.model != "idle"));
        // a restart: the count starts again from 0
        r.observe(t + 130, "chat", "", &totals(1, 10), None);
        let done = r.roll(t + 200);
        assert_eq!(done.iter().find(|m| m.server == "chat").map(|m| m.req), Some(1));
    }

    #[test]
    fn written_by_month_and_summed_over_a_span() {
        let dir = BASE.join(format!("history-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let now = 1_797_592_560; // 2026-12-18
        let minute = |ago: u64, server: &str, req: u64| Minute {
            t: now - ago,
            server: server.into(),
            req,
            tin: req * 10,
            tout: req * 100,
            pms: req as f64 * 10.0,
            gms: req as f64 * 2000.0,
            peak_mib: Some(req * 1000),
            ..Minute::default()
        };
        let old_months: Vec<Minute> = (1..=4).map(|n| minute(n * 31 * 86_400, "old", 1)).collect(); // four months back, one each
        append(&dir, &old_months).unwrap();
        append(&dir, &[minute(60, "chat", 2), minute(120, "chat", 1), minute(3 * 86_400, "chat", 4)]).unwrap();
        append(&dir, &[minute(10 * 86_400, "code", 9), minute(0, "code", 1)]).unwrap();
        let files: Vec<String> =
            month_files(&dir).iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(files, ["2026-10.jsonl", "2026-11.jsonl", "2026-12.jsonl"], "the last three months");
        let day = summary(&dir, now, Span::Day);
        assert_eq!(day.len(), 2);
        assert_eq!((day[0].server.as_str(), day[0].requests, day[0].active_minutes), ("chat", 3, 2));
        assert_eq!((day[0].tokens_out, day[0].gen_tps, day[0].peak_mib), (300, Some(50.0), Some(2000)));
        assert_eq!(day[0].prompt_tps, Some(1000.0));
        assert_eq!(day[0].last, now - 60);
        let week = summary(&dir, now, Span::Week);
        assert_eq!(week.iter().find(|s| s.server == "chat").map(|s| s.requests), Some(7));
        let month = summary(&dir, now, Span::Month);
        assert_eq!(month[0].server, "code", "the busiest first");
        assert_eq!(month[0].requests, 10);
        assert!(month.iter().all(|s| s.server != "old"), "31 days back is out of the last 30");
        assert!(summary(&dir.join("none"), now, Span::Day).is_empty());
        assert!(append(&dir, &[]).is_ok());
        assert_eq!(Span::Week.label(), "ultimi 7 giorni");
        let _ = fs::remove_dir_all(&dir);
    }
}
