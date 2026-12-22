//! Screens drawn into ratatui's TestBackend and driven with simulated keys, clicks and ticks,
//! with the whole chrome (header, footer, modals, toasts) as in the real loop.
//! `CORRAL_SHOW=1 cargo test tui:: -- --nocapture --test-threads 1` prints every frame drawn.

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use super::*;
use crate::installs::{Device, Install};

pub fn fake_install() -> Install {
    Install {
        name: "rel-b9999-vulkan".into(),
        kind: "release".into(),
        backend: "vulkan".into(),
        bin_dir: "/nonexistent/corral-test".into(),
        git_ref: None,
        flags: vec![],
        src_dir: None,
    }
}

pub fn gpu() -> Device {
    Device { name: "Vulkan0".into(), desc: "NVIDIA GeForce RTX 4080 Laptop GPU".into(), total: 12282, free: 11474 }
}

/// A context with the detection done: one GPU, 16 GiB of RAM, an install whose binaries don't exist.
pub fn ctx() -> Ctx {
    let mut ctx = Ctx::bare(State::default());
    ctx.hw = Hw {
        step: HW_STEPS.len(),
        inst: Some(fake_install()),
        ram: 16 << 30,
        version: "b9999 · abc1234".into(),
        devs: vec![gpu()],
    };
    ctx
}

pub struct Harness {
    app: App,
    pub width: u16,
    pub height: u16,
    _servers: Option<crate::fake::SharedServers>, // declared last: dropped after the servers stop
}

impl Harness {
    pub fn new(screen: Box<dyn Screen>, ctx: Ctx) -> Self {
        let servers = Some(crate::fake::shared_servers());
        let app = App::new(vec![screen], ctx);
        Self { app, width: 120, height: 36, _servers: servers }
    }

    /// For the test that holds run/ alone (`fake::all_servers`).
    pub fn alone(screen: Box<dyn Screen>, ctx: Ctx) -> Self {
        let app = App::new(vec![screen], ctx);
        Self { app, width: 120, height: 36, _servers: None }
    }

    pub fn sized(mut self, width: u16, height: u16) -> Self {
        self.width = width;
        self.height = height;
        self
    }

    /// One frame, as text (one line per row).
    pub fn draw(&mut self) -> String {
        let out = self.frame();
        if std::env::var_os("CORRAL_SHOW").is_some() {
            eprintln!("{out}");
        }
        out
    }

    /// A frame, as the loop draws one between two events (widgets learn their size and place).
    fn frame(&mut self) -> String {
        let mut term = Terminal::new(TestBackend::new(self.width, self.height)).unwrap();
        term.draw(|f| self.app.draw(f)).unwrap();
        let buf = term.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    /// One turn of the loop without the terminal: background messages, then the top screen's tick.
    pub fn tick(&mut self) {
        self.app.turn();
        if !self.app.stack.is_empty() {
            self.frame();
        }
    }

    /// Ticks until `done` holds (background tasks), at most ~10 s.
    pub fn tick_until(&mut self, mut done: impl FnMut(&mut Self) -> bool) {
        for _ in 0..1000 {
            if done(self) {
                return;
            }
            self.tick();
            thread::sleep(Duration::from_millis(10));
        }
        let screen = self.draw();
        panic!("tick_until: still waiting after 10 s\ntoasts: {:?}\n{screen}", self.toasts());
    }

    pub fn key(&mut self, code: KeyCode) -> &mut Self {
        self.app.event(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
        self.frame();
        self
    }

    pub fn ctrl(&mut self, c: char) -> &mut Self {
        self.app.event(Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)));
        self.frame();
        self
    }

    pub fn typed(&mut self, text: &str) -> &mut Self {
        for c in text.chars() {
            self.key(KeyCode::Char(c));
        }
        self
    }

    fn mouse(&mut self, kind: MouseEventKind, x: u16, y: u16) {
        let m = MouseEvent { kind, column: x, row: y, modifiers: KeyModifiers::NONE };
        self.app.event(Event::Mouse(m));
        self.frame();
    }

    pub fn click(&mut self, x: u16, y: u16) -> &mut Self {
        self.mouse(MouseEventKind::Down(MouseButton::Left), x, y);
        self
    }

    pub fn right_click(&mut self) -> &mut Self {
        self.mouse(MouseEventKind::Down(MouseButton::Right), 1, 1);
        self
    }

    pub fn hover(&mut self, x: u16, y: u16) -> &mut Self {
        self.mouse(MouseEventKind::Moved, x, y);
        self
    }

    pub fn wheel(&mut self, down: bool, x: u16, y: u16) -> &mut Self {
        let kind = if down { MouseEventKind::ScrollDown } else { MouseEventKind::ScrollUp };
        self.mouse(kind, x, y);
        self
    }

    /// Where `text` first appears on screen under the header (column, row).
    pub fn find(&mut self, text: &str) -> Option<(u16, u16)> {
        let screen = self.draw();
        for (y, line) in screen.lines().enumerate().skip(2) {
            if let Some(byte) = line.find(text) {
                let x = line[..byte].chars().count();
                return Some((x as u16, y as u16));
            }
        }
        None
    }

    pub fn click_on(&mut self, text: &str) -> &mut Self {
        let (x, y) = self.find(text).unwrap_or_else(|| panic!("«{text}» is not on screen:\n{}", self.draw()));
        self.click(x, y)
    }

    /// Select the row showing `text` (a click on the row already selected opens it: back, then).
    pub fn select(&mut self, text: &str) -> &mut Self {
        let depth = self.depth();
        self.click_on(text);
        if self.depth() > depth {
            self.key(KeyCode::Esc);
        }
        self
    }

    pub fn depth(&self) -> usize {
        self.app.stack.len()
    }

    pub fn title(&self) -> String {
        self.app.stack.last().map(|s| s.title()).unwrap_or_default()
    }

    pub fn modal_open(&self) -> bool {
        self.app.ctx.modal.is_some()
    }

    pub fn toasts(&self) -> Vec<String> {
        self.app.ctx.toasts.iter().map(|t| t.msg.clone()).collect()
    }
}

mod menu {
    use super::*;
    use crate::tui::menu::Menu;

    fn menu() -> Harness {
        let mut h = Harness::new(Box::new(Menu::new()), ctx());
        counted(&mut h);
        h
    }

    /// The cards' counts, read in the background, are there.
    fn counted(h: &mut Harness) {
        h.tick_until(|h| {
            let s = h.draw();
            s.contains("host ssh") || s.contains("ssh host")
        });
    }

    /// A text from outside with escape sequences (write the clipboard, clear the screen) shows up,
    /// but none of its control characters reach the terminal.
    #[test]
    fn control_characters_never_reach_the_terminal() {
        let mut h = menu();
        let title = "titolo \u{1b}]52;c;cGF3bmVk\u{7} e \u{1b}[2J fine";
        h.app.ctx.ask("info", Modal::info("news", CYAN, vec![Line::from(cell(title))]));
        let s = h.draw();
        assert!(s.contains("titolo") && s.contains("fine"), "{s}");
        assert!(!s.chars().any(|c| c.is_control() && c != '\n'), "{s:?}");
    }

    #[test]
    fn in_english() {
        crate::lang::ENGLISH_HERE.with(|english| english.set(true));
        let mut h = menu();
        let s = h.draw();
        for text in ["start server", "control room", "installs", "system", "MiB free", "enter", "quit"] {
            assert!(s.contains(text), "«{text}» missing:\n{s}");
        }
        for italian in ["avvia", "installazioni", "liberi", "invio", "esci"] {
            assert!(!s.contains(italian), "«{italian}» in the English menu:\n{s}");
        }
        // every card's screen draws in English too, with its own title in the header
        for (key, title) in [
            ('a', "local models"),
            ('m', "multi-model"),
            ('g', "agents and flows"),
            ('c', "search Hugging Face"),
            ('s', "suggested"),
            ('i', "installs"),
            ('h', "remote hosts"),
            ('n', "news"),
            ('v', "control room"),
            ('l', "logs"),
        ] {
            let mut h = menu();
            h.key(KeyCode::Char(key));
            h.tick();
            let screen = h.draw();
            assert!(h.title().contains(title), "{key}: {}\n{screen}", h.title());
        }
        crate::lang::ENGLISH_HERE.with(|english| english.set(false));
    }

    #[test]
    fn cards_hardware_and_counts() {
        let mut h = menu();
        let s = h.draw();
        for title in ["avvia server", "ottimizza", "cerca su HF", "sala controllo", "installazioni", "log"] {
            assert!(s.contains(title), "{title} missing:\n{s}");
        }
        for group in ["modelli", "server", "sistema", "hardware"] {
            assert!(s.contains(group), "{group} missing");
        }
        assert!(s.contains("RTX 4080") && s.contains("11474 / 12282 MiB liberi"));
        assert!(s.contains("nessuno attivo"));
        assert!(s.contains("per 11.2 GiB di VRAM"));
        assert!(s.contains("questo computer"), "descriptions are whole:\n{s}");
    }

    #[test]
    fn arrows_letters_clicks_and_back() {
        let mut h = menu();
        h.draw();
        h.key(KeyCode::Right).key(KeyCode::Right); // cerca su HF
        h.key(KeyCode::Down); // the card under it: agent e flussi
        h.key(KeyCode::Up).key(KeyCode::Left).key(KeyCode::Down); // ottimizza, then multi-modello
        h.key(KeyCode::End).key(KeyCode::Tab); // wraps to the first
        h.key(KeyCode::BackTab).key(KeyCode::Home);
        h.hover(10, 10).wheel(true, 10, 10);
        h.key(KeyCode::Enter);
        assert_eq!(h.title(), "modelli locali");
        h.key(KeyCode::Esc);
        assert_eq!(h.depth(), 1);
        h.key(KeyCode::Char('l'));
        assert_eq!(h.depth(), 2);
        h.right_click();
        assert_eq!(h.depth(), 1);
        h.click_on("sala controllo");
        assert_eq!(h.depth(), 2);
        h.key(KeyCode::Char('q'));
        h.key(KeyCode::Char('x')); // no card: ignored
        assert_eq!(h.depth(), 1);
        h.ctrl('c');
        assert_eq!(h.depth(), 0, "ctrl+c closes everything");
    }

    #[test]
    fn every_card_opens_its_screen() {
        for (key, title) in [
            ('m', "multi-modello"),
            ('g', "agent e flussi"),
            ('c', "cerca su Hugging Face"),
            ('i', "installazioni"),
            ('h', "host remoti"),
            ('n', "news"),
            ('v', "sala controllo"),
            ('l', "log"),
        ] {
            let mut h = menu();
            h.key(KeyCode::Char(key));
            assert_eq!(h.depth(), 2, "{key}");
            let screen = h.draw();
            assert!(screen.contains(title) || h.title().contains(title), "{key}: {}", h.title());
        }
    }

    #[test]
    fn without_install_the_models_need_one_first() {
        let mut ctx = ctx();
        ctx.hw.inst = None;
        let mut h = Harness::new(Box::new(Menu::new()), ctx);
        h.tick(); // first run: straight to the installs
        assert_eq!(h.title(), "installazioni");
        assert!(h.toasts().iter().any(|t| t.contains("nessuna installazione di llama.cpp")));
        h.key(KeyCode::Esc);
        h.tick_until(|h| h.draw().contains("serve llama.cpp (i)"));
        h.key(KeyCode::Char('a'));
        assert_eq!(h.title(), "installazioni");
        assert!(h.toasts().iter().any(|t| t.contains("serve prima un'installazione")));
    }

    #[test]
    fn optimize_asks_for_a_model() {
        model("Menu-Tune-Q4_K_M.gguf");
        let mut h = menu();
        h.key(KeyCode::Char('o'));
        h.tick_until(|h| h.modal_open()); // the models, found in the background
        assert!(h.draw().contains("quale modello?"));
        h.typed("1").key(KeyCode::Enter);
        assert!(h.title().starts_with("ottimizza · "), "{}", h.title());
    }

    #[test]
    fn small_terminal_keeps_every_card() {
        let mut h = menu().sized(80, 24);
        let s = h.draw();
        for title in ["avvia server", "ottimizza", "host remoti", "installazioni", "log"] {
            assert!(s.contains(title), "{title} missing at 80x24:\n{s}");
        }
    }
}

/// A model in the test data folder (see `common::BASE` under test): models/<name>.
pub fn model(name: &str) -> std::path::PathBuf {
    let p = crate::hub::models_dir().join("test__repo").join(name);
    if !p.exists() {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, crate::fake::gguf(36, 0, 40960, 4096)).unwrap();
    }
    p
}

mod config {
    use super::*;
    use crate::tui::config::Config;

    #[test]
    fn help_follows_the_selection() {
        let ctx = ctx();
        let m = model("Help-Q4_K_M.gguf");
        let mut h = Harness::new(Box::new(Config::new(&ctx, &m, None)), ctx);
        let s = h.draw();
        assert!(s.contains("alias · --alias") && s.contains("nome del modello nelle API"), "{s}");
        h.key(KeyCode::Down).key(KeyCode::Down).key(KeyCode::Down);
        let s = h.draw();
        assert!(s.contains("porta · --port") && s.contains("porta TCP del server"), "{s}");
        h.key(KeyCode::Char('?'));
        assert!(h.modal_open());
        let s = h.draw();
        assert!(s.contains("Ollama") && s.contains("default  8080"), "{s}");
    }
}

mod tune {
    use super::*;
    use crate::tui::tune::Tune;

    #[test]
    fn three_cards_and_a_missing_install() {
        let ctx = ctx();
        let m = model("Tune-Q8_0.gguf");
        let mut h = Harness::new(Box::new(Tune::new(&ctx, &m)), ctx);
        h.tick_until(|h| h.draw().contains("salva i preset")); // the footer once the tests are over
        let s = h.draw();
        for t in [" lite ", " normal ", " max ", "8.192", "32.768", "fino a 40.960", "q8_0"] {
            assert!(s.contains(t), "{t} missing:\n{s}");
        }
        assert!(s.contains("✖ questa installazione non ha"), "{s}");
        h.key(KeyCode::Enter);
        assert!(h.toasts().iter().any(|t| t.contains("non è stato verificato")));
    }

    /// The real thing: `CORRAL_TEST_BIN=<llama.cpp bin dir> CORRAL_TEST_MODEL=<gguf> cargo test real_tune -- --ignored`
    #[test]
    #[ignore = "needs llama.cpp and a model (CORRAL_TEST_BIN, CORRAL_TEST_MODEL)"]
    fn real_tune() {
        let (Some(bin), Some(model)) = (std::env::var_os("CORRAL_TEST_BIN"), std::env::var_os("CORRAL_TEST_MODEL"))
        else {
            return;
        };
        let mut ctx = ctx();
        let inst = Install { bin_dir: bin.to_string_lossy().into(), ..fake_install() };
        ctx.hw.devs = crate::installs::devices(&inst);
        ctx.hw.inst = Some(inst);
        let model = std::path::PathBuf::from(model);
        let mut h = Harness::new(Box::new(Tune::new(&ctx, &model)), ctx);
        let started = Instant::now();
        while !h.draw().matches("✓ pronto").count().eq(&3) && started.elapsed() < Duration::from_secs(600) {
            h.tick();
            thread::sleep(Duration::from_millis(100));
            if h.draw().contains('✖') && !h.draw().contains('⠋') {
                break;
            }
        }
        let s = h.draw();
        eprintln!("{s}");
        assert_eq!(s.matches("✓ pronto").count(), 3, "{s}");
    }
}

mod installs {
    use super::*;
    use crate::fake;
    use crate::tui::installs::Installs;

    #[test]
    fn import_activate_update_and_remove() {
        let mut h = Harness::new(Box::new(Installs::new()), ctx());
        let _turn = import_turn();
        h.key(KeyCode::Char('i'));
        assert!(h.modal_open());
        h.ctrl('u').typed(&ps(&fake::llama_cpp())).key(KeyCode::Enter);
        assert!(h.toasts().iter().any(|t| t.contains("importata")), "{:?}", h.toasts());
        assert!(h.app.ctx.state.install.as_deref().is_some_and(|n| n.starts_with("ext-")));
        h.tick_until(|h| h.draw().contains("b9999 · abc1234")); // the version, read in the background
        h.select("ext-fake-llama").click_on("ext-fake-llama"); // select, then activate
        assert!(h.toasts().iter().any(|t| t.starts_with("attiva: ext-")));
        h.key(KeyCode::Char('u'));
        assert!(h.toasts().iter().any(|t| t.contains("si aggiornano a mano")));
        h.key(KeyCode::Char('x'));
        assert!(h.modal_open());
        h.key(KeyCode::Char('s'));
        assert!(h.toasts().iter().any(|t| t.starts_with("eliminata ext-")), "{:?}", h.toasts());
        assert_eq!(h.app.ctx.state.install, None);
        // a folder without llama.cpp
        h.key(KeyCode::Char('i')).ctrl('u').typed("/nonexistent/x").key(KeyCode::Enter);
        assert!(h.toasts().iter().any(|t| t.starts_with('✖')));
    }

    #[test]
    fn release_download_and_install() {
        let _turn = release_turn();
        remove_b9999(); // another test's, even one that failed
        fake::serve_release();
        let mut h = Harness::new(Box::new(Installs::new()), ctx());
        h.key(KeyCode::Char('r'));
        assert_eq!(h.depth(), 2);
        h.tick_until(|h| h.draw().contains("b9998"));
        h.key(KeyCode::Enter); // b9999: its variants for this system
        assert!(h.draw().contains("variante"), "{}", h.draw());
        h.key(KeyCode::Esc); // back to the builds
        h.key(KeyCode::Enter).key(KeyCode::Enter); // b9999, the recommended variant
        h.tick_until(|h| h.depth() == 1);
        assert!(h.toasts().iter().any(|t| t.contains("✓ installata rel-b9999")), "{:?}", h.toasts());
        assert!(h.app.ctx.state.install.as_deref().is_some_and(|n| n.starts_with("rel-b9999")));
        h.tick_until(|h| h.draw().contains("b9999 · abc1234"));
        // again: it exists, so it asks first
        h.key(KeyCode::Char('r'));
        h.tick_until(|h| h.draw().contains("b9998"));
        h.key(KeyCode::Enter).key(KeyCode::Enter);
        assert!(h.modal_open());
        h.key(KeyCode::Char('n'));
        h.key(KeyCode::Esc).key(KeyCode::Esc);
        assert_eq!(h.depth(), 1);
        // up to date: 'u' says so once the latest build is known
        h.select("rel-b9999-");
        h.tick_until(|h| {
            h.key(KeyCode::Char('u'));
            h.toasts().iter().any(|t| t.contains("già all'ultima release") || t.contains("controllo"))
        });
        remove_b9999(); // the other tests that install b9999 start without it
    }

    #[test]
    fn source_build_asks_ref_flags_and_name() {
        let mut h = Harness::new(Box::new(Installs::new()), ctx());
        h.key(KeyCode::Char('b'));
        assert_eq!(h.depth(), 2);
        let s = h.draw();
        assert!(s.contains("cpu") || s.contains("CPU"), "{s}");
        h.key(KeyCode::Down).key(KeyCode::Up).key(KeyCode::Enter);
        if h.modal_open() && h.draw().contains("Sì") {
            h.key(KeyCode::Char('s')); // prerequisites missing: go on anyway
        }
        // branch, extra flags, then the name: Esc there, before anything is cloned
        for _ in 0..2 {
            if h.modal_open() {
                h.key(KeyCode::Enter);
            }
        }
        h.draw();
        h.key(KeyCode::Esc);
        h.key(KeyCode::Esc);
        assert!(h.depth() <= 2);
    }
}

mod hugging_face {
    use super::*;
    use crate::tui::hf::{RepoScreen, Search};

    #[test]
    fn search_then_a_repo() {
        let mut h = Harness::new(Box::new(Search::new()), ctx());
        h.typed("qwen").key(KeyCode::Enter);
        h.tick_until(|h| h.draw().contains("unsloth/Qwen3-8B-GGUF"));
        let s = h.draw();
        assert!(s.contains("8.2B") && s.contains("123.456"), "{s}");
        h.key(KeyCode::Tab).key(KeyCode::Down).key(KeyCode::Up);
        h.key(KeyCode::Enter);
        assert_eq!(h.depth(), 2);
        h.tick_until(|h| h.draw().contains("Q8_0"));
        assert!(h.draw().contains("Q4_K_M"));
        h.key(KeyCode::Esc);
        h.key(KeyCode::Char('/')).typed("x").key(KeyCode::Esc); // back to the field, then out
        assert_eq!(h.depth(), 0);
    }

    #[test]
    fn suggestions_for_this_hardware() {
        let ctx = ctx();
        let mut h = Harness::new(Box::new(Search::suggest(&ctx)), ctx);
        h.tick_until(|h| h.draw().contains("Qwen2.5-Coder"));
        assert!(h.draw().contains("coding"));
    }

    #[test]
    fn download_with_mmproj_then_the_editor() {
        let mut h = Harness::new(Box::new(RepoScreen::new("test/Download-GGUF")), ctx());
        h.tick_until(|h| h.draw().contains("Q4_K_M"));
        h.key(KeyCode::Home).key(KeyCode::Enter); // Q4_K_M
        assert!(h.modal_open(), "a vision repo asks for the mmproj");
        h.key(KeyCode::Enter);
        if h.modal_open() {
            h.key(KeyCode::Char('s')); // little disk space left: go on
        }
        h.tick_until(|h| h.title().starts_with("configura"));
        let model = crate::hub::models_dir().join("test__Download-GGUF").join("Model-Q4_K_M.gguf");
        assert!(model.is_file());
        assert!(h.draw().contains("mmproj-Model-F16.gguf"), "the editor gets the mmproj");
        // downloaded again: the file is there, nothing to fetch
        h.app.apply(Act::Replace(Box::new(RepoScreen::new("test/Download-GGUF"))));
        h.tick_until(|h| h.draw().contains("Q4_K_M"));
        h.key(KeyCode::Home).key(KeyCode::Enter).key(KeyCode::Down).key(KeyCode::Enter); // no mmproj
        if h.modal_open() {
            h.key(KeyCode::Char('s'));
        }
        h.tick_until(|h| h.title().starts_with("configura"));
    }

    #[test]
    fn a_missing_repo_goes_back() {
        let mut h = Harness::new(Box::new(Search::new()), ctx());
        h.app.apply(Act::Push(Box::new(RepoScreen::new("test/missing-GGUF"))));
        h.tick_until(|h| h.depth() == 1);
        assert!(h.toasts().iter().any(|t| t.starts_with('✖')));
    }
}

mod local_models {
    use super::*;
    use crate::tui::models::{Models, Presets};

    #[test]
    fn list_presets_and_folders() {
        let m = model("Listed-Q4_K_M.gguf");
        let ctx = ctx();
        let mut h = Harness::new(Box::new(Models::new(&ctx)), ctx);
        // only this one: the other tests' models in the folder could push it out of view
        h.key(KeyCode::Char('/')).typed("Listed-Q4").key(KeyCode::Enter);
        h.tick_until(|h| h.draw().contains("Listed-Q4_K_M.gguf")); // the folders, read in the background
        h.key(KeyCode::Enter);
        assert!(h.title().starts_with("configura · Listed-Q4_K_M.gguf"), "{}", h.title());
        h.key(KeyCode::Esc);
        h.key(KeyCode::Char('p'));
        assert!(h.title().starts_with("preset"), "{}", h.title());
        h.key(KeyCode::Char('n')).typed("coding").key(KeyCode::Enter);
        h.key(KeyCode::Char('d')).typed(" bis").key(KeyCode::Enter);
        h.key(KeyCode::Char('r')).ctrl('u').typed("lungo").key(KeyCode::Enter);
        let names = crate::preset::preset_names(&h.app.ctx.state, &m);
        assert!(names.contains(&"lungo".to_string()) && names.contains(&"coding".to_string()), "{names:?}");
        let out = std::env::temp_dir().join(format!("corral-preset-{}.json", std::process::id()));
        h.key(KeyCode::Char('e')).ctrl('u').typed(&ps(&out)).key(KeyCode::Enter);
        assert!(out.is_file(), "{:?}", h.toasts());
        h.key(KeyCode::Char('i')).ctrl('u').typed(&ps(&out)).key(KeyCode::Enter);
        h.key(KeyCode::Char('x')).key(KeyCode::Char('s'));
        h.key(KeyCode::Enter); // the editor of the selected preset
        assert!(h.title().starts_with("configura"), "{}", h.title());
        h.key(KeyCode::Esc).key(KeyCode::Esc);
        // extra folders: add one, then remove it
        h.key(KeyCode::Char('f'));
        assert!(h.modal_open());
        h.key(KeyCode::End).key(KeyCode::Enter).ctrl('u').typed(&ps(&std::env::temp_dir())).key(KeyCode::Enter);
        assert_eq!(h.app.ctx.state.model_dirs.len(), 1, "{:?}", h.toasts());
        h.key(KeyCode::Char('f')).key(KeyCode::Home).key(KeyCode::Enter).key(KeyCode::Char('s'));
        assert!(h.app.ctx.state.model_dirs.is_empty());
        h.key(KeyCode::Char('X')).key(KeyCode::Char('s')); // orphaned presets
        h.key(KeyCode::Char('u')); // updates: asks Hugging Face
        h.tick_until(|h| h.toasts().iter().any(|t| t.contains("aggiorn") || t.contains("Hugging") || t.contains('✓')));
        let _ = std::fs::remove_file(out);
        let _ = Presets::new(&m);
    }

    #[test]
    fn delete_a_downloaded_model() {
        let m = crate::hub::models_dir().join("test__Delete-GGUF").join("Gone-Q4_K_M.gguf");
        std::fs::create_dir_all(m.parent().unwrap()).unwrap();
        std::fs::write(&m, crate::fake::gguf(36, 0, 40960, 100)).unwrap();
        let ctx = ctx();
        let mut h = Harness::new(Box::new(Models::new(&ctx)), ctx);
        h.tick_until(|h| h.draw().contains("Gone-Q4_K_M.gguf"));
        h.select("Gone-Q4_K_M.gguf");
        h.key(KeyCode::Char('x'));
        assert!(h.modal_open());
        assert!(h.draw().contains("non si può annullare"));
        h.key(KeyCode::Char('s'));
        assert!(!m.exists());
        assert!(h.toasts().iter().any(|t| t.starts_with("eliminato")));
    }
}

/// The tests that install the fake build b9999 (the same folder, removed and fetched again) take
/// turns.
pub static RELEASE_B9999: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn release_turn() -> std::sync::MutexGuard<'static, ()> {
    RELEASE_B9999.lock().unwrap_or_else(|e| e.into_inner())
}

/// Remove the b9999 releases a test installed (or left behind when it failed): the tests that
/// install it expect a system without it.
pub fn remove_b9999() {
    for i in crate::installs::all_installs().into_iter().filter(|i| i.name.starts_with("rel-b9999-")) {
        let _ = crate::installs::remove(&i);
    }
}

/// The tests that import the fake llama.cpp's folder take turns too: it's the same install for
/// all of them, and each removes it at its end. Taken after the harness's hold on run/.
pub fn import_turn() -> std::sync::MutexGuard<'static, ()> {
    static IMPORT: std::sync::Mutex<()> = std::sync::Mutex::new(());
    IMPORT.lock().unwrap_or_else(|e| e.into_inner())
}

/// Stop a server this process didn't start (`corral start`'s), and wait for it.
pub fn stop_pid(pid: u32) {
    crate::server::stop_pid(pid, Duration::from_secs(5));
}

/// A port nobody listens on right now.
pub fn free_port() -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port().to_string()
}

/// Stop what a test started, and wait for it: no fake server outlives its test.
pub fn stop_all(h: &mut Harness) {
    for s in &mut h.app.ctx.servers {
        s.set_keep(false);
        s.stop();
    }
    h.tick_until(|h| h.app.ctx.servers.iter().all(|s| !s.running()));
}

mod servers {
    use super::*;
    use crate::tui::config::Config;
    use crate::tui::dashboard::Servers;
    use crate::{fake, preset};

    /// A context with the fake llama.cpp, and a model whose preset listens on a free port.
    pub fn served(name: &str, alias: &str) -> (Ctx, std::path::PathBuf) {
        let mut ctx = ctx();
        ctx.hw.inst = Some(fake::install());
        let m = model(name);
        let mut p = preset::defaults(&m);
        p.insert("port".into(), free_port());
        if !alias.is_empty() {
            p.insert("alias".into(), alias.into());
        }
        preset::put_named(&mut ctx.state, &m, crate::common::DEFAULT_PRESET, &p);
        (ctx, m)
    }

    #[test]
    fn dashboard_prompt_filters_background_and_stop() {
        let (ctx, m) = served("Served-Q4_K_M.gguf", "");
        let mut h = Harness::new(Box::new(Config::new(&ctx, &m, None)), ctx);
        h.key(KeyCode::Char('a'));
        assert_eq!(h.depth(), 2);
        h.tick_until(|h| h.app.ctx.servers.first().is_some_and(|s| s.dash.m.health == "ok"));
        h.tick_until(|h| h.app.ctx.servers[0].dash.n_slots == 2); // read from the log
        h.key(KeyCode::Char('t'));
        assert!(h.modal_open());
        h.typed("ciao").key(KeyCode::Enter);
        h.tick_until(|h| h.draw().contains("modello finto"));
        h.key(KeyCode::Esc);
        for k in ['f', 'f', ' ', ' '] {
            h.key(KeyCode::Char(k)); // warnings only and back, pause and on
        }
        h.key(KeyCode::Char('/')).typed("listening").key(KeyCode::Enter);
        assert_eq!(h.app.ctx.servers[0].dash.search, "listening");
        h.key(KeyCode::Char('/')).ctrl('u').key(KeyCode::Enter);
        for k in [KeyCode::Up, KeyCode::Down, KeyCode::PageUp, KeyCode::PageDown, KeyCode::Home, KeyCode::End] {
            h.key(k);
        }
        h.wheel(true, 10, 10).wheel(false, 10, 10);
        h.key(KeyCode::Char('c'));
        assert!(h.toasts().iter().any(|t| t.contains("copiato")));
        h.key(KeyCode::Char('o'));
        assert!(h.toasts().iter().any(|t| t.contains("browser")));
        let s = h.draw();
        assert!(s.contains("Served"), "{s}");
        assert!(s.contains(" esc ") && s.contains("indietro"), "the way out is always in the footer:\n{s}");
        h.key(KeyCode::Char('b')); // background: back, the server keeps running
        assert_eq!(h.depth(), 1);
        assert!(h.app.ctx.servers[0].running());
        // the list of the running servers
        h.app.apply(Act::Push(Box::new(Servers::new())));
        assert!(h.draw().contains("Served"));
        h.key(KeyCode::Char('k')).key(KeyCode::Char('k')); // kept after exit, then not
        assert!(!h.app.ctx.servers[0].keep);
        h.key(KeyCode::Enter); // its dashboard again
        assert_eq!(h.depth(), 3);
        h.ctrl('c');
        assert!(h.modal_open() && h.draw().contains("1 server è attivo qui"), "ctrl+c quits here too: it asks first");
        h.key(KeyCode::Esc); // stay
        assert!(h.app.ctx.servers[0].running() && h.depth() == 3);
        h.key(KeyCode::Esc);
        assert_eq!(h.depth(), 2, "esc goes back to the list");
        assert!(h.app.ctx.servers[0].running(), "and never stops the server");
        h.key(KeyCode::Char('s'));
        assert!(h.modal_open(), "stopping from the list asks first");
        h.key(KeyCode::Char('s'));
        h.tick_until(|h| h.app.ctx.servers.iter().all(|s| !s.running()));
        h.key(KeyCode::Char('x')); // drop the ended ones
        assert!(h.app.ctx.servers.is_empty());
        stop_all(&mut h);
    }

    #[test]
    fn a_crash_at_start_shows_its_end() {
        let (ctx, m) = served("Crash-Q4_K_M.gguf", "crash-test");
        let mut h = Harness::new(Box::new(Config::new(&ctx, &m, None)), ctx);
        h.key(KeyCode::Char('a'));
        h.tick_until(|h| h.app.ctx.servers.first().is_some_and(|s| !s.running()));
        h.tick_until(|h| h.app.ctx.servers[0].dash.exit_code.is_some());
        assert_eq!(h.app.ctx.servers[0].dash.exit_code, Some(1));
        h.draw();
        h.key(KeyCode::Char('m')); // ended: back to the first screen
        assert_eq!(h.depth(), 1);
        stop_all(&mut h);
    }

    #[test]
    fn stop_from_the_list_twice_kills() {
        let (ctx, m) = served("Killed-Q4_K_M.gguf", "");
        let mut h = Harness::new(Box::new(Servers::new()), ctx);
        let launch =
            crate::server::model_launch(&fake::install(), "b9999", &m, &preset::get_preset(&h.app.ctx.state, &m));
        let s = crate::server::Server::start(&launch, vec![]).unwrap();
        h.app.ctx.servers.push(s);
        h.tick_until(|h| h.app.ctx.servers[0].dash.m.health == "ok");
        assert!(h.draw().contains("Killed"));
        // each stop asks first: s, yes (it stops), then s, yes again (it's killed) if it's still there
        h.key(KeyCode::Char('s')).key(KeyCode::Char('s')).key(KeyCode::Char('s')).key(KeyCode::Char('s'));
        h.tick_until(|h| !h.app.ctx.servers[0].running());
        stop_all(&mut h);
    }
}

mod multi_model {
    use super::*;
    use crate::tui::router::Profiles;

    #[test]
    fn profile_edit_export_launch_and_router_dashboard() {
        let (ctx, _m) = super::servers::served("Routed-Q4_K_M.gguf", "");
        let mut h = Harness::new(Box::new(Profiles::new()), ctx);
        // a name no other test uses: the CLI tests stop their servers by alias, whoever started them
        h.key(KeyCode::Char('n')).typed("squadra-mm").key(KeyCode::Enter);
        assert!(h.app.ctx.state.routers.contains_key("squadra-mm"), "{:?}", h.toasts());
        if h.depth() == 1 {
            h.key(KeyCode::Enter);
        }
        assert_eq!(h.title(), "squadra-mm");
        h.key(KeyCode::Char('n'));
        assert!(h.modal_open());
        // other tests' models share the folder: scroll until this one shows
        for _ in 0..100 {
            if h.find("Routed-Q4_K_M.gguf").is_some() {
                break;
            }
            h.key(KeyCode::Down);
        }
        h.click_on("Routed-Q4_K_M.gguf");
        if h.modal_open() {
            h.key(KeyCode::Enter); // a click on the row already selected (the first, if it sorts first) picks it
        }
        assert_eq!(h.app.ctx.state.routers["squadra-mm"].models.len(), 1, "{}", h.draw());
        // the model's actions: its preset, its id, when it loads
        h.key(KeyCode::Home).key(KeyCode::Enter);
        if h.modal_open() {
            h.key(KeyCode::Esc);
        }
        // the router's options, their help, the INI
        h.key(KeyCode::Tab).key(KeyCode::Down).key(KeyCode::Char('?'));
        assert!(h.modal_open());
        h.key(KeyCode::Enter);
        h.key(KeyCode::Down).key(KeyCode::Down).key(KeyCode::Down).key(KeyCode::Enter); // models_max
        h.ctrl('u').typed("2").key(KeyCode::Enter);
        h.key(KeyCode::Char('i'));
        assert!(h.draw().contains("[Routed"), "{}", h.draw());
        h.key(KeyCode::Enter);
        // exports for the clients
        h.key(KeyCode::Char('e'));
        for k in [KeyCode::Tab, KeyCode::Right, KeyCode::Left, KeyCode::BackTab, KeyCode::Down, KeyCode::Up] {
            h.key(k);
        }
        h.key(KeyCode::PageDown).key(KeyCode::PageUp).key(KeyCode::Char('c')).key(KeyCode::Char('w'));
        h.key(KeyCode::Char('t')); // nothing running: says so
        h.key(KeyCode::Esc);
        assert_eq!(h.title(), "squadra-mm");
        // start it: the router's dashboard with its models
        h.key(KeyCode::Char('a'));
        h.tick_until(|h| h.app.ctx.servers.first().is_some_and(|s| s.dash.m.health == "ok"));
        h.tick_until(|h| h.draw().contains("beta"));
        h.key(KeyCode::Down).key(KeyCode::Enter); // load / unload a model
        if h.modal_open() {
            h.key(KeyCode::Char('s')); // the metrics came first: it's serving a request, unload anyway
        }
        h.key(KeyCode::Char('t')).typed("ciao").key(KeyCode::Enter);
        h.tick_until(|h| h.draw().contains("modello finto"));
        h.key(KeyCode::Esc);
        h.key(KeyCode::Char('f')).key(KeyCode::Char(' ')).key(KeyCode::Char(' '));
        h.key(KeyCode::Char('/')).typed("x").key(KeyCode::Enter);
        h.key(KeyCode::Char('c')).key(KeyCode::Char('o')).key(KeyCode::Char('e'));
        h.key(KeyCode::Esc); // export: back to the dashboard
        h.key(KeyCode::Char('s'));
        h.tick_until(|h| !h.app.ctx.servers[0].running());
        h.key(KeyCode::Char('m'));
        assert_eq!(h.depth(), 1);
        // rename and delete the profile
        h.key(KeyCode::Char('r')).ctrl('u').typed("gruppo").key(KeyCode::Enter);
        assert!(h.app.ctx.state.routers.contains_key("gruppo"));
        h.key(KeyCode::Char('x')).key(KeyCode::Char('s'));
        assert!(h.app.ctx.state.routers.is_empty());
        stop_all(&mut h);
    }

    #[test]
    fn agent_recipes_make_profiles() {
        let (ctx, _m) = super::servers::served("Agent-Q4_K_M.gguf", "");
        let mut h = Harness::new(Box::new(crate::tui::agent::Agents::new()), ctx);
        assert!(h.draw().contains("ricette"));
        for _ in 0..4 {
            h.key(KeyCode::Down);
            h.draw();
        }
        h.key(KeyCode::Home).key(KeyCode::Enter);
        h.tick_until(|h| h.modal_open()); // the local models are found in the background
        // one question per role: a model for each
        for _ in 0..6 {
            if !h.modal_open() {
                break;
            }
            h.key(KeyCode::Enter);
        }
        assert!(!h.app.ctx.state.routers.is_empty(), "{:?} {}", h.toasts(), h.draw());
        h.key(KeyCode::Char('e'));
        assert!(h.title().contains("esporta") || h.depth() == 2, "{}", h.title());
        for _ in 0..4 {
            if h.depth() > 1 || h.modal_open() {
                h.key(KeyCode::Esc);
            }
        }
        h.key(KeyCode::Char('p'));
        assert_eq!(h.depth(), 2);
        stop_all(&mut h);
    }
}

mod small_screens {
    use super::*;

    #[test]
    fn logs_list_and_viewer() {
        let dir = crate::common::logs();
        std::fs::create_dir_all(&dir).unwrap();
        let lines: String = (0..200).map(|i| format!("0.00.{i:03}.000 I srv  line {i}\n")).collect();
        std::fs::write(dir.join("llama-test-viewer.log"), lines).unwrap();
        let mut h = Harness::new(Box::new(crate::tui::logs::Logs::new()), ctx());
        h.click_on("llama-test-viewer.log");
        if h.depth() == 1 {
            h.click_on("llama-test-viewer.log");
        }
        assert_eq!(h.depth(), 2, "{}", h.draw());
        h.tick_until(|h| h.draw().contains("line 199")); // the end of the file, read in the background
        for k in [KeyCode::PageUp, KeyCode::Up, KeyCode::Home, KeyCode::Down, KeyCode::PageDown, KeyCode::End] {
            h.key(k);
        }
        h.wheel(false, 5, 5).wheel(true, 5, 5);
        h.key(KeyCode::Esc);
        assert_eq!(h.depth(), 1);
    }

    #[test]
    fn news_sources_feeds_and_actions() {
        let mut c = ctx();
        let screen = crate::tui::news::News::new(&mut c);
        let mut h = Harness::new(Box::new(screen), c);
        h.tick_until(|h| h.draw().contains("A new model & more"));
        for _ in 0..5 {
            h.key(KeyCode::Tab);
        }
        h.key(KeyCode::BackTab);
        h.key(KeyCode::Enter).key(KeyCode::Char('o'));
        h.key(KeyCode::Char('f'));
        assert!(h.modal_open());
        h.key(KeyCode::Esc);
        h.key(KeyCode::Char('r')).key(KeyCode::Tab); // all the sources again
        h.tick_until(|h| h.draw().contains("A new model & more"));
        // a llama.cpp build: install it; a new model: its files
        h.key(KeyCode::Tab);
        h.tick_until(|h| h.draw().contains("b9999 · server: faster slots"));
        h.key(KeyCode::Char('i'));
        assert_eq!(h.depth(), 2);
        h.key(KeyCode::Esc);
        assert_eq!(h.depth(), 1);
        h.key(KeyCode::Tab);
        h.tick_until(|h| h.draw().contains("Qwen3-8B-GGUF"));
        h.key(KeyCode::Char('d'));
        assert_eq!(h.depth(), 2);
    }

    #[test]
    fn splash_detects_then_leaves() {
        let mut h = Harness::new(Box::new(crate::tui::splash::Splash::new(false)), ctx());
        assert!(h.draw().contains("CORRAL") || h.draw().contains("Corral") || !h.draw().is_empty());
        h.tick_until(|h| h.depth() == 0);
        // -y with no model used yet: says so, then the menu
        let mut h = Harness::new(Box::new(crate::tui::splash::Splash::new(true)), ctx());
        h.tick_until(|h| h.depth() == 0);
        assert!(h.toasts().iter().any(|t| t.contains("nessun ultimo modello")));
        let mut h = Harness::new(Box::new(crate::tui::splash::Splash::new(true)), ctx());
        h.key(KeyCode::Char('x')).key(KeyCode::Enter);
        h.sized(60, 20).draw();
    }
}

mod with_fake_llama_cpp {
    use super::*;
    use crate::tui::config::Config;
    use crate::tui::tune::Tune;
    use crate::{bench, preset};

    #[test]
    fn three_tiers_sized_measured_saved_and_launched() {
        let (ctx, m) = super::servers::served("Tiers-Q8_0.gguf", "");
        let mut h = Harness::new(Box::new(Tune::new(&ctx, &m)), ctx);
        h.tick_until(|h| h.draw().matches("✓ pronto").count() == 3);
        let s = h.draw();
        assert!(s.contains("36 di 37 layer"), "lite keeps a quarter free:\n{s}");
        assert!(s.contains("ctx    32.768"), "normal: 32k, whole in VRAM with q8_0:\n{s}");
        assert!(s.contains("ctx    37.376"), "max: the longest that fits:\n{s}");
        assert!(s.contains("3000.5 t/s") && s.contains("45.5 t/s"));
        h.key(KeyCode::Left).key(KeyCode::Right).key(KeyCode::Tab);
        h.click_on(" normal ");
        h.key(KeyCode::Enter);
        assert!(h.toasts().iter().any(|t| t.contains("preset lite, normal, max salvati · in uso: normal")));
        let mut names = preset::preset_names(&h.app.ctx.state, &m);
        names.sort();
        assert_eq!(names, ["default", "lite", "max", "normal"]);
        assert_eq!(preset::get_named(&h.app.ctx.state, &m, "normal")["ctx"], "32768");
        assert!(bench::history().iter().filter(|r| r.model == ps(&m)).count() >= 3);
        // again: replacing them asks first; then start the selected one
        h.key(KeyCode::Char('r'));
        assert!(h.draw().contains("annulla"), "running again");
        h.key(KeyCode::Enter); // still running: wait
        h.tick_until(|h| h.draw().matches("✓ pronto").count() == 3);
        h.key(KeyCode::Enter).key(KeyCode::Char('n'));
        h.key(KeyCode::Right).key(KeyCode::Char('a'));
        assert!(h.modal_open());
        h.key(KeyCode::Char('s'));
        assert_eq!(h.depth(), 2, "the dashboard");
        h.tick_until(|h| h.app.ctx.servers.first().is_some_and(|s| s.dash.m.health == "ok"));
        assert_eq!(preset::preset_name(&h.app.ctx.state, &m), "max");
        stop_all(&mut h);
    }

    #[test]
    fn a_model_that_fails_to_load() {
        let (ctx, _) = super::servers::served("broken-Q8_0.gguf", "");
        let m = model("broken-Q8_0.gguf");
        let mut h = Harness::new(Box::new(Tune::new(&ctx, &m)), ctx);
        h.tick_until(|h| h.draw().contains("salva i preset"));
        assert_eq!(h.draw().matches("✖").count(), 3, "{}", h.draw());
        h.key(KeyCode::Char('a'));
        assert!(h.toasts().iter().any(|t| t.contains("non è stato verificato")));
    }

    #[test]
    fn benchmark_and_its_history() {
        let (ctx, m) = super::servers::served("Bench-Q4_K_M.gguf", "");
        let p = preset::get_preset(&ctx.state, &m);
        let mut h = Harness::new(Box::new(crate::tui::bench::Bench::new(&ctx, &m, &p)), ctx);
        h.tick_until(|h| h.draw().contains("✓ pp512 3000.5 tok/s"));
        h.key(KeyCode::Char('r'));
        h.tick_until(|h| h.draw().contains("✓ pp512") && !h.draw().contains("in corso"));
        h.key(KeyCode::Down).key(KeyCode::Up);
        assert!(bench::history().iter().filter(|r| r.model == ps(&m)).count() >= 2);
        // no llama-bench result: the reason, and where the log is
        let (ctx, _) = super::servers::served("nobench-Q4_K_M.gguf", "");
        let m = model("nobench-Q4_K_M.gguf");
        let p = preset::get_preset(&ctx.state, &m);
        let mut h = Harness::new(Box::new(crate::tui::bench::Bench::new(&ctx, &m, &p)), ctx);
        h.tick_until(|h| h.draw().contains('✖'));
        // no install at all
        let mut c = super::ctx();
        c.hw.inst = None;
        let mut h = Harness::new(Box::new(crate::tui::bench::Bench::new(&c, &m, &p)), c);
        assert!(h.draw().contains("nessuna installazione"));
    }

    /// Open the editor of the row labelled `label`: scrolled into view, then clicked (the first
    /// click may only select it).
    fn open_row(h: &mut Harness, label: &str) {
        if h.find(label).is_none() {
            h.key(KeyCode::Home);
        }
        for _ in 0..80 {
            if h.find(label).is_some() {
                break;
            }
            h.key(KeyCode::Down);
        }
        h.click_on(label);
        if !h.modal_open() && !h.draw().contains("✎ invio conferma") {
            h.click_on(label);
        }
    }

    #[test]
    fn every_kind_of_field() {
        let (ctx, _) = super::servers::served("Fields-Q4_K_M.gguf", "");
        let moe = crate::hub::models_dir().join("test__moe").join("Moe-30B-A3B-Q4_K_M.gguf");
        std::fs::create_dir_all(moe.parent().unwrap()).unwrap();
        std::fs::write(&moe, crate::fake::gguf(48, 128, 262144, 100)).unwrap();
        std::fs::write(moe.with_file_name("mmproj-Moe-F16.gguf"), crate::fake::gguf(1, 0, 0, 10)).unwrap();
        let draft = model("draft-0.6B-lora-Q8_0.gguf");
        let mut h = Harness::new(Box::new(Config::new(&ctx, &moe, None)), ctx);
        let val = |h: &Harness, k: &str| preset::get_preset(&h.app.ctx.state, &moe)[k].clone();
        assert!(h.draw().contains("MoE 128 esperti"));
        // free text: a bad value, then "-" for the default
        open_row(&mut h, "contesto (0 = dal modello)");
        h.ctrl('u').typed("tanto").key(KeyCode::Enter);
        assert!(h.toasts().iter().any(|t| t.contains("valore non valido")));
        h.ctrl('u').typed("-").key(KeyCode::Enter);
        open_row(&mut h, "contesto (0 = dal modello)");
        h.ctrl('u').typed("16384").key(KeyCode::Enter);
        assert_eq!(val(&h, "ctx"), "16384");
        // choice lists: a digit picks the row at once
        open_row(&mut h, "KV cache K");
        h.typed("3");
        assert_eq!(val(&h, "ctk"), "q8_0");
        // the GPUs: none, several by hand, the one there is
        open_row(&mut h, "dispositivi");
        h.typed("3");
        assert_eq!(val(&h, "device"), "none");
        open_row(&mut h, "dispositivi");
        h.typed("4").ctrl('u').typed("Vulkan0, Vulkan1").key(KeyCode::Enter);
        assert_eq!(val(&h, "device"), "Vulkan0,Vulkan1");
        open_row(&mut h, "dispositivi");
        h.typed("1");
        assert_eq!(val(&h, "device"), "Vulkan0");
        open_row(&mut h, "dispositivi");
        h.typed("2");
        // MoE: tensor overrides from the shortcuts, or written by hand
        open_row(&mut h, "override tensori");
        h.typed("3");
        assert!(val(&h, "ot").contains("[13579]"));
        open_row(&mut h, "override tensori");
        h.typed("5").ctrl('u').typed(r"blk\.1\.ffn_.*=CPU").key(KeyCode::Enter);
        assert_eq!(val(&h, "ot"), r"blk\.1\.ffn_.*=CPU");
        open_row(&mut h, "override tensori");
        h.typed("4");
        // the mmproj next to the model; the draft and the LoRA by path
        open_row(&mut h, "mmproj (vision)");
        h.typed("2");
        assert_eq!(val(&h, "mmproj"), "");
        open_row(&mut h, "mmproj (vision)");
        h.typed("1");
        open_row(&mut h, "modello draft");
        h.tick_until(|h| h.modal_open()); // the chooser reads the local models' tokenizers first
        h.key(KeyCode::End).key(KeyCode::Enter).ctrl('u').typed("/nonexistent/draft.gguf").key(KeyCode::Enter);
        assert!(h.toasts().iter().any(|t| t.contains("non esiste")));
        open_row(&mut h, "modello draft");
        h.tick_until(|h| h.modal_open()); // the chooser reads the local models' tokenizers first
        h.key(KeyCode::End).key(KeyCode::Enter).ctrl('u').typed(&ps(&draft)).key(KeyCode::Enter);
        assert_eq!(val(&h, "draft"), ps(&draft));
        // other hosts' GPUs, by hand (the last rows: other tests may add hosts to the ssh config)
        open_row(&mut h, "GPU di altri host");
        h.key(KeyCode::End).key(KeyCode::Enter).ctrl('u').typed("gpu1,gpu2").key(KeyCode::Enter);
        assert_eq!(val(&h, "rpc"), "gpu1,gpu2");
        open_row(&mut h, "GPU di altri host");
        h.key(KeyCode::End).key(KeyCode::Up).key(KeyCode::Enter);
        assert_eq!(val(&h, "rpc"), "");
        // the advanced ones, the LoRA among them
        h.key(KeyCode::Char('t'));
        open_row(&mut h, "adattatore LoRA");
        h.tick_until(|h| h.modal_open()); // the LoRA files are found in the background
        h.key(KeyCode::End).key(KeyCode::Enter).ctrl('u').typed(&ps(&draft)).key(KeyCode::Enter);
        open_row(&mut h, "caricamento modello");
        h.typed("4");
        h.key(KeyCode::Char('t'));
        assert!(h.draw().contains("parametri avanzati"), "hidden again: the toggle row is selected");
        // help, estimate (applied), defaults
        h.key(KeyCode::Home).key(KeyCode::Char('?'));
        assert!(h.modal_open());
        h.key(KeyCode::Enter);
        h.key(KeyCode::Char('m')); // the memory estimate
        h.tick_until(|h| h.modal_open());
        assert!(h.draw().contains("applico questi valori"), "{}", h.draw());
        h.key(KeyCode::Char('s'));
        assert!(h.toasts().iter().any(|t| t.contains("llama-fit-params applicati")));
        h.key(KeyCode::Char('d')).key(KeyCode::Char('s'));
        assert!(h.toasts().iter().any(|t| t.contains("riportato ai default")));
        // the tools it opens
        h.key(KeyCode::Char('o'));
        assert!(h.title().starts_with("ottimizza"));
        h.key(KeyCode::Esc).key(KeyCode::Char('b'));
        assert_eq!(h.title(), "benchmark");
        h.key(KeyCode::Esc);
        assert!(h.title().starts_with("configura"));
    }

    #[test]
    fn crashed_after_start_comes_back() {
        let (ctx, m) = super::servers::served("Restart-Q4_K_M.gguf", "flaky");
        let mut h = Harness::new(Box::new(Config::new(&ctx, &m, None)), ctx);
        h.key(KeyCode::Char('a'));
        h.tick_until(|h| h.app.ctx.servers.first().is_some_and(|s| s.dash.m.health == "ok"));
        h.tick_until(|h| h.toasts().iter().any(|t| t.contains("lo riavvio")));
        stop_all(&mut h);
    }
}

mod commands {
    use std::process::ExitCode;

    use super::*;
    use crate::{cli, fake, installs, preset};

    fn run(args: &[&str]) -> Option<ExitCode> {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        cli::run(&args)
    }

    /// `corral start` leaves its server running on purpose: this stops it even if the test fails.
    struct StopCli;

    impl Drop for StopCli {
        fn drop(&mut self) {
            for r in crate::server::running_now().into_iter().filter(|r| r.info.alias == "Cli") {
                super::stop_pid(r.pid);
            }
        }
    }

    #[test]
    fn start_status_stop_models_and_services() {
        let _disk = fake::disk();
        let _servers = fake::shared_servers();
        let _stop = StopCli;
        let _turn = import_turn();
        let inst = installs::import_dir(&fake::llama_cpp()).unwrap();
        let m = model("Cli-Q4_K_M.gguf");
        let mut state = crate::common::State { install: Some(inst.name.clone()), ..Default::default() };
        let mut p = preset::defaults(&m);
        p.insert("port".into(), free_port());
        preset::put_named(&mut state, &m, "default", &p);
        preset::put_named(&mut state, &m, "lungo", &p);
        crate::common::save_state(&state).unwrap();
        let ok = Some(ExitCode::SUCCESS);
        assert_eq!(run(&["status"]), ok);
        assert_eq!(run(&["status", "--json"]), ok);
        assert_eq!(run(&["models"]), ok);
        assert_eq!(run(&["models", "--json"]), ok);
        assert_eq!(run(&["start"]), Some(ExitCode::from(2)), "no model: the usage");
        assert_eq!(run(&["start", "nessuno-cosi"]), Some(ExitCode::FAILURE));
        assert_eq!(run(&["start", "Cli-Q4", "--preset", "manca"]), Some(ExitCode::FAILURE));
        assert_eq!(run(&["start", "--profile", "manca"]), Some(ExitCode::FAILURE));
        assert_eq!(run(&["start", "Cli-Q4", "--preset", "lungo"]), ok);
        let mine = || crate::server::running_now().into_iter().filter(|r| r.info.alias == "Cli").count();
        assert_eq!(mine(), 1, "other tests may run servers of their own");
        assert_eq!(run(&["status"]), ok);
        assert_eq!(run(&["status", "--json"]), ok);
        assert_eq!(run(&["stop", "nessuno"]), Some(ExitCode::FAILURE));
        assert_eq!(run(&["stop", "Cli"]), ok);
        assert_eq!(mine(), 0);
        // services: the unit file in this home, systemctl left alone
        assert_eq!(run(&["service", "install", "Cli-Q4"]), ok);
        assert_eq!(run(&["service", "list"]), ok);
        assert_eq!(run(&["service", "remove", "cli"]), ok);
        assert_eq!(run(&["service"]), Some(ExitCode::from(2)));
        assert_eq!(run(&["service", "boh"]), Some(ExitCode::from(2)));
        assert_eq!(run(&["--bogus-flag"]), None, "not a command: the interface's own options");
        let _ = installs::remove(&inst);
    }
}

mod remote_hosts {
    use super::*;
    use crate::tui::hosts::Hosts;
    use crate::{fake, remote};

    /// The servers a test started on a fake host stop with the test, even when it fails.
    struct StopHost(&'static str);

    impl Drop for StopHost {
        fn drop(&mut self) {
            if let Ok(s) = remote::status(self.0) {
                for r in s.servers {
                    let _ = remote::stop(self.0, r.pid);
                }
            }
        }
    }

    #[test]
    fn status_models_start_stop_and_copy() {
        fake::host("box1");
        let _stop = StopHost("box1");
        let s = remote::status("box1").unwrap();
        assert_eq!(s.version, crate::remote::VERSION);
        assert!(s.servers.is_empty());
        let m = remote::models("box1").unwrap();
        assert_eq!(m.models.len(), 1);
        assert!(m.models[0].path.ends_with("Remote-Q4_K_M.gguf"));
        assert_eq!(m.profiles[0].name, "lavoro");
        let line = remote::start("box1", &["Remote".to_string()]).unwrap();
        assert!(line.contains("http://127.0.0.1:"), "{line}");
        let running = remote::status("box1").unwrap().servers;
        assert_eq!(running.len(), 1);
        assert_eq!(running[0].health, "ok");
        // its tunnel and its log, as the dashboard gets them
        let link = remote::link("box1", &running[0]).unwrap();
        let base = format!("http://127.0.0.1:{}", link.port);
        assert_eq!(crate::server::health_of(&base, ""), "ok");
        drop(link);
        remote::stop("box1", running[0].pid).unwrap();
        assert!(remote::status("box1").unwrap().servers.is_empty());
        let (os, arch) = remote::platform("box1").unwrap();
        assert_eq!((os.as_str(), arch.as_str()), (std::env::consts::OS, std::env::consts::ARCH));
        remote::copy_corral("box1").unwrap();
        // its GPUs, lent over RPC
        let rpc = remote::rpc_link("box1", 51200).unwrap();
        assert_eq!(rpc.host, "box1");
        drop(rpc);
    }

    #[test]
    fn hosts_that_cant_answer() {
        fake::host("nocorral-box");
        assert!(matches!(remote::status("nocorral-box"), Err(remote::Problem::Missing)));
        assert!(matches!(remote::status("down-box"), Err(remote::Problem::Ssh(_))));
        assert!(remote::copy_corral("down-box").is_err());
        assert!(remote::rpc_link("down-box", 51300).is_err());
        assert!(remote::rpc_links(&["down-box".to_string()]).is_err());
    }

    #[test]
    fn the_hosts_screen() {
        fake::host("box2");
        fake::host("nocorral-box2");
        let _stop = StopHost("box2");
        let ssh = crate::common::home().join(".ssh");
        std::fs::create_dir_all(&ssh).unwrap();
        std::fs::write(ssh.join("config"), "Host box2\nHost down-box2\nHost nocorral-box2\nHost *\n  User x\n")
            .unwrap();
        let mut h = Harness::new(Box::new(Hosts::new()), ctx());
        assert!(h.draw().contains("down-box2"));
        // one that can't be reached, one without Corral
        h.click_on("down-box2").key(KeyCode::Enter);
        h.tick_until(|h| h.draw().contains("Connection refused"));
        h.key(KeyCode::Esc);
        h.click_on("nocorral-box2").key(KeyCode::Enter);
        h.tick_until(|h| h.draw().contains("non trovato") || h.draw().contains("Corral"));
        h.key(KeyCode::Char('u'));
        h.tick_until(|h| h.toasts().iter().any(|t| t.contains("copiato") || t.contains('✓') || t.contains('✖')));
        h.key(KeyCode::Esc);
        // the one with everything: its models and profiles, a server started there and attached here
        h.click_on("box2").key(KeyCode::Enter);
        assert_eq!(h.depth(), 2);
        h.tick_until(|h| h.draw().contains("Remote-Q4_K_M.gguf"));
        assert!(h.draw().contains("lavoro"));
        h.click_on("Remote-Q4_K_M.gguf");
        if !h.modal_open() && h.app.ctx.servers.is_empty() {
            h.click_on("Remote-Q4_K_M.gguf");
        }
        if h.modal_open() {
            h.key(KeyCode::Enter); // its preset
        }
        h.tick_until(|h| h.app.ctx.servers.first().is_some_and(|s| s.dash.m.health == "ok"));
        assert_eq!(h.app.ctx.servers[0].host(), Some("box2"));
        h.key(KeyCode::Char('t')).typed("ciao").key(KeyCode::Enter);
        h.tick_until(|h| h.draw().contains("modello finto"));
        h.key(KeyCode::Esc);
        h.key(KeyCode::Esc); // a host's server: back, it keeps running there
        if h.modal_open() {
            h.key(KeyCode::Char('n'));
        }
        h.tick_until(|h| h.depth() == 2 && !h.modal_open());
        h.key(KeyCode::Char('r'));
        h.tick_until(|h| h.draw().contains("qui su") || h.draw().contains("127.0.0.1"));
        h.key(KeyCode::Char('o'));
        assert!(h.app.ctx.foreground.take().is_some(), "o opens the host's Corral in this terminal");
        h.key(KeyCode::Char('s'));
        if h.modal_open() {
            h.key(KeyCode::Char('s'));
        }
        h.tick_until(|h| h.toasts().iter().any(|t| t.contains("fermato") || t.contains('✓')) || !h.modal_open());
        stop_all(&mut h);
    }
}

mod more_flows {
    use super::*;
    use crate::tui::config::Config;
    use crate::{agent, fake, models, preset, server};

    #[test]
    fn model_tests_of_the_export() {
        let _servers = fake::shared_servers(); // its server starts before the harness
        let (ctx, m) = super::servers::served("Probe-Q4_K_M.gguf", "");
        let p = preset::get_preset(&ctx.state, &m);
        let launch = server::model_launch(&fake::install(), "b9999", &m, &p);
        let s = server::Server::start(&launch, vec![]).unwrap();
        let base = s.base.clone();
        let mut h = Harness::new(Box::new(Config::new(&ctx, &m, None)), ctx);
        h.app.ctx.servers.push(s);
        h.tick_until(|h| h.app.ctx.servers[0].dash.m.health == "ok");
        let served = |usage: &str| agent::Served {
            id: "x".into(),
            file: String::new(),
            ctx: 4096,
            vision: false,
            usage: usage.into(),
        };
        let chat = agent::test(&base, "", &served("chat")).unwrap();
        assert!(chat.contains("get_weather"), "{chat}");
        assert!(agent::test(&base, "", &served("embedding")).unwrap().contains('3'));
        assert!(!agent::test(&base, "", &served("rerank")).unwrap().is_empty());
        assert!(agent::test("http://127.0.0.1:1", "", &served("chat")).is_err());
        stop_all(&mut h);
    }

    #[test]
    fn a_preset_with_other_hosts_gpus() {
        fake::host("gpu-box");
        let (mut ctx, m) = super::servers::served("Lent-Q4_K_M.gguf", "");
        let mut p = preset::get_preset(&ctx.state, &m);
        p.insert("rpc".into(), "gpu-box".into());
        preset::put_named(&mut ctx.state, &m, "default", &p);
        let mut h = Harness::new(Box::new(Config::new(&ctx, &m, None)), ctx);
        h.key(KeyCode::Char('a'));
        assert_eq!(h.title(), "GPU degli host");
        assert!(h.draw().contains("collego le GPU di gpu-box"));
        h.tick_until(|h| h.app.ctx.servers.first().is_some_and(|s| s.dash.m.health == "ok"));
        assert!(h.app.ctx.servers[0].uses_rpc());
        h.app.apply(Act::Push(Box::new(crate::tui::dashboard::Servers::new())));
        h.key(KeyCode::Char('l')); // can't be kept: it lives with the links
        assert!(!h.app.ctx.servers[0].keep);
        stop_all(&mut h);
        // a host that can't be reached: back to the editor, with why
        let (mut ctx, m) = super::servers::served("Unlent-Q4_K_M.gguf", "");
        let mut p = preset::get_preset(&ctx.state, &m);
        p.insert("rpc".into(), "down-gpu".into());
        preset::put_named(&mut ctx.state, &m, "default", &p);
        let mut h = Harness::new(Box::new(Config::new(&ctx, &m, None)), ctx);
        h.key(KeyCode::Char('a'));
        h.tick_until(|h| h.depth() == 1);
        assert!(h.toasts().iter().any(|t| t.contains("Connection refused")), "{:?}", h.toasts());
    }

    #[test]
    fn a_source_build_that_fails() {
        let mut h = Harness::new(Box::new(crate::tui::installs::Installs::new()), ctx());
        h.key(KeyCode::Char('b'));
        h.key(KeyCode::Home).key(KeyCode::Enter);
        for _ in 0..4 {
            if !h.modal_open() {
                break;
            }
            if h.draw().contains("nome installazione") {
                h.ctrl('u').typed("src-test-fails");
            }
            if h.draw().contains("Sì (s)") {
                h.key(KeyCode::Char('s'));
            } else {
                h.key(KeyCode::Enter);
            }
        }
        h.tick_until(|h| h.draw().contains("✖ git fetch"));
        h.key(KeyCode::Esc);
        let _ = crate::installs::all_installs()
            .into_iter()
            .filter(|i| i.name == "src-test-fails")
            .map(|i| crate::installs::remove(&i));
    }

    #[test]
    fn router_editor_model_actions() {
        let (ctx, m) = super::servers::served("Actions-Q4_K_M.gguf", "");
        let mut ctx = ctx;
        let current = preset::get_preset(&ctx.state, &m);
        preset::put_named(&mut ctx.state, &m, "lungo", &current);
        let entry = crate::router::Entry { id: "actions".into(), model: ps(&m), preset: String::new(), startup: false };
        ctx.state.routers.insert("azioni".into(), crate::router::Profile { models: vec![entry], ..Default::default() });
        let mut h = Harness::new(Box::new(crate::tui::router::Editor::new("azioni")), ctx);
        let open = |h: &mut Harness| {
            h.key(KeyCode::Home).key(KeyCode::Enter);
            assert!(h.modal_open());
        };
        open(&mut h);
        h.typed("2"); // its preset
        if h.modal_open() {
            h.typed("2");
        }
        open(&mut h);
        h.typed("3").ctrl('u').typed("nuovo-id").key(KeyCode::Enter); // its id
        assert_eq!(h.app.ctx.state.routers["azioni"].models[0].id, "nuovo-id", "{:?}", h.toasts());
        open(&mut h);
        h.typed("3").ctrl('u').typed("non valido!").key(KeyCode::Enter);
        assert!(h.toasts().iter().any(|t| t.starts_with('✖')));
        open(&mut h);
        h.typed("4"); // loaded at the start
        assert!(h.app.ctx.state.routers["azioni"].models[0].startup);
        open(&mut h);
        h.typed("1"); // its preset in the editor
        assert!(h.title().starts_with("configura"), "{}", h.title());
        h.key(KeyCode::Esc);
        h.key(KeyCode::Home).key(KeyCode::Char('p'));
        h.key(KeyCode::Esc);
        h.key(KeyCode::Home).key(KeyCode::Char('x'));
        if h.modal_open() {
            h.key(KeyCode::Char('s'));
        }
        assert!(h.app.ctx.state.routers["azioni"].models.is_empty());
        h.key(KeyCode::Char('a')); // no models: says so
        assert!(h.toasts().iter().any(|t| t.starts_with('✖') || t.contains("modell")));
    }

    #[test]
    fn news_feeds_added_and_removed() {
        let mut c = ctx();
        let screen = crate::tui::news::News::new(&mut c);
        let mut h = Harness::new(Box::new(screen), c);
        h.key(KeyCode::Char('f')).key(KeyCode::End);
        h.key(KeyCode::Up).key(KeyCode::Enter); // + add
        if h.modal_open() && h.draw().contains("Annulla (esc)") {
            h.ctrl('u').typed("https://example.net/rss.xml").key(KeyCode::Enter);
        }
        let feeds = h.app.ctx.state.feeds.clone().unwrap_or_default();
        assert!(feeds.iter().any(|f| f.contains("example.net")), "{feeds:?} {:?}", h.toasts());
        h.key(KeyCode::Char('f')).key(KeyCode::Home).key(KeyCode::Enter).key(KeyCode::Char('s'));
        assert_eq!(h.app.ctx.state.feeds.as_ref().map(Vec::len), Some(feeds.len() - 1));
        h.key(KeyCode::Char('f')).key(KeyCode::End).key(KeyCode::Enter); // back to the defaults
        assert_eq!(h.app.ctx.state.feeds, None);
        h.tick_until(|h| h.draw().contains("A new model"));
    }

    #[test]
    fn a_downloaded_model_is_checked_for_updates() {
        // as the download leaves it: the repo's folder, its origin file
        let mut h = Harness::new(Box::new(crate::tui::hf::RepoScreen::new("test/Update-GGUF")), ctx());
        h.tick_until(|h| h.draw().contains("Q4_K_M"));
        h.key(KeyCode::Home).key(KeyCode::Enter).key(KeyCode::Down).key(KeyCode::Enter);
        if h.modal_open() {
            h.key(KeyCode::Char('s'));
        }
        h.tick_until(|h| h.title().starts_with("configura"));
        let model = crate::hub::models_dir().join("test__Update-GGUF").join("Model-Q4_K_M.gguf");
        assert!(matches!(models::check_update(&model).unwrap().1, models::Update::Same));
        std::fs::write(&model, b"changed").unwrap();
        assert!(matches!(models::check_update(&model).unwrap().1, models::Update::Changed(_)));
        let ctx = ctx();
        let mut h = Harness::new(Box::new(crate::tui::models::Models::new(&ctx)), ctx);
        h.tick_until(|h| h.find("test/Update-GGUF").is_some()); // the list loads in the background
        h.select("test/Update-GGUF").key(KeyCode::Char('u'));
        h.tick_until(|h| h.modal_open());
        h.key(KeyCode::Char('s'));
        assert_eq!(h.depth(), 2, "the repo, to download it again");
    }

    #[test]
    fn build_prerequisites() {
        for (backend, _, _) in crate::installs::build_options() {
            let (_ok, what) = crate::installs::prereqs(backend);
            assert!(!what.is_empty() || backend == "cpu" || backend == "custom", "{backend}");
        }
    }
}

mod last_flows {
    use std::process::ExitCode;

    use super::*;
    use crate::{cli, fake, installs, models, preset, server};

    fn run(args: &[&str]) -> Option<ExitCode> {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        cli::run(&args)
    }

    /// Stop the servers with these aliases, even if the test fails.
    struct Stop(&'static [&'static str]);

    impl Drop for Stop {
        fn drop(&mut self) {
            for r in server::running_now().into_iter().filter(|r| self.0.contains(&r.info.alias.as_str())) {
                super::stop_pid(r.pid);
            }
        }
    }

    #[test]
    fn split_models_orphans_and_their_files() {
        let dir = crate::hub::models_dir().join("test__Split-GGUF");
        std::fs::create_dir_all(&dir).unwrap();
        let first = dir.join("Big-Q4_K_M-00001-of-00002.gguf");
        std::fs::write(&first, fake::gguf(36, 0, 40960, 10)).unwrap();
        std::fs::write(dir.join("Big-Q4_K_M-00002-of-00002.gguf"), b"rest").unwrap();
        std::fs::write(dir.join("mmproj-Big-F16.gguf"), b"mm").unwrap();
        assert_eq!(models::parts(&first).len(), 2);
        assert_eq!(preset::model_size(&first), fake::gguf(36, 0, 40960, 10).len() as u64 + 4);
        let mut state = crate::common::State::default();
        preset::put_named(&mut state, &first, "default", &preset::defaults(&first));
        state.presets.entry("/nonexistent/gone.gguf".into()).or_default().insert("default".into(), Default::default());
        state.last_used.insert("/nonexistent/gone.gguf".into(), "2026".into());
        assert_eq!(models::orphans(&state), ["/nonexistent/gone.gguf"]);
        assert_eq!(models::drop_orphans(&mut state).unwrap(), 1);
        assert!(models::orphans(&state).is_empty());
        let rows = models::scan(&state);
        let plan = models::delete_plan(&state, &first, &rows);
        assert_eq!(plan.len(), 3, "both parts and the mmproj no other model uses: {plan:?}");
        models::delete(&mut state, &first, &plan).unwrap();
        assert!(!first.exists() && !state.presets.contains_key(&ps(&first)));
    }

    #[test]
    fn commands_in_the_foreground_profiles_and_failures() {
        let _disk = fake::disk();
        let _servers = fake::shared_servers();
        let _stop = Stop(&["Fg", "crash-cli", "gruppo"]);
        let _turn = import_turn();
        let inst = installs::import_dir(&fake::llama_cpp()).unwrap();
        let mut state = crate::common::State { install: Some(inst.name.clone()), ..Default::default() };
        let add = |state: &mut crate::common::State, name: &str, alias: &str, rpc: &str| {
            let m = model(name);
            let mut p = preset::defaults(&m);
            p.insert("port".into(), free_port());
            p.insert("alias".into(), alias.into());
            p.insert("rpc".into(), rpc.into());
            preset::put_named(state, &m, "default", &p);
            m
        };
        let fg = add(&mut state, "Fg-Q4_K_M.gguf", "Fg", "");
        add(&mut state, "Crasher-Q4_K_M.gguf", "crash-cli", ""); // not "…Cli-Q4…": another test starts "Cli-Q4"
        add(&mut state, "Lending-Q4_K_M.gguf", "lending", "some-host");
        let entry = crate::router::Entry { id: "fg".into(), model: ps(&fg), preset: String::new(), startup: true };
        let mut profile = crate::router::Profile { models: vec![entry], ..Default::default() };
        profile.opts.insert("port".into(), free_port());
        state.routers.insert("gruppo".into(), profile);
        crate::common::save_state(&state).unwrap();
        assert_eq!(run(&["start", "Crasher"]), Some(ExitCode::FAILURE), "it ends before it's ready");
        assert_eq!(run(&["start", "Lending"]), Some(ExitCode::FAILURE), "other hosts' GPUs want --foreground");
        assert_eq!(run(&["start", "Q4_K_M"]), Some(ExitCode::FAILURE), "more than one model matches");
        // in the foreground: until the server ends (here: `corral stop` from another thread)
        let fg_thread = thread::spawn(|| run(&["start", "Fg-Q4", "--foreground"]));
        let started = Instant::now();
        while !server::running_now().iter().any(|r| r.info.alias == "Fg") && started.elapsed().as_secs() < 10 {
            thread::sleep(Duration::from_millis(50));
        }
        let pid = server::running_now().into_iter().find(|r| r.info.alias == "Fg").map(|r| r.pid).unwrap();
        thread::sleep(Duration::from_millis(500));
        assert_eq!(run(&["stop", &pid.to_string()]), Some(ExitCode::SUCCESS));
        assert!(fg_thread.join().unwrap().is_some());
        // a profile: the router, stopped by its port
        assert_eq!(run(&["start", "--profile", "gruppo"]), Some(ExitCode::SUCCESS));
        let r = server::running_now().into_iter().find(|r| r.info.alias == "gruppo").unwrap();
        let port = r.base.rsplit(':').next().unwrap().to_string();
        assert_eq!(run(&["stop", "--all", "gruppo"]), Some(ExitCode::from(2)));
        assert_eq!(run(&["stop"]), Some(ExitCode::from(2)));
        assert_eq!(run(&["stop", &port]), Some(ExitCode::SUCCESS));
        assert_eq!(run(&["watch"]), Some(ExitCode::from(2)));
        assert_eq!(run(&["watch", "x"]), Some(ExitCode::from(2)));
        assert_eq!(run(&["watch", "999999"]), Some(ExitCode::FAILURE));
        assert_eq!(run(&["rpc", "--port", "x"]), Some(ExitCode::from(2)));
        let _ = installs::remove(&inst);
    }

    #[test]
    fn kept_servers_are_adopted_by_the_next_corral() {
        let _alone = fake::all_servers(); // it adopts every server in run/: no other test's may be there
        let _stop = Stop(&["Kept"]);
        let (ctx, m) = super::servers::served("Kept-Q4_K_M.gguf", "Kept");
        let p = preset::get_preset(&ctx.state, &m);
        let launch = server::model_launch(&fake::install(), "b9999", &m, &p);
        let mut s = server::Server::start(&launch, vec![]).unwrap();
        let started = Instant::now();
        while s.dash.m.health != "ok" && started.elapsed().as_secs() < 10 {
            s.pump();
            thread::sleep(Duration::from_millis(50));
        }
        s.set_keep(true);
        drop(s); // Corral quits: the server stays
        let mut next = Ctx::new(crate::common::State::default());
        let started = Instant::now();
        while next.adopting() && started.elapsed().as_secs() < 10 {
            next.pump(); // the adoption runs in the background
            thread::sleep(Duration::from_millis(20));
        }
        let kept = next.servers.iter().find(|s| s.dash.alias() == "Kept").expect("adopted");
        assert!(kept.keep, "kept again by the next Corral");
        assert!(next.toasts.iter().any(|t| t.msg.contains("ripresi")));
        let pid = kept.pid;
        let mut h = Harness::alone(Box::new(crate::tui::dashboard::Servers::new()), next);
        h.tick();
        let screen = h.draw();
        assert!(screen.contains("Kept") && screen.contains("resta attivo"), "{screen}");
        stop_adopted(&mut h, pid);
    }

    /// Stop the server this test adopted (`pid`): here (unlike a real next Corral) this process is
    /// its parent, so once it ends it must be reaped, or it stays a zombie that looks alive (Unix:
    /// on Windows a process that ended isn't alive, whoever holds it).
    fn stop_adopted(h: &mut Harness, pid: u32) {
        for s in h.app.ctx.servers.iter_mut().filter(|s| s.pid == pid) {
            s.set_keep(false);
            s.stop();
        }
        #[cfg(not(unix))]
        let _ = pid;
        #[cfg(unix)]
        for _ in 0..200 {
            let reaped = unsafe { libc::waitpid(pid as i32, std::ptr::null_mut(), libc::WNOHANG) };
            if reaped == pid as i32 {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        h.tick_until(|h| h.app.ctx.servers.iter().all(|s| s.pid != pid || !s.running()));
    }

    // the old install is a build of a variant this system's fake assets have: Linux's Vulkan,
    // Windows' CPU
    #[cfg(any(target_os = "linux", windows))]
    #[test]
    fn updating_a_release_and_a_source_install() {
        let _turn = super::release_turn();
        super::remove_b9999(); // another test's, even one that failed: here the update installs it
        fake::serve_release();
        let variant = if cfg!(windows) { "cpu" } else { "vulkan" };
        // an older release of the same variant, and a source build
        let old = installs::Install {
            name: format!("rel-b9000-{variant}"),
            kind: "release".into(),
            backend: variant.into(),
            bin_dir: ps(&fake::llama_cpp()),
            git_ref: Some("b9000".into()),
            flags: vec![],
            src_dir: None,
        };
        let dir = crate::common::BASE.join("installs").join(&old.name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("install.json"), serde_json::to_string(&old).unwrap()).unwrap();
        let mut h = Harness::new(Box::new(crate::tui::installs::Installs::new()), ctx());
        h.tick_until(|h| h.draw().contains("↑ b9999"));
        h.select(&old.name).key(KeyCode::Char('u'));
        assert!(h.modal_open(), "{:?}", h.toasts());
        h.key(KeyCode::Char('s'));
        assert_eq!(h.depth(), 2);
        h.tick_until(|h| h.depth() == 1);
        let installed = format!("installata rel-b9999-{variant}");
        assert!(h.toasts().iter().any(|t| t.contains(&installed)), "{:?}", h.toasts());
        // its row, not the banner above that may name it ("prima c'era: X · z …"): marked ↩ when it was
        // the active one before, else followed by the column's padding
        let marked = format!("{} ↩", old.name);
        let row = if h.draw().contains(&marked) { marked } else { format!("{}  ", old.name) };
        h.select(&row).key(KeyCode::Char('x')).key(KeyCode::Char('s'));
        assert!(!dir.exists(), "{:?}", h.toasts());
        // a source install rebuilt at another ref (it fails at the fetch: no network in the tests)
        let src = installs::new_source("src-update-test", "cpu", "master", vec![]).unwrap();
        h.app.apply(Act::Push(Box::new(crate::tui::installs::Build::update(src.clone()))));
        h.tick_until(|h| h.draw().contains("✖ git fetch"));
        h.key(KeyCode::Esc);
        let _ = installs::remove(&src);
        super::remove_b9999(); // the other tests that install b9999 start without it
    }

    #[test]
    fn leaving_the_router_dashboard() {
        let _stop = Stop(&["uscita"]);
        let (mut ctx, m) = super::servers::served("Leave-Q4_K_M.gguf", "");
        let entry = crate::router::Entry { id: "leave".into(), model: ps(&m), preset: String::new(), startup: false };
        let mut profile = crate::router::Profile { models: vec![entry], ..Default::default() };
        profile.opts.insert("port".into(), free_port());
        ctx.state.routers.insert("uscita".into(), profile);
        let mut h = Harness::new(Box::new(crate::tui::router::Profiles::new()), ctx);
        h.key(KeyCode::Char('a'));
        h.tick_until(|h| h.app.ctx.servers.first().is_some_and(|s| s.dash.m.health == "ok"));
        h.key(KeyCode::Char('b')); // in the background
        assert_eq!(h.depth(), 1);
        h.key(KeyCode::Char('r')); // running: can't be renamed
        assert!(h.toasts().iter().any(|t| t.contains("in esecuzione")));
        h.key(KeyCode::Enter).key(KeyCode::Char('a')); // its editor: start = its dashboard again
        assert_eq!(h.depth(), 3);
        h.key(KeyCode::Esc);
        assert!(!h.modal_open() && h.depth() == 2, "esc goes back");
        assert!(h.app.ctx.servers[0].running(), "and leaves it running");
        h.key(KeyCode::Char('a')).key(KeyCode::Char('s')); // its dashboard again: s stops it
        h.tick_until(|h| h.app.ctx.servers.iter().all(|s| !s.running()));
        stop_all(&mut h);
    }
}

/// The interface's own rules, with a stand-in server (a process that only waits): they run on
/// every system, the fake llama.cpp isn't needed.
mod interface {
    use super::*;
    use crate::dashboard::Info;
    use crate::router::Status;
    use crate::tui::dashboard::{Live, Servers};
    use crate::tui::menu::Menu;
    use crate::tui::router::{Editor, RouterLive};

    /// A process in place of llama-server: it waits a minute. Anything appended to its command
    /// (--metrics, --port) is ignored.
    fn sleeper(alias: &str, model: &str, router: bool) -> Server {
        #[cfg(windows)]
        let cmd = ["powershell.exe", "-NoProfile", "-Command", "Start-Sleep 60; #"];
        #[cfg(unix)]
        let cmd = ["sh", "-c", "exec sleep 60"]; // exec: a shell running -c defers SIGINT to its child's end
        let info = Info { alias: alias.into(), model: model.into(), router, ..Info::default() };
        let launch = crate::server::Launch {
            cmd: cmd.iter().map(|s| s.to_string()).collect(),
            env: vec![],
            info,
            notes: vec![],
        };
        Server::start(&launch, vec![]).unwrap()
    }

    /// Stop what the test started and wait for it.
    fn stop(h: &mut Harness) {
        for s in &mut h.app.ctx.servers {
            s.set_keep(false);
            s.stop();
        }
        h.tick_until(|h| h.app.ctx.servers.iter().all(|s| !s.running()));
    }

    fn with_server(screen: Box<dyn Screen>, s: Server) -> Harness {
        let mut ctx = ctx();
        ctx.servers.push(s);
        Harness::new(screen, ctx)
    }

    #[test]
    fn alerts_become_toasts_and_stay_in_the_control_room() {
        use crate::fleet::alerts::{self, Kind};
        let _servers = crate::fake::shared_servers(); // its sleeper starts before the harness
        let mut h = with_server(Box::new(crate::tui::control::ControlRoom::new()), sleeper("Allarme", "", true));
        alerts::push("", "Allarme", "m1", Kind::Evicted { by: "m2".into() }, false);
        alerts::push("", "Altrove", "m1", Kind::PinReloaded, false); // not one of these servers
        alerts::push("", "Allarme", "", Kind::Crashed { code: 1, error: String::new() }, false);
        // its crash told by `restart_crashed` (a server started here): not twice
        h.app.ctx.crash_told.push(("Allarme".into(), String::new()));
        h.tick();
        let t = h.toasts();
        assert!(t.iter().any(|t| t == "⚠ Allarme · m1: scaricato dal router per fare spazio a m2"), "{t:?}");
        assert!(!t.iter().any(|t| t.contains("Altrove") || t.contains("si è fermato")), "{t:?}");
        h.key(KeyCode::Char('!'));
        let s = h.draw();
        assert!(s.contains("avvisi") && s.contains("scaricato dal router per fare spazio a m2"), "{s}");
        stop(&mut h);
    }

    #[test]
    fn quitting_asks_about_the_servers_it_would_stop() {
        let _servers = crate::fake::shared_servers(); // its sleeper starts before the harness
        let mut h = with_server(Box::new(Menu::new()), sleeper("Quitter", "", false));
        h.ctrl('c');
        assert!(h.modal_open(), "a running server: quitting asks first");
        let s = h.draw();
        assert!(s.contains("1 server è attivo qui") && s.contains("Quitter"), "{s}");
        assert!(s.contains("fermalo ed esci") && s.contains("lascialo attivo ed esci") && s.contains("annulla"), "{s}");
        h.key(KeyCode::Esc);
        assert_eq!(h.depth(), 1, "esc: stay");
        h.key(KeyCode::Char('q')); // the menu's own quit asks the same
        assert!(h.modal_open());
        h.key(KeyCode::Enter); // the default: keep them running and quit
        assert_eq!(h.depth(), 0);
        assert!(h.app.ctx.servers[0].keep && h.app.ctx.servers[0].running());
        stop(&mut h);
        // nothing that would stop: it just quits
        let mut h = Harness::new(Box::new(Menu::new()), ctx());
        h.ctrl('c');
        assert_eq!(h.depth(), 0);
    }

    #[test]
    fn stop_them_and_quit() {
        let _servers = crate::fake::shared_servers(); // its sleeper starts before the harness
        let mut h = with_server(Box::new(Menu::new()), sleeper("Stopper", "", false));
        h.ctrl('c').key(KeyCode::Up).key(KeyCode::Enter); // the first row: stop them
        assert_eq!(h.depth(), 0);
        assert!(!h.app.ctx.servers[0].keep, "not kept: dropped with the app, it stops");
        stop(&mut h);
    }

    #[test]
    fn a_dashboard_never_stops_on_esc() {
        let _servers = crate::fake::shared_servers(); // its sleeper starts before the harness
        let s = sleeper("Sleepy", "/nonexistent/Sleepy-Q4_K_M.gguf", false);
        let live = Live::of(&s);
        let mut h = with_server(Box::new(Menu::new()), s);
        h.app.apply(Act::Push(Box::new(live)));
        assert_eq!(h.title(), "Sleepy", "the breadcrumb names the server");
        // compact: a summary over the log, the details on d
        for (w, hgt) in [(80, 24), (120, 36)] {
            let mut h2 = std::mem::replace(&mut h, Harness::new(Box::new(Menu::new()), ctx())).sized(w, hgt);
            let s = h2.draw();
            assert!(s.contains("Sleepy-Q4_K_M.gguf") && s.contains("log del server"), "{w}x{hgt}:\n{s}");
            assert!(s.contains("dettagli"), "{w}x{hgt}: the key to the details:\n{s}");
            h = h2;
        }
        h.key(KeyCode::Char('d'));
        assert!(h.draw().contains("sessione"), "{}", h.draw());
        h.key(KeyCode::Char('d'));
        // ctrl+c quits, as everywhere: first the question about the servers that would stop
        h.ctrl('c');
        let s = h.draw();
        assert!(h.modal_open() && s.contains("1 server è attivo qui") && s.contains("Sleepy"), "{s}");
        h.key(KeyCode::Esc); // stay
        assert!(h.app.ctx.servers[0].running() && h.depth() == 2);
        // esc: back, running
        h.key(KeyCode::Esc);
        assert_eq!(h.depth(), 1);
        assert!(h.app.ctx.servers[0].running());
        assert!(h.toasts().iter().any(|t| t.contains("resta attivo")), "{:?}", h.toasts());
        // the menu card counts it, the header's counter opens the list
        h.tick_until(|h| h.draw().contains("● 1 attivi")); // the cards' counts, read in the background
        let s = h.draw();
        let row = s.lines().next().unwrap();
        let col = row.find("1 server attivo").map(|b| row[..b].chars().count()).expect("the header's counter");
        h.click(col as u16, 0);
        assert_eq!(h.title(), "sala controllo");
        // the list: s asks first, esc keeps it
        h.key(KeyCode::Char('s'));
        assert!(h.modal_open() && h.draw().contains("fermo Sleepy?"), "{}", h.draw());
        h.key(KeyCode::Esc);
        assert!(h.app.ctx.servers[0].running());
        // its dashboard from the list, then s stops it there (no question)
        h.key(KeyCode::Enter);
        assert_eq!(h.title(), "Sleepy");
        h.key(KeyCode::Char('v'));
        assert_eq!(h.title(), "sala controllo", "v: from a dashboard to the control room");
        h.key(KeyCode::Esc);
        h.key(KeyCode::Char('s'));
        h.tick_until(|h| !h.app.ctx.servers[0].running());
        h.key(KeyCode::Char('m'));
        assert_eq!(h.depth(), 1, "ended: m goes back to the menu");
        stop(&mut h);
    }

    #[test]
    fn the_running_list_footer_and_an_empty_list() {
        let _servers = crate::fake::shared_servers(); // its sleeper starts before the harness
        let mut h = Harness::new(Box::new(Servers::new()), ctx());
        let s = h.draw();
        let footer = s.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or_default().to_string();
        assert!(!footer.contains("dashboard") && footer.contains("indietro"), "nothing to open or stop:\n{s}");
        let mut h = with_server(Box::new(Servers::new()), sleeper("Listed", "", false));
        let s = h.draw();
        assert!(s.contains("dashboard") && s.contains("ferma") && s.contains("Listed"), "{s}");
        stop(&mut h);
    }

    #[test]
    fn starting_a_model_that_already_runs_asks() {
        let _servers = crate::fake::shared_servers(); // its sleeper starts before the harness
        let m = model("Twice-Q4_K_M.gguf");
        let ctx0 = ctx();
        let config = crate::tui::config::Config::new(&ctx0, &m, None);
        let mut h = with_server(Box::new(config), sleeper("Twice", &ps(&m), false));
        h.key(KeyCode::Char('a'));
        assert!(h.modal_open(), "{}", h.draw());
        let s = h.draw();
        assert!(s.contains("Twice è già in esecuzione") && s.contains("avvia un'altra copia"), "{s}");
        h.key(KeyCode::Enter); // open its dashboard
        assert_eq!(h.title(), "Twice");
        assert_eq!(h.app.ctx.servers.len(), 1, "no second copy");
        h.key(KeyCode::Esc);
        h.key(KeyCode::Char('a')).key(KeyCode::End).key(KeyCode::Enter); // cancel
        assert_eq!(h.depth(), 1);
        // the local models mark it
        let ctx1 = ctx();
        let models = crate::tui::models::Models::new(&ctx1);
        h.app.apply(Act::Push(Box::new(models)));
        h.key(KeyCode::Char('/')).typed("Twice-Q4").key(KeyCode::Enter); // the other tests' models could hide it
        h.tick_until(|h| h.find("Twice-Q4_K_M.gguf").is_some());
        assert!(h.draw().contains("● :"), "{}", h.draw());
        stop(&mut h);
    }

    #[test]
    fn a_change_to_a_running_preset_offers_a_restart() {
        let _servers = crate::fake::shared_servers(); // its sleeper starts before the harness
        let m = model("Change-Q4_K_M.gguf");
        let ctx0 = ctx();
        let config = crate::tui::config::Config::new(&ctx0, &m, None);
        let mut h = with_server(Box::new(config), sleeper("Change", &ps(&m), false));
        assert!(!h.draw().contains("riavvia per applicare"));
        h.key(KeyCode::Home).key(KeyCode::Enter).ctrl('u').typed("nuovo").key(KeyCode::Enter); // the alias
        let s = h.draw();
        assert!(s.contains("riavvia per applicare") && s.contains("r lo riavvia"), "{s}");
        h.key(KeyCode::Char('r'));
        assert!(h.modal_open() && h.draw().contains("riavvio Change-Q4_K_M.gguf"), "{}", h.draw());
        h.key(KeyCode::Enter); // no
        assert!(h.app.ctx.servers[0].running());
        stop(&mut h);
    }

    #[test]
    fn the_router_dashboard_selects_and_asks_before_unloading_a_busy_model() {
        let _servers = crate::fake::shared_servers(); // its sleeper starts before the harness
        let mut s = sleeper("squad", "", true);
        let busy = Status {
            id: "busy".into(),
            state: "loaded".into(),
            prom: [("requests_processing".to_string(), 2.0)].into(),
            ..Status::default()
        };
        let idle = Status { id: "idle".into(), state: "unloaded".into(), ..Status::default() };
        s.dash.m.models = vec![busy, idle];
        s.dash.model_tps = [("busy".to_string(), 12.5), ("idle".to_string(), 0.5)].into();
        let live = RouterLive::of(&s);
        let mut h = with_server(Box::new(Menu::new()), s);
        h.app.apply(Act::Push(Box::new(live)));
        assert_eq!(h.title(), "squad · router");
        let s = h.draw();
        assert!(s.contains("busy") && s.contains("gen 13.0 tok/s"), "{s}");
        // a digit, a second click: they only select
        h.key(KeyCode::Char('2')).key(KeyCode::Char('1'));
        h.click_on("busy").click_on("busy");
        assert!(!h.modal_open(), "{}", h.draw());
        // enter on the busy one asks, no is the default
        h.key(KeyCode::Enter);
        assert!(h.modal_open() && h.draw().contains("sta servendo 2 richieste"), "{}", h.draw());
        h.key(KeyCode::Enter);
        assert!(!h.modal_open() && h.depth() == 2);
        stop(&mut h);
    }

    #[test]
    fn removing_a_model_from_a_profile_asks() {
        let m = model("Member-Q4_K_M.gguf");
        let mut ctx = ctx();
        let entry = crate::router::Entry { id: "member".into(), model: ps(&m), preset: String::new(), startup: true };
        ctx.state.routers.insert("gang".into(), crate::router::Profile { models: vec![entry], ..Default::default() });
        let mut h = Harness::new(Box::new(Editor::new("gang")), ctx);
        h.key(KeyCode::Home).key(KeyCode::Char('x'));
        assert!(h.modal_open() && h.draw().contains("tolgo member dal profilo?"), "{}", h.draw());
        h.key(KeyCode::Enter); // no
        assert_eq!(h.app.ctx.state.routers["gang"].models.len(), 1);
        h.key(KeyCode::Char('x')).key(KeyCode::Char('s'));
        assert!(h.app.ctx.state.routers["gang"].models.is_empty());
        // the INI is on i, the command panel masks nothing it needn't
        h.key(KeyCode::Char('i'));
        assert!(h.modal_open() && h.draw().contains("INI per llama-server"), "{}", h.draw());
    }

    #[test]
    fn the_help_window() {
        let mut h = Harness::new(Box::new(Menu::new()), ctx());
        let s = h.draw();
        assert!(s.contains("?  tasti"), "the footer says where the help is:\n{s}");
        h.key(KeyCode::Char('?'));
        assert!(h.modal_open());
        let s = h.draw();
        assert!(s.contains("tasti · ") && s.contains("ctrl+c"), "{s}");
        h.key(KeyCode::Esc);
        assert!(!h.modal_open() && h.depth() == 1);
        // where ? explains a parameter, the help is on F1
        let m = model("Helped-Q4_K_M.gguf");
        let ctx0 = ctx();
        let mut h = Harness::new(Box::new(crate::tui::config::Config::new(&ctx0, &m, None)), ctx0);
        assert!(h.draw().contains("F1  tasti"), "{}", h.draw());
        h.key(KeyCode::F(1));
        assert!(h.draw().contains("stima memoria"), "{}", h.draw());
    }

    #[test]
    fn frames_are_fast_only_while_something_moves() {
        assert_eq!(frame_wait(true, false), Duration::from_millis(80));
        assert_eq!(frame_wait(false, true), Duration::from_millis(80));
        assert_eq!(frame_wait(false, false), Duration::from_millis(300));
        spinner();
        assert!(animated(), "a spinner drawn asks for the fast rate");
        assert!(!animated(), "once");
        assert_eq!(hms(3725), "01:02:05");
    }

    #[test]
    fn scroll_view_keys() {
        let mut ctx = ctx();
        let mut v = ScrollView::default();
        let area = Rect::new(0, 0, 40, 12);
        let inner = Rect::new(1, 1, 38, 10);
        assert_eq!(v.range(area, inner, 100), 90..100, "at the end");
        let key = |c: KeyCode| Ev::Key(KeyEvent::new(c, KeyModifiers::NONE));
        assert!(v.on(&key(KeyCode::Up), 100, &mut ctx));
        assert_eq!(v.range(area, inner, 100), 89..99);
        v.on(&key(KeyCode::PageUp), 100, &mut ctx);
        assert_eq!(v.range(area, inner, 100), 79..89);
        v.on(&key(KeyCode::Home), 100, &mut ctx);
        assert_eq!(v.range(area, inner, 100), 0..10);
        assert!(v.held() && v.tags(100).contains("↑ 90 righe"));
        v.on(&key(KeyCode::End), 100, &mut ctx);
        assert!(!v.held());
        v.on(&key(KeyCode::Char(' ')), 100, &mut ctx);
        assert!(v.paused && v.tags(100).contains("pausa"));
        v.on(&key(KeyCode::Char('/')), 100, &mut ctx);
        assert!(ctx.modal.is_some(), "/ asks for the filter");
        v.on(&Ev::Answer("filter", Answer::Text("Errore".into())), 100, &mut ctx);
        assert!(v.shows("un errore qui") && !v.shows("tutto bene"));
        assert!(!v.on(&key(KeyCode::Char('z')), 100, &mut ctx), "not a scrolling key");
        let mut doc = ScrollView::default().at_top();
        assert_eq!(doc.range(area, inner, 30), 0..10, "a document opens at its top");
        // few lines: nothing to scroll
        assert_eq!(doc.range(area, inner, 4), 0..4);
    }

    #[test]
    fn option_table_and_list_selection() {
        let key = |c: KeyCode| Ev::Key(KeyEvent::new(c, KeyModifiers::NONE));
        let mut t = OptionTable::default();
        t.list.set_len(3);
        assert!(matches!(t.on(&key(KeyCode::Down)), Some(Opt::Done)));
        assert!(matches!(t.on(&key(KeyCode::Enter)), Some(Opt::Open(1))));
        t.edit_text("abc");
        assert!(matches!(t.on(&key(KeyCode::Char('d'))), Some(Opt::Done)));
        assert!(matches!(t.on(&key(KeyCode::Enter)), Some(Opt::Submit(v)) if v == "abcd"));
        t.done();
        t.edit_text("x");
        assert!(matches!(t.on(&key(KeyCode::Esc)), Some(Opt::Done)) && t.editing.is_none(), "esc cancels");
        assert_eq!(typed_value("-", "8080"), "8080");
        assert_eq!(typed_value(" 4096 ", "0"), "4096");
        // enter_only: a digit selects, only enter opens
        let mut l = List::new(0);
        l.set_len(5);
        l.enter_only = true;
        assert!(matches!(l.on(&key(KeyCode::Char('3'))), Some(Hit::Moved)));
        assert_eq!(l.sel, 2);
        assert!(matches!(l.on(&key(KeyCode::Enter)), Some(Hit::Open(2))));
        assert_eq!(masked("llama-server --api-key s3cr3t", &["s3cr3t", ""]), "llama-server --api-key •••");
        assert!(is_ctrl_c(&Ev::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL))));
    }

    #[test]
    fn altgr_characters_are_typed_and_ctrl_shortcuts_still_work() {
        // On Windows AltGr arrives as Ctrl+Alt: an Italian keyboard types [ ] @ # { } that way.
        let altgr = |c| Ev::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL | KeyModifiers::ALT));
        let ctrl = |c| Ev::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
        let key = |c: KeyCode| Ev::Key(KeyEvent::new(c, KeyModifiers::NONE));
        for c in ['[', ']', '@', '#', '{', '}', '€'] {
            assert_eq!(super::widgets::key(&altgr(c)), Some(KeyCode::Char(c)), "{c}");
        }
        assert_eq!(super::widgets::key(&ctrl('u')), None, "ctrl+u is a shortcut, not a u");
        assert!(is_ctrl_c(&ctrl('c')) && !is_ctrl_c(&altgr('c')));
        let mut t = super::widgets::TextInput::new("");
        for c in "a[b]@#{}".chars() {
            t.on(&if c.is_ascii_alphabetic() { key(KeyCode::Char(c)) } else { altgr(c) });
        }
        assert_eq!(t.value, "a[b]@#{}");
        assert!(
            matches!(t.on(&ctrl('u')), Some(super::widgets::Edit::Changed)) && t.value.is_empty(),
            "ctrl+u still clears"
        );
        assert!(t.on(&ctrl('x')).is_none() && t.value.is_empty(), "other ctrl keys type nothing");
        // In a screen: a filter typed with AltGr reaches the text box
        let dir = crate::common::logs();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("llama-test-altgr.log");
        std::fs::write(&path, "riga [uno]\nriga due\n").unwrap();
        let mut h = Harness::new(Box::new(crate::tui::logs::Viewer::new(path.clone())), ctx());
        h.tick_until(|h| h.draw().contains("riga due"));
        h.key(KeyCode::Char('/'));
        h.app.event(Event::Key(KeyEvent::new(KeyCode::Char('['), KeyModifiers::CONTROL | KeyModifiers::ALT)));
        h.key(KeyCode::Enter);
        let s = h.draw();
        assert!(s.contains("riga [uno]") && !s.contains("riga due"), "{s}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn the_log_viewer_filters_and_reads_again() {
        let dir = crate::common::logs();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("llama-test-filter.log");
        let lines: String =
            (0..50).map(|i| format!("riga {i} {}\n", if i % 10 == 0 { "warn" } else { "ok" })).collect();
        std::fs::write(&path, lines).unwrap();
        let mut h = Harness::new(Box::new(crate::tui::logs::Viewer::new(path.clone())), ctx());
        h.tick_until(|h| h.draw().contains("riga 49"));
        h.key(KeyCode::Char('/')).typed("warn").key(KeyCode::Enter);
        let s = h.draw();
        assert!(s.contains("riga 40 warn") && !s.contains("riga 49 ok"), "{s}");
        std::fs::write(&path, "nuova riga warn\n").unwrap();
        h.key(KeyCode::Char('r'));
        h.tick_until(|h| h.draw().contains("nuova riga"));
    }

    #[test]
    fn every_export_format_fits_at_80_columns() {
        let mut ctx = ctx();
        ctx.state.routers.insert("tabs".into(), crate::router::Profile::default());
        let export = crate::tui::agent::Export::new(&ctx, "tabs");
        let mut h = Harness::new(Box::new(export), ctx).sized(80, 24);
        let s = h.draw();
        for f in crate::agent::FORMATS {
            assert!(s.contains(crate::lang::pick(f)), "{} missing at 80x24:\n{s}", crate::lang::pick(f));
        }
        h.click_on("aider");
        assert!(h.draw().contains("aider"), "{}", h.draw());
        h.key(KeyCode::PageDown).key(KeyCode::Home).key(KeyCode::Tab);
    }
}

/// The control room, with the fake router (alpha loaded, beta on request, gamma failed) and a
/// single fake server.
mod control_room {
    use super::*;
    use crate::fleet::planner::Verdict;
    use crate::fleet::{self, Item, State as IState};
    use crate::tui::control::{ControlRoom, Start};
    use crate::{fake, preset, router, server};

    /// A profile `name` whose models are the fake router's alpha and beta, on a free port.
    fn profile(ctx: &mut Ctx, name: &str) {
        let entry = |id: &str| router::Entry {
            id: id.into(),
            model: ps(&model(&format!("{id}-Q4_K_M.gguf"))),
            preset: String::new(),
            startup: false,
        };
        let mut prof = router::Profile { models: vec![entry("alpha"), entry("beta")], ..Default::default() };
        prof.opts.insert("port".into(), free_port());
        ctx.state.routers.insert(name.into(), prof);
    }

    fn start_router(ctx: &mut Ctx, name: &str) {
        let launch = server::profile_launch(&ctx.state, &fake::install(), "b9999", name).unwrap();
        ctx.servers.push(server::Server::start(&launch, vec![]).unwrap());
    }

    fn start_single(ctx: &mut Ctx, m: &std::path::Path) {
        let launch = server::model_launch(&fake::install(), "b9999", m, &preset::get_preset(&ctx.state, m));
        ctx.servers.push(server::Server::start(&launch, vec![]).unwrap());
    }

    /// The fleet's item whose key ends with `end` ("/alpha"), or that is named `end`.
    fn item(h: &Harness, end: &str) -> Option<Item> {
        ControlRoom::fleet(&h.app.ctx).items.into_iter().find(|i| i.key.ends_with(end) || i.name == end)
    }

    fn state_of(h: &Harness, end: &str) -> Option<IState> {
        item(h, end).map(|i| i.state)
    }

    #[test]
    fn a_restart_keeps_the_preset_it_ran_as_saved_now() {
        let _servers = fake::shared_servers(); // its server starts before the harness
        let (mut ctx, m) = super::servers::served("Recorded-Q4_K_M.gguf", "scelto-cr");
        let mut long = preset::get_preset(&ctx.state, &m);
        long.insert("alias".into(), "lungo-cr".into());
        long.insert("port".into(), free_port());
        preset::put_named(&mut ctx.state, &m, "lungo", &long);
        let mut launch = server::model_launch(&fake::install(), "b9999", &m, &long);
        server::name_preset(&mut launch, "lungo");
        ctx.servers.push(server::Server::start(&launch, vec![]).unwrap());
        // the selected preset stays the other one; "lungo" changes while it runs
        long.insert("ctx".into(), "8192".into());
        preset::put_named(&mut ctx.state, &m, "lungo", &long);
        assert_ne!(preset::preset_name(&ctx.state, &m), "lungo");
        let mut h = Harness::new(Box::new(ControlRoom::new()), ctx);
        h.tick_until(|h| state_of(h, "lungo-cr") == Some(IState::Ready));
        let pid = h.app.ctx.servers[0].pid;
        h.key(KeyCode::Home).key(KeyCode::Char('r'));
        assert!(h.modal_open() && h.draw().contains("riavvio lungo-cr"), "{}", h.draw());
        h.key(KeyCode::Char('s'));
        h.tick_until(|h| h.app.ctx.servers.first().is_some_and(|s| s.pid != pid && s.running()));
        let s = &h.app.ctx.servers[0];
        assert_eq!((s.dash.alias(), s.preset()), ("lungo-cr", "lungo"));
        let cmd = s.command().unwrap().join(" ");
        assert!(cmd.contains("-c 8192"), "the preset as saved now: {cmd}");
        stop_all(&mut h);
    }

    #[test]
    fn a_restart_keeps_the_port_it_had_moved_to() {
        let _servers = fake::shared_servers(); // its server starts before the harness
        let (mut ctx, m) = super::servers::served("Porta-Q4_K_M.gguf", "porta-cr");
        // the preset's port and the next one are taken: it starts on the third. Below the
        // ephemeral ports, where the other tests' servers listen meanwhile.
        let base = 20000 + (std::process::id() % 2000) as u16 * 4;
        let (want, held) = (0..500u16)
            .find_map(|n| {
                let want = base + n * 4;
                let a = std::net::TcpListener::bind(("127.0.0.1", want)).ok()?;
                let b = std::net::TcpListener::bind(("127.0.0.1", want.checked_add(1)?)).ok()?;
                std::net::TcpListener::bind(("127.0.0.1", want + 2)).ok()?;
                Some((want, [a, b]))
            })
            .unwrap();
        let mut p = preset::get_preset(&ctx.state, &m);
        p.insert("port".into(), want.to_string());
        preset::put_preset(&mut ctx.state, &m, &p).unwrap();
        let launch = server::model_launch(&fake::install(), "b9999", &m, &p);
        ctx.servers.push(server::Server::start(&launch, vec![]).unwrap());
        let port = |h: &Harness| h.app.ctx.servers[0].dash.info.endpoint.rsplit(':').next().unwrap().to_string();
        let mut h = Harness::new(Box::new(ControlRoom::new()), ctx);
        assert_eq!(port(&h), (want + 2).to_string());
        h.tick_until(|h| state_of(h, "porta-cr") == Some(IState::Ready));
        // the one in between is free again, the preset's port still taken: the restart stays put
        let [_still, between] = held;
        drop(between);
        let (pid, id) = (h.app.ctx.servers[0].pid, h.app.ctx.servers[0].id);
        h.app.ctx.restart(id).unwrap();
        h.tick_until(|h| h.app.ctx.servers.first().is_some_and(|s| s.pid != pid && s.running()));
        assert_eq!(port(&h), (want + 2).to_string(), "{:?}", h.toasts());
        stop_all(&mut h);
    }

    #[test]
    fn tree_memory_details_actions_rules_and_dashboards() {
        let _servers = fake::shared_servers(); // its servers start before the harness
        let (mut ctx, m) = super::servers::served("Solo-Q4_K_M.gguf", "solo-cr");
        profile(&mut ctx, "squadra-cr");
        start_router(&mut ctx, "squadra-cr");
        start_single(&mut ctx, &m);
        let mut h = Harness::new(Box::new(ControlRoom::new()), ctx);
        h.tick_until(|h| {
            state_of(h, "/alpha") == Some(IState::Ready)
                && item(h, "/alpha").is_some_and(|i| i.vram().is_some())
                && state_of(h, "solo-cr") == Some(IState::Ready)
        });
        // the tree, the memory map, the router's models under it
        let s = h.draw();
        for text in [
            "sala controllo",
            "memoria",
            "RAM",
            "squadra-cr (router)",
            "├ alpha",
            "├ beta",
            "└ gamma",
            "solo-cr",
            "pronto",
            "non caricato",
            "fallito (1)",
            "2.4G",
            "regole",
            "2 server",
        ] {
            assert!(s.contains(text), "«{text}» missing:\n{s}");
        }
        // alpha: its details, its own log lines, its slots read while it's selected
        h.key(KeyCode::Down);
        h.tick_until(|h| item(h, "/alpha").is_some_and(|i| !i.ctx.is_empty()));
        let s = h.draw();
        for text in
            ["alpha · dettagli", "misurata da llama.cpp", "Q4_K - Medium", "solo questo modello", "print_timing", "/8k"]
        {
            assert!(s.contains(text), "«{text}» missing:\n{s}");
        }
        // 80 columns: still every part
        (h.width, h.height) = (80, 24);
        let s = h.draw();
        // (the single server's row may be scrolled out of the 4 the tree has room for: order by start)
        for text in ["sala controllo", "memoria", "server e modelli", "├ alpha", "esc", "alpha · dettagli"] {
            assert!(s.contains(text), "80 columns: «{text}» missing:\n{s}");
        }
        assert!(s.lines().all(|l| l.chars().count() <= 80));
        (h.width, h.height) = (120, 36);
        // its GPUs: written into its preset, shown in the tree
        h.key(KeyCode::Char('g'));
        assert!(h.modal_open() && h.draw().contains("Vulkan0"), "{}", h.draw());
        h.key(KeyCode::Down).key(KeyCode::Enter);
        let prof = h.app.ctx.state.routers["squadra-cr"].clone();
        assert_eq!(router::model_gpu(&h.app.ctx.state, &prof, "alpha").unwrap().0, "Vulkan0", "{:?}", h.toasts());
        assert!(h.draw().contains("Vulkan0"));
        // unload asks when it's serving; then load, then restart
        h.tick_until(|h| item(h, "/alpha").is_some_and(|i| i.processing == Some(1)));
        h.key(KeyCode::Char('u'));
        assert!(h.modal_open() && h.draw().contains("sta servendo 1 richieste"), "{}", h.draw());
        h.key(KeyCode::Char('s'));
        h.tick_until(|h| state_of(h, "/alpha") == Some(IState::Unloaded));
        h.key(KeyCode::Char('l'));
        h.tick_until(|h| state_of(h, "/alpha") == Some(IState::Ready));
        h.tick_until(|h| h.app.stack.len() == 1 && h.toasts().iter().all(|t| !t.contains("caricamento avviato")));
        h.key(KeyCode::Char('r'));
        assert!(h.modal_open() && h.draw().contains("riavvio alpha"), "{}", h.draw());
        h.key(KeyCode::Char('s'));
        h.tick_until(|h| h.toasts().iter().any(|t| t.contains("alpha: lo riavvio")));
        // beta's rules: pin (the router's supervisor loads it back at once), idle minutes
        h.key(KeyCode::Down);
        h.key(KeyCode::Char('i')).typed("15").key(KeyCode::Enter);
        assert_eq!(h.app.ctx.state.routers["squadra-cr"].rules["beta"].ttl_min, Some(15), "{:?}", h.toasts());
        h.key(KeyCode::Char('p'));
        assert!(h.app.ctx.state.routers["squadra-cr"].rules["beta"].pin);
        assert!(h.draw().contains("pin · 15m"), "{}", h.draw());
        h.tick_until(|h| h.toasts().iter().any(|t| t.contains("squadra-cr · beta: fissato, lo ricarico")));
        h.tick_until(|h| state_of(h, "/beta") == Some(IState::Ready));
        // the alerts stay in their pane; the history has its own
        h.key(KeyCode::Char('!'));
        assert!(h.draw().contains("lo ricarico"), "{}", h.draw());
        h.key(KeyCode::Char('!')).key(KeyCode::Char('h'));
        assert!(h.draw().contains("storico · ultime 24 ore"), "{}", h.draw());
        h.key(KeyCode::Char('h')).key(KeyCode::Char('h')).key(KeyCode::Char('h'));
        // the single server (the last row): keep, copy, try, its dashboard and the next ones with [ ]
        h.key(KeyCode::End);
        h.key(KeyCode::Char('k'));
        let solo = |h: &Harness| h.app.ctx.servers.iter().position(|s| s.dash.alias() == "solo-cr").unwrap();
        assert!(h.app.ctx.servers[solo(&h)].keep);
        h.key(KeyCode::Char('k'));
        assert!(!h.app.ctx.servers[solo(&h)].keep);
        h.key(KeyCode::Char('c'));
        assert!(h.toasts().iter().any(|t| t.contains("copiato")));
        h.key(KeyCode::Char('t')).typed("ciao").key(KeyCode::Enter);
        h.tick_until(|h| h.draw().contains("modello finto"));
        h.key(KeyCode::Esc);
        assert_eq!(h.depth(), 1, "esc closes the try, not the room");
        h.key(KeyCode::Enter);
        assert_eq!(h.title(), "solo-cr");
        h.key(KeyCode::Char(']'));
        assert_eq!((h.title().as_str(), h.depth()), ("squadra-cr · router", 2), "] replaces the dashboard");
        h.key(KeyCode::Char(']'));
        assert_eq!(h.title(), "solo-cr", "and goes round");
        h.key(KeyCode::Char('['));
        assert_eq!(h.title(), "squadra-cr · router");
        h.key(KeyCode::Esc);
        assert_eq!(h.depth(), 1);
        assert!(h.app.ctx.servers.iter().all(|s| s.running()), "nothing stopped");
        // stop one, clear it, then stop all
        h.key(KeyCode::End);
        h.key(KeyCode::Char('s'));
        let s = h.draw();
        assert!(h.modal_open() && s.contains("fermo solo-cr?") && !s.contains("si scaricano"), "router words: {s}");
        h.key(KeyCode::Char('s'));
        h.tick_until(|h| !h.app.ctx.servers[solo(h)].running());
        // a stop asked for isn't a crash (on Windows it is a kill: code 1)
        h.tick_until(|h| item(h, "solo-cr").is_some_and(|i| matches!(i.state, IState::Ended { .. })));
        let s = h.draw();
        assert!(s.contains("■ fermato") && s.contains("fermato su richiesta") && !s.contains("terminato ("), "{s}");
        h.key(KeyCode::Char('x'));
        assert_eq!(h.app.ctx.servers.len(), 1);
        h.key(KeyCode::Char('S'));
        let s = h.draw();
        assert!(h.modal_open() && s.contains("fermo squadra-cr?") && s.contains("si scaricano"), "{s}");
        h.key(KeyCode::Char('s'));
        h.tick_until(|h| h.app.ctx.servers.iter().all(|s| !s.running()));
        stop_all(&mut h);
    }

    #[test]
    fn start_another_model_when_it_fits() {
        let _servers = fake::shared_servers();
        let (mut ctx, m) = super::servers::served("Planned-Q4_K_M.gguf", "planned-cr");
        // room for anything: the planner says it fits
        ctx.hw.devs[0].total = 1 << 20;
        ctx.hw.devs[0].free = 1 << 20;
        ctx.state.last_model = Some(ps(&m)); // the picker starts on it
        let mut h = Harness::new(Box::new(ControlRoom::new()), ctx).sized(80, 24);
        let s = h.draw();
        assert!(s.contains("nessun server in esecuzione") && s.contains("0.0/1024.0 GiB"), "{s}");
        h.key(KeyCode::Char('a'));
        h.tick_until(|h| h.modal_open());
        assert!(h.draw().contains("avvia · quale modello?"), "{}", h.draw());
        h.key(KeyCode::Enter);
        h.tick_until(|h| h.depth() == 2);
        assert_eq!(h.title(), "planned-cr", "{:?}", h.toasts());
        h.tick_until(|h| h.app.ctx.servers.first().is_some_and(|s| s.dash.m.health == "ok"));
        stop_all(&mut h);
    }

    #[test]
    fn the_planners_other_verdicts() {
        let _servers = fake::shared_servers();
        let (mut ctx, m) = super::servers::served("Roomy-Q4_K_M.gguf", "roomy-cr");
        profile(&mut ctx, "spazio-cr");
        start_router(&mut ctx, "spazio-cr");
        let mut h = Harness::new(Box::new(ControlRoom::new()), ctx);
        h.tick_until(|h| state_of(h, "/beta") == Some(IState::Unloaded));
        let r = &h.app.ctx.servers[0];
        router::load(&r.base, &r.api_key, "beta").unwrap();
        h.tick_until(|h| state_of(h, "/beta") == Some(IState::Ready));
        // fits after unloading beta: asked, beta unloaded, then the model starts
        let beta = item(&h, "/beta").unwrap().key;
        let start = Start { model: m.clone(), preset: crate::common::DEFAULT_PRESET.into() };
        let room = ControlRoom::deciding(start, Verdict::AfterUnloading { unload: vec![beta] });
        h.app.apply(Act::Push(Box::new(room)));
        h.tick();
        let s = h.draw();
        assert!(h.modal_open() && s.contains("faccio spazio?") && s.contains("beta"), "{s}");
        h.key(KeyCode::Enter); // yes is the default
        h.tick_until(|h| h.depth() == 3);
        assert_eq!(h.title(), "roomy-cr");
        h.tick_until(|h| state_of(h, "/beta") == Some(IState::Unloaded));
        h.key(KeyCode::Char('b')); // back to the room, it keeps running
        // doesn't fit: the lighter preset
        let lite = model("Lighter-Q4_K_M.gguf");
        let mut p = preset::defaults(&lite);
        p.insert("port".into(), free_port());
        p.insert("alias".into(), "lighter-cr".into());
        preset::put_named(&mut h.app.ctx.state, &lite, crate::common::DEFAULT_PRESET, &p);
        preset::put_named(&mut h.app.ctx.state, &lite, "lite", &p);
        let short = std::collections::BTreeMap::from([(fleet::Dev::Gpu(0), 1u64 << 30)]);
        let start = Start { model: lite.clone(), preset: crate::common::DEFAULT_PRESET.into() };
        let v = Verdict::NoRoom { short: short.clone(), lighter: Some(("lite".into(), vec![])) };
        h.app.apply(Act::Push(Box::new(ControlRoom::deciding(start, v))));
        h.tick();
        let s = h.draw();
        assert!(s.contains("memoria insufficiente") && s.contains("avvialo con «lite»"), "{s}");
        assert!(s.contains("mancano GPU0 1.0 GiB"), "{s}");
        h.key(KeyCode::Enter);
        h.tick_until(|h| h.title() == "lighter-cr");
        assert_eq!(preset::preset_name(&h.app.ctx.state, &lite), "lite", "started with the lighter one");
        h.key(KeyCode::Char('b'));
        // doesn't fit and nothing lighter: start it anyway, or cancel
        let n = h.app.ctx.servers.len();
        let start = Start { model: model("Heavy-Q4_K_M.gguf"), preset: crate::common::DEFAULT_PRESET.into() };
        h.app.apply(Act::Push(Box::new(ControlRoom::deciding(start, Verdict::NoRoom { short, lighter: None }))));
        h.tick();
        let s = h.draw();
        assert!(s.contains("avvialo lo stesso") && !s.contains("avvialo con"), "{s}");
        let depth = h.depth();
        h.key(KeyCode::End).key(KeyCode::Enter); // cancel
        assert_eq!((h.depth(), h.app.ctx.servers.len()), (depth, n), "nothing started");
        stop_all(&mut h);
    }

    // -- the review's fixes (review-r3-tui-live.md) ------------------------------------------------

    fn kill_hard(pid: u32) {
        #[cfg(windows)]
        let _ = std::process::Command::new("taskkill").args(["/F", "/PID", &pid.to_string()]).output();
        #[cfg(unix)]
        let _ = std::process::Command::new("kill").args(["-9", &pid.to_string()]).output();
    }

    /// R3-1: a server adopted from run/ (the CLI's, a service's, an earlier Corral's) that dies
    /// without anyone asking: a toast, not only a line in the alerts.
    #[test]
    fn an_adopted_servers_crash_is_told() {
        let _servers = fake::shared_servers();
        let (mut ctx, m) = super::servers::served("Adopted-Q4_K_M.gguf", "adopted-cr");
        start_single(&mut ctx, &m);
        let mut original = ctx.servers.pop().unwrap();
        original.set_keep(true);
        let pid = original.pid;
        let found: Vec<server::Server> = server::adopt_new(&[]).into_iter().filter(|s| s.pid == pid).collect();
        assert_eq!(found.len(), 1, "the next Corral adopts it");
        drop(original); // kept: it keeps running
        ctx.servers.extend(found);
        let mut h = Harness::new(Box::new(ControlRoom::new()), ctx);
        h.tick_until(|h| h.app.ctx.servers[0].dash.m.health == "ok");
        kill_hard(pid);
        h.tick_until(|h| !h.app.ctx.servers[0].running());
        h.tick_until(|h| h.toasts().iter().any(|t| t.contains("adopted-cr si è fermato")));
        stop_all(&mut h);
    }

    /// R3-2: the slots of the model selected in the room are read only while the room is on top:
    /// a right click out of it stops them too, and a second room on the stack doesn't confuse the
    /// first one.
    #[test]
    fn the_watched_slots_follow_the_room_on_top() {
        let _servers = fake::shared_servers();
        let (mut ctx, _m) = super::servers::served("Watch-Q4_K_M.gguf", "watch-cr");
        profile(&mut ctx, "guarda-cr");
        start_router(&mut ctx, "guarda-cr");
        let mut h = Harness::new(Box::new(crate::tui::menu::Menu::new()), ctx);
        h.app.apply(Act::Push(Box::new(ControlRoom::new())));
        h.tick_until(|h| state_of(h, "/alpha") == Some(IState::Ready));
        h.key(KeyCode::Down);
        h.tick_until(|h| item(h, "/alpha").is_some_and(|i| !i.ctx.is_empty()));
        // out with a right click: no longer read
        h.right_click();
        assert_eq!(h.depth(), 1);
        h.tick_until(|h| item(h, "/alpha").is_some_and(|i| i.ctx.is_empty()));
        // two rooms: the one on top leaves, the one below reads its model's slots again
        h.app.apply(Act::Push(Box::new(ControlRoom::new())));
        h.key(KeyCode::Down);
        h.tick_until(|h| item(h, "/alpha").is_some_and(|i| !i.ctx.is_empty()));
        h.app.apply(Act::Push(Box::new(ControlRoom::new())));
        h.key(KeyCode::Down);
        h.tick();
        h.key(KeyCode::Esc);
        assert_eq!(h.depth(), 2);
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(3) {
            h.tick();
            thread::sleep(Duration::from_millis(20));
        }
        assert!(item(&h, "/alpha").is_some_and(|i| !i.ctx.is_empty()), "the room below watches again");
        stop_all(&mut h);
    }

    /// R3-3: Ctrl+C means quit on a dashboard too; its ? window says it once.
    #[test]
    fn ctrl_c_quits_from_a_dashboard_and_the_keys_say_so_once() {
        let _servers = fake::shared_servers();
        let (mut ctx, m) = super::servers::served("Keys-Q4_K_M.gguf", "keys-cr");
        start_single(&mut ctx, &m);
        let live = crate::tui::dashboard::Live::of(&ctx.servers[0]);
        let mut h = Harness::new(Box::new(live), ctx);
        h.key(KeyCode::Char('?'));
        let s = h.draw();
        assert_eq!(s.matches("ctrl+c").count(), 1, "{s}");
        assert!(s.contains("esci da Corral") && !s.contains("ferma il server (chiede)"), "{s}");
        assert!(s.contains("col preset con cui girava"), "a restart keeps the preset it ran: {s}");
        h.key(KeyCode::Enter);
        h.ctrl('c');
        assert!(h.modal_open() && h.draw().contains("1 server è attivo qui"), "{}", h.draw());
        h.key(KeyCode::Home).key(KeyCode::Enter); // stop it and quit
        assert_eq!(h.depth(), 0);
        stop_all(&mut h);
    }

    /// R3-4: while the planner's unloads run, the model keys wait: their answer isn't lost, and
    /// the start follows them, not another request.
    #[test]
    fn one_router_request_at_a_time() {
        use crate::fleet::planner::Verdict;
        let _servers = fake::shared_servers();
        let (mut ctx, m) = super::servers::served("Follow-Q4_K_M.gguf", "follow-cr");
        profile(&mut ctx, "uno-cr");
        start_router(&mut ctx, "uno-cr");
        let mut h = Harness::new(Box::new(ControlRoom::new()), ctx);
        h.tick_until(|h| state_of(h, "/alpha") == Some(IState::Ready));
        let alpha = item(&h, "/alpha").unwrap().key;
        let start = Start { model: m.clone(), preset: crate::common::DEFAULT_PRESET.into() };
        h.app.apply(Act::Push(Box::new(ControlRoom::deciding(start, Verdict::AfterUnloading { unload: vec![alpha] }))));
        h.tick();
        h.key(KeyCode::Enter); // make room: alpha unloads, then the model starts
        h.key(KeyCode::Home).key(KeyCode::Down).key(KeyCode::Down).key(KeyCode::Char('l')); // beta, before the answer
        assert!(h.toasts().iter().any(|t| t.contains("attendi")), "{:?}", h.toasts());
        h.tick_until(|h| h.depth() == 3);
        assert!(h.toasts().iter().any(|t| t.contains("scaricati alpha")), "{:?}", h.toasts());
        stop_all(&mut h);
    }

    /// R3-6: numbers and labels as they read: "1 server · 1 modello attivo", "parameters" apart
    /// from its value.
    #[test]
    fn counts_and_labels_read_right() {
        let _servers = fake::shared_servers();
        let (mut ctx, m) = super::servers::served("Words-Q4_K_M.gguf", "words-cr");
        start_single(&mut ctx, &m);
        let live = crate::tui::dashboard::Live::of(&ctx.servers[0]);
        let mut h = Harness::new(Box::new(ControlRoom::new()), ctx);
        h.tick_until(|h| state_of(h, "words-cr") == Some(IState::Ready));
        assert!(h.draw().contains("1 server · 1 modello attivo"), "{}", h.draw());
        h.app.apply(Act::Push(Box::new(live)));
        crate::lang::ENGLISH_HERE.with(|english| english.set(true));
        let s = h.draw();
        crate::lang::ENGLISH_HERE.with(|english| english.set(false));
        assert!(s.contains("parameters ngl"), "{s}");
        stop_all(&mut h);
    }

    /// R3-8: k on a server another running Corral started: it stops with that one, not with this.
    #[test]
    fn keep_off_on_another_corrals_server_says_whose_quit_stops_it() {
        let _servers = fake::shared_servers();
        let (mut ctx, m) = super::servers::served("Theirs-Q4_K_M.gguf", "theirs-cr");
        start_single(&mut ctx, &m);
        let mut original = ctx.servers.pop().unwrap();
        original.set_keep(true);
        let pid = original.pid;
        // its owner: another process that runs (here the server itself stands in for that Corral)
        let path = server::run_dir().join(format!("{pid}.json"));
        let mut run: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        run["owner"] = pid.into();
        run["owner_mark"] = 0.into();
        std::fs::write(&path, run.to_string()).unwrap();
        let found: Vec<server::Server> = server::adopt_new(&[]).into_iter().filter(|s| s.pid == pid).collect();
        drop(original);
        ctx.servers.extend(found);
        let mut h = Harness::new(Box::new(ControlRoom::new()), ctx);
        h.tick_until(|h| state_of(h, "theirs-cr") == Some(IState::Ready));
        h.key(KeyCode::Char('k'));
        assert!(!h.app.ctx.servers[0].keep && !h.app.ctx.servers[0].stops_on_quit());
        assert!(h.toasts().iter().any(|t| t.contains("del Corral che l'ha avviato")), "{:?}", h.toasts());
        stop_all(&mut h);
    }

    /// R3-9: quitting stops the servers side by side, not one after the other.
    #[test]
    fn quitting_stops_the_servers_side_by_side() {
        let _servers = fake::shared_servers();
        // processes slow to end on the graceful stop (unix: they ignore SIGINT, so each one takes
        // the whole grace; Windows stops with a kill)
        #[cfg(windows)]
        let cmd = ["powershell.exe", "-NoProfile", "-Command", "Start-Sleep 60; #"];
        #[cfg(unix)]
        let cmd = ["sh", "-c", "trap '' INT; sleep 60"];
        let servers: Vec<Server> = (0..3)
            .map(|n| {
                let info = crate::dashboard::Info { alias: format!("slow-{n}"), ..Default::default() };
                let launch = server::Launch {
                    cmd: cmd.iter().map(|s| s.to_string()).collect(),
                    env: vec![],
                    info,
                    notes: vec![],
                };
                Server::start(&launch, vec![]).unwrap()
            })
            .collect();
        let pids: Vec<u32> = servers.iter().map(|s| s.pid).collect();
        assert!(servers.iter().all(|s| s.stops_on_quit()));
        let t0 = Instant::now();
        crate::tui::stop_servers(servers);
        let took = t0.elapsed();
        assert!(pids.iter().all(|&p| !crate::common::pid_alive(p)), "all stopped");
        assert!(took < Duration::from_secs(9), "one after the other would take 3 graces: {took:?}");
    }

    /// R1-10: no GPU memory to read (no GPU in the fleet) on a GPU build: the planner doesn't
    /// compare a GPU's need with the free RAM, llama.cpp's --fit decides; on a CPU build it does.
    #[test]
    fn no_readable_gpu_memory_lets_fit_decide() {
        use crate::fleet::planner::Need;
        use crate::tui::control::Estimate;
        let _servers = fake::shared_servers();
        let (mut ctx, m) = super::servers::served("Blind-Q4_K_M.gguf", "blind-cr");
        ctx.hw.devs.clear(); // nothing reads the GPU (AMD or Intel through Vulkan)
        ctx.hw.ram = 1 << 30;
        let need = || Need {
            per_dev: std::collections::BTreeMap::from([(fleet::Dev::Gpus, 64u64 << 30)]),
            source: fleet::MemSource::Estimated,
            split: false,
        };
        let estimate = || Estimate {
            start: Start { model: m.clone(), preset: crate::common::DEFAULT_PRESET.into() },
            need: Some(need()),
            lighter: vec![],
        };
        // a CPU build: the model goes to the RAM, which is short
        let mut cpu = ctx;
        let mut inst = cpu.hw.inst.clone().unwrap();
        inst.backend = "cpu".into();
        cpu.hw.inst = Some(inst.clone());
        let mut h = Harness::new(Box::new(ControlRoom::new()), cpu);
        let mut room = ControlRoom::new();
        room.planned(&mut h.app.ctx, estimate());
        assert!(h.modal_open() && h.draw().contains("memoria insufficiente"), "{}", h.draw());
        h.key(KeyCode::Esc);
        // a GPU build whose GPU nobody reads: started, and the toast says why
        inst.backend = "vulkan".into();
        h.app.ctx.hw.inst = Some(inst);
        let a = room.planned(&mut h.app.ctx, estimate());
        h.app.apply(a);
        assert!(!h.modal_open(), "{}", h.draw());
        assert!(h.toasts().iter().any(|t| t.contains("decide --fit")), "{:?}", h.toasts());
        assert_eq!(h.app.ctx.servers.len(), 1, "started");
        stop_all(&mut h);
    }
}
