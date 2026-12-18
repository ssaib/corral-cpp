# Corral

[English](README.md) · **Italiano**

Interfaccia a schermo intero (tastiera e mouse) per usare [llama.cpp](https://github.com/ggml-org/llama.cpp)
in locale su Linux, macOS e Windows:

- **installazioni**: release precompilate per sistema e GPU, build da sorgente, cartelle importate;
- **modelli**: ricerca e download di GGUF da Hugging Face, suggeriti per il tuo hardware, preset di
  `llama-server` con nome per ogni modello (con l'aiuto di ogni parametro), stima della memoria e benchmark;
- **ottimizza**: tre preset per modello (lite, normal, max) dimensionati sulla memoria di questo computer
  con llama-fit-params e misurati con llama-bench;
- **server**: un modello sotto una dashboard live (slot, token/s, metriche, log), oppure più modelli su un
  solo endpoint con il router di llama-server;
- **sala controllo**: tutto ciò che gira a colpo d'occhio, con una mappa della memoria di ogni GPU e della
  RAM, i modelli di un router caricati, scaricati, fissati o scaricati quando inattivi, gli avvisi e lo
  storico di ogni modello;
- **arena e benchmark**: un prompt a più modelli affiancati, velocità a confronto tra build di llama.cpp,
  quantizzazioni e preset, lo speculative decoding misurato con e senza il suo draft;
- **agent e flussi**: ricette per coding, multi-agent, RAG, vision e agent nella Web UI, con le config
  pronte per OpenCode, Qwen Code, Open WebUI, Continue, Cline/Roo Code, aider e Python, una API key per
  client e un test di ogni modello;
- **news**: build di llama.cpp, nuovi modelli GGUF, notizie IA dai feed RSS, novità di Corral;
- **da terminale e come servizio**: avvio, elenco, monitoraggio (`ps`, `top`, metriche Prometheus) e
  arresto dei server senza interfaccia, e avvio con il computer con riavvio automatico se un server cade;
- **host remoti**: i server di altri computer via SSH, collegati qui con un tunnel: dashboard, prova e
  config dei client come per un server locale;
- **un modello su più computer**: le GPU di altri host prestate a llama-server con l'RPC di llama.cpp,
  attraverso i tunnel.

## Avvio

Serve Rust 1.88 o più recente ([rustup.rs](https://rustup.rs)).

```sh
git clone https://github.com/ssaib/corral-cpp.git && cd corral-cpp
./run.sh        # compila quando i sorgenti cambiano e avvia, con i dati in questa cartella
./run.sh -y     # avvia subito l'ultimo modello usato, col suo preset
```

Oppure `cargo build --release` e poi `target/release/corral`: i dati vanno in `~/.corral`, o nella cartella
indicata da `$CORRAL_HOME` (o passata come `corral --home DIR …`). `corral --help` riassume opzioni e variabili d'ambiente (token Hugging Face, proxy).

Ogni release su GitHub ha anche una build pronta per Linux (x86_64 e ARM64, statica: va su ogni distribuzione),
macOS (Apple Silicon) e Windows (x86_64), ognuna con il suo sha256; `corral --version` dice quale hai.

## Lingua e colori

Corral parla inglese e italiano: l'interfaccia, i comandi, gli aiuti dei parametri e le novità. È in
italiano con `CORRAL_LANG=it`, o senza quella variabile quando il locale di sistema è italiano
(`LC_ALL`, poi `LC_MESSAGES`, poi `LANG`); in tutti gli altri casi è in inglese.

```sh
CORRAL_LANG=it ./run.sh
```

I colori sono a 24 bit, tranne sui terminali che notoriamente non li hanno (Apple Terminal, la console Linux,
rxvt, GNU screen), che ricevono il più vicino dei 256 di xterm. `COLORTERM=truecolor` forza i 24 bit (ssh di
solito non la inoltra); `NO_COLOR=1` spegne i colori, e grassetto, attenuato e video inverso segnano ancora ciò
che è selezionato.

## Ottimizza

«ottimizza» (o nel menu, o nell'editor di un preset) prepara tre preset del modello per questo computer,
diversi per quanta memoria usano:

| preset | contesto | KV cache | VRAM |
|---|---|---|---|
| lite | 8k | q8_0 | lascia libero un quarto della GPU più grande (i layer in più vanno sulla CPU) |
| normal | fino a 32k | f16, o q8_0 se così il modello sta tutto in GPU | margine di 1 GiB |
| max | il più lungo che entra | f16 se ci sta tutto, altrimenti q8_0 | margine di 512 MiB, batch fisico 1024 |

Per ognuno llama-fit-params sceglie contesto e layer in GPU (ed eventualmente gli esperti MoE da tenere in
RAM), una seconda passata dice quanta VRAM occupa, e llama-bench ne misura la velocità (pp512: lettura del
prompt, tg128: generazione). Invio salva i tre come preset «lite», «normal» e «max» del modello e usa quello
selezionato; a lo avvia subito. I risultati finiscono anche nello storico dei benchmark.

Nell'editor del preset, il riquadro sotto la tabella spiega il parametro selezionato; ? apre la spiegazione
completa.

## Sala controllo e multi-modello

La sala controllo (v nel menu, in una dashboard o in un editor, o un clic sul contatore dei server in alto)
mostra tutto ciò che gira su questo computer e i server collegati da altri host:

- in alto i totali e una mappa della memoria: una barra per ogni GPU e per la RAM, con un segmento per ogni
  modello che la occupa. Ogni dato dice da dove viene (misurato da llama.cpp, dal driver, o stimato); ciò
  che non si sa compare come «n/d», mai come 0;
- poi un albero: i server singoli, e il router di ogni profilo multi-modello con i suoi modelli sotto,
  ognuno con stato, regole, richieste e velocità;
- in basso i dettagli di quello selezionato (file, quantizzazione e preset, velocità degli ultimi 5 minuti,
  richieste ed errori, memoria, tempo di attività, indirizzo, le sue righe di log), o il suo storico (h:
  24 h, 7 giorni, 30 giorni) o gli ultimi avvisi (!).

| tasto | |
|---|---|
| invio | la dashboard del server |
| l · u | carica · scarica un modello del router (chiede se sta servendo una richiesta) |
| r | riavvia (un modello del router: lo scarica e lo ricarica) |
| s · S | ferma (un secondo s lo uccide) · ferma tutti (chiede, elencandoli) |
| a | avvia un altro modello: prima controlla la memoria |
| p · i · g | un modello del router: fissa · scarica dopo N minuti di inattività · le sue GPU |
| k · c · t · e | lascia attivo all'uscita · copia l'URL · prova un prompt · modifica il suo preset o profilo |
| [ ] | il server precedente / successivo (su una dashboard: la dashboard di quel server, nulla si ferma) |

**Regole.** Un modello fissato viene ricaricato quando il router lo scarica (per fare spazio, o perché è
terminato), al massimo qualche volta prima che Corral rinunci; uno che scarichi tu resta scaricato. Un
modello con un tempo di inattività viene scaricato dopo quei minuti senza richieste (uno fissato mai). Le
GPU scelgono dove va un modello (`--device`, e la ripartizione tra più GPU). Fissato e inattività valgono
subito per il router in esecuzione, le GPU dal suo prossimo avvio. L'editor del profilo mostra e modifica
le stesse regole nella tabella dei modelli. La dashboard del router, la sala controllo e
`corral load`/`unload` caricano e scaricano per conto di Corral, così uno scaricamento chiesto da te non è
preso per un'espulsione e un modello fissato non gli va contro.

**Avviare un altro modello** (a): Corral stima quanto serve al modello (ciò che il router ha misurato,
altrimenti llama-fit-params, altrimenti la dimensione del file) rispetto alla memoria libera ora. Se ci
sta parte; se ci sta scaricando altri modelli li elenca (prima quelli usati meno di recente, mai uno
fissato) e chiede; se non ci sta propone un preset più leggero del modello, di avviarlo comunque o di
annullare. Dove la memoria libera della GPU non si legge (per esempio AMD o Intel via Vulkan) avvia il
modello e lascia decidere a `--fit` di llama.cpp.

**Avvisi**: un crash (anche di un server preso in carico da questo Corral), la memoria esaurita, un modello espulso per fare spazio o che non si carica, una
coda che continua a crescere, i riavvii abbandonati, un modello fissato ricaricato o uno inattivo
scaricato. Compaiono come notifica in qualsiasi schermata (i più gravi anche sul desktop) e restano
elencati nella sala controllo; sono conservati in `events.jsonl`, i numeri di ogni modello in `history/`.

Chiudere Corral (Ctrl+C, da qualsiasi schermata) ferma solo i server che ha avviato lui e che non sono
segnati «lascia attivo» (k), tutti insieme; prima chiede, e mostra quali restano. I server di un altro Corral, di `corral start --foreground` e di un servizio
restano attivi, e un server avviato altrove compare qui entro pochi secondi.

## Tasti

Una lettera vuol dire la stessa cosa in ogni schermata che ha quell'azione: invio apre, esc o q torna
indietro senza fermare né cancellare nulla, Ctrl+C esce da ogni schermata, dashboard comprese (prima
chiede, se dei server si fermerebbero; in una dashboard s ferma il server), ? o F1 elenca i tasti della
schermata, a avvia, s ferma, r riavvia, x toglie, n nuovo, e esporta, c copia, d dettagli (negli editor:
ripristina default, che tiene l'API key, l'host e l'mmproj), / filtra, spazio pausa. Su Windows tasti e
caratteri scritti con AltGr (`[ ] @ # { }` sulle tastiere italiana, tedesca o francese) funzionano
ovunque.

Da 0.6: la stima della memoria è su m (era v), l'INI di un profilo su i (era v), i preset orfani su X
(era o), la pausa di un log su spazio (era p); v è la sala controllo ovunque; uscire da una dashboard non
ferma più il server (lo fa s). Avviare un modello già in esecuzione chiede se aprire la sua dashboard o
avviarne un'altra copia.

## API key per client

Sulla riga «API key (generale, per client)» di un preset o delle opzioni del router di un profilo, invio
apre le sue chiavi: una generale (tua, un valore qualsiasi) e una per client, generata (n nuova,
r rinomina, x revoca, c copia). Le config esportate per un client usano la sua chiave, altrimenti quella
generale, anche per il router di un profilo che gira su un altro computer (se il Corral di quell'host è
aggiornato; uno più vecchio manda una sola chiave, che riceve ogni formato, e la schermata
dell'esportazione lo dice). Revocare la chiave di un client lascia funzionare gli altri. Le chiavi arrivano
a llama-server in un file che solo tu puoi leggere (`run/keys/` nella cartella dati, `--api-key-file`; su
Windows la sua cartella riceve un'ACL del solo proprietario), mai sulla riga di comando; dopo una modifica
Corral propone di riavviare il server, che le legge all'avvio. Una chiave copiata mostra nell'avviso solo
il suo inizio. llama-server non scrive nel log quale chiave ha usato una richiesta.

## Altri strumenti

- **Arena** (r nel menu): lo stesso prompt a 2–4 modelli attivi (server singoli, modelli di un router,
  server di altri host), le risposte in streaming affiancate, ognuna con tempo al primo token, token/s,
  token e motivo della fine; t imposta prompt di sistema, temperatura, token massimi e «uno alla volta»
  (velocità corrette su una sola GPU), c copia una risposta, e salva il confronto in markdown in
  `export/arena/`.
- **Confronto dei benchmark**: tab passa, nella schermata dei benchmark, tra lo storico, ogni
  configurazione tra le build di llama.cpp (la variazione dalla build precedente, ▲/▼), e le
  quantizzazioni e i preset di un modello affiancati.
- **Speculative decoding**: nell'editor del preset, invio sul modello draft propone solo i modelli locali
  che possono fare da draft a questo (stesso tokenizer, molto più piccoli, i migliori prima), invio sul
  tipo speculative i valori che questo llama.cpp conosce; b su quelle righe avvia il modello con e senza
  draft e mostra l'accelerazione.
- **Aggiornamenti di llama.cpp** (installazioni): u installa accanto la build più recente della release
  attiva, controlla che parta e ci passa; z torna all'installazione usata prima (la più nuova resta).
- **Disco** (D nell'elenco dei modelli): lo spazio per sorgente (la cartella di Corral, le cartelle extra,
  le cache di llama.cpp e Hugging Face, LM Studio), lo stesso file tenuto in più posti (l li unisce con un
  hard link sullo stesso disco, x ne elimina uno), i modelli non avviati da N giorni (g).
- **Elenco dei modelli**: * segna un preferito (in cima all'elenco), t imposta etichette tue, / filtra per
  nome, cartella, quantizzazione ed etichette.
- Eliminare o ricompilare qualcosa che un server attivo usa viene rifiutato, con la proposta di fermarlo
  prima. Importare un preset condiviso mostra prima ciò che va oltre il modo in cui gira il modello
  (argomenti extra, host, API key, host RPC, file) e non lo seleziona.
- La ricerca su Hugging Face, i file di un repo e le news giudicano se un modello ci sta con la memoria
  libera ora, accanto ai modelli già attivi.

## Da terminale

```sh
corral start qwen3-8b --preset lungo   # un modello (anche solo una parte del nome); aspetta che sia pronto
corral start --profile coding          # un profilo multi-modello (già attivo: dice dove; --another ne avvia una copia)
corral status                          # i server attivi e i modelli di ogni router (--json per gli script)
corral ps                              # ogni modello: memoria e sua fonte, contesto, slot, coda, tok/s
corral top                             # richieste IN CORSO+CODA e tok/s, ogni 2 s (--once: un'occhiata)
corral models                          # i modelli con i loro preset, e i profili
corral load coding qwen3-coder         # carica (o scarica) un modello di un profilo attivo: id o nome del file
corral restart qwen3                   # ferma e riavvia, con il preset con cui era partito
corral stop Q8_0                       # per nome, nome del file del modello, porta o pid (vince il pid); --pid N, --all
corral service install --profile coding   # parte con il computer e riparte se cade
corral service list
corral service remove coding
```

I servizi usano systemd (Linux), launchd (macOS) e l'Utilità di pianificazione (Windows). Su Linux, per
farli partire anche senza accedere, serve `loginctl enable-linger`. `corral stop` ferma davvero il server
di un servizio, fino al prossimo avvio; `corral restart` rifiuta il server di un servizio e indica il
comando che riavvia il servizio; mentre un servizio gira valgono le regole del suo profilo (fissato,
inattività). Un server avviato da terminale compare nella sala controllo della prossima interfaccia
aperta, e viceversa.

Su Windows un servizio è un'attività nella cartella `Corral` dell'Utilità di pianificazione che avvia
direttamente `corral.exe` quando accedi (`corral --home DIR start … --foreground --service corral-NOME`):
niente script, niente console nascosta, e all'accesso può comparire per un attimo una finestra di console.
Se il server cade o non parte, Corral riprova 3 volte, a un minuto di distanza; uno stop chiesto da te non
viene ritentato. Ciò che stampa va in `logs/service-corral-NOME.log`. Un nuovo `corral service install`
sostituisce un servizio più vecchio con lo stesso nome, compreso uno script della 0.6 nella cartella
Esecuzione automatica, e `service list` e `remove` gestiscono anche i tipi vecchi.

> **Windows Defender** può segnalare un `corral.exe` non firmato che si registra per partire all'accesso
> (una versione precedente è stata messa in quarantena come `Behavior:Win32/Persistence.A!ml`). Questa
> versione non è ancora stata provata con una vera attività pianificata. Se Defender la segnala, usa una
> release firmata o compila Corral tu, o non usare il servizio.

`corral ps --json` dà tutto l'albero con la sua memoria (ogni dato con la sua fonte, `null` quando non si
sa); `corral status --prom` stampa il formato testo di Prometheus, una serie per server o modello con le
etichette `server`, `pid`, `model` e `host`, e solo i valori noti: `corral_server_up`,
`corral_server_start_time_seconds`, `corral_model_state`, `corral_requests_processing`,
`corral_requests_deferred`, `corral_requests_total`, `corral_prompt_tokens_total`,
`corral_tokens_predicted_total`, `corral_tokens_predicted_seconds_total`, `corral_slots`,
`corral_slots_busy`, `corral_context_used_tokens`, `corral_context_size_tokens`,
`corral_generation_tokens_per_second`, `corral_prompt_tokens_per_second`, `corral_memory_bytes` (etichette
`device`: gpuN, gpus, ram, e `source`), `corral_gpu_memory_used_bytes`, `corral_gpu_memory_total_bytes`,
`corral_ram_available_bytes`. Il JSON di `status --json` e `models --json` è lo stesso in entrambe le
lingue: lo leggono gli script e il Corral degli altri computer.

## Via SSH

Corral funziona anche dentro una sessione SSH: la copia passa dal terminale (OSC 52), «o» mostra il
tunnel da aprire sul tuo computer (`ssh -L 8080:127.0.0.1:8080 …`), e se la connessione cade i server
restano attivi: li ritrovi alla prossima apertura.

## Host remoti

«host remoti» (h nel menu) elenca gli host di `~/.ssh/config` e usa il tuo `ssh`, con le sue chiavi,
l'agent e i ProxyJump. Di un host vedi le GPU, i server attivi, i modelli e i profili:

- invio su un modello o un profilo lo avvia sull'host e lo collega qui con un tunnel (`ssh -L`): la
  dashboard, la prova del prompt e le config esportate per OpenCode e Qwen Code usano `127.0.0.1` di
  questo computer; log e GPU arrivano sulla stessa connessione;
- invio su un server attivo lo collega, s lo ferma sull'host;
- o apre in questo terminale il Corral dell'host, per scaricare modelli o installare llama.cpp lì;
- u ci copia questo Corral in `~/.local/bin`, se l'host ha lo stesso sistema e processore.

Serve l'accesso con una chiave, senza password (`ssh-copy-id host`), e una shell POSIX sull'host
(Linux o macOS). Uscire da Corral chiude solo i tunnel: i server restano sull'host.

## Un modello su più computer (RPC)

Un modello che non sta nelle tue GPU può usare anche quelle di altri computer. Nel preset, «GPU di
altri host (RPC)» (sezione memoria) sceglie uno o più host di `~/.ssh/config`. All'avvio Corral apre
su ognuno, via ssh, il server RPC di llama.cpp (`corral rpc`, in ascolto solo su `127.0.0.1`
dell'host, perché non chiede password) e passa a llama-server `--rpc` con i tunnel: una parte dei
layer va sulle GPU degli host, che la dashboard mostra con il loro nome. La prima volta i pesi
passano in rete, poi ogni host li tiene in cache (`~/.cache/llama.cpp/rpc`).

- Sugli host serve Corral (u nella schermata dell'host) con un llama.cpp che abbia l'RPC: le release,
  o le build da sorgente di Corral 0.5.0 in poi. Meglio la stessa versione ovunque: Corral avvisa se
  è diversa.
- Se un host ha anche una GPU integrata, Corral presta solo quelle dedicate.
- Il server vive con i collegamenti: da terminale serve `corral start … --foreground` (va bene anche
  come servizio), e «lascia attivo all'uscita» non c'è. Se un host cade, il server non riparte da
  solo.

## Dati

Nella cartella dati: `state.json` (preset, profili, impostazioni), `installs/`, `models/`, `logs/`,
`routers/` (gli INI dei profili multi-modello), `export/` (le config salvate per i client, i confronti
dell'arena), `run/` (i server attivi, i file delle API key), `history/` ed `events.jsonl` (i numeri di
ogni modello, gli avvisi), `cache/`. Più finestre di Corral, comandi e servizi possono salvare
`state.json` insieme: ogni salvataggio si fonde con ciò che gli altri hanno salvato.

## Sviluppo

Il codice è su tre livelli: `src/*.rs` è la logica (installazioni, modelli, preset, server e i loro log,
router, host remoti, benchmark, ottimizza, i comandi), senza nulla che disegni sul terminale; `src/tui/`
contiene le schermate, che chiamano quella logica e disegnano ciò che contiene; `src/common/` è ciò che
condividono (percorsi, stato salvato, HTTP, processi, la palette).

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt
cargo llvm-cov --ignore-filename-regex 'fake(_tool)?\.rs' --summary-only   # coverage (cargo install cargo-llvm-cov)
```

I test non toccano né la rete né i tuoi dati: sotto `cargo test` la cartella dati e la home sono
cartelle temporanee, ogni richiesta web va a un finto server locale (Hugging Face, GitHub, feed RSS), e
llama.cpp e ssh sono finti anche loro (`src/fake.rs`): schermate, comandi, server, router, host remoti e
tunnel girano davvero, contro quei finti, anche su Windows, dove `examples/fake_tool.rs` fa le veci degli
script di shell dei finti (`cargo test` lo compila; i finti host vogliono lo `sh` di Git for Windows). Le schermate si provano disegnandole
nel `TestBackend` di ratatui con tasti e clic simulati (`src/tui/tests.rs`);
`CORRAL_SHOW=1 cargo test tui:: -- --nocapture --test-threads 1` stampa ogni schermata disegnata.
Con un llama.cpp e un modello veri:
`CORRAL_TEST_BIN=<cartella bin> CORRAL_TEST_MODEL=<file.gguf> cargo test real_tune -- --ignored --nocapture`
prova «ottimizza» per davvero.

Ogni testo è scritto nelle due lingue nel punto in cui si usa: `tr!("Start", "Avvia")`, o
`trf!("{n} models", "{n} modelli")` per un testo con dei valori dentro; le tabelle usano coppie
`[inglese, italiano]` lette con `lang::pick` (vedi `src/lang.rs`). I test sono scritti sui testi italiani
e girano in italiano; un test disegna il menu in inglese.

La CI esegue gli stessi controlli su Linux, macOS e Windows, una compilazione con Rust 1.88, la
coverage (esclusi i finti), che non deve scendere sotto l'85% delle righe, e `cargo audit` sulle dipendenze (vulnerabilità note).
Gira su main e sulle pull request, non per una modifica al solo README o alle licenze.
Una release è un commit che imposta la versione in `Cargo.toml` e in cima a entrambi i changelog, più un tag
`vX.Y.Z` su quel commit: il workflow Release crea la release su GitHub con le note di quella versione e ci
allega le build.
Le novità di ogni versione stanno in [CHANGELOG.it.md](CHANGELOG.it.md) ([in inglese](CHANGELOG.md)),
che Corral mostra anche nelle news.

## Licenza

A tua scelta, [MIT](LICENSE-MIT) o [Apache 2.0](LICENSE-APACHE). Salvo indicazione contraria, ogni
contributo inviato a questo progetto è concesso con le stesse due licenze.
