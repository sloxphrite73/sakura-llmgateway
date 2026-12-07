# Sakura LLM Gateway — Usage Guide

A local LLM API gateway that sits between your agents/tools and upstream
OpenAI-compatible providers. It pools multiple API keys per provider, rotates
them automatically when a key is rate-limited, and gives you a web console for
everything.

> 中文版：[使用说明.md](使用说明.md)

---

## 1. Installation & startup

### One-click (recommended)

| Platform | Steps |
|---|---|
| Windows | Double-click `llm-gateway/install.bat` **once** (installs Rust at user level if missing, downloads portable MinGW if needed, builds the release binary, creates `gateway.json`). After that, start the gateway daily with `llm-gateway/start.bat`. |
| Linux / macOS / Git Bash | `./install.sh` once, then `./start.sh`. |

Notes:

- `start.bat` / `start.sh` run the gateway **in the foreground** — the window
  must stay open. Closing it stops the gateway.
- If the release binary already exists, the start scripts skip the build and
  boot immediately.

### Manual

```bash
cd llm-gateway
cargo build --release
./target/release/llm-gateway.exe --config gateway.json   # Windows
./target/release/llm-gateway --config gateway.json       # Linux/macOS
```

After startup:

| Service | URL |
|---|---|
| OpenAI-compatible API | `http://127.0.0.1:8000/v1` |
| Anthropic Messages API | `http://127.0.0.1:8000/v1/messages` (Claude Code etc., see section 5) |
| Web console | `http://127.0.0.1:8001/` |


---

## 2. Android (APK)

The Android build is the **same Rust gateway** as the Windows build: CI
cross-compiles it for `arm64-v8a` / `armeabi-v7a` / `x86_64`, packages all three
ABIs into a universal APK, and a foreground service runs and supervises it.

### Installation

1. Download `sakura-llmgateway-vX.Y.Z-universal.apk` from
   [GitHub Releases](https://github.com/sloxphrite73/sakura-llmgateway/releases)
   (the phone's browser is fine).
2. Tap to install; if prompted about "unknown apps", allow installs from that source.
3. Open the app — the launcher icon is the same sakura 🌸 as the onboarding screen.

### First launch

- **Import gateway.json** — pick the config file exported from your desktop in the
  file picker; it takes effect after validation.
- **Skip, start with an empty config** — the app generates a valid empty config and
  starts the gateway right away; add providers and keys in the console afterwards.

### Daily use

| Topic | Details |
|---|---|
| Foreground service | The gateway runs behind an ongoing notification ("Sakura LLM Gateway"); tapping it returns to the console, and it carries a Stop action |
| Notification permission | On Android 13+ the first launch asks for the notification permission; if denied the service still runs — only the notification is hidden, and it can be granted later in system settings (added in v0.3.1) |
| Console | A fullscreen WebView inside the app — the same page as `http://127.0.0.1:8001/`; in-page import/export and confirm dialogs work |
| Endpoint | On-device agents/tools point at `http://127.0.0.1:8000/v1` |
| Lifecycle | The service keeps running in the background; START_STICKY restarts it if the system kills it; a health watchdog (first check at 2s, then every 10s) restarts the gateway on hang or death |
| Background keep-alive | The Settings page ends with an "Android background keep-alive" card (visible only inside the app): one-tap links to **battery-optimization exemption** and the **OEM autostart settings** (Xiaomi/HyperOS, OPPO, vivo; other devices get the app-details page). The gateway starts itself after a reboot once autostart is granted — that permission can only be granted by hand, no app may grant it for you. Swiping the app card away no longer kills the service. Also lock the app in recents (long-press its card) for good measure |
| In-app import | The console's import button opens the system file picker; imports hot-reload |
| System-level import | "Open with → Sakura LLM Gateway" on a `gateway.json` in any file manager; hot-reloads while the gateway runs |
| Export | The console's export button opens the system "Save as" dialog |

### Migrating a config from desktop to phone

1. **Desktop**: console → Config tab → **Export** to get `gateway.json`
   (all providers, keys, models, aliases, and learned cooldowns included).
2. **Transfer**: send it to the phone by USB, chat apps, cloud drive — anything.
3. **Import** (either way):
   - On first launch, choose "Import gateway.json"; or
   - If already running: locate the file in a file manager → Open with →
     **Sakura LLM Gateway**. The config hot-swaps with no restart.
4. **Verify**: back in the app console, the Status tab should show all keys online;
   make one `http://127.0.0.1:8000/v1/chat/completions` call from the phone's
   browser or an on-device agent.

> Tip: emulators (MuMu / LDPlayer / Nox) work too. If anything misbehaves, upgrade to **v0.3.2+** first (fixes the startup race, the notification permission prompt, and undersized onboarding buttons on small screens),
> or tap Stop in the notification and reopen the app.

---
## 3. Web console

Open `http://127.0.0.1:8001/`. The console is a multi-tab single page
(统计/Stats · 提供商/Providers · 模型/Models · 策略/Strategy · API Key · 设置/Settings;
dark/light + EN/中文, persisted to localStorage). By section:

### Global settings

- **Default cooldown (seconds)** — how long a 429'd key rests when the upstream
  sends no `Retry-After` and the key has no override (default 60).
- **Racing pool cap / pointer header wait** — ttft-mode parameters (defaults
  10 / 2s): a pointer waits at most that long for a fire's response headers,
  then the request joins the racing pool and the pointer walks on; the pool
  pauses the pointers while full.
- **Network proxy** — the global outbound proxy for ALL gateway traffic
  (inference, count_tokens, model fetches, balance polling, catalog refresh),
  three modes:
  - `Auto` (default) — follow the `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` /
    `NO_PROXY` env vars (the pre-setting behavior). Note: the proxy configured
    in Windows **system settings is NOT read** — set the env var or use manual.
  - `Direct` — explicitly never proxy (env vars included).
  - `Manual` — the proxy URL below overrides everything. Supports
    `http(s)://[user:pass@]host:port` and `socks5://` / `socks5h://` (h = the
    proxy resolves hostnames); credentials may be embedded in the URL.
  Applies instantly on save. Each provider can override this in its own detail
  panel (see Providers); loopback upstreams (localhost / 127.0.0.1 / ::1) are
  ALWAYS direct, regardless of any setting.
- **API port / UI port** — take effect after a restart.
- **Local API auth** — off by default. When enabled, agents must present one of
  the configured keys as a Bearer token on `/v1/*`.

### Provider catalog (free tiers)

The "Provider catalog" panel at the top of the Config page ships a curated set of
**free / free-tier OpenAI-compatible upstreams** — SiliconFlow, Z.AI GLM, OpenRouter
`:free`, Pollinations (keyless), NVIDIA NIM, Groq, Mistral, Cloudflare
Workers AI, Google Gemini, SambaNova, Hugging Face, Fireworks, Novita, Requesty,
Cohere, Alibaba DashScope, Volcengine Doubao, Moonshot Kimi, AI21, Baidu Qianfan,
Stepfun, iFlyTek Spark, Tencent Hunyuan, ModelScope, Infermatic:

- Each card shows free-tier notes, the preset free model list (expandable), a
  **setup guide** link (pointing at step-by-step docs in this repo under
  `doc/free-providers/`), and a **sign up / get key** link.
- To add: claim your key via the guide → paste it into the card's input box (one
  key per line) → click **Add**. The gateway creates the provider, imports the
  preset free models, and stores the keys in one step.
- **Pollinations is keyless** — add it with an empty key box (anonymous use has
  rate limits).
- Already-added cards show "✓ Added · N key"; you can always append more keys.
- "Update from GitHub" pulls the latest catalog (added in v0.3.3; the catalog is
  also embedded in the binary, so it works offline).

### Providers

Each provider card manages one upstream:

- **Edit / delete** the provider (name + base URL).
- **Models** — the managed model catalog (see section 6). The cards show
  context length, input/output price and aliases read-only, plus two
  immediate-effect toggles: **enable/disable** and **image input** (left of
  it); one-click import from upstream `/v1/models`; a search box filters the
  list by model id or alias (case-insensitive, on top of the provider chips).
  Context length, prices and aliases are edited in `gateway.json` (the
  detail/edit page was removed, same as the strategy editors).
- **Rate limits** — optional manual RPM/TPM cap (null = auto, shows live aggregate).
- **Network proxy (per-provider override)** — `Follow global` (default, whatever
  the settings page says) / `Direct` (this provider never goes through a proxy —
  the domestic providers of a mixed pool) / `Custom proxy` (this provider uses
  its own URL, ignoring the global setting). Applies instantly on save. The
  **Test connection** button probes the provider's base_url through the FORM's
  current values (test before saving): ANY HTTP status (404/401 included) means
  the path works; only a transport error or a 10s timeout means it doesn't.

API keys are managed from the **API Key** tab (see below), not from the provider card.

**Key status meanings:**

| Status | Meaning |
|---|---|
| 🟢 可用 / Available | Healthy, participates in rotation |
| 🟡 冷却 · 剩余 Xs / Cooling | Temporarily benched (429 or 5xx); auto-recovers at 0s |
| 🔴 无效 · 剩余 Xs / Invalid | Auth was rejected (401/403) — quarantined for 30 min because retrying cannot succeed. Click **解除无效 / Clear** after fixing the key to restore it immediately. |

### Strategy

The **策略 / Strategy** tab shows the routing mode (`strategy.mode` in
`gateway.json`; the UI does not change routing strategy — edit the config or
import one):

- **TTFT first (`ttft`, the default)** — the table is K-sorted, dealt into 2–3
  shards each walked by its own pointer; a pointer waits at most
  `hedge_header_deadline_secs` (default 2s) for a fire's response headers —
  a fast 429 grades and the pointer jumps on, a fast 2xx joins the racing
  pool, and a fire still unresolved at the deadline is promoted into the pool
  with the pointer walking on immediately (slow headers and slow 429s never
  pin a pointer). In the pool (≤ `hedge_pool_cap`, default 10) the first
  *generated token* wins (reasoning, content, or tool-call deltas — headers
  arrive fast on every key while the provider's prefill queue decides who
  actually talks first, so the race must run to what the model says) and
  everything else is cancelled; an entry
  resolving with an error is kicked out and graded (K sees it next round). A
  fully-walked table re-sorts and starts a new round; pool entries survive
  across rounds; all-cooling keeps the max-hold budget. Note: hedging sends
  one request to several keys at once — on free-tier pools that is the
  point, on paid upstreams it burns real money.
- **Classic (`classic`)** — the sequential filter + sort-stack + cursor walk
  (see §4.2).

### API Key page

A global table of every key across all providers (one row per key). At the top of the
page is an **add-key bar**: select a provider from the dropdown, paste one or more API
keys into the textarea (one per line for batch import), and click **Add**. Keys are
always displayed masked (head + tail visible); click **Show** to reveal the full key,
**Hide** to restore the mask.

Each row shows:

- **Smart cooldown** — each key's effective cooldown (per-key `cooldown_secs` →
  global default).
- **Status** — Available / Cooling · Xs left / Invalid; the page polls `/api/status`
  **once per second** and surgically updates the status, cooldown countdown, request
  count and error cells, so the countdown ticks down live and keys flip
  Available↔Cooling as they recover.
- **RPM / TPM / avg_TFTT** — measured per-key metrics (from the live pool snapshot).
- **Request count** — persisted from `stats.keys` (survives restarts).
- **Seed** — a `Seed` button per key opens an edit card for the five metric seeds
  (RPM / TPM / success_rate / avg_tftt / TPS; empty = clear), see §4.3.
- **Show / Copy / Delete** — reveal (masked → full), copy, or delete a key.

### Theme & language

- The ☀️/🌙 button in the masthead switches between light and dark mode; the adjacent 「EN / 中」 button switches the whole interface between English and Chinese — every string, including tables, buttons, dialogs and input placeholders. Both choices are remembered per browser (localStorage); the language defaults to the browser's setting (added in v0.3.2).
- The masthead also shows both endpoints side by side: `OpenAI-compatible …/v1` and `Anthropic Messages …/v1/messages` — **click either one to copy it** (added in v0.3.2).

---

## 4. Key pool behavior (what happens on 429)

1. Requests are distributed round-robin across the provider's keys.
2. A key that receives **429** is benched: cooldown = upstream `Retry-After`
   header → per-key override → **window-drain estimate** (see §4.1) → global
   default. The gateway waits **250ms** and retries the same request on the
   next key. A 429 whose body reports **exhausted quota** (e.g. "entitlement
   exhausted" / "insufficient_quota" / "余额不足") is not a rate window — the
   key is quarantined for 30 minutes like an auth failure.

### 4.1 Cooldown window estimation (passive, zero probing)

At the 429 moment the key's recovery time is computed from data the gateway
already has — **no probe requests are sent** (probing burned the limited key's
own RPM, and a 1-token probe's recovery time never matched real payloads):

- Capacity comes from **configuration** (the key's seed RPM > the provider's
  RPM/TPM limits split across its keys); with no capacity configured there is
  no estimate and the global default cooldown applies;
- RPM: recovery is when the (n−capacity+1)-oldest request slides out of the
  60s window;
- TPM: recovery is when the window's token total has drained enough room for
  one average-size request;
- The larger of the two wins, biased 10% low (an underestimate costs one cheap
  250ms rotation and self-corrects on the next 429; an overestimate benches a
  key for too long), clamped to 2–900s.

After the cooldown, **the first real request is the probe**: success means
recovered; another 429 just re-estimates with fresher data.

> The old background binary-search prober and the `learned_cooldown` field are
> removed/deprecated; learned values in old configs are no longer read.

3. **401/403** (invalid key) quarantines the key for 30 minutes instead —
   retrying a dead key just wastes calls.
4. Other key-scoped errors (408/5xx, network errors) bench the key for 5s and
   rotate.
5. Request-scoped errors (e.g. **400** bad body) are returned to the client
   immediately — they would fail identically on every key.
6. When **every** key is cooling, the request **waits for the soonest key to
   recover** (the client sees latency, not a failure); only when the total
   wait exceeds "max hold when all cooling" (default 120s, configurable in
   Settings) does the client get `429 + Retry-After`. When every key is
   invalid (401/403/quota-dead) it 429s immediately — waiting can't help.
7. Once the first response byte has been forwarded, the stream is passed
   through untouched — no mid-stream key switching (it would corrupt output).
8. Every failed request in an agent conversation is just another
   `/v1/chat/completions` call: one client request → one key per attempt.

### 4.2 Routing strategy

On top of the round-robin + cooldown behavior above sits a configurable strategy
layer (the 策略 / Strategy tab). It treats the pool as a `(provider, model,
api_key_id)` triple table and, per request:

1. **Resolve** the request model → `(provider, model)` + model group. A bare
   model name (no `provider/` prefix, no alias) leaves the provider unresolved,
   which auto-degrades `lock_provider` to OFF (you can't lock a provider the
   request didn't name).
2. **Filter** — two toggles shrink the table to a candidate set:

   | `lock_model_group` | `lock_provider` | Candidate set |
   |---|---|---|
   | ON | ON | exact `(provider, model)` — only rotate keys (default) |
   | ON | OFF | the model's group across all providers (model-first) |
   | OFF | ON | every model of the resolved provider (provider-first) |
   | OFF | OFF | the whole table (available-first) |

3. **Sort** — comparator = fixed leading `valid ↓` + `non-cooled ↓` (always on,
   no toggle) + the user's 0–3 sort keys (A–J), then table-order (D1 cursor
   rotation → round-robin load balancing):

   | ID | Attribute | Dir | ID | Attribute | Dir |
   |---|---|---|---|---|---|
   | A | success_rate | ↓ | G | bill_balance | ↓ |
   | B | rpm | ↓ | H | bill_balance | ↑ |
   | C | tpm | ↓ | I | price | ↑ |
   | D | avg_tftt | ↑ | J | tps | ↓ |
   | E | token_balance | ↓ | K | availability | ↓ |
   | F | token_balance | ↑ | | | |

   `token_balance` / `bill_balance` use `+∞` when the provider doesn't report
   them (`None`); `∞` sorts first under `↓` (best) and last under `↑`. The
   measured attributes (rpm/tpm/success_rate/avg_tftt/tps) are always finite.

   **K (availability)** is a composite "most likely to succeed on the first
   attempt" score: `smoothed success_rate × capacity headroom`. The success
   rate is Bayesian-smoothed as `(ok + 2) / (n + 2)` over the 5-min rolling
   window (no history → 1.0, so new keys are never penalized). Headroom =
   `1 − max(RPM utilization, TPM utilization)`, clamped to `[0.05, 1]` — a key
   near its limit is heavily deprioritized but never excluded (true
   rate-limiting is the cooldown layer's job). Capacity resolution:
   **measured** (every real 429 samples the key's 60s-window (rpm, tpm) usage;
   the min of the last 20 samples estimates the capacity's lower bound,
   persisted in `stats.key_metrics`) → the key's `seed_rpm` → the provider's
   `rpm_limit`/`tpm_limit` split evenly across its keys → unknown → headroom
   1.0 (K then ranks by success alone). When every candidate scores equal, K
   degenerates to the round-robin tiebreak. The API Key page has a
   "Utilization" column (hover shows the measured capacity).
4. **Walk** — scan top-down, take the first `valid + non-cooled` row; route it.
5. **Terminal**:
   - routed → serve that `(provider, model, api_key_id)`;
   - no valid+non-cooled but valid rows exist (all cooling) → `429` +
     `Retry-After: min(remaining_secs)` (precise seconds — the differentiator
     vs fixed-cooldown routers);
   - no valid row → `429` (no Retry-After; invalid keys don't recover by
     waiting);
   - empty candidate set → `429`.

**Model groups** (`model_groups` in the config) let
"model-first" fall back across providers: a group is the *same* logical model
offered by one or more providers (e.g. `gpt-4o` = `{openai/gpt-4o, azure/gpt-4o}`);
each model belongs to exactly one group.

### 4.3 Per-key metric seed (manual seed + auto-override)

A brand-new key has no live metrics — `rpm`/`tpm` = 0, `success_rate` = 1.0,
`avg_tftt` = 0, `tps` = 0 — so any B/C/D/J sort ranks it last and it never gets
picked until it accrues traffic. To let new keys participate from the start, set
a **seed**: `seed_rpm`, `seed_tpm`, `seed_success_rate`, `seed_avg_tftt_ms`,
`seed_tps`. These preset initial values are used only while the key has no live
measurement history; the moment the key serves real traffic the live values take
over (the cooldown prober does **not** count as traffic, so probe-only keys keep
using their seed). Set/clear them per key in the API Key page (`Seed` button) or
via `PUT /api/providers/{id}/keys/{key_id}` (null = clear). All optional; omitted
= built-in defaults, so old configs load unchanged.

---

## 5. Anthropic protocol (Claude Code integration)

The gateway also exposes **Anthropic Messages protocol** endpoints, so Claude Code,
Anthropic SDKs and similar clients connect directly with no translation layer:

```
ANTHROPIC_BASE_URL=http://127.0.0.1:8000   ANTHROPIC_API_KEY=<gateway key>  claude
```

| Endpoint | Description |
|----------|-------------|
| `POST /v1/messages` | Chat (streaming + non-streaming, tools / image blocks) |
| `POST /v1/messages/count_tokens` | Token counting |

- **Auth**: both `Authorization: Bearer <key>` and `x-api-key: <key>` are accepted;
  the `anthropic-version` header is ignored.
- **Provider protocol**: each provider has a `protocol` field (dropdown when adding
  a provider in the console, or `"protocol": "openai" | "anthropic"` in the config;
  default openai):
  - `openai` — upstream is an OpenAI-compatible API (sensenova, openai, ...);
    `/v1/messages` requests are translated to OpenAI format, and the response/stream
    is translated back;
  - `anthropic` — upstream is itself Anthropic-compatible (e.g. api.anthropic.com);
    requests go to `{base_url}/v1/messages` with `x-api-key` + `anthropic-version`.
- **Full matrix**: both inbound endpoints (`/v1/chat/completions`, `/v1/messages`)
  × both upstream protocols — every combination works, so OpenAI clients can use a
  real Claude API key pool too.
- **Translation coverage**: top-level system field, max_tokens (required by
  Anthropic), stop_sequences, tools/tool_choice (function ↔ tool_use both ways),
  image content blocks (base64/URL), streaming event sequences (message_start →
  content_block_delta... → message_stop ↔ OpenAI data: chunks), stop_reason ↔
  finish_reason.
- **count_tokens**: proxied to the real endpoint for Anthropic-protocol upstreams;
  locally estimated (~4 chars/token) for OpenAI upstreams — never 404s.
- The key pool, cooldowns, binary-search probing and stats all apply to Anthropic
  upstreams too (probe bodies are built in the upstream's protocol).

---
## 6. Model management

Per provider, the **模型 / Models** section manages a catalog of allowed
models. Each entry is `{ id, enabled }`:

- **Add manually** — type the upstream model id (e.g. `gpt-4o`).
- **Fetch from upstream** — pulls the provider's live `/v1/models`, shows a
  checkbox list (already-added models are unchecked), select and import.
- **Enable/disable** a model without deleting it (e.g. quota exhausted) — a
  card toggle; **image input** (`supports_images`) is a card toggle too
  (left of the enable switch). A search box filters cards by model id or
  alias. Context length and prices display read-only on the card; editing
  them (and aliases) goes through `gateway.json`.
- **Allowlist mode** (仅允许列表内模型, default off):
  - off + empty list → unmanaged, every model passes through (backward
    compatible);
  - on → only enabled models may be requested; anything else gets a clear 404.
- Disabled models and dangling aliases are hidden from `/v1/models`.

---

## 7. Model naming & aliases

Agents request models as:

- **Composite:** `provider/model` — e.g. `openai/gpt-4o` (`provider` matches
  the provider's name or id).
- **Alias:** any short name you define, e.g. `fast` → `gpt-4o-mini`. Aliases
  win over composite names and are global across providers.

`GET /v1/models` lists every enabled managed model as `provider/model` plus
all valid aliases.

---

## 8. Connecting agents & tools

Anything that speaks OpenAI works:

```python
from openai import OpenAI
client = OpenAI(base_url="http://127.0.0.1:8000/v1", api_key="anything")
```

```bash
curl http://127.0.0.1:8000/v1/chat/completions \
  -H "Content-Type: application/json" \
  -d '{"model":"openai/gpt-4o","messages":[{"role":"user","content":"hi"}],"stream":true}'
```

If local API auth is enabled, use one of the gateway's auth keys as
`api_key` (Bearer token).

Streaming (SSE) and non-streaming responses are both supported and passed
through byte-for-byte.

---

## 9. Config file reference (`gateway.json`)

```json
{
  "api_port": 8000,
  "ui_port": 8001,
  "default_cooldown_secs": 60,
  "auth": { "enabled": false, "keys": [] },
  "proxy_mode": "auto",
  "proxy_url": "",
  "strategy": {
    "filter": { "lock_model_group": true, "lock_provider": true },
    "sort": ["I", "J"]
  },
  "model_groups": [
    { "id": "gpt-4o", "entries": [["openai", "gpt-4o"], ["azure", "gpt-4o"]] }
  ],
  "providers": [
    {
      "id": "p-xxx",
      "name": "openai",
      "base_url": "https://api.openai.com/v1",
      "protocol": "openai",
      "rpm_limit": null,
      "tpm_limit": null,
      "proxy_mode": "inherit",
      "proxy_url": "",
      "keys": [
        { "id": "k-xxx", "key": "sk-...", "label": "main", "cooldown_secs": null,
          "seed_rpm": null, "seed_tpm": null, "seed_success_rate": null,
          "seed_avg_tftt_ms": null, "seed_tps": null }
      ],
      "models": [ { "id": "gpt-4o", "enabled": true } ],
      "model_allowlist_only": false,
      "aliases": { "fast": "gpt-4o-mini" }
    }
  ]
}
```

**File location** (without `--config`): the gateway looks at the
`gateway.json` **next to the exe** first; if it is missing or damaged (its own
`.bak` included), it falls back to `%LOCALAPPDATA%\sakura-llmgateway\gateway.json`
— and a config found there is **copied verbatim to the exe side** at startup
(stats included; the old file stays in place). If both primary locations hold
nothing usable but the working directory happens to have one (legacy layout),
it is rescued and migrated the same way. If nothing exists anywhere, a fresh
config is created next to the exe. From then on the gateway reads and writes
only that one file. An explicit `--config <path>` always uses exactly that
file — no search, no migration.

| Field | Meaning |
|---|---|
| `api_port` / `ui_port` | Local API and console ports (restart to apply) |
| `default_cooldown_secs` | 429 cooldown when no `Retry-After` and no per-key override |
| `auth` | Optional Bearer auth for the local `/v1` API |
| `proxy_mode` | Global outbound proxy: `auto` (default, follow HTTP_PROXY etc. env vars) / `direct` (never) / `manual` (use `proxy_url`) |
| `proxy_url` | Proxy URL for `proxy_mode = "manual"`; http(s) + socks5/socks5h, credentials may be embedded (`user:pass@host:port`) |
| `keys[].cooldown_secs` | Per-key cooldown override; `null` = global default |
| `keys[].seed_*` | Preset initial metrics (`seed_rpm`/`seed_tpm`/`seed_success_rate`/`seed_avg_tftt_ms`/`seed_tps`); auto-overridden once the key serves traffic. All optional, see §4.3 |
| `providers[].rpm_limit` / `tpm_limit` | Manual RPM/TPM cap; `null` = no cap (console shows the live auto-detected aggregate) |
| `providers[].proxy_mode` | Per-provider proxy override: `inherit` (default, follow the global setting) / `direct` / `manual` (use this provider's `proxy_url`) |
| `providers[].proxy_url` | Proxy URL for this provider's `proxy_mode = "manual"` |
| `strategy.mode` | Routing mode: `ttft` (default, hedged racing) / `classic` (sequential walk) |
| `strategy.filter` | `lock_model_group` + `lock_provider` (both ON = exact provider+model); see §4.2 |
| `strategy.sort` | 0–3 of A–K (ordered, no dups) — the classic-mode sort stack |
| `hedge_pool_cap` / `hedge_header_deadline_secs` | ttft mode: racing pool cap (default 10) / pointer header wait in seconds (default 2, then pool) |
| `model_groups` | Same logical model across providers (entries `[provider_id, upstream_model]`); see §4.2 |
| `models` | Managed catalog; empty = unmanaged |
| `model_allowlist_only` | Reject models not in the (non-empty) list |
| `aliases` | Client-visible name → upstream model |
| `providers[].protocol` | Upstream protocol: `openai` (default) or `anthropic`, see section 5 (added in v0.3.0) |

The file is rewritten atomically on every console change. Editing it by hand
while the gateway runs is fine — but console changes overwrite manual ones.

> **Warning:** `llm-gateway/test/gateway.json` in some working copies contains
> real API keys used for local testing — never commit or share it.

---

## 10. Testing with the mock upstream

```bash
cargo run --bin mock_upstream          # 127.0.0.1:9001
cargo run -- --config test/gateway.json
```

`sk-bad` always returns 429 (`Retry-After: 2`), `sk-dead` always returns 401 —
handy for watching rotation and quarantine in action.

---

## 11. Troubleshooting

| Symptom | Cause & fix |
|---|---|
| Client gets 429 although keys look available | The remaining keys are all cooling/invalid; hover a key's status for its last error. Fix or clear the invalid keys. |
| A key shows 无效 / Invalid | Upstream rejected the auth (401/403) — the key is revoked, mistyped, or out of quota tier. Fix it and click 解除无效 / Clear. |
| Request counter climbs fast with few real requests | Each agent tool call is one API request, and each 429 retry counts per attempt. The 401 quarantine + 429 backoff (added in v0.2) keep this minimal; dead keys now cost at most 1 call per 30 min. |
| `cargo run` asks which binary | Use `cargo run --bin llm-gateway`, or just run the built executable / start scripts. |
| Port already in use | Another gateway instance is running (`taskkill //F //IM llm-gateway.exe` on Windows) or change `api_port`/`ui_port`. |
| Port change didn't take effect | Ports apply on restart. |
| `.bat` window flashes and closes | Re-download the fixed scripts (pure ASCII versions); run them from an existing cmd window to see the error. |

---

## 12. Admin REST API (used by the console)

All on `http://127.0.0.1:8001`:

| Method & path | Purpose |
|---|---|
| `GET /api/status` | Full snapshot: settings + per-provider keys (masked) with cooling/invalid/requests/last_error |
| `GET/POST /api/providers` | List / create providers |
| `PUT/DELETE /api/providers/{id}` | Update / delete a provider |
| `POST /api/providers/{id}/keys` · `DELETE /api/providers/{id}/keys/{key_id}` · `PUT /api/providers/{id}/keys/{key_id}` | Add / remove keys / update a key's metric seeds |
| `PUT /api/providers/{id}/rate-limits` | Set provider RPM/TPM limits (`{rpm_limit, tpm_limit}`, null = clear) |
| `POST /api/proxy/test` | Probe a provider's proxy draft (GET its base_url; any status = reachable) |
| `DELETE /api/keys/{key_id}/cooldown` | Clear a key's cooldown **or** invalid quarantine |
| `POST /api/providers/{id}/models` · `DELETE .../models/{model_id}` · `PUT .../models/{model_id}` | Add / remove / toggle a managed model |
| `GET /api/providers/{id}/upstream-models` | Fetch the provider's live `/v1/models` |
| `POST /api/providers/{id}/models/import` | Bulk import `{ "models": ["a", "b"] }` |
| `PUT /api/settings` | Update global settings |
