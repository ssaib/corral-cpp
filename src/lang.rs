//! The interface speaks English or Italian. English, unless CORRAL_LANG says otherwise (it / en)
//! or, without it, the system locale is Italian (LC_ALL, then LC_MESSAGES, then LANG).
//!
//! Every text is written in both languages where it is used: `tr!("Start", "Avvia")` for a fixed
//! one, `trf!("{n} models", "{n} modelli")` for one with values in it (see main.rs). Texts kept in
//! tables are `Text` pairs, read with `pick`.

/// A text in both languages: [English, Italian].
pub type Text = [&'static str; 2];

/// The text of a pair in the language in use.
pub fn pick(text: Text) -> &'static str {
    if italian() { text[1] } else { text[0] }
}

/// Is the interface in Italian?
#[cfg(not(test))]
pub fn italian() -> bool {
    static ITALIAN: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        let locale = var("LC_ALL").or_else(|| var("LC_MESSAGES")).or_else(|| var("LANG"));
        choose(var("CORRAL_LANG"), locale)
    });
    *ITALIAN
}

/// The tests are written against the Italian texts: Italian, unless a test switches its own thread
/// to English (`ENGLISH_HERE`).
#[cfg(test)]
pub fn italian() -> bool {
    !ENGLISH_HERE.with(|english| english.get())
}

#[cfg(test)]
thread_local! {
    pub static ENGLISH_HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The choice: CORRAL_LANG first, then the locale; anything that isn't Italian is English.
pub fn choose(corral_lang: Option<String>, locale: Option<String>) -> bool {
    let is_italian = |value: &str| value.to_lowercase().starts_with("it");
    match corral_lang {
        Some(wanted) => is_italian(&wanted),
        None => locale.is_some_and(|l| is_italian(&l)),
    }
}
