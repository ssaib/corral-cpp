# Novità di Corral

[English](CHANGELOG.md) · **Italiano**

Mostrate nella sezione news (fonte «Corral»): ogni versione è un titolo `## versione — data — in breve`
seguito dalle sue righe `- …`. Le due versioni del file elencano le stesse versioni, con le stesse date.

## 0.7.0 — 2026-12-18 — sala controllo, regole multi-modello, ps/top, chiavi per client
- Sala controllo (v dal menu, dalle dashboard e dagli editor, o un clic sul contatore dei server in alto) al posto di «server attivi»: i totali, una mappa della memoria di ogni GPU e della RAM con un segmento per ogni modello che la occupa (misurata da llama.cpp, dal driver o stimata: «n/d» quando non si sa, mai 0), tutti i server in un albero con i modelli di ogni profilo multi-modello sotto di lui, e i dettagli di quello selezionato: file, quantizzazione e preset, velocità, richieste, memoria, le sue righe di log; h il suo storico (24 h, 7 giorni, 30 giorni), ! gli ultimi avvisi.
- Dalla sala controllo: carica e scarica i modelli di un router (l, u), riavvia (r), ferma (s, S per tutti), copia l'URL, prova un prompt, modifica il preset o il profilo. a avvia un altro modello dopo un controllo della memoria: parte se ci sta, altrimenti propone di scaricare prima i modelli usati meno di recente (mai uno fissato) o di usare un preset più leggero.
- Regole per i modelli di un profilo multi-modello, nella sala controllo (p, i, g) e nell'editor del profilo: fissato (ricaricato se viene scaricato), scarica dopo N minuti di inattività, quali GPU. Fissato e inattività valgono subito per un router in esecuzione, anche quello di un servizio; le GPU al suo prossimo avvio.
- Avvisi: un crash, la memoria esaurita, un modello espulso o che non si carica, una coda che cresce, i riavvii abbandonati compaiono come notifiche in ogni schermata (anche sul desktop i più gravi) e restano elencati nella sala controllo; i numeri di ogni modello vengono conservati per il suo storico.
- [ e ] sulla dashboard di un server aprono al suo posto quella del server attivo precedente o successivo, senza fermare nulla. Le dashboard si aprono compatte (un riassunto sopra il log, d per i dettagli) con il nome del server nel titolo.
- Dashboard del router: carica e scarica per conto di Corral (uno scaricamento chiesto lì non è preso per un'espulsione, e un modello fissato non viene ricaricato contro la tua scelta); cifre e clic selezionano soltanto un modello, e invio chiede prima di scaricarne uno che sta servendo richieste.
- API key per client: un preset o un profilo multi-modello può dare a ogni client (Open WebUI, Continue, aider, un telefono…) una chiave generata tutta sua, da revocare senza toccare le altre (invio sulla riga dell'API key: n nuova, r rinomina, x revoca, c copia); le esportazioni per i client la usano. Le chiavi arrivano a llama-server in un file privato, mai sulla riga di comando.
- Uscire da una dashboard (esc, q) non ferma più il server: lo ferma s, Ctrl+C chiede prima. Chiudere Corral con server attivi chiede (fermarli, lasciarli attivi, annullare) e ferma solo i server che ha avviato lui: quelli di un altro Corral, di `corral start --foreground` e di un servizio restano attivi; un server rimasto da un Corral chiuso di forza viene preso in carico. Un server avviato altrove compare entro pochi secondi.
- Avviare un modello già in esecuzione chiede: la sua dashboard, un'altra copia o annulla. Modificare un preset o un profilo in esecuzione propone di riavviarlo; un riavvio usa il preset con cui il server era partito.
- Tasti: stima memoria su m (era v), INI del profilo su i (era v), preset orfani su X (era o), pausa su spazio (era p); v è la sala controllo ovunque; ? o F1 mostra i tasti di ogni schermata.
- Nuovo `corral ps [--json]`: tutti i modelli attivi ad albero, quelli di ogni router sotto di lui, con la memoria che ognuno occupa sulle GPU e in RAM e da dove viene il dato, il contesto usato, gli slot, la coda e i token/s; poi le GPU e la RAM libera.
- Nuovo `corral top [--once]`: richieste e token/s di ogni server e modello, ogni 2 s, in testo semplice (anche via SSH e negli script).
- Nuovi `corral load <profilo> <id-modello>` / `corral unload …` per i modelli di un profilo multi-modello attivo, e `corral restart <nome|porta|pid>`, che riavvia il server con il preset con cui era partito.
- `corral status` elenca i modelli di ogni router; `status --json` aggiunge `models` e `owner`; nuovo `corral status --prom`: le metriche dei server e dei modelli nel formato testo di Prometheus, con le etichette server, model e host, solo i valori noti.
- `corral stop`: un pid vale più della porta di un altro server, `--pid N` per gli script, dice quando un server è ancora attivo; il server di un servizio resta fermo, e le regole di un profilo valgono mentre un servizio gira.
- Windows: `corral service install` crea un'attività dell'Utilità di pianificazione: parte all'accesso senza finestra e riavvia il server se cade (3 volte, a un minuto l'una dall'altra); i servizi delle versioni precedenti (cartella Esecuzione automatica) sono elencati, sostituiti da una nuova installazione e tolti da `corral service remove`.
- Nuova arena (menu › r): lo stesso prompt a 2–4 modelli attivi (server singoli, modelli di un router, server degli host), le risposte in streaming affiancate con tempo al primo token, token/s, token e motivo della fine; prompt di sistema, temperatura, token massimi e «uno alla volta» per velocità corrette su una sola GPU (t); copia di una risposta, salvataggio del confronto in markdown.
- Benchmark: due nuove viste (tab): ogni configurazione tra le build di llama.cpp con la variazione dalla build precedente (▲/▼), e le quantizzazioni e i preset di un modello affiancati; la schermata dice anche se l'ultimo aggiornamento ha reso questo preset più veloce o più lento. I risultati ricordano preset e build.
- Speculative decoding nell'editor del preset: la scelta del modello draft propone solo i modelli locali che possono fare da draft a questo (stesso tokenizer, molto più piccoli, i migliori prima), quella del tipo speculative i valori che questa build conosce, ognuno spiegato; b su quelle righe misura il modello con e senza draft e mostra l'accelerazione.
- Config dei client: nuove esportazioni per Open WebUI, Continue, Cline/Roo Code e aider; il contesto dichiarato per modello è quello di uno slot quando gli slot non condividono la KV cache; gli script delle variabili d'ambiente proteggono bene le API key.
- Aggiornamenti di llama.cpp: u nelle installazioni scarica accanto la build più recente della release attiva, controlla che parta e ci passa; z torna all'installazione usata prima. Reinstallare una release non cancella più prima quella vecchia: la nuova viene scambiata solo quando è completa.
- Disco (D nell'elenco dei modelli): lo spazio per sorgente (la cartella di Corral, le cartelle extra, le cache di llama.cpp e Hugging Face, LM Studio), lo stesso file tenuto in più posti (unito con un hard link sullo stesso disco, o eliminato), i modelli non avviati da N giorni.
- Elenco dei modelli: i preferiti in cima (*), etichette tue (t) e un filtro (/) su nome, cartella, quantizzazione ed etichette.
- Eliminare un modello o un'installazione, o ricompilarla, mentre un server attivo la usa viene rifiutato, con la proposta di fermare prima quei server.
- Importare un preset condiviso non lo seleziona più e mostra prima ciò che va oltre il modo in cui gira il modello (argomenti extra, host, API key, host RPC, file); i percorsi che qui non esistono vengono tolti.
- Cosa ci sta adesso: la ricerca su Hugging Face, i file di un repo e le news giudicano un modello con la memoria libera ora, accanto ai modelli già attivi, e la quantizzazione consigliata la segue mentre la schermata è aperta.
- La stima di memoria e «ottimizza» lasciano spazio all'mmproj (vision) e al modello draft; i benchmark con i layer su GPU in automatico non esauriscono più la memoria.
- Hugging Face: quantizzazioni TQ1_0/TQ2_0, FP8, NVFP4 e MXFP4, una quantizzazione sconosciuta divisa in parti è una sola scelta, file con #, % o spazi nel nome, una cartella scaricata da un altro branch continua a usarlo. Un modello che non si può sostituire perché un server lo tiene aperto conserva i dati scaricati: il tentativo successivo finisce senza riscaricare.
- Più finestre di Corral, comandi e servizi possono salvare insieme: ogni salvataggio si fonde con ciò che gli altri hanno salvato, e state.json non può restare troncato.
- Server più solidi: raggiunti su 0.0.0.0 e su indirizzi IPv6; indirizzo, porta e API key letti dalla riga di comando finale (`--port` negli argomenti extra, `--api-key-file`); due server avviati insieme non prendono mai la stessa porta né lo stesso log; un server fermato apposta non viene riavviato come se fosse crashato; uno stop forzato di un router termina anche i processi dei suoi modelli.
- Windows: il pid di un server viene verificato con l'ora di avvio prima di considerarlo attivo o di terminarlo; togliere un'installazione appena fermato il suo server, o un file che un antivirus sta esaminando, aspetta un momento invece di fallire; le porte riservate dal sistema vengono saltate.
- Più leggero: un solo campionatore GPU per tutti i server; le metriche dei modelli di un router lette ogni 5 s, così i modelli inattivi non restano svegli; la memoria GPU che il driver non sa dire (Windows WDDM) risulta n/d, non 0; un log lungo rilegge l'inizio e gli ultimi 256 KiB; cartelle dei modelli e server rimasti attivi si leggono in background.
- Correzioni minori: le build con jinja spento di default ricevono --jinja quando il preset lo vuole; un GGUF malformato non può far chiudere Corral; importare due cartelle di llama.cpp con lo stesso nome le tiene entrambe; un profilo multi-modello avvisa quando il preset di un modello usa le GPU di altri computer.
- `corral --help` elenca i nuovi comandi, i formati dei client, l'arena, la schermata del disco e l'aggiornamento con ritorno indietro delle installazioni.
- Test: tutta la suite, finti llama.cpp e ssh compresi, gira anche su Windows.

## 0.6.0 — 2026-11-23 — menu a card, ottimizza, aiuto dei parametri
- Inglese e italiano: l'interfaccia, i comandi, gli aiuti e queste novità parlano inglese, o italiano con CORRAL_LANG=it o un locale di sistema italiano.
- Menu principale ridisegnato: l'hardware in alto, poi le azioni come card raggruppate (modelli, server, sistema), ognuna con il suo stato (modelli locali, server attivi, news da leggere, installazioni…); frecce, Tab, la lettera della card o un clic.
- Ottimizza (o nel menu o nell'editor del preset): tre preset del modello pensati per questo computer. lite lascia libero un quarto della VRAM, normal tiene fino a 32k di contesto tutto in GPU se ci sta, max il contesto più lungo che entra. Ognuno è dimensionato da llama-fit-params e misurato con llama-bench (pp512 e tg128), poi salvato come preset «lite», «normal» e «max».
- Aiuto dei parametri: sotto la tabella del preset un riquadro spiega sempre il parametro selezionato, con flag e default; ? apre la spiegazione completa con un consiglio pratico. Anche per le opzioni dei profili multi-modello.
- Nuovi parametri del preset: «VRAM da lasciare libera» (--fit-target) e «contesto minimo dell'auto-fit» (--fit-ctx).
- Il benchmark passa a llama-bench anche batch, ubatch, ripartizione tra GPU, esperti MoE in RAM e override dei tensori del preset.
- Interfaccia rifinita: una barra in alto con il percorso, l'installazione e i server attivi, i tasti in basso; pannelli dai bordi neutri che si colorano solo quando dicono qualcosa (focus, attivo, errore), titoli in minuscolo, finestre di dialogo sopra lo schermo attenuato, notifiche con una striscia colorata. La dashboard del server usa lo stesso telaio, con lo stato in una riga.
- Tasti sempre in vista: quando le scorciatoie di una schermata non stanno in una riga il footer ne usa due, ed Esc non è mai quello che resta fuori (le dashboard lo perdevano).
- Colori: NO_COLOR li spegne (grassetto, attenuato e video inverso segnano ancora ciò che conta), i terminali senza colori a 24 bit (Apple Terminal, la console Linux, rxvt, GNU screen) ricevono il più vicino dei 256, e COLORTERM=truecolor forza i 24 bit.
- Più sicuro: i caratteri di controllo nei testi che arrivano da fuori (feed, metadati di un GGUF nel log di un server, la risposta di un modello, i dati di un altro host) non arrivano più al terminale, dove una sequenza di escape potrebbe scrivere negli appunti o cancellare lo schermo; i nomi dei file scaricati non possono contenerli; una riga del log di un server non può fingersi un messaggio di Corral verso un altro computer; la cartella dei log è leggibile solo dal suo proprietario, e una chiave API rimasta sulla riga di comando non viene scritta nel log.
- `corral status` e `corral stop` non scambiano più un altro programma per un server: dopo un riavvio il vecchio pid di un server può appartenere ad altro, che `stop --all` uccideva.
- `corral service install` anche su Windows: uno script nella cartella Esecuzione automatica avvia il server quando accedi, in una finestra ridotta a icona.
- Su Mac la dashboard mostra anche la GPU (Apple Silicon): la memoria in uso e quanto è occupata.
- ratatui 0.30: le dipendenze non hanno più avvisi noti (`cargo audit`).
- `corral --version`; ogni release su GitHub ha una build per Linux (x86_64 e ARM64, statica), macOS e Windows.
- Quando un server non parte, il motivo mostrato è la causa vera e non il «exiting due to…» che la segue; con un'architettura che il llama.cpp installato non conosce, suggerisce di aggiornarlo.
- Test: ogni schermata, i comandi, i server, il router e gli host remoti sono provati contro un finto llama.cpp, un finto ssh e un finto web, senza rete e senza toccare i dati; la CI misura la coverage (oltre l'85% delle righe).

## 0.5.0 — 2026-11-14 — un modello su più computer (RPC)
- Un modello può usare anche le GPU di altri computer: nel preset, «GPU di altri host (RPC)» sceglie gli host di ~/.ssh/config, e all'avvio llama-server riceve `--rpc` con i tunnel verso i loro server RPC.
- Su ogni host Corral avvia il server RPC di llama.cpp solo su 127.0.0.1, raggiungibile dal tunnel ssh, con la cache dei pesi, e lo ferma quando il collegamento finisce; se l'host ha anche una GPU integrata presta solo quelle dedicate.
- Le GPU prestate compaiono nella dashboard con il nome dell'host; una versione diversa di llama.cpp sull'host viene segnalata.
- Le build da sorgente includono l'RPC (`-DGGML_RPC=ON`) e il server RPC.
- `corral start` con un preset che usa altri host vuole `--foreground` (va bene anche come servizio).

## 0.4.0 — 2026-11-14 — host remoti via SSH
- Host remoti: gli host di ~/.ssh/config, raggiunti con il tuo ssh (chiavi, agent, ProxyJump); di ognuno le GPU, i server attivi, i modelli e i profili.
- Un server di un altro computer si collega qui con un tunnel: dashboard, prova del prompt e config per OpenCode e Qwen Code come per un server locale, con log e GPU dell'host.
- Da qui si avvia e si ferma un server sull'host; «o» apre in questo terminale il Corral dell'host, «u» ci copia questo Corral se l'host ha lo stesso sistema e processore.
- Comandi: `corral models` elenca i modelli con i loro preset e i profili. `corral status --json` ora è un oggetto: la versione, il sistema, le GPU e i server in `servers` (prima era solo l'elenco dei server).

## 0.3.0 — 2026-11-14 — comandi, servizi, SSH, riavvio automatico
- Comandi senza interfaccia: `corral start`, `corral status` (anche in JSON) e `corral stop` avviano, elencano e fermano modelli e profili, anche dagli script.
- Servizi: `corral service install` fa partire un modello o un profilo con il computer e lo riavvia se cade (systemd su Linux, launchd su macOS).
- Via SSH: «o» copia l'indirizzo e mostra il tunnel da aprire sul tuo computer; se la connessione cade i server restano attivi e il prossimo Corral li riprende.
- Riavvio automatico: un server che va in crash dopo essere partito riparte da solo, al massimo 3 volte in 5 minuti.
- Chiave API: non si vede più nell'elenco dei processi né nei log; state.json, i file dei server e le config esportate sono leggibili solo da te, un preset esportato non la contiene, e Corral avvisa se un server è raggiungibile in rete senza chiave.
- GPU nella dashboard: oltre alla memoria, utilizzo, temperatura e consumo (NVIDIA e AMD).
- Notifiche sul desktop, o del terminale anche via SSH, quando finiscono download, build e benchmark e quando un server cade.

## 0.2.0 — 2026-11-13 — multi-modello, agent e flussi, news
- Multi-modello: profili con più modelli su un solo endpoint (llama-server in modalità router), ognuno col suo preset di Corral; caricati all'avvio o alla prima richiesta, con limite di modelli insieme e margine di memoria.
- Dashboard del router: stato di ogni modello, carica/scarica con un clic, token/s per modello, prova di un prompt, log dei modelli figli.
- Agent e flussi: ricette per agent di coding, multi-agent (orchestratore + worker), RAG (chat + embedding + reranker), vision e agent nella Web UI con i tool integrati e i server MCP.
- Export delle config per OpenCode, Qwen Code, Python (OpenAI SDK, LangChain, CrewAI) e variabili d'ambiente, con un test di ogni modello (tool calling, embedding, rerank).
- Preset: nuovo parametro «uso del modello» (chat, embedding, reranker) e pooling per gli embedding.
- News: build e release di llama.cpp (con installazione diretta), nuovi modelli GGUF dei quantizzatori più noti filtrati per il tuo hardware, notizie IA da feed RSS modificabili, novità di Corral.
- Rimossa la vecchia versione Python: run.sh ora compila e avvia Corral.
- Più sicuro: un nome «..» per una build non può più cancellare la cartella dati; state.json si salva senza rischio di restare a metà, e uno illeggibile viene messo da parte invece di essere sovrascritto.
- Niente più crash con terminali stretti; i link delle news si aprono solo se sono pagine web; rinominare un preset aggiorna i profili multi-modello che lo usano, ed eliminarlo è bloccato finché un profilo lo usa.

## 0.1.0 — 2026-11-13 — Corral in Rust
- Riscrittura in Rust di llama-manager per Linux, macOS e Windows, con interfaccia a schermo intero usabile da tastiera e mouse e schermata di avvio.
- Installazioni di llama.cpp: release precompilate per sistema e GPU, build da sorgente, cartelle importate, aggiornamento all'ultima build.
- Modelli: ricerca e download da Hugging Face con ripresa, suggeriti per il tuo hardware, cartelle extra e altre sorgenti (cache HF, LM Studio).
- Preset con nome per modello, stima della memoria con llama-fit-params, benchmark con llama-bench.
- Dashboard live: avvio, slot, throughput, metriche, log filtrabile, prompt di prova; server in background ripresi al riavvio e fermati in modo ordinato all'uscita.
