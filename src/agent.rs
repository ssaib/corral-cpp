//! Agent, multi-agent and flow recipes on top of the router: a recipe gives each role a model and a
//! preset tuned for it (named after the role) and makes the multi-model profile that serves them on
//! one endpoint. Then: client configs to copy (OpenCode, Qwen Code, Python, environment variables)
//! and quick tests of a running profile (tool calling, embeddings, rerank).
//! Pure logic (the tests block on HTTP: run them in a thread); the screens are in `tui::agent`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::common::*;
use crate::lang::{Text, pick};
use crate::preset;
use crate::router::{self, Entry, Profile};
use crate::server::post_json;

pub struct Role {
    /// the model's id on the router and the name of its preset
    pub id: &'static str,
    pub what: Text,
    /// words in a file name that make a model a good pick, most telling first
    pub hint: &'static [&'static str],
    /// preset values of the role, over the model's preset
    pub set: &'static [(&'static str, &'static str)],
}

pub struct Recipe {
    /// name of the profile it makes
    pub key: &'static str,
    pub name: Text,
    pub what: Text,
    pub desc: Text,
    pub roles: &'static [Role],
    /// router options
    pub opts: &'static [(&'static str, &'static str)],
}

const CHAT: &[&str] = &["qwen3", "gpt-oss", "glm", "gemma", "mistral", "llama", "deepseek", "phi"];
const CODE: &[&str] = &["coder", "devstral", "codestral", "qwen3", "gpt-oss", "glm"];

pub static RECIPES: &[Recipe] = &[
    Recipe {
        key: "coding",
        name: ["coding agent", "agent di coding"],
        what: ["tool calling · 64k context · 1 slot", "tool calling · contesto 64k · 1 slot"],
        desc: [
            "A model for a coding agent (OpenCode, Qwen Code or your own): a jinja template for the tool calls, a \
             64k-token context all for one session, the prompt cache reused from one turn to the next.",
            "Un modello per un agent di programmazione (OpenCode, Qwen Code o il tuo): template jinja per le chiamate \
             ai tool, contesto da 64k token tutto per una sessione, cache dei prompt riusata tra un turno e l'altro.",
        ],
        roles: &[Role {
            id: "coder",
            what: ["writes code and calls the tools", "scrive codice e chiama i tool"],
            hint: CODE,
            set: &[("jinja", "on"), ("ctx", "65536"), ("np", "1"), ("cache_reuse", "256")],
        }],
        opts: &[],
    },
    Recipe {
        key: "multi-agent",
        name: ["multi-agent", "multi-agent"],
        what: ["orchestrator + parallel worker", "orchestratore + worker in parallelo"],
        desc: [
            "An orchestrator (the most capable model, reasoning on) plans and delegates; a worker (a fast model) with \
             4 slots serves several sub-agents at a time. Same endpoint: each agent picks its model with the \
             request's model field.",
            "Un orchestratore (il modello più capace, reasoning attivo) pianifica e delega; un worker (un modello \
             veloce) con 4 slot serve più sub-agent alla volta. Stesso endpoint: ogni agent sceglie il suo modello \
             col campo model della richiesta.",
        ],
        roles: &[
            Role {
                id: "planner",
                what: ["plans and delegates: the most capable model", "pianifica e delega: il modello più capace"],
                hint: CHAT,
                set: &[("jinja", "on"), ("reasoning", "on"), ("np", "1"), ("ctx", "32768")],
            },
            Role {
                id: "worker",
                what: [
                    "carries out the steps: fast, 4 requests at once",
                    "esegue i passi: veloce, 4 richieste insieme",
                ],
                hint: CODE,
                set: &[("jinja", "on"), ("reasoning", "off"), ("np", "4"), ("ctx", "65536"), ("cache_reuse", "256")],
            },
        ],
        opts: &[],
    },
    Recipe {
        key: "rag",
        name: ["RAG over documents", "RAG sui documenti"],
        what: ["chat + embedding + reranker", "chat + embedding + reranker"],
        desc: [
            "Search over your documents: the embedding model turns the texts into vectors (/v1/embeddings), the \
             reranker reorders the passages found (/v1/rerank), the chat model answers with those passages in its \
             context.",
            "Ricerca sui tuoi documenti: il modello di embedding trasforma i testi in vettori (/v1/embeddings), il \
             reranker riordina i passaggi trovati (/v1/rerank), il modello di chat risponde con quei passaggi nel \
             contesto.",
        ],
        roles: &[
            Role {
                id: "chat",
                what: ["answers with the passages found", "risponde con i passaggi trovati"],
                hint: CHAT,
                set: &[("jinja", "on"), ("ctx", "32768")],
            },
            Role {
                id: "embed",
                what: [
                    "texts → vectors (e.g. Qwen3-Embedding, bge-m3, nomic-embed)",
                    "testi → vettori (es. Qwen3-Embedding, bge-m3, nomic-embed)",
                ],
                hint: &["embed", "bge", "e5-", "gte", "nomic", "minilm"],
                set: &[("usage", "embedding"), ("batch", "4096"), ("ubatch", "4096")],
            },
            Role {
                id: "rerank",
                what: [
                    "scores the passages (e.g. Qwen3-Reranker, bge-reranker)",
                    "punteggio dei passaggi (es. Qwen3-Reranker, bge-reranker)",
                ],
                hint: &["rerank"],
                set: &[("usage", "rerank"), ("batch", "4096"), ("ubatch", "4096")],
            },
        ],
        opts: &[],
    },
    Recipe {
        key: "vision",
        name: ["vision", "vision"],
        what: ["images + text", "immagini + testo"],
        desc: [
            "A multimodal model with its projector (mmproj): it describes images, reads documents and screenshots. \
             Corral uses the mmproj file it finds next to the model.",
            "Un modello multimodale col suo proiettore (mmproj): descrive immagini, legge documenti e schermate. \
             Corral usa il file mmproj che trova accanto al modello.",
        ],
        roles: &[Role {
            id: "vision",
            what: ["a model with the mmproj file in its folder", "un modello con il file mmproj nella sua cartella"],
            hint: &[], // see `suggest`: the ones with an mmproj
            set: &[("jinja", "on"), ("ctx", "16384")],
        }],
        opts: &[],
    },
    Recipe {
        key: "webui-agent",
        name: ["agent in the Web UI", "agent nella Web UI"],
        what: ["llama-server built-in tools + MCP", "tool integrati di llama-server + MCP"],
        desc: [
            "llama.cpp's Web UI acts as the agent: it uses the server's built-in tools (reading files and search; \
             with all also shell and writing) and the MCP servers of the file set in the router's options. On \
             127.0.0.1 only: the tools act on your computer.",
            "La Web UI di llama.cpp fa da agent: usa i tool integrati del server (lettura file e ricerca; con all \
             anche shell e scrittura) e i server MCP del file indicato nelle opzioni del router. Solo su 127.0.0.1: i \
             tool agiscono sul tuo computer.",
        ],
        roles: &[Role {
            id: "assistant",
            what: ["uses the tools", "usa i tool"],
            hint: CODE,
            set: &[("jinja", "on"), ("ctx", "32768")],
        }],
        opts: &[("tools", router::READ_TOOLS), ("mcp_proxy", "on"), ("host", "127.0.0.1")],
    },
];

/// `models` ordered for `role` as (index, good pick): matching names first, by hint rank.
pub fn suggest(role: &Role, models: &[PathBuf]) -> Vec<(usize, bool)> {
    let rank = |p: &PathBuf| {
        let n = fname(&ps(p)).to_lowercase();
        match role.id {
            "vision" => (!preset::mmprojs_near(p).is_empty()).then_some(0),
            "embed" if n.contains("rerank") => None, // bge-reranker is no embedder
            _ => role.hint.iter().position(|h| n.contains(h)),
        }
    };
    let mut v: Vec<(usize, Option<usize>)> = models.iter().enumerate().map(|(i, p)| (i, rank(p))).collect();
    v.sort_by_key(|&(i, r)| (r.is_none(), r, i));
    v.into_iter().map(|(i, r)| (i, r.is_some())).collect()
}

/// Give each role its model and a preset named after the role (its earlier values, else the
/// model's current preset, with the role's values on top), then make the recipe's profile
/// (not saved: the caller writes state.json). Returns the profile name.
pub fn apply(state: &mut State, r: &Recipe, picks: &[PathBuf]) -> String {
    let mut entries = vec![];
    for (role, model) in r.roles.iter().zip(picks) {
        // pin what the model runs with on its own: a new name could sort first and take over (and the
        // virtual "default" of a model with no saved preset would vanish)
        let current = preset::preset_name(state, model);
        state.presets.entry(ps(model)).or_default().entry(current.clone()).or_default();
        preset::select_preset(state, model, &current);
        let had = preset::preset_names(state, model).iter().any(|n| n == role.id);
        let mut p = if had { preset::get_named(state, model, role.id) } else { preset::get_preset(state, model) };
        for (k, v) in role.set {
            p.insert(k.to_string(), v.to_string());
        }
        let values = preset::diff(model, &p);
        state.presets.entry(ps(model)).or_default().insert(role.id.into(), values);
        entries.push(Entry { id: role.id.into(), model: ps(model), preset: role.id.into(), startup: true });
    }
    let prof = state.routers.entry(r.key.into()).or_default();
    prof.models = entries;
    let mut o = router::opts(prof);
    for (k, v) in r.opts {
        o.insert(k.to_string(), v.to_string());
    }
    if o["models_max"].parse::<usize>().is_ok_and(|m| m != 0 && m < r.roles.len()) {
        o.insert("models_max".into(), r.roles.len().to_string());
    }
    prof.opts = router::opts_diff(&o);
    r.key.into()
}

// -- client configs ------------------------------------------------------------------------------

/// A model as a client sees it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Served {
    pub id: String,
    pub file: String,
    pub ctx: u64,
    pub vision: bool,
    /// chat, embedding, rerank
    pub usage: String,
}

/// Where a profile answers and what it serves.
pub struct Target {
    pub name: String,
    /// http://host:port
    pub base: String,
    /// the API key setting: a key, or the general and the clients' keys (see `preset::Keys`)
    pub key: String,
    pub models: Vec<Served>,
}

impl Target {
    fn chat(&self) -> Vec<&Served> {
        self.models.iter().filter(|m| m.usage == "chat").collect()
    }
    fn usage(&self, u: &str) -> Option<&Served> {
        self.models.iter().find(|m| m.usage == u)
    }
    /// The general key (the first one), or `none`.
    fn key_or(&self, none: &str) -> String {
        preset::Keys::parse(&self.key).general.first().cloned().unwrap_or_else(|| none.into())
    }

    /// The key export format `i` gets: its client's own key (a client key named after it), else
    /// the general one ("" = none).
    pub fn client_key(&self, i: usize) -> String {
        let keys = preset::Keys::parse(&self.key);
        let own = CLIENTS.get(i).and_then(|names| names.iter().find_map(|n| keys.of_client(n)));
        own.or(keys.general.first().map(String::as_str)).unwrap_or_default().to_string()
    }

    /// The server asks for keys, and neither format `i`'s client nor everyone has one.
    pub fn lacks_key(&self, i: usize) -> bool {
        !self.key.trim().is_empty() && self.client_key(i).is_empty()
    }

    /// The same target as format `i`'s client sees it: with its key alone.
    fn for_client(&self, i: usize) -> Target {
        let (name, base, models) = (self.name.clone(), self.base.clone(), self.models.clone());
        Target { name, base, key: self.client_key(i), models }
    }
}

/// `base`: where the profile's router runs now (None = its host and port).
pub fn target(state: &State, name: &str, prof: &Profile, base: Option<&str>) -> Target {
    let o = router::opts(prof);
    let host = if o["host"] == "0.0.0.0" { "127.0.0.1" } else { o["host"].as_str() };
    let base = base.map_or_else(|| format!("http://{host}:{}", o["port"]), String::from);
    let models = prof
        .models
        .iter()
        .map(|e| {
            let p = router::entry_preset(state, e);
            let from_file = || preset::gguf_info(Path::new(&e.model)).map(|g| u64::from(g.ctx)).filter(|&c| c > 0);
            let ctx = p["ctx"].parse::<u64>().ok().filter(|&c| c > 0).or_else(from_file).unwrap_or(32768);
            let ctx = slot_ctx(&p, ctx);
            Served {
                id: e.id.clone(),
                file: fname(&e.model).to_string(),
                ctx,
                vision: !p["mmproj"].is_empty(),
                usage: p["usage"].clone(),
            }
        })
        .collect();
    Target { name: name.into(), base, key: o["api_key"].clone(), models }
}

/// The context one request gets: with several slots and a KV cache that isn't unified, each slot
/// has its share of `ctx`. llama-server unifies it itself when the slots are left on auto (-1).
pub fn slot_ctx(p: &Preset, ctx: u64) -> u64 {
    let np = p.get("np").and_then(|n| n.parse::<i64>().ok()).unwrap_or(-1);
    let extra = shell_split(p.get("extra").map_or("", String::as_str));
    let unified = extra.iter().any(|w| w == "-kvu" || w == "--kv-unified");
    if np > 1 && !unified { ctx / np as u64 } else { ctx }
}

pub const FORMATS: [Text; 8] = [
    ["OpenCode", "OpenCode"],
    ["Qwen Code", "Qwen Code"],
    ["Python", "Python"],
    ["variables", "variabili"],
    ["Open WebUI", "Open WebUI"],
    ["Continue", "Continue"],
    ["Cline / Roo", "Cline / Roo"],
    ["aider", "aider"],
];
const KEY_VAR: &str = "CORRAL_API_KEY";

/// The client names of each export format whose own key it uses (see `Target::client_key`):
/// the first one is the name a new key gets.
pub const CLIENTS: [&[&str]; 8] = [
    &["opencode"],
    &["qwen-code", "qwen"],
    &["python"],
    &["shell", "env", "variables", "variabili"],
    &["open-webui"],
    &["continue"],
    &["cline", "roo", "cline-roo"],
    &["aider"],
];

/// Export format `i` of `t`: (file name, where it goes, text).
pub fn render(i: usize, t: &Target) -> (String, String, String) {
    let t = &t.for_client(i);
    match i {
        0 => ("opencode.json".into(), opencode_where(), opencode(t)),
        1 => {
            let place = tr!(
                "~/.qwen/settings.json (merge the keys if the file is already there)",
                "~/.qwen/settings.json (unisci le chiavi se il file c'è già)"
            );
            ("settings.json".into(), place.into(), qwen(t))
        }
        2 => (
            format!(
                "corral_{}.py",
                t.name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect::<String>()
            ),
            tr!("a script to adapt: pip install openai …", "uno script da adattare: pip install openai …").into(),
            python(t),
        ),
        3 => {
            let file = if cfg!(windows) { "corral.ps1" } else { "corral.env" };
            let how = if cfg!(windows) {
                tr!("in PowerShell: . .\\corral.ps1", "in PowerShell: . .\\corral.ps1")
            } else {
                tr!("in the shell: source corral.env", "nella shell: source corral.env")
            };
            (file.into(), how.into(), env_script(t, cfg!(windows)))
        }
        4 => (
            "openwebui.env".into(),
            tr!(
                "docker run --env-file openwebui.env … (read at the first start only)",
                "docker run --env-file openwebui.env … (letto solo al primo avvio)"
            )
            .into(),
            open_webui(t),
        ),
        5 => (
            "config.yaml".into(),
            tr!(
                "~/.continue/config.yaml (merge the models into yours if you have one)",
                "~/.continue/config.yaml (unisci i modelli ai tuoi se il file c'è già)"
            )
            .into(),
            continue_yaml(t),
        ),
        6 => (
            "cline-roo.txt".into(),
            tr!(
                "the values to enter in the extension's settings",
                "i valori da inserire nelle impostazioni dell'estensione"
            )
            .into(),
            cline(t),
        ),
        _ => (
            ".aider.conf.yml".into(),
            tr!("in your home or in the repository", "nella tua home o nel repository").into(),
            aider(t),
        ),
    }
}

fn opencode_where() -> String {
    tr!(
        "~/.config/opencode/opencode.json (global) or opencode.json in the project's folder",
        "~/.config/opencode/opencode.json (globale) o opencode.json nella cartella del progetto"
    )
    .into()
}

fn opencode(t: &Target) -> String {
    let mut models = Map::new();
    for m in t.chat() {
        let input = if m.vision { json!(["text", "image"]) } else { json!(["text"]) };
        models.insert(
            m.id.clone(),
            json!({
                "name": format!("{} · {}", m.id, m.file),
                "limit": { "context": m.ctx, "output": (m.ctx / 4).clamp(1024, 32768) },
                "capabilities": { "tools": true, "input": input, "output": ["text"] },
            }),
        );
    }
    let mut provider = json!({
        "name": format!("Corral · {}", t.name),
        "package": "@opencode/ai/providers/openai-compatible",
        "settings": { "baseURL": format!("{}/v1", t.base) },
        "models": models,
    });
    // the client's own key, in the file as Continue's and aider's get theirs: an environment
    // variable (`env`) would need setting by hand, and no other export sets it
    let key = t.key_or("");
    if !key.is_empty() {
        provider["settings"]["apiKey"] = key.into();
    }
    let mut v = json!({ "$schema": "https://opencode.ai/config.json", "providers": { "corral": provider } });
    if let Some(m) = t.chat().first() {
        v["model"] = format!("corral/{}", m.id).into();
    }
    serde_json::to_string_pretty(&v).unwrap_or_default()
}

fn qwen(t: &Target) -> String {
    let models: Vec<Value> = t
        .chat()
        .iter()
        .map(|m| {
            json!({
                "id": m.id,
                "name": format!("{} · Corral {}", m.id, t.name),
                "baseUrl": format!("{}/v1", t.base),
                "envKey": KEY_VAR,
                "generationConfig": { "contextWindowSize": m.ctx },
            })
        })
        .collect();
    let mut v = json!({
        "modelProviders": { "openai": models },
        "security": { "auth": { "selectedType": "openai" } },
        // a local server takes any key, but the client wants one
        "env": { KEY_VAR: t.key_or("not-needed") },
    });
    if let Some(m) = t.chat().first() {
        v["model"] = json!({ "name": m.id });
    }
    serde_json::to_string_pretty(&v).unwrap_or_default()
}

// The Python example, one section per kind of model in the profile, written out as it will be
// saved; `python` fills in the $NAMES.
const PY_HEAD: Text = [
    r##"# Corral · profile "$NAME": models {$ROLES}
# pip install openai langchain langchain-openai crewai
from openai import OpenAI

BASE_URL = $BASE_URL
API_KEY = $API_KEY  # the local server takes any key if it has none set

client = OpenAI(base_url=BASE_URL, api_key=API_KEY)
"##,
    r##"# Corral · profilo "$NAME": modelli {$ROLES}
# pip install openai langchain langchain-openai crewai
from openai import OpenAI

BASE_URL = $BASE_URL
API_KEY = $API_KEY  # il server locale accetta qualunque chiave se non ne ha impostata una

client = OpenAI(base_url=BASE_URL, api_key=API_KEY)
"##,
];

const PY_TOOLS: Text = [
    r##"
# 1) tool calling with the OpenAI SDK
tools = [{"type": "function", "function": {
    "name": "get_weather", "description": "Current weather in a city",
    "parameters": {"type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]}}}]
r = client.chat.completions.create(model="$MODEL", tools=tools,
    messages=[{"role": "user", "content": "What's the weather in Rome?"}])
print(r.choices[0].message.tool_calls)

# 2) LangChain agent: create_agent runs the model → tool → model loop
from langchain.agents import create_agent
from langchain_openai import ChatOpenAI

def get_weather(city: str) -> str:
    """Current weather in a city."""
    return f"It's 21 degrees and sunny in {city}."

agent = create_agent(ChatOpenAI(base_url=BASE_URL, api_key=API_KEY, model="$MODEL"), tools=[get_weather])
out = agent.invoke({"messages": [{"role": "user", "content": "What's the weather in Rome?"}]})
print(out["messages"][-1].content)
"##,
    r##"
# 1) tool calling con l'SDK OpenAI
tools = [{"type": "function", "function": {
    "name": "get_weather", "description": "Meteo attuale di una città",
    "parameters": {"type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]}}}]
r = client.chat.completions.create(model="$MODEL", tools=tools,
    messages=[{"role": "user", "content": "Che tempo fa a Roma?"}])
print(r.choices[0].message.tool_calls)

# 2) agent LangChain: create_agent gira il ciclo modello → tool → modello
from langchain.agents import create_agent
from langchain_openai import ChatOpenAI

def get_weather(city: str) -> str:
    """Meteo attuale di una città."""
    return f"A {city} ci sono 21 gradi e sole."

agent = create_agent(ChatOpenAI(base_url=BASE_URL, api_key=API_KEY, model="$MODEL"), tools=[get_weather])
out = agent.invoke({"messages": [{"role": "user", "content": "Che tempo fa a Roma?"}]})
print(out["messages"][-1].content)
"##,
];

const PY_CREW: Text = [
    r##"
# 3) multi-agent with CrewAI: one agent per role, each with its model on the router
from crewai import LLM, Agent, Crew, Task

def llm(model):
    return LLM(model=f"openai/{model}", base_url=BASE_URL, api_key=API_KEY)

planner = Agent(role="$PLANNER", goal="Break the task into clear steps", backstory="Plans and delegates.", llm=llm("$PLANNER"))
worker = Agent(role="$WORKER", goal="Carry out the plan's steps", backstory="Works precisely.", llm=llm("$WORKER"))
plan = Task(description="Plan: {topic}", expected_output="A list of steps", agent=planner)
work = Task(description="Carry out the plan", expected_output="The result", agent=worker, context=[plan])
print(Crew(agents=[planner, worker], tasks=[plan, work]).kickoff(inputs={"topic": "a README for the project"}))
"##,
    r##"
# 3) multi-agent con CrewAI: un agent per ruolo, ognuno col suo modello sul router
from crewai import LLM, Agent, Crew, Task

def llm(model):
    return LLM(model=f"openai/{model}", base_url=BASE_URL, api_key=API_KEY)

planner = Agent(role="$PLANNER", goal="Scomporre il compito in passi chiari", backstory="Pianifica e delega.", llm=llm("$PLANNER"))
worker = Agent(role="$WORKER", goal="Eseguire i passi del piano", backstory="Esegue con precisione.", llm=llm("$WORKER"))
plan = Task(description="Pianifica: {topic}", expected_output="Una lista di passi", agent=planner)
work = Task(description="Esegui il piano", expected_output="Il risultato", agent=worker, context=[plan])
print(Crew(agents=[planner, worker], tasks=[plan, work]).kickoff(inputs={"topic": "un README per il progetto"}))
"##,
];

const PY_EMBED: Text = [
    r##"
# embedding
emb = client.embeddings.create(model="$MODEL", input=["first text", "second text"])
print(len(emb.data[0].embedding), "dimensions")
"##,
    r##"
# embedding
emb = client.embeddings.create(model="$MODEL", input=["primo testo", "secondo testo"])
print(len(emb.data[0].embedding), "dimensioni")
"##,
];

const PY_RERANK: Text = [
    r##"
# rerank (a llama-server endpoint, not in the OpenAI SDK)
import json, urllib.request
req = urllib.request.Request(BASE_URL + "/rerank", method="POST",
    headers={"Content-Type": "application/json", "Authorization": "Bearer " + API_KEY},
    data=json.dumps({"model": "$MODEL", "query": "capital of Italy",
                     "documents": ["Rome is the capital of Italy.", "The cat is sleeping."]}).encode())
print(json.load(urllib.request.urlopen(req))["results"])
"##,
    r##"
# rerank (endpoint di llama-server, non nell'SDK OpenAI)
import json, urllib.request
req = urllib.request.Request(BASE_URL + "/rerank", method="POST",
    headers={"Content-Type": "application/json", "Authorization": "Bearer " + API_KEY},
    data=json.dumps({"model": "$MODEL", "query": "capitale d'Italia",
                     "documents": ["Roma è la capitale d'Italia.", "Il gatto dorme."]}).encode())
print(json.load(urllib.request.urlopen(req))["results"])
"##,
];

/// `s` as a Python string literal (JSON's escapes are valid Python).
fn py_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_default()
}

fn python(t: &Target) -> String {
    let chat = t.chat();
    // model ids are plain (router::id_ok): they go inside the quotes as they are
    let roles: Vec<String> = t.models.iter().map(|m| format!("\"{}\": \"{}\"", m.id, m.usage)).collect();
    let mut s = pick(PY_HEAD)
        .replace("$NAME", &t.name)
        .replace("$ROLES", &roles.join(", "))
        .replace("$BASE_URL", &py_str(&format!("{}/v1", t.base)))
        .replace("$API_KEY", &py_str(&t.key_or("not-needed")));
    if let Some(first) = chat.first() {
        s += &pick(PY_TOOLS).replace("$MODEL", &first.id);
    }
    if let [planner, worker, ..] = chat[..] {
        s += &pick(PY_CREW).replace("$PLANNER", &planner.id).replace("$WORKER", &worker.id);
    }
    if let Some(e) = t.usage("embedding") {
        s += &pick(PY_EMBED).replace("$MODEL", &e.id);
    }
    if let Some(r) = t.usage("rerank") {
        s += &pick(PY_RERANK).replace("$MODEL", &r.id);
    }
    s
}

/// `s` in POSIX single quotes: everything literal; a ' closes the quotes, is escaped, reopens them.
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// `s` in PowerShell single quotes: everything literal; a quote is doubled (PowerShell also takes
/// the typographic single quotes as quotes).
pub fn ps_quote(s: &str) -> String {
    let mut out = String::from("'");
    for c in s.chars() {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}') {
            out.push(c);
        }
        out.push(c);
    }
    out.push('\'');
    out
}

/// One line of a comment: a name with a line break in it would end the comment and run the rest.
fn one_line(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

/// A YAML (and JSON) double-quoted scalar.
fn yaml_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_default()
}

/// The environment variables of the OpenAI SDKs, as a PowerShell (`windows`) or POSIX shell script.
pub fn env_script(t: &Target, windows: bool) -> String {
    let model = t.chat().first().map_or(String::new(), |m| m.id.clone());
    let list: Vec<String> = t.models.iter().map(|m| format!("{} ({}, ctx {})", m.id, m.usage, m.ctx)).collect();
    let vars = [
        ("OPENAI_BASE_URL", format!("{}/v1", t.base)),
        ("OPENAI_API_KEY", t.key_or("not-needed")),
        ("OPENAI_MODEL", model),
    ];
    let mut s = trf!(
        "# Corral · profile \"{}\" · models: {}\n",
        "# Corral · profilo \"{}\" · modelli: {}\n",
        one_line(&t.name),
        one_line(&list.join(", "))
    );
    for (k, v) in vars {
        let line =
            if windows { format!("$env:{k} = {}\n", ps_quote(&v)) } else { format!("export {k}={}\n", sh_quote(&v)) };
        s += &line;
    }
    s
}

/// Open WebUI's OpenAI connection as a docker env file (values taken literally, no quotes).
fn open_webui(t: &Target) -> String {
    let mut s = trf!(
        "# Open WebUI · Corral profile \"{}\"\n# read at the first start only: later, Admin settings → Connections\n\
         # from inside a container 127.0.0.1 is the container itself: use host.docker.internal\n",
        "# Open WebUI · profilo Corral \"{}\"\n# letto solo al primo avvio: poi, Impostazioni admin → Connessioni\n\
         # da dentro un container 127.0.0.1 è il container stesso: usa host.docker.internal\n",
        one_line(&t.name)
    );
    s += "ENABLE_OPENAI_API=true\n";
    s += &format!("OPENAI_API_BASE_URL={}/v1\n", one_line(&t.base));
    s += &format!("OPENAI_API_KEY={}\n", one_line(&t.key_or("not-needed")));
    s
}

/// Continue's config.yaml: the chat models (tools; images for vision ones) and the embedder.
fn continue_yaml(t: &Target) -> String {
    let mut s = format!(
        "# Continue · {}\nname: {}\nversion: 1.0.0\nschema: v1\nmodels:\n",
        one_line(&t.name),
        yaml_str(&format!("Corral {}", t.name))
    );
    let base = yaml_str(&format!("{}/v1", t.base));
    let key = yaml_str(&t.key_or("not-needed"));
    let entry = |m: &Served, roles: &[&str]| {
        let mut e = format!(
            "  - name: {}\n    provider: openai\n    model: {}\n    apiBase: {base}\n    apiKey: {key}\n    roles:\n",
            yaml_str(&format!("{} · Corral {}", m.id, t.name)),
            yaml_str(&m.id)
        );
        for r in roles {
            e += &format!("      - {r}\n");
        }
        if m.usage == "chat" {
            e += "    capabilities:\n      - tool_use\n";
            if m.vision {
                e += "      - image_input\n";
            }
            e += &format!("    defaultCompletionOptions:\n      contextLength: {}\n", m.ctx);
        }
        e
    };
    for m in t.chat() {
        s += &entry(m, &["chat", "edit", "apply"]);
    }
    if let Some(e) = t.usage("embedding") {
        s += &entry(e, &["embed"]);
    }
    s
}

/// Cline and Roo Code keep their provider in the extension's settings: what to type there.
fn cline(t: &Target) -> String {
    let mut s = trf!(
        "Cline / Roo Code · Corral profile \"{}\"\nSettings → API Provider: OpenAI Compatible\n\n",
        "Cline / Roo Code · profilo Corral \"{}\"\nImpostazioni → API Provider: OpenAI Compatible\n\n",
        one_line(&t.name)
    );
    let rows = |m: &Served| {
        let images = if m.vision { tr!("yes", "sì") } else { "no" };
        [
            ("Base URL", format!("{}/v1", t.base)),
            ("API Key", t.key_or("not-needed")),
            ("Model ID", m.id.clone()),
            ("Context Window Size", m.ctx.to_string()),
            ("Supports Images", images.to_string()),
        ]
    };
    for (i, m) in t.chat().iter().enumerate() {
        if i > 0 {
            s += tr!("\n# or, another model of the profile:\n", "\n# oppure, un altro modello del profilo:\n");
        }
        for (k, v) in rows(m) {
            s += &format!("{k:<20} {}\n", one_line(&v));
        }
    }
    s
}

/// aider's .aider.conf.yml: the first chat model as the main one, a second one as the weak model.
fn aider(t: &Target) -> String {
    let chat = t.chat();
    let mut s = trf!("# aider · Corral profile \"{}\"\n", "# aider · profilo Corral \"{}\"\n", one_line(&t.name));
    s += &format!("openai-api-base: {}\n", yaml_str(&format!("{}/v1", t.base)));
    s += &format!("openai-api-key: {}\n", yaml_str(&t.key_or("not-needed")));
    if let Some(m) = chat.first() {
        s += &format!("model: {}\n", yaml_str(&format!("openai/{}", m.id)));
    }
    if let Some(m) = chat.get(1) {
        s += &format!("weak-model: {}\n", yaml_str(&format!("openai/{}", m.id)));
    }
    s
}

// -- tests of a running profile --------------------------------------------------------------------

// the first request to a model not loaded yet waits for it to load
const LONG: Duration = Duration::from_secs(600);

/// One model of a running router: tool calling for chat models, else its endpoint.
pub fn test(base: &str, key: &str, m: &Served) -> Result<String, String> {
    match m.usage.as_str() {
        "embedding" => test_embed(base, key, &m.id),
        "rerank" => test_rerank(base, key, &m.id),
        _ => test_tools(base, key, &m.id),
    }
}

/// A tool call, then the answer once the tool's result is back: the two turns templates get wrong.
fn test_tools(base: &str, key: &str, id: &str) -> Result<String, String> {
    let tools = json!([{ "type": "function", "function": {
        "name": "get_weather",
        "description": tr!("Current weather in a city", "Meteo attuale di una città"),
        "parameters": { "type": "object", "properties": { "city": { "type": "string" } }, "required": ["city"] },
    }}]);
    let ask = |messages: &[Value]| {
        let body = json!({ "model": id, "messages": messages, "tools": tools, "max_tokens": 1024 });
        post_json(base, key, "/v1/chat/completions", body, LONG)
    };
    let question = tr!(
        "What's the weather in Rome right now? Use the get_weather tool.",
        "Che tempo fa a Roma adesso? Usa lo strumento get_weather."
    );
    let mut messages = vec![json!({ "role": "user", "content": question })];
    let msg = ask(&messages)?["choices"][0]["message"].clone();
    let Some(call) = msg["tool_calls"].get(0).cloned() else {
        let said = clip(msg["content"].as_str().unwrap_or("").trim(), 50);
        return Err(trf!(
            "no tool call (it answered «{said}»): it needs jinja on and a model that uses tools",
            "nessuna tool call (ha risposto «{said}»): serve jinja on e un modello che usi i tool"
        ));
    };
    let name = call["function"]["name"].as_str().unwrap_or("");
    if name != "get_weather" {
        return Err(trf!("it called «{name}» instead of get_weather", "ha chiamato «{name}» invece di get_weather"));
    }
    let raw = call["function"]["arguments"].as_str().unwrap_or("");
    let args: Value = serde_json::from_str(raw)
        .map_err(|_| trf!("arguments that aren't JSON: {}", "argomenti non JSON: {}", clip(raw, 60)))?;
    messages.push(msg);
    messages.push(json!({ "role": "tool", "tool_call_id": call["id"], "content": "{\"temperatura\": 21, \"cielo\": \"sereno\"}" }));
    let answer = ask(&messages)?["choices"][0]["message"]["content"].as_str().unwrap_or("").trim().replace('\n', " ");
    if answer.is_empty() {
        return Err(tr!(
            "tool call ok, but no answer after the tool's result",
            "tool call ok, ma nessuna risposta dopo il risultato del tool"
        )
        .into());
    }
    let city = args["city"].as_str().unwrap_or("?");
    Ok(trf!("get_weather({city}) and then «{}»", "get_weather({city}) e poi «{}»", clip(&answer, 60)))
}

fn test_embed(base: &str, key: &str, id: &str) -> Result<String, String> {
    let input = [tr!("Corral starts llama.cpp", "Corral avvia llama.cpp"), tr!("a cat is sleeping", "un gatto dorme")];
    let body = json!({ "model": id, "input": input });
    let r = post_json(base, key, "/v1/embeddings", body, LONG)?;
    match r["data"][0]["embedding"].as_array().map_or(0, Vec::len) {
        0 => Err(tr!(
            "no vectors in the answer (is it an embedding model? use = embedding)",
            "nessun vettore nella risposta (il modello è di embedding? uso = embedding)"
        )
        .into()),
        n => Ok(trf!("2 vectors of {n} dimensions", "2 vettori da {n} dimensioni")),
    }
}

fn test_rerank(base: &str, key: &str, id: &str) -> Result<String, String> {
    let docs = [
        tr!("Rome is the capital of Italy.", "Roma è la capitale d'Italia."),
        tr!("The cat is sleeping on the sofa.", "Il gatto dorme sul divano."),
    ];
    let query = tr!("What's the capital of Italy?", "Qual è la capitale d'Italia?");
    let body = json!({ "model": id, "query": query, "documents": docs });
    let r = post_json(base, key, "/v1/rerank", body, LONG)?;
    let score = |v: &Value| v["relevance_score"].as_f64().unwrap_or(f64::MIN);
    let results = r["results"].as_array().cloned().unwrap_or_default();
    let best =
        results.iter().max_by(|a, b| score(a).total_cmp(&score(b))).ok_or(tr!("no results", "nessun risultato"))?;
    match best["index"].as_u64() {
        Some(0) => Ok(trf!(
            "the right document is on top (score {:.2})",
            "il documento giusto è in cima (punteggio {:.2})",
            score(best)
        )),
        _ => Err(tr!(
            "the right document isn't on top: is it a reranker model? (use = rerank)",
            "il documento giusto non è in cima: è un modello reranker? (uso = rerank)"
        )
        .into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GEN: &str = "Abcdefghij0123456789Abcdefghij0123456789";

    fn target(key: &str) -> Target {
        let models = vec![Served { id: "m".into(), ctx: 4096, usage: "chat".into(), ..Served::default() }];
        Target { name: "p".into(), base: "http://127.0.0.1:8080".into(), key: key.into(), models }
    }

    #[test]
    fn each_client_gets_its_own_key_else_the_general_one() {
        let t = target(&format!("main,second,aider={GEN},Open WebUI=Zz{GEN}"));
        assert_eq!(t.client_key(7), GEN, "aider");
        assert_eq!(t.client_key(4), format!("Zz{GEN}"), "open-webui, by a looser spelling");
        assert_eq!(t.client_key(5), "main", "continue: no key of its own");
        let (_, _, aider) = render(7, &t);
        assert!(aider.contains(GEN) && !aider.contains("main"), "{aider}");
        let (_, _, owui) = render(4, &t);
        assert!(owui.contains(&format!("OPENAI_API_KEY=Zz{GEN}")), "{owui}");
        let (_, _, cont) = render(5, &t);
        assert!(cont.contains("apiKey: \"main\"") && !cont.contains("second"), "one key, not the list: {cont}");
        assert!(!t.lacks_key(5));
        // clients only: one without a key of its own can't get in
        let t = target(&format!("aider={GEN}"));
        assert!(t.lacks_key(5) && !t.lacks_key(7));
        assert!(render(5, &t).2.contains("not-needed"));
        assert!(!target("").lacks_key(5), "no keys at all: any client gets in");
    }

    /// OpenCode gets its own key in opencode.json, where OpenCode reads a provider's key
    /// (`settings.apiKey`); before, it named a variable no export set (R2-6).
    #[test]
    fn opencode_gets_its_own_key() {
        let (_, _, oc) = render(0, &target(&format!("main,opencode={GEN}")));
        let v: Value = serde_json::from_str(&oc).unwrap();
        assert_eq!(v["providers"]["corral"]["settings"]["apiKey"], GEN, "{oc}");
        assert!(!oc.contains("main"), "its own key, not the general one");
        let (_, _, oc) = render(0, &target("main"));
        let v: Value = serde_json::from_str(&oc).unwrap();
        assert_eq!(v["providers"]["corral"]["settings"]["apiKey"], "main", "no key of its own: the general one");
    }
}
