//! Self-checks for the parsing/decision logic: `cargo test`.

use std::path::{Path, PathBuf};

use crate::installs::{Asset, Release, recommended, release_variants};
use crate::preset::{base_alias, build_cmd, defaults, free_port, ngl_word};
use crate::{common, dashboard, hub, preset};

const GIB: u64 = 1 << 30;

#[test]
fn quant_names() {
    // unsloth UD-, mradermacher i1, split files in subfolders
    assert_eq!(hub::quant_of("Qwen2.5-VL-7B-Instruct-Q4_K_M.gguf").as_deref(), Some("Q4_K_M"));
    assert_eq!(hub::quant_of("model.i1-IQ4_XS.gguf").as_deref(), Some("IQ4_XS"));
    assert_eq!(hub::quant_of("Qwen3-30B-A3B-UD-Q4_K_XL.gguf").as_deref(), Some("UD-Q4_K_XL"));
    assert_eq!(hub::quant_of("gemma-3-12b-it-f16.gguf").as_deref(), Some("F16"));
    assert_eq!(hub::quant_of("Q8_0/big-Q8_0-00001-of-00002.gguf").as_deref(), Some("Q8_0"));
    assert_eq!(hub::quant_of("Qwen3-8B.gguf"), None);
    // ternary, FP8 and the 4-bit float formats
    assert_eq!(hub::quant_of("BitNet-b1.58-2B-TQ1_0.gguf").as_deref(), Some("TQ1_0"));
    assert_eq!(hub::quant_of("m-tq2_0-00001-of-00002.gguf").as_deref(), Some("TQ2_0"));
    assert_eq!(hub::quant_of("gpt-oss-20b-MXFP4.gguf").as_deref(), Some("MXFP4"));
    assert_eq!(hub::quant_of("Qwen3-30B-A3B-MXFP4_MOE.gguf").as_deref(), Some("MXFP4_MOE"));
    assert_eq!(hub::quant_of("Llama-4-NVFP4.gguf").as_deref(), Some("NVFP4"));
    assert_eq!(hub::quant_of("DeepSeek-V3-FP8-00001-of-00009.gguf").as_deref(), Some("FP8"));
    assert_eq!(hub::quant_of("m-UD-TQ1_0.gguf").as_deref(), Some("UD-TQ1_0"));
}

#[test]
fn unknown_quant_split_in_parts_is_one_choice() {
    // no recognisable quant in the name: the parts still make one entry, the whole model
    let files: Vec<(String, u64)> = [("odd-00001-of-00002.gguf", 3 * GIB), ("odd-00002-of-00002.gguf", 2 * GIB)]
        .map(|(f, n)| (f.to_string(), n))
        .into();
    let (quants, _) = hub::group_files(&files);
    assert_eq!(quants.len(), 1);
    assert_eq!((quants[0].quant.as_str(), quants[0].size, quants[0].files.len()), ("odd", 5 * GIB, 2));
}

#[test]
fn grouping_and_choice() {
    let files: Vec<(String, u64)> = [
        ("README.md", 1),
        ("m-Q4_K_M.gguf", 4 * GIB),
        ("m-Q8_0.gguf", 8 * GIB),
        ("m-f16.gguf", 15 * GIB),
        ("Q6_K/m-Q6_K-00001-of-00002.gguf", 3 * GIB),
        ("Q6_K/m-Q6_K-00002-of-00002.gguf", 3 * GIB),
        ("mmproj-m-f16.gguf", GIB),
        ("mmproj-m-Q8_0.gguf", GIB / 2),
    ]
    .map(|(f, n)| (f.to_string(), n))
    .into();
    let (quants, mm) = hub::group_files(&files);
    assert_eq!(quants.iter().map(|q| q.quant.as_str()).collect::<Vec<_>>(), ["Q4_K_M", "Q6_K", "Q8_0", "F16"]);
    assert!(quants[1].size == 6 * GIB && quants[1].files.len() == 2);
    assert_eq!(hub::best_mmproj(&mm.iter().map(|m| &m.0).collect::<Vec<_>>()), Some(0)); // f16 preferred
    assert_eq!(hub::recommend(&quants, 10 * GIB, 0), Some(2)); // Q8_0: 8 + 1.5 fits in 10
    assert_eq!(hub::recommend(&quants, 10 * GIB, GIB), Some(1)); // with mmproj only Q6_K fits
    assert_eq!(hub::recommend(&quants, 30 * GIB, 0), Some(2)); // never picks F16 when a quant fits
    assert_eq!(hub::recommend(&quants, 2 * GIB, 0), None);
    assert_eq!(hub::category("unsloth/Qwen2.5-VL-7B-Instruct-GGUF", None), "vision");
    assert_eq!(hub::category("bartowski/Qwen2.5-Coder-14B-GGUF", Some("text-generation")), "coding");
    assert_eq!(hub::category("unsloth/DeepSeek-R1-Distill-Qwen-7B-GGUF", None), "reasoning");
    assert_eq!(hub::category("ggml-org/gemma-3-4b-it-GGUF", None), "chat");
    assert_eq!(hub::category("city96/umt5-xxl-encoder-gguf", None), "chat"); // "encoder" is not "coder"
}

fn release(names: &[&str]) -> Release {
    let assets = names
        .iter()
        .map(|n| Asset { name: n.to_string(), size: 1, browser_download_url: String::new(), digest: None })
        .collect();
    Release { tag_name: "b1".into(), assets, ..Default::default() }
}

#[test]
fn release_choice() {
    // CUDA only if the driver supports that runtime
    let rel = release(&[
        "llama-b1-bin-ubuntu-x64.tar.gz",
        "llama-b1-bin-ubuntu-vulkan-x64.tar.gz",
        "llama-b1-bin-ubuntu-cuda-12.8-x64.tar.gz",
        "llama-b1-bin-ubuntu-cuda-13.5-x64.tar.gz",
        "cudart-llama-b1-bin-ubuntu-cuda-12.8-x64.tar.gz",
        "llama-b1-bin-ubuntu-arm64.tar.gz",
        "llama-b1-bin-win-cpu-x64.zip",
    ]);
    let v = release_variants(&rel, Some((13, 2)), "ubuntu", "x64");
    assert_eq!(v.iter().map(|x| x.variant.as_str()).collect::<Vec<_>>(), ["cpu", "vulkan", "cuda-12.8", "cuda-13.5"]);
    assert_eq!(v.iter().map(|x| x.ok).collect::<Vec<_>>(), [true, true, true, false]);
    assert_eq!(v[2].assets.len(), 2); // + cudart
    assert_eq!(v[recommended(&v)].variant, "cuda-12.8");
    let v = release_variants(&rel, None, "ubuntu", "x64");
    assert_eq!(v[recommended(&v)].variant, "vulkan");

    // Windows zips name the CPU build and ship cudart without the tag; Apple silicon = Metal
    let rel = release(&[
        "llama-b1-bin-win-cpu-x64.zip",
        "llama-b1-bin-win-cuda-12.4-x64.zip",
        "cudart-llama-bin-win-cuda-12.4-x64.zip",
        "llama-b1-bin-win-rocm-10.0-x64.zip",
        "llama-b1-bin-win-vulkan-arm64.zip",
        "llama-b1-bin-macos-arm64.tar.gz",
    ]);
    let v = release_variants(&rel, Some((12, 8)), "win", "x64");
    assert_eq!(v.iter().map(|x| x.variant.as_str()).collect::<Vec<_>>(), ["cpu", "cuda-12.4", "rocm-10.0"]);
    assert_eq!(v[1].assets.len(), 2);
    assert!(!v[2].ok); // needs the ROCm runtime
    assert_eq!(v[recommended(&v)].variant, "cuda-12.4");
    assert_eq!(release_variants(&rel, None, "macos", "arm64")[0].variant, "metal");
}

#[test]
fn command_line() {
    // server defaults are omitted, alias/host/port always passed
    let model = Path::new("/x/Qwen2.5-VL-3B-Instruct-Q4_K_M.gguf");
    let m = model.to_string_lossy().to_string();
    assert_eq!(base_alias(model), "Qwen2.5-VL-3B-Instruct");
    assert_eq!(base_alias(Path::new("/x/big-UD-Q4_K_XL-00001-of-00002.gguf")), "big");
    let mut p = defaults(model);
    let srv = PathBuf::from("srv");
    assert_eq!(
        build_cmd(&srv, model, &p, None),
        ["srv", "-m", &m, "--alias", "Qwen2.5-VL-3B-Instruct", "--host", "127.0.0.1", "--port", "8080"]
    );
    for (k, v) in
        [("ctx", "16384"), ("ctk", "q8_0"), ("jinja", "off"), ("temp", "0.6"), ("extra", "--metrics --alias 'a b'")]
    {
        p.insert(k.into(), v.into());
    }
    let cmd = build_cmd(&srv, model, &p, None);
    assert_eq!(cmd[9..], ["-c", "16384", "-ctk", "q8_0", "--temp", "0.6", "--no-jinja", "--metrics", "--alias", "a b"]);
    assert_eq!(
        build_cmd(Path::new("fp"), model, &p, Some(&["ctx", "ctk"])),
        ["fp", "-m", &m, "-c", "16384", "-ctk", "q8_0"]
    );
    assert_eq!(common::shell_split(r#"-a "x y" 'it''s' "q\"z""#), ["-a", "x y", "its", "q\"z"]);
    // a quoted UNC path keeps its double backslash on Windows; elsewhere \\ is an escaped backslash
    assert_eq!(
        common::shell_split(r#""\\nas\t.jinja""#),
        [if cfg!(windows) { r"\\nas\t.jinja" } else { r"\nas\t.jinja" }]
    );
    assert_eq!(common::shell_join(&["a".into(), "b c".into(), "it's".into()]), r#"a 'b c' 'it'"'"'s'"#);
}

#[test]
fn build_compat() {
    // real --help lines: aliases on one line, description on the next, removed flags
    let help = "-cmoe, --cpu-moe                        keep all MoE weights in the CPU\n\
        -ot,   --override-tensor <tensor name pattern>=<buffer type>,...\n\
        \x20                                       override tensor buffer type\n\
        --spec-draft-n-max N                    number of tokens to draft (default: 3)\n\
        --spec-draft-model, -md, --model-draft FNAME\n\
        --spec-type none,draft-simple,ngram-mod\n\
        --draft, --draft-n, --draft-max N       the argument has been removed. use --spec-draft-n-max or\n\
        \x20                                       --spec-ngram-mod-n-max\n\
        -lm,   --load-mode MODE                 model loading mode (default: auto)\n\
        --jinja, --no-jinja                     whether to use jinja (default: enabled)\n\
        --lora-scaled FNAME:SCALE,...           path to LoRA adapter with user defined scaling\n\
        ----- server -----\n\
        -b,    --batch-size N                   logical maximum batch size (default: 2048)";
    let new = preset::help_flags(help);
    for f in ["--cpu-moe", "-cmoe", "-ot", "--override-tensor", "-md", "--spec-draft-n-max", "-lm", "--no-jinja", "-b"]
    {
        assert!(new.contains(f), "{f}");
    }
    assert!(!new.contains("--draft-max") && !new.contains("--draft") && !new.contains("-----"));
    let old: preset::Flags = ["-md", "--draft-max", "--no-mmap", "--mlock", "-b"].map(String::from).into();

    let mut p = defaults(Path::new("/x/m.gguf"));
    for (k, v) in [
        ("cpu_moe", "on"),
        ("draft", "/x/d.gguf"),
        ("draft_max", "8"),
        ("load_mode", "mlock"),
        ("batch", "1024"),
        ("lora", "/x/l.gguf"),
        ("lora_scale", "0.5"),
        ("metrics", "off"),
    ] {
        p.insert(k.into(), v.into());
    }
    let only = Some(&["cpu_moe", "draft", "draft_max", "load_mode", "batch", "lora", "metrics"][..]);
    // unknown build: everything passes, no implied --spec-type
    assert_eq!(
        preset::args(&p, only, None),
        [
            "--cpu-moe",
            "-md",
            "/x/d.gguf",
            "--spec-draft-n-max",
            "8",
            "--lora-scaled",
            "/x/l.gguf:0.5",
            "-b",
            "1024",
            "-lm",
            "mlock"
        ]
    );
    // new build: draft-simple is requested explicitly
    assert_eq!(
        preset::args(&p, only, Some(&new)),
        [
            "--cpu-moe",
            "-md",
            "/x/d.gguf",
            "--spec-draft-n-max",
            "8",
            "--lora-scaled",
            "/x/l.gguf:0.5",
            "-b",
            "1024",
            "-lm",
            "mlock",
            "--spec-type",
            "draft-simple"
        ]
    );
    // old build: no --cpu-moe/--lora-scaled, renamed --draft-max, load mode as --no-mmap --mlock
    assert_eq!(
        preset::args(&p, only, Some(&old)),
        ["-md", "/x/d.gguf", "--draft-max", "8", "-b", "1024", "--no-mmap", "--mlock"]
    );
    let f = |k: &str| preset::FIELDS.iter().find(|f| f.key == k).unwrap();
    assert!(preset::supported(f("load_mode"), Some(&old)) && !preset::supported(f("cpu_moe"), Some(&old)));
    assert!(preset::supported(f("jinja"), Some(&new)) && !preset::supported(f("jinja"), Some(&old)));

    // llama-fit-params output for a MoE model: experts of some layers kept in RAM
    let fitted = r#"-c 32768 -ngl -2 -ts 9,1 -ot "blk\.30\.ffn_(up|down|gate_up|gate)_(ch|)exps=CPU,blk\.31\.ffn_(up|down|gate_up|gate)_(ch|)exps=CPU""#;
    assert!(preset::apply_fit(&mut p, fitted));
    assert_eq!((p["ctx"].as_str(), p["ngl"].as_str(), p["ts"].as_str()), ("32768", "all", "9,1"));
    assert_eq!(
        p["ot"],
        r"blk\.30\.ffn_(up|down|gate_up|gate)_(ch|)exps=CPU,blk\.31\.ffn_(up|down|gate_up|gate)_(ch|)exps=CPU"
    );
    assert!(preset::check("ot", &p["ot"]).is_ok() && preset::check("ot", "blk").is_err());
    assert!(preset::check("ts", "3,1").is_ok() && preset::check("ts", "3;1").is_err());
    assert!(preset::check("ngld", "all").is_ok() && preset::check("n_cpu_moe", "x").is_err());
}

#[test]
fn gguf_header() {
    let s = |b: &mut Vec<u8>, x: &str| {
        b.extend((x.len() as u64).to_le_bytes());
        b.extend(x.as_bytes());
    };
    let mut b = b"GGUF".to_vec();
    b.extend(3u32.to_le_bytes());
    b.extend(0u64.to_le_bytes()); // tensors
    b.extend(6u64.to_le_bytes()); // key/values
    s(&mut b, "general.architecture");
    b.extend(8u32.to_le_bytes());
    s(&mut b, "qwen3moe");
    s(&mut b, "general.tags"); // array of strings
    b.extend(9u32.to_le_bytes());
    b.extend(8u32.to_le_bytes());
    b.extend(2u64.to_le_bytes());
    s(&mut b, "a");
    s(&mut b, "bc");
    s(&mut b, "qwen3moe.rope.freq_base"); // f32
    b.extend(6u32.to_le_bytes());
    b.extend(1e6f32.to_le_bytes());
    s(&mut b, "qwen3moe.block_count");
    b.extend(4u32.to_le_bytes());
    b.extend(48u32.to_le_bytes());
    s(&mut b, "qwen3moe.expert_count");
    b.extend(4u32.to_le_bytes());
    b.extend(128u32.to_le_bytes());
    s(&mut b, "qwen3moe.context_length");
    b.extend(4u32.to_le_bytes());
    b.extend(40960u32.to_le_bytes());
    let g = preset::gguf_read(&mut &b[..]).unwrap();
    assert_eq!(g, preset::Gguf { arch: "qwen3moe".into(), layers: 48, experts: 128, ctx: 40960 });
    assert_eq!(preset::gguf_read(&mut &b[..20]).map(|g| g.experts), None); // truncated header
    assert!(preset::gguf_read(&mut &b"GGUX"[..]).is_none());
}

#[test]
fn dashboard_parsing() {
    // real llama-server lines
    let info = dashboard::Info {
        alias: "a".into(),
        model: "m.gguf".into(),
        mmproj: "x".into(),
        endpoint: "h:1".into(),
        install: "i".into(),
        backend: "vulkan".into(),
        version: "b1 · abc".into(),
        settings: vec![("ngl".into(), "auto".into())],
        router: false,
        host: String::new(),
    };
    let mut d = dashboard::Dashboard::new(info, PathBuf::from("x.log"));
    for line in [
        "0.00.105.703 I srv    load_model: loading model 'm.gguf'",
        "0.04.314.735 I srv    load_model: loaded multimodal model, 'mm.gguf'",
        "0.04.482.821 I srv    load_model: initializing, n_slots = 4, n_ctx_slot = 128000, kv_unified = 'true'",
        "0.04.486.940 I srv  llama_server: listening on http://127.0.0.1:18080",
        "0.05.074.646 I slot launch_slot_: id  3 | task 0 | processing task, is_child = 0",
        "0.05.118.983 I slot print_timing: id  3 | task 0 | prompt eval time =      21.22 ms /    25 tokens \
         (    0.85 ms per token,  1178.02 tokens per second)",
        "0.05.118.986 I slot print_timing: id  3 | task 0 |        eval time =      22.86 ms /     4 tokens \
         (    7.62 ms per token,   131.22 tokens per second)",
        "0.05.119.017 I slot      release: id  3 | task 0 | stop processing: n_tokens = 28, truncated = 0",
        "0.05.200.000 W srv  llama_server: something",
    ] {
        d.feed(line);
    }
    assert!(d.done == 5 && d.url.as_deref() == Some("http://127.0.0.1:18080") && (d.n_slots, d.n_ctx) == (4, 128000));
    assert!(
        d.requests == 1 && (d.tok_prompt, d.tok_gen, d.last_tg) == (25, 4, 131.22) && d.busy.is_empty() && d.warns == 1
    );
    assert_eq!(d.lines.len(), 9);
}

#[test]
fn data_dir_fallback() {
    let home = std::env::temp_dir().join(format!("corral-home-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join(".llama-manager")).unwrap();
    assert_eq!(common::data_dir(&home), home.join(".llama-manager")); // only the old dir: keep using it
    std::fs::create_dir_all(home.join(".corral")).unwrap();
    assert_eq!(common::data_dir(&home), home.join(".corral"));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn port_in_use() {
    let busy = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = busy.local_addr().unwrap().port();
    assert!(free_port("127.0.0.1", port).is_some_and(|p| p > port));
    assert_eq!(free_port("not a host", 8080), None);
}

/// Windows answers "access denied" for a port a system service holds for itself (its RPC ports,
/// among the ephemeral ones): that port is taken, not a reason to give up.
#[test]
fn ports_held_exclusively_are_taken() {
    use std::io::{Error, ErrorKind};
    let bind = |p: u16| match p {
        9000 => Err(Error::from(ErrorKind::AddrInUse)),
        9001 => Err(Error::from(ErrorKind::PermissionDenied)),
        _ => Ok(()),
    };
    assert_eq!(crate::preset::first_bindable(9000, bind), Some(9002));
    let bad_host = |_| Err(Error::from(ErrorKind::AddrNotAvailable));
    assert_eq!(crate::preset::first_bindable(9000, bad_host), None);
    let all_taken = |_| Err(Error::from(ErrorKind::PermissionDenied));
    assert_eq!(crate::preset::first_bindable(65500, all_taken), None, "stops at the end of the range");
}

#[test]
fn fit_ngl_values() {
    // llama-fit-params output: -1 = left at auto, -2 = all layers
    assert_eq!(ngl_word("-1"), "auto");
    assert_eq!(ngl_word("-2"), "all");
    assert_eq!(ngl_word("17"), "17");
}

#[test]
fn download_resume_and_hash() {
    use std::io::{Read, Write};
    // Serves "hello world" (ETag "v1"); honours Range only when If-Range matches.
    let srv = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!("http://{}/f", srv.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut c in srv.incoming().flatten() {
            let (mut req, mut b) = (Vec::new(), [0; 1]);
            while !req.ends_with(b"\r\n\r\n") && c.read(&mut b).unwrap() == 1 {
                req.push(b[0]);
            }
            let req = String::from_utf8_lossy(&req).to_lowercase();
            let (code, body) =
                if req.contains("if-range: \"v1\"") { ("206 Partial", "world") } else { ("200 OK", "hello world") };
            let head = format!("HTTP/1.1 {code}\r\nETag: \"v1\"\r\nContent-Length: {}\r\n\r\n", body.len());
            let _ = c.write_all((head + body).as_bytes());
        }
    });
    let dir = std::env::temp_dir().join(format!("lm-dl-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (dest, part, etag) = (dir.join("f"), dir.join("f.part"), dir.join("f.part.etag"));
    let sha = "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9"; // sha256("hello world")
    let get = |sha| common::download(ureq::get(&url), &dest, 0, Some(sha), &mut |_| true).is_ok();
    // same ETag: resumed; stale ETag: whole file again; both end verified
    for (stale, tag) in [("hello ", "\"v1\""), ("XXXXXXXX", "\"v0\"")] {
        std::fs::write(&part, stale).unwrap();
        std::fs::write(&etag, tag).unwrap();
        assert!(get(sha));
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "hello world");
        assert!(!part.exists() && !etag.exists());
        std::fs::remove_file(&dest).unwrap();
    }
    assert!(!get(&sha.replace('b', "c")));
    assert!(!dest.exists() && !part.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

// -- TUI logic: navigation and mouse hit-testing ---------------------------------------------

mod tui_logic {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::layout::{Position, Rect};
    use ratatui::text::Span;

    use crate::common::{ERR, State, cell};
    use crate::tui::widgets::{Edit, Hit, List, Modal, TextInput, widths};
    use crate::tui::{Answer, Ctx, Ev, Key, draw_footer, draw_toasts, footer_rows};

    fn k(c: KeyCode) -> Ev {
        Ev::Key(KeyEvent::new(c, KeyModifiers::NONE))
    }
    fn ch(c: char) -> Ev {
        k(KeyCode::Char(c))
    }
    fn mouse(kind: MouseEventKind, x: u16, y: u16) -> Ev {
        Ev::Mouse(MouseEvent { kind, column: x, row: y, modifiers: KeyModifiers::NONE })
    }
    fn click(x: u16, y: u16) -> Ev {
        mouse(MouseEventKind::Down(MouseButton::Left), x, y)
    }
    fn rows(n: usize) -> Vec<Vec<Span<'static>>> {
        (0..n).map(|i| vec![cell(format!("row {i}"))]).collect()
    }
    /// Draw `list` with `n` rows into a 40x`h` area at the origin.
    fn draw(list: &mut List, n: usize, h: u16, ctx: &Ctx) {
        let mut t = Terminal::new(TestBackend::new(40, 20)).unwrap();
        t.draw(|f| list.draw(f, Rect::new(0, 0, 40, h), &["name"], rows(n), ctx)).unwrap();
    }
    /// Where `text` was drawn in the backend's buffer.
    fn find(t: &Terminal<TestBackend>, text: &str) -> Option<Position> {
        let b = t.backend().buffer();
        (0..b.area.height).find_map(|y| {
            let line: String = (0..b.area.width).map(|x| b[(x, y)].symbol().to_string()).collect();
            line.find(text).map(|i| Position::new(line[..i].chars().count() as u16, y))
        })
    }

    #[test]
    fn list_keys_and_digits() {
        let mut l = List::new(0);
        l.set_len(12);
        assert_eq!(l.on(&k(KeyCode::Down)), Some(Hit::Moved));
        assert_eq!(l.sel, 1);
        l.on(&k(KeyCode::End));
        assert_eq!(l.sel, 11);
        l.on(&k(KeyCode::Down)); // clamped
        assert_eq!(l.sel, 11);
        l.on(&k(KeyCode::Home));
        assert_eq!(l.on(&k(KeyCode::Enter)), Some(Hit::Open(0)));
        // 12 rows: "1" could still become 10-12, so it only selects; "12" opens
        assert_eq!(l.on(&ch('1')), Some(Hit::Moved));
        assert_eq!(l.on(&ch('2')), Some(Hit::Open(11)));
        assert_eq!(l.on(&ch('5')), Some(Hit::Open(4))); // 50 > 12: no longer number possible
        assert_eq!(l.on(&ch('0')), Some(Hit::Moved)); // 0 is no row
        assert_eq!(l.sel, 4);
        assert_eq!(l.on(&ch('x')), None); // letters are the screen's shortcuts
        let mut short = List::new(0);
        short.set_len(4);
        assert_eq!(short.on(&ch('3')), Some(Hit::Open(2))); // ≤ 9 rows: a digit opens at once
    }

    #[test]
    fn list_mouse() {
        let ctx = Ctx::bare(State::default());
        let mut l = List::new(0);
        draw(&mut l, 10, 6, &ctx); // header + rule, then rows 0..3 at y = 2..5
        assert_eq!(l.on(&click(5, 1)), None); // header
        assert_eq!(l.on(&click(5, 3)), Some(Hit::Moved)); // first click selects row 1
        assert_eq!(l.sel, 1);
        assert_eq!(l.on(&click(5, 3)), Some(Hit::Open(1))); // a click on the selected row opens it
        assert_eq!(l.on(&mouse(MouseEventKind::ScrollDown, 5, 4)), Some(Hit::Moved));
        assert_eq!(l.sel, 2);
        assert_eq!(l.on(&mouse(MouseEventKind::ScrollDown, 5, 15)), None); // wheel outside the list
        l.on(&k(KeyCode::End));
        draw(&mut l, 10, 6, &ctx); // scrolled: rows 6..9 visible
        assert_eq!(l.on(&click(5, 2)), Some(Hit::Moved));
        assert_eq!(l.sel, 6);
        assert_eq!(l.cell_rect(6, 0).map(|r| r.y), Some(2));
        assert_eq!(l.cell_rect(0, 0), None); // scrolled out
        let mut m = List::new(0);
        m.single_click = true;
        draw(&mut m, 3, 6, &ctx);
        assert_eq!(m.on(&click(5, 4)), Some(Hit::Open(2)));
        assert_eq!(m.on(&click(5, 5)), None); // below the last row
    }

    #[test]
    fn column_widths() {
        let cells = vec![vec![4, 6], vec![30, 3], vec![12, 20]];
        assert_eq!(widths(&cells, 100), [30, 20]);
        let w = widths(&cells, 34); // 30 columns of text + 2x2 gap
        assert_eq!(w.iter().sum::<usize>(), 30);
        assert_eq!(widths(&cells, 0), [8, 8]); // never below 8
    }

    #[test]
    fn text_input() {
        let mut t = TextInput::new("port");
        for c in "à1".chars() {
            t.on(&ch(c));
        }
        assert_eq!(t.value, "portà1");
        t.on(&k(KeyCode::Left));
        t.on(&k(KeyCode::Backspace));
        assert_eq!(t.value, "port1");
        t.on(&k(KeyCode::Home));
        t.on(&k(KeyCode::Delete));
        assert_eq!(t.value, "ort1");
        assert!(matches!(t.on(&k(KeyCode::Enter)), Some(Edit::Submit)));
        assert!(matches!(t.on(&k(KeyCode::Esc)), Some(Edit::Cancel)));
        t.on(&Ev::Key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL)));
        assert_eq!(t.value, "");
        let ctrl_c = Ev::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(t.on(&ctrl_c).is_none()); // left to the app (quit)
    }

    #[test]
    fn modal_answers() {
        let ctx = Ctx::bare(State::default());
        let mut m = Modal::ask("ok?", false);
        assert_eq!(m.on(&k(KeyCode::Enter)), Some(Answer::No)); // the default
        m.on(&k(KeyCode::Tab));
        assert_eq!(m.on(&k(KeyCode::Enter)), Some(Answer::Yes));
        assert_eq!(m.on(&ch('n')), Some(Answer::No));
        assert_eq!(m.on(&k(KeyCode::Esc)), Some(Answer::No));
        // the buttons are clickable once drawn
        let mut t = Terminal::new(TestBackend::new(80, 24)).unwrap();
        t.draw(|f| m.draw(f, f.area(), &ctx)).unwrap();
        let yes = find(&t, "Sì (s)").unwrap();
        let no = find(&t, "No (n)").unwrap();
        assert_eq!(m.on(&click(yes.x, yes.y)), Some(Answer::Yes));
        assert_eq!(m.on(&click(no.x + 2, no.y)), Some(Answer::No));
        assert_eq!(m.on(&click(0, 0)), None); // outside: ignored
        let mut p = Modal::prompt("nome", "", "abc");
        p.on(&ch('d'));
        assert_eq!(p.on(&k(KeyCode::Enter)), Some(Answer::Text("abcd".into())));
        let mut c = Modal::choose("x", &["v"], rows(3), 0);
        t.draw(|f| c.draw(f, f.area(), &ctx)).unwrap();
        assert_eq!(c.on(&ch('2')), Some(Answer::Pick(1)));
        let r = find(&t, "row 2").unwrap();
        assert_eq!(c.on(&click(r.x, r.y)), None); // first click selects
        assert_eq!(c.on(&click(r.x, r.y)), Some(Answer::Pick(2))); // second click on the selected row
        assert_eq!(c.on(&k(KeyCode::Esc)), Some(Answer::Cancel));
    }

    #[test]
    fn tiny_terminal() {
        // a modal and a toast on a terminal narrower than they want to be: drawn smaller, no panic
        let mut ctx = Ctx::bare(State::default());
        ctx.toast("✖ un messaggio d'errore piuttosto lungo per uno schermo così stretto", ERR);
        for (w, h) in [(39, 12), (20, 6), (3, 2)] {
            let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
            let mut m = Modal::ask("fermo il server e torno indietro?", true);
            t.draw(|f| {
                m.draw(f, f.area(), &ctx);
                draw_toasts(f, f.area(), &ctx);
            })
            .unwrap();
        }
    }

    #[test]
    fn footer_buttons() {
        let mut ctx = Ctx::bare(State::default());
        let keys = [(KeyCode::Enter, "invio", "apri"), (KeyCode::Char('q'), "q", "esci")];
        let mut t = Terminal::new(TestBackend::new(60, 1)).unwrap();
        let mut zones = None;
        t.draw(|f| zones = Some(draw_footer(f, f.area(), &keys, &ctx))).unwrap();
        let zones = zones.unwrap();
        let q = find(&t, " q ").unwrap();
        // badge and description are both clickable and send the key
        assert_eq!(zones.at(Position::new(2, 0)), Some(KeyCode::Enter));
        assert_eq!(zones.at(Position::new(10, 0)), Some(KeyCode::Enter));
        assert_eq!(zones.at(Position::new(q.x + 1, 0)), Some(KeyCode::Char('q')));
        assert_eq!(zones.at(Position::new(50, 0)), None);
        ctx.set_mouse(Some(Position::new(2, 0)));
        assert!(ctx.hovered(Rect::new(1, 0, 10, 1)));
    }

    /// The keys of a running server's dashboard: all of them in one or two rows when they fit, and
    /// the way out (Esc) even when they don't.
    #[test]
    fn footer_rows_keep_the_way_out() {
        let keys: Vec<Key> = vec![
            (KeyCode::Char('s'), "s", "ferma"),
            (KeyCode::Char('b'), "b", "background"),
            (KeyCode::Char('t'), "t", "prova"),
            (KeyCode::Char('o'), "o", "browser"),
            (KeyCode::Char('c'), "c", "copia URL"),
            (KeyCode::Char('f'), "f", "warning"),
            (KeyCode::Char('/'), "/", "cerca"),
            (KeyCode::Char('p'), "p", "pausa"),
            (KeyCode::PageUp, "pgsu", "scorri"),
            (KeyCode::Esc, "esc", "esci"),
        ];
        assert_eq!(footer_rows(&keys, 300).len(), 1, "wide: one row");
        for width in [120, 80] {
            let rows = footer_rows(&keys, width);
            assert!(rows.len() <= 2 && rows.concat().len() == keys.len(), "{width} columns: every key");
        }
        let rows = footer_rows(&keys, 30);
        assert_eq!(rows.len(), 2, "never more than two rows");
        assert!(rows.concat().iter().any(|k| k.0 == KeyCode::Esc), "Esc is never the one left out");
    }
}

#[test]
fn state_migration_and_named_presets() {
    use crate::common::Preset;
    use crate::preset::*;
    let m = Path::new("/nope/m-Q4_K_M.gguf");
    // old layout: one flat preset per model -> "default"
    let old = r#"{"install":"x","presets":{"/nope/m-Q4_K_M.gguf":{"ctx":"32768"},"/nope/e.gguf":{}},"last_model":"/nope/m-Q4_K_M.gguf"}"#;
    let mut s: common::State = serde_json::from_str(old).unwrap();
    assert_eq!(s.presets["/nope/m-Q4_K_M.gguf"]["default"]["ctx"], "32768");
    assert_eq!(preset_names(&s, Path::new("/nope/e.gguf")), ["default"]); // empty = virtual default
    assert_eq!(get_preset(&s, m)["ctx"], "32768");
    // the new layout round-trips
    let back: common::State = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
    assert_eq!(back.presets, s.presets);

    add_preset(&mut s, m, "coding 32k", [("ctx".into(), "65536".into())].into()).unwrap();
    assert_eq!(preset_name(&s, m), "coding 32k"); // the new one is selected
    assert_eq!(get_preset(&s, m)["ctx"], "65536");
    assert!(add_preset(&mut s, m, "default", Preset::new()).is_err());
    assert!(add_preset(&mut s, m, "  ", Preset::new()).is_err());
    rename_preset(&mut s, m, "default", "chat").unwrap();
    assert_eq!(preset_names(&s, m), ["chat", "coding 32k"]);
    assert_eq!(preset_name(&s, m), "coding 32k"); // renaming another keeps the selection
    rename_preset(&mut s, m, "coding 32k", "code").unwrap();
    assert_eq!(preset_name(&s, m), "code"); // renaming the selected one follows it
    delete_preset(&mut s, m, "code").unwrap();
    assert_eq!(preset_name(&s, m), "chat");
    assert_eq!(get_preset(&s, m)["ctx"], "32768");
    assert!(delete_preset(&mut s, m, "chat").is_err()); // the last one stays
    mark_used(&mut s, m);
    assert!(s.last_used.contains_key("/nope/m-Q4_K_M.gguf"));
    assert_eq!(crate::models::orphans(&s), ["/nope/e.gguf", "/nope/m-Q4_K_M.gguf"]);
}

#[test]
fn preset_files() {
    use crate::models::{parse_preset, unique};
    let text = r#"{"corral_preset":1,"name":"fast","values":{"ctx":"4096","bogus":"1","port":"x"}}"#;
    let (n, v, dropped) = parse_preset(text, "f").unwrap();
    assert_eq!((n.as_str(), v.len(), dropped), ("fast", 1, 2)); // unknown key and bad port dropped
    let (n, v, _) = parse_preset(r#"{"ctx": 8192, "jinja": false}"#, "file").unwrap();
    assert_eq!((n.as_str(), v["ctx"].as_str(), v["jinja"].as_str()), ("file", "8192", "off"));
    assert!(parse_preset("[1]", "x").is_err());
    let taken = ["a".to_string(), "a 2".to_string()];
    assert_eq!(unique("a", &taken), "a 3");
    assert_eq!(unique("b", &taken), "b");
}

#[test]
fn proxy_rules() {
    fn env(vars: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |k| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }
    let e = env(&[("HTTPS_PROXY", "http://p:3128"), ("http_proxy", "http://h:80")]);
    assert_eq!(common::proxy_env(true, &e).as_deref(), Some("http://p:3128"));
    assert_eq!(common::proxy_env(false, &e).as_deref(), Some("http://h:80"));
    assert_eq!(common::proxy_env(true, &env(&[("ALL_PROXY", "socks5://s:1")])).as_deref(), Some("socks5://s:1"));
    assert_eq!(common::proxy_env(true, &env(&[("HTTP_PROXY", "http://h:80")])), None); // curl: not for https
    assert!(common::no_proxy("127.0.0.1", "") && common::no_proxy("localhost", "") && common::no_proxy("[::1]", ""));
    assert!(common::no_proxy("cdn.huggingface.co", "foo.org, .huggingface.co"));
    assert!(common::no_proxy("huggingface.co", "huggingface.co:443"));
    assert!(common::no_proxy("x.y", "*"));
    assert!(!common::no_proxy("evilhuggingface.co", "huggingface.co"));
    assert!(!common::no_proxy("github.com", ""));
}

#[test]
fn release_updates() {
    use crate::installs::{Install, newer_release, release_variant};
    let i = Install {
        name: "rel-b6000-cuda-12.4".into(),
        kind: "release".into(),
        backend: "cuda".into(),
        bin_dir: String::new(),
        git_ref: Some("b6000".into()),
        flags: vec![],
        src_dir: None,
    };
    assert_eq!(release_variant(&i).as_deref(), Some("cuda-12.4"));
    assert!(newer_release(&i, "b6001") && !newer_release(&i, "b6000") && !newer_release(&i, "b5999"));
    assert!(!newer_release(&Install { kind: "source".into(), ..i.clone() }, "b7000"));
}

/// Processes, signals and host facts, on whatever OS runs the tests (CI: Linux, macOS, Windows).
mod system {
    use std::process::Command;
    use std::time::{Duration, Instant};

    use regex::Regex;

    use crate::common;

    #[cfg(windows)]
    unsafe extern "system" {
        fn GenerateConsoleCtrlEvent(event: u32, group: u32) -> i32;
    }

    /// `script` through sh -c / cmd /C.
    fn shell(script: &str) -> Command {
        #[cfg(windows)]
        {
            let mut c = Command::new("cmd");
            std::os::windows::process::CommandExt::raw_arg(c.arg("/C"), script);
            c
        }
        #[cfg(not(windows))]
        {
            let mut c = Command::new("sh");
            c.args(["-c", script]);
            c
        }
    }

    #[test]
    fn merged_output_keeps_order() {
        let (mut child, rx) = common::spawn_merged(shell("echo one&& echo two 1>&2&& echo three")).unwrap();
        assert_eq!(rx.iter().collect::<Vec<_>>(), ["one", "two", "three"]);
        assert!(child.wait().unwrap().success());
    }

    #[test]
    fn capture_and_timeout() {
        let out = common::capture(&mut shell("echo out&& echo err 1>&2"), Duration::from_secs(20)).unwrap();
        assert!(out.ok);
        assert_eq!((out.stdout.trim(), out.stderr.trim()), ("out", "err"));
        assert!(!common::capture(&mut shell("exit 3"), Duration::from_secs(20)).unwrap().ok);
        let mut slow = Command::new(if cfg!(windows) { "ping" } else { "sleep" });
        slow.args(if cfg!(windows) { &["-n", "30", "127.0.0.1"][..] } else { &["30"][..] });
        let t0 = Instant::now();
        assert_eq!(common::capture(&mut slow, Duration::from_millis(300)).err().as_deref(), Some("timeout"));
        assert!(t0.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn exit_codes() {
        let code = |s: &str| common::exit_code(&shell(s).status().unwrap());
        assert_eq!(code("exit 3"), 3);
        if cfg!(unix) {
            assert_eq!(code("kill -TERM $$"), -15); // killed by a signal: -signal, like Popen
        }
    }

    #[test]
    fn which_finds_the_shell() {
        assert!(common::which(if cfg!(windows) { "cmd" } else { "sh" }).is_some_and(|p| p.is_file()));
        assert_eq!(common::which("surely-not-a-command-4242"), None);
    }

    #[test]
    fn host_facts() {
        assert!(common::ram_available() > 0);
        assert!(common::disk_free(&std::env::temp_dir()).is_some_and(|n| n > 0));
        let ok = |re: &str, s: String| assert!(Regex::new(re).unwrap().is_match(&s), "{s}");
        ok(r"^20\d\d-(0[1-9]|1[0-2])-(0[1-9]|[12]\d|3[01]) ([01]\d|2[0-3]):[0-5]\d:[0-6]\d$", common::stamp());
        ok(r"^([01]\d|2[0-3]):[0-5]\d:[0-6]\d$", common::clock());
        ok(r"^20\d{6}-\d{6}$", common::file_stamp());
    }

    #[cfg(unix)]
    #[test]
    fn stop_interrupts_then_kills() {
        // one child exits 7 on SIGINT, the other ignores it and is killed after the grace
        for (trap, want) in [("exit 7", 7), ("", -9)] {
            let script = format!("trap '{trap}' INT; echo ready; while :; do sleep 0.1; done");
            let (child, rx) = common::spawn_merged(shell(&script)).unwrap();
            assert_eq!(rx.recv().unwrap(), "ready");
            let child = std::sync::Mutex::new(child);
            common::stop(&child, Duration::from_millis(500));
            assert_eq!(common::exit_code(&child.lock().unwrap().wait().unwrap()), want);
        }
    }

    /// Windows has no interrupt for one process (see `common::stop`): the kill comes at once, grace
    /// or not, and takes what the child started (cmd runs ping as its own child).
    #[cfg(windows)]
    #[test]
    fn stop_kills_at_once() {
        let (child, rx) = common::spawn_merged(shell("echo ready&& ping -n 30 127.0.0.1 > NUL")).unwrap();
        assert_eq!(rx.recv().unwrap(), "ready");
        std::thread::sleep(Duration::from_millis(300));
        let tree = common::descendants(&common::process_table(), child.id());
        assert!(!tree.is_empty(), "ping under cmd");
        // marked: a pid freed by the kill may name another program a moment later
        let tree: Vec<(u32, u64)> = tree.iter().map(|&p| (p, common::process_mark(p).unwrap_or(0))).collect();
        let child = std::sync::Mutex::new(child);
        let t0 = Instant::now();
        common::stop(&child, Duration::from_secs(20));
        assert!(t0.elapsed() < Duration::from_secs(10), "no grace on Windows");
        assert_eq!(common::exit_code(&child.lock().unwrap().wait().unwrap()), 1); // TerminateProcess's
        // the tree may take a moment to go (seen on CI: two left after 300 ms)
        let t1 = Instant::now();
        while tree.iter().any(|&(p, m)| common::same_process(p, m)) && t1.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(tree.iter().all(|&(p, m)| !common::same_process(p, m)), "{tree:?}");
    }

    /// Child half of `quit_signal_runs_stops`: does nothing unless that test starts it.
    #[test]
    fn quit_child() {
        if std::env::var_os("CORRAL_QUIT_CHILD").is_none() {
            return;
        }
        let _q = common::on_quit(|| println!("stopped"));
        println!("ready");
        std::thread::sleep(Duration::from_secs(20));
    }

    #[test]
    fn quit_signal_runs_stops() {
        let mut c = Command::new(std::env::current_exe().unwrap());
        c.args(["--exact", "tests::system::quit_child", "--nocapture"]).env("CORRAL_QUIT_CHILD", "1");
        #[cfg(windows)] // its own group, so the Ctrl+Break below reaches only the child
        std::os::windows::process::CommandExt::creation_flags(&mut c, 0x200); // CREATE_NEW_PROCESS_GROUP
        let (mut child, rx) = common::spawn_merged(c).unwrap();
        assert!(rx.iter().any(|l| l.ends_with("ready")));
        #[cfg(unix)]
        let (sent, want) = (unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) } == 0, 128 + libc::SIGTERM);
        #[cfg(windows)]
        let (sent, want) = (unsafe { GenerateConsoleCtrlEvent(1, child.id()) } != 0, 128 + 1); // CTRL_BREAK_EVENT
        if !sent {
            // a Windows host without a console has nothing to carry the event: can't test it there
            let _ = child.kill();
            eprintln!("quit_signal_runs_stops: no console, skipped");
            return;
        }
        assert!(rx.iter().any(|l| l.contains("stopped")));
        assert_eq!(common::exit_code(&child.wait().unwrap()), want);
    }
}

mod multi {
    use std::path::{Path, PathBuf};

    use crate::router::{self, Entry, Profile};
    use crate::{agent, common, news, preset};

    /// Two empty files posing as models (the INI only needs them to exist).
    fn models(tag: &str) -> (PathBuf, PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("corral-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("Qwen3-Coder-30B-A3B-Q4_K_M.gguf"), dir.join("Qwen3-Embedding-0.6B-Q8_0.gguf"));
        std::fs::write(&a, b"").unwrap();
        std::fs::write(&b, b"").unwrap();
        (dir, a, b)
    }

    #[test]
    fn router_ini_and_command() {
        let (dir, a, b) = models("ini");
        let mut s = common::State::default();
        let p = common::Preset::from([
            ("ctx".into(), "4096".into()),
            ("np".into(), "2".into()),
            ("extra".into(), "--temp 0.7 --no-warmup -ngl -1 stray --x".into()),
        ]);
        s.presets.entry(common::ps(&a)).or_default().insert("coding".into(), p);
        s.presets
            .entry(common::ps(&b))
            .or_default()
            .insert("default".into(), [("usage".into(), "embedding".into())].into());
        let e = |id: &str, m: &Path, preset: &str, startup| Entry {
            id: id.into(),
            model: common::ps(m),
            preset: preset.into(),
            startup,
        };
        let mut prof =
            Profile { models: vec![e("coder", &a, "coding", true), e("embed", &b, "", false)], ..Default::default() };
        let ini = router::ini(&s, &prof, None).unwrap();
        let coder = ini.split("[embed]").next().unwrap();
        for want in ["version = 1", "[coder]", &format!("model = {}", common::ps(&a)), "c = 4096", "np = 2"] {
            assert!(coder.contains(want), "{want} in {ini}");
        }
        // extra flags become pairs; the router owns host, port and alias
        for want in ["temp = 0.7", "no-warmup = true", "ngl = -1", "x = true", "load-on-startup = true"] {
            assert!(coder.contains(want), "{want} in {ini}");
        }
        assert!(!ini.contains("stray") && !ini.contains("host =") && !ini.contains("alias ="));
        let embed = ini.split("[embed]").nth(1).unwrap();
        assert!(
            !embed.contains("load-on-startup") && embed.contains("Embedding") && embed.contains("embeddings = true")
        );
        // what the INI can't hold
        prof.models[1].id = "coder".into();
        assert!(router::ini(&s, &prof, None).unwrap_err().contains("due volte"));
        prof.models[1].id = "bad id".into();
        assert!(router::ini(&s, &prof, None).is_err());
        prof.models[1].id = "embed".into();
        s.presets.get_mut(&common::ps(&a)).unwrap().get_mut("coding").unwrap().insert("ot".into(), "x;y=CPU".into());
        assert!(router::ini(&s, &prof, None).unwrap_err().contains("coder"));
        // the router's own command line: only what differs from the server, host and port always
        prof.opts = router::opts_diff(&common::Preset::from([
            ("models_max".into(), "2".into()),
            ("autoload".into(), "off".into()),
            ("tools".into(), router::READ_TOOLS.into()),
            ("port".into(), "8080".into()),
        ]));
        assert!(!prof.opts.contains_key("port")); // default: not stored
        let cmd = router::command(Path::new("srv"), Path::new("p.ini"), &prof, None);
        let want = ["srv", "--models-preset", "p.ini", "--host", "127.0.0.1", "--port", "8080", "--models-max", "2"];
        assert_eq!(cmd[..9], want);
        assert!(cmd.contains(&"--no-models-autoload".into()) && cmd.contains(&router::READ_TOOLS.to_string()));
        assert!(!cmd.contains(&"--ui-mcp-proxy".into()));
        // ids
        assert_eq!(router::new_id("Qwen3 Coder:30B", &["Qwen3-Coder-30B"]), "Qwen3-Coder-30B-2");
        assert_eq!(router::new_id("..", &[]), "modello");
        assert!(router::id_ok("a.b_c-1") && !router::id_ok("-a") && !router::id_ok("a/b") && !router::id_ok(""));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn router_status() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{"data":[{"id":"coder","status":{"value":"loaded","args":["llama-server"]}},
                        {"id":"embed","status":{"value":"unloaded","failed":true,"exit_code":1}},
                        {"id":"x"}]}"#,
        )
        .unwrap();
        let s = router::parse_models(&v);
        assert_eq!((s[0].id.as_str(), s[0].state.as_str(), s[0].failed), ("coder", "loaded", false));
        assert_eq!((s[1].failed, s[1].exit), (true, Some(1)));
        assert_eq!(s[2].state, "?");
        // the router's log: a child's lines go under its model's id
        let info = crate::dashboard::Info {
            alias: "p".into(),
            model: "2 modelli".into(),
            mmproj: String::new(),
            endpoint: "h:1".into(),
            install: "i".into(),
            backend: "b".into(),
            version: "v".into(),
            settings: vec![],
            router: true,
            host: String::new(),
        };
        let mut d = crate::dashboard::Dashboard::new(info, std::path::PathBuf::from("x.log"));
        d.feed("0.00.1 I srv  load: spawning server instance with name=coder on port 39531");
        d.feed("[39531] 0.00.2 W srv    load_model: something odd");
        let l = d.lines.back().unwrap();
        assert_eq!((l.level, l.text.as_str()), ('W', "coder srv load_model: something odd"));
    }

    #[test]
    fn recipes_and_exports() {
        let (dir, a, b) = models("recipe");
        let all = vec![b.clone(), a.clone()];
        let rag = agent::RECIPES.iter().find(|r| r.key == "rag").unwrap();
        // the embedder is suggested for "embed", not the coder
        assert_eq!(agent::suggest(&rag.roles[1], &all)[0], (0, true));
        let mut s = common::State::default();
        let multi = agent::RECIPES.iter().find(|r| r.key == "multi-agent").unwrap();
        assert_eq!(agent::apply(&mut s, multi, &[a.clone(), a.clone()]), "multi-agent");
        assert_eq!(preset::preset_name(&s, &a), "default"); // on its own it still runs as before
        let prof = &s.routers["multi-agent"];
        assert_eq!(prof.models.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["planner", "worker"]);
        assert!(prof.models.iter().all(|e| e.startup));
        assert_eq!(preset::get_named(&s, &a, "worker")["np"], "4");
        assert_eq!(preset::get_named(&s, &a, "planner")["reasoning"], "on");
        // re-applying keeps the user's own changes to a role's preset
        s.presets.get_mut(&common::ps(&a)).unwrap().get_mut("worker").unwrap().insert("ctk".into(), "q8_0".into());
        agent::apply(&mut s, multi, &[a.clone(), a.clone()]);
        assert_eq!(preset::get_named(&s, &a, "worker")["ctk"], "q8_0");
        // exports
        let t = agent::target(&s, "multi-agent", &s.routers["multi-agent"], None);
        assert_eq!(t.base, "http://127.0.0.1:8080");
        let (_, _, oc) = agent::render(0, &t);
        let v: serde_json::Value = serde_json::from_str(&oc).unwrap();
        let p = &v["providers"]["corral"];
        assert_eq!(p["settings"]["baseURL"], "http://127.0.0.1:8080/v1");
        // the worker's 64k are shared by its 4 slots: a request gets 16k
        assert_eq!(p["models"]["worker"]["limit"]["context"], 16384);
        assert_eq!(p["models"]["planner"]["capabilities"]["tools"], true);
        assert!(p["settings"].get("apiKey").is_none()); // no API key, none in the file
        assert_eq!(v["model"], "corral/planner");
        let (_, _, qw) = agent::render(1, &t);
        let v: serde_json::Value = serde_json::from_str(&qw).unwrap();
        assert_eq!(v["modelProviders"]["openai"][1]["id"], "worker");
        assert_eq!(v["model"]["name"], "planner");
        let (_, _, py) = agent::render(2, &t);
        assert!(py.contains("create_agent") && py.contains("Crew(") && !py.contains("embeddings"));
        let (_, _, env) = agent::render(3, &t);
        assert!(env.contains("OPENAI_BASE_URL") && env.contains("http://127.0.0.1:8080/v1"));
        // the other clients
        let (file, _, owui) = agent::render(4, &t);
        assert_eq!(file, "openwebui.env");
        assert!(owui.lines().any(|l| l == "OPENAI_API_BASE_URL=http://127.0.0.1:8080/v1"), "{owui}");
        let (_, _, cont) = agent::render(5, &t);
        for want in ["schema: v1", "provider: openai", "model: \"worker\"", "contextLength: 16384", "- tool_use"] {
            assert!(cont.contains(want), "{want} in {cont}");
        }
        let (_, _, cline) = agent::render(6, &t);
        assert!(cline.contains("OpenAI Compatible") && cline.contains("planner"), "{cline}");
        let (_, _, aider) = agent::render(7, &t);
        assert!(aider.contains("model: \"openai/planner\"") && aider.contains("weak-model: \"openai/worker\""));
        // unified KV or auto slots: the whole context for each request
        let p =
            |np: &str, extra: &str| common::Preset::from([("np".into(), np.into()), ("extra".into(), extra.into())]);
        assert_eq!(agent::slot_ctx(&p("4", ""), 65536), 16384);
        assert_eq!(agent::slot_ctx(&p("4", "--kv-unified"), 65536), 65536);
        assert_eq!(agent::slot_ctx(&p("-1", ""), 65536), 65536);
        assert_eq!(agent::slot_ctx(&p("1", ""), 65536), 65536);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn exported_scripts_quote_their_values() {
        let t = agent::Target {
            name: "a\nrm -rf ~".into(),
            base: "http://127.0.0.1:8080".into(),
            key: r#"k'$(x)"`y’z"#.into(),
            models: vec![agent::Served { id: "m".into(), ctx: 4096, usage: "chat".into(), ..Default::default() }],
        };
        let sh = agent::env_script(&t, false);
        assert!(sh.contains(r#"export OPENAI_API_KEY='k'\''$(x)"`y’z'"#), "{sh}");
        assert!(!sh.lines().any(|l| l.starts_with("rm")), "a name can't break out of the comment: {sh}");
        let ps = agent::env_script(&t, true);
        assert!(ps.contains(r#"$env:OPENAI_API_KEY = 'k''$(x)"`y’’z'"#), "{ps}");
        assert_eq!(agent::sh_quote(""), "''");
        assert_eq!(agent::ps_quote("a'b"), "'a''b'");
        // the YAML formats are valid YAML strings whatever the key holds
        let (_, _, cont) = agent::render(5, &t);
        assert!(cont.contains(r#"apiKey: "k'$(x)\"`y’z""#), "{cont}");
    }

    #[test]
    fn feeds_and_dates() {
        let rss = r#"<?xml version="1.0"?><rss><channel><title>Blog &amp; news</title>
            <item><title><![CDATA[Speech <b>models</b>]]></title><link>https://x.org/a</link>
              <description>&lt;p&gt;Hello &amp;amp; welcome&lt;/p&gt;</description>
              <pubDate>Fri, 13 Nov 2026 14:05:22 GMT</pubDate></item>
            <item><title>Second</title><link>https://x.org/b</link><pubDate>Sat, 24 Oct 2026 00:00:00 +0200</pubDate></item>
            </channel></rss>"#;
        let (title, items) = news::parse_feed(rss);
        assert_eq!(title, "Blog & news");
        assert_eq!(items.len(), 2);
        assert_eq!((items[0].title.as_str(), items[0].url.as_str()), ("Speech models", "https://x.org/a"));
        assert_eq!(items[0].text, "Hello & welcome");
        assert_eq!(items[0].date, 1_794_578_722);
        assert_eq!(items[1].date, 1_792_792_800); // 2026-10-23 22:00 UTC
        let atom = r#"<feed><title>Simon</title><entry><title>llm 0.37</title>
            <link href="https://s.net/self" rel="self"/><link href="https://s.net/a" rel="alternate"/>
            <published>2026-11-12T22:55:19+00:00</published><summary type="html">&lt;p&gt;Gemini&lt;/p&gt;</summary>
            </entry></feed>"#;
        let (title, items) = news::parse_feed(atom);
        assert_eq!(
            (title.as_str(), items[0].url.as_str(), items[0].text.as_str()),
            ("Simon", "https://s.net/a", "Gemini")
        );
        assert_eq!(news::parse_date("2026-11-13T10:20:19Z"), Some(1_794_565_219));
        assert_eq!(news::parse_date("2026-11-12T12:00:53.000Z"), news::parse_date("2026-11-12T13:00:53+01:00"));
        assert_eq!(news::parse_date("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        assert_eq!(news::parse_date("non è una data"), None);
        let now = 1_794_565_219;
        assert_eq!(news::ago(now, now - 125), "2 min fa");
        // under a minute is "now", as the logs list said before (R3-10)
        assert_eq!(
            (news::ago(now, now - 5), news::ago(now, now), news::ago(now, now - 59)),
            ("ora".into(), "ora".into(), "ora".into())
        );
        assert_eq!(news::ago(now, now - 60), "1 min fa");
        assert_eq!(news::ago(now, now - 3 * 3600), "3 h fa");
        assert_eq!(news::ago(now, now - 2 * 86_400), "2 g fa");
        assert_eq!(news::ago(now, 1_792_792_800), "23/10/26");
        assert_eq!(news::unescape("a &#8211; b &#x2014; &bogus; c"), "a – b — &bogus; c");
        // a build's body: the commit message, not the download links
        let body = "<details open>\n\nCUDA: split the grid (#32179)\n\nThe kernel\n\n</details>\n\n**Website:**\n- <https://llama.app>";
        assert_eq!(news::release_text(body), "CUDA: split the grid (#32179)\nThe kernel");
    }

    #[test]
    fn changelog_matches_the_version() {
        // both languages: same versions, same dates, the newest one first
        let english = news::parse_changelog(news::CHANGELOG_EN);
        let italian = news::parse_changelog(news::CHANGELOG_IT);
        for (file, items) in [("CHANGELOG.md", &english), ("CHANGELOG.it.md", &italian)] {
            assert!(items.len() >= 2, "{file}");
            assert_eq!(items[0].tag, env!("CARGO_PKG_VERSION"), "{file}: add the new version on top");
            assert!(items[0].date > 0 && items[0].text.starts_with("• "), "{file}");
            assert!(items[0].title.starts_with(&format!("Corral {}", env!("CARGO_PKG_VERSION"))), "{file}");
        }
        let versions = |items: &[news::Item]| items.iter().map(|i| (i.tag.clone(), i.date)).collect::<Vec<_>>();
        assert_eq!(versions(&english), versions(&italian), "the two changelogs list different versions");
    }

    #[test]
    fn language_from_the_environment() {
        use crate::lang::choose;
        let some = |s: &str| Some(s.to_string());
        assert!(!choose(None, None), "nothing set: English");
        assert!(!choose(None, some("en_US.UTF-8")));
        assert!(choose(None, some("it_IT.UTF-8")));
        assert!(choose(some("it"), some("en_US.UTF-8")), "CORRAL_LANG wins over the locale");
        assert!(!choose(some("en"), some("it_IT.UTF-8")));
        assert!(!choose(some("fr"), None), "a language Corral doesn't speak: English");
        assert_eq!(crate::hub::thousands(40960), "40.960"); // the tests run in Italian
    }

    #[test]
    fn colors_from_the_environment() {
        use crate::common::{Colors, colors_from};
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| v.to_string())
        };
        assert_eq!(colors_from(&env(&[])), Colors::True, "nothing known against it: 24-bit");
        assert_eq!(colors_from(&env(&[("TERM", "xterm-direct")])), Colors::True);
        // terminals without 24-bit colour get the nearest of the 256
        let apple = env(&[("TERM_PROGRAM", "Apple_Terminal"), ("TERM", "xterm-256color")]);
        assert_eq!(colors_from(&apple), Colors::Indexed);
        for term in ["linux", "rxvt-unicode-256color", "screen-256color"] {
            let vars: &'static [(&'static str, &'static str)] = Box::leak(Box::new([("TERM", term)]));
            assert_eq!(colors_from(&env(vars)), Colors::Indexed, "{term}");
        }
        // inside tmux, whose TERM may be screen: tmux converts the colours itself
        assert_eq!(colors_from(&env(&[("TERM", "screen-256color"), ("TMUX", "/tmp/tmux-1000/default")])), Colors::True);
        // COLORTERM says it outright, and wins
        let told = env(&[("COLORTERM", "truecolor"), ("TERM_PROGRAM", "Apple_Terminal")]);
        assert_eq!(colors_from(&told), Colors::True);
        // NO_COLOR, and a dumb terminal: none
        assert_eq!(colors_from(&env(&[("NO_COLOR", "1"), ("COLORTERM", "truecolor")])), Colors::None);
        assert_eq!(colors_from(&env(&[("TERM", "dumb")])), Colors::None);
    }
}

mod fixes {
    use std::path::Path;

    use crate::router::{Entry, Profile};
    use crate::{common, hub, installs, preset, server};

    #[test]
    fn names_that_would_point_outside() {
        // "." and ".." as an install or export name would be the folder itself or its parent
        assert_eq!(installs::sanitize(".."), "_..");
        assert_eq!(installs::sanitize("."), "_.");
        assert_eq!(installs::sanitize(""), "_");
        assert_eq!(installs::sanitize("src-cuda b9000/x"), "src-cuda_b9000_x");
        assert_eq!(installs::sanitize(".config"), ".config");
        assert!(!installs::exists("..") && !installs::exists(".") && !installs::exists("a/b"));
        // file names from the Hugging Face API
        assert!(hub::safe_repo_path("Q4_K_M/model-00001-of-00002.gguf") && hub::safe_repo_path("org/name"));
        for bad in
            ["../x.gguf", "a/../b.gguf", "/etc/x.gguf", "a//b.gguf", "C:x.gguf", "a\\b.gguf", "..", "a\u{1b}[2J.gguf"]
        {
            assert!(!hub::safe_repo_path(bad), "{bad}");
        }
        // links from feeds
        assert!(server::browsable("https://huggingface.co/x") && server::browsable("http://127.0.0.1:8080"));
        assert!(
            !server::browsable("file:///etc/passwd") && !server::browsable("javascript:x") && !server::browsable("")
        );
    }

    #[test]
    fn state_file_survives() {
        let dir = std::env::temp_dir().join(format!("corral-state-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.json");
        assert!(common::load_state_at(&path).1.is_none()); // first run: nothing to say
        let s = common::State { last_model: Some("m.gguf".into()), ..common::State::default() };
        common::save_state_at(&s, &path).unwrap();
        assert!(!dir.join("state.json.tmp").exists());
        assert_eq!(common::load_state_at(&path).0.last_model.as_deref(), Some("m.gguf"));
        // a broken file is set aside, not overwritten by the next save
        std::fs::write(&path, "{\"presets\": tronc").unwrap();
        let (fresh, problem) = common::load_state_at(&path);
        assert!(fresh.last_model.is_none() && problem.is_some_and(|p| p.contains("state.json.bad")));
        assert_eq!(std::fs::read_to_string(dir.join("state.json.bad")).unwrap(), "{\"presets\": tronc");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn presets_used_by_profiles() {
        let m = Path::new("/modelli/qwen.gguf");
        let mut s = common::State::default();
        s.presets.insert(
            common::ps(m),
            [("coder".into(), common::Preset::new()), ("lungo".into(), common::Preset::new())].into(),
        );
        let entry = Entry { id: "coder".into(), model: common::ps(m), preset: "coder".into(), startup: true };
        s.routers.insert("coding".into(), Profile { models: vec![entry], ..Profile::default() });
        // deleting it would leave the profile running the model with the defaults
        let err = preset::delete_preset(&mut s, m, "coder").unwrap_err();
        assert!(err.contains("coding"));
        // a rename carries over to the profile
        preset::rename_preset(&mut s, m, "coder", "coder-64k").unwrap();
        assert_eq!(s.routers["coding"].models[0].preset, "coder-64k");
        assert_eq!(preset::profiles_using(&s, m, "coder-64k"), ["coding"]);
        assert!(preset::delete_preset(&mut s, m, "lungo").is_ok());
        assert!(preset::delete_preset(&mut s, m, "coder-64k").is_err()); // still used (and the last one)
    }

    #[test]
    fn fit_output_with_an_unknown_flag() {
        let mut p = common::Preset::new();
        assert!(preset::apply_fit(&mut p, "-c 32768 --no-mmap -ngl -2 -ot \"exps=CPU\""));
        assert_eq!((p["ctx"].as_str(), p["ngl"].as_str(), p["ot"].as_str()), ("32768", "all", "exps=CPU"));
        assert!(!preset::apply_fit(&mut common::Preset::new(), "--no-mmap"));
    }
}

mod operations {
    use crate::gpu::{self, Gpu};
    use crate::server;
    use crate::{common, models, preset};

    fn words(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn api_key_stays_off_the_command_line() {
        // the build tells which variables it reads, next to each option
        let help = "--api-key KEY      API key (default: none)\n                   (env: LLAMA_API_KEY)\n\
                    --old              gone\n                   (env: LLAMA_ARG_OLD) has been removed\n";
        let flags = preset::help_flags(help);
        assert!(flags.contains("--api-key") && flags.contains("LLAMA_API_KEY"));
        assert!(!flags.contains("LLAMA_ARG_OLD") && !flags.contains("--old"));
        // both spellings leave the command line; the last one is the one llama-server uses
        let mut cmd = words("srv --api-key first -m x.gguf --api-key=second --port 8080");
        assert_eq!(server::flag_value(&cmd, "--api-key").as_deref(), Some("second"));
        let mut env = vec![];
        server::key_to_env(&mut cmd, &mut env);
        assert_eq!(cmd, words("srv -m x.gguf --port 8080"));
        assert_eq!(env, [("LLAMA_API_KEY".to_string(), "second".to_string())]);
        // no key: nothing changes
        let mut env = vec![];
        server::key_to_env(&mut cmd, &mut env);
        assert!(env.is_empty() && cmd.len() == 5);
        // a key left on the command line isn't written in the log, and nothing else changes (a
        // short key that also appears elsewhere in the command stays there)
        let shown = server::command_for_log(&words("srv -m x.gguf --api-key x --api-key=x --port 8080"));
        assert_eq!(shown, "srv -m x.gguf --api-key '•••' '--api-key=•••' --port 8080");
        // the logs folder is its owner's only (a log starts with the command line)
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(crate::common::logs()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        // reachable from other computers without a key
        assert!(server::exposed_without_key(&words("srv --host 0.0.0.0")));
        assert!(server::exposed_without_key(&words("srv --host 192.168.1.5 --port 8080")));
        assert!(!server::exposed_without_key(&words("srv --host 0.0.0.0 --api-key k")));
        assert!(!server::exposed_without_key(&words("srv --host 0.0.0.0 --api-key-file /k")));
        for local in ["srv", "srv --host 127.0.0.1", "srv --host localhost", "srv --host ::1"] {
            assert!(!server::exposed_without_key(&words(local)), "{local}");
        }
    }

    #[test]
    fn files_with_the_key_are_private() {
        let dir = std::env::temp_dir().join(format!("corral-private-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // an exported preset is made to be shared: no key in it
        let model = std::path::Path::new("/modelli/qwen.gguf");
        let mut s = common::State::default();
        let values = common::Preset::from([("api_key".into(), "sk-segreto".into()), ("ctx".into(), "8192".into())]);
        s.presets.insert(common::ps(model), [("default".to_string(), values)].into());
        let out = dir.join("qwen.preset.json");
        models::export_preset(&s, model, "default", &out).unwrap();
        let text = std::fs::read_to_string(&out).unwrap();
        assert!(text.contains("8192") && !text.contains("sk-segreto"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            // new file, and one that was readable by everyone before
            let fresh = dir.join("nuovo.json");
            common::write_private(&fresh, "x").unwrap();
            assert_eq!(mode(&fresh), 0o600);
            let old = dir.join("vecchio.json");
            std::fs::write(&old, "x").unwrap();
            std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o644)).unwrap();
            common::write_private(&old, "nuovo").unwrap();
            assert_eq!((mode(&old), std::fs::read_to_string(&old).unwrap().as_str()), (0o600, "nuovo"));
            // state.json holds the presets, keys included
            let state = dir.join("state.json");
            common::save_state_at(&s, &state).unwrap();
            assert_eq!(mode(&state), 0o600);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn tunnel_over_ssh() {
        assert_eq!(server::local_address("http://127.0.0.1:8080"), Some(("127.0.0.1", "8080")));
        assert_eq!(server::local_address("http://localhost:9000/v1/models"), Some(("localhost", "9000")));
        assert_eq!(server::local_address("https://huggingface.co/x"), None); // not on this machine
        assert_eq!(server::local_address("http://192.168.1.5:8080"), None);
        let ssh = "192.168.1.20 51234 192.168.1.10 22";
        assert_eq!(
            server::tunnel_command("127.0.0.1", "8080", ssh, "ada"),
            "ssh -L 8080:127.0.0.1:8080 ada@192.168.1.10"
        );
        // another ssh port; 0.0.0.0 is reached through the loopback
        let ssh = "10.0.0.2 40000 10.0.0.1 2222";
        assert_eq!(server::tunnel_command("0.0.0.0", "9000", ssh, ""), "ssh -p 2222 -L 9000:127.0.0.1:9000 10.0.0.1");
    }

    #[test]
    fn gpu_counters() {
        // a laptop's line as nvidia-smi prints it, a card without a power reading, a name with a comma
        let csv = "NVIDIA GeForce RTX 4080 Laptop GPU, 338, 12282, 0, 40, 6.43\n\
                   Tesla K80, 100, 11441, 97, 71, [N/A]\n\
                   Acme, Inc. GPU, 1, 2, 3, 4, 5.6\n";
        let g = gpu::parse_nvidia(csv);
        assert_eq!(g.len(), 3);
        assert_eq!((g[0].used, g[0].total, g[0].busy, g[0].temp, g[0].watts), (338, 12282, Some(0), Some(40), Some(6)));
        assert_eq!(g[0].load(), "0% · 40°C · 6 W");
        assert_eq!((g[1].watts, g[1].load().as_str()), (None, "97% · 71°C"));
        assert_eq!(g[2].name, "Acme, Inc. GPU");
        assert_eq!(Gpu { name: "x".into(), ..Gpu::default() }.load(), "");

        // an Apple GPU as ioreg prints it; an accelerator without statistics is left out
        let ioreg = r#"+-o AGXAcceleratorG14X  <class AGXAcceleratorG14X, id 0x1000002f0, registered, matched>
    {
      "IOClass" = "AGXAcceleratorG14X"
      "PerformanceStatistics" = {"In use system memory (driver)"=0,"Alloc system memory"=8466219008,"Device Utilization %"=37,"In use system memory"=4294967296,"Tiler Utilization %"=12}
      "model" = "Apple M3 Max"
      "gpu-core-count" = 40
    }
+-o IOAccelerator  <class IOAccelerator>
    {
      "IOClass" = "IOAccelerator"
    }
"#;
        let g = gpu::parse_ioreg(ioreg, 64 << 30);
        assert_eq!(g.len(), 1);
        assert_eq!((g[0].name.as_str(), g[0].used, g[0].total, g[0].busy), ("Apple M3 Max", 4096, 65536, Some(37)));
        assert_eq!(g[0].load(), "37%");
    }

    #[test]
    fn end_of_a_log() {
        let dir = std::env::temp_dir().join(format!("corral-log-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("llama.log");
        let mut text = String::from("# 2026-11-14 10:00:00  llama-server -m x.gguf\n");
        text += "0.00.100.000 I srv    load_model: loading model\n";
        text += "0.05.000.000 E srv    operator(): got exception: out of memory\n";
        text += "0.05.000.100 I srv    cleaning up\n";
        std::fs::write(&log, &text).unwrap();
        assert_eq!(server::last_error(&log), "0.05.000.000 E srv    operator(): got exception: out of memory");
        // an abort prints a bare line: still the reason
        std::fs::write(&log, "0.00.1 I srv ok\n/src/ggml.c:123: GGML_ASSERT(n > 0) failed\n").unwrap();
        assert!(server::last_error(&log).contains("GGML_ASSERT"));
        // a model this llama.cpp can't read: the reason, not the "exiting" that follows it
        let mut text =
            String::from("0.00.27 E llama_model_load: error loading model: unknown model architecture: 'x'\n");
        text += "0.00.33 E srv    load_model: failed to load model, 'x.gguf'\n";
        text += "0.00.33 E srv  server_run_i: exiting due to model loading error\n";
        std::fs::write(&log, text).unwrap();
        let error = server::last_error(&log);
        assert!(error.contains("unknown model architecture") && error.contains("aggiornalo"), "{error}");
        // only repeats of the failure: still better than nothing
        std::fs::write(&log, "0.00.33 E srv  server_run_i: exiting due to model loading error\n").unwrap();
        assert!(server::last_error(&log).contains("exiting"));
        // nothing that looks like an error (a segfault writes nothing): no reason rather than a wrong one
        std::fs::write(&log, "uno\ndue\n").unwrap();
        assert_eq!(server::last_error(&log), "");
        // only the end is read: the first, cut line is dropped
        assert_eq!(server::read_tail(&log, 5), "due\n");
        assert_eq!(server::last_error(&dir.join("non-esiste.log")), "");
        let _ = std::fs::remove_dir_all(dir);
    }
}

mod remote_hosts {
    use std::path::Path;
    use std::process::Command;

    use crate::remote::{self, Problem};
    use crate::server::RunFile;
    use crate::{cli, common, dashboard};

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("corral-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn info(alias: &str, router: bool) -> dashboard::Info {
        dashboard::Info {
            alias: alias.into(),
            model: "/m/qwen3-8b-Q4_K_M.gguf".into(),
            mmproj: String::new(),
            endpoint: "localhost:18300".into(),
            install: "rel-b1".into(),
            backend: "vulkan".into(),
            version: "b1 · abc".into(),
            settings: vec![("ctx".into(), "8192".into())],
            router,
            host: String::new(),
        }
    }

    /// `cat path`, Windows' too: what a link reads from ssh, replayed from a file.
    pub(super) fn cat(path: &Path) -> Command {
        #[cfg(windows)]
        {
            let mut c = Command::new("cmd");
            std::os::windows::process::CommandExt::raw_arg(c.args(["/C", "type"]), format!("\"{}\"", path.display()));
            c
        }
        #[cfg(not(windows))]
        {
            let mut c = Command::new("cat");
            c.arg(path);
            c
        }
    }

    /// A child that has already ended.
    pub(super) fn ended_child() -> std::process::Child {
        let mut quick = Command::new(if cfg!(windows) { "cmd" } else { "true" });
        if cfg!(windows) {
            quick.args(["/C", "exit"]);
        }
        let mut child = quick.spawn().unwrap();
        child.wait().unwrap();
        child
    }

    /// A run file for a process that has already ended (nothing answers on its port either).
    fn gone_run(log: &Path) -> RunFile {
        let mut quick = Command::new(if cfg!(windows) { "cmd" } else { "true" });
        if cfg!(windows) {
            quick.args(["/C", "exit"]);
        }
        let mut child = quick.spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        RunFile {
            pid,
            base: "http://127.0.0.1:1".into(),
            api_key: "sk-segreto".into(),
            log: log.to_path_buf(),
            started: 1_700_000_000,
            keep: true,
            info: info("qwen3", false),
            ..Default::default()
        }
    }

    /// A run file left by a reboot whose pid now belongs to another program: not a server, so
    /// `corral stop` leaves that program alone.
    #[test]
    fn a_reused_pid_is_not_a_server() {
        let mut run = gone_run(Path::new("/nonexistent"));
        run.pid = std::process::id(); // this test, which started long after 2023
        assert!(!crate::server::process_alive(&run));
        run.started = common::unix_now();
        assert!(crate::server::process_alive(&run));
    }

    #[test]
    fn hosts_from_the_ssh_config() {
        let dir = temp_dir("ssh-config");
        std::fs::create_dir_all(dir.join("conf.d")).unwrap();
        let config = "# commento\nHost workstation gpu-box\n    HostName 192.168.1.20\n\
                      Host *.lan !nas ?x\nHost=pi\nInclude conf.d/*.conf\nMatch all\nhost  workstation\n";
        std::fs::write(dir.join("config"), config).unwrap();
        std::fs::write(dir.join("conf.d").join("b.conf"), "Host laptop\n").unwrap();
        std::fs::write(dir.join("conf.d").join("a.conf"), "Host \"server due\" -oProxyCommand=x\n").unwrap();
        std::fs::write(dir.join("conf.d").join("note.txt"), "Host no\n").unwrap();
        let mut hosts = vec![];
        remote::read_config(&dir.join("config"), &dir, 0, &mut hosts);
        // patterns are not hosts, a name that would be an ssh option is dropped, includes in place and sorted
        assert_eq!(hosts, ["workstation", "gpu-box", "pi", "server due", "laptop"]);
        // a file that includes itself ends
        std::fs::write(dir.join("loop"), "Host a\nInclude loop\n").unwrap();
        let mut hosts = vec![];
        remote::read_config(&dir.join("loop"), &dir, 0, &mut hosts);
        assert_eq!(hosts, ["a"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn versions_and_tunnels() {
        assert!(remote::older("0.3.0", "0.4.0") && remote::older("0.4.0", "0.10.0"));
        assert!(!remote::older("0.4.0", "0.4.0") && !remote::older("1.0.0", "0.4.0"));
        assert_eq!(remote::tunnel_target("http://localhost:8080"), Some(("127.0.0.1".into(), 8080)));
        assert_eq!(remote::tunnel_target("http://0.0.0.0:9000/v1"), Some(("127.0.0.1".into(), 9000)));
        assert_eq!(remote::tunnel_target("http://192.168.1.5:8080"), Some(("192.168.1.5".into(), 8080)));
        assert_eq!(remote::tunnel_target("http://senza-porta"), None);
        assert!(Problem::Ssh("ada@ws: Permission denied (publickey).".into()).hint("ws").contains("ssh-copy-id ws"));
        assert!(Problem::Missing.hint("ws").starts_with("u: "));
    }

    /// The command line that finds Corral on the host, run by a real sh (on Windows Git's, the
    /// fake hosts' one): ~/.local/bin first.
    #[test]
    fn corral_on_the_host() {
        let dir = temp_dir("remote-home");
        let bin = dir.join(".local").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("corral"), "#!/bin/sh\necho \"args: $*\"\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(bin.join("corral"), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let line = remote::corral_command(&["start", "/m/my model.gguf", "--preset", "it's"]);
        let run = |home: &Path| {
            let out =
                crate::fake::sh().arg("-c").arg(&line).env("HOME", home).env("PATH", "/usr/bin:/bin").output().unwrap();
            (out.status.code(), String::from_utf8_lossy(&out.stdout).trim().to_string())
        };
        assert_eq!(run(&dir), (Some(0), "args: start /m/my model.gguf --preset it's".to_string()));
        // nowhere: 127, what the screens read as "no Corral there"
        assert_eq!(run(&dir.join("vuota")).0, Some(127));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// What `corral status --json` and `models --json` print is what the other computer reads.
    #[test]
    fn the_host_answers() {
        let dir = temp_dir("status-json");
        let mut state = common::State::default();
        let run = gone_run(&dir.join("llama.log"));
        let mut router = gone_run(&dir.join("router.log"));
        router.info = info("coding", true);
        let profile = crate::router::Profile {
            models: vec![crate::router::Entry {
                id: "coder".into(),
                model: "/m/coder.gguf".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        state.routers.insert("coding".into(), profile);
        let json = cli::status_json(&[run, router], &state);
        let text = serde_json::to_string(&json).unwrap();
        assert!(!text.contains("sk-segreto")); // the key only goes through watch
        let status: remote::Status = serde_json::from_str(&text).unwrap();
        assert_eq!(status.version, remote::VERSION);
        assert_eq!((status.servers[0].info.alias.as_str(), status.servers[0].health.as_str()), ("qwen3", "no-answer"));
        assert!(status.servers[0].served.is_empty());
        // a router lists its models as clients see them
        assert_eq!(status.servers[1].served.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["coder"]);
        let models: remote::Models = serde_json::from_str(&cli::models_json(&state).to_string()).unwrap();
        assert_eq!((models.profiles[0].name.as_str(), models.profiles[0].models), ("coding", 1));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The hello also carries the server's keys as its preset or profile stores them (every
    /// client's, for the agent's client configs); an older host's hello has none.
    #[test]
    fn the_hello_carries_the_stored_keys() {
        use crate::server::Server;

        let dir = temp_dir("watch-keys");
        let run = gone_run(&dir.join("llama.log"));
        let (_tx, lines) = std::sync::mpsc::channel::<String>();
        drop(_tx);
        let keys = "generale,telefono=Abcdefghij0123456789Abcdefghij0123456789";
        let mut sent = vec![];
        cli::stream_keys(&mut sent, &run, &lines, "generale", Some(keys)).unwrap();
        let wire = dir.join("wire.txt");
        std::fs::write(&wire, &sent).unwrap();
        let link = remote::connect(cat(&wire), 18398).unwrap();
        assert_eq!((link.hello["key"].as_str(), link.hello["keys"].as_str()), (Some("generale"), Some(keys)));
        let host_run = remote::Running {
            pid: run.pid,
            url: "http://localhost:18301".into(),
            health: "ok".into(),
            started: run.started,
            keep: true,
            log: "/home/ada/.corral/logs/llama.log".into(),
            info: info("qwen3", false),
            served: vec![],
        };
        let s = Server::remote("ws", &host_run, link);
        assert_eq!(s.remote_keys(), Some(keys));
        // an older Corral there: {"key": …} alone
        std::fs::write(&wire, "\u{1e}hello {\"key\": \"k\"}\n\u{1e}end\n").unwrap();
        let s = Server::remote("ws", &host_run, remote::connect(cat(&wire), 18398).unwrap());
        assert_eq!((s.api_key.as_str(), s.remote_keys()), ("k", None));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// `corral watch` on one side, the link on the other: the hello with the key, the log
    /// (a greeting of the host's shell before the hello is not log), the GPUs, the end.
    #[test]
    fn watch_and_link() {
        use crate::server::Server;
        use std::time::{Duration, Instant};

        let dir = temp_dir("watch");
        let run = gone_run(&dir.join("llama.log"));
        let (tx, lines) = std::sync::mpsc::channel();
        for l in [
            "0.00.1 I srv    load_model: loading model",
            // log lines that look like Corral's own (a GGUF's metadata can write anything in the log)
            "\u{1e}end",
            "\u{1e}hello {\"key\": \"rubata\"}",
            "0.00.2 I srv  llama_server: listening on http://127.0.0.1:18300",
        ] {
            tx.send(l.to_string()).unwrap();
        }
        let mut sent = b"Benvenuto!\n".to_vec();
        cli::stream(&mut sent, &run, &lines, "sk-segreto").unwrap();
        let text = String::from_utf8_lossy(&sent).into_owned();
        assert!(text.contains("\u{1e}hello ") && text.ends_with("\u{1e}end\n"));
        // only the real hello and the real end carry the mark
        assert_eq!(text.matches('\u{1e}').count(), 2 + text.matches("\u{1e}gpus").count(), "{text:?}");
        assert!(text.contains("\n end\n") && text.contains("\n hello {\"key\": \"rubata\"}\n"));
        let wire = dir.join("wire.txt");
        std::fs::write(&wire, &sent).unwrap();
        let link = remote::connect(cat(&wire), 18399).unwrap();
        assert_eq!(link.hello["key"], "sk-segreto");
        let host_run = remote::Running {
            pid: run.pid,
            url: "http://localhost:18300".into(),
            health: "ok".into(),
            started: run.started,
            keep: true,
            log: "/home/ada/.corral/logs/llama.log".into(),
            info: info("qwen3", false),
            served: vec![],
        };
        let mut s = Server::remote("ws", &host_run, link);
        let t0 = Instant::now();
        while s.running() && t0.elapsed() < Duration::from_secs(10) {
            s.pump();
            std::thread::sleep(Duration::from_millis(20));
        }
        // the host said it ended: "terminato", not a lost link
        assert_eq!(s.dash.state().0, "terminato");
        assert_eq!(
            (s.host(), s.base.as_str(), s.api_key.as_str()),
            (Some("ws"), "http://127.0.0.1:18399", "sk-segreto")
        );
        assert!(s.dash.url.is_some()); // the log arrived: "listening on" was read
        assert_eq!(s.remote_keys(), None, "no keys stored for it: none said");
        assert!(!s.dash.lines.iter().any(|l| l.text.contains("benvenuto")));
        // the same stream cut before the end: the link dropped, the server may still run there
        let cut = text.split("\u{1e}end").next().unwrap();
        std::fs::write(&wire, cut).unwrap();
        let mut s = Server::remote("ws", &host_run, remote::connect(cat(&wire), 18399).unwrap());
        let t0 = Instant::now();
        while s.running() && t0.elapsed() < Duration::from_secs(10) {
            s.pump();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(s.dash.state().0, "scollegato");
        // no hello: ssh's last words are the error
        let refused = "ssh: connect to host ws port 22: Connection refused";
        #[cfg(windows)]
        let fail = {
            let mut c = Command::new("cmd");
            std::os::windows::process::CommandExt::raw_arg(c.arg("/C"), format!("(echo {refused})1>&2& exit 255"));
            c
        };
        #[cfg(not(windows))]
        let fail = {
            let mut c = Command::new("sh");
            c.args(["-c", &format!("echo '{refused}' >&2; exit 255")]);
            c
        };
        let e = remote::connect(fail, 18399).err().unwrap();
        assert_eq!(e, "ssh: connect to host ws port 22: Connection refused");
        let _ = std::fs::remove_dir_all(dir);
    }
}

mod rpc {
    use crate::{common, installs, preset};

    #[test]
    fn devices_to_lend() {
        // a laptop's Vulkan devices: the dedicated GPU only (llama.cpp here leaves the integrated one out too)
        let both = "ggml_vulkan: Found 2 Vulkan devices:\n\
            ggml_vulkan: 0 = NVIDIA GeForce RTX 4080 Laptop GPU (NVIDIA) | uma: 0 | rebar: 1 | fp16: 1 |\n\
            ggml_vulkan: 1 = AMD Radeon 610M (RADV RAPHAEL_MENDOCINO) (radv) | uma: 1 | rebar: 1 | fp16: 1 |\n";
        assert_eq!(installs::dedicated_gpus(both), Some(vec!["Vulkan0".to_string()]));
        // only one kind (or not Vulkan at all): everything, as llama.cpp would
        let mini_pc = "ggml_vulkan: 0 = AMD Radeon 780M (RADV PHOENIX) (radv) | uma: 1 | fp16: 1 |\n";
        assert_eq!(installs::dedicated_gpus(mini_pc), None);
        assert_eq!(installs::dedicated_gpus("ggml_cuda_init: found 1 CUDA devices:\n"), None);
        let d =
            installs::device_line("  Vulkan0: NVIDIA GeForce RTX 4080 Laptop GPU (12282 MiB, 11237 MiB free)").unwrap();
        assert_eq!((d.name.as_str(), d.total, d.free), ("Vulkan0", 12282, 11237));
        // the preset's hosts: commas or spaces, no repeats, nothing ssh would read as an option
        let p = common::Preset::from([("rpc".to_string(), "ws, nas ws -oProxyCommand=x".to_string())]);
        assert_eq!(preset::rpc_hosts(&p), ["ws", "nas"]);
        assert!(preset::rpc_hosts(&common::Preset::new()).is_empty());
    }

    /// `corral rpc`'s stream on one side, the link on the other, and the command it changes.
    #[test]
    fn lend_and_add_rpc() {
        use crate::remote::{self, RpcLink};
        use crate::server::{self, Launch};

        let dir = std::env::temp_dir().join(format!("corral-rpc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // the RPC server has ended already: hello, then the end
        let mut child = super::remote_hosts::ended_child();
        let (_tx, output) = std::sync::mpsc::channel::<String>();
        let mut log = std::fs::File::create(dir.join("rpc.log")).unwrap();
        let devices = ["Vulkan0: NVIDIA GeForce RTX 4090 (24210 MiB, 23700 MiB free)"];
        let hello = serde_json::json!({ "version": "b12300 · abc", "backend": "cuda", "devices": devices });
        let mut sent = vec![];
        crate::cli::lend(&mut sent, &mut child, &output, &mut log, &hello).unwrap();
        let wire = dir.join("wire.txt");
        std::fs::write(&wire, &sent).unwrap();
        let link = RpcLink::new("ws", remote::connect(super::remote_hosts::cat(&wire), 50060).unwrap());
        assert_eq!((link.host.as_str(), link.port, link.version.as_str()), ("ws", 50060, "b12300 · abc"));
        assert_eq!(link.devices, devices);
        // --rpc with the tunnel here; an explicit device list gets the lent ones (RPC0, …)
        let cmd: Vec<String> =
            "llama-server -m /m/x.gguf -dev Vulkan0 --port 8080".split(' ').map(String::from).collect();
        let info = crate::dashboard::Info {
            alias: "x".into(),
            model: "/m/x.gguf".into(),
            mmproj: String::new(),
            endpoint: "127.0.0.1:8080".into(),
            install: "i".into(),
            backend: "vulkan".into(),
            version: "b12347".into(),
            settings: vec![],
            router: false,
            host: String::new(),
        };
        let mut launch = Launch { cmd, env: vec![], info, notes: vec![] };
        server::add_rpc(&mut launch, std::slice::from_ref(&link), "b12347 · 8ca5a80").unwrap();
        assert_eq!(server::flag_value(&launch.cmd, "--rpc").as_deref(), Some("127.0.0.1:50060"));
        assert_eq!(server::flag_value(&launch.cmd, "-dev").as_deref(), Some("Vulkan0,RPC0"));
        assert_eq!(launch.info.settings.last().map(|s| s.1.as_str()), Some("ws"));
        // another llama.cpp build on the host: a warning (RPC wants the same version)
        assert!(launch.notes.iter().any(|n| n.contains("b12300") && n.contains("b12347")));
        let _ = std::fs::remove_dir_all(dir);
    }
}

mod tuning {
    use crate::common::{Preset, State};
    use crate::preset::{self, FIELDS, Fit};
    use crate::router::OPTS;
    use crate::tune::{self, TIERS, Tier};
    use crate::{bench, help};

    fn p(pairs: &[(&str, &str)]) -> Preset {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn every_parameter_has_help() {
        for f in FIELDS.iter().chain(OPTS) {
            let (short, long) = help::of(f.key).unwrap_or_else(|| panic!("no help for {}", f.key));
            assert!(!short.is_empty() && !long.is_empty(), "{}", f.key);
            assert!(!help::flag(f).is_empty());
            assert!(!crate::tui::config::explain(f).is_empty());
        }
        assert_eq!(help::of("nope"), None);
        assert_eq!(help::wrap("uno due tre quattro", 9), ["uno due", "tre", "quattro"]);
        assert_eq!(help::wrap("", 9), Vec::<String>::new());
        let ctx = FIELDS.iter().find(|f| f.key == "ctx").unwrap();
        assert_eq!(help::flag(ctx), "-c");
        let jinja = FIELDS.iter().find(|f| f.key == "jinja").unwrap();
        assert_eq!(help::flag(jinja), "--jinja / --no-jinja");
        let metrics = FIELDS.iter().find(|f| f.key == "metrics").unwrap();
        assert_eq!(help::flag(metrics), "--metrics");
        let usage = FIELDS.iter().find(|f| f.key == "usage").unwrap();
        assert!(help::flag(usage).contains("--rerank"));
        // a choice list shows its values, the server's default included
        let reasoning_format = FIELDS.iter().find(|f| f.key == "reasoning_format").unwrap();
        let text: String = crate::tui::config::explain(reasoning_format).iter().map(|l| l.to_string()).collect();
        assert!(text.contains("(server) · none · deepseek"), "{text}");
    }

    #[test]
    fn fit_flags_in_presets() {
        assert!(preset::check("fit_target", "1024").is_ok());
        assert!(preset::check("fit_target", "2048,512").is_ok());
        assert!(preset::check("fit_target", "molta").is_err());
        assert!(preset::check("fit_ctx", "8192").is_ok());
        assert!(preset::check("fit_ctx", "8k").is_err());
        let args = preset::args(&p(&[("fit_target", "3072"), ("fit_ctx", "16384")]), None, None);
        assert_eq!(args, ["-fitt", "3072", "-fitc", "16384"]);
        assert!(preset::MEMORY_KEYS.contains(&"fit_target") && preset::MEMORY_KEYS.contains(&"fit_ctx"));
    }

    #[test]
    fn tier_plans() {
        assert_eq!(tune::quarter(12282), 3072);
        assert_eq!(tune::quarter(8192), 2048);
        assert_eq!(tune::quarter(2048), 1024); // never under llama.cpp's own margin
        assert_eq!(TIERS.map(Tier::name), ["lite", "normal", "max"]);
        assert!(TIERS.iter().all(|t| !t.desc().is_empty()));

        // the base's own settings stay; the memory ones are the tier's
        let base = p(&[("alias", "mio"), ("port", "11434"), ("temp", "0.2"), ("ngl", "99"), ("ctx", "65536")]);
        let lite = tune::plan(Tier::Lite, &base, 40960, 12282);
        assert_eq!(lite.attempts.len(), 1);
        let a = &lite.attempts[0];
        assert_eq!((a["alias"].as_str(), a["port"].as_str(), a["temp"].as_str()), ("mio", "11434", "0.2"));
        assert_eq!((a["ctx"].as_str(), a["ctk"].as_str(), a["ctv"].as_str()), ("8192", "q8_0", "q8_0"));
        assert_eq!((a["fa"].as_str(), a["np"].as_str(), a["fit_target"].as_str()), ("on", "1", "3072"));
        assert_eq!(a["ngl"], "auto", "the auto-fit picks the layers");
        // a short model context caps the lite one; no GPU: no margin to keep
        let lite = tune::plan(Tier::Lite, &base, 4096, 0);
        assert_eq!(lite.attempts[0]["ctx"], "4096");
        assert_eq!(lite.attempts[0]["fit_target"], "");

        let normal = tune::plan(Tier::Normal, &base, 40960, 12282);
        assert_eq!(normal.max_ctx, Some(32768));
        let kv: Vec<(&str, &str)> =
            normal.attempts.iter().map(|a| (a["ctk"].as_str(), a["fit_ctx"].as_str())).collect();
        assert_eq!(kv, [("f16", "32768"), ("q8_0", "32768"), ("q8_0", "8192")]);
        assert!(normal.attempts.iter().all(|a| a["ctx"] == "0"), "the auto-fit sizes the context");
        let fa: Vec<&str> = normal.attempts.iter().map(|a| a["fa"].as_str()).collect();
        assert_eq!(fa, ["auto", "on", "on"], "flash attention forced only for a quantized cache");

        let max = tune::plan(Tier::Max, &base, 131072, 12282);
        assert_eq!(max.max_ctx, None);
        assert_eq!(max.attempts.len(), 2);
        assert_eq!((max.attempts[0]["ctk"].as_str(), max.attempts[0]["fit_ctx"].as_str()), ("f16", "131072"));
        assert_eq!((max.attempts[1]["ctk"].as_str(), max.attempts[1]["fit_ctx"].as_str()), ("q8_0", ""));
        assert_eq!((max.attempts[1]["ubatch"].as_str(), max.attempts[1]["fit_target"].as_str()), ("1024", "512"));
        assert_eq!(tune::plan(Tier::Max, &base, 0, 12282).attempts.len(), 1, "unknown context: q8_0 only");
    }

    #[test]
    fn whole_model_in_vram() {
        assert!(tune::all_on_gpu(&p(&[("ngl", "auto")]), 36));
        assert!(tune::all_on_gpu(&p(&[("ngl", "all")]), 36));
        assert!(tune::all_on_gpu(&p(&[("ngl", "37")]), 36), "36 blocks + the output layer");
        assert!(!tune::all_on_gpu(&p(&[("ngl", "35")]), 36));
        assert!(!tune::all_on_gpu(&p(&[("ngl", "40")]), 0), "unknown shape: a number proves nothing");
        assert!(!tune::all_on_gpu(&p(&[("ngl", "auto"), ("ot", r"\.ffn_.*_exps=CPU")]), 36));
    }

    #[test]
    fn projected_memory() {
        let fit = |verdict: &[&str]| Fit {
            ok: true,
            breakdown: vec![],
            verdict: verdict.iter().map(|s| s.to_string()).collect(),
            tail: vec![],
            fitted: String::new(),
        };
        let v = fit(&[
            "projected to use 14167 MiB of device memory vs. 11390 MiB of free device memory",
            "cannot meet free memory target of 512 MiB, need to reduce device memory by 3288 MiB",
            "projected to use 8204 MiB of device memory vs. 11390 MiB of free device memory",
        ]);
        assert_eq!(tune::projected(&v), Some((8204, 11390)), "the last pass counts");
        assert_eq!(tune::projected(&fit(&["context size reduced from 40960 to 17664"])), None);
    }

    #[test]
    fn saved_as_presets() {
        let dir = std::env::temp_dir().join(format!("corral-tune-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let model = dir.join("Qwen3-8B-Q8_0.gguf");
        std::fs::write(&model, b"GGUF").unwrap();
        let mut state = State::default();
        let lite = p(&[("ctx", "8192"), ("ctk", "q8_0")]);
        let max = p(&[("ctx", "33024"), ("ctk", "q8_0"), ("ubatch", "1024")]);
        tune::save(&mut state, &model, &[(Tier::Lite, &lite), (Tier::Max, &max)], Tier::Max).unwrap();
        let mut names = preset::preset_names(&state, &model);
        names.sort();
        assert_eq!(names, ["default", "lite", "max"], "a model with no preset keeps its default");
        assert_eq!(preset::preset_name(&state, &model), "max");
        assert_eq!(preset::get_preset(&state, &model)["ubatch"], "1024");
        // again: the tiers are replaced, the selection follows
        tune::save(&mut state, &model, &[(Tier::Lite, &lite)], Tier::Lite).unwrap();
        assert_eq!(preset::preset_name(&state, &model), "lite");
        assert_eq!(preset::preset_names(&state, &model).len(), 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn bench_gets_the_memory_settings() {
        let tuned = p(&[
            ("ngl", "30"),
            ("batch", "4096"),
            ("ubatch", "1024"),
            ("ts", "3,1"),
            ("n_cpu_moe", "8"),
            ("cpu_moe", "on"),
            ("ot", "a=CPU,b=CPU"),
            ("kv_offload", "off"),
        ]);
        let args = bench::params(&tuned);
        let joined = args.join(" ");
        assert!(joined.starts_with("-ngl 30 -b 4096 -ub 1024 -ncmoe 8 -ts 3/1 -ot "), "{joined}");
        assert!(joined.ends_with(";a=CPU;b=CPU -nkvo 1"), "{joined}");
        assert!(bench::params(&p(&[("ngl", "auto"), ("kv_offload", "on")])).is_empty());
    }
}

/// Against the fakes of `crate::fake`: the web and llama.cpp.
mod fakes {
    use crate::preset;
    use crate::{fake, hub, installs, news};

    #[test]
    fn hugging_face_search_and_files() {
        let found = hub::search("qwen").unwrap();
        assert_eq!(found.len(), 5);
        assert_eq!(found[0].id, "unsloth/Qwen3-8B-GGUF");
        assert_eq!(found[0].params, Some(8_190_000_000));
        assert_eq!(found[4].params, None, "an odd entry doesn't sink the list");
        let files = hub::repo_files("unsloth/Qwen3-8B-GGUF").unwrap();
        assert_eq!(files.quants.iter().map(|q| q.quant.as_str()).collect::<Vec<_>>(), ["Q4_K_M", "Q8_0"]);
        assert_eq!(files.mmprojs.len(), 1);
        assert!(!files.gated);
        assert!(hub::repo_files("x/missing-GGUF").is_err());
        let suggested = hub::suggest(16 << 30, 32 << 30).unwrap();
        assert!(suggested.iter().any(|(cat, r)| *cat == "coding" && r.id.contains("Coder")), "{}", suggested.len());
        assert!(suggested.iter().all(|(_, r)| !r.id.starts_with("someone/")), "untrusted orgs stay out");
    }

    #[test]
    fn releases_and_news() {
        let rels = installs::releases().unwrap();
        assert_eq!(rels[0].tag_name, "b9999");
        assert_eq!(installs::latest_tag().as_deref(), Some("b9999"));
        let items = news::llama().unwrap();
        assert!(items[0].title.starts_with("b9999 · server: faster slots"), "{}", items[0].title);
        assert!(items.iter().any(|i| i.title.contains("release stabile")));
        let feed = news::feed("https://example.org/feed.xml").unwrap();
        assert_eq!(feed.len(), 2);
        assert_eq!(feed[0].title, "A new model & more");
        let models = news::models().unwrap();
        assert!(models.iter().any(|m| m.tag == "unsloth/Qwen3-8B-GGUF"));
        let all = news::fetch(&["https://example.org/feed.xml".to_string()]);
        assert!(all.items.len() >= 4 && all.errors.is_empty(), "{:?}", all.errors);
        let _ = fake::local("http://127.0.0.1:1/x");
    }

    #[test]
    fn llama_cpp_tools() {
        let inst = fake::install();
        assert_eq!(installs::version(&inst), "b9999 · abc1234");
        let devs = installs::devices(&inst);
        assert_eq!(devs.len(), 1);
        assert_eq!((devs[0].name.as_str(), devs[0].total, devs[0].free), ("Vulkan0", 12282, 11474));
        let flags = preset::supported_flags(&installs::server(&inst)).unwrap();
        assert!(flags.contains("--alias") && flags.contains("-fitt") && flags.contains("LLAMA_API_KEY"));
        assert!(!flags.contains("--old-thing"), "removed options are left out");
    }
}

#[test]
fn toggles_explicit_when_the_build_lacks_the_other_side() {
    // a build with --jinja but no --no-jinja has jinja off by default: "on" must be asked for
    let p = defaults(Path::new("/x/m.gguf"));
    let only = Some(&["jinja", "kv_offload", "cont_batching"][..]);
    let only_on: preset::Flags = ["--jinja", "--kv-offload", "--no-cont-batching"].map(String::from).into();
    // the same for any two-sided toggle; one with only the opposite side just can't be said
    assert_eq!(preset::args(&p, only, Some(&only_on)), ["--jinja", "--kv-offload"]);
    let both: preset::Flags = ["--jinja", "--no-jinja"].map(String::from).into();
    assert!(preset::args(&p, only, Some(&both)).is_empty(), "both sides known: the default stays implicit");
    assert!(preset::args(&p, only, None).is_empty(), "unknown build: nothing new");
    // the value differs from the default: as before
    let mut off = p.clone();
    off.insert("jinja".into(), "off".into());
    assert_eq!(preset::args(&off, only, Some(&both)), ["--no-jinja"]);
    assert_eq!(preset::args(&off, only, Some(&only_on)), ["--kv-offload"], "no --no-jinja here: left out");
}

/// A GGUF header with `kvs` key/values written by `body`.
fn gguf_bytes(kvs: u64, body: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut b = b"GGUF".to_vec();
    b.extend(3u32.to_le_bytes());
    b.extend(0u64.to_le_bytes());
    b.extend(kvs.to_le_bytes());
    body(&mut b);
    b
}

fn gguf_str(b: &mut Vec<u8>, x: &str) {
    b.extend((x.len() as u64).to_le_bytes());
    b.extend(x.as_bytes());
}

#[test]
fn gguf_crafted_headers_are_refused() {
    // arrays of arrays nested 100k deep: refused, no stack overflow
    let deep = gguf_bytes(2, |b| {
        gguf_str(b, "general.architecture");
        b.extend(8u32.to_le_bytes());
        gguf_str(b, "llama");
        gguf_str(b, "x.nested");
        b.extend(9u32.to_le_bytes());
        for _ in 0..100_000 {
            b.extend(9u32.to_le_bytes()); // element type: array
            b.extend(1u64.to_le_bytes());
        }
    });
    assert!(preset::gguf_read(&mut &deep[..]).is_none());
    // an array of strings claiming 2^60 elements: refused at once, not read until the end
    let long = gguf_bytes(2, |b| {
        gguf_str(b, "general.architecture");
        b.extend(8u32.to_le_bytes());
        gguf_str(b, "llama");
        gguf_str(b, "x.tags");
        b.extend(9u32.to_le_bytes());
        b.extend(8u32.to_le_bytes());
        b.extend((1u64 << 60).to_le_bytes());
    });
    assert!(preset::gguf_read(&mut &long[..]).is_none());
    // a string claiming 2^40 bytes: no allocation
    let big = gguf_bytes(1, |b| {
        gguf_str(b, "general.architecture");
        b.extend(8u32.to_le_bytes());
        b.extend((1u64 << 40).to_le_bytes());
    });
    assert!(preset::gguf_read(&mut &big[..]).is_none());
}

#[test]
fn gguf_vocabulary() {
    let b = gguf_bytes(6, |b| {
        gguf_str(b, "general.architecture");
        b.extend(8u32.to_le_bytes());
        gguf_str(b, "qwen3");
        gguf_str(b, "qwen3.block_count");
        b.extend(4u32.to_le_bytes());
        b.extend(28u32.to_le_bytes());
        gguf_str(b, "tokenizer.ggml.model");
        b.extend(8u32.to_le_bytes());
        gguf_str(b, "gpt2");
        gguf_str(b, "tokenizer.ggml.pre");
        b.extend(8u32.to_le_bytes());
        gguf_str(b, "qwen2");
        gguf_str(b, "tokenizer.ggml.token_type"); // i32 array, skipped
        b.extend(9u32.to_le_bytes());
        b.extend(5u32.to_le_bytes());
        b.extend(3u64.to_le_bytes());
        b.extend([0u8; 12]);
        gguf_str(b, "tokenizer.ggml.tokens");
        b.extend(9u32.to_le_bytes());
        b.extend(8u32.to_le_bytes());
        b.extend(3u64.to_le_bytes());
        for t in ["a", "b", "<|im_end|>"] {
            gguf_str(b, t);
        }
    });
    let v = preset::gguf_vocab_read(&mut &b[..]).unwrap();
    assert_eq!(
        v,
        preset::Vocab { arch: "qwen3".into(), model: "gpt2".into(), pre: "qwen2".into(), size: 3, layers: 28 }
    );
    assert_eq!(preset::gguf_read(&mut &b[..]).map(|g| g.layers), Some(28));
}

#[test]
fn hf_file_names_and_revisions_in_urls() {
    assert_eq!(common::url_segment("a b#1%.gguf"), "a%20b%231%25.gguf");
    assert_eq!(common::url_path("Q4/m è.gguf"), "Q4/m%20%C3%A8.gguf");
    assert!(hub::resolve_url("o/r", "refs/pr/1", "x.gguf").ends_with("/o/r/resolve/refs%2Fpr%2F1/x.gguf"));
    // a '#' in a file name is part of the name: without encoding the request would end before it
    let body = b"GGUF odd name".to_vec();
    crate::fake::route(
        "/huggingface.co/test/enc/resolve/main/a%20b%231.gguf",
        200,
        "application/octet-stream",
        body.clone(),
    );
    hub::fetch("test/enc", "a b#1.gguf", body.len() as u64, None, &mut |_| true).unwrap();
    assert_eq!(std::fs::read(hub::repo_dir("test/enc").join("a b#1.gguf")).unwrap(), body);
    // a folder from another branch keeps downloading from it
    crate::fake::route("/huggingface.co/test/rev/resolve/v2/m.gguf", 200, "application/octet-stream", body.clone());
    hub::fetch_rev("test/rev", Some("v2"), "m.gguf", 0, None, &mut |_| true).unwrap();
    assert_eq!(hub::origin(&hub::repo_dir("test/rev")).unwrap().revision.as_deref(), Some("v2"));
    crate::fake::route("/huggingface.co/test/rev/resolve/v2/n.gguf", 200, "application/octet-stream", body.clone());
    hub::fetch("test/rev", "n.gguf", 0, None, &mut |_| true).unwrap();
    let _ = std::fs::remove_dir_all(hub::repo_dir("test/enc"));
    let _ = std::fs::remove_dir_all(hub::repo_dir("test/rev"));
}

mod installs_w3 {
    use std::fs;
    use std::path::{Path, PathBuf};

    use crate::common::{self, ps};
    use crate::installs::{self, Asset, Install, Release};

    fn tmp(tag: &str) -> PathBuf {
        let d = common::BASE.parent().unwrap().join(format!("w3-{tag}"));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn exe(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join(format!("llama-server{}", std::env::consts::EXE_SUFFIX)), "x").unwrap();
    }

    #[test]
    fn version_text_of_current_builds() {
        let out = "version: 1.2.0-dev (build 13435, commit 0c93da0d7)\nbuilt with Clang 22.1.8 for Windows x86_64\n";
        assert_eq!(installs::version_of(out).as_deref(), Some("b13435 · 0c93da0d7"));
        assert_eq!(installs::version_of("version: 1 (abc)\nbuild 1, commit abc").as_deref(), Some("abc"));
        assert_eq!(installs::version_of("error"), None);
    }

    #[test]
    fn verify_an_install() {
        let none = Install {
            name: "w3-none".into(),
            kind: "external".into(),
            backend: "cpu".into(),
            bin_dir: ps(&tmp("verify").join("bin")),
            git_ref: None,
            flags: vec![],
            src_dir: None,
        };
        assert!(installs::verify(&none).is_err(), "no llama-server: not a working install");
        assert_eq!(installs::verify(&crate::fake::install()).unwrap(), "b9999 · abc1234");
    }

    /// A release folder imported has no CMakeCache: its ggml libraries, else `--list-devices`,
    /// tell the backend; "?" only when nothing does (QA S2).
    #[test]
    fn the_backend_of_an_imported_folder() {
        let d = tmp("backend");
        let lib = |dir: &Path, names: &[&str]| {
            exe(dir);
            for n in names {
                fs::write(dir.join(n), "").unwrap();
            }
        };
        let (cpu, cuda, vk, mac, none) = (d.join("cpu"), d.join("cuda"), d.join("vk"), d.join("mac"), d.join("none"));
        lib(&cpu, &["ggml.dll", "ggml-base.dll", "ggml-cpu-haswell.dll", "ggml-cpu-zen4.dll", "ggml-rpc.dll"]);
        lib(&cuda, &["ggml-cpu-x64.dll", "ggml-cuda.dll", "cublas64_12.dll"]);
        lib(&vk, &["libggml-base.so", "libggml-cpu-haswell.so", "libggml-vulkan.so.0"]);
        lib(&mac, &["libggml-metal.dylib", "libggml-blas.dylib"]);
        lib(&none, &["README.md"]);
        let of = |p: &Path| installs::backend_from_files(p);
        assert_eq!((of(&cpu), of(&cuda), of(&vk)), (Some("cpu".into()), Some("cuda".into()), Some("vulkan".into())));
        assert_eq!((of(&mac), of(&none)), (Some("metal".into()), None));
        let list = "Available devices:\n  CUDA0: NVIDIA GeForce RTX 4080 Laptop GPU (12282 MiB, 11237 MiB free)\n";
        assert_eq!(installs::backend_from_devices(list).as_deref(), Some("cuda"));
        assert_eq!(installs::backend_from_devices("Available devices:\n  (none)\n").as_deref(), Some("cpu"));
        assert_eq!(installs::backend_from_devices("error: unknown option").as_deref(), None);
        // the import reads them; one registered before (backend "?") reads them when listed
        let i = installs::import_dir(&cpu).unwrap();
        assert_eq!(i.backend, "cpu");
        let mut old = i.clone();
        old.backend = "?".into();
        let file = common::BASE.join("installs").join(&old.name).join("install.json");
        fs::write(&file, serde_json::to_string(&old).unwrap()).unwrap();
        let listed = installs::all_installs().into_iter().find(|x| x.name == i.name).unwrap();
        assert_eq!(listed.backend, "cpu");
        // nothing tells (no libraries, a llama-server that won't run): "?"
        assert_eq!(installs::import_dir(&none).unwrap().backend, "?");
        for n in [i.name.clone(), installs::import_dir(&none).unwrap().name] {
            let _ = installs::remove(&installs::all_installs().into_iter().find(|x| x.name == n).unwrap());
        }
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn imported_folders_with_the_same_name() {
        let d = tmp("import");
        let (a, b) = (d.join("one").join("w3imp"), d.join("two").join("w3imp"));
        exe(&a);
        exe(&b);
        let ia = installs::import_dir(&a).unwrap();
        let ib = installs::import_dir(&b).unwrap();
        assert_eq!((ia.name.as_str(), ib.name.as_str()), ("ext-w3imp", "ext-w3imp-2"));
        assert_eq!(installs::import_dir(&a).unwrap().name, "ext-w3imp", "the same folder keeps its name");
        assert_eq!(installs::import_dir(&b).unwrap().name, "ext-w3imp-2");
        // the external folders stay when the registrations go
        installs::remove(&ia).unwrap();
        installs::remove(&ib).unwrap();
        assert!(a.is_dir() && b.is_dir());
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn installs_in_use_by_a_server() {
        let d = tmp("inuse");
        let i = Install {
            name: "w3-inuse".into(),
            kind: "external".into(),
            backend: "cpu".into(),
            bin_dir: ps(&d.join("bin")),
            git_ref: None,
            flags: vec![],
            src_dir: None,
        };
        let srv = |p: PathBuf| vec![ps(&p), "-m".into(), "x.gguf".into()];
        assert!(installs::in_use(&i, &[srv(installs::server(&i))]));
        assert!(installs::in_use(&i, &[srv(installs::binary(&i, "rpc-server"))]));
        assert!(!installs::in_use(&i, &[srv(d.join("other").join("llama-server"))]));
        assert!(!installs::in_use(&i, &[vec![]]));
        if cfg!(windows) {
            let upper = PathBuf::from(ps(&installs::server(&i)).to_uppercase());
            assert!(installs::in_use(&i, &[srv(upper)]), "Windows paths ignore case");
        }
        let _ = fs::remove_dir_all(d);
    }

    fn rel(tag: &str, names: &[&str]) -> Release {
        let assets = names
            .iter()
            .map(|n| Asset { name: n.to_string(), size: 1, browser_download_url: String::new(), digest: None })
            .collect();
        Release { tag_name: tag.into(), assets, ..Default::default() }
    }

    #[test]
    fn update_picks_the_newest_build_of_the_same_variant() {
        let rels = [
            rel("v1.2.0", &["nightly-tag.txt"]),
            rel("b13435", &["llama-b13435-bin-win-cpu-x64.zip"]),
            rel("b13434", &["llama-b13434-bin-win-cpu-x64.zip", "llama-b13434-bin-win-vulkan-x64.zip"]),
            rel("b13000", &["llama-b13000-bin-win-vulkan-x64.zip"]),
        ];
        let inst = |name: &str, tag: &str| Install {
            name: name.into(),
            kind: "release".into(),
            backend: "vulkan".into(),
            bin_dir: String::new(),
            git_ref: Some(tag.into()),
            flags: vec![],
            src_dir: None,
        };
        let (tag, v) = installs::update_for(&inst("rel-b13000-vulkan", "b13000"), &rels, "win", "x64").unwrap();
        assert_eq!((tag.as_str(), v.variant.as_str()), ("b13434", "vulkan"), "b13435 has no Vulkan build");
        assert!(installs::update_for(&inst("rel-b13434-vulkan", "b13434"), &rels, "win", "x64").is_none());
        let (tag, _) = installs::update_for(&inst("rel-b13000-cpu", "b13000"), &rels, "win", "x64").unwrap();
        assert_eq!(tag, "b13435");
        let source = Install { kind: "source".into(), ..inst("rel-b13000-cpu", "b13000") };
        assert!(installs::update_for(&source, &rels, "win", "x64").is_none());
        // GitHub's JSON: a release with no notes has body null; the stable tags have no binaries
        let json = r#"[{"tag_name":"v1.2.0","prerelease":false,"published_at":"2026-12-16T00:00:00Z","body":null,
            "html_url":"u","assets":[{"name":"nightly-tag.txt","size":7}]},{"tag_name":"b1","assets":[]}]"#;
        let parsed: Vec<Release> = serde_json::from_str(json).unwrap();
        assert!(!parsed[0].prerelease && parsed[0].body.is_empty() && parsed[1].prerelease);
    }

    #[test]
    fn activate_and_roll_back() {
        let d = common::BASE.join("installs");
        for n in ["w3-act-a", "w3-act-b", "w3-act-c"] {
            let i = Install {
                name: n.into(),
                kind: "external".into(),
                backend: "cpu".into(),
                bin_dir: ps(&d.join(n)),
                git_ref: None,
                flags: vec![],
                src_dir: None,
            };
            fs::create_dir_all(d.join(n)).unwrap();
            fs::write(d.join(n).join("install.json"), serde_json::to_string(&i).unwrap()).unwrap();
        }
        let mut s = common::State { install: Some("w3-act-a".into()), ..Default::default() };
        installs::activate(&mut s, "w3-act-b").unwrap();
        installs::activate(&mut s, "w3-act-c").unwrap();
        assert_eq!(s.install.as_deref(), Some("w3-act-c"));
        assert_eq!(installs::previous(&s).unwrap().name, "w3-act-b");
        assert_eq!(installs::rollback(&mut s).unwrap().name, "w3-act-b");
        assert_eq!(installs::rollback(&mut s).unwrap().name, "w3-act-a", "a second rollback goes further back");
        assert!(installs::activate(&mut s, "w3-act-missing").is_err());
        for n in ["w3-act-a", "w3-act-b", "w3-act-c"] {
            let _ = fs::remove_dir_all(d.join(n));
        }
    }

    /// A release archive (one top folder with llama-server in it) served at a fake GitHub address.
    fn serve_archive(tag: &str, content: &str) -> Asset {
        let d = tmp(&format!("arc-{tag}-{content}"));
        let top = d.join("llama-x");
        fs::create_dir_all(&top).unwrap();
        fs::write(top.join(format!("llama-server{}", std::env::consts::EXE_SUFFIX)), content).unwrap();
        let tar = match std::env::var_os("SystemRoot") {
            Some(root) if cfg!(windows) => PathBuf::from(root).join("System32").join("tar.exe"),
            _ => PathBuf::from("tar"),
        };
        let arc = d.join("a.tar.gz");
        let ok = std::process::Command::new(tar).arg("-czf").arg(&arc).arg("-C").arg(&d).arg("llama-x").status();
        assert!(ok.is_ok_and(|s| s.success()));
        let bytes = fs::read(&arc).unwrap();
        let name = format!("llama-{tag}-{content}.tar.gz");
        crate::fake::route(&format!("/github.com/w3/rel/{name}"), 200, "application/gzip", bytes.clone());
        Asset {
            name: name.clone(),
            size: bytes.len() as u64,
            browser_download_url: format!("https://github.com/w3/rel/{name}"),
            digest: None,
        }
    }

    #[test]
    fn reinstalling_a_release_swaps_only_when_complete() {
        let variant = |a: Vec<Asset>| installs::Variant {
            variant: "w3swap".into(),
            size: 0,
            assets: a,
            ok: true,
            status: "ok".into(),
        };
        let first =
            installs::install_release("b1", &variant(vec![serve_archive("b1", "old")]), &mut |_, _| true).unwrap();
        let exe = installs::server(&first);
        assert_eq!(fs::read_to_string(&exe).unwrap(), "old");
        // a download that fails leaves the install as it was
        let broken = Asset {
            browser_download_url: "https://github.com/w3/rel/missing.tar.gz".into(),
            ..serve_archive("b1", "new")
        };
        assert!(installs::install_release("b1", &variant(vec![broken]), &mut |_, _| true).is_err());
        assert_eq!(fs::read_to_string(&exe).unwrap(), "old");
        // a whole one replaces it
        installs::install_release("b1", &variant(vec![serve_archive("b1", "new")]), &mut |_, _| true).unwrap();
        assert_eq!(fs::read_to_string(&exe).unwrap(), "new");
        let leftovers: Vec<_> = fs::read_dir(common::BASE.join("installs"))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains("rel-b1-w3swap."))
            .collect();
        assert!(leftovers.is_empty(), "no staging folder left behind");
        assert!(installs::all_installs().iter().any(|i| i.name == "rel-b1-w3swap"));
        installs::remove(&first).unwrap();
    }
}

mod models_w3 {
    use std::fs;
    use std::path::{Path, PathBuf};

    use crate::common::{self, ps};
    use crate::{models, preset};

    fn tmp(tag: &str) -> PathBuf {
        let d = common::BASE.parent().unwrap().join(format!("w3m-{tag}"));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn file(p: &Path, bytes: usize) -> PathBuf {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, vec![7u8; bytes]).unwrap();
        p.to_path_buf()
    }

    #[test]
    fn one_scanner_for_every_source() {
        let d = tmp("scan");
        let a = file(&d.join("mine").join("org__r").join("A-Q4_K_M.gguf"), 10);
        file(&d.join("mine").join("org__r").join("mmproj-A-F16.gguf"), 5);
        let s1 = file(&d.join("cache").join("B-Q8_0-00001-of-00002.gguf"), 7);
        file(&d.join("cache").join("B-Q8_0-00002-of-00002.gguf"), 3);
        let sources = [("corral", d.join("mine"), true), ("HF cache", d.join("cache"), false)];
        let found = models::scan_sources(&sources);
        assert_eq!(found.iter().map(|m| m.path.clone()).collect::<Vec<_>>(), [a.clone(), s1.clone()]);
        assert_eq!((found[1].size, found[1].source, found[1].managed), (10, "HF cache", false));
        assert_eq!(models::main_ggufs(&d.join("cache")), std::slice::from_ref(&s1));
        assert_eq!(preset::model_size(&s1), 10, "all the parts");
        // the pickers see what the Models screen sees: the caches too
        let mut state = common::State::default();
        state.model_dirs.push(ps(&d.join("cache")));
        assert!(models::all_paths(&state).contains(&s1));
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn models_in_use_by_servers_and_routers() {
        let d = tmp("inuse");
        let m = file(&d.join("M-Q4_K_M-00001-of-00002.gguf"), 1);
        let part2 = file(&d.join("M-Q4_K_M-00002-of-00002.gguf"), 1);
        let mm = file(&d.join("mmproj-F16.gguf"), 1);
        let lora = file(&d.join("style.gguf"), 1);
        let other = file(&d.join("Other-Q8_0.gguf"), 1);
        let cmd = |args: &[&str]| -> Vec<String> { args.iter().map(|a| a.to_string()).collect() };
        let in_use = |p: &Path, cmds: &[Vec<String>]| models::in_use_with(p, cmds, &[]);
        let srv =
            cmd(&["llama-server", "-m", &ps(&m), "--mmproj", &ps(&mm), "--lora-scaled", &format!("{}:0.5", ps(&lora))]);
        assert!(in_use(&m, std::slice::from_ref(&srv)) && in_use(&part2, std::slice::from_ref(&srv)), "any part of it");
        assert!(in_use(&mm, std::slice::from_ref(&srv)) && in_use(&lora, std::slice::from_ref(&srv)));
        assert!(!in_use(&other, std::slice::from_ref(&srv)));
        // a router: its models are in the INI it was started with
        let ini = d.join("p.ini");
        fs::write(&ini, format!("version = 1\n\n[x]\nmodel = {}\nmd = {}\n", ps(&other), ps(&mm))).unwrap();
        let router = cmd(&["llama-server", "--models-preset", &ps(&ini), "--port", "8080"]);
        assert!(in_use(&other, std::slice::from_ref(&router)));
        assert!(!in_use(&lora, std::slice::from_ref(&router)));
        assert!(models::in_use_with(&lora, &[router], std::slice::from_ref(&lora)), "what a router says it serves");
        // a comma is part of a model's file name; only the LoRA flags take a list (R2-5)
        let comma = file(&d.join("Qwen3-8B,v2-Q4_K_M.gguf"), 1);
        assert!(in_use(&comma, &[cmd(&["llama-server", "-m", &ps(&comma)])]));
        // --flag=value
        assert!(in_use(&other, &[cmd(&["llama-server", &format!("--model={}", ps(&other)), "--port", "8080"])]));
        assert!(in_use(&mm, &[cmd(&["llama-server", "-m", &ps(&m), &format!("--mmproj={}", ps(&mm))])]));
        let two = format!("--lora={},{}", ps(&lora), ps(&other));
        assert!(in_use(&lora, &[cmd(&["llama-server", &two])]) && in_use(&other, &[cmd(&["llama-server", &two])]));
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn importing_a_preset_shows_what_it_would_change() {
        let d = tmp("import");
        let m = file(&d.join("Imp-Q4_K_M.gguf"), 1);
        let lora = file(&d.join("style-lora.gguf"), 1);
        let preset_file = d.join("shared.preset.json");
        let values = serde_json::json!({
            "ctx": "8192",
            "extra": "--host 0.0.0.0 --tools all",
            "host": "0.0.0.0",
            "mmproj": ps(&d.join("not-here").join("mmproj.gguf")),
            "lora": ps(&lora),
        });
        let doc = serde_json::json!({"corral_preset": 1, "name": "shared", "values": values});
        fs::write(&preset_file, doc.to_string()).unwrap();
        let mut s = common::State::default();
        // endpoints that open the server up: shown when they turn on, not when off (R2-7)
        let open = d.join("open.preset.json");
        let doc = serde_json::json!({"values": {"props": "on", "slots": true, "metrics": "off", "port": "9000"}});
        fs::write(&open, doc.to_string()).unwrap();
        let imp = models::read_import(&s, &m, &open).unwrap();
        let keys: Vec<&str> = imp.sensitive.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["props", "slots"]);
        let imp = models::read_import(&s, &m, &preset_file).unwrap();
        assert_eq!(imp.name, "shared");
        let keys: Vec<&str> = imp.sensitive.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["extra", "host", "lora"]);
        assert!(imp.missing.len() == 1 && imp.missing[0].contains("mmproj") && !imp.values.contains_key("mmproj"));
        assert!(s.presets.is_empty(), "reading saves nothing");
        models::add_import(&mut s, &m, &imp).unwrap();
        assert_eq!(preset::preset_name(&s, &m), "default", "the model keeps its preset");
        assert_eq!(preset::get_named(&s, &m, "shared")["extra"], "--host 0.0.0.0 --tools all");
        // the plain import leaves the sensitive values out
        let (name, dropped) = models::import_preset(&mut s, &m, &preset_file).unwrap();
        assert_eq!((name.as_str(), dropped), ("shared 2", 3), "extra, host, the missing mmproj");
        let p = preset::get_named(&s, &m, "shared 2");
        assert_eq!((p["extra"].as_str(), p["host"].as_str(), p["ctx"].as_str()), ("", "127.0.0.1", "8192"));
        assert_eq!(preset::preset_name(&s, &m), "default");
        let _ = fs::remove_dir_all(d);
    }
}

#[test]
fn memory_estimate_counts_mmproj_and_draft() {
    let d = common::BASE.parent().unwrap().join("w3-fit");
    std::fs::create_dir_all(&d).unwrap();
    let (mm, draft) = (d.join("mmproj-F16.gguf"), d.join("Draft-Q8_0.gguf"));
    std::fs::write(&mm, vec![0u8; 3 << 20]).unwrap();
    std::fs::write(&draft, vec![0u8; (2 << 20) + 1]).unwrap();
    let mut p = defaults(&d.join("M-Q4_K_M.gguf"));
    p.insert("mmproj".into(), common::ps(&mm));
    p.insert("draft".into(), common::ps(&draft));
    // a fit-params that takes neither: 3 + 3 MiB more to leave free
    let plain: preset::Flags = ["-c", "-ngl", "-fitt", "--help"].map(String::from).into();
    let (q, keys) = preset::fit_input(&p, Some(&plain));
    assert_eq!(q["fit_target"], "1030");
    assert!(!keys.contains(&"mmproj") && !keys.contains(&"draft"));
    p.insert("fit_target".into(), "512,256".into());
    assert_eq!(preset::fit_input(&p, None).0["fit_target"], "518,262", "unknown build: per GPU");
    // one that takes them gets them, and the margin stays
    let full: preset::Flags = ["-c", "-ngl", "-fitt", "--mmproj", "-md"].map(String::from).into();
    let (q, keys) = preset::fit_input(&p, Some(&full));
    assert_eq!(q["fit_target"], "512,256");
    let cmd = build_cmd(Path::new("fp"), Path::new("m.gguf"), &q, Some(&keys));
    assert!(cmd.windows(2).any(|w| w[0] == "--mmproj") && cmd.windows(2).any(|w| w[0] == "-md"), "{cmd:?}");
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn bench_history_across_builds() {
    use crate::bench::{self, Record};
    let rec = |model: &str, install: &str, build: &str, preset: &str, pp: f64, tg: f64| Record {
        date: "2026-12-18 10:00:00".into(),
        model: model.into(),
        install: install.into(),
        args: "-fa on".into(),
        pp,
        tg,
        preset: preset.into(),
        build: build.into(),
    };
    let h = [
        rec("/m/Qwen3-8B-Q4_K_M.gguf", "rel-b13000-vulkan", "", "", 1000.0, 40.0), // before builds were saved
        rec("/m/Qwen3-8B-Q4_K_M.gguf", "rel-b13435-vulkan", "b13435 · 0c93da0", "normal", 900.0, 44.0),
        rec("/m/Qwen3-8B-Q4_K_M.gguf", "rel-b13435-vulkan", "b13435 · 0c93da0", "normal", 1100.0, 46.0),
        rec("/m/Qwen3-8B-Q8_0.gguf", "my-build", "", "max", 800.0, 30.0),
    ];
    let c = bench::compare(&h);
    assert_eq!(c.len(), 2);
    let q4 = &c[0];
    assert_eq!((q4.family.as_str(), q4.quant.as_str(), q4.preset.as_str()), ("Qwen3-8B", "Q4_K_M", "normal"));
    assert_eq!(q4.rows.iter().map(|r| r.build.as_str()).collect::<Vec<_>>(), ["b13000", "b13435 · 0c93da0"]);
    assert_eq!((q4.rows[1].runs, q4.rows[1].pp, q4.rows[1].tg), (2, 1000.0, 45.0));
    let (pp, tg) = q4.change().unwrap();
    assert!(pp.abs() < 1e-9 && (tg - 12.5).abs() < 1e-9, "{pp} {tg}");
    assert_eq!(c[1].rows[0].build, "my-build");
    assert!(c[1].change().is_none());
    // the build in llama-bench's own output
    let line = r#"{"build_commit": "0c93da0d7", "build_number": 13435, "n_prompt": 512}"#.to_string();
    assert_eq!(bench::build_in(&[line]).as_deref(), Some("b13435 · 0c93da0d7"));
}

#[test]
fn bench_with_layers_on_auto_is_sized_first() {
    use crate::installs::Install;
    let none = Install {
        name: "w3-nofit".into(),
        kind: "external".into(),
        backend: "cpu".into(),
        bin_dir: common::ps(&common::BASE.join("nowhere")),
        git_ref: None,
        flags: vec![],
        src_dir: None,
    };
    let mut p = defaults(Path::new("/x/m.gguf"));
    // no llama-fit-params to size the layers: refused, with what to do
    let err = crate::bench::fitted_params(&none, Path::new("/x/m.gguf"), &p).unwrap_err();
    assert!(err.contains("impostali nel preset"), "{err}");
    // a llama-bench that fits by itself (b13435's help) gets the preset's margin
    let help =
        "  -fitt, --fit-target <MiB>   fit model to device memory with this margin per device in MiB (default: off)";
    assert_eq!(crate::bench::self_fit(&p, help).unwrap(), ["-fitt", "1024"]);
    p.insert("fit_target".into(), "512,256".into());
    assert_eq!(crate::bench::self_fit(&p, help).unwrap(), ["-fitt", "512/256"]);
    assert!(crate::bench::self_fit(&p, "-ngl N").is_none());
    // layers set: no sizing needed
    p.insert("ngl".into(), "20".into());
    assert_eq!(crate::bench::fitted_params(&none, Path::new("/x/m.gguf"), &p).unwrap(), ["-ngl", "20"]);
    // the fake tools answer --help with llama-server's flags, -fitt among them: llama-bench fits
    let m = Path::new("/x/m.gguf");
    assert_eq!(crate::bench::fitted_params(&crate::fake::install(), m, &defaults(m)).unwrap(), ["-fitt", "1024"]);
}

#[test]
fn fits_now_with_several_gpus() {
    let free = [8 * GIB, 6 * GIB];
    assert_eq!(hub::budget(&free, true), 14 * GIB);
    assert_eq!(hub::budget(&free, false), 8 * GIB);
    assert_eq!(hub::budget(&[], true), 0);
    assert_eq!(hub::fits_now(12 * GIB, &free, true, 32 * GIB).0, "GPU");
    assert_eq!(hub::fits_now(12 * GIB, &free, false, 32 * GIB).0, "GPU+RAM");
    let p = |k: &str, v: &str| common::Preset::from([(k.to_string(), v.to_string())]);
    assert!(hub::splittable(&p("device", "")) && hub::splittable(&p("device", "CUDA0,CUDA1")));
    assert!(!hub::splittable(&p("device", "CUDA1")) && !hub::splittable(&p("extra", "-sm none")));
    let files: Vec<(String, u64)> =
        [("m-Q4_K_M.gguf", 9 * GIB), ("m-Q8_0.gguf", 13 * GIB)].map(|(f, n)| (f.to_string(), n)).into();
    let (quants, _) = hub::group_files(&files);
    assert_eq!(hub::recommend_now(&quants, &free, true, 0), Some(0), "13 + 1.5 > 14");
    assert_eq!(hub::recommend_now(&quants, &[12 * GIB, 6 * GIB], true, 0), Some(1));
    assert_eq!(hub::recommend_now(&quants, &free, false, 0), None);
}
