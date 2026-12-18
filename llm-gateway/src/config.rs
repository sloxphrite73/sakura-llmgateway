use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

type ConfigResult<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// `path` plus an extra suffix: `gateway.json` → `gateway.json.tmp` / `.bak`.
/// (`with_extension` would replace the existing extension instead of appending.)
pub fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

/// Write temp file → `sync_all` → rename over the target.
///
/// Two failure modes this removes, both seen in the field:
///  * a hard kill (task manager, power cut) landing mid-write must leave the
///    previous file intact, so the temp file is completed and flushed *before*
///    it replaces anything;
///  * without the fsync, NTFS may commit the rename (size + directory entry)
///    while the data blocks are still dirty in the page cache. A power cut then
///    leaves a file of exactly the right length filled with NUL bytes — which is
///    how two `gateway.json` files ended up 23 KB of zeros.
pub fn write_atomic(path: &Path, contents: &str) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = sibling(path, ".tmp");
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(contents.as_bytes())?;
        f.sync_all()?;
    }
    refresh_backup(path);
    std::fs::rename(&tmp, path)
}

/// Keep `<file>.bak` as the last good copy, refreshed at most once a minute (the
/// hot save path runs every few seconds on a ~23 KB file). A damaged target is
/// never copied over the backup: only files that still parse get promoted.
fn refresh_backup(path: &Path) {
    let bak = sibling(path, ".bak");
    let recent = std::fs::metadata(&bak)
        .and_then(|m| m.modified())
        .map(|t| t.elapsed().map(|age| age.as_secs() < 60).unwrap_or(false))
        .unwrap_or(false);
    if recent || !path.exists() {
        return;
    }
    let parses = std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .is_some();
    if parses {
        let _ = std::fs::copy(path, &bak);
    }
}

fn default_pool_id() -> String {
    "default".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiKey {
    #[serde(default = "crate::new_id")]
    pub id: String,
    pub key: String,
    /// User-facing display name (replaces the old `label`; old configs migrate
    /// via the alias). Empty = display the masked key form instead.
    #[serde(default, alias = "label", skip_serializing_if = "String::is_empty")]
    pub display_name: String,
    #[serde(default = "default_pool_id")]
    pub pool_id: String,
    /// Per-key cooldown override in seconds. `None` = use global default.
    #[serde(default)]
    pub cooldown_secs: Option<u64>,
    // --- metric seeds (spec §2.2 "手动 seed + 自动覆盖"): pre-set initial values
    // used only while a key has no live measurement history (fill_rows `None`
    // branch leaves the skeleton; the `Some(m)` branch overwrites with live
    // data once any request touches the key). All `None` = use the built-in
    // defaults (success_rate 1.0, others 0), so old configs load unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed_rpm: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed_tpm: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed_success_rate: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed_avg_tftt_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed_tps: Option<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManagedModel {
    pub id: String,
    #[serde(default = "bool_true")]
    pub enabled: bool,
    /// Max context window in tokens (informational; shown on the model card as
    /// e.g. "128k"). Edited from the UI in K units (UI value × 1000 → tokens).
    /// `None`/missing = unknown (shown as 0). Backward-compatible: old configs
    /// without the field load as `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_length: Option<u32>,
    /// Whether this model accepts image input (vision/multimodal). Declared in
    /// `/v1/models` so OpenAI-compatible clients (including DSH's catalog) can
    /// discover image-capable models. `false` (default) = text-only.
    #[serde(default)]
    pub supports_images: bool,
}

fn bool_true() -> bool {
    true
}

/// Default total hold budget for zero-failure mode (seconds).
fn default_max_hold_secs() -> u64 {
    120
}

/// Default bench time for a 401/403-rejected key (1h).
fn default_auth_invalid_secs() -> u64 {
    3600
}

/// Default bench time for a quota-exhausted key (5h).
fn default_quota_cooldown_secs() -> u64 {
    5 * 3600
}

/// Default bench time for a transport-level failure (1s): the upstream never
/// saw the request, so the key spent nothing and must come back fast.
fn default_transport_error_cooldown_secs() -> u64 {
    1
}

/// Default per-request budget for transport failures (no upstream quota spent).
fn default_max_transport_retries() -> u32 {
    24
}

/// Default hedge racing-pool cap (strategy.mode = "ttft"): how many promoted
/// fires (headers past the pointer deadline) + first-byte racers may be in
/// flight at once before the pointers pause.
fn default_hedge_pool_cap() -> u32 {
    10
}

/// Default hedge pointer header deadline in seconds (strategy.mode = "ttft"):
/// how long a pointer waits for a fire's response headers before the fire is
/// promoted into the racing pool and the pointer walks on.
fn default_hedge_header_deadline_secs() -> u64 {
    2
}

/// Inactivity timeout that still allows a long-context prefill to complete.
fn default_upstream_read_timeout_secs() -> u64 {
    300
}

// ---------------------------------------------------------------------------
// Network proxy (proxy-settings consensus, 2026-12)
// ---------------------------------------------------------------------------

/// Outbound proxy mode for ALL gateway traffic (inference, count_tokens,
/// upstream model fetches, balance polling, catalog refresh). `auto`
/// (default) = the reqwest default behavior the gateway always had: follow
/// `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY`/`NO_PROXY` env vars (env users keep
/// working bit-for-bit after upgrading). `direct` = never proxy, explicitly.
/// `manual` = `proxy_url` overrides everything, env vars included (once a
/// manual proxy is set reqwest stops reading env detection, so a stale
/// `NO_PROXY` var cannot surprise a manual user).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProxyMode {
    Auto,
    Direct,
    Manual,
}

impl Default for ProxyMode {
    fn default() -> Self {
        Self::Auto
    }
}

/// Per-provider proxy override. `inherit` (default) = the global `proxy_mode`
/// decides; `direct` = this provider never goes through a proxy (the domestic
/// providers in a mixed pool); `manual` = this provider uses its own
/// `proxy_url`, ignoring the global setting. Loopback base_urls are always
/// direct regardless of any of this (see [`is_loopback_url`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderProxyMode {
    Inherit,
    Direct,
    Manual,
}

impl Default for ProviderProxyMode {
    fn default() -> Self {
        Self::Inherit
    }
}

/// Proxy URL schemes the gateway accepts. `socks5` = local DNS resolution,
/// `socks5h` = the proxy resolves the hostname (usually steadier behind a
/// firewall). reqwest implements the socks family in hyper-util (the `socks`
/// feature is an EMPTY feature — no new dependencies), and without the
/// feature a `socks5://` URL parses fine but then fails at connect with a
/// misleading error, which is why the scheme is also validated at save time.
pub const PROXY_SCHEMES: [&str; 4] = ["http", "https", "socks5", "socks5h"];

/// Validate a proxy URL: known scheme + non-empty authority. Credentials may
/// be embedded (`http://user:pass@host:port` — reqwest turns them into Proxy
/// Basic auth, or SOCKS username/password auth for socks5://).
pub fn validate_proxy_url(url: &str) -> Result<(), String> {
    let url = url.trim();
    let (scheme, rest) = url
        .split_once("://")
        .ok_or("proxy url must look like scheme://host[:port]")?;
    if !PROXY_SCHEMES.contains(&scheme.to_ascii_lowercase().as_str()) {
        return Err(format!(
            "proxy url scheme `{scheme}` is not supported (use http/https/socks5/socks5h)"
        ));
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return Err("proxy url host is empty".into());
    }
    Ok(())
}

/// Final-state validation for a (mode, url) pair: `manual` requires a valid
/// URL; a non-empty URL must be valid whatever the mode (a typo should fail
/// at save time, not sit dormant until someone switches to manual).
pub fn validate_proxy(mode: ProxyMode, url: &str) -> Result<(), String> {
    let url = url.trim();
    if !url.is_empty() {
        validate_proxy_url(url)?;
    }
    if mode == ProxyMode::Manual && url.is_empty() {
        return Err("manual proxy mode requires a proxy url".into());
    }
    Ok(())
}

fn provider_proxy_is_inherit(m: &ProviderProxyMode) -> bool {
    matches!(m, ProviderProxyMode::Inherit)
}

/// True when a URL's host is a loopback address (localhost / 127.0.0.1 / ::1).
/// Loopback upstreams (mock_upstream, local test servers) NEVER go through a
/// proxy, whatever the settings say — a manual proxy silently breaking every
/// local test setup is a support trap (reqwest has no built-in loopback
/// bypass). The `127.0.0.1.evil.com` suffix shape must not match.
pub fn is_loopback_url(url: &str) -> bool {
    let Some((_, rest)) = url.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = match authority.strip_prefix('[') {
        // "[::1]:8443" → "::1"
        Some(v6) => v6.split(']').next().unwrap_or(""),
        // "127.0.0.1:9001" — an unbracketed authority is never raw IPv6, so
        // the last ':' is the port separator.
        None => authority.rsplit_once(':').map(|(h, _)| h).unwrap_or(authority),
    };
    matches!(host, "localhost" | "127.0.0.1" | "::1")
}

/// Which upstream client a request should use after the loopback hard rule
/// and the provider→global override chain. Pure; unit-tested.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyDecision {
    /// The reqwest default: honor the HTTP(S)_PROXY/NO_PROXY env vars.
    /// This is exactly the pre-setting behavior, preserved under `auto`.
    Auto,
    /// No proxy, ever (reqwest `ClientBuilder::no_proxy()` — also disables
    /// env detection).
    Direct,
    /// All traffic through this URL; env vars are ignored entirely.
    Manual(String),
}

/// Resolve the effective proxy decision for one provider's traffic:
/// ① a loopback base_url is always Direct; ② a provider override (direct or
/// a manual URL); ③ `inherit`/`None` → the global mode. `provider_mode` is
/// `None` for gateway-global calls (catalog refresh) — no base_url, no
/// override. An invalid manual URL can only reach here through a hand-edited
/// config file (every write path validates) — it degrades to Auto instead of
/// breaking traffic.
pub fn effective_proxy(
    global_mode: ProxyMode,
    global_url: &str,
    provider_mode: Option<ProviderProxyMode>,
    provider_url: &str,
    base_url: &str,
) -> ProxyDecision {
    if is_loopback_url(base_url) {
        return ProxyDecision::Direct;
    }
    let manual = |url: &str| match validate_proxy_url(url) {
        Ok(()) => ProxyDecision::Manual(url.trim().to_string()),
        Err(_) => ProxyDecision::Auto,
    };
    match provider_mode {
        Some(ProviderProxyMode::Direct) => ProxyDecision::Direct,
        Some(ProviderProxyMode::Manual) => manual(provider_url),
        Some(ProviderProxyMode::Inherit) | None => match global_mode {
            ProxyMode::Auto => ProxyDecision::Auto,
            ProxyMode::Direct => ProxyDecision::Direct,
            ProxyMode::Manual => manual(global_url),
        },
    }
}

/// Total upstream timeout (streams may legitimately run for many minutes).
fn default_upstream_total_timeout_secs() -> u64 {
    900
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Provider {
    #[serde(default = "crate::new_id")]
    pub id: String,
    pub name: String,
    /// OpenAI-compatible base URL, e.g. `https://api.openai.com/v1`
    pub base_url: String,
    #[serde(default)]
    pub keys: Vec<ApiKey>,
    /// Managed model catalog. Empty = unmanaged (all models pass through).
    #[serde(default)]
    pub models: Vec<ManagedModel>,
    /// When true and `models` is non-empty, only enabled models in the list may be requested.
    #[serde(default)]
    pub model_allowlist_only: bool,
    /// alias -> upstream model name, e.g. {"gpt4o": "gpt-4o-2024-08-06"}
    #[serde(default)]
    pub aliases: std::collections::BTreeMap<String, String>,
    /// Wire protocol this upstream speaks: `"openai"` (default) or `"anthropic"`.
    /// Auth header, request path and body format all follow from this.
    #[serde(default)]
    pub protocol: String,
    /// Whether this upstream exposes a bill/credit balance API (fills the
    /// `bill_balance` sort attribute, spec §2.2). `false` (default) = +∞, skip polling.
    /// Tier A (same key as inference): Moonshot / SiliconFlow / Novita / Requesty /
    /// OpenRouter. Tier B (cloud AK/SK, skip unless creds exist): Fireworks /
    /// Volcengine / Alibaba.
    #[serde(default)]
    pub has_bill_balance_api: bool,
    /// Per-model input price in CNY per 1M tokens (logical model id -> price). Missing entry
    /// = 0 (free). Feeds the `price` strategy sort attribute (I, spec §2.2).
    #[serde(default)]
    pub price_table: std::collections::BTreeMap<String, f64>,
    /// Per-model output price in CNY per 1M tokens (logical model id -> price).
    /// Missing entry = 0. Shown on the model card alongside the input price.
    #[serde(default)]
    pub output_price_table: std::collections::BTreeMap<String, f64>,
    /// Manual per-provider RPM cap (provider detail "配额与速率" panel). `None` =
    /// auto — the UI shows the live aggregate of this provider's key metrics
    /// (read-only) and saves nothing. Informational only (not enforced as
    /// throttling; the strategy layer's `rpm` sort attribute uses per-key live
    /// metrics, spec §2.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rpm_limit: Option<u32>,
    /// Manual per-provider TPM cap (spec §2.2). `None` = auto.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tpm_limit: Option<u32>,
    /// Per-provider proxy override: `inherit` (default) = the global
    /// `proxy_mode` decides; `direct` = never proxied; `manual` = use
    /// `proxy_url`, ignoring the global setting.
    #[serde(default, skip_serializing_if = "provider_proxy_is_inherit")]
    pub proxy_mode: ProviderProxyMode,
    /// Proxy URL for this provider's `proxy_mode = "manual"`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub proxy_url: String,
}

impl Provider {
    /// Wire protocol of this upstream (`openai` when unset — back-compat).
    pub fn protocol(&self) -> crate::protocol::Protocol {
        crate::protocol::Protocol::parse(&self.protocol)
    }

    /// Allowlist check: pass when allowlist is off, or the list is empty (unmanaged),
    /// or the model is present and enabled.
    pub fn model_allowed(&self, model: &str) -> bool {
        !self.model_allowlist_only
            || self.models.is_empty()
            || self.models.iter().any(|m| m.id == model && m.enabled)
    }
}

// ---------------------------------------------------------------------------
// Routing strategy layer (spec §2.1, §2.3, §4.2; impl-spec §2.1, §4.2)
// ---------------------------------------------------------------------------

/// One user-selectable sort key (spec §5.2: A–J; K added post-spec: composite
/// availability = smoothed success_rate × capacity headroom). Serializes as the single
/// uppercase letter `"A"`..`"K"` so `gateway.json` reads `"sort": ["I","J"]`.
/// The comparison direction + attribute live in `strategy.rs` (`impl SortKey`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SortKey {
    A, // success_rate      desc
    B, // rpm               desc
    C, // tpm               desc
    D, // avg_tftt          asc
    E, // token_balance     desc
    F, // token_balance     asc
    G, // bill_balance      desc
    H, // bill_balance      asc
    I, // price             asc
    J, // tps               desc
    K, // availability      desc (smoothed success_rate × capacity headroom)
}

/// Routing execution mode — the preset the strategy page shows.
/// `ttft` (the default): hedged racing — the table is K-sorted, dealt into
/// 2–3 shards each walked by its own pointer in parallel; a 429 skips to the
/// next row at once, an accepted (non-429) request hangs (≤5) while the
/// pointers keep firing; the first response body byte wins and everything
/// else is cancelled. A fully-walked table re-sorts and starts a new round;
/// hanging requests survive across rounds. `classic`: the sequential
/// filter + sort-stack + cursor walk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StrategyMode {
    Ttft,
    Classic,
}

impl Default for StrategyMode {
    fn default() -> Self {
        Self::Ttft
    }
}

/// Two filter toggles (spec §4) that shrink the full `(provider, model, key)`
/// table to a candidate subset. Defaults are both `true` = the north-compat
/// "exact (provider, model), only round keys" = current gateway behavior.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Filter {
    /// ON = restrict to the requested model's group (same logical model across
    /// providers). ON + `lock_provider` = exact (provider, model).
    #[serde(default = "bool_true")]
    pub lock_model_group: bool,
    /// ON = restrict to the provider resolved from the request. When the request
    /// carries no provider, this auto-degrades to OFF (spec §3 ①).
    #[serde(default = "bool_true")]
    pub lock_provider: bool,
}

impl Default for Filter {
    fn default() -> Self {
        Self { lock_model_group: true, lock_provider: true }
    }
}

/// User strategy: 2 filter toggles + an ordered, de-duplicated sort stack of
/// 0..=3 keys (spec §5.2). `Strategy::default()` = both ON + empty sort, which
/// under D1 cursor rotation reproduces the current round-robin-skip-cooldown
/// behavior (impl-spec §0 north-compat rule, §9).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Strategy {
    #[serde(default)]
    pub filter: Filter,
    /// Routing execution mode (ttft hedge / classic walk); missing = ttft.
    #[serde(default)]
    pub mode: StrategyMode,
    /// Ordered user sort keys (3rd/4th/5th in the comparator). 0..=3, no dups.
    /// Validated/deduped/capped on load (impl-spec §4.2).
    #[serde(default)]
    pub sort: Vec<SortKey>,
}

impl Default for Strategy {
    fn default() -> Self {
        Self { filter: Filter::default(), mode: StrategyMode::default(), sort: Vec::new() }
    }
}

/// A logical model group (spec §1, §2.3): the same logical model offered by one
/// or more providers, each possibly under a different upstream model id. An
/// empty `model_groups` = no cross-provider routing; the request model becomes
/// a single-member group and behavior is unchanged (impl-spec §9).
///
/// `entries` are `(provider_id, upstream_model)` pairs (impl-spec §2.3, §7) so
/// cross-provider same-model-different-upstream-name cases (e.g. OpenAI
/// `gpt-4o` vs a mirror's `gpt-4o-2024-08`) carry the real upstream name.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelGroup {
    pub id: String,
    #[serde(default)]
    pub entries: Vec<(String, String)>,
}

fn default_pool_port() -> u16 {
    8000
}

/// Per-pool listener and routing execution mode. Shared provider/model
/// definitions remain on Config; keys refer to their owning pool via pool_id.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PoolConfig {
    pub id: String,
    pub name: String,
    #[serde(default = "default_pool_port")]
    pub api_port: u16,
    #[serde(default = "bool_true")]
    pub enabled: bool,
    #[serde(default)]
    pub mode: StrategyMode,
}

impl PoolConfig {
    fn default_pool(api_port: u16, mode: StrategyMode) -> Self {
        Self {
            id: "default".into(),
            name: "默认池".into(),
            api_port,
            enabled: true,
            mode,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub api_port: u16,
    /// Pool definitions. Empty only before legacy normalization.
    #[serde(default)]
    pub pools: Vec<PoolConfig>,
    /// Number of keys per provider across all pools, computed at pool projection time.
    #[serde(skip)]
    pub provider_key_counts: std::collections::BTreeMap<String, usize>,
    pub ui_port: u16,
    /// Default cooldown for a 429'd key (when neither Retry-After nor per-key override exists).
    pub default_cooldown_secs: u64,
    /// Zero-failure mode (PASS §38): when every valid key is cooling, hold the
    /// request until the soonest key recovers instead of 429ing the client —
    /// bounded by this total hold budget (seconds). 0 = never hold (old
    /// behavior: immediate 429).
    #[serde(default = "default_max_hold_secs")]
    pub max_hold_secs: u64,
    /// How long a key rejected with 401/403 is benched as 异常 (invalid), in
    /// seconds. Configurable because "revoked" vs "transient auth wave" can't be
    /// told apart — the user tunes how fast a rejected key comes back.
    #[serde(default = "default_auth_invalid_secs")]
    pub auth_invalid_secs: u64,
    /// How long a key whose PLAN is exhausted (429 quota) is benched, in seconds.
    /// A quota reset can't be estimated from the 60s usage window, so this is the
    /// fallback; an upstream `Retry-After` always wins when present.
    #[serde(default = "default_quota_cooldown_secs")]
    pub quota_cooldown_secs: u64,
    /// Cap on the window-drain estimate for an ordinary rate-limit 429 (rpm/tpm),
    /// in seconds. `None` (default) keeps the historical behaviour: the estimate
    /// is whatever `window_recovery_secs` computes, clamped to [2, 900].
    ///
    /// Set it (e.g. 10) to trade "wait for the window to drain" for "rotate on
    /// quickly and let the next key try": with long-context traffic a single
    /// request can eat most of a key's TPM budget, the 60s estimate benches that
    /// key for the rest of the minute, and the whole pool can end up cooling at
    /// once. A short cap keeps the rotation moving (more 429s seen, less wall
    /// clock spent waiting). `Retry-After` and a per-key `cooldown_secs` still
    /// win over this cap, and it never *lengthens* an estimate.
    #[serde(default)]
    pub rate_limit_cooldown_secs: Option<u64>,
    /// When true, the window-drain estimate for a rate-limit 429 stops assuming
    /// the retried request will consume another `avg_req` tokens ("a 429 does not
    /// spend TPM"). With long contexts that extra term alone usually pushes the
    /// estimate to the full window, so this shortens cooldowns without touching
    /// the observed usage. Default false = historical behaviour.
    #[serde(default)]
    pub rate_limit_assume_free: bool,
    /// Cooldown for a key whose request failed at the transport layer (connect /
    /// TLS / send / read before any response). The upstream never saw the
    /// request, so the key did not spend any of its quota — benching it for the
    /// old 5s was pure lost capacity: a burst of flaky connections used to bench
    /// the whole pool and stall every request. Default 1s (was a hard-coded 5).
    #[serde(default = "default_transport_error_cooldown_secs")]
    pub transport_error_cooldown_secs: u64,
    /// How many transport failures ONE client request may absorb before giving
    /// up. These failures cost no upstream quota, so the per-request budget is
    /// separate from the hold budget (`max_hold_secs`).
    /// Default 24 — enough to walk a 17-key pool twice.
    #[serde(default = "default_max_transport_retries")]
    pub max_transport_retries: u32,
    /// Hedge racing-pool cap (strategy.mode = "ttft"): how many promoted
    /// fires (headers past the pointer deadline) + first-byte racers may be
    /// in flight at once. Pointers pause while the pool is full; a pool entry
    /// resolving with an error frees its slot.
    #[serde(default = "default_hedge_pool_cap")]
    pub hedge_pool_cap: u32,
    /// Hedge pointer header deadline, in seconds (strategy.mode = "ttft"):
    /// a pointer waits at most this long for a fire's response headers; past
    /// the deadline the fire is promoted into the racing pool (it keeps
    /// racing headers→first byte there) and the pointer walks on to the next
    /// row — slow headers / slow 429s never pin a pointer again.
    #[serde(default = "default_hedge_header_deadline_secs")]
    pub hedge_header_deadline_secs: u64,
    /// Upstream inactivity timeout, in seconds — the longest the gateway waits
    /// for the next byte before treating the connection as stalled.
    ///
    /// This is measured from the moment the request is sent, so it has to cover
    /// the provider's **prefill**: with a 400K-token prompt the upstream can sit
    /// silently for minutes before returning response headers. The old hard-coded
    /// 120s cut those requests off and rotated keys, which made long-context
    /// traffic both slow (each retry re-sent the whole body) and self-defeating
    /// (every retry hit the same prefill wall). 300s covers the observed worst
    /// case while still detecting a genuinely dead connection.
    #[serde(default = "default_upstream_read_timeout_secs")]
    pub upstream_read_timeout_secs: u64,
    /// Total upstream request timeout, in seconds. Must exceed the read timeout;
    /// a stream that keeps emitting bytes can legitimately run for a long time.
    #[serde(default = "default_upstream_total_timeout_secs")]
    pub upstream_total_timeout_secs: u64,
    /// Outbound proxy for ALL gateway traffic (inference, count_tokens,
    /// upstream model fetches, balance polling, catalog refresh). `auto`
    /// (default) = follow HTTP_PROXY/HTTPS_PROXY/ALL_PROXY/NO_PROXY env vars
    /// (the pre-setting behavior); `direct` = never; `manual` = `proxy_url`
    /// overrides everything. Per-provider overrides live on each Provider.
    #[serde(default)]
    pub proxy_mode: ProxyMode,
    /// Proxy URL for `proxy_mode = "manual"`: http/https/socks5/socks5h,
    /// credentials may be embedded (`http://user:pass@host:port`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub proxy_url: String,
    pub providers: Vec<Provider>,
    /// Currency -> USD rate (e.g. `{"CNY": 0.14}`), for normalizing `bill_balance`
    /// to USD so the G/H sorts are comparable cross-currency (decision ④A). USD
    /// values need no entry; unknown currency -> +inf (not comparable). See
    /// doc/research/provider-balance-apis.md.
    #[serde(default)]
    pub currency_rates: std::collections::BTreeMap<String, f64>,
    /// Routing strategy (spec §5). Default = both filter toggles ON + empty
    /// sort = current round-robin-skip-cooldown behavior (impl-spec §0).
    #[serde(default)]
    pub strategy: Strategy,
    /// Logical model groups enabling cross-provider fallback (spec §1, §2.3).
    /// Empty = every model is a single-member group; behavior unchanged.
    #[serde(default)]
    pub model_groups: Vec<ModelGroup>,
    /// Selected console theme id (= directory name under themes/, built-in or
    /// external). None = built-in default ("sakura-dark").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            api_port: 8000,
            pools: Vec::new(),
            provider_key_counts: std::collections::BTreeMap::new(),
            ui_port: 8001,
            default_cooldown_secs: 60,
            max_hold_secs: default_max_hold_secs(),
            auth_invalid_secs: default_auth_invalid_secs(),
            quota_cooldown_secs: default_quota_cooldown_secs(),
            // Ship the historical behaviour as the default: capping rate-limit
            // cooldowns and dropping the "a retry costs another avg_req" term both
            // raise the number of 429s a request walks through, which is the right
            // trade for long-context traffic but not for everyone. Opt in via the
            // settings page (`rate_limit_cooldown_secs` / `rate_limit_assume_free`).
            rate_limit_cooldown_secs: None,
            rate_limit_assume_free: false,
            transport_error_cooldown_secs: default_transport_error_cooldown_secs(),
            max_transport_retries: default_max_transport_retries(),
            hedge_pool_cap: default_hedge_pool_cap(),
            hedge_header_deadline_secs: default_hedge_header_deadline_secs(),
            upstream_read_timeout_secs: default_upstream_read_timeout_secs(),
            upstream_total_timeout_secs: default_upstream_total_timeout_secs(),
            proxy_mode: ProxyMode::default(),
            proxy_url: String::new(),
            providers: Vec::new(),
            currency_rates: std::collections::BTreeMap::new(),
            strategy: Strategy::default(),
            model_groups: Vec::new(),
            theme: None,
        }
    }
}

impl Config {
    /// Parse a config from a raw JSON string without touching disk. Used by the import
    /// endpoint's validate-then-swap: the whole file is rejected on any error —
    /// including proxy fields (strict; a hand-edited bad URL must not import).
    pub fn parse_str(raw: &str) -> ConfigResult<Self> {
        let mut cfg: Config = serde_json::from_str(raw)
            .map_err(|e| format!("invalid config: {e}"))?;
        cfg.normalize_strategy();
        cfg.normalize_pools();
        cfg.validate_pools()?;
        cfg.validate_proxy_all()?;
        Ok(cfg)
    }

    /// Migrate the legacy single-pool projection into the canonical pool list.
    /// This is idempotent and also assigns legacy keys to the default pool.
    pub fn normalize_pools(&mut self) {
        if self.pools.is_empty() {
            self.pools.push(PoolConfig::default_pool(self.api_port, self.strategy.mode));
        }
        for provider in &mut self.providers {
            for key in &mut provider.keys {
                if key.pool_id.trim().is_empty() {
                    key.pool_id = default_pool_id();
                }
            }
        }
    }

    /// Validate pool identity, unique listener ports and per-pool key ownership.
    pub fn validate_pools(&self) -> Result<(), String> {
        if self.pools.is_empty() {
            return Err("at least one pool is required".into());
        }
        let mut ids = std::collections::HashSet::new();
        let mut names = std::collections::HashSet::new();
        let mut ports = std::collections::HashSet::new();
        for pool in &self.pools {
            if pool.id.trim().is_empty() || !ids.insert(pool.id.as_str()) {
                return Err(format!("pool id `{}` is empty or duplicated", pool.id));
            }
            let normalized_name = pool.name.trim().to_lowercase();
            if normalized_name.is_empty() || !names.insert(normalized_name) {
                return Err(format!("pool name `{}` is empty or duplicated", pool.name));
            }
            if pool.api_port == 0 || !ports.insert(pool.api_port) {
                return Err(format!("pool `{}` has an invalid or duplicated API port", pool.id));
            }
        }
        if self.ui_port == 0 {
            return Err("the management UI port must be between 1 and 65535".into());
        }
        if ports.contains(&self.ui_port) {
            return Err("the management UI port cannot be shared with a pool API port".into());
        }
        let mut provider_ids = std::collections::HashSet::new();
        let mut key_ids = std::collections::HashSet::new();
        let mut secrets: std::collections::HashMap<&str, &str> = std::collections::HashMap::new();
        for provider in &self.providers {
            if provider.id.trim().is_empty() || !provider_ids.insert(provider.id.as_str()) {
                return Err(format!("provider id `{}` is empty or duplicated", provider.id));
            }
            for key in &provider.keys {
                if key.id.trim().is_empty() || !key_ids.insert(key.id.as_str()) {
                    return Err(format!("key id `{}` is empty or duplicated", key.id));
                }
                if !ids.contains(key.pool_id.as_str()) {
                    return Err(format!("key `{}` refers to unknown pool `{}`", key.id, key.pool_id));
                }
                if let Some(previous_pool) = secrets.insert(&key.key, &key.pool_id) {
                    if previous_pool != key.pool_id {
                        return Err(format!("the same API key is assigned to multiple pools (including `{previous_pool}` and `{}`)", key.pool_id));
                    }
                }
            }
        }
        Ok(())
    }

    /// Build a single-pool compatibility projection for existing App/runtime code.
    /// The global key counts are captured before filtering so shared provider quota
    /// limits can still be apportioned across keys owned by other pools.
    pub fn for_pool(&self, pool_id: &str) -> Option<Config> {
        let pool = self.pools.iter().find(|p| p.id == pool_id)?;
        let mut config = self.clone();
        config.provider_key_counts = self.providers.iter().map(|p| (p.id.clone(), p.keys.len())).collect();
        for provider in &mut config.providers {
            provider.keys.retain(|key| key.pool_id == pool_id);
        }
        config.api_port = pool.api_port;
        config.strategy.mode = pool.mode;
        Some(config)
    }

    /// Strict (mode, url) validation for every level — the import paths'
    /// counterpart of [`Self::fix_proxy_lenient`]. `manual` requires a valid
    /// URL; any non-empty URL must be valid, whatever the mode.
    pub fn validate_proxy_all(&self) -> ConfigResult<()> {
        crate::config::validate_proxy(self.proxy_mode, &self.proxy_url)
            .map_err(|e| format!("proxy: {e}"))?;
        for p in &self.providers {
            if p.proxy_mode == ProviderProxyMode::Manual && p.proxy_url.trim().is_empty() {
                return Err(format!(
                    "provider `{}`: manual proxy mode requires a proxy url",
                    p.name
                )
                .into());
            }
            if !p.proxy_url.trim().is_empty() {
                crate::config::validate_proxy_url(&p.proxy_url)
                    .map_err(|e| format!("provider `{}` proxy: {e}", p.name))?;
            }
        }
        Ok(())
    }

    /// Startup-load counterpart of [`Self::validate_proxy_all`]: never refuse
    /// to start over a bad proxy field (invariant: the gateway always starts)
    /// — warn and degrade instead (manual without a valid URL → auto/inherit;
    /// an invalid URL is cleared so it cannot bite a later mode switch).
    pub fn fix_proxy_lenient(&mut self) {
        if crate::config::validate_proxy(self.proxy_mode, &self.proxy_url).is_err() {
            eprintln!(
                "[gateway] WARNING: proxy setting ignored (bad mode/url) — falling back to auto"
            );
            self.proxy_mode = ProxyMode::Auto;
            if crate::config::validate_proxy_url(&self.proxy_url).is_err() {
                self.proxy_url.clear();
            }
        }
        for p in &mut self.providers {
            let bad_url = !p.proxy_url.trim().is_empty()
                && crate::config::validate_proxy_url(&p.proxy_url).is_err();
            let bad_manual =
                p.proxy_mode == ProviderProxyMode::Manual && p.proxy_url.trim().is_empty();
            if bad_url || bad_manual {
                eprintln!(
                    "[gateway] WARNING: provider `{}` proxy setting ignored (bad url) — falling back to inherit",
                    p.name
                );
                p.proxy_mode = ProviderProxyMode::Inherit;
                if bad_url {
                    p.proxy_url.clear();
                }
            }
        }
    }

    pub fn load(path: &Path) -> ConfigResult<Self> {
        if !path.exists() {
            let mut cfg = Config::default();
            cfg.normalize_pools();
            cfg.save(path)?;
            return Ok(cfg);
        }
        match Self::load_strict(path) {
            Ok(cfg) => Ok(cfg),
            Err(err) => {
                // A truncated / zero-filled file (hard kill, power loss) must not
                // cost the user their providers and keys: fall back to the last
                // copy that still parsed, and heal the damaged file with it.
                let bak = sibling(path, ".bak");
                if bak.exists() {
                    if let Ok(cfg) = Self::load_strict(&bak) {
                        eprintln!(
                            "[gateway] WARNING: {} is unreadable ({err}); recovered from {}",
                            path.display(),
                            bak.display()
                        );
                        // Restore the backup verbatim rather than re-serializing
                        // `cfg`: the file also carries the `stats` block, which this
                        // struct does not model, and re-serializing would zero the
                        // historical token counters.
                        if let Ok(raw) = std::fs::read_to_string(&bak) {
                            let _ = write_atomic(path, &raw);
                        }
                        return Ok(cfg);
                    }
                }
                Err(err)
            }
        }
    }

    /// Parse a config file, rejecting the shapes a damaged file takes in practice
    /// (zero length, or the right length full of NUL bytes) with a message that
    /// says *what* is wrong — "cannot be written" is a different failure entirely
    /// and used to be reported for these, sending readers after file permissions.
    fn load_strict(path: &Path) -> ConfigResult<Self> {
        let raw = std::fs::read_to_string(path)?;
        if raw.as_bytes().iter().all(|b| *b == 0) {
            return Err(format!(
                "{} holds {} bytes of NUL (truncated by a hard kill or an interrupted copy)",
                path.display(),
                raw.len()
            )
            .into());
        }
        // Notepad and friends prepend a UTF-8 BOM; serde_json rejects it.
        let raw = raw.trim_start_matches('\u{feff}');
        if raw.trim().is_empty() {
            return Err(format!("{} is empty", path.display()).into());
        }
        let mut cfg: Config = serde_json::from_str(raw)
            .map_err(|e| format!("failed to parse {}: {e}", path.display()))?;
        cfg.normalize_strategy();
        cfg.normalize_pools();
        if let Err(err) = cfg.validate_pools() {
            eprintln!("[gateway] WARNING: invalid pool config: {err}");
        }
        // Startup load is lenient about proxy fields: never refuse to start.
        cfg.fix_proxy_lenient();
        Ok(cfg)
    }

    /// Enforce the strategy sort invariants (impl-spec §4.2): ordered, no
    /// duplicates, at most 3 keys. Logs a warning when a loaded config needed
    /// fixing. Idempotent and safe to call on an already-valid config.
    pub fn normalize_strategy(&mut self) {
        let orig = self.strategy.sort.clone();
        let mut seen = std::collections::HashSet::new();
        let mut deduped: Vec<SortKey> = Vec::with_capacity(orig.len());
        for k in &orig {
            if seen.insert(*k) {
                deduped.push(*k);
            }
        }
        if deduped.len() > 3 {
            deduped.truncate(3);
        }
        if deduped != orig {
            eprintln!(
                "[gateway] strategy.sort had duplicates or exceeded 3 keys; \
                 normalized to {:?}",
                deduped
            );
        }
        self.strategy.sort = deduped;
    }

    /// Atomic save: write temp file, fsync it, then rename over the target.
    /// See [`write_atomic`] for why the fsync is not optional here.
    pub fn save(&self, path: &Path) -> ConfigResult<()> {
        let pretty = serde_json::to_string_pretty(self)?;
        write_atomic(path, &pretty)?;
        Ok(())
    }

    pub fn provider_by_id(&self, id: &str) -> Option<&Provider> {
        self.providers.iter().find(|p| p.id == id)
    }

    /// Resolve a client-supplied `model` string to (provider, upstream model).
    /// Supports `provider/model` and aliases (unique across providers).
    /// Returns `Err(reason)` when a route exists but the model is not allowed.
    pub fn resolve_model(&self, model: &str) -> Result<(String, String), String> {
        // exact alias match first (aliases win over composite names)
        for p in &self.providers {
            if let Some(m) = p.aliases.get(model) {
                if !p.model_allowed(m) {
                    return Err(format!(
                        "alias `{model}` points to model `{m}` which does not exist or is disabled on provider `{}`",
                        p.name
                    ));
                }
                return Ok((p.id.clone(), m.clone()));
            }
        }
        // composite `provider/model` — match on id or name
        if let Some((head, tail)) = model.split_once('/') {
            if let Some(p) = self
                .providers
                .iter()
                .find(|p| p.id == head || p.name == head)
            {
                if !p.model_allowed(tail) {
                    return Err(format!(
                        "model `{tail}` is not in the managed model list of provider `{}` (allowlist mode is on)",
                        p.name
                    ));
                }
                return Ok((p.id.clone(), tail.to_string()));
            }
        }
        Err(format!(
            "unknown model `{model}`. Use `provider/model` or a configured alias."
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cfg-{tag}-{}", crate::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn cfg_with_provider(name: &str) -> Config {
        let mut cfg = Config::default();
        cfg.theme = Some(name.to_string());
        cfg
    }

    /// `gateway.json` is rewritten every few seconds; a kill during that write
    /// used to leave a file of the right length full of NUL bytes. The atomic
    /// writer must leave either the old or the new content, never a gap.
    #[test]
    fn write_atomic_replaces_whole_file_and_keeps_backup() {
        let dir = scratch("atomic");
        let path = dir.join("gateway.json");

        cfg_with_provider("first").save(&path).unwrap();
        let first = std::fs::read_to_string(&path).unwrap();
        assert!(serde_json::from_str::<Config>(&first).is_ok());
        // No temp file may survive a completed save.
        assert!(!sibling(&path, ".tmp").exists());

        cfg_with_provider("second").save(&path).unwrap();
        let second = std::fs::read_to_string(&path).unwrap();
        assert!(second.contains("second"));
        // The previous generation is preserved for recovery.
        let bak = std::fs::read_to_string(sibling(&path, ".bak")).unwrap();
        assert!(bak.contains("first"), "backup should hold the earlier config");
        assert_eq!(first, bak);

        std::fs::remove_dir_all(&dir).ok();
    }

    /// A zero-filled config (hard kill / interrupted copy) must be recovered from
    /// the backup rather than costing the user every provider and key.
    #[test]
    fn zero_filled_config_is_recovered_from_backup() {
        let dir = scratch("recover");
        let path = dir.join("gateway.json");
        // A real file also carries the `stats` block; recovery must not drop it.
        let themed = |tag: &str| {
            let body = serde_json::to_string_pretty(&cfg_with_provider(tag)).unwrap();
            let mut val: serde_json::Value = serde_json::from_str(&body).unwrap();
            val["stats"] = serde_json::json!({"total": {"tokens": 4242}});
            serde_json::to_string_pretty(&val).unwrap()
        };
        std::fs::write(&path, themed("good")).unwrap();
        std::fs::write(sibling(&path, ".bak"), themed("good")).unwrap();
        cfg_with_provider("newer").save(&path).unwrap(); // current > backup

        let size = std::fs::metadata(&path).unwrap().len() as usize;
        std::fs::write(&path, vec![0u8; size]).unwrap();
        assert!(Config::load_strict(&path).is_err());

        let cfg = Config::load(&path).expect("backup should be used");
        assert_eq!(cfg.theme.as_deref(), Some("good"));
        // The damaged file is healed in place, counters included.
        let healed = std::fs::read_to_string(&path).unwrap();
        assert!(serde_json::from_str::<Config>(&healed).is_ok());
        assert!(healed.contains("good"));
        assert!(healed.contains("4242"), "stats must survive recovery: {healed}");

        std::fs::remove_dir_all(&dir).ok();
    }

    /// Without a backup the error must name the real problem: a dead config is
    /// not a permission problem, and the old message sent readers after ACLs.
    #[test]
    fn zero_filled_config_without_backup_explains_itself() {
        let dir = scratch("nobak");
        let path = dir.join("gateway.json");
        std::fs::write(&path, vec![0u8; 4096]).unwrap();
        let err = Config::load(&path).unwrap_err().to_string();
        assert!(err.contains("NUL"), "error should mention NUL bytes: {err}");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Notepad saves UTF-8 with a BOM; serde_json rejects the BOM itself.
    #[test]
    fn bom_prefixed_config_still_loads() {
        let dir = scratch("bom");
        let path = dir.join("gateway.json");
        let body = serde_json::to_string_pretty(&Config::default()).unwrap();
        std::fs::write(&path, format!("\u{feff}{body}")).unwrap();
        assert!(Config::load(&path).is_ok());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The routing mode defaults to ttft (hedged racing) for configs written
    /// before the field existed; "classic" parses and round-trips.
    #[test]
    fn strategy_mode_defaults_to_ttft_and_parses_classic() {
        let cfg: Config = serde_json::from_str(r#"{"strategy": {"sort": ["K"]}}"#).unwrap();
        assert_eq!(cfg.strategy.mode, StrategyMode::Ttft);
        let cfg: Config = serde_json::from_str(r#"{"strategy": {"mode": "classic"}}"#).unwrap();
        assert_eq!(cfg.strategy.mode, StrategyMode::Classic);
        let round = serde_json::to_string(&cfg).unwrap();
        assert!(round.contains("\"mode\":\"classic\""), "{round}");
    }

    /// The hedge settings default to cap 10 / deadline 2s for configs written
    /// before the fields existed.
    #[test]
    fn hedge_settings_default_for_legacy_configs() {
        let cfg: Config = serde_json::from_str(r#"{"strategy": {"sort": ["K"]}}"#).unwrap();
        assert_eq!(cfg.hedge_pool_cap, 10);
        assert_eq!(cfg.hedge_header_deadline_secs, 2);
    }

    // --- network proxy (proxy-settings consensus) ---

    #[test]
    fn proxy_url_scheme_whitelist() {
        for ok in [
            "http://127.0.0.1:7890",
            "https://proxy.corp.example:8443",
            "socks5://127.0.0.1:1080",
            "socks5h://proxy.example:1080",
            // embedded credentials: reqwest turns these into Proxy Basic auth
            // (http/https) or SOCKS username/password auth (socks5)
            "http://user:pass@127.0.0.1:7890",
        ] {
            assert!(validate_proxy_url(ok).is_ok(), "{ok} should pass: {:?}", validate_proxy_url(ok));
        }
        for bad in [
            "",                    // nothing at all
            "localhost:7890",      // no scheme
            "ftp://x:1",           // unknown scheme
            "socks5b://x:1",       // near-miss scheme typo
            "http://",             // scheme but no host
        ] {
            assert!(validate_proxy_url(bad).is_err(), "{bad} should fail");
        }
    }

    #[test]
    fn proxy_manual_mode_requires_a_valid_url() {
        assert!(validate_proxy(ProxyMode::Manual, "http://x:1").is_ok());
        assert!(validate_proxy(ProxyMode::Manual, "").is_err());
        assert!(validate_proxy(ProxyMode::Auto, "").is_ok());
        assert!(validate_proxy(ProxyMode::Direct, "").is_ok());
        // A non-empty URL must be valid whatever the mode — a typo should
        // fail at save time, not sit dormant until a mode switch.
        assert!(validate_proxy(ProxyMode::Auto, "notaurl").is_err());
    }

    #[test]
    fn loopback_urls_are_detected_leniently() {
        assert!(is_loopback_url("http://127.0.0.1:9001/v1"));
        assert!(is_loopback_url("http://localhost:9001"));
        assert!(is_loopback_url("http://localhost"));
        assert!(is_loopback_url("https://[::1]:8443/v1"));
        // The suffix trick must not match (bug-ledger 九-3's shape).
        assert!(!is_loopback_url("http://127.0.0.1.evil.com:80"));
        assert!(!is_loopback_url("https://api.openai.com/v1"));
        assert!(!is_loopback_url("")); // no scheme → not a URL we route
    }

    #[test]
    fn effective_proxy_matrix() {
        use ProviderProxyMode as P;
        use ProxyDecision as D;
        use ProxyMode as M;
        let f = |m, u, pm, pu, b| effective_proxy(m, u, pm, pu, b);
        // ① the loopback hard rule beats every mode and override.
        assert_eq!(
            f(M::Manual, "http://p:1", Some(P::Manual), "http://q:1", "http://127.0.0.1:9001/v1"),
            D::Direct
        );
        // ② provider direct overrides a manual global (domestic-direct case).
        assert_eq!(
            f(M::Manual, "http://p:1", Some(P::Direct), "", "https://api.example.com"),
            D::Direct
        );
        // ② provider manual overrides the global.
        assert_eq!(
            f(M::Direct, "", Some(P::Manual), "socks5://q:1", "https://api.example.com"),
            D::Manual("socks5://q:1".into())
        );
        // ③ inherit follows the global all three ways.
        assert_eq!(f(M::Auto, "", Some(P::Inherit), "", "https://api.example.com"), D::Auto);
        assert_eq!(f(M::Direct, "", Some(P::Inherit), "", "https://api.example.com"), D::Direct);
        assert_eq!(
            f(M::Manual, "http://p:1", Some(P::Inherit), "", "https://api.example.com"),
            D::Manual("http://p:1".into())
        );
        // None = a gateway-global call (catalog refresh): global mode only.
        assert_eq!(f(M::Auto, "", None, "", ""), D::Auto);
        assert_eq!(f(M::Manual, "http://p:1", None, "", ""), D::Manual("http://p:1".into()));
        // An invalid manual URL (only reachable via a hand-edited file) degrades
        // to Auto rather than breaking traffic.
        assert_eq!(f(M::Manual, "garbage", Some(P::Inherit), "", "https://api.example.com"), D::Auto);
        assert_eq!(f(M::Auto, "", Some(P::Manual), "garbage", "https://api.example.com"), D::Auto);
    }

    #[test]
    fn proxy_settings_default_for_legacy_configs_and_roundtrip() {
        // Configs written before the fields existed load with auto/inherit.
        let cfg: Config = serde_json::from_str(r#"{"api_port":8000,"ui_port":8001}"#).unwrap();
        assert_eq!(cfg.proxy_mode, ProxyMode::Auto);
        assert_eq!(cfg.proxy_url, "");
        let cfg: Config = serde_json::from_str(
            r#"{"providers":[{"id":"p","name":"P","base_url":"http://p","keys":[],"models":[]}]}"#,
        )
        .unwrap();
        assert_eq!(cfg.providers[0].proxy_mode, ProviderProxyMode::Inherit);
        assert_eq!(cfg.providers[0].proxy_url, "");
        // Values round-trip through a serialize/deserialize cycle.
        let cfg: Config = serde_json::from_str(
            r#"{"proxy_mode":"manual","proxy_url":"socks5://127.0.0.1:1080",
                "providers":[{"id":"p","name":"P","base_url":"http://p",
                              "proxy_mode":"direct","keys":[],"models":[]}]}"#,
        )
        .unwrap();
        assert_eq!(cfg.proxy_mode, ProxyMode::Manual);
        assert_eq!(cfg.providers[0].proxy_mode, ProviderProxyMode::Direct);
        let s = serde_json::to_string(&cfg).unwrap();
        assert!(s.contains("\"proxy_mode\":\"manual\""), "{s}");
        assert!(s.contains("\"proxy_mode\":\"direct\""), "{s}");
        // An inherit provider serializes without the field (old-style files stay clean).
        let cfg2: Config = serde_json::from_str(
            r#"{"providers":[{"id":"q","name":"Q","base_url":"http://q","keys":[],"models":[]}]}"#,
        )
        .unwrap();
        let s2 = serde_json::to_string_pretty(&cfg2).unwrap();
        let v2: serde_json::Value = serde_json::from_str(&s2).unwrap();
        assert!(
            v2["providers"][0].get("proxy_mode").is_none(),
            "inherit providers omit the field: {s2}"
        );
    }

    #[test]
    fn parse_str_rejects_bad_proxy_on_import() {
        // manual without a url
        assert!(Config::parse_str(r#"{"proxy_mode":"manual"}"#).is_err());
        // invalid url, whatever the mode
        assert!(Config::parse_str(r#"{"proxy_mode":"auto","proxy_url":"ftp://x"}"#).is_err());
        // provider manual without a url
        assert!(Config::parse_str(
            r#"{"providers":[{"id":"p","name":"P","base_url":"http://p","proxy_mode":"manual","keys":[],"models":[]}]}"#
        )
        .is_err());
        // provider with an invalid url
        assert!(Config::parse_str(
            r#"{"providers":[{"id":"p","name":"P","base_url":"http://p","proxy_url":"garbage","keys":[],"models":[]}]}"#
        )
        .is_err());
    }

    #[test]
    fn legacy_config_migrates_to_default_pool_and_roundtrips() {
        let mut cfg: Config = serde_json::from_str(
            r#"{"api_port":8123,"strategy":{"mode":"classic"},"auth":{"enabled":true,"keys":["legacy"]},"providers":[{"id":"p","name":"P","base_url":"http://p","keys":[{"id":"k","key":"secret"}]}]}"#,
        ).unwrap();
        cfg.normalize_pools();
        assert_eq!(cfg.pools.len(), 1);
        assert_eq!(cfg.pools[0].id, "default");
        assert_eq!(cfg.pools[0].api_port, 8123);
        assert_eq!(cfg.pools[0].mode, StrategyMode::Classic);
        assert_eq!(cfg.providers[0].keys[0].pool_id, "default");
        cfg.validate_pools().unwrap();
        let json = serde_json::to_string(&cfg).unwrap();
        assert!(!json.contains("\"auth\""), "legacy auth must be discarded: {json}");
        let roundtrip: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip.pools[0].id, "default");
        assert_eq!(roundtrip.providers[0].keys[0].pool_id, "default");
    }

    #[test]
    fn pool_validation_rejects_duplicate_ids_names_ports_unknown_pool_and_cross_pool_secret() {
        let base = r#"{"pools":[{"id":"a","name":"A","api_port":8000},{"id":"b","name":"B","api_port":8002}],"providers":[{"id":"p","name":"P","base_url":"http://p","keys":[{"id":"ka","key":"secret","pool_id":"a"},{"id":"kb","key":"secret","pool_id":"b"}]}]}"#;
        let cfg: Config = serde_json::from_str(base).unwrap();
        assert!(cfg.validate_pools().unwrap_err().contains("multiple pools"));

        let duplicate_port: Config = serde_json::from_str(
            r#"{"pools":[{"id":"a","name":"A","api_port":8000},{"id":"b","name":"B","api_port":8000}]}"#,
        ).unwrap();
        assert!(duplicate_port.validate_pools().unwrap_err().contains("duplicated API port"));

        let duplicate_id: Config = serde_json::from_str(
            r#"{"pools":[{"id":"a","name":"A","api_port":8000},{"id":"a","name":"B","api_port":8001}]}"#,
        ).unwrap();
        assert!(duplicate_id.validate_pools().unwrap_err().contains("duplicated"));

        let duplicate_name: Config = serde_json::from_str(
            r#"{"pools":[{"id":"a","name":"Same","api_port":8000},{"id":"b","name":" same ","api_port":8001}]}"#,
        ).unwrap();
        assert!(duplicate_name.validate_pools().unwrap_err().contains("name"));

        let unknown: Config = serde_json::from_str(
            r#"{"pools":[{"id":"a","name":"A","api_port":8000}],"providers":[{"id":"p","name":"P","base_url":"http://p","keys":[{"id":"k","key":"secret","pool_id":"missing"}]}]}"#,
        ).unwrap();
        assert!(unknown.validate_pools().unwrap_err().contains("unknown pool"));

        let duplicate_provider: Config = serde_json::from_str(
            r#"{"pools":[{"id":"a","name":"A","api_port":8000}],"providers":[{"id":"p","name":"P1","base_url":"http://p1"},{"id":"p","name":"P2","base_url":"http://p2"}]}"#,
        ).unwrap();
        assert!(duplicate_provider.validate_pools().unwrap_err().contains("provider id"));

        let duplicate_key_id: Config = serde_json::from_str(
            r#"{"pools":[{"id":"a","name":"A","api_port":8000},{"id":"b","name":"B","api_port":8002}],"providers":[{"id":"p","name":"P","base_url":"http://p","keys":[{"id":"same","key":"one","pool_id":"a"},{"id":"same","key":"two","pool_id":"b"}]}]}"#,
        ).unwrap();
        assert!(duplicate_key_id.validate_pools().unwrap_err().contains("key id"));
    }

    #[test]
    fn for_pool_filters_keys_but_retains_global_provider_counts() {
        let mut cfg: Config = serde_json::from_str(
            r#"{"pools":[{"id":"a","name":"A","api_port":8000,"mode":"classic"},{"id":"b","name":"B","api_port":8002,"mode":"ttft"}],"providers":[{"id":"p","name":"P","base_url":"http://p","keys":[{"id":"ka","key":"one","pool_id":"a"},{"id":"kb","key":"two","pool_id":"b"}]}]}"#,
        ).unwrap();
        cfg.normalize_pools();
        cfg.validate_pools().unwrap();
        let a = cfg.for_pool("a").unwrap();
        assert_eq!(a.api_port, 8000);
        assert_eq!(a.strategy.mode, StrategyMode::Classic);
        assert_eq!(a.providers[0].keys.len(), 1);
        assert_eq!(a.providers[0].keys[0].id, "ka");
        assert_eq!(a.provider_key_counts.get("p"), Some(&2));
        assert!(cfg.for_pool("missing").is_none());
    }

    #[test]
    fn parse_str_normalizes_and_validates_pools() {
        let cfg = Config::parse_str(r#"{"api_port":8123}"#).unwrap();
        assert_eq!(cfg.pools[0].api_port, 8123);
        assert!(Config::parse_str(
            r#"{"pools":[{"id":"a","name":"A","api_port":8000},{"id":"b","name":"B","api_port":8000}]}"#
        ).is_err());
    }

    #[test]
    fn startup_load_degrades_bad_proxy_leniently() {
        let dir = scratch("badproxy");
        let path = dir.join("gateway.json");
        std::fs::write(&path, r#"{"proxy_mode":"manual","proxy_url":"garbage"}"#).unwrap();
        let cfg = Config::load(&path).expect("startup load must never refuse to start");
        assert_eq!(cfg.proxy_mode, ProxyMode::Auto, "bad manual degrades to auto");
        assert_eq!(cfg.proxy_url, "", "bad url cleared so a later switch can't bite");
        std::fs::remove_dir_all(&dir).ok();
    }
}
