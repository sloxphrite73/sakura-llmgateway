use crate::config::{ApiKey, AuthSettings, ManagedModel, Provider};
use crate::state::{now_ms, App};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;

pub(crate) fn ok<T: serde::Serialize>(v: T) -> Response {
    (StatusCode::OK, Json(v)).into_response()
}

pub(crate) fn err(status: StatusCode, msg: &str) -> Response {
    (status, Json(serde_json::json!({ "error": msg }))).into_response()
}

// ---------- CSRF guard (bug-ledger 九-3) ----------

/// True when an `Origin` header value names a loopback host (127.0.0.1, ::1,
/// localhost — any port). The browser sets `Origin` itself and will not let a
/// page forge a loopback one, so a loopback origin is the console (same
/// origin), the vite dev proxy, or an Android WebView — all inside the
/// documented local-only trust model (the gateway only ever binds 127.0.0.1).
/// Anything else is a cross-site page trying to drive the local console:
/// reading keys via /api/config/export, rewriting config, deleting keys.
fn origin_is_loopback(origin: &str) -> bool {
    let Some(rest) = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
    else {
        return false; // "null" (sandboxed iframe) or malformed — reject
    };
    let host_port = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = if let Some(v6) = host_port.strip_prefix('[') {
        v6.split(']').next().unwrap_or("") // "[::1]:5173" → "::1"
    } else {
        // "127.0.0.1:8001" / "localhost" — split off the port. An unbracketed
        // origin host is never raw IPv6, so the last ':' is the port.
        host_port.rsplit_once(':').map(|(h, _)| h).unwrap_or(host_port)
    };
    matches!(host, "127.0.0.1" | "::1" | "localhost")
}

/// Admin-surface middleware: a present `Origin` must be loopback. Absent
/// `Origin` (curl, the gateway's own scripts, server-side proxies) keeps
/// working — the trust model stays "local only"; this only closes the
/// browser cross-site vector (bug-ledger 九-3), the key-auth half of that
/// item stays a deliberate product decision.
pub async fn origin_guard(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    if let Some(origin) = req
        .headers()
        .get(axum::http::header::ORIGIN)
        .and_then(|v| v.to_str().ok())
    {
        if !origin_is_loopback(origin) {
            return err(
                StatusCode::FORBIDDEN,
                "cross-origin requests are not allowed on the admin surface",
            );
        }
    }
    next.run(req).await
}

// ---------- providers ----------

pub async fn list_providers(State(app): State<std::sync::Arc<App>>) -> Response {
    ok(app.read_config())
}

#[derive(serde::Deserialize)]
pub struct ProviderInput {
    pub name: String,
    pub base_url: String,
    pub model_allowlist_only: Option<bool>,
    /// `"openai"` (default) or `"anthropic"` — the wire protocol this upstream speaks.
    pub protocol: Option<String>,
    /// Whether this upstream exposes a pollable bill/credit-balance API (spec §2.2).
    pub has_bill_balance_api: Option<bool>,
    /// Per-provider proxy override: `"inherit"` | `"direct"` | `"manual"`.
    /// `None` (field omitted) = keep the current value (BUG-37: an older
    /// console PUT must not silently reset it). Create ignores this field —
    /// new providers inherit the global setting.
    #[serde(default)]
    pub proxy_mode: Option<String>,
    /// Per-provider proxy URL. `None` = keep; `Some("")` = clear.
    #[serde(default)]
    pub proxy_url: Option<String>,
}

/// Parse a provider proxy mode wire value (`"inherit"` | `"direct"` |
/// `"manual"`); anything else is a 400.
fn parse_provider_proxy_mode(s: &str) -> Result<crate::config::ProviderProxyMode, String> {
    match s {
        "inherit" => Ok(crate::config::ProviderProxyMode::Inherit),
        "direct" => Ok(crate::config::ProviderProxyMode::Direct),
        "manual" => Ok(crate::config::ProviderProxyMode::Manual),
        other => Err(format!("unknown proxy mode `{other}` (use inherit/direct/manual)")),
    }
}

/// Validate a provider-level (mode, url) final state: `manual` requires a
/// valid URL; a non-empty URL must be valid whatever the mode.
fn validate_provider_proxy(
    mode: crate::config::ProviderProxyMode,
    url: &str,
) -> Result<(), String> {
    let url = url.trim();
    if !url.is_empty() {
        crate::config::validate_proxy_url(url)?;
    }
    if mode == crate::config::ProviderProxyMode::Manual && url.is_empty() {
        return Err("manual proxy mode requires a proxy url".into());
    }
    Ok(())
}

pub async fn create_provider(
    State(app): State<std::sync::Arc<App>>,
    Json(input): Json<ProviderInput>,
) -> Response {
    if input.name.trim().is_empty() || input.base_url.trim().is_empty() {
        return err(StatusCode::BAD_REQUEST, "name and base_url are required");
    }
    let cfg = app.write_config(|c| {
        c.providers.push(Provider {
            id: crate::new_id(),
            name: input.name.trim().to_string(),
            base_url: input.base_url.trim().trim_end_matches('/').to_string(),
            keys: Vec::new(),
            models: Vec::new(),
            model_allowlist_only: input.model_allowlist_only.unwrap_or(false),
            aliases: Default::default(),
            protocol: input.protocol.unwrap_or_default(),
            has_bill_balance_api: input.has_bill_balance_api.unwrap_or(false),
            price_table: Default::default(),
            output_price_table: Default::default(),
            rpm_limit: None,
            tpm_limit: None,
            // New providers inherit the global proxy setting (proxy fields are
            // edit-time only; the add flow never sets them).
            proxy_mode: Default::default(),
            proxy_url: String::new(),
        });
    });
    ok(cfg)
}

pub async fn update_provider(
    State(app): State<std::sync::Arc<App>>,
    Path(id): Path<String>,
    Json(input): Json<ProviderInput>,
) -> Response {
    // Proxy fields resolve to a final state BEFORE the write so a bad value
    // rejects the whole PUT with a 400 (no partial write).
    let cur = app.read_config();
    let Some(cur_p) = cur.providers.iter().find(|p| p.id == id).cloned() else {
        return err(StatusCode::NOT_FOUND, "provider not found");
    };
    let new_mode = match input.proxy_mode.as_deref() {
        None => cur_p.proxy_mode,
        Some(s) => match parse_provider_proxy_mode(s) {
            Ok(m) => m,
            Err(e) => return err(StatusCode::BAD_REQUEST, &e),
        },
    };
    let new_url = match &input.proxy_url {
        Some(u) => u.trim().to_string(),
        None => cur_p.proxy_url.clone(),
    };
    if let Err(e) = validate_provider_proxy(new_mode, &new_url) {
        return err(StatusCode::BAD_REQUEST, &e);
    }
    drop(cur);
    let mut found = false;
    let cfg = app.write_config(|c| {
        if let Some(p) = c.providers.iter_mut().find(|p| p.id == id) {
            p.name = input.name.trim().to_string();
            p.base_url = input.base_url.trim().trim_end_matches('/').to_string();
            if let Some(allowlist) = input.model_allowlist_only {
                p.model_allowlist_only = allowlist;
            }
            if let Some(protocol) = &input.protocol {
                p.protocol = protocol.clone();
            }
            if let Some(v) = input.has_bill_balance_api {
                p.has_bill_balance_api = v;
            }
            p.proxy_mode = new_mode;
            p.proxy_url = new_url;
            found = true;
        }
    });
    if found {
        ok(cfg)
    } else {
        err(StatusCode::NOT_FOUND, "provider not found")
    }
}

#[derive(serde::Deserialize)]
pub struct RateLimitInput {
    /// Manual per-provider RPM cap (provider detail "配额与速率" panel).
    /// `None` = clear to auto; `Some(n)` = set the cap.
    pub rpm_limit: Option<u32>,
    pub tpm_limit: Option<u32>,
}

/// PUT /api/providers/{id}/rate-limits — set a provider's manual RPM/TPM caps
/// (informational; not enforced as throttling — the strategy layer's `rpm`/`tpm`
/// sort attributes use per-key live metrics, spec §2.2). `null` clears to auto.
/// A dedicated endpoint (rather than folding into `update_provider`) so `null`
/// is distinguishable from "field omitted" (serde collapses `null` → outer
/// `None` on `Option<Option<_>>`, so a nullable-in-PUT needs its own route).
pub async fn set_rate_limits(
    State(app): State<std::sync::Arc<App>>,
    Path(id): Path<String>,
    Json(input): Json<RateLimitInput>,
) -> Response {
    let cfg = app.write_config(|c| {
        if let Some(p) = c.providers.iter_mut().find(|p| p.id == id) {
            p.rpm_limit = input.rpm_limit;
            p.tpm_limit = input.tpm_limit;
        }
    });
    ok(cfg)
}

/// PUT /api/providers/{id}/price-table — replace a provider's per-model price
/// table (spec §2.2 `price`, sort I). Body `{table: {model: ¥/1M tok}}`;
/// missing models = 0 (free). Lets the UI edit model prices (the prototype's
/// model-edit price field) without a full config import.
pub async fn update_price_table(
    State(app): State<std::sync::Arc<App>>,
    Path(id): Path<String>,
    Json(input): Json<PriceTableInput>,
) -> Response {
    let mut found = false;
    let cfg = app.write_config(|c| {
        if let Some(p) = c.providers.iter_mut().find(|p| p.id == id) {
            p.price_table = input.table;
            if let Some(ot) = input.output_table {
                p.output_price_table = ot;
            }
            found = true;
        }
    });
    if found {
        ok(cfg)
    } else {
        err(StatusCode::NOT_FOUND, "provider not found")
    }
}

#[derive(serde::Deserialize)]
pub struct PriceTableInput {
    /// logical model id -> CNY per 1M tokens. Missing entry = 0 (free).
    pub table: std::collections::BTreeMap<String, f64>,
    /// logical model id -> output CNY per 1M tokens. Optional: when absent the
    /// output price table is left untouched (so a price-only edit doesn't wipe it).
    #[serde(default)]
    pub output_table: Option<std::collections::BTreeMap<String, f64>>,
}

pub async fn delete_provider(
    State(app): State<std::sync::Arc<App>>,
    Path(id): Path<String>,
) -> Response {
    let mut found = false;
    let cfg = app.write_config(|c| {
        let before = c.providers.len();
        c.providers.retain(|p| p.id != id);
        found = c.providers.len() < before;
    });
    if found {
        ok(cfg)
    } else {
        err(StatusCode::NOT_FOUND, "provider not found")
    }
}

// ---------- keys ----------

#[derive(serde::Deserialize)]
pub struct KeyInput {
    pub key: String,
    #[serde(default, alias = "label")]
    pub display_name: String,
    pub cooldown_secs: Option<u64>,
    // Spec §2.2 "手动 seed": optional initial values for a brand-new key with no
    // live history. All optional; omitted = use built-in defaults.
    #[serde(default)]
    pub seed_rpm: Option<u32>,
    #[serde(default)]
    pub seed_tpm: Option<u32>,
    #[serde(default)]
    pub seed_success_rate: Option<f64>,
    #[serde(default)]
    pub seed_avg_tftt_ms: Option<u32>,
    #[serde(default)]
    pub seed_tps: Option<f32>,
}

pub async fn add_key(
    State(app): State<std::sync::Arc<App>>,
    Path(id): Path<String>,
    Json(input): Json<KeyInput>,
) -> Response {
    if input.key.trim().is_empty() {
        return err(StatusCode::BAD_REQUEST, "key is required");
    }
    let mut found = false;
    let cfg = app.write_config(|c| {
        if let Some(p) = c.providers.iter_mut().find(|p| p.id == id) {
            p.keys.push(ApiKey {
                id: crate::new_id(),
                key: input.key.trim().to_string(),
                display_name: input.display_name.trim().to_string(),
                cooldown_secs: input.cooldown_secs,
                seed_rpm: input.seed_rpm,
                seed_tpm: input.seed_tpm,
                seed_success_rate: input.seed_success_rate,
                seed_avg_tftt_ms: input.seed_avg_tftt_ms,
                seed_tps: input.seed_tps,
            });
            found = true;
        }
    });
    if found {
        ok(cfg)
    } else {
        err(StatusCode::NOT_FOUND, "provider not found")
    }
}

pub async fn delete_key(
    State(app): State<std::sync::Arc<App>>,
    Path((id, key_id)): Path<(String, String)>,
) -> Response {
    let mut found = false;
    let cfg = app.write_config(|c| {
        if let Some(p) = c.providers.iter_mut().find(|p| p.id == id) {
            let before = p.keys.len();
            p.keys.retain(|k| k.id != key_id);
            found = p.keys.len() < before;
        }
    });
    if found {
        ok(cfg)
    } else {
        err(StatusCode::NOT_FOUND, "key not found")
    }
}

/// Update a key's metric seeds (spec §2.2 "手动 seed"). Dedicated endpoint for
/// nullable fields: a plain `Option<T>` where JSON `null`/omitted → `None` (clear
/// the seed) and a number → `Some` (set it). The UI sends all five fields each
/// save (empty input → null → clear). `cooldown_secs` is create-time only and
/// not touched here.
#[derive(serde::Deserialize)]
pub struct KeySeedInput {
    /// Display name. `None` (field omitted) = keep unchanged; `Some("")` = clear
    /// (falls back to the masked-key display). Distinct from the seed fields'
    /// null-means-clear semantics because names need a keep-vs-set distinction.
    #[serde(default)]
    pub display_name: Option<String>,
    /// New key secret. `None`/empty = keep unchanged. The key `id` is the
    /// identity (stats/pool reference it); the secret is mutable.
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub seed_rpm: Option<u32>,
    #[serde(default)]
    pub seed_tpm: Option<u32>,
    #[serde(default)]
    pub seed_success_rate: Option<f64>,
    #[serde(default)]
    pub seed_avg_tftt_ms: Option<u32>,
    #[serde(default)]
    pub seed_tps: Option<f32>,
}

pub async fn update_key_seed(
    State(app): State<std::sync::Arc<App>>,
    Path((id, key_id)): Path<(String, String)>,
    Json(input): Json<KeySeedInput>,
) -> Response {
    let mut found = false;
    let cfg = app.write_config(|c| {
        if let Some(p) = c.providers.iter_mut().find(|p| p.id == id) {
            if let Some(k) = p.keys.iter_mut().find(|k| k.id == key_id) {
                if let Some(name) = &input.display_name {
                    k.display_name = name.trim().to_string();
                }
                if let Some(key) = &input.key {
                    let key = key.trim();
                    if !key.is_empty() {
                        k.key = key.to_string();
                    }
                }
                // Seeds are only touched when the caller actually sends them —
                // the edit-key modal sends name+key only, and must not wipe
                // existing seeds by omitting these fields.
                let any_seed = input.seed_rpm.is_some() || input.seed_tpm.is_some()
                    || input.seed_success_rate.is_some() || input.seed_avg_tftt_ms.is_some()
                    || input.seed_tps.is_some();
                if any_seed {
                    k.seed_rpm = input.seed_rpm;
                    k.seed_tpm = input.seed_tpm;
                    k.seed_success_rate = input.seed_success_rate;
                    k.seed_avg_tftt_ms = input.seed_avg_tftt_ms;
                    k.seed_tps = input.seed_tps;
                }
                found = true;
            }
        }
    });
    if found {
        ok(cfg)
    } else {
        err(StatusCode::NOT_FOUND, "key not found")
    }
}

pub async fn clear_key_cooldown(
    State(app): State<std::sync::Arc<App>>,
    Path(key_id): Path<String>,
) -> Response {
    app.clear_cooldown(&key_id);
    ok(serde_json::json!({ "ok": true }))
}

// ---------- aliases ----------

#[derive(serde::Deserialize)]
pub struct AliasInput {
    pub alias: String,
    pub model: String,
}

pub async fn set_alias(
    State(app): State<std::sync::Arc<App>>,
    Path(id): Path<String>,
    Json(input): Json<AliasInput>,
) -> Response {
    let mut found = false;
    let cfg = app.write_config(|c| {
        if let Some(p) = c.providers.iter_mut().find(|p| p.id == id) {
            p.aliases.insert(input.alias.trim().to_string(), input.model.trim().to_string());
            found = true;
        }
    });
    if found {
        ok(cfg)
    } else {
        err(StatusCode::NOT_FOUND, "provider not found")
    }
}

pub async fn delete_alias(
    State(app): State<std::sync::Arc<App>>,
    Path((id, alias)): Path<(String, String)>,
) -> Response {
    let mut found = false;
    let cfg = app.write_config(|c| {
        if let Some(p) = c.providers.iter_mut().find(|p| p.id == id) {
            found = p.aliases.remove(&alias).is_some();
        }
    });
    if found {
        ok(cfg)
    } else {
        err(StatusCode::NOT_FOUND, "alias not found")
    }
}

// ---------- managed models ----------

#[derive(serde::Deserialize)]
pub struct ModelInput {
    pub id: String,
}

pub async fn add_model(
    State(app): State<std::sync::Arc<App>>,
    Path(id): Path<String>,
    Json(input): Json<ModelInput>,
) -> Response {
    let mid = input.id.trim().to_string();
    if mid.is_empty() {
        return err(StatusCode::BAD_REQUEST, "model id is required");
    }
    let mut result: Result<(), String> = Ok(());
    let cfg = app.write_config(|c| {
        if let Some(p) = c.providers.iter_mut().find(|p| p.id == id) {
            if p.models.iter().any(|m| m.id == mid) {
                result = Err(format!("model `{mid}` already exists on provider `{}`", p.name));
                return;
            }
            p.models.push(ManagedModel { id: mid, enabled: true, context_length: None, supports_images: false });
        }
    });
    match result {
        Err(msg) => err(StatusCode::CONFLICT, &msg),
        Ok(()) => ok(cfg),
    }
}

pub async fn delete_model(
    State(app): State<std::sync::Arc<App>>,
    Path((id, model_id)): Path<(String, String)>,
) -> Response {
    let mut found = false;
    let cfg = app.write_config(|c| {
        if let Some(p) = c.providers.iter_mut().find(|p| p.id == id) {
            let before = p.models.len();
            p.models.retain(|m| m.id != model_id);
            found = p.models.len() < before;
        }
    });
    if found {
        ok(cfg)
    } else {
        err(StatusCode::NOT_FOUND, "model not found")
    }
}

pub async fn toggle_model(
    State(app): State<std::sync::Arc<App>>,
    Path((id, model_id)): Path<(String, String)>,
) -> Response {
    let mut found = false;
    let cfg = app.write_config(|c| {
        if let Some(p) = c.providers.iter_mut().find(|p| p.id == id) {
            if let Some(m) = p.models.iter_mut().find(|m| m.id == model_id) {
                m.enabled = !m.enabled;
                found = true;
            }
        }
    });
    if found {
        ok(cfg)
    } else {
        err(StatusCode::NOT_FOUND, "model not found")
    }
}

/// GET /api/providers/{id}/upstream-models — fetch the provider's live model list.
/// Protocol-aware (F2): OpenAI upstreams take `GET {base}/models` + Bearer;
/// Anthropic upstreams take `GET {base}/v1/models` (base with a `/v1` suffix is
/// trimmed first) + x-api-key.
pub async fn upstream_models(
    State(app): State<std::sync::Arc<App>>,
    Path(id): Path<String>,
) -> Response {
    let cfg = app.read_config();
    let provider = match cfg.provider_by_id(&id) {
        Some(p) => p.clone(),
        None => return err(StatusCode::NOT_FOUND, "provider not found"),
    };
    if provider.keys.is_empty() {
        return err(StatusCode::BAD_REQUEST, "provider has no API keys configured");
    }
    let proto = provider.protocol();
    let base = provider.base_url.trim_end_matches('/');
    let url = match proto {
        crate::protocol::Protocol::OpenAi => format!("{base}/models"),
        crate::protocol::Protocol::Anthropic => {
            let b = base.strip_suffix("/v1").unwrap_or(base);
            format!("{b}/v1/models")
        }
    };
    // F3: first non-cooling, non-invalid key — not blindly keys[0].
    let key = app.first_usable_key(&provider).unwrap_or_default();
    // Proxy-aware: the upstream model fetch rides this provider's effective proxy.
    let req = crate::proxy::apply_upstream_auth(app.client_for_provider(&provider).get(&url), &key, proto);
    match req
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            let mut models: Vec<String> = Vec::new();
            if let Ok(body) = resp.json::<serde_json::Value>().await {
                if let Some(list) = body.get("data").and_then(|d| d.as_array()) {
                    for m in list {
                        if let Some(mid) = m.get("id").and_then(|i| i.as_str()) {
                            models.push(mid.to_string());
                        }
                    }
                }
            }
            models.sort();
            ok(serde_json::json!({ "models": models }))
        }
        Ok(resp) => err(
            StatusCode::BAD_GATEWAY,
            &format!("upstream returned HTTP {}", resp.status()),
        ),
        Err(e) => err(StatusCode::BAD_GATEWAY, &format!("upstream unreachable: {e}")),
    }
}

#[derive(serde::Deserialize)]
pub struct ImportModelsInput {
    pub models: Vec<String>,
}

/// POST /api/providers/{id}/models/import — bulk import (idempotent: existing kept).
pub async fn import_models(
    State(app): State<std::sync::Arc<App>>,
    Path(id): Path<String>,
    Json(input): Json<ImportModelsInput>,
) -> Response {
    let incoming: Vec<String> = input
        .models
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if incoming.is_empty() {
        return err(StatusCode::BAD_REQUEST, "models list is empty");
    }
    let mut imported = 0usize;
    let cfg = app.write_config(|c| {
        if let Some(p) = c.providers.iter_mut().find(|p| p.id == id) {
            for mid in incoming {
                if !p.models.iter().any(|m| m.id == mid) {
                    p.models.push(ManagedModel { id: mid, enabled: true, context_length: None, supports_images: false });
                    imported += 1;
                }
            }
        }
    });
    ok(serde_json::json!({ "imported": imported, "config": cfg }))
}

#[derive(serde::Deserialize)]
pub struct ContextInput {
    /// New context window in tokens. `None` = clear (unknown).
    pub context_length: Option<u32>,
}

/// PUT /api/providers/{id}/models/{model_id}/context-length — set a managed
/// model's `context_length` (informational; shown on the card as "Nk").
pub async fn set_model_context(
    State(app): State<std::sync::Arc<App>>,
    Path((id, model_id)): Path<(String, String)>,
    Json(input): Json<ContextInput>,
) -> Response {
    let cfg = app.write_config(|c| {
        if let Some(p) = c.providers.iter_mut().find(|p| p.id == id) {
            if let Some(m) = p.models.iter_mut().find(|m| m.id == model_id) {
                m.context_length = input.context_length;
            }
        }
    });
    ok(cfg)
}

#[derive(serde::Deserialize)]
pub struct ImagesInput {
    pub supports_images: bool,
}

/// PUT /api/providers/{id}/models/{model_id}/supports-images — toggle whether
/// a managed model accepts image input. Declared in /v1/models so clients can
/// discover vision-capable models.
pub async fn set_model_images(
    State(app): State<std::sync::Arc<App>>,
    Path((id, model_id)): Path<(String, String)>,
    Json(input): Json<ImagesInput>,
) -> Response {
    let cfg = app.write_config(|c| {
        if let Some(p) = c.providers.iter_mut().find(|p| p.id == id) {
            if let Some(m) = p.models.iter_mut().find(|m| m.id == model_id) {
                m.supports_images = input.supports_images;
            }
        }
    });
    ok(cfg)
}

// ---------- settings ----------

#[derive(serde::Deserialize)]
pub struct SettingsInput {
    pub default_cooldown_secs: u64,
    #[serde(default)]
    pub max_hold_secs: Option<u64>,
    pub auth: AuthSettings,
    pub api_port: u16,
    pub ui_port: u16,
    /// Console theme id. None = keep current (lets old clients PUT without it).
    #[serde(default)]
    pub theme: Option<String>,
    /// Bench duration for 401/403-rejected keys. None = keep current.
    #[serde(default)]
    pub auth_invalid_secs: Option<u64>,
    /// Bench duration for quota-exhausted keys. None = keep current.
    #[serde(default)]
    pub quota_cooldown_secs: Option<u64>,
    /// Cap on the window-drain estimate for an ordinary rate-limit 429.
    /// None = keep current (so an older console can't silently reset it).
    /// `Some(0)` = no cap (the historical behaviour).
    #[serde(default)]
    pub rate_limit_cooldown_secs: Option<u64>,
    /// Assume a 429'd attempt spent no TPM. None = keep current.
    #[serde(default)]
    pub rate_limit_assume_free: Option<bool>,
    /// Bench duration for transport failures (no upstream quota spent).
    #[serde(default)]
    pub transport_error_cooldown_secs: Option<u64>,
    /// Per-request budget for transport failures.
    #[serde(default)]
    pub max_transport_retries: Option<u32>,
    /// Hedge racing-pool cap (strategy.mode = "ttft"). None = keep current.
    #[serde(default)]
    pub hedge_pool_cap: Option<u32>,
    /// Hedge pointer header deadline (seconds). None = keep current.
    #[serde(default)]
    pub hedge_header_deadline_secs: Option<u64>,
    /// Upstream inactivity timeout — must cover a long-context prefill.
    #[serde(default)]
    pub upstream_read_timeout_secs: Option<u64>,
    /// Total upstream timeout.
    #[serde(default)]
    pub upstream_total_timeout_secs: Option<u64>,
    /// Outbound proxy mode: `"auto"` | `"direct"` | `"manual"`. `None` =
    /// keep the current value (BUG-37: an older console PUT must not reset it).
    #[serde(default)]
    pub proxy_mode: Option<String>,
    /// Outbound proxy URL (for mode `manual`). `None` = keep; `Some("")` = clear.
    #[serde(default)]
    pub proxy_url: Option<String>,
}

pub async fn update_settings(
    State(app): State<std::sync::Arc<App>>,
    Json(input): Json<SettingsInput>,
) -> Response {
    // Proxy fields resolve to a final state BEFORE the write so a bad value
    // rejects the whole save with a 400 (no partial write).
    let cur = app.read_config();
    let new_mode = match input.proxy_mode.as_deref() {
        None => cur.proxy_mode,
        Some("auto") => crate::config::ProxyMode::Auto,
        Some("direct") => crate::config::ProxyMode::Direct,
        Some("manual") => crate::config::ProxyMode::Manual,
        Some(other) => {
            return err(
                StatusCode::BAD_REQUEST,
                &format!("unknown proxy mode `{other}` (use auto/direct/manual)"),
            )
        }
    };
    let new_url = match &input.proxy_url {
        Some(u) => u.trim().to_string(),
        None => cur.proxy_url.clone(),
    };
    if let Err(e) = crate::config::validate_proxy(new_mode, &new_url) {
        return err(StatusCode::BAD_REQUEST, &e);
    }
    drop(cur);
    let cfg = app.write_config(|c| {
        c.default_cooldown_secs = input.default_cooldown_secs.max(1);
        if let Some(h) = input.max_hold_secs {
            c.max_hold_secs = h;
        }
        c.auth = input.auth;
        c.api_port = input.api_port;
        c.ui_port = input.ui_port;
        if let Some(t) = input.theme {
            c.theme = if t.trim().is_empty() { None } else { Some(t) };
        }
        if let Some(v) = input.auth_invalid_secs {
            c.auth_invalid_secs = v.max(1);
        }
        if let Some(v) = input.quota_cooldown_secs {
            c.quota_cooldown_secs = v.max(1);
        }
        if let Some(v) = input.rate_limit_cooldown_secs {
            // 0 is the documented "no cap" escape hatch.
            c.rate_limit_cooldown_secs = if v == 0 { None } else { Some(v.max(1)) };
        }
        if let Some(v) = input.rate_limit_assume_free {
            c.rate_limit_assume_free = v;
        }
        if let Some(v) = input.transport_error_cooldown_secs {
            c.transport_error_cooldown_secs = v.max(1);
        }
        if let Some(v) = input.max_transport_retries {
            c.max_transport_retries = v.max(1);
        }
        if let Some(v) = input.hedge_pool_cap {
            c.hedge_pool_cap = v.max(1);
        }
        if let Some(v) = input.hedge_header_deadline_secs {
            c.hedge_header_deadline_secs = v.max(1);
        }
        if let Some(v) = input.upstream_read_timeout_secs {
            c.upstream_read_timeout_secs = v.max(1);
        }
        if let Some(v) = input.upstream_total_timeout_secs {
            c.upstream_total_timeout_secs = v.max(1);
        }
        c.proxy_mode = new_mode;
        c.proxy_url = new_url;
    });
    ok(cfg)
}

// ---------- config import / export ----------

/// GET /api/config/export — returns gateway.json as a download.
pub async fn export_config(State(app): State<std::sync::Arc<App>>) -> Response {
    // Export the merged gateway.json content (config + stats with sampled
    // provider_metrics) so a downloaded backup is a complete portable snapshot.
    let body = app.config_plus_stats_json();
    let filename = app
        .config_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("gateway.json")
        .to_string();
    let mut resp = (StatusCode::OK, body).into_response();
    let headers = resp.headers_mut();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/json; charset=utf-8"),
    );
    // F6: build the disposition header value directly (no Box::leak, no NUL hack).
    if let Ok(v) = axum::http::HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        headers.insert(axum::http::header::CONTENT_DISPOSITION, v);
    }
    resp
}

#[derive(serde::Deserialize)]
pub struct ImportConfigInput {
    /// Raw gateway.json content. Must be a complete, valid config: the whole file is
    /// rejected on any error (validate-then-swap).
    pub content: String,
}

/// POST /api/config/import — validate-then-swap hot reload of gateway.json.
/// In-flight requests finish on the old state (config is behind a RwLock); no restart.
pub async fn import_config(
    State(app): State<std::sync::Arc<App>>,
    Json(input): Json<ImportConfigInput>,
) -> Response {
    // Parse the raw JSON as a Value first so we can extract the `stats` sub-field
    // (Config::parse_str deserializes into Config, which has no `stats` field, so
    // the stats are silently dropped — we catch them here).
    let raw_value: serde_json::Value = match serde_json::from_str(&input.content) {
        Ok(v) => v,
        Err(e) => return err(StatusCode::BAD_REQUEST, &format!("invalid JSON: {e}")),
    };
    let cfg = match crate::config::Config::parse_str(&input.content) {
        Ok(c) => c,
        Err(e) => return err(StatusCode::BAD_REQUEST, &e.to_string()),
    };
    // Atomic swap under the write lock, then persist the new file to disk.
    {
        let mut cur = app.config.write().unwrap();
        *cur = cfg.clone();
    }
    // If the imported file has a `stats` field, adopt it (replace current stats).
    // Lenient: if the stats field is absent or malformed, keep current stats.
    if let Some(stats_val) = raw_value.get("stats") {
        if let Ok(imported_stats) = serde_json::from_value::<crate::stats::Stats>(stats_val.clone()) {
            let mut cur = app.stats.lock().unwrap();
            *cur = imported_stats;
        }
    }
    // save_all persists the merged gateway.json (new config + adopted stats).
    if !app.save_all() {
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            &"imported in memory but failed to persist gateway.json",
        );
    }
    // The config was swapped outside write_config, so the proxy client cache
    // must be rebuilt by hand (write_config normally does this on change).
    app.rebuild_clients();
    ok(cfg)
}

/// POST /api/config/import-legacy — selective merge for migrating a pre-UI-refactor
/// gateway config into the current one. Parses the imported config (lenient — serde
/// defaults fill the new fields the old config lacks), then adopts ONLY its
/// `providers` (which carry keys + models). The current global settings
/// (ports/auth/cooldown/strategy/model_groups/currency_rates) are kept
/// untouched — only provider data is replaced.
pub async fn import_legacy_config(
    State(app): State<std::sync::Arc<App>>,
    Json(input): Json<ImportConfigInput>,
) -> Response {
    let parsed = match crate::config::Config::parse_str(&input.content) {
        Ok(c) => c,
        Err(e) => return err(StatusCode::BAD_REQUEST, &e.to_string()),
    };
    let snapshot = app.write_config(|c| {
        c.providers = parsed.providers;
    });
    ok(snapshot)
}

// ---------- strategy ----------

/// GET /api/strategy — the current routing strategy (filter toggles + sort
/// stack). The UI loads it on refresh. (The PUT write side was removed together
/// with the manual strategy editors; change the strategy via gateway.json or a
/// config import.)
pub async fn get_strategy(State(app): State<std::sync::Arc<App>>) -> Response {
    ok(app.read_config().strategy)
}

/// POST /api/strategy/dry-run — simulate the selector for a model without
/// routing or advancing the cursor (impl-spec §8). `{model, provider?, sorts?}`
/// → `{result, retry_after, routed, candidates, cursor}`. `provider` qualifies a
/// bare model as `provider/model` (both-ON preview); `sorts` overrides the
/// configured stack to explore "what if" orderings. Never exposes `key_secret`.
pub async fn strategy_dry_run(
    State(app): State<std::sync::Arc<App>>,
    Json(input): Json<DryRunInput>,
) -> Response {
    let cfg = app.read_config();
    // Compose the model string: a given `provider` + a bare model → "provider/model".
    let model = match (&input.provider, input.model.split_once('/')) {
        (Some(p), None) => format!("{p}/{}", input.model),
        _ => input.model.clone(),
    };
    let set = match crate::strategy::build_candidates(&cfg, &model) {
        Ok(s) => s,
        Err(e) => return err(StatusCode::NOT_FOUND, &e),
    };
    let sorts = input.sorts.unwrap_or_else(|| cfg.strategy.sort.clone());
    if sorts.len() > 3 {
        return err(StatusCode::BAD_REQUEST, "sorts may have at most 3 keys");
    }
    ok(app.strategy_dry_run(&set, &sorts))
}

#[derive(serde::Deserialize)]
pub struct DryRunInput {
    pub model: String,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub sorts: Option<Vec<crate::config::SortKey>>,
}

// ---------- proxy test (provider detail「测试连接」) ----------

#[derive(serde::Deserialize)]
pub struct ProxyTestInput {
    pub provider_id: String,
    /// Provider-level proxy mode DRAFT (`"inherit"` | `"direct"` | `"manual"`)
    /// straight from the form — the test runs against what is on screen, not
    /// what is saved, so a URL can be tried before committing it.
    #[serde(default)]
    pub proxy_mode: Option<String>,
    /// Provider-level proxy URL draft. `None` = use the saved provider URL.
    #[serde(default)]
    pub proxy_url: Option<String>,
}

/// POST /api/proxy/test — connectivity probe for a provider's proxy draft.
/// GETs the provider's own `base_url` through the effective proxy (the draft
/// mode/url over the SAVED global setting; loopback targets always direct),
/// 10s timeout. ANY HTTP status (404/401 included — GETting a bare API root
/// 404s all the time) means the path works; only a transport error or timeout
/// means it doesn't. Builds a throwaway client: the saved config, the client
/// cache and the connection pools are all untouched.
pub async fn proxy_test(
    State(app): State<std::sync::Arc<App>>,
    Json(input): Json<ProxyTestInput>,
) -> Response {
    let cfg = app.read_config();
    let Some(provider) = cfg.provider_by_id(&input.provider_id).cloned() else {
        return err(StatusCode::NOT_FOUND, "provider not found");
    };
    let mode = match input.proxy_mode.as_deref() {
        None => provider.proxy_mode,
        Some(s) => match parse_provider_proxy_mode(s) {
            Ok(m) => m,
            Err(e) => return err(StatusCode::BAD_REQUEST, &e),
        },
    };
    // URL draft: the form's value when sent, else the saved provider URL.
    let url = match &input.proxy_url {
        Some(u) => u.trim().to_string(),
        None => provider.proxy_url.clone(),
    };
    if let Err(e) = validate_provider_proxy(mode, &url) {
        return err(StatusCode::BAD_REQUEST, &e);
    }
    let decision = crate::config::effective_proxy(
        cfg.proxy_mode,
        &cfg.proxy_url,
        Some(mode),
        &url,
        &provider.base_url,
    );
    let client =
        crate::state::build_client(std::time::Duration::from_secs(10), &decision);
    let target = provider.base_url.trim_end_matches('/').to_string();
    let t0 = std::time::Instant::now();
    match client
        .get(&target)
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
    {
        Ok(r) => ok(serde_json::json!({
            "ok": true,
            "status": r.status().as_u16(),
            "elapsed_ms": t0.elapsed().as_millis() as u64,
        })),
        Err(e) => ok(serde_json::json!({
            "ok": false,
            "error": e.to_string(),
            "elapsed_ms": t0.elapsed().as_millis() as u64,
        })),
    }
}

// ---------- model groups ----------

#[derive(serde::Deserialize)]
pub struct ModelGroupsInput {
    pub groups: Vec<crate::config::ModelGroup>,
}

/// GET /api/model-groups — the cross-provider model groups (spec §1, §2.3).
pub async fn list_model_groups(State(app): State<std::sync::Arc<App>>) -> Response {
    ok(app.read_config().model_groups)
}

/// PUT /api/model-groups — replace the whole group list. Each group id must be
/// non-empty and every entry's provider must exist in config (impl-spec §2.3);
/// an unknown provider is rejected with a 400 so the UI gets a clear error.
pub async fn update_model_groups(
    State(app): State<std::sync::Arc<App>>,
    Json(input): Json<ModelGroupsInput>,
) -> Response {
    let cfg = app.read_config();
    for g in &input.groups {
        if g.id.trim().is_empty() {
            return err(StatusCode::BAD_REQUEST, "group id is required");
        }
        for (pid, _um) in &g.entries {
            if cfg.provider_by_id(pid).is_none() {
                return err(
                    StatusCode::BAD_REQUEST,
                    &format!("group `{}` references unknown provider `{pid}`", g.id),
                );
            }
        }
    }
    let cfg = app.write_config(|c| {
        c.model_groups = input.groups;
    });
    ok(cfg)
}

// ---------- stats ----------

/// GET /api/stats — aggregated success/fail stats for the Status page.
pub async fn get_stats(State(app): State<std::sync::Arc<App>>) -> Response {
    let stats = app.stats.lock().unwrap().clone();
    let cfg = app.read_config();
    let now = now_ms();

    // Current hour + previous 23 buckets -> [{hour_ms, success, fail}]
    let cutoff = now / 3_600_000 - 23;
    let histogram: Vec<serde_json::Value> = (cutoff..=now / 3_600_000)
        .map(|h| {
            let b = stats.hourly.get(&h);
            serde_json::json!({
                "hour_ms": h * 3_600_000,
                "success": b.map(|b| b.success).unwrap_or(0),
                "fail": b.map(|b| b.fail).unwrap_or(0),
                "tokens": b.map(|b| b.tokens).unwrap_or(0),
            })
        })
        .collect();

    let key_name = |id: &str| -> String {
        cfg.providers
            .iter()
            .find_map(|p| p.keys.iter().find(|k| k.id == id))
            .map(|k| {
                // Display name resolved live from config (renames apply to
                // historical stats rows too). Empty name → masked key form.
                if k.display_name.is_empty() {
                    mask(&k.key)
                } else {
                    k.display_name.clone()
                }
            })
            .unwrap_or_else(|| id.to_string())
    };
    let provider_name = |id: &str| -> String {
        cfg.provider_by_id(id)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| id.to_string())
    };

    let keys: serde_json::Map<String, serde_json::Value> = stats
        .keys
        .iter()
        .map(|(id, b)| {
            (
                id.clone(),
                serde_json::json!({ "name": key_name(id), "success": b.success, "fail": b.fail, "tokens": b.tokens }),
            )
        })
        .collect();
    let providers: serde_json::Map<String, serde_json::Value> = stats
        .providers
        .iter()
        .map(|(id, b)| {
            (
                id.clone(),
                serde_json::json!({ "name": provider_name(id), "success": b.success, "fail": b.fail, "tokens": b.tokens,
                    "rotations": stats.rotations.get(id).copied().unwrap_or(0) }),
            )
        })
        .collect();
    let models: serde_json::Map<String, serde_json::Value> = stats
        .models
        .iter()
        .map(|(m, b)| {
            let dm = app.detected_model_metrics_for(m);
            (
                m.clone(),
                serde_json::json!({ "success": b.success, "fail": b.fail, "tokens": b.tokens, "avg_tftt_ms": dm.avg_tftt_ms, "avg_tps": dm.avg_tps }),
            )
        })
        .collect();

    ok(serde_json::json!({
        "now_ms": now,
        "total": { "success": stats.total.success, "fail": stats.total.fail, "tokens": stats.total.tokens },
        "rotations_total": stats.rotations.values().sum::<u64>(),
        "histogram": histogram,
        "keys": keys,
        "providers": providers,
        "models": models,
    }))
}

// ---------- status ----------

pub async fn status(State(app): State<std::sync::Arc<App>>) -> Response {
    let cfg = app.read_config();
    // Actual bound ports (may differ from config if the configured port was
    // occupied at startup and the fallback walked to a free one). 0 = not yet
    // bound (e.g. a unit-test App) → fall back to the configured value.
    let bound_api = app.bound_api_port.load(std::sync::atomic::Ordering::Relaxed);
    let bound_ui = app.bound_ui_port.load(std::sync::atomic::Ordering::Relaxed);
    let api_port = if bound_api != 0 { bound_api } else { cfg.api_port };
    let ui_port = if bound_ui != 0 { bound_ui } else { cfg.ui_port };
    let pool = app.status();
    let providers: Vec<serde_json::Value> = cfg
        .providers
        .iter()
        .map(|p| {
            let keys: Vec<serde_json::Value> = p
                .keys
                .iter()
                .map(|k| {
                    let cooling = pool
                        .get("cooling")
                        .and_then(|c| c.get(&k.id))
                        .cloned()
                        .unwrap_or(serde_json::Value::Null);
                    let invalid = pool
                        .get("invalid")
                        .and_then(|c| c.get(&k.id))
                        .cloned()
                        .unwrap_or(serde_json::Value::Null);
                    // Per-key strategy metrics (spec §2.2): the same snapshot the
                    // selector's fill_rows uses, exposed so the UI can show the
                    // success_rate / rpm / tpm / tftt / tps / token+bill balance
                    // columns the prototype had. None balances = +∞ (shown as 不限).
                    let m = app.detected_key_metrics_for(&k.id);
                    serde_json::json!({
                        "id": k.id,
                        "key": mask(&k.key),
                        "display_name": k.display_name,
                        "cooldown_secs": k.cooldown_secs,
                        "seed_rpm": k.seed_rpm,
                        "seed_tpm": k.seed_tpm,
                        "seed_success_rate": k.seed_success_rate,
                        "seed_avg_tftt_ms": k.seed_avg_tftt_ms,
                        "seed_tps": k.seed_tps,
                        "cooling": cooling,
                        "invalid": invalid,
                        "requests": pool.get("requests").and_then(|r| r.get(&k.id)).cloned().unwrap_or(serde_json::json!(0)),
                        "last_error": pool.get("last_error").and_then(|r| r.get(&k.id)).cloned().unwrap_or(serde_json::Value::Null),
                        "metrics": {
                            "success_rate": m.success_rate,
                            "rpm": m.rpm,
                            "tpm": m.tpm,
                            "avg_tftt_ms": m.avg_tftt_ms,
                            "tps": m.tps,
                            "token_balance": m.token_balance,
                            "bill_balance": m.bill_balance,
                            "capacity_rpm": m.capacity_rpm,
                            "capacity_tpm": m.capacity_tpm,
                            "utilization": m.utilization,
                        },
                    })
                })
                .collect();
            // Per-provider detected metrics (live aggregate, or the persisted value
            // after a restart until new traffic overrides — see detected_metrics_for).
            let dm = app.detected_metrics_for(&cfg, &p.id);
            serde_json::json!({
                "id": p.id,
                "name": p.name,
                "base_url": p.base_url,
                "protocol": p.protocol,
                "aliases": p.aliases,
                "model_allowlist_only": p.model_allowlist_only,
                "has_bill_balance_api": p.has_bill_balance_api,
                "rpm_limit": p.rpm_limit,
                "tpm_limit": p.tpm_limit,
                "price_table": p.price_table,
                "output_price_table": p.output_price_table,
                "proxy_mode": p.proxy_mode,
                "proxy_url": p.proxy_url,
                "models": p.models,
                "keys": keys,
                "detected_metrics": {
                    "rpm": dm.rpm,
                    "tpm": dm.tpm,
                    "success_rate": dm.success_rate,
                    "avg_tftt_ms": dm.avg_tftt_ms,
                    "tps": dm.tps,
                },
            })
        })
        .collect();
    ok(serde_json::json!({
        "version": env!("GATEWAY_VERSION"),
        "now_ms": now_ms(),
        "default_cooldown_secs": cfg.default_cooldown_secs,
        "max_hold_secs": cfg.max_hold_secs,
        "auth_invalid_secs": cfg.auth_invalid_secs,
        "quota_cooldown_secs": cfg.quota_cooldown_secs,
        // `null` = uncapped; the console renders 0 in that slot.
        "rate_limit_cooldown_secs": cfg.rate_limit_cooldown_secs,
        "rate_limit_assume_free": cfg.rate_limit_assume_free,
        "transport_error_cooldown_secs": cfg.transport_error_cooldown_secs,
        "max_transport_retries": cfg.max_transport_retries,
        "hedge_pool_cap": cfg.hedge_pool_cap,
        "hedge_header_deadline_secs": cfg.hedge_header_deadline_secs,
        "upstream_read_timeout_secs": cfg.upstream_read_timeout_secs,
        "upstream_total_timeout_secs": cfg.upstream_total_timeout_secs,
        "proxy_mode": cfg.proxy_mode,
        "proxy_url": cfg.proxy_url,
        "auth": cfg.auth,
        "api_port": api_port,
        "ui_port": ui_port,
        "theme": cfg.theme,
        "providers": providers,
    }))
}

fn mask(key: &str) -> String {
    let chars: Vec<char> = key.chars().collect();
    if chars.len() <= 8 {
        "••••".into()
    } else {
        let head: String = chars[..4].iter().collect();
        let tail: String = chars[chars.len() - 4..].iter().collect();
        format!("{head}••••{tail}")
    }
}
#[cfg(test)]
mod tests {
    use super::origin_is_loopback;

    #[test]
    fn loopback_origins_pass() {
        // The console itself, the vite dev proxy, an Android WebView — the
        // documented local-only trust model.
        assert!(origin_is_loopback("http://127.0.0.1:8001"));
        assert!(origin_is_loopback("http://localhost:8001"));
        assert!(origin_is_loopback("http://[::1]:5173"));
        assert!(origin_is_loopback("https://127.0.0.1"));
    }

    #[test]
    fn cross_site_origins_are_rejected() {
        // A page on another site driving the local console (bug-ledger 九-3).
        assert!(!origin_is_loopback("http://evil.com"));
        assert!(!origin_is_loopback("https://evil.com:443/x"));
        // The suffix trick: not the loopback host, just a name containing it.
        assert!(!origin_is_loopback("http://127.0.0.1.evil.com"));
        // Sandboxed-iframe opaque origin.
        assert!(!origin_is_loopback("null"));
        assert!(!origin_is_loopback(""));
    }
}