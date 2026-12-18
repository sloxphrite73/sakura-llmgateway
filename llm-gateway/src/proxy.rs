use crate::protocol::{
    self, AnthropicToOpenAiStream, OpenAiToAnthropicStream, Protocol,
};
use crate::state::{mask_key, now_ms, App};
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use std::sync::Arc;
use std::time::Duration;

/// Status codes that mean "this key can't serve right now" -> rotate to the next key.
/// (429 rate-limit, key-scoped auth failures, request timeouts and upstream 5xx.)
fn should_rotate(status: u16) -> bool {
    status == 429
        || status == 401
        || status == 403
        || status == 408
        || status == 500
        || status == 502
        || status == 503
        || status == 504
}

/// Bench durations live in `config.rs` (`auth_invalid_secs` / `quota_cooldown_secs`,
/// defaults 1h / 5h) so they can be tuned without a rebuild.

/// True when a 429 body says the key's PLAN is exhausted (as opposed to a
/// per-minute rate window).
///
/// A rate-window signal ALWAYS wins. Real sensenova bodies tag plain tpm/rpm
/// limit hits with `"code":"insufficient_quota"` —
///   {"message":"inference exceeds tpm/rpm limit","type":"rate_limit_error",
///    "code":"insufficient_quota"}
/// — so trusting the code/marker alone benched every healthy key for 5 hours
/// (observed in production testing). The message is authoritative: "exceeds
/// tpm/rpm" = rate window = normal cooldown (user rule: 出现 rpm 就还是冷却).
fn is_quota_exhausted(snippet: &str) -> bool {
    let lower = snippet.to_lowercase();
    const RATE_WINDOW: [&str; 4] = ["tpm/rpm", "inference exceeds", "ratelimitexceeded", "rate_limit_error"];
    if RATE_WINDOW.iter().any(|m| lower.contains(m)) {
        return false;
    }
    [
        "entitlement exhausted",
        "token plan exhausted",
        "quota exhausted",
        "insufficient_quota",
        "exceeded your current quota",
        "insufficient balance",
        "余额不足",
    ]
    .iter()
    .any(|m| lower.contains(m))
}

fn parse_retry_after(v: &str) -> Option<u64> {
    v.trim().parse::<u64>().ok()
}

fn error_response(status: StatusCode, message: String) -> Response {
    let body = serde_json::json!({
        "error": { "message": message, "type": "gateway_error", "code": status.as_u16() }
    });
    (status, axum::Json(body)).into_response()
}

/// Error response rendered in the *client's* protocol (Anthropic clients expect
/// `{"type":"error","error":{...}}` shapes).
fn error_response_for(status: StatusCode, message: String, inbound: Protocol) -> Response {
    match inbound {
        Protocol::OpenAi => error_response(status, message),
        Protocol::Anthropic => {
            let body = serde_json::json!({
                "type": "error",
                "error": { "type": "gateway_error", "message": message }
            });
            (status, axum::Json(body)).into_response()
        }
    }
}

/// Like `error_response_for`, but attaches a `Retry-After` header (delta-seconds)
/// when given — used for the spec §6 "all-cooling" 429 so the client learns the
/// soonest a valid key recovers (precise seconds, not a fixed dead value).
fn error_response_with_retry(
    status: StatusCode,
    message: String,
    inbound: Protocol,
    retry_after: Option<u64>,
) -> Response {
    let mut resp = error_response_for(status, message, inbound);
    if let Some(secs) = retry_after {
        if let Ok(val) = axum::http::HeaderValue::from_str(&secs.to_string()) {
            resp.headers_mut().insert(axum::http::header::RETRY_AFTER, val);
        }
    }
    resp
}

// ---------------------------------------------------------------------------
// Shared upstream-call plumbing
// ---------------------------------------------------------------------------

/// Upstream URL for a chat-completion-style call, following each protocol's
/// base_url convention: OpenAI upstreams take `{base}/chat/completions`
/// (base usually ends in `/v1`); Anthropic upstreams take `{base}/messages`
/// (base may be the API root *or* already include `/v1`).
fn upstream_chat_url(base: &str, protocol: Protocol) -> String {
    let base = base.trim_end_matches('/');
    match protocol {
        Protocol::OpenAi => format!("{base}/chat/completions"),
        Protocol::Anthropic => {
            if base.ends_with("/v1") {
                format!("{base}/messages")
            } else {
                format!("{base}/v1/messages")
            }
        }
    }
}

/// Apply the upstream's auth headers to a request builder.
pub(crate) fn apply_upstream_auth(
    builder: reqwest::RequestBuilder,
    key: &str,
    protocol: Protocol,
) -> reqwest::RequestBuilder {
    match protocol {
        Protocol::OpenAi => builder.bearer_auth(key),
        Protocol::Anthropic => builder
            .header("x-api-key", key)
            .header("anthropic-version", "2023-06-01"),
    }
}

/// Acquire shared provider capacity before each actual upstream request. Standalone
/// Apps (unit tests / mock) have no Gateway and preserve the legacy behavior.
async fn acquire_provider_quota(
    app: &App,
    provider_id: &str,
    estimated_tokens: u64,
    timeout_secs: u64,
) -> Result<(), String> {
    let Some(gateway) = app.gateway_owner() else {
        return Ok(());
    };
    tokio::time::timeout(
        Duration::from_secs(timeout_secs.max(1)),
        gateway.acquire_provider_quota(provider_id, estimated_tokens),
    )
    .await
    .map_err(|_| "timed out waiting for shared provider quota".to_string())?
}

/// One upstream chat call with the given key. Returns the raw reqwest response.
async fn call_upstream(
    app: &App,
    provider: &crate::config::Provider,
    key_secret: &str,
    url: &str,
    payload: &serde_json::Value,
) -> Result<reqwest::Response, reqwest::Error> {
    let total = app.read_config().upstream_total_timeout_secs.max(1);
    // Proxy-aware client: loopback/direct/manual resolved per the provider's
    // effective proxy setting (classic + every hedge fire go through here).
    let client = app.client_for_provider(provider);
    let builder = apply_upstream_auth(
        client.post(url).timeout(Duration::from_secs(total)),
        key_secret,
        provider.protocol(),
    );
    builder.json(payload).send().await
}

// ---------------------------------------------------------------------------
// Upstream body plumbing: classic passes an untouched response; the TTFT
// hedge passes a winner whose first chunk the first-byte race already read.
// ---------------------------------------------------------------------------

/// Copy the upstream headers we forward on success (skipping length/encoding
/// — the gateway re-chunks the body).
fn upstream_headers(resp: &reqwest::Response) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in resp.headers() {
        if name == reqwest::header::CONTENT_LENGTH || name == reqwest::header::TRANSFER_ENCODING {
            continue;
        }
        if let (Ok(n), Ok(v)) = (
            axum::http::HeaderName::from_bytes(name.as_str().as_bytes()),
            axum::http::HeaderValue::from_bytes(value.as_bytes()),
        ) {
            headers.insert(n, v);
        }
    }
    headers
}

enum UpstreamBody {
    /// Classic: the untouched response.
    Response(reqwest::Response),
    /// Hedge winner: the first body chunk (already read — that byte won the
    /// TTFT race) followed by the rest of the stream.
    Chained {
        first: axum::body::Bytes,
        rest: futures_util::stream::BoxStream<'static, Result<axum::body::Bytes, reqwest::Error>>,
    },
}

impl UpstreamBody {
    /// Buffered read (non-streaming clients): collect every byte.
    async fn into_bytes(self) -> Result<axum::body::Bytes, reqwest::Error> {
        match self {
            UpstreamBody::Response(r) => r.bytes().await,
            UpstreamBody::Chained { first, mut rest } => {
                let mut buf = first.to_vec();
                while let Some(chunk) = rest.next().await {
                    buf.extend_from_slice(&chunk?);
                }
                Ok(axum::body::Bytes::from(buf))
            }
        }
    }

    /// Streaming read: the full body as one stream (first chunk first).
    fn into_stream(
        self,
    ) -> futures_util::stream::BoxStream<'static, Result<axum::body::Bytes, reqwest::Error>> {
        match self {
            UpstreamBody::Response(r) => r.bytes_stream().boxed(),
            UpstreamBody::Chained { first, rest } => {
                futures_util::stream::once(async move { Ok(first) })
                    .chain(rest)
                    .boxed()
            }
        }
    }
}

// ---------------------------------------------------------------------------
// POST /v1/chat/completions
// ---------------------------------------------------------------------------

/// POST /v1/chat/completions
pub async fn chat_completions(
    State(app): State<Arc<App>>,
    axum::Json(body): axum::Json<serde_json::Value>,
) -> Response {
    forward(
        app,
        body,
        Protocol::OpenAi,
        |app, headers, body, provider_id, key_id, client_model, is_stream, est_in, ttfb_ms| {
            finish_openai(app, headers, body, provider_id, key_id, client_model, is_stream, est_in, ttfb_ms)
        },
    )
    .await
}

// ---------------------------------------------------------------------------
// POST /v1/responses — OpenAI Responses facade over the shared chat pipeline
// ---------------------------------------------------------------------------

pub async fn openai_responses(
    State(app): State<Arc<App>>,
    axum::Json(body): axum::Json<serde_json::Value>,
) -> Response {
    let chat_request = match protocol::responses_to_chat_request(&body) {
        Ok(value) => value,
        Err(reason) => return error_response(StatusCode::BAD_REQUEST, reason),
    };
    let model = body.get("model").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let streaming = body.get("stream").and_then(|v| v.as_bool()).unwrap_or(false);
    if streaming && body.get("tools").and_then(|v| v.as_array()).map_or(false, |v| !v.is_empty()) {
        return error_response(StatusCode::BAD_REQUEST, "streaming Responses function tools are not supported yet".into());
    }
    let response = forward(
        app,
        chat_request,
        Protocol::OpenAi,
        |app, headers, body, provider_id, key_id, client_model, is_stream, est_in, ttfb_ms| {
            finish_openai(app, headers, body, provider_id, key_id, client_model, is_stream, est_in, ttfb_ms)
        },
    ).await;
    if !response.status().is_success() { return response; }
    if streaming { return responses_stream_response(response); }
    let (mut parts, body) = response.into_parts();
    let bytes = match axum::body::to_bytes(body, usize::MAX).await {
        Ok(bytes) => bytes,
        Err(e) => return error_response(StatusCode::BAD_GATEWAY, format!("failed reading upstream response: {e}")),
    };
    let chat: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(_) => return error_response(StatusCode::BAD_GATEWAY, "upstream returned non-JSON body".into()),
    };
    let output = protocol::chat_to_responses_output(&chat, &model);
    parts.headers.remove(axum::http::header::CONTENT_LENGTH);
    parts.headers.insert(axum::http::header::CONTENT_TYPE, axum::http::HeaderValue::from_static("application/json"));
    Response::from_parts(parts, Body::from(serde_json::to_vec(&output).unwrap_or_default()))
}

fn response_event(event: &str, value: &serde_json::Value) -> String {
    format!("event: {event}\ndata: {}\n\n", serde_json::to_string(value).unwrap_or_else(|_| "{}".into()))
}

fn responses_stream_response(response: Response) -> Response {
    use futures_util::StreamExt;
    let (mut parts, body) = response.into_parts();
    let mut carry = Vec::<u8>::new();
    let mut started = false;
    let mut finished = false;
    let mut response_id = String::new();
    let mut model = String::new();
    let mut created = 0i64;
    let mut text = String::new();
    let mut input_tokens = 0u64;
    let mut output_tokens = 0u64;
    let stream = body.into_data_stream().map(move |item| {
        let chunk = match item {
            Ok(bytes) => bytes,
            Err(e) => return Ok::<_, std::io::Error>(axum::body::Bytes::from(response_event("error", &serde_json::json!({"type":"error","error":{"message":e.to_string()}})))),
        };
        carry.extend_from_slice(&chunk);
        let mut out = String::new();
        while let Some((pos, sep)) = carry.windows(4).position(|w| w == b"\r\n\r\n").map(|p| (p, 4))
            .or_else(|| carry.windows(2).position(|w| w == b"\n\n").map(|p| (p, 2))) {
            let end = pos + sep;
            let event = String::from_utf8_lossy(&carry[..end]).into_owned();
            carry.drain(..end);
            let data = event.lines().find_map(|line| line.strip_prefix("data:").map(str::trim)).unwrap_or("");
            if data.is_empty() { continue; }
            if data == "[DONE]" {
                if !finished {
                    if !started {
                        started = true;
                        response_id = format!("resp_{}", uuid::Uuid::new_v4().simple());
                        out.push_str(&response_event("response.created", &serde_json::json!({"type":"response.created","response":{"id":response_id,"object":"response","status":"in_progress","model":model}})));
                    }
                    let completed = serde_json::json!({"id":response_id,"object":"response","created_at":created,"status":"completed","model":model,"output":[{"id":"msg_0","type":"message","status":"completed","role":"assistant","content":[{"type":"output_text","text":text,"annotations":[]}]}],"output_text":text,"usage":{"input_tokens":input_tokens,"output_tokens":output_tokens,"total_tokens":input_tokens+output_tokens}});
                    out.push_str(&response_event("response.output_text.done", &serde_json::json!({"type":"response.output_text.done","output_index":0,"content_index":0,"text":text})));
                    out.push_str(&response_event("response.content_part.done", &serde_json::json!({"type":"response.content_part.done","item_id":"msg_0","output_index":0,"content_index":0,"part":{"type":"output_text","text":text,"annotations":[]}})));
                    out.push_str(&response_event("response.output_item.done", &serde_json::json!({"type":"response.output_item.done","output_index":0,"item":{"id":"msg_0","type":"message","status":"completed","role":"assistant","content":[{"type":"output_text","text":text,"annotations":[]}]}})));
                    out.push_str(&response_event("response.completed", &serde_json::json!({"type":"response.completed","response":completed})));
                    finished = true;
                }
                continue;
            }
            let Ok(value) = serde_json::from_str::<serde_json::Value>(data) else { continue; };
            if !started {
                started = true;
                response_id = value.get("id").and_then(|v|v.as_str()).map(|id|format!("resp_{id}")).unwrap_or_else(||format!("resp_{}",uuid::Uuid::new_v4().simple()));
                model = value.get("model").and_then(|v|v.as_str()).unwrap_or("unknown").to_string();
                created = value.get("created").and_then(|v|v.as_i64()).unwrap_or(0);
                let initial = serde_json::json!({"id":response_id,"object":"response","created_at":created,"status":"in_progress","model":model,"output":[],"output_text":""});
                out.push_str(&response_event("response.created", &serde_json::json!({"type":"response.created","response":initial})));
                out.push_str(&response_event("response.in_progress", &serde_json::json!({"type":"response.in_progress","response":initial})));
            }
            if let Some(delta) = value.pointer("/choices/0/delta/content").and_then(|v|v.as_str()) {
                if !delta.is_empty() {
                    if text.is_empty() {
                        out.push_str(&response_event("response.output_item.added", &serde_json::json!({"type":"response.output_item.added","output_index":0,"item":{"id":"msg_0","type":"message","status":"in_progress","role":"assistant","content":[]}})));
                        out.push_str(&response_event("response.content_part.added", &serde_json::json!({"type":"response.content_part.added","item_id":"msg_0","output_index":0,"content_index":0,"part":{"type":"output_text","text":"","annotations":[]}})));
                    }
                    text.push_str(delta);
                    out.push_str(&response_event("response.output_text.delta", &serde_json::json!({"type":"response.output_text.delta","item_id":"msg_0","output_index":0,"content_index":0,"delta":delta})));
                }
            }
            if let Some(usage) = value.get("usage") {
                input_tokens = usage.get("prompt_tokens").and_then(|v|v.as_u64()).unwrap_or(input_tokens);
                output_tokens = usage.get("completion_tokens").and_then(|v|v.as_u64()).unwrap_or(output_tokens);
            }
        }
        Ok(axum::body::Bytes::from(out))
    });
    parts.headers.remove(axum::http::header::CONTENT_LENGTH);
    parts.headers.insert(axum::http::header::CONTENT_TYPE, axum::http::HeaderValue::from_static("text/event-stream"));
    Response::from_parts(parts, Body::from_stream(stream))
}


/// POST /v1/messages — Anthropic Messages inbound.
pub async fn anthropic_messages(
    State(app): State<Arc<App>>,
    axum::Json(body): axum::Json<serde_json::Value>,
) -> Response {
    forward(
        app,
        body,
        Protocol::Anthropic,
        |app, headers, body, provider_id, key_id, client_model, is_stream, est_in, ttfb_ms| {
            finish_anthropic(app, headers, body, provider_id, key_id, client_model, is_stream, est_in, ttfb_ms)
        },
    )
    .await
}

/// POST /v1/messages/count_tokens — proxy to the upstream when it speaks
/// Anthropic; local estimate otherwise (never 404: Claude Code depends on this).
pub async fn anthropic_count_tokens(
    State(app): State<Arc<App>>,
    axum::Json(body): axum::Json<serde_json::Value>,
) -> Response {
    let client_model = body.get("model").and_then(|m| m.as_str()).unwrap_or("").to_string();
    let cfg = app.read_config();
    let (provider_id, upstream_model) = match cfg.resolve_model(&client_model) {
        Ok(r) => r,
        Err(reason) => {
            return error_response_for(StatusCode::NOT_FOUND, reason, Protocol::Anthropic)
        }
    };
    let provider = match cfg.provider_by_id(&provider_id) {
        Some(p) => p.clone(),
        None => {
            return error_response_for(
                StatusCode::NOT_FOUND,
                "provider disappeared".into(),
                Protocol::Anthropic,
            )
        }
    };

    let mut req = body.clone();
    req["model"] = serde_json::Value::String(upstream_model);

    match provider.protocol() {
        Protocol::Anthropic => {
            // F3: first non-cooling, non-invalid key — not blindly keys[0].
            let key = app.first_usable_key(&provider).unwrap_or_default();
            let base = provider.base_url.trim_end_matches('/');
            let url = if base.ends_with("/v1") {
                format!("{base}/messages/count_tokens")
            } else {
                format!("{base}/v1/messages/count_tokens")
            };
            let quota_tokens = protocol::estimate_tokens_anthropic_request(&req) as u64;
            if let Err(reason) = acquire_provider_quota(&app, &provider_id, quota_tokens, 30).await {
                return error_response_for(StatusCode::GATEWAY_TIMEOUT, reason, Protocol::Anthropic);
            }
            let builder = apply_upstream_auth(
                app.client_for_provider(&provider)
                    .post(&url)
                    .timeout(Duration::from_secs(30)),
                &key,
                Protocol::Anthropic,
            );
            match builder.json(&req).send().await {
                Ok(resp) => {
                    let status = StatusCode::from_u16(resp.status().as_u16())
                        .unwrap_or(StatusCode::BAD_GATEWAY);
                    let bytes = resp.bytes().await.unwrap_or_default();
                    (status, bytes).into_response()
                }
                Err(e) => error_response_for(
                    StatusCode::BAD_GATEWAY,
                    format!("upstream count_tokens failed: {e}"),
                    Protocol::Anthropic,
                ),
            }
        }
        Protocol::OpenAi => {
            let est = protocol::estimate_tokens_anthropic_request(&req);
            (
                StatusCode::OK,
                axum::Json(serde_json::json!({ "input_tokens": est })),
            )
                .into_response()
        }
    }
}

// ---------------------------------------------------------------------------
// Core forwarder: protocol-agnostic key-pool loop
// ---------------------------------------------------------------------------

/// Build the request payload in the *upstream's* protocol, with the upstream
/// model name substituted in. Extracted from the old inline block so the
/// strategy layer can rebuild it per attempt when the selected candidate's
/// provider/model differs (impl-spec §5.2: "鎸?attempt 璋冪敤").
fn build_upstream_payload(
    inbound_body: &serde_json::Value,
    inbound: Protocol,
    provider: &crate::config::Provider,
    upstream_model: &str,
) -> serde_json::Value {
    let mut b = match (inbound, provider.protocol()) {
        (Protocol::OpenAi, Protocol::OpenAi) | (Protocol::Anthropic, Protocol::Anthropic) => {
            let mut b = inbound_body.clone();
            b["model"] = serde_json::Value::String(upstream_model.to_string());
            b
        }
        (Protocol::Anthropic, Protocol::OpenAi) => {
            let mut b = protocol::anthropic_to_openai_request(inbound_body);
            b["model"] = serde_json::Value::String(upstream_model.to_string());
            b
        }
        (Protocol::OpenAi, Protocol::Anthropic) => {
            let mut b = protocol::openai_to_anthropic_request(inbound_body);
            b["model"] = serde_json::Value::String(upstream_model.to_string());
            b
        }
    };
    // Stats completeness: OpenAI upstreams only emit a final `usage` chunk when
    // `stream_options.include_usage` is set. Force it on streaming requests so
    // MetricsStream can record real token counts; the extra SSE event is
    // standard and harmless to clients (they either use it or ignore it).
    if provider.protocol() == Protocol::OpenAi
        && b.get("stream").and_then(|s| s.as_bool()).unwrap_or(false)
    {
        b["stream_options"]["include_usage"] = serde_json::json!(true);
    }
    b
}

/// Translate + dispatch + retry-loop shared by both inbound endpoints. Drives
/// the strategy layer (spec §3-§6): candidates are built once, then each
/// attempt `select_strategy` re-walks the (cooling/invalid-updated) candidate
/// set and returns either a routed row or a §6 terminal (AllCooling / NoValid /
/// Empty). `finish` renders the final success response in the client's protocol.
async fn forward<F, Fut>(
    app: Arc<App>,
    inbound_body: serde_json::Value,
    inbound: Protocol,
    finish: F,
) -> Response
where
    F: FnOnce(Arc<App>, HeaderMap, UpstreamBody, String, String, String, bool, u64, u64) -> Fut,
    Fut: std::future::Future<Output = Response>,
{
    use crate::strategy::{build_candidates, SelectResult};

    let client_model = inbound_body
        .get("model")
        .and_then(|m| m.as_str())
        .unwrap_or("")
        .to_string();

    let cfg = app.read_config();
    let set = match build_candidates(&cfg, &client_model) {
        Ok(s) => s,
        Err(reason) => {
            // Unresolvable model = no key touched it; still count it as a failed request.
            app.record_stat(false, None, "unknown", &client_model);
            return error_response_for(StatusCode::NOT_FOUND, reason, inbound);
        }
    };
    if set.rows.is_empty() {
        // Resolved provider has no keys (both-ON), or the filter shrank the table
        // to nothing. Preserve the old 503 "no keys configured" semantics.
        let pid = cfg
            .resolve_model(&client_model)
            .ok()
            .map(|(p, _)| p)
            .unwrap_or_default();
        let pname = cfg
            .provider_by_id(&pid)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| pid.clone());
        app.record_stat(false, None, &pid, &client_model);
        return error_response_for(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("provider `{pname}` has no API keys configured"),
            inbound,
        );
    }

    // Stream flag is protocol-stable through translation; read it once.
    let is_stream = inbound_body
        .get("stream")
        .and_then(|s| s.as_bool())
        .unwrap_or(false);

    // Retry budget note: every key that fails is marked cooling/invalid, so
    // select_strategy never hands the same key back until it recovers. There is
    // no attempt counter — between holds the ready set strictly shrinks, and
    // each hold strictly spends the hold budget, so the loop always terminates.
    // Zero-failure mode (PASS §38): when every valid key is cooling, HOLD the
    // request until the soonest key recovers instead of 429ing the client —
    // the client sees latency, not failure. Total hold bounded by
    // max_hold_secs; beyond it we finally 429 with Retry-After.
    let max_hold_ms = cfg.max_hold_secs.saturating_mul(1000);
    // Routing mode snapshot (ttft hedge / classic walk) — same policy as the
    // sort stack: read once, mid-request edits are an edge case.
    let mode = cfg.strategy.mode;
    // Estimated prompt tokens (real BPE tokenizer), computed at most once per
    // request — lazily, and only used when the upstream omits `usage`.
    let est_in: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    // Sort stack snapshot once (editing strategy mid-request is an edge case).
    let sorts = cfg.strategy.sort.clone();
    drop(cfg); // re-read per attempt for the live provider (protocol may change)

    // Per-model stats key: the RESOLVED upstream model id when the candidate set
    // has one, so failures land in the same bucket as successes (finish() keys
    // them by upstream_model). Only unresolvable models fall back to the raw
    // client string.
    let stats_model = set
        .rows
        .first()
        .map(|r| r.upstream_model.clone())
        .unwrap_or_else(|| client_model.clone());

    if mode == crate::config::StrategyMode::Ttft {
        // The hedge walker needs the BPE estimate up front (every fire shares
        // the same messages), so compute it once from a representative
        // payload instead of lazily per attempt like classic.
        let rep = set.rows[0].clone();
        let provider0 = app
            .read_config()
            .provider_by_id(&rep.provider_id)
            .map(|p| p.clone());
        let est_hedge = match &provider0 {
            Some(p) => {
                let payload0 =
                    build_upstream_payload(&inbound_body, inbound, p, &rep.upstream_model);
                let text = crate::tokenizer::payload_text(&payload0);
                tokio::task::spawn_blocking(move || crate::tokenizer::count(&text))
                    .await
                    .unwrap_or(0)
            }
            None => 0,
        };
        return forward_hedge(
            app,
            inbound_body,
            inbound,
            &set,
            is_stream,
            est_hedge,
            stats_model,
            max_hold_ms,
            finish,
        )
        .await;
    }

    // No attempt counter: every failed attempt marks its key cooling/invalid,
    // so the ready set strictly shrinks between holds, and each hold strictly
    // spends the hold budget — the loop always terminates (PASS §38). The old
    // per-request attempts budget was superseded by the hold budget.
    let mut held_ms = 0u64;
    // Transport failures cost no upstream quota, so they get their own budget.
    let mut transport_failures = 0u32;
    loop {
        let row = match app.select_strategy(&set, &sorts) {
            SelectResult::Routed(r) => r,
            SelectResult::AllCooling { retry_after } => {
                match retry_after {
                    // A valid key recovers soon and the hold budget allows it:
                    // wait for it and re-walk the table (does NOT consume an
                    // attempt — no key was tried).
                    Some(secs) if held_ms.saturating_add(secs * 1000) <= max_hold_ms => {
                        let wait_ms = secs.saturating_mul(1000).saturating_add(500);
                        tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                        held_ms += wait_ms;
                        continue;
                    }
                    _ => {
                        // No recovery in sight (or hold budget spent) → 429 + Retry-After.
                        app.record_stat(false, None, "unknown", &stats_model);
                        return error_response_with_retry(
                            StatusCode::TOO_MANY_REQUESTS,
                            "all candidate keys are rate-limited (cooling down)".into(),
                            inbound,
                            retry_after,
                        );
                    }
                }
            }
            SelectResult::NoValid => {
                // §6: no valid row → 429 with no Retry-After (invalid keys
                // don't recover by waiting — holding would never help).
                app.record_stat(false, None, "unknown", &stats_model);
                return error_response_with_retry(
                    StatusCode::TOO_MANY_REQUESTS,
                    "all candidate keys are invalid (auth-failed)".into(),
                    inbound,
                    None,
                );
            }
            SelectResult::Empty => {
                // Shouldn't happen (no-keys checked before the loop), but handle.
                app.record_stat(false, None, "unknown", &stats_model);
                return error_response_with_retry(
                    StatusCode::TOO_MANY_REQUESTS,
                    "no candidate keys available".into(),
                    inbound,
                    None,
                );
            }
        };

        // Re-read config per attempt: the provider may have been edited
        // (protocol/base_url) since the candidate set was built.
        let cfg = app.read_config();
        let provider = match cfg.provider_by_id(&row.provider_id) {
            Some(p) => p.clone(),
            None => {
                // Provider vanished mid-request (edited out): fail fast.
                app.record_stat(false, Some(&row.api_key_id), &row.provider_id, &row.upstream_model);
                return error_response_for(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "provider disappeared".into(),
                    inbound,
                );
            }
        };
        let upstream_proto = provider.protocol();
        // Rebuild the payload per attempt: the selected candidate may carry a
        // different upstream_model (cross-provider) or provider protocol.
        let upstream_payload =
            build_upstream_payload(&inbound_body, inbound, &provider, &row.upstream_model);
        let url = upstream_chat_url(&provider.base_url, upstream_proto);
        // Estimated prompt size with the real BPE tokenizer — used ONLY when the
        // upstream omits `usage`. Counted once per request because the messages are
        // identical across attempts (the model name differs by ~2 tokens).
        //
        // BPE over a 400K-token prompt takes seconds of pure CPU, and running it
        // inline would block a tokio worker — with a long-context request in flight,
        // every OTHER request on that worker stalls too, which is indistinguishable
        // from "the gateway stopped rotating". spawn_blocking keeps the runtime free.
        let est_in_tokens: u64 = match est_in.get() {
            Some(v) => *v,
            None => {
                let text = crate::tokenizer::payload_text(&upstream_payload);
                let n = tokio::task::spawn_blocking(move || crate::tokenizer::count(&text))
                    .await
                    .unwrap_or(0);
                let _ = est_in.set(n);
                n
            }
        };

        // Timing split: ttfb is "upstream accepted the request and returned
        // response headers". A huge ttfb means the provider queued us; a small
        // ttfb with a huge total means it was slow streaming. Logged per request
        // so "who made us wait" is answerable from the log file.
        let quota_timeout = cfg.upstream_total_timeout_secs.max(1);
        if let Err(reason) =
            acquire_provider_quota(&app, &row.provider_id, est_in_tokens, quota_timeout).await
        {
            app.record_stat(
                false,
                Some(&row.api_key_id),
                &row.provider_id,
                &row.upstream_model,
            );
            return error_response_for(StatusCode::GATEWAY_TIMEOUT, reason, inbound);
        }
        let t_upstream = std::time::Instant::now();
        let resp = call_upstream(&app, &provider, &row.key_secret, &url, &upstream_payload).await;
        let ttfb_ms = t_upstream.elapsed().as_millis() as u64;

        let resp = match resp {
            Ok(r) => r,
            Err(e) => {
                // A timeout here is not a network fault: the connection was
                // established and the request was accepted, the upstream just
                // never produced a byte within the inactivity window. For long
                // contexts that is the provider's prefill running long, so rotating
                // keys cannot help — every retry would re-send the whole prompt
                // (hundreds of KB) and wait the same wall again, which is exactly
                // what made big-context requests crawl. Fail fast with an honest
                // 504 instead, and leave the key untouched: it did nothing wrong.
                if e.is_timeout() {
                    app.record_key_stat(false, &row.api_key_id);
                    app.record_stat(false, Some(&row.api_key_id), &row.provider_id, &row.upstream_model);
                    crate::rlog!(
                        "[req] upstream TIMEOUT after {}ms model={} key={} — no byte received within {}s \
                         (long-context prefill?). Not rotating: the prompt would have to be re-sent.",
                        ttfb_ms,
                        row.upstream_model,
                        mask_key(&row.api_key_id),
                        cfg.upstream_read_timeout_secs,
                    );
                    return error_response_for(
                        StatusCode::GATEWAY_TIMEOUT,
                        format!(
                            "upstream sent nothing for {}s (provider prefill/stall). \
                             The request was not retried: rotating keys cannot shorten the \
                             provider's own prefill. Raise upstream_read_timeout_secs if this \
                             prompt is expected to take longer.",
                            cfg.upstream_read_timeout_secs
                        ),
                        inbound,
                    );
                }
                // Any other transport failure: the upstream never saw this request, so
                // the key spent no quota. Refund the pick-time RPM sample, bench the key
                // for the (short, configurable) transport cooldown, and do NOT charge it
                // to the quota-consuming attempt budget — otherwise a flaky network
                // burns the whole pool for 5s each and every client request stalls.
                transport_failures += 1;
                app.record_key_stat(false, &row.api_key_id);
                app.record_rotation(&row.provider_id);
                app.refund_attempt(&row.api_key_id);
                let secs = cfg.transport_error_cooldown_secs.max(1);
                app.mark_cooldown(&row.provider_id, &row.api_key_id, Some(secs), &format!("network error: {e}"));
                if transport_failures >= cfg.max_transport_retries {
                    app.record_stat(false, Some(&row.api_key_id), &row.provider_id, &row.upstream_model);
                    return error_response_for(
                        StatusCode::BAD_GATEWAY,
                        format!(
                            "upstream transport failed {} times in one request: {e}",
                            transport_failures
                        ),
                        inbound,
                    );
                }
                continue;
            }
        };

        let status = resp.status();
        if status.is_success() {
            app.clear_error(&row.api_key_id);
            // The `client_model` param of finish_generic is the per-model stats key —
            // pass the upstream model id (= the managed model id the UI's model card
            // shows) so per-model request/token/tftt buckets key on mo.id, not the
            // raw client string (which may be "provider/model" or an alias).
            let headers = upstream_headers(&resp);
            return finish(app, headers, UpstreamBody::Response(resp), row.provider_id, row.api_key_id, row.upstream_model.clone(), is_stream, est_in_tokens, ttfb_ms).await;
        }

        // Error before first byte. Rotate to the next key for key-scoped failures
        // (429 / 401 / 403 / 408 / 5xx); a 4xx that is the *request's* fault (e.g. 400
        // bad body) would fail identically on every key, so return it immediately.
        let retry_after = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(parse_retry_after);
        let snippet: String = resp.text().await.unwrap_or_default().chars().take(500).collect();
        let reason = format!("HTTP {}: {}", status.as_u16(), snippet);

        if should_rotate(status.as_u16()) {
            let code = status.as_u16();
            // Per-key tally: this key failed and is being rotated out. The client-level
            // request is counted separately by whichever key ultimately serves it.
            app.record_key_stat(false, &row.api_key_id);
            app.record_rotation(&row.provider_id);
            // Terminal visibility: every key-scoped failure prints one line so an
            // operator can watch rotation/benching live.
            crate::rlog!(
                "[proxy] rotate: provider={} key={} http={} => {}",
                row.provider_id,
                crate::state::mask_key(&row.key_secret),
                code,
                if code == 429 && is_quota_exhausted(&snippet) {
                    "quota cooldown"
                } else if code == 429 {
                    "rate-limit cooldown"
                } else if code == 401 || code == 403 {
                    "invalid (401/403)"
                } else {
                    "short cooldown"
                }
            );
            if code == 429 {
                // Quota exhausted (the plan's tokens are used up, not a rate
                // window) → bench it for the configured quota_cooldown_secs
                // (default 5h). An upstream `Retry-After` on the quota error is
                // authoritative and wins (it usually encodes the plan reset).
                if is_quota_exhausted(&snippet) {
                    let cfg = app.read_config();
                    let secs = retry_after.unwrap_or(cfg.quota_cooldown_secs).max(1);
                    app.mark_cooldown(&row.provider_id, &row.api_key_id, Some(secs), &reason);
                    continue;
                }
                // Rate limited: cooldown = Retry-After → per-key override →
                // window-drain estimate → global default (PASS §38; the active
                // prober was removed — it burned the limited keys' own RPM to
                // measure them, and 1-token probes never matched real payloads).
                app.mark_rate_limited(&row.provider_id, &row.api_key_id, retry_after, &reason);
                // Short politeness gap before trying the next key. The old 1500ms
                // backoff dated from the single-provider era (guard against shared
                // account-level TPM cascades); observed pools are per-key limited,
                // where the next key has independent quota and the long sleep was
                // pure client-visible latency (~2s per rotation).
                tokio::time::sleep(Duration::from_millis(250)).await;
            } else if code == 401 || code == 403 {
                // Auth failure: the key is rejected — bench it as 异常 for the
                // configured auth_invalid_secs (default 1h). Only 401/403 get the
                // 异常 treatment; quota exhaustion above is a capacity state and
                // stays a plain cooldown.
                let secs = app.read_config().auth_invalid_secs.max(1);
                app.mark_invalid(&row.provider_id, &row.api_key_id, secs, &reason);
            } else {
                // Other key-scoped errors (408/5xx): short rotate-out cooldown, long
                // enough to not retry this round, short enough to recover quickly.
                app.mark_cooldown(&row.provider_id, &row.api_key_id, Some(5), &reason);
            }
            // Loop continues: select_strategy skips cooling/invalid keys and serves a fresh one.
            continue;
        }

        // Request-scoped client error: same result on every key — don't burn the pool.
        // F1: not attributed to the key either (the key served fine; the request was
        // bad) — attributing it would dent the key's success_rate / K availability
        // and its per-key fail tally for no fault of its own.
        app.record_stat(false, None, &row.provider_id, &row.upstream_model);
        return error_response_for(
            StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
            format!("upstream error: {snippet}"),
            inbound,
        );
    }
}

// ---------------------------------------------------------------------------
// TTFT hedge mode (strategy.mode = "ttft" — the default preset 「TTFT 优先」)
// ---------------------------------------------------------------------------

/// Everything a hedge fire needs to know about its row — cloned into the
/// fire/race tasks and back through events for grading and the finish path.
#[derive(Clone)]
struct HedgeCtx {
    provider_id: String,
    key_id: String,
    key_secret: String,
    upstream_model: String,
}

/// Result of one fired request at response-header time.
enum HeadersOutcome {
    /// Non-429-class success: the response is parked as "hanging" and keeps
    /// racing for its first generated token (that token is the TTFT winner
    /// trigger — headers arrive fast on every key; the prefill queue decides
    /// who actually talks first).
    Accepted {
        ctx: HedgeCtx,
        headers: HeaderMap,
        body: reqwest::Response,
        ttfb_ms: u64,
        proto: Protocol,
    },
    /// An HTTP error status: graded exactly like the classic walk (429
    /// quota/rate split, 401/403 invalid, 408/5xx short cooldown; a
    /// non-rotating 4xx is the request's own fault and fails it entirely).
    Status {
        ctx: HedgeCtx,
        code: u16,
        retry_after: Option<u64>,
        snippet: String,
    },
    /// Shared provider quota could not be acquired within the request timeout.
    Quota(String),
    /// Transport-level failure (connect/TLS/send/stall). In hedge mode a
    /// timeout here is a *candidate* failure, not a request failure — the
    /// other racing candidates are already past it — so it takes the
    /// transport-failure budget instead of the classic fast 504.
    Transport { ctx: HedgeCtx, err: reqwest::Error },
}

/// Result of a racing pool entry's first-token race.
enum FirstTokenOutcome {
    /// First generated token arrived — this candidate wins the TTFT race.
    Won {
        ctx: HedgeCtx,
        headers: HeaderMap,
        first: axum::body::Bytes,
        rest: futures_util::stream::BoxStream<'static, Result<axum::body::Bytes, reqwest::Error>>,
        ttfb_ms: u64,
    },
    /// The body broke before any token arrived (or the 200 was empty).
    Broke { ctx: HedgeCtx, err: Option<reqwest::Error> },
}

/// Lifecycle phase of one hedge fire (the walker's per-fire bookkeeping).
enum FirePhase {
    /// Still in its pointer window: headers pending, deadline ticking. Does
    /// NOT occupy a racing-pool slot.
    Pointer(usize),
    /// Promoted past the pointer deadline: still awaiting headers, occupying
    /// a racing-pool slot.
    PoolHeaders,
    /// A 2xx response racing for its first generated token (a pool entry).
    PoolRacing,
}

/// Racing-pool occupancy: promoted fires + first-byte racers. Pointer-window
/// fires don't count — the pool fills from the deadline, not the fire.
fn hedge_pool_count(
    fires: &std::collections::HashMap<u64, (FirePhase, tokio::task::JoinHandle<()>)>,
) -> usize {
    fires
        .values()
        .filter(|(p, _)| !matches!(p, FirePhase::Pointer(_)))
        .count()
}

/// Walker event.
enum HedgeEv {
    /// A fire's response headers resolved. Fast (pointer window) 429/transport
    /// → grade and the pointer jumps on; fast 2xx → spawn the first-byte
    /// racer. A late resolution (after promotion) is dispatched on the fire's
    /// recorded phase instead.
    Headers { fire: u64, shard: usize, outcome: HeadersOutcome },
    /// A pointer-window fire's header deadline expired: promote it into the
    /// racing pool (it keeps racing in its own task) and free the pointer.
    Deadline { fire: u64, shard: usize },
    /// A first-byte racer resolved: `Won` takes the whole request; `Broke`
    /// frees its pool slot and is graded.
    Raced { fire: u64, outcome: FirstTokenOutcome },
}

/// Fire one request and resolve it at response-header time.
async fn hedge_fire(
    app: Arc<App>,
    inbound_body: serde_json::Value,
    inbound: Protocol,
    ctx: HedgeCtx,
) -> HeadersOutcome {
    // Re-read config per fire: the provider may have been edited since the
    // candidate set was built (same policy as the classic walk).
    let cfg = app.read_config();
    let provider = match cfg.provider_by_id(&ctx.provider_id) {
        Some(p) => p.clone(),
        None => {
            // Provider vanished mid-request: a candidate-local failure.
            return HeadersOutcome::Status {
                ctx,
                code: 503,
                retry_after: None,
                snippet: "provider disappeared (edited mid-request)".into(),
            };
        }
    };
    let payload = build_upstream_payload(&inbound_body, inbound, &provider, &ctx.upstream_model);
    let text = crate::tokenizer::payload_text(&payload);
    let estimated_tokens = tokio::task::spawn_blocking(move || crate::tokenizer::count(&text))
        .await
        .unwrap_or(0);
    let quota_timeout = cfg.upstream_total_timeout_secs.max(1);
    if let Err(reason) =
        acquire_provider_quota(&app, &ctx.provider_id, estimated_tokens, quota_timeout).await
    {
        return HeadersOutcome::Quota(reason);
    }
    let url = upstream_chat_url(&provider.base_url, provider.protocol());
    let t0 = std::time::Instant::now();
    match call_upstream(&app, &provider, &ctx.key_secret, &url, &payload).await {
        Err(err) => HeadersOutcome::Transport { ctx, err },
        Ok(resp) => {
            let ttfb_ms = t0.elapsed().as_millis() as u64;
            let status = resp.status();
            if status.is_success() {
                let headers = upstream_headers(&resp);
                HeadersOutcome::Accepted { ctx, headers, body: resp, ttfb_ms, proto: provider.protocol() }
            } else {
                let code = status.as_u16();
                let retry_after = resp
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .and_then(parse_retry_after);
                let snippet: String =
                    resp.text().await.unwrap_or_default().chars().take(500).collect();
                HeadersOutcome::Status { ctx, code, retry_after, snippet }
            }
        }
    }
}

/// True when a complete SSE line carries the first *generated token* of the
/// response — OpenAI `delta.reasoning_content` / `delta.content` non-empty or
/// a non-empty `delta.tool_calls`, Anthropic `delta.text` /
/// `delta.input_json_delta.partial_json` non-empty. Role/usage/stop events
/// don't count: providers return headers and queue events eagerly while the
/// prefill queue still holds the actual generation — the first *token* is
/// what tells a shallow-queue key from a deep one.
fn lines_have_token(lines: &str, proto: Protocol) -> bool {
    if !lines.contains("\"delta\"") {
        return false;
    }
    for line in lines.split_inclusive('\n') {
        let payload = match line.trim().strip_prefix("data:") {
            Some(p) => p.trim(),
            None => continue,
        };
        if payload == "[DONE]" || payload.is_empty() {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(payload) {
            // OpenAI nests the delta under choices[0]; Anthropic keeps it top-level.
            let delta = match proto {
                Protocol::OpenAi => v.pointer("/choices/0/delta"),
                Protocol::Anthropic => v.get("delta"),
            };
            if let Some(delta) = delta {
                let has_token = match proto {
                    Protocol::OpenAi => {
                        ["reasoning_content", "content"]
                            .iter()
                            .any(|f| delta.get(*f).and_then(|c| c.as_str()).map_or(false, |s| !s.is_empty()))
                            || delta
                                .get("tool_calls")
                                .and_then(|c| c.as_array())
                                .map_or(false, |a| !a.is_empty())
                    }
                    Protocol::Anthropic => {
                        delta.get("text").and_then(|c| c.as_str()).map_or(false, |s| !s.is_empty())
                            || delta
                                .get("partial_json")
                                .and_then(|c| c.as_str())
                                .map_or(false, |s| !s.is_empty())
                    }
                };
                if has_token {
                    return true;
                }
            }
        }
    }
    false
}

/// Race a hanging response for its first *generated token*. Headers come
/// back fast on every key while the provider's prefill queue decides who
/// actually talks first — first-byte racing cannot tell a shallow-queue key
/// from a deep one (observed in the field: 2s headers, then 180s to the first
/// content token), so the race runs until the first token-bearing SSE line
/// (reasoning, content, or tool-call deltas). Everything read before the win
/// is buffered and chained back in front of the rest so the success pipeline
/// sees an unbroken body.
async fn hedge_race_first_token(
    ctx: HedgeCtx,
    headers: HeaderMap,
    ttfb_ms: u64,
    proto: Protocol,
    resp: reqwest::Response,
) -> FirstTokenOutcome {
    let mut stream = resp.bytes_stream();
    let mut seen: Vec<u8> = Vec::new();
    let mut carry: Vec<u8> = Vec::new();
    loop {
        match stream.next().await {
            None => return FirstTokenOutcome::Broke { ctx, err: None },
            Some(Err(err)) => return FirstTokenOutcome::Broke { ctx, err: Some(err) },
            Some(Ok(chunk)) => {
                if chunk.is_empty() {
                    continue;
                }
                seen.extend_from_slice(&chunk);
                // Cross-chunk line assembly: a token event split across TCP
                // reads must still be recognized (the same lesson as usage
                // capture). The carry is bounded like MetricsStream's.
                carry.extend_from_slice(&chunk);
                if carry.len() > LINE_CARRY_CAP {
                    let cut = carry.len() - LINE_CARRY_CAP / 2;
                    carry.drain(..cut);
                }
                if let Some(lines) = take_complete_lines(&mut carry) {
                    if lines_have_token(&lines, proto) {
                        return FirstTokenOutcome::Won {
                            ctx,
                            headers,
                            first: axum::body::Bytes::from(seen),
                            rest: stream.boxed(),
                            ttfb_ms,
                        };
                    }
                }
            }
        }
    }
}

/// Cancel every live hedge fire/racer — the winner (or a terminal) takes the
/// request. This map is the single cancellation registry: every spawned
/// request-producing task is tracked here, so aborting closes the actual
/// upstream connection. (The deadline timers are detached sleepers whose
/// stale sends land on a closed channel and are ignored.)
fn hedge_abort_all(
    fires: &mut std::collections::HashMap<u64, (FirePhase, tokio::task::JoinHandle<()>)>,
) {
    for (_, (_, h)) in fires.drain() {
        h.abort();
    }
}

/// Grade a Broke racer (a pool entry): a key failure — record it and bench
/// the key briefly so the next round's snapshot sorts it down.
fn hedge_racer_broke(app: &Arc<App>, ctx: HedgeCtx, err: Option<reqwest::Error>) {
    app.record_key_stat(false, &ctx.key_id);
    app.record_stat(false, Some(&ctx.key_id), &ctx.provider_id, &ctx.upstream_model);
    let reason = match err {
        Some(e) => format!("hanging response broke before first byte: {e}"),
        None => "hanging response closed before first byte (empty 200 body)".into(),
    };
    app.mark_cooldown(&ctx.provider_id, &ctx.key_id, Some(5), &reason);
}

/// Grade an error status exactly like the classic walk, minus the 250ms
/// politeness gap (the hedge spec says a 429 jumps at once). Returns the
/// request-scoped error response when the failure is the request's own fault.
fn hedge_grade_status(
    app: &Arc<App>,
    ctx: &HedgeCtx,
    code: u16,
    retry_after: Option<u64>,
    snippet: &str,
    inbound: Protocol,
) -> Option<Response> {
    if should_rotate(code) {
        app.record_key_stat(false, &ctx.key_id);
        app.record_rotation(&ctx.provider_id);
        crate::rlog!(
            "[proxy] hedge rotate: provider={} key={} http={} => {}",
            ctx.provider_id,
            crate::state::mask_key(&ctx.key_secret),
            code,
            if code == 429 && is_quota_exhausted(snippet) {
                "quota cooldown"
            } else if code == 429 {
                "rate-limit cooldown"
            } else if code == 401 || code == 403 {
                "invalid (401/403)"
            } else {
                "short cooldown"
            }
        );
        if code == 429 {
            // Quota exhausted → the configured quota cooldown (an upstream
            // Retry-After wins); plain rate-limit → the full cooldown chain.
            let reason = format!("HTTP {code}: {snippet}");
            if is_quota_exhausted(snippet) {
                let cfg = app.read_config();
                let secs = retry_after.unwrap_or(cfg.quota_cooldown_secs).max(1);
                app.mark_cooldown(&ctx.provider_id, &ctx.key_id, Some(secs), &reason);
            } else {
                app.mark_rate_limited(&ctx.provider_id, &ctx.key_id, retry_after, &reason);
            }
        } else if code == 401 || code == 403 {
            let secs = app.read_config().auth_invalid_secs.max(1);
            let reason = format!("HTTP {code}: {snippet}");
            app.mark_invalid(&ctx.provider_id, &ctx.key_id, secs, &reason);
        } else {
            let reason = format!("HTTP {code}: {snippet}");
            app.mark_cooldown(&ctx.provider_id, &ctx.key_id, Some(5), &reason);
        }
        return None;
    }
    // Request-scoped 4xx: identical on every key — fail the whole request.
    app.record_stat(false, None, &ctx.provider_id, &ctx.upstream_model);
    Some(error_response_for(
        StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_GATEWAY),
        format!("upstream error: {snippet}"),
        inbound,
    ))
}

/// What the walker should do after dispatching one event.
enum Walk {
    Continue,
    Winner {
        ctx: HedgeCtx,
        headers: HeaderMap,
        first: axum::body::Bytes,
        rest: futures_util::stream::BoxStream<'static, Result<axum::body::Bytes, reqwest::Error>>,
        ttfb_ms: u64,
    },
    Terminal(Response),
}

/// Grade a transport-level failure (shared by the pointer and pool paths):
/// refund, bench briefly, count the transport budget; returns the 502 when
/// the budget is spent.
fn hedge_transport_fail(
    app: &Arc<App>,
    transport_failures: &mut u32,
    ctx: &HedgeCtx,
    err: &reqwest::Error,
    inbound: Protocol,
) -> Option<Response> {
    *transport_failures += 1;
    app.record_key_stat(false, &ctx.key_id);
    app.record_rotation(&ctx.provider_id);
    app.refund_attempt(&ctx.key_id);
    let secs = app.read_config().transport_error_cooldown_secs.max(1);
    app.mark_cooldown(
        &ctx.provider_id,
        &ctx.key_id,
        Some(secs),
        &format!("network error: {err}"),
    );
    if *transport_failures >= app.read_config().max_transport_retries {
        app.record_stat(false, Some(&ctx.key_id), &ctx.provider_id, &ctx.upstream_model);
        return Some(error_response_for(
            StatusCode::BAD_GATEWAY,
            format!(
                "upstream transport failed {} times in one request: {err}",
                *transport_failures
            ),
            inbound,
        ));
    }
    None
}

/// Dispatch one walker event against the fire registry. `cur_fire` is the
/// current round's per-shard pointer-window fire (guarded indexing: pool
/// events from earlier rounds can arrive while it is empty).
async fn hedge_dispatch(
    app: &Arc<App>,
    tx: &tokio::sync::mpsc::UnboundedSender<HedgeEv>,
    ev: HedgeEv,
    fires: &mut std::collections::HashMap<u64, (FirePhase, tokio::task::JoinHandle<()>)>,
    cur_fire: &mut [Option<u64>],
    transport_failures: &mut u32,
    inbound: Protocol,
) -> Walk {
    match ev {
        HedgeEv::Deadline { fire, shard } => {
            if let Some((FirePhase::Pointer(s), _)) = fires.get(&fire) {
                if *s == shard {
                    // Promote: the fire keeps racing in its own task; the
                    // pointer is freed to walk on and the fire now occupies a
                    // racing-pool slot.
                    if let Some(slot) = cur_fire.get_mut(shard) {
                        *slot = None;
                    }
                    if let Some((p, _)) = fires.get_mut(&fire) {
                        *p = FirePhase::PoolHeaders;
                    }
                }
            }
        }
        HedgeEv::Headers { fire, shard, outcome } => {
            let pointer_owned = matches!(fires.get(&fire), Some((FirePhase::Pointer(_), _)));
            match outcome {
                HeadersOutcome::Accepted { ctx, headers, body, ttfb_ms, proto } => {
                    // Fast 2xx (pointer window) or late 2xx (already
                    // promoted): either way it becomes a first-token racer.
                    if pointer_owned {
                        if let Some(slot) = cur_fire.get_mut(shard) {
                            *slot = None;
                        }
                    }
                    let tx2 = tx.clone();
                    let handle = tokio::spawn(async move {
                        let outcome = hedge_race_first_token(ctx, headers, ttfb_ms, proto, body).await;
                        let _ = tx2.send(HedgeEv::Raced { fire, outcome });
                    });
                    fires.insert(fire, (FirePhase::PoolRacing, handle));
                }
                HeadersOutcome::Status { ctx, code, retry_after, snippet } => {
                    fires.remove(&fire);
                    if pointer_owned {
                        if let Some(slot) = cur_fire.get_mut(shard) {
                            *slot = None;
                        }
                    }
                    if let Some(resp) =
                        hedge_grade_status(app, &ctx, code, retry_after, &snippet, inbound)
                    {
                        hedge_abort_all(fires);
                        return Walk::Terminal(resp);
                    }
                }
                HeadersOutcome::Quota(reason) => {
                    fires.remove(&fire);
                    if pointer_owned {
                        if let Some(slot) = cur_fire.get_mut(shard) { *slot = None; }
                    }
                    hedge_abort_all(fires);
                    return Walk::Terminal(error_response_for(StatusCode::GATEWAY_TIMEOUT, reason, inbound));
                }
                HeadersOutcome::Transport { ctx, err } => {
                    fires.remove(&fire);
                    if pointer_owned {
                        if let Some(slot) = cur_fire.get_mut(shard) {
                            *slot = None;
                        }
                    }
                    if let Some(resp) =
                        hedge_transport_fail(app, transport_failures, &ctx, &err, inbound)
                    {
                        hedge_abort_all(fires);
                        return Walk::Terminal(resp);
                    }
                }
            }
        }
        HedgeEv::Raced { fire, outcome } => match outcome {
            FirstTokenOutcome::Won { ctx, headers, first, rest, ttfb_ms } => {
                // Winner: cancel every other request and pointer fire.
                hedge_abort_all(fires);
                return Walk::Winner { ctx, headers, first, rest, ttfb_ms };
            }
            FirstTokenOutcome::Broke { ctx, err } => {
                fires.remove(&fire);
                hedge_racer_broke(app, ctx, err);
            }
        },
    }
    Walk::Continue
}

/// TTFT hedge walker (`strategy.mode = "ttft"`). Per round: K-sorted snapshot
/// → dealt into 2–3 shards, one pointer each; a pointer fires one row at a
/// time and waits at most `hedge_header_deadline_secs` (default 2s) for that
/// fire's response headers — a fast 429 grades (existing chain, no politeness
/// gap) and the pointer jumps to the next row at once; a fast 2xx becomes a
/// first-token racer in the racing pool; a fire still unresolved at the
/// deadline is PROMOTED into the pool (it keeps racing headers→first token in
/// its own task) and the pointer walks on immediately — slow headers and
/// slow 429s never pin a pointer again. Pool slots (promoted fires + racers,
/// ≤ `hedge_pool_cap`, default 10): the first *generated token* anywhere
/// (reasoning, content, or tool-call deltas — headers arrive fast on every
/// key, so the race must run to what the model actually says) wins and
/// everything else is cancelled; a pool entry resolving with an
/// error is kicked out and graded (K sees it next round — the snapshot is
/// per-round by design). When every pointer walks out its shard the round
/// re-sorts and deals again; pool entries survive across rounds, and a
/// previous round's racer winning mid-round is taken at once. All-cooling
/// keeps the classic zero-failure hold; a request-scoped 4xx or the
/// transport budget fails the whole request.
#[allow(clippy::too_many_arguments)]
async fn forward_hedge<F, Fut>(
    app: Arc<App>,
    inbound_body: serde_json::Value,
    inbound: Protocol,
    set: &crate::strategy::CandidateSet,
    is_stream: bool,
    est_in_tokens: u64,
    stats_model: String,
    max_hold_ms: u64,
    finish: F,
) -> Response
where
    F: FnOnce(Arc<App>, HeaderMap, UpstreamBody, String, String, String, bool, u64, u64) -> Fut,
    Fut: std::future::Future<Output = Response>,
{
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<HedgeEv>();
    // Every live fire/racer: fire id → (phase, task). The single cancellation
    // registry (abort-all on win/terminal) and the pool-occupancy source.
    let mut fires: std::collections::HashMap<u64, (FirePhase, tokio::task::JoinHandle<()>)> =
        std::collections::HashMap::new();
    let mut next_fire: u64 = 0;
    let mut held_ms = 0u64;
    let mut transport_failures = 0u32;

    'rounds: loop {
        let rows = app.ttft_snapshot(set);
        let fireable: Vec<crate::strategy::Row> =
            rows.iter().filter(|r| r.valid && r.non_cooled).cloned().collect();
        // Round-local snapshot of the hedge settings (mid-request edits are
        // an edge case, same policy as the sort stack).
        let (pool_cap, deadline_secs) = {
            let c = app.read_config();
            (c.hedge_pool_cap.max(1) as usize, c.hedge_header_deadline_secs.max(1))
        };

        if fireable.is_empty() {
            // Nothing new to fire. Pool entries can still win — wait for one
            // event, then re-snapshot (an entry resolving frees nothing to
            // fire, but cooldowns may have expired meanwhile).
            if hedge_pool_count(&fires) > 0 {
                if let Some(ev) = rx.recv().await {
                    match hedge_dispatch(&app, &tx, ev, &mut fires, &mut [], &mut transport_failures, inbound).await {
                        Walk::Winner { ctx, headers, first, rest, ttfb_ms } => {
                            app.clear_error(&ctx.key_id);
                            // Hedge mode's outcome line (bug-ledger 九-8): fires themselves stay
                            // unlogged (the pool is bounded and every loser is already graded with
                            // its own [key] line), but the winner — and the fact that it WAS a
                            // hedge win — must be visible in the record.
                            crate::rlog!(
                                "[hedge] winner: provider={} key={} model={} ttfb={}ms",
                                ctx.provider_id,
                                mask_key(&ctx.key_id),
                                ctx.upstream_model,
                                ttfb_ms
                            );
                            return finish(
                                app,
                                headers,
                                UpstreamBody::Chained { first, rest },
                                ctx.provider_id,
                                ctx.key_id,
                                ctx.upstream_model,
                                is_stream,
                                est_in_tokens,
                                ttfb_ms,
                            )
                            .await;
                        }
                        Walk::Terminal(resp) => return resp,
                        Walk::Continue => {}
                    }
                }
                continue 'rounds;
            }
            // No pool entries and nothing fireable → the §6 terminals.
            if rows.iter().any(|r| r.valid) {
                // AllCooling: hold until the soonest valid key recovers.
                let retry_after =
                    rows.iter().filter(|r| r.valid).map(|r| r.remaining_secs).min().unwrap_or(0);
                if retry_after > 0 && held_ms.saturating_add(retry_after * 1000) <= max_hold_ms {
                    let wait_ms = retry_after.saturating_mul(1000).saturating_add(500);
                    tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                    held_ms += wait_ms;
                    continue 'rounds;
                }
                app.record_stat(false, None, "unknown", &stats_model);
                return error_response_with_retry(
                    StatusCode::TOO_MANY_REQUESTS,
                    "all candidate keys are rate-limited (cooling down)".into(),
                    inbound,
                    Some(retry_after).filter(|s| *s > 0),
                );
            }
            if !rows.is_empty() {
                // NoValid: invalid keys don't recover by waiting.
                app.record_stat(false, None, "unknown", &stats_model);
                return error_response_with_retry(
                    StatusCode::TOO_MANY_REQUESTS,
                    "all candidate keys are invalid (auth-failed)".into(),
                    inbound,
                    None,
                );
            }
            app.record_stat(false, None, "unknown", &stats_model);
            return error_response_with_retry(
                StatusCode::TOO_MANY_REQUESTS,
                "no candidate keys available".into(),
                inbound,
                None,
            );
        }

        let shards = crate::strategy::hedge_deal(fireable);
        let mut ptr: Vec<usize> = vec![0; shards.len()];
        // Per-shard pointer-window fire (round-local; freed on fast
        // resolution or on the deadline promotion).
        let mut cur_fire: Vec<Option<u64>> = vec![None; shards.len()];

        loop {
            // Fire everything fireable: at most one pointer-window fire per
            // shard (the pointer walks sequentially — a fast 429 jumps at
            // once), paused entirely while the racing pool is at its cap.
            for s in 0..shards.len() {
                if cur_fire[s].is_some() || hedge_pool_count(&fires) >= pool_cap {
                    continue;
                }
                if ptr[s] < shards[s].len() {
                    let row = shards[s][ptr[s]].clone();
                    ptr[s] += 1;
                    app.note_fired(&row.api_key_id);
                    let ctx = HedgeCtx {
                        provider_id: row.provider_id.clone(),
                        key_id: row.api_key_id.clone(),
                        key_secret: row.key_secret.clone(),
                        upstream_model: row.upstream_model.clone(),
                    };
                    let fire = next_fire;
                    next_fire += 1;
                    cur_fire[s] = Some(fire);
                    let shard = s;
                    let app2 = app.clone();
                    let body2 = inbound_body.clone();
                    let tx2 = tx.clone();
                    let handle = tokio::spawn(async move {
                        let outcome = hedge_fire(app2, body2, inbound, ctx).await;
                        let _ = tx2.send(HedgeEv::Headers { fire, shard, outcome });
                    });
                    fires.insert(fire, (FirePhase::Pointer(shard), handle));
                    // The pointer's header deadline: a detached timer. A
                    // stale tick (the fire resolved fast) is ignored by the
                    // phase check in dispatch.
                    let tx3 = tx.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_secs(deadline_secs)).await;
                        let _ = tx3.send(HedgeEv::Deadline { fire, shard });
                    });
                }
            }

            // Round exhausted: every pointer walked out its shard and no
            // pointer-window fire is left (each resolves or promotes within
            // its deadline) → re-snapshot (K data moved: 429s and failures
            // landed) and deal a new round. Pool entries persist across rounds.
            if (0..shards.len()).all(|s| ptr[s] >= shards[s].len() && cur_fire[s].is_none()) {
                continue 'rounds;
            }

            let ev = match rx.recv().await {
                Some(e) => e,
                None => continue 'rounds, // all senders dropped: nothing racing
            };
            match hedge_dispatch(&app, &tx, ev, &mut fires, &mut cur_fire, &mut transport_failures, inbound).await {
                Walk::Winner { ctx, headers, first, rest, ttfb_ms } => {
                    app.clear_error(&ctx.key_id);
                    // Hedge mode's outcome line (bug-ledger 九-8): fires themselves stay
                    // unlogged (the pool is bounded and every loser is already graded with
                    // its own [key] line), but the winner — and the fact that it WAS a
                    // hedge win — must be visible in the record.
                    crate::rlog!(
                        "[hedge] winner: provider={} key={} model={} ttfb={}ms",
                        ctx.provider_id,
                        mask_key(&ctx.key_id),
                        ctx.upstream_model,
                        ttfb_ms
                    );
                    return finish(
                        app,
                        headers,
                        UpstreamBody::Chained { first, rest },
                        ctx.provider_id,
                        ctx.key_id,
                        ctx.upstream_model,
                        is_stream,
                        est_in_tokens,
                        ttfb_ms,
                    )
                    .await;
                }
                Walk::Terminal(resp) => return resp,
                Walk::Continue => {}
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Success rendering — OpenAI client
// ---------------------------------------------------------------------------

fn finish_openai(
    app: Arc<App>,
    headers: HeaderMap,
    body: UpstreamBody,
    provider_id: String,
    key_id: String,
    client_model: String,
    is_stream: bool,
    est_in: u64,
    ttfb_ms: u64,
) -> impl std::future::Future<Output = Response> {
    finish_generic(
        app,
        headers,
        body,
        provider_id,
        key_id,
        client_model,
        is_stream,
        /*client_is_anthropic*/ false,
        est_in,
        ttfb_ms,
    )
}

// ---------------------------------------------------------------------------
// Success rendering — Anthropic client
// ---------------------------------------------------------------------------

fn finish_anthropic(
    app: Arc<App>,
    headers: HeaderMap,
    body: UpstreamBody,
    provider_id: String,
    key_id: String,
    client_model: String,
    is_stream: bool,
    est_in: u64,
    ttfb_ms: u64,
) -> impl std::future::Future<Output = Response> {
    finish_generic(
        app,
        headers,
        body,
        provider_id,
        key_id,
        client_model,
        is_stream,
        /*client_is_anthropic*/ true,
        est_in,
        ttfb_ms,
    )
}

/// Shared success path: forward headers, then either buffer (non-streaming,
/// translating if protocols differ) or stream (translating SSE chunk-by-chunk if
/// protocols differ). Stats and mid-stream interruption handling live here.
fn finish_generic(
    app: Arc<App>,
    headers: HeaderMap,
    body: UpstreamBody,
    provider_id: String,
    key_id: String,
    client_model: String,
    client_wants_stream: bool,
    client_is_anthropic: bool,
    est_in: u64,
    ttfb_ms: u64,
) -> impl std::future::Future<Output = Response> {
    async move {
        // Headers come from the caller (classic: read off the response; hedge:
        // captured at accept time) — the client must receive them regardless of
        // how the body ends.
        let mut headers = headers;
        // Body-clock for the buffered path's [req] summary (bug-ledger 九-8):
        // total = ttfb + time spent buffering the body.
        let t_body = std::time::Instant::now();

        // --- non-streaming: buffer fully so upstream deaths before completion count as
        // a fail (and never deliver a truncated body as a success).
        if !client_wants_stream {
            match body.into_bytes().await {
                Ok(bytes) => {
                    let parsed: Result<serde_json::Value, _> = serde_json::from_slice(&bytes);
                    let ok = parsed.as_ref().map(|v| v.get("error").is_none()).unwrap_or(true);
                    app.record_stat(ok, Some(&key_id), &provider_id, &client_model);
                    if !ok {
                        // Some providers return HTTP 200 with an auth-failure error body
                        // instead of a proper 401 status. Detect and quarantine the key.
                        let err_text = parsed.as_ref().ok().and_then(|v| {
                            let e = v.get("error")?;
                            Some(serde_json::to_string(e).unwrap_or_default().to_lowercase())
                        }).unwrap_or_default();
                        if err_text.contains("invalid_api_key") || err_text.contains("invalid api key")
                            || err_text.contains("authentication") || err_text.contains("unauthorized")
                            || err_text.contains("\"401\"") || err_text.contains("api key not")
                            || err_text.contains("permission_denied")
                        {
                            // Same policy as a real 401: bench as 异常 for the
                            // configured auth_invalid_secs.
                            let secs = app.read_config().auth_invalid_secs.max(1);
                            app.mark_invalid(&provider_id, &key_id, secs,
                                &format!("upstream 200 with auth error: {}", err_text.chars().take(200).collect::<String>()));
                        }
                        return error_response_for(
                            StatusCode::BAD_GATEWAY,
                            "upstream returned an error body".into(),
                            if client_is_anthropic { Protocol::Anthropic } else { Protocol::OpenAi },
                        );
                    }
                    let inbound = if client_is_anthropic { Protocol::Anthropic } else { Protocol::OpenAi };
                    let body = match parsed {
                        Ok(v) => v,
                        Err(_) => return error_response_for(
                            StatusCode::BAD_GATEWAY,
                            "upstream returned non-JSON body".into(),
                            inbound,
                        ),
                    };
                    // Strategy §2.2 `tpm` source: count tokens from the upstream's
                    // reported `usage` (actual), falling back to a rough body estimate
                    // when absent (decision 鈶燗). Non-stream contributes to tpm only;
                    // tftt/tps are streaming-only (0 here, wired next chunk).
                    let (total, how) = {
                        let up = upstream_proto_of(&app, &provider_id);
                        let (total, how) = match protocol::extract_usage_tokens(&body, up) {
                            Some((i, o)) => (i + o, "upstream usage".to_string()),
                            // No usage body: count both sides with the real BPE
                            // tokenizer (never record 0 for a served request).
                            None => {
                                let out = crate::tokenizer::count(&crate::tokenizer::response_text(&body));
                                (est_in + out, format!("counted locally: in~{} out~{}", est_in, out))
                            }
                        };
                        app.record_token_count(&key_id, total);
                        app.record_tokens(total, Some(&key_id), &provider_id, &client_model);
                        (total, how)
                    };
                    // Buffered requests never pass through MetricsStream, so the
                    // per-request summary used to be streaming-only — buffered
                    // successes were invisible in the log (bug-ledger 九-8). Same
                    // summary shape as the streaming path.
                    crate::rlog!(
                        "[req] model={} key={} ttfb={}ms total={}ms bytes={} tokens={} ({})",
                        client_model,
                        mask_key(&key_id),
                        ttfb_ms,
                        ttfb_ms + t_body.elapsed().as_millis() as u64,
                        bytes.len(),
                        total,
                        how
                    );
                    // Translate only when the upstream protocol differs from the client's.
                    // The upstream response is in the *upstream's* format; the client
                    // needs it in *its* format.
                    let out = match (inbound, upstream_proto_of(&app, &provider_id)) {
                        (Protocol::Anthropic, Protocol::OpenAi) => {
                            // OpenAI-shaped upstream response -> Anthropic client.
                            let model = body.get("model").and_then(|m| m.as_str()).unwrap_or("gateway").to_string();
                            protocol::openai_to_anthropic_response(&body, &model)
                        }
                        (Protocol::OpenAi, Protocol::Anthropic) => {
                            // Anthropic-shaped upstream response -> OpenAI client.
                            let model = body.get("model").and_then(|m| m.as_str()).unwrap_or("gateway").to_string();
                            protocol::anthropic_to_openai_response(&body, &model)
                        }
                        _ => body,
                    };
                    let mut response = Response::new(Body::from(serde_json::to_vec(&out).unwrap_or_default()));
                    headers.insert(
                        axum::http::header::CONTENT_TYPE,
                        axum::http::HeaderValue::from_static("application/json"),
                    );
                    *response.headers_mut() = headers;
                    *response.status_mut() = StatusCode::OK;
                    return response;
                }
                Err(e) => {
                    // Connection dropped before the client saw anything: counted as a
                    // failed request.
                    app.record_stat(false, Some(&key_id), &provider_id, &client_model);
                    return error_response_for(
                        StatusCode::BAD_GATEWAY,
                        format!("upstream connection failed mid-body: {e}"),
                        if client_is_anthropic { Protocol::Anthropic } else { Protocol::OpenAi },
                    );
                }
            }
        }

        // --- streaming: forward chunks as they arrive. Success is counted up-front
        // (the key served the request); a mid-stream interruption after bytes were
        // sent to the client cannot be retried, so we append an error event in the
        // client's protocol and end the stream cleanly.
        app.record_stat(true, Some(&key_id), &provider_id, &client_model);

        let up_proto = upstream_proto_of(&app, &provider_id);
        let needs_translation = client_is_anthropic != (up_proto == Protocol::Anthropic);
        if !needs_translation {
            // Same protocol both sides: raw byte passthrough (the old fast path),
            // wrapped in MetricsStream so tftt / usage / tps are still measured.
            let upstream = MetricsStream::new(body.into_stream(), app.clone(), key_id.clone(), provider_id.clone(), client_model.clone(), up_proto, est_in, ttfb_ms);
            let stream = upstream.map(move |r| match r {
                Ok(chunk) => Ok::<_, std::io::Error>(chunk),
                Err(e) => Ok(openai_stream_error_chunk(&e).into_bytes().into()),
            });
            let mut response = Response::new(Body::from_stream(stream));
            *response.headers_mut() = headers;
            *response.status_mut() = StatusCode::OK;
            return response;
        }

        if client_is_anthropic {
            // OpenAI upstream -> Anthropic client: synthesize Anthropic SSE events.
            let model = app.read_config()
                .provider_by_id(&provider_id)
                .map(|_| "gateway".to_string())
                .unwrap_or_else(|| "gateway".to_string());
            let mut state = OpenAiToAnthropicStream::new(model);
            // Cross-chunk line carry for the translator (see translate_openai_chunk).
            let mut buffer: Vec<u8> = Vec::new();
            let upstream = MetricsStream::new(body.into_stream(), app.clone(), key_id.clone(), provider_id.clone(), client_model.clone(), up_proto, est_in, ttfb_ms);
            let stream = upstream
                .map(move |r| -> Result<axum::body::Bytes, std::io::Error> {
                    match r {
                        Ok(chunk) => Ok(translate_openai_chunk(&mut state, &mut buffer, &chunk).into_bytes().into()),
                        Err(e) => Ok(openai_stream_error_chunk(&e).into_bytes().into()),
                    }
                });
            let mut response = Response::new(Body::from_stream(stream));
            headers.insert(
                axum::http::header::CONTENT_TYPE,
                axum::http::HeaderValue::from_static("text/event-stream"),
            );
            *response.headers_mut() = headers;
            *response.status_mut() = StatusCode::OK;
            return response;
        }

        // Anthropic upstream -> OpenAI client: parse Anthropic SSE events, emit chunks.
        let mut state = AnthropicToOpenAiStream::new();
        let mut buffer: Vec<u8> = Vec::new();
        let upstream = MetricsStream::new(body.into_stream(), app.clone(), key_id.clone(), provider_id.clone(), client_model.clone(), up_proto, est_in, ttfb_ms);
        let stream = upstream.map(move |r| -> Result<axum::body::Bytes, std::io::Error> {
            match r {
                Ok(chunk) => Ok(translate_anthropic_chunk(&mut state, &mut buffer, &chunk).into_bytes().into()),
                Err(e) => Ok(openai_stream_error_chunk(&e).into_bytes().into()),
            }
        });
        headers.insert(
            axum::http::header::CONTENT_TYPE,
            axum::http::HeaderValue::from_static("text/event-stream"),
        );
        let mut response = Response::new(Body::from_stream(stream));
        *response.headers_mut() = headers;
        *response.status_mut() = StatusCode::OK;
        response
    }
}

// ---------------------------------------------------------------------------
// Streaming metrics: a transparent wrapper over the upstream bytes stream.
// Records time-to-first-token (spec §2.2 `avg_tftt`, decision 鈶), scans for the
// upstream's `usage` chunk (decision 鈶燗), and at stream end records token count
// (`tpm`) + generation rate (`tps`). Wraps the raw upstream so the translation
// state machines need no changes.
// ---------------------------------------------------------------------------

/// Cap for the cross-chunk line buffer. SSE lines are tiny; a runaway buffer
/// would mean the upstream never emits newlines (broken stream) — drop old bytes.
const LINE_CARRY_CAP: usize = 64 * 1024;

/// Take the complete-line prefix out of a cross-chunk byte buffer, leaving the
/// trailing partial line in place. Returns `None` when the buffer holds no
/// newline yet (the caller keeps waiting).
///
/// This is what makes usage capture robust: an SSE `data:` line split across two
/// TCP reads used to be parsed twice and never succeed, so the request recorded
/// `success` with 0 tokens (observed in production: ~40% of streams).
fn take_complete_lines(buf: &mut Vec<u8>) -> Option<String> {
    let nl = buf.iter().rposition(|b| *b == b'\n')?;
    let tail = buf.split_off(nl + 1);
    let complete = std::mem::replace(buf, tail);
    // Non-UTF8 bytes only ever come from a multi-byte char split by the *next*
    // read, which cannot happen inside a complete line.
    Some(String::from_utf8_lossy(&complete).into_owned())
}

/// Scan complete SSE lines for usage counts (partial per event: Anthropic splits
/// input across `message_start` and output across `message_delta`).
fn scan_usage_lines(text: &str, proto: Protocol) -> (Option<u64>, Option<u64>) {
    if !text.contains("\"usage\"") {
        return (None, None); // pre-filter: most lines carry no usage
    }
    for line in text.split_inclusive('\n') {
        let payload = match line.trim().strip_prefix("data:") {
            Some(p) => p.trim(),
            None => continue,
        };
        if payload == "[DONE]" || payload.is_empty() {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(payload) {
            let u = protocol::extract_usage_partial(&v, proto);
            if u.0.is_some() || u.1.is_some() {
                return u;
            }
        }
    }
    (None, None)
}

/// True when complete SSE lines carry the first piece of *generated content* —
/// OpenAI `choices[0].delta.content` (non-empty) or Anthropic `delta.text`.
/// Role/usage/stop chunks carry no text, so they don't start the TFTT clock.
/// Append the assistant text carried by complete SSE lines (content, reasoning,
/// tool-call arguments) — the material the no-usage fallback counter counts.
fn accumulate_delta_text(lines: &str, proto: Protocol, out: &mut String) {
    if !lines.contains("content") && !lines.contains("\"text\"") && !lines.contains("\"arguments\"") {
        return; // pre-filter: most lines carry no assistant text
    }
    for line in lines.split_inclusive('\n') {
        let payload = match line.trim().strip_prefix("data:") {
            Some(p) => p.trim(),
            None => continue,
        };
        if payload == "[DONE]" || payload.is_empty() {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(payload) {
            crate::tokenizer::append_delta_text(&v, proto, out);
        }
    }
}
fn lines_have_content(text: &str, proto: Protocol) -> bool {
    if !text.contains("content") && !text.contains("\"text\"") {
        return false; // pre-filter: role/usage/stop chunks carry neither
    }
    for line in text.split_inclusive('\n') {
        let payload = match line.trim().strip_prefix("data:") {
            Some(p) => p.trim(),
            None => continue,
        };
        if payload == "[DONE]" || payload.is_empty() {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(payload) {
            let has = match proto {
                Protocol::OpenAi => v
                    .pointer("/choices/0/delta/content")
                    .and_then(|c| c.as_str())
                    .map_or(false, |s| !s.is_empty()),
                Protocol::Anthropic => v
                    .pointer("/delta/text")
                    .and_then(|c| c.as_str())
                    .map_or(false, |s| !s.is_empty()),
            };
            if has {
                return true;
            }
        }
    }
    false
}

/// Trim the forward-tail buffer to roughly `keep` bytes, cutting only at a
/// character boundary — a raw byte-offset cut lands inside a multi-byte
/// UTF-8 character with CJK content and `String::drain` panics, which killed
/// whole Chinese streams mid-flight in the field (the client saw
/// `terminated`). Backing off to the boundary may keep a few bytes over
/// `keep`; the buffer is diagnostic, not a hard budget.
fn trim_tail(tail: &mut String, keep: usize) {
    if tail.len() > keep {
        let mut cut = tail.len() - keep;
        while cut > 0 && !tail.is_char_boundary(cut) {
            cut -= 1; // back off to the nearest character boundary
        }
        tail.drain(..cut);
    }
}

/// Transparent wrapper over an upstream `bytes_stream()`: yields each item
/// unchanged while recording tftt (first chunk), scanning for usage, and on
/// stream end recording token count + tps. The downstream `.map()` (translation
/// or passthrough error-map) runs unchanged on the wrapper's output.
struct MetricsStream<S> {
    inner: S,
    app: std::sync::Arc<App>,
    key_id: String,
    provider_id: String,
    model: String,
    start: std::time::Instant,
    first: bool,
    /// Merged partial usage: Anthropic splits input (message_start) and output
    /// (message_delta) across events; OpenAI's include_usage chunk has both.
    usage_in: Option<u64>,
    usage_out: Option<u64>,
    /// Cross-chunk line buffer: an SSE event that straddles two TCP reads is
    /// assembled here before parsing (without it, ~40% of real streams lost the
    /// usage event and recorded 0 tokens).
    carry: Vec<u8>,
    /// Estimated prompt tokens (real BPE tokenizer over the request payload).
    /// Used only when the upstream never reports `usage`.
    est_in: u64,
    /// Time from sending the upstream request to receiving its response headers.
    /// A huge value means the provider queued us (their side is the bottleneck).
    ttfb_ms: u64,
    /// Bytes streamed so far, for the per-request summary line.
    bytes: u64,
    /// True once tokens were recorded; a stream dropped earlier means the client
    /// disconnected (or the gateway was shut down) before the request finished —
    /// logged in Drop so it isn't silently invisible.
    recorded: bool,
    /// Time to the first *content* delta (0 = never arrived). Split from ttfb so
    /// the log can tell "upstream queued before headers" from "upstream accepted
    /// then stalled the body".
    tftt_ms: u64,
    /// Time of the LAST token-bearing delta (reasoning/content/tool-args, any
    /// protocol; 0 = none arrived). With this the [req] line can tell an
    /// invisible-token tail (tlast ≈ total: the model was still emitting
    /// reasoning/arguments the UI doesn't render) from a real post-token hang
    /// (total ≫ tlast: nothing arrived for seconds after the last token).
    last_tok_ms: u64,
    /// Last ~600 bytes we forwarded, for diagnosing client disconnects.
    tail: String,
    /// Assistant text seen so far (content + reasoning + tool args), for the
    /// same fallback: counted with the BPE tokenizer at stream end.
    text: String,
    proto: Protocol,
}

impl<S> MetricsStream<S>
where
    S: futures_util::Stream<Item = Result<axum::body::Bytes, reqwest::Error>> + Unpin,
{
    fn new(inner: S, app: std::sync::Arc<App>, key_id: String, provider_id: String, model: String, proto: Protocol, est_in: u64, ttfb_ms: u64) -> Self {
        Self {
            inner,
            app,
            key_id,
            provider_id,
            model,
            start: std::time::Instant::now(),
            first: true,
            usage_in: None,
            usage_out: None,
            carry: Vec::new(),
            est_in,
            ttfb_ms,
            bytes: 0,
            recorded: false,
            tftt_ms: 0,
            last_tok_ms: 0,
            tail: String::new(),
            text: String::new(),
            proto,
        }
    }
}

impl<S> futures_util::Stream for MetricsStream<S>
where
    S: futures_util::Stream<Item = Result<axum::body::Bytes, reqwest::Error>> + Unpin + Send,
    Self: Unpin,
{
    type Item = Result<axum::body::Bytes, reqwest::Error>;

    fn poll_next(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        use std::task::Poll;
        let this = self.get_mut(); // safe: Self: Unpin
        match this.inner.poll_next_unpin(cx) {
            Poll::Ready(Some(Ok(chunk))) => {
                // Assemble complete SSE lines across chunk boundaries before
                // parsing: the upstream's final usage event is frequently split
                // by TCP, and a per-chunk parser silently drops it (the request
                // then counted as success with 0 tokens — ~40% in production).
                this.carry.extend_from_slice(&chunk);
                this.bytes += chunk.len() as u64;
                // Bounded tail of what we forwarded — the disconnect diagnosis
                // needs the last bytes the client actually received.
                this.tail.push_str(&String::from_utf8_lossy(&chunk));
                trim_tail(&mut this.tail, 600);
                if this.carry.len() > LINE_CARRY_CAP {
                    // No newline in 64KB: broken stream. Keep the tail only.
                    let cut = this.carry.len() - LINE_CARRY_CAP / 2;
                    this.carry.drain(..cut);
                }
                if let Some(lines) = take_complete_lines(&mut this.carry) {
                    // TFTT = time to the first *generated content* token, not the
                    // first chunk — role/usage/stop chunks carry no text and would
                    // read ~0. Wait for the first line with actual text.
                    if this.first && lines_have_content(&lines, this.proto) {
                        this.first = false;
                        let ms = this.start.elapsed().as_millis() as u32;
                        this.tftt_ms = ms as u64;
                        this.app.record_tftt(&this.key_id, ms);
                        this.app.record_model_tftt(&this.model, ms);
                    }
                    // tlast = the LAST generated token (reasoning, content, or
                    // tool arguments) — the end-of-stream gap diagnostic.
                    if lines_have_token(&lines, this.proto) {
                        this.last_tok_ms = this.start.elapsed().as_millis() as u64;
                    }
                    let (ui, uo) = scan_usage_lines(&lines, this.proto);
                    if ui.is_some() {
                        this.usage_in = ui;
                    }
                    if uo.is_some() {
                        this.usage_out = uo;
                    }
                    // Collect assistant text for the no-usage fallback count.
                    accumulate_delta_text(&lines, this.proto, &mut this.text);
                }
                Poll::Ready(Some(Ok(chunk)))
            }
            Poll::Ready(Some(Err(e))) => Poll::Ready(Some(Err(e))),
            Poll::Ready(None) => {
                // Flush any final event that arrived without a trailing newline.
                if !this.carry.is_empty() {
                    let tail = String::from_utf8_lossy(&this.carry).into_owned();
                    this.carry.clear();
                    let (ui, uo) = scan_usage_lines(&tail, this.proto);
                    if ui.is_some() {
                        this.usage_in = ui;
                    }
                    if uo.is_some() {
                        this.usage_out = uo;
                    }
                    accumulate_delta_text(&tail, this.proto, &mut this.text);
                }
                // Stream ended: record token count (tpm) + generation rate (tps).
                let total_ms = this.start.elapsed().as_millis() as u64;
                if this.usage_in.is_some() || this.usage_out.is_some() {
                    let i = this.usage_in.take().unwrap_or(0);
                    let o = this.usage_out.take().unwrap_or(0);
                    let total = i + o;
                    this.app.record_token_count(&this.key_id, total);
                    this.app.record_tokens(total, Some(&this.key_id), &this.provider_id, &this.model);
                    let dur = this.start.elapsed().as_secs_f32();
                    if dur > 0.0 && o > 0 {
                        let tps = o as f32 / dur;
                        this.app.record_tps(&this.key_id, tps);
                        this.app.record_model_tps(&this.model, tps);
                    }
                    this.recorded = true;
                    crate::rlog!(
                        "[req] model={} key={} ttfb={}ms tftt={}ms tlast={}ms total={}ms bytes={} tokens={} (upstream usage)",
                        this.model,
                        crate::state::mask_key(&this.key_id),
                        this.ttfb_ms,
                        this.tftt_ms,
                        this.last_tok_ms,
                        total_ms,
                        this.bytes,
                        total
                    );
                } else {
                    // No usage from the upstream: count both sides ourselves with
                    // the real BPE tokenizer instead of recording 0 (which made
                    // the console look frozen while requests were succeeding).
                    let out_est = crate::tokenizer::count(&this.text);
                    let total = this.est_in + out_est;
                    if total > 0 {
                        this.app.record_token_count(&this.key_id, total);
                        this.app.record_tokens(total, Some(&this.key_id), &this.provider_id, &this.model);
                        this.app.record_tps(&this.key_id, (out_est as f32)
                            / this.start.elapsed().as_secs_f32().max(0.001));
                    }
                    crate::rlog!(
                        "[req] model={} key={} ttfb={}ms tftt={}ms tlast={}ms total={}ms bytes={} tokens={} (counted locally: in~{} out~{})",
                        this.model,
                        crate::state::mask_key(&this.key_id),
                        this.ttfb_ms,
                        this.tftt_ms,
                        this.last_tok_ms,
                        total_ms,
                        this.bytes,
                        total,
                        this.est_in,
                        out_est
                    );
                    this.recorded = true;
                }
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl<S> Drop for MetricsStream<S> {
    fn drop(&mut self) {
        // A stream dropped before its final poll never reaches the recording
        // branch — and that is the NORMAL end for a well-behaved client: it reads
        // `data: [DONE]` and closes at once, so hyper drops the body before we can
        // poll `None`. Two things must happen here:
        //  1. Record the count. If the upstream's usage event was already seen —
        //     it normally is, it precedes [DONE] — USE IT, it is exact. Only fall
        //     back to the BPE tokenizer when no usage ever arrived.
        //  2. Log the tail so a real client abort can be told apart from this race.
        if self.recorded {
            return;
        }
        let (total, how) = match (self.usage_in, self.usage_out) {
            (None, None) => {
                let out_est = crate::tokenizer::count(&self.text);
                (
                    self.est_in + out_est,
                    format!("counted locally: in~{} out~{}", self.est_in, out_est),
                )
            }
            (i, o) => (
                i.unwrap_or(0) + o.unwrap_or(0),
                "upstream usage".to_string(),
            ),
        };
        if total > 0 {
            self.app.record_token_count(&self.key_id, total);
            self.app.record_tokens(total, Some(&self.key_id), &self.provider_id, &self.model);
            self.recorded = true;
        }
        let tail: String = self
            .tail
            .replace(['\r', '\n'], " ")
            .chars()
            .rev()
            .take(160)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        crate::rlog!(
            "[req] model={} key={} ttfb={}ms tlast={}ms closed after {}ms ({} bytes) tokens={} ({}) tail={:?}",
            self.model,
            crate::state::mask_key(&self.key_id),
            self.ttfb_ms,
            self.last_tok_ms,
            self.start.elapsed().as_millis(),
            self.bytes,
            total,
            how,
            tail
        );
    }
}

/// The upstream protocol as recorded in the current config (read live because the
/// user may have edited the provider while a request is in flight).
fn upstream_proto_of(app: &App, provider_id: &str) -> Protocol {    app.read_config()
        .provider_by_id(provider_id)
        .map(|p| p.protocol())
        .unwrap_or(Protocol::OpenAi)
}

/// Mid-stream failure chunk for OpenAI clients.
fn openai_stream_error_chunk(e: &reqwest::Error) -> String {
    format!(
        "data: {}\n\ndata: [DONE]\n\n",
        serde_json::json!({
            "error": {
                "message": format!("stream interrupted before finish_reason: {e}"),
                "type": "gateway_error",
                "code": 502,
            }
        })
    )
}

/// Feed one raw OpenAI SSE byte chunk through the translator, returning the
/// Anthropic SSE bytes to forward. A `data:` line split across two TCP reads
/// (or a multi-byte UTF-8 character split at the same boundary) is assembled
/// in `buffer` before parsing — the per-chunk lossy parse that used to be
/// here silently dropped every partial trailing line (losing generated text
/// mid-stream with no error) and mangled split characters into U+FFFD. This
/// is BUG-03's translation-path twin (bug-ledger 九-2), fixed with the same
/// complete-line assembly MetricsStream uses.
fn translate_openai_chunk(
    state: &mut OpenAiToAnthropicStream,
    buffer: &mut Vec<u8>,
    chunk: &[u8],
) -> String {
    buffer.extend_from_slice(chunk);
    let mut out = String::new();
    if buffer.len() > LINE_CARRY_CAP {
        // No newline in 64KB: broken stream. Keep the tail only (the same cap
        // MetricsStream applies to its carry).
        let cut = buffer.len() - LINE_CARRY_CAP / 2;
        buffer.drain(..cut);
    }
    if let Some(lines) = take_complete_lines(buffer) {
        for line in lines.split_inclusive('\n') {
            let line = line.trim();
            let payload = match line.strip_prefix("data:") {
                Some(p) => p.trim(),
                None => continue,
            };
            if payload == "[DONE]" {
                for e in state.feed(None) {
                    out.push_str(&e);
                }
                continue;
            }
            if payload.is_empty() {
                continue;
            }
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(payload) {
                for e in state.feed(Some(&v)) {
                    out.push_str(&e);
                }
            }
        }
    }
    out
}

/// Feed one raw Anthropic SSE byte chunk through the translator, returning the
/// OpenAI SSE bytes to forward. SSE events can span chunk boundaries, so a
/// carry-over buffer holds partial events until their terminating blank line.
fn translate_anthropic_chunk(
    state: &mut AnthropicToOpenAiStream,
    buffer: &mut Vec<u8>,
    chunk: &[u8],
) -> String {
    buffer.extend_from_slice(chunk);
    let mut out = String::new();
    // SSE events are separated by a blank line; process every complete one.
    while let Some(pos) = find_event_end(buffer) {
        let raw: Vec<u8> = buffer.drain(..pos).collect();
        let text = String::from_utf8_lossy(&raw);
        let mut event_name = String::from("message");
        let mut data = String::new();
        for line in text.lines() {
            if let Some(name) = line.strip_prefix("event: ") {
                event_name = name.trim().to_string();
            } else if let Some(d) = line.strip_prefix("data: ") {
                data.push_str(d);
            }
        }
        if data.is_empty() {
            continue;
        }
        match serde_json::from_str::<serde_json::Value>(&data) {
            Ok(v) => {
                for c in state.feed(&event_name, &v) {
                    out.push_str(&c);
                }
            }
            Err(_) => {} // keep-alive comments / partial JSON: skip
        }
    }
    out
}

/// Index just past the double-newline terminating a complete SSE event.
fn find_event_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
        .or_else(|| buf.windows(2).position(|w| w == b"\n\n").map(|p| p + 2))
}

/// GET /v1/models — serves the managed model catalog per provider (`provider/model`),
/// plus aliases. Providers with no managed models (unmanaged) contribute nothing.
pub async fn list_models(
    State(app): State<Arc<App>>,
) -> Response {
    let cfg = app.read_config();

    let mut out: Vec<serde_json::Value> = Vec::new();
    for p in &cfg.providers {
        for m in &p.models {
            if !m.enabled {
                continue;
            }
            out.push(serde_json::json!({
                "id": format!("{}/{}", p.name, m.id),
                "object": "model",
                "owned_by": p.name,
                "provider_id": p.id,
                "upstream_id": m.id,
                "supports_images": m.supports_images,
            }));
        }
        for (alias, target) in &p.aliases {
            if !p.model_allowed(target) {
                continue; // alias pointing to a missing/disabled model is not advertised
            }
            out.push(serde_json::json!({
                "id": alias,
                "object": "model",
                "owned_by": p.name,
                "provider_id": p.id,
                "upstream_id": target,
                "alias": true,
            }));
        }
    }

    (
        StatusCode::OK,
        axum::Json(serde_json::json!({ "object": "list", "data": out, "created": now_ms() / 1000 })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::{is_quota_exhausted, lines_have_content, lines_have_token, scan_usage_lines, take_complete_lines, trim_tail};
    use crate::protocol::Protocol;

    #[tokio::test]
    async fn responses_stream_translates_split_crlf_chat_events() {
        let first = axum::body::Bytes::from_static(b"data: {\"id\":\"chat_1\",\"created\":7,\"model\":\"gpt-x\",\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\r\n\r");
        let second = axum::body::Bytes::from_static(b"\ndata: [DONE]\r\n\r\n");
        let input = futures_util::stream::iter(vec![Ok::<_, std::io::Error>(first), Ok(second)]);
        let response = axum::response::Response::new(axum::body::Body::from_stream(input));
        let mapped = super::responses_stream_response(response);
        let bytes = axum::body::to_bytes(mapped.into_body(), usize::MAX).await.unwrap();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(text.contains("event: response.created"));
        assert!(text.contains("event: response.output_text.delta"));
        assert!(text.contains("\"delta\":\"hi\""));
        assert!(text.contains("event: response.completed"));
    }

    // --- a client closing the stream right after [DONE] must still be counted ---
    //
    // Real production shape: the upstream sends its usage chunk and then
    // `data: [DONE]`; the client reads [DONE] and closes at once, so hyper drops
    // the body before we can poll `None`. The Drop path then has to record the
    // ALREADY-SEEN upstream usage — using the local estimator instead made the
    // console report ~7.5K for a 10K request.
    #[test]
    fn stream_closed_after_done_records_upstream_usage_not_estimate() {
        let dir = std::env::temp_dir().join(format!("drop-usage-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let app = std::sync::Arc::new(crate::state::App::new(
            crate::config::Config::default(),
            dir.join("gateway.json"),
        ));
        let stream = super::MetricsStream {
            inner: futures_util::stream::empty::<
                Result<axum::body::Bytes, reqwest::Error>,
            >(),
            app: app.clone(),
            key_id: "k1".into(),
            provider_id: "p1".into(),
            model: "glm-5.2".into(),
            start: std::time::Instant::now(),
            first: false,
            usage_in: Some(9971),
            usage_out: Some(125),
            carry: Vec::new(),
            est_in: 7345,
            ttfb_ms: 800,
            bytes: 17329,
            recorded: false,
            tftt_ms: 0,
            last_tok_ms: 0,
            tail: String::new(),
            text: "some streamed text".into(),
            proto: Protocol::OpenAi,
        };
        drop(stream); // client closed before the final poll
        let stats = app.stats.lock().unwrap();
        assert_eq!(
            stats.total.tokens, 10096,
            "must record the upstream usage (9971+125), not the local estimate (7345+...)"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // --- cross-chunk SSE assembly: the "success with 0 tokens" bug ---

    #[test]
    fn complete_lines_buffer_holds_partial_line() {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"data: {\"a\":1}\ndata: {\"usage\":{\"prompt_to");
        let lines = take_complete_lines(&mut buf).expect("one complete line");
        assert_eq!(lines, "data: {\"a\":1}\n");
        assert_eq!(
            buf, b"data: {\"usage\":{\"prompt_to".to_vec(),
            "the partial line stays buffered"
        );
    }

    #[test]
    fn usage_split_across_two_chunks_is_still_captured() {
        // The exact production failure: the final usage event is split by TCP.
        // Per-chunk parsing missed it entirely (request recorded 0 tokens).
        let mut buf = Vec::new();
        buf.extend_from_slice(b"data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n");
        buf.extend_from_slice(b"data: {\"choices\":[],\"usage\":{\"prompt_tokens\":76");
        // First read: no usage yet (the event is incomplete).
        let first = take_complete_lines(&mut buf).unwrap();
        assert_eq!(scan_usage_lines(&first, Protocol::OpenAi), (None, None));
        // Second read completes the event.
        buf.extend_from_slice(b"33,\"completion_tokens\":12}}\n\ndata: [DONE]\n\n");
        let second = take_complete_lines(&mut buf).unwrap();
        assert_eq!(
            scan_usage_lines(&second, Protocol::OpenAi),
            (Some(7633), Some(12)),
            "split usage event must be reassembled, not lost"
        );
    }

    #[test]
    fn anthropic_usage_split_across_events_still_merges() {
        // message_start (nested input) and message_delta (output only) arrive in
        // separate chunks — the caller merges the partial reads.
        let mut buf = Vec::new();
        buf.extend_from_slice(
            b"data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":3}}}\n\n",
        );
        let a = take_complete_lines(&mut buf).unwrap();
        assert_eq!(scan_usage_lines(&a, Protocol::Anthropic), (Some(3), None));
        buf.extend_from_slice(b"data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":5}}\n\n");
        let b = take_complete_lines(&mut buf).unwrap();
        assert_eq!(scan_usage_lines(&b, Protocol::Anthropic), (None, Some(5)));
    }

    #[test]
    fn content_detection_works_on_complete_lines_only() {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n");
        let a = take_complete_lines(&mut buf).unwrap();
        assert!(!lines_have_content(&a, Protocol::OpenAi), "role chunk is not content");
        buf.extend_from_slice(b"data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n");
        let b = take_complete_lines(&mut buf).unwrap();
        assert!(lines_have_content(&b, Protocol::OpenAi));
    }

    // --- bench policy: only 401/403 are 异常; quota is a 5h cooldown ---

    #[test]
    fn tail_trim_never_splits_a_multibyte_char() {
        // Regression for the production panic: `String::drain` with a raw byte
        // offset lands inside a multi-byte CJK character and panics, killing
        // the whole streaming task mid-flight (client sees `terminated`).
        let mut tail = String::new();
        tail.push_str(&"中".repeat(233)); // 699 bytes of 3-byte chars
        tail.push_str("ab");
        assert_eq!(tail.len(), 701); // len - 600 = 101 lands mid-character
        trim_tail(&mut tail, 600);
        // Backing off to the boundary keeps at most (char_len - 1) extra
        // bytes over the cap — 602 here, well within diagnostic tolerance.
        assert!(tail.len() >= 598 && tail.len() <= 603, "len={}", tail.len());
        assert!(tail.is_char_boundary(0) && tail.is_char_boundary(tail.len()));
        // Pure ASCII trims at the exact offset.
        let mut ascii = "x".repeat(700);
        trim_tail(&mut ascii, 600);
        assert_eq!(ascii.len(), 600);
        // Below the cap: untouched.
        let mut tiny = "短".to_string();
        trim_tail(&mut tiny, 600);
        assert_eq!(tiny, "短");
    }

    #[test]
    fn token_lines_detect_reasoning_content_text_and_tool_deltas() {
        // The first-token race must count reasoning, content, and tool-call
        // deltas — and must NOT count role/usage events that arrive while the
        // provider's prefill queue still holds the actual generation (the
        // exact stall the criterion exists to skip).
        let reasoning = "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"想\"}}]}\n";
        let content = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n";
        let tool = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0}]}}]}\n";
        let role_only = "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"\"}}]}\n";
        let done = "data: [DONE]\n\n";
        assert!(lines_have_token(reasoning, Protocol::OpenAi));
        assert!(lines_have_token(content, Protocol::OpenAi));
        assert!(lines_have_token(tool, Protocol::OpenAi));
        assert!(!lines_have_token(role_only, Protocol::OpenAi));
        assert!(!lines_have_token(done, Protocol::OpenAi));
        let anth_text = "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"h\"}}\n";
        let anth_empty = "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"\"}}\n";
        let anth_tool = "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\"}}\n";
        assert!(lines_have_token(anth_text, Protocol::Anthropic));
        assert!(!lines_have_token(anth_empty, Protocol::Anthropic));
        assert!(lines_have_token(anth_tool, Protocol::Anthropic));
    }

    #[test]
    fn quota_marker_matches_plan_exhaustion() {
        // The real sensenova bodies seen in production.
        assert!(is_quota_exhausted(
            r#"{"error":{"message":"token plan entitlement exhausted","type":"quota_exceeded_error","code":"8"}}"#
        ));
        assert!(is_quota_exhausted(r#"{"error":{"message":"token plan exhausted"}}"#));
        assert!(is_quota_exhausted(r#"{"error":{"message":"insufficient_quota"}}"#));
        assert!(is_quota_exhausted(r#"{"error":{"message":"余额不足"}}"#));
    }

    #[test]
    fn rate_window_429_is_not_quota() {
        // MUST fall through to the normal cooldown chain — the user's rule:
        // "其他的 429 只要出现 rpm 就还是冷却".
        assert!(!is_quota_exhausted(
            r#"{"error":{"message":"inference exceeds tpm/rpm limit","type":"rate_limit_error","code":"RateLimitExceeded.EndpointTPMExceeded"}}"#
        ));
        assert!(!is_quota_exhausted(r#"{"error":{"message":"rate limited"}}"#));
        assert!(!is_quota_exhausted(""));
    }

    #[test]
    fn real_sensenova_rate_limit_with_insufficient_quota_code_is_not_quota() {
        // The exact production body captured from a real request: sensenova tags
        // a PLAIN tpm/rpm limit hit with code:"insufficient_quota". Trusting that
        // code benched all 15 healthy keys for 5h — the rate-window signal must win.
        let body = r#"HTTP 429: {"error":{"message":"inference exceeds tpm/rpm limit","type":"rate_limit_error","code":"insufficient_quota"}}"#;
        assert!(!is_quota_exhausted(body), "tpm/rpm hit stays a normal cooldown");
    }

    #[test]
    fn real_sensenova_entitlement_body_is_quota() {
        // The genuine plan-exhausted body (distinct type, no rate-window wording).
        let body = r#"HTTP 429: {"error":{"message":"token plan entitlement exhausted","type":"quota_exceeded_error","code":"8"}}"#;
        assert!(is_quota_exhausted(body), "plan exhausted → 5h cooldown");
    }

    #[test]
    fn bench_durations_are_configurable_with_sane_defaults() {
        // Fixes used to be hardcoded consts; they are now config fields so the
        // user can tune them without a rebuild. Defaults must stay 1h / 5h.
        let cfg = crate::config::Config::default();
        assert_eq!(cfg.auth_invalid_secs, 3600, "401/403 → 异常 1h by default");
        assert_eq!(cfg.quota_cooldown_secs, 18_000, "plan exhausted → 5h by default");
        assert!(cfg.quota_cooldown_secs > cfg.auth_invalid_secs);
    }

    #[test]
    fn older_configs_without_the_new_fields_still_load() {
        // Back-compat: gateway.json written before these fields existed must
        // deserialize to the defaults (serde `default` attributes).
        let cfg = crate::config::Config::parse_str(r#"{"api_port":8000,"ui_port":8001}"#).unwrap();
        assert_eq!(cfg.auth_invalid_secs, 3600);
        assert_eq!(cfg.quota_cooldown_secs, 18_000);
    }

    // --- translation carry: the OpenAI→Anthropic path must assemble SSE
    // lines across chunk boundaries exactly like MetricsStream (bug-ledger
    // 九-2; BUG-03's translation-path twin) ---

    #[test]
    fn openai_chunk_split_mid_line_is_not_dropped() {
        use crate::protocol::OpenAiToAnthropicStream;
        let mut st = OpenAiToAnthropicStream::new("m".into());
        let mut buf = Vec::new();
        // First TCP read ends inside the data line's JSON, mid-line.
        let a = super::translate_openai_chunk(
            &mut st,
            &mut buf,
            b"data: {\"choices\":[{\"delta\":{\"content\":\"Hel",
        );
        assert!(a.is_empty(), "partial line must not emit yet: {a}");
        // Second read completes the line and appends [DONE]. The per-chunk
        // parser that used to be here dropped the fragment outright — the
        // forwarded stream lost the text "Hello" without any error.
        let b = super::translate_openai_chunk(&mut st, &mut buf, b"lo\"}}]}\n\ndata: [DONE]\n\n");
        assert!(b.contains("Hello"), "completed line's text must survive: {b}");
        assert!(b.contains("message_stop"), "[DONE] must close the message: {b}");
    }

    #[test]
    fn openai_chunk_split_inside_multibyte_char_is_reassembled() {
        use crate::protocol::OpenAiToAnthropicStream;
        let mut st = OpenAiToAnthropicStream::new("m".into());
        let mut buf = Vec::new();
        // 你 is 3 UTF-8 bytes; cut after 2 — the per-chunk lossy conversion
        // used to emit U+FFFD here, corrupting the forwarded text.
        let mut first = b"data: {\"choices\":[{\"delta\":{\"content\":\"".to_vec();
        first.extend_from_slice(&"你".as_bytes()[..2]);
        let a = super::translate_openai_chunk(&mut st, &mut buf, &first);
        assert!(a.is_empty(), "partial line must not emit yet: {a}");
        let mut second = "你".as_bytes()[2..].to_vec();
        second.extend_from_slice(b"\"}}]}\n\n");
        let b = super::translate_openai_chunk(&mut st, &mut buf, &second);
        assert!(b.contains("你"), "split multi-byte char must be reassembled: {b}");
    }
}
