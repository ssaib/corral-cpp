//! What each parameter does, for the preset editor and the router options: one line always shown
//! under the table, and a longer explanation with a practical tip behind `?`.

use crate::lang::{Text, pick};
use crate::preset::{Field, Flag};

/// (key, one line, the longer explanation), each as [English, Italian]. Keys of `preset::FIELDS` and
/// `router::OPTS`; the ones both have (host, port, api_key, extra) mean the same thing in both.
static HELP: &[(&str, Text, Text)] = &[
    // -- base
    (
        "alias",
        [
            "the model's name in the APIs: what clients see in /v1/models and send as «model»",
            "nome del modello nelle API: quello che i client vedono in /v1/models e mandano in «model»",
        ],
        [
            "By default it's the file name without the quantization. Change it if a client (OpenCode, Qwen Code, an \
             SDK) expects a precise name, or to tell apart two presets of the same model.",
            "Di default è il nome del file senza la quantizzazione. Cambialo se un client (OpenCode, Qwen Code, un \
             SDK) si aspetta un nome preciso, o per distinguere due preset dello stesso modello.",
        ],
    ),
    (
        "mmproj",
        [
            "multimodal projector: the file that lets the model see images (and hear audio)",
            "proiettore multimodale: il file che fa vedere al modello le immagini (e sentire l'audio)",
        ],
        [
            "Vision models (Qwen2.5-VL, Gemma 3, SmolVLM…) have an mmproj-*.gguf file, usually in the same folder. \
             Without it the model works on text only. It takes extra memory: the estimate and «optimize» keep room \
             for it (and for the draft model).",
            "I modelli vision (Qwen2.5-VL, Gemma 3, SmolVLM…) hanno un file mmproj-*.gguf, di solito nella stessa \
             cartella. Senza, il modello lavora solo a testo. Occupa memoria in più: la stima e «ottimizza» gli \
             lasciano spazio (e lo stesso per il modello draft).",
        ],
    ),
    (
        "host",
        [
            "the address the server listens on: 127.0.0.1 from this computer only, 0.0.0.0 from the whole network",
            "indirizzo su cui il server ascolta: 127.0.0.1 solo da questo computer, 0.0.0.0 da tutta la rete",
        ],
        [
            "With 127.0.0.1 the server is reachable only from here, or through an ssh tunnel. With 0.0.0.0 anyone on \
             your network reaches it: then set an API key too.",
            "Con 127.0.0.1 il server si raggiunge solo da qui, o da un tunnel ssh. Con 0.0.0.0 lo raggiunge \
             chiunque nella tua rete: in quel caso imposta anche una API key.",
        ],
    ),
    (
        "port",
        [
            "the server's TCP port (http://host:port/v1); if it's taken, Corral uses the first free one",
            "porta TCP del server (http://host:porta/v1); se è occupata Corral usa la prima libera",
        ],
        [
            "Many clients try 8080; 11434 is Ollama's, handy with clients made for Ollama. Two servers at once need \
             different ports: Corral moves the taken one by itself and tells you.",
            "Molti client provano 8080; 11434 è quella di Ollama, utile con i client fatti per Ollama. Due server \
             insieme hanno bisogno di porte diverse: Corral sposta da solo quella occupata e te lo dice.",
        ],
    ),
    (
        "api_key",
        [
            "the key clients must send (Authorization: Bearer …), a general one and one per client; empty = no \
             protection",
            "chiave che i client devono mandare (Authorization: Bearer …), una generale e una per client; vuota = \
             nessuna protezione",
        ],
        [
            "A must if the server listens on the network. Enter opens the keys: a general one, and a generated key \
             for each client (Open WebUI, Continue, a phone…), to revoke one without touching the others; the \
             client exports use their own. llama-server doesn't log which key a request used. Corral passes the \
             keys in a file only you can read, keeps them out of the process list and the logs, and leaves them \
             out of exported presets.",
            "Indispensabile se il server ascolta in rete. Invio apre le chiavi: una generale e una generata per \
             ogni client (Open WebUI, Continue, un telefono…), da revocare senza toccare le altre; le esportazioni \
             per i client usano la loro. llama-server non registra quale chiave ha usato una richiesta. Corral \
             passa le chiavi in un file leggibile solo da te, le tiene fuori dall'elenco dei processi e dai log e \
             le toglie dai preset esportati.",
        ],
    ),
    // -- memoria
    (
        "device",
        [
            "which GPUs to load the model on: empty = all, none = CPU only",
            "su quali GPU caricare il modello: vuoto = tutte, none = solo CPU",
        ],
        [
            "The names are llama-server --list-devices' ones (Vulkan0, CUDA0…). Use it to leave out a slow integrated \
             GPU, or to give one GPU to a model and the other to a second server. More devices: separate them with \
             commas.",
            "I nomi sono quelli di llama-server --list-devices (Vulkan0, CUDA0…). Serve a escludere una GPU \
             integrata lenta, o a dare una GPU a un modello e l'altra a un secondo server. Più dispositivi: \
             separali con la virgola.",
        ],
    ),
    (
        "ngl",
        [
            "how many of the model's layers sit in VRAM: auto, all or a number; the rest run on the CPU",
            "quanti layer del modello stanno in VRAM: auto, all o un numero; gli altri girano sulla CPU",
        ],
        [
            "More layers on the GPU = faster, but more VRAM. «auto» lets llama.cpp decide (with auto-fit), «all» puts \
             them all there. If the model doesn't fit, lower it: each layer less moves work to the CPU and slows \
             generation down.",
            "Più layer in GPU = più veloce, ma più VRAM. «auto» lascia decidere a llama.cpp (con l'auto-fit), \
             «all» li mette tutti. Se il modello non entra abbassalo: ogni layer in meno sposta lavoro sulla CPU e \
             rallenta la generazione.",
        ],
    ),
    (
        "ctx",
        [
            "context length in tokens (prompt + answer); 0 = the model's training length",
            "lunghezza del contesto in token (prompt + risposta); 0 = quella di addestramento del modello",
        ],
        [
            "More context = longer conversations and files, but the KV cache grows with it and takes VRAM. 8k is \
             enough for short chats, 32k for coding and agents, more for long documents. With more slots (-np) the \
             context is split among the requests.",
            "Più contesto = conversazioni e file più lunghi, ma la KV cache cresce in proporzione e occupa VRAM. \
             8k basta per chat brevi, 32k per coding e agent, di più per documenti lunghi. Con più slot (-np) il \
             contesto si divide tra le richieste.",
        ],
    ),
    (
        "fit",
        [
            "fits the values you didn't set (context, layers, experts) to the free memory by itself",
            "adatta da solo alla memoria libera i valori che non hai impostato (contesto, layer, esperti)",
        ],
        [
            "With «on» llama.cpp measures the memory at startup and lowers what you left at its default until the \
             model fits; the values you set stay as they are. «v» in the editor shows what it would do, «o» tries \
             three setups for you.",
            "Con «on» llama.cpp misura la memoria all'avvio e riduce ciò che hai lasciato al default finché il \
             modello entra; i valori che imposti tu restano come sono. «v» nell'editor mostra cosa farebbe, \
             «o» prova per te tre configurazioni.",
        ],
    ),
    (
        "fit_target",
        [
            "MiB of VRAM auto-fit leaves free on each GPU (default 1024)",
            "MiB di VRAM che l'auto-fit lascia liberi su ogni GPU (default 1024)",
        ],
        [
            "A margin for the desktop, the browser or a second model. Higher = less context or fewer layers on the \
             GPU, but no out-of-memory errors when other programs use the card. One value per GPU separated by \
             commas, or one for all of them.",
            "Un margine per il desktop, il browser o un secondo modello. Più alto = meno contesto o meno layer in \
             GPU, ma niente errori di memoria quando altri programmi usano la scheda. Un valore per GPU separato \
             da virgole, oppure uno solo per tutte.",
        ],
    ),
    (
        "fit_ctx",
        [
            "the shortest context auto-fit may go down to before moving layers to the CPU (default 4096)",
            "il contesto più corto a cui l'auto-fit può scendere prima di spostare layer sulla CPU (default 4096)",
        ],
        [
            "With the context left at 0, auto-fit shortens it until the model fits in VRAM, but not below this value: \
             past it, it moves layers to the CPU. Raise it if you need a long context even at the cost of speed.",
            "Con il contesto lasciato a 0, l'auto-fit lo accorcia finché il modello entra in VRAM, ma non sotto \
             questo valore: oltre, sposta layer sulla CPU. Alzalo se ti serve un contesto lungo anche a costo di \
             velocità.",
        ],
    ),
    (
        "fa",
        [
            "flash attention: faster attention using less memory; auto uses it if the GPU supports it",
            "flash attention: attenzione più veloce e con meno memoria; auto la usa se la GPU la supporta",
        ],
        [
            "It cuts the context's memory and speeds up long prompts, and it's needed to quantize the V cache. Leave \
             «auto» unless a backend has problems; «on» forces it.",
            "Riduce la memoria del contesto e velocizza i prompt lunghi, ed è necessaria per quantizzare la V \
             cache. Lascia «auto» salvo problemi con un backend; «on» la forza.",
        ],
    ),
    (
        "ctk",
        [
            "K cache type: f16 full quality, q8_0 half the memory almost losslessly, q4_0 a quarter",
            "tipo della K cache: f16 piena qualità, q8_0 metà memoria quasi senza perdite, q4_0 un quarto",
        ],
        [
            "The KV cache holds the context and with long contexts weighs several GiB. q8_0 halves it with a \
             negligible loss; q4_0 saves more but can make long answers worse. K is more sensitive than V.",
            "La KV cache tiene il contesto e con contesti lunghi pesa diversi GiB. q8_0 la dimezza con una perdita \
             trascurabile; q4_0 risparmia di più ma può peggiorare le risposte lunghe. La K è più sensibile della V.",
        ],
    ),
    (
        "ctv",
        [
            "V cache type: like K, but quantizing it needs flash attention",
            "tipo della V cache: come la K, ma quantizzarla richiede la flash attention",
        ],
        [
            "q8_0 is a good trade-off to double the context with the same VRAM. With flash attention off, \
             llama-server refuses a quantized V cache.",
            "q8_0 è un buon compromesso per raddoppiare il contesto a parità di VRAM. Con la flash attention \
             spenta llama-server rifiuta una V cache quantizzata.",
        ],
    ),
    (
        "ts",
        [
            "how much of the model goes on each GPU, in proportion (e.g. 3,1 = three quarters on the first)",
            "quanto modello va su ogni GPU, in proporzione (es. 3,1 = tre quarti sulla prima)",
        ],
        [
            "With more GPUs llama.cpp splits the layers by free memory. Set it to balance different GPUs by hand, for \
             example to leave room on the card the desktop uses.",
            "Con più GPU llama.cpp divide i layer in base alla memoria libera. Impostalo per bilanciare a mano GPU \
             diverse, ad esempio per lasciare spazio sulla scheda che usa il desktop.",
        ],
    ),
    (
        "rpc",
        [
            "hosts from ~/.ssh/config that lend their GPUs (llama.cpp RPC), through an ssh tunnel",
            "host di ~/.ssh/config che prestano le loro GPU (RPC di llama.cpp), attraverso un tunnel ssh",
        ],
        [
            "For models that don't fit in your GPUs: part of the layers go to the chosen hosts' ones. Each host needs \
             Corral with a llama.cpp that has RPC. The first time the weights travel over the network, then they stay \
             cached on the host.",
            "Per i modelli che non stanno nelle tue GPU: una parte dei layer va su quelle degli host scelti. Su \
             ogni host serve Corral con un llama.cpp che abbia l'RPC. La prima volta i pesi passano in rete, poi \
             restano in cache sull'host.",
        ],
    ),
    // -- moe
    (
        "cpu_moe",
        [
            "keeps all of a MoE model's experts in RAM: VRAM stays for attention and context",
            "tiene in RAM tutti gli esperti dei modelli MoE: la VRAM resta per attenzione e contesto",
        ],
        [
            "In Mixture of Experts models (Qwen3-30B-A3B, gpt-oss…) each token uses few experts: keeping them in RAM \
             costs little speed and frees a lot of VRAM. It's the first thing to try when a MoE doesn't fit on the \
             GPU.",
            "Nei modelli Mixture of Experts (Qwen3-30B-A3B, gpt-oss…) ogni token usa pochi esperti: tenerli in RAM \
             costa poco in velocità e libera molta VRAM. È la prima cosa da provare quando un MoE non entra in GPU.",
        ],
    ),
    (
        "n_cpu_moe",
        [
            "like the one above, but only for the experts of the first N layers: a VRAM/speed trade-off",
            "come il precedente, ma solo per gli esperti dei primi N layer: un compromesso VRAM/velocità",
        ],
        [
            "Raise N until the model fits in VRAM: fewer experts in RAM = faster. With auto-fit on, llama.cpp picks \
             by itself how many to move.",
            "Aumenta N finché il modello entra in VRAM: meno esperti in RAM = più veloce. Con l'auto-fit attivo \
             llama.cpp sceglie da solo quanti spostarne.",
        ],
    ),
    (
        "ot",
        [
            "moves given tensors to a device (regex=buffer, e.g. the experts to the CPU)",
            "sposta tensori precisi su un dispositivo (regex=buffer, es. gli esperti sulla CPU)",
        ],
        [
            "Fine control over where the weights end up: «\\.ffn_.*_exps=CPU» puts all the experts in RAM. \
             llama-fit-params proposes these rules by itself for MoE models that don't fit in VRAM. More rules: \
             separate them with commas.",
            "Controllo fine di dove finiscono i pesi: «\\.ffn_.*_exps=CPU» mette tutti gli esperti in RAM. \
             llama-fit-params propone da solo queste regole per i MoE che non stanno in VRAM. Più regole: \
             separale con la virgola.",
        ],
    ),
    (
        "moe_cache",
        [
            "MiB of VRAM to keep the most used MoE experts on the GPU",
            "MiB di VRAM per tenere in GPU gli esperti MoE usati più spesso",
        ],
        [
            "With the experts in RAM, a VRAM cache of the most requested ones gets back part of the speed. It only \
             makes sense when some experts are in RAM (cpu_moe, n_cpu_moe, -ot).",
            "Con gli esperti in RAM, una cache in VRAM di quelli più richiesti recupera parte della velocità. Ha \
             senso solo quando degli esperti stanno in RAM (cpu_moe, n_cpu_moe, -ot).",
        ],
    ),
    // -- draft
    (
        "draft",
        [
            "a small model that proposes tokens, checked in blocks by the big one (speculative decoding)",
            "modello piccolo che propone i token, verificati a blocchi da quello grande (speculative decoding)",
        ],
        [
            "It can speed up generation by 1.5-2× on code and predictable text. It must share the vocabulary (same \
             family) and be much smaller, e.g. Qwen3-0.6B for Qwen3-14B. It takes extra memory.",
            "Può accelerare la generazione anche di 1,5-2× su codice e testi prevedibili. Deve avere lo stesso \
             vocabolario (stessa famiglia) ed essere molto più piccolo, es. Qwen3-0.6B per Qwen3-14B. Occupa \
             memoria in più.",
        ],
    ),
    (
        "spec_type",
        [
            "speculative decoding method: draft model, the model's MTP heads or n-gram (empty = server)",
            "metodo di speculative decoding: modello draft, teste MTP del modello o n-gram (vuoto = server)",
        ],
        [
            "draft-simple uses the draft model; draft-mtp the multi-token heads of the models that have them; the \
             ngram methods use no other model and pay off when the answer repeats the prompt, as in code edits.",
            "draft-simple usa il modello draft; draft-mtp le teste multi-token dei modelli che le hanno; i metodi \
             ngram non usano altri modelli e rendono quando la risposta ripete il prompt, come nelle modifiche al \
             codice.",
        ],
    ),
    (
        "ngld",
        [
            "the draft model's layers on the GPU (like -ngl, but for the draft)",
            "layer del modello draft in GPU (come -ngl, ma per il draft)",
        ],
        [
            "The draft is small: usually it's best all on the GPU (all).",
            "Il draft è piccolo: di solito conviene tutto in GPU (all).",
        ],
    ),
    (
        "draft_max",
        ["the most tokens the draft proposes each time", "quanti token il draft propone al massimo ogni volta"],
        [
            "Higher = more gain when the draft guesses right, more wasted work when it's wrong. 8-16 is a good start.",
            "Più alto = più guadagno quando il draft indovina, più lavoro sprecato quando sbaglia. 8-16 è un buon \
             inizio.",
        ],
    ),
    (
        "draft_min",
        [
            "the fewest tokens worth proposing for the check to pay off",
            "token minimi da proporre perché la verifica valga la pena",
        ],
        [
            "Below this threshold speculation doesn't start. Usually 0-2.",
            "Sotto questa soglia la speculazione non parte. Di solito 0-2.",
        ],
    ),
    // -- server
    (
        "np",
        [
            "parallel slots: how many requests the server serves at once (-1 = auto)",
            "slot paralleli: quante richieste il server serve insieme (-1 = auto)",
        ],
        [
            "More slots = more users or agents in parallel, but they split the context. For personal use with one \
             client, 1 gives every request the whole context.",
            "Più slot = più utenti o agent in parallelo, ma si dividono il contesto. Per uso personale con un \
             client solo, 1 dà tutto il contesto a ogni richiesta.",
        ],
    ),
    (
        "threads",
        [
            "CPU threads for generation (-1 = auto, the physical cores)",
            "thread della CPU per la generazione (-1 = auto, i core fisici)",
        ],
        [
            "It matters mostly when part of the model runs on the CPU. More threads than physical cores usually slows \
             down; lower it to leave the CPU free for other work.",
            "Conta soprattutto quando una parte del modello gira sulla CPU. Più thread dei core fisici di solito \
             rallenta; abbassalo per lasciare la CPU libera ad altro.",
        ],
    ),
    (
        "usage",
        [
            "what the model is for: chat, embedding (vectors for RAG) or rerank",
            "a cosa serve il modello: chat, embedding (vettori per il RAG) o rerank",
        ],
        [
            "embedding turns on /v1/embeddings (--embeddings), rerank turns on /v1/rerank (--rerank). An embedding \
             model or a reranker can't chat: pick the use its model card says.",
            "embedding attiva /v1/embeddings (--embeddings), rerank attiva /v1/rerank (--rerank). Un modello di \
             embedding o un reranker non sa chattare: scegli l'uso che dice la sua scheda.",
        ],
    ),
    // -- sampling
    (
        "temp",
        [
            "temperature: low = predictable answers, high = more varied (empty = the model's default)",
            "temperatura: bassa = risposte prevedibili, alta = più varie (vuoto = default del modello)",
        ],
        [
            "0-0.3 for code and factual answers, 0.6-0.8 for chat, above 1 for creative writing. Many models give the \
             recommended values on their card; clients can change it with every request.",
            "0-0.3 per codice e risposte fattuali, 0.6-0.8 per la chat, oltre 1 per la scrittura creativa. Molti \
             modelli indicano i valori consigliati nella scheda; i client possono cambiarla a ogni richiesta.",
        ],
    ),
    (
        "top_p",
        [
            "picks only among the likeliest tokens up to this cumulative probability (e.g. 0.95)",
            "sceglie solo tra i token più probabili fino a questa probabilità cumulativa (es. 0.95)",
        ],
        [
            "It cuts the unlikely tails; with a low temperature it matters little. 0.8-0.95 are typical values.",
            "Taglia le code improbabili; con la temperatura bassa conta poco. 0.8-0.95 sono valori tipici.",
        ],
    ),
    (
        "top_k",
        [
            "picks only among the K likeliest tokens (e.g. 20 or 40; 0 = no limit)",
            "sceglie solo tra i K token più probabili (es. 20 o 40; 0 = nessun limite)",
        ],
        [
            "Another cut of the tails: many recent models recommend 20.",
            "Un altro taglio delle code: molti modelli recenti consigliano 20.",
        ],
    ),
    (
        "min_p",
        [
            "drops the tokens less likely than this fraction of the best one (e.g. 0.05)",
            "scarta i token meno probabili di questa frazione del migliore (es. 0.05)",
        ],
        [
            "It adapts to how sure the model is better than top-p. 0-0.1 are typical values.",
            "Si adatta a quanto il modello è sicuro meglio di top-p. 0-0.1 sono valori tipici.",
        ],
    ),
    (
        "repeat_penalty",
        [
            "penalizes tokens already used, against repetition (1 = no penalty)",
            "penalizza i token già usati, contro le ripetizioni (1 = nessuna penalità)",
        ],
        [
            "1.05-1.15 reduces loops; high values spoil code and formats that are repetitive by nature (JSON, \
             tables).",
            "1.05-1.15 riduce i loop; valori alti rovinano codice e formati ripetitivi per natura (JSON, tabelle).",
        ],
    ),
    (
        "seed",
        [
            "random seed: the same seed and prompt give the same answer (-1 = random)",
            "seme casuale: stesso seed e stesso prompt danno la stessa risposta (-1 = casuale)",
        ],
        [
            "Useful for reproducible tests and to compare two presets.",
            "Utile per test riproducibili e per confrontare due preset.",
        ],
    ),
    // -- template
    (
        "jinja",
        [
            "uses the model's jinja chat template: needed for tool calling and reasoning",
            "usa il template di chat jinja del modello: serve per il tool calling e il reasoning",
        ],
        [
            "Leave it on: the template inside the GGUF formats the messages the way the model expects. Turn it off \
             only for old models with a broken template.",
            "Lascialo on: il template incluso nel GGUF formatta i messaggi come il modello si aspetta. Spegnilo \
             solo con modelli vecchi dal template rotto.",
        ],
    ),
    (
        "chat_template_file",
        [
            ".jinja file that replaces the model's chat template",
            "file .jinja che sostituisce il template di chat del modello",
        ],
        [
            "To fix a wrong template, or to use the updated one published by the model's author.",
            "Per correggere un template sbagliato, o usare quello aggiornato pubblicato dall'autore del modello.",
        ],
    ),
    (
        "reasoning",
        [
            "reasoning of «thinking» models: auto = as the template says, off = a direct answer",
            "ragionamento dei modelli «thinking»: auto = come dice il template, off = risposta diretta",
        ],
        [
            "off answers right away, without the reasoning phase: faster and fewer tokens. on asks for it from the \
             models that support it.",
            "off risponde subito, senza la fase di ragionamento: più veloce e meno token. on la chiede ai modelli \
             che la supportano.",
        ],
    ),
    (
        "reasoning_format",
        [
            "where the reasoning goes in the API answer: deepseek = its own field, none = in the text",
            "dove va il ragionamento nella risposta API: deepseek = campo a parte, none = nel testo",
        ],
        [
            "deepseek puts it in reasoning_content, apart from the answer: that's what the Web UI and many clients \
             expect. none leaves it in the text between <think> tags.",
            "deepseek lo mette in reasoning_content, separato dalla risposta: è quello che si aspettano la Web UI \
             e molti client. none lo lascia nel testo tra i tag <think>.",
        ],
    ),
    (
        "reasoning_budget",
        [
            "the most reasoning tokens (-1 = no limit, 0 = no reasoning)",
            "token massimi di ragionamento (-1 = senza limite, 0 = nessun ragionamento)",
        ],
        [
            "Limits how long the model thinks before answering: it keeps the time and the context used in check.",
            "Limita quanto il modello pensa prima di rispondere: contiene i tempi e il contesto consumato.",
        ],
    ),
    (
        "reasoning_effort",
        [
            "how much to reason, for the models that have it (e.g. gpt-oss: low, medium, high)",
            "quanto ragionare, per i modelli che lo prevedono (es. gpt-oss: low, medium, high)",
        ],
        [
            "default lets the template choose; high levels give more careful but slower answers.",
            "default lascia scegliere al template; i livelli alti danno risposte più curate ma più lente.",
        ],
    ),
    // -- avanzate
    (
        "lora",
        [
            "a LoRA adapter to apply to the model (a light fine-tuning)",
            "adattatore LoRA da applicare al modello (un fine-tuning leggero)",
        ],
        [
            "A LoRA GGUF trained on the same base model: it changes style or skills without downloading a whole \
             model.",
            "Un GGUF di LoRA addestrato sullo stesso modello base: cambia stile o competenze senza scaricare un \
             modello intero.",
        ],
    ),
    (
        "lora_scale",
        ["the LoRA's strength (1 = full, 0.5 = half)", "intensità della LoRA (1 = piena, 0.5 = metà)"],
        ["Values below 1 tone the adapter down.", "Valori sotto 1 attenuano l'adattatore."],
    ),
    (
        "pooling",
        [
            "how an embedding model sums up the tokens into one vector",
            "come un modello di embedding riassume i token in un solo vettore",
        ],
        [
            "Empty uses the one the model states; change it only if its card asks for it (cls, mean, last…).",
            "Vuoto usa quello indicato dal modello; cambialo solo se la sua scheda lo chiede (cls, mean, last…).",
        ],
    ),
    (
        "batch",
        [
            "logical batch: how many prompt tokens the server takes per step (default 2048)",
            "batch logico: quanti token di prompt il server prende per passo (default 2048)",
        ],
        [
            "Together with the physical batch it sets how fast long prompts are read. It rarely needs changing.",
            "Insieme al batch fisico decide la velocità di lettura dei prompt lunghi. Raramente serve cambiarlo.",
        ],
    ),
    (
        "ubatch",
        [
            "physical batch: tokens the GPU processes together (default 512)",
            "batch fisico: token elaborati insieme dalla GPU (default 512)",
        ],
        [
            "1024-2048 speed up long prompts on powerful GPUs but use more compute VRAM, that is less context. Lower \
             it if memory is short.",
            "1024-2048 velocizzano i prompt lunghi sulle GPU potenti ma usano più VRAM di calcolo, cioè meno \
             contesto. Abbassalo se manca memoria.",
        ],
    ),
    (
        "load_mode",
        [
            "how to load the weights: mmap (from disk on demand), mlock (pinned in RAM), dio (direct I/O)",
            "come caricare i pesi: mmap (dal disco su richiesta), mlock (fissi in RAM), dio (I/O diretto)",
        ],
        [
            "auto is fine almost always. mlock keeps the system from moving the model to swap; none reads everything \
             into RAM at startup; dio can load faster from NVMe SSDs.",
            "auto va bene quasi sempre. mlock evita che il sistema sposti il modello nello swap; none legge tutto \
             in RAM all'avvio; dio può caricare più in fretta dagli SSD NVMe.",
        ],
    ),
    (
        "kv_offload",
        [
            "keeps the KV cache (the context) in VRAM; off moves it to RAM",
            "tiene la KV cache (il contesto) in VRAM; off la sposta in RAM",
        ],
        [
            "off frees VRAM for more layers, but generation slows down a lot: leave it on except in special cases.",
            "off libera VRAM per altri layer, ma la generazione rallenta molto: lascialo on salvo casi particolari.",
        ],
    ),
    (
        "cache_reuse",
        [
            "reuses the cache of a similar prompt by shifting its pieces (minimum tokens, 0 = no)",
            "riusa la cache di un prompt simile spostandone i pezzi (token minimi, 0 = no)",
        ],
        [
            "With agents and chats that send the same long prefix again, it avoids reading it every time: 256 is a \
             typical value.",
            "Con agent e chat che rimandano lo stesso lungo prefisso evita di rileggerlo ogni volta: 256 è un \
             valore tipico.",
        ],
    ),
    (
        "cont_batching",
        [
            "continuous batching: merges parallel requests on the fly (on recommended)",
            "continuous batching: unisce al volo le richieste parallele (on consigliato)",
        ],
        [
            "It's what makes parallel slots pay off: leave it on.",
            "È ciò che fa rendere gli slot paralleli: lascialo on.",
        ],
    ),
    (
        "metrics",
        ["the /metrics endpoint, in Prometheus format", "endpoint /metrics in formato Prometheus"],
        [
            "To monitor the server with Prometheus or Grafana; Corral's dashboard doesn't need it.",
            "Per monitorare il server con Prometheus o Grafana; la dashboard di Corral non ne ha bisogno.",
        ],
    ),
    (
        "slots",
        ["the /slots endpoint, with each slot's state", "endpoint /slots con lo stato di ogni slot"],
        [
            "Corral's dashboard uses it to show what each slot is doing. Empty = the server's default.",
            "La dashboard di Corral lo usa per mostrare cosa fa ogni slot. Vuoto = default del server.",
        ],
    ),
    (
        "props",
        [
            "lets POST /props change the server's properties",
            "permette di cambiare le proprietà del server con POST /props",
        ],
        [
            "Only tools that explicitly ask for it need it: leave it off.",
            "Serve solo agli strumenti che lo chiedono esplicitamente: lascialo off.",
        ],
    ),
    (
        "extra",
        [
            "more arguments for llama-server, written as in a terminal",
            "argomenti in più per llama-server, scritti come in un terminale",
        ],
        [
            "For the options Corral doesn't list, e.g. «--no-warmup --keep 256»: they go at the end of the command as \
             they are.",
            "Per le opzioni che Corral non elenca, es. «--no-warmup --keep 256»: vanno in fondo al comando così \
             come sono.",
        ],
    ),
    // -- router
    (
        "models_max",
        [
            "how many models the router keeps loaded together (0 = no limit)",
            "quanti modelli il router tiene caricati insieme (0 = nessun limite)",
        ],
        [
            "Once the limit is reached, to load a new one the router unloads the least recently used.",
            "Raggiunto il limite, per caricarne uno nuovo il router scarica quello usato meno di recente.",
        ],
    ),
    (
        "margin",
        [
            "MiB of VRAM to keep free on each GPU: below it, the router unloads the least used models",
            "MiB di VRAM da tenere liberi su ogni GPU: sotto, il router scarica i modelli meno usati",
        ],
        [
            "It avoids out-of-memory errors when several big models take turns on the same GPU.",
            "Evita gli errori di memoria quando più modelli grandi si alternano sulla stessa GPU.",
        ],
    ),
    (
        "autoload",
        ["loads a model at the first request that names it", "carica un modello alla prima richiesta che lo nomina"],
        [
            "off: models load only at startup, or by hand from the router's dashboard.",
            "off: i modelli si caricano solo all'avvio o a mano dalla dashboard del router.",
        ],
    ),
    (
        "sleep",
        [
            "unloads a model that has had no requests for N seconds",
            "scarica un modello che non riceve richieste da N secondi",
        ],
        [
            "It frees memory for the others; at the next request it loads again, with a few seconds of waiting.",
            "Libera memoria per gli altri; alla richiesta successiva si ricarica, con qualche secondo di attesa.",
        ],
    ),
    (
        "tools",
        [
            "built-in tools of llama-server's Web UI (read files, search, …)",
            "tool integrati della Web UI di llama-server (leggere file, cercare, …)",
        ],
        [
            "They let the model read your computer's files from the Web UI: read-only is more prudent than «all». \
             Keep the router on 127.0.0.1.",
            "Permettono al modello di leggere i file del tuo computer dalla Web UI: la sola lettura è più prudente \
             di «all». Tieni il router su 127.0.0.1.",
        ],
    ),
    (
        "tools_runtime",
        [
            "where the tools run: on this computer or in a container (e.g. docker:ubuntu:24.04)",
            "dove girano i tool: su questo computer o in un container (es. docker:ubuntu:24.04)",
        ],
        [
            "A container keeps the model's commands away from your system.",
            "Un container tiene i comandi del modello lontani dal tuo sistema.",
        ],
    ),
    (
        "mcp",
        [
            "JSON file of the MCP servers (Cursor format) to offer to the Web UI",
            "file JSON dei server MCP (formato Cursor) da offrire alla Web UI",
        ],
        [
            "It adds external tools (browser, databases, GitHub…) to the Web UI's agents.",
            "Aggiunge tool esterni (browser, database, GitHub…) agli agent della Web UI.",
        ],
    ),
    (
        "mcp_proxy",
        [
            "the Web UI reaches the MCP servers through the router",
            "la Web UI raggiunge i server MCP passando dal router",
        ],
        [
            "Needed when the MCP servers can't be reached straight from the browser.",
            "Serve quando i server MCP non si raggiungono direttamente dal browser.",
        ],
    ),
];

/// The one-line help and the longer explanation of a parameter.
pub fn of(key: &str) -> Option<(&'static str, &'static str)> {
    HELP.iter().find(|(k, ..)| *k == key).map(|(_, short, long)| (pick(*short), pick(*long)))
}

/// The llama-server flag behind a field, as shown to the user.
pub fn flag(f: &Field) -> String {
    match (&f.flag, f.key) {
        (Flag::Opt(spec), _) => spec.split('|').next().unwrap_or(spec).to_string(),
        (Flag::Toggle(on, ""), _) => on.to_string(),
        (Flag::Toggle(on, off), _) => format!("{on} / {off}"),
        (Flag::No, "usage") => "--embeddings / --rerank".into(),
        (Flag::No, "rpc") => tr!("--rpc (through the tunnels)", "--rpc (con i tunnel)").into(),
        (Flag::No, _) => tr!("free arguments", "argomenti liberi").into(),
    }
}

/// `text` in lines of at most `width` columns, broken between words.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![];
    let mut line = String::new();
    for word in text.split_whitespace() {
        let fits = line.is_empty() || line.chars().count() + 1 + word.chars().count() <= width;
        if !fits {
            lines.push(line.clone());
            line.clear();
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}
