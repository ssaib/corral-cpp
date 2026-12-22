//! Corral's rules for a running router's models (`router::Rule`, stored per profile): what to
//! load or unload now, decided from the models' states and a clock the caller passes (the
//! router's supervisor, every second; the tests, a made-up one).
//!
//! * pin: a pinned model the router unloaded (evicted to make room, ended) is loaded again; at
//!   most `PIN_TRIES` times in `PIN_WINDOW`, then Corral gives up until it is loaded by hand. A
//!   model unloaded by the user (`Server` asked) is left alone until it is loaded again.
//! * ttl: a model idle that long (no request since its last one, or since it was loaded) is
//!   unloaded for real, freeing all its memory; a pinned model never is.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::router::{Rule, Status};

pub const PIN_TRIES: usize = 3;
pub const PIN_WINDOW: Duration = Duration::from_secs(600);
/// An action asked for is not asked again before this (the router takes a while to answer it).
const PATIENCE: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Load,
    Unload,
    /// a pinned model failed to come back `PIN_TRIES` times: no more tries
    GiveUp,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Decision {
    pub id: String,
    pub action: Action,
    /// ttl: the minutes it was idle (None: the pin)
    pub idle_min: Option<u64>,
}

/// What the rules remember between two decisions.
#[derive(Default)]
pub struct Memo {
    tries: HashMap<String, Vec<Instant>>,
    asked: HashMap<String, Instant>,
    gave_up: HashSet<String>,
    held: HashSet<String>,
}

impl Memo {
    /// The user unloaded `id`: a pin doesn't bring it back until it is loaded again.
    pub fn hold(&mut self, id: &str) {
        self.held.insert(id.into());
    }

    /// Pinned since: the pin works again, as after a load by hand.
    pub fn release(&mut self, id: &str) {
        self.held.remove(id);
        self.gave_up.remove(id);
        self.tries.remove(id);
    }
}

fn idle_since(m: &Status) -> Option<Instant> {
    match (m.last_active, m.loaded_at.or(m.seen_at)) {
        (Some(a), Some(l)) => Some(a.max(l)),
        (a, l) => a.or(l),
    }
}

/// What to do now about the router's `models` under `rules`.
pub fn decide(now: Instant, models: &[Status], rules: &BTreeMap<String, Rule>, memo: &mut Memo) -> Vec<Decision> {
    let mut out = vec![];
    memo.asked.retain(|_, at| now.saturating_duration_since(*at) < PATIENCE);
    for m in models {
        let loaded = matches!(m.state.as_str(), "loaded" | "sleeping");
        if loaded {
            // whoever loaded it: the pin starts afresh, a hold ends
            memo.gave_up.remove(&m.id);
            memo.held.remove(&m.id);
        }
        let Some(rule) = rules.get(&m.id) else { continue };
        if memo.asked.contains_key(&m.id) {
            continue;
        }
        if rule.pin {
            if m.state != "unloaded" || memo.held.contains(&m.id) || memo.gave_up.contains(&m.id) {
                continue;
            }
            let tries = memo.tries.entry(m.id.clone()).or_default();
            tries.retain(|t| now.saturating_duration_since(*t) < PIN_WINDOW);
            if tries.len() >= PIN_TRIES {
                memo.gave_up.insert(m.id.clone());
                out.push(Decision { id: m.id.clone(), action: Action::GiveUp, idle_min: None });
                continue;
            }
            tries.push(now);
            memo.asked.insert(m.id.clone(), now);
            out.push(Decision { id: m.id.clone(), action: Action::Load, idle_min: None });
        } else if let Some(ttl) = rule.ttl_min
            && loaded
            && let Some(since) = idle_since(m)
        {
            let idle = now.saturating_duration_since(since);
            if idle >= Duration::from_secs(u64::from(ttl) * 60) {
                memo.asked.insert(m.id.clone(), now);
                out.push(Decision { id: m.id.clone(), action: Action::Unload, idle_min: Some(idle.as_secs() / 60) });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str, state: &str) -> Status {
        Status { id: id.into(), state: state.into(), ..Status::default() }
    }

    fn pin() -> Rule {
        Rule { pin: true, ttl_min: None }
    }

    #[test]
    fn a_pinned_model_comes_back_a_few_times_then_corral_gives_up() {
        let t0 = Instant::now();
        let rules = BTreeMap::from([("a".to_string(), pin())]);
        let mut memo = Memo::default();
        let at = |s: u64| t0 + Duration::from_secs(s);
        assert!(decide(at(0), &[model("a", "loaded")], &rules, &mut memo).is_empty());
        let d = decide(at(1), &[model("a", "unloaded")], &rules, &mut memo);
        assert_eq!(d, [Decision { id: "a".into(), action: Action::Load, idle_min: None }]);
        assert!(decide(at(2), &[model("a", "unloaded")], &rules, &mut memo).is_empty(), "asked: patience");
        assert!(decide(at(30), &[model("a", "loading")], &rules, &mut memo).is_empty());
        // it fails to load, twice more
        assert_eq!(decide(at(70), &[model("a", "unloaded")], &rules, &mut memo)[0].action, Action::Load);
        assert_eq!(decide(at(140), &[model("a", "unloaded")], &rules, &mut memo)[0].action, Action::Load);
        let d = decide(at(210), &[model("a", "unloaded")], &rules, &mut memo);
        assert_eq!(d[0].action, Action::GiveUp, "3 tries in 10 minutes");
        assert!(decide(at(300), &[model("a", "unloaded")], &rules, &mut memo).is_empty(), "given up: quiet");
        // loaded by hand: the pin works again
        assert!(decide(at(400), &[model("a", "loaded")], &rules, &mut memo).is_empty());
        assert_eq!(decide(at(2000), &[model("a", "unloaded")], &rules, &mut memo)[0].action, Action::Load);
    }

    #[test]
    fn a_model_the_user_unloaded_stays_unloaded() {
        let t0 = Instant::now();
        let rules = BTreeMap::from([("a".to_string(), pin())]);
        let mut memo = Memo::default();
        memo.hold("a");
        assert!(decide(t0, &[model("a", "unloaded")], &rules, &mut memo).is_empty());
        assert!(decide(t0, &[model("a", "loaded")], &rules, &mut memo).is_empty());
        let later = t0 + Duration::from_secs(1);
        assert_eq!(decide(later, &[model("a", "unloaded")], &rules, &mut memo).len(), 1, "loaded again: pinned again");
        // a model that isn't the router's, or has no rule: nothing
        assert!(decide(later, &[model("b", "unloaded")], &rules, &mut memo).is_empty());
    }

    #[test]
    fn an_idle_model_is_unloaded_after_its_ttl() {
        let t0 = Instant::now();
        let rules = BTreeMap::from([
            ("a".to_string(), Rule { pin: false, ttl_min: Some(10) }),
            ("p".to_string(), Rule { pin: true, ttl_min: Some(1) }),
        ]);
        let mut memo = Memo::default();
        let at = |m: u64| t0 + Duration::from_secs(m * 60);
        let a = |state: &str, active: Option<u64>| Status {
            last_active: active.map(at),
            loaded_at: Some(t0),
            ..model("a", state)
        };
        let pinned = Status { loaded_at: Some(t0), ..model("p", "loaded") };
        assert!(decide(at(9), &[a("loaded", None), pinned.clone()], &rules, &mut memo).is_empty());
        let d = decide(at(10), &[a("loaded", None), pinned.clone()], &rules, &mut memo);
        assert_eq!(
            d,
            [Decision { id: "a".into(), action: Action::Unload, idle_min: Some(10) }],
            "never the pinned one"
        );
        // a request at minute 12 moves the deadline
        let mut memo = Memo::default();
        assert!(decide(at(15), &[a("sleeping", Some(12))], &rules, &mut memo).is_empty());
        assert_eq!(decide(at(22), &[a("sleeping", Some(12))], &rules, &mut memo).len(), 1, "asleep counts as loaded");
        assert!(decide(at(22), &[a("unloaded", Some(12))], &rules, &mut memo).is_empty());
        // nothing known of when it was used or loaded: no guess
        let mut memo = Memo::default();
        assert!(decide(at(99), &[model("a", "loaded")], &rules, &mut memo).is_empty());
    }
}
