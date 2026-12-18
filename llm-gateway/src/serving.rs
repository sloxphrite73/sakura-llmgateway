//! Loopback listeners and pool-aware management dispatch.
use crate::{admin, balance, free_catalog, gateway::{Gateway, RequestLease}, proxy, state::App, ui};
use axum::{body::{Body, Bytes}, extract::{Request, State}, http::StatusCode, middleware::{self, Next}, response::Response, routing::{delete, get, post, put}, Router};
use futures_util::Stream;
use std::{pin::Pin, sync::{Arc, atomic::Ordering}, task::{Context, Poll}};
use tower::ServiceExt;

pub(crate) fn api_router(app: Arc<App>, gateway: Arc<Gateway>) -> Router {
    Router::new()
        .route("/v1/chat/completions", post(proxy::chat_completions))
        .route("/v1/responses", post(proxy::openai_responses))
        .route("/v1/messages", post(proxy::anthropic_messages))
        .route("/v1/messages/count_tokens", post(proxy::anthropic_count_tokens))
        .route("/v1/models", get(proxy::list_models))
        .layer(axum::extract::DefaultBodyLimit::disable())
        .layer(middleware::from_fn_with_state((gateway, app.pool_id.clone()), pool_admission))
        .with_state(app)
}

struct LeasedStream {
    stream: Pin<Box<dyn Stream<Item = Result<Bytes, axum::Error>> + Send>>,
    lease: Option<RequestLease>,
}
impl Stream for LeasedStream {
    type Item = Result<Bytes, axum::Error>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let result = self.stream.as_mut().poll_next(cx);
        if matches!(result, Poll::Ready(None) | Poll::Ready(Some(Err(_)))) { self.lease.take(); }
        result
    }
}
async fn pool_admission(State((gateway, id)): State<(Arc<Gateway>, String)>, req: Request, next: Next) -> Response {
    let lease = match gateway.enter(&id) {
        Ok(lease) => lease,
        Err(e) => return admin::err(StatusCode::SERVICE_UNAVAILABLE, &e),
    };
    let response = next.run(req).await;
    let (parts, body) = response.into_parts();
    Response::from_parts(parts, Body::from_stream(LeasedStream { stream: Box::pin(body.into_data_stream()), lease: Some(lease) }))
}

fn admin_router(app: Arc<App>) -> Router {
    Router::new()
        .route("/", get(ui::index))
        .route("/static/{*name}", get(ui::asset))
        .route("/api/themes", get(ui::list_themes))
        .route("/themes/{id}/{*path}", get(ui::theme_asset))
        .route("/api/pools", get(crate::gateway::list_pools).post(crate::gateway::create_pool))
        .route("/api/pools/{id}", put(crate::gateway::update_pool).delete(crate::gateway::delete_pool))
        .route("/api/keys/{key_id}/transfer", post(crate::gateway::transfer_key))
        .route("/api/providers", get(admin::list_providers).post(admin::create_provider))
        .route("/api/providers/{id}", put(admin::update_provider).delete(admin::delete_provider))
        .route("/api/providers/{id}/rate-limits", put(admin::set_rate_limits))
        .route("/api/providers/{id}/models", post(admin::add_model))
        .route("/api/providers/{id}/models/{model_id}", delete(admin::delete_model).put(admin::toggle_model))
        .route("/api/providers/{id}/models/import", post(admin::import_models))
        .route("/api/providers/{id}/models/{model_id}/supports-images", put(admin::set_model_images))
        .route("/api/providers/{id}/upstream-models", get(admin::upstream_models))
        .route("/api/providers/{id}/keys", post(admin::add_key))
        .route("/api/providers/{id}/keys/{key_id}", delete(admin::delete_key).put(admin::update_key_seed))
        .route("/api/keys/{key_id}/cooldown", delete(admin::clear_key_cooldown))
        .route("/api/settings", put(admin::update_settings))
        .route("/api/strategy", get(admin::get_strategy))
        .route("/api/proxy/test", post(admin::proxy_test))
        .route("/api/model-groups", get(admin::list_model_groups).put(admin::update_model_groups))
        .route("/api/status", get(admin::status))
        .route("/api/stats", get(admin::get_stats))
        .route("/api/config/export", get(admin::export_config))
        .route("/api/config/import", post(admin::import_config))
        .route("/api/config/import-legacy", post(admin::import_legacy_config))
        .route("/api/free-catalog", get(free_catalog::get_catalog))
        .route("/api/free-catalog/refresh", post(free_catalog::refresh_catalog))
        .layer(axum::extract::DefaultBodyLimit::max(32 * 1024 * 1024))
        .with_state(app)
}

async fn dispatch(State(gateway): State<Arc<Gateway>>, req: Request) -> Response {
    let path = req.uri().path();
    let global = path == "/api/pools"
        || path.starts_with("/api/config/")
        || path == "/api/free-catalog"
        || path == "/api/free-catalog/refresh"
        || path == "/api/themes"
        || path.starts_with("/themes/")
        || path.starts_with("/static/")
        || path == "/";
    let app = if global {
        gateway.default_app()
    } else {
        match req.headers().get("x-sakura-pool") {
            Some(v) => match v.to_str().ok().and_then(|id| gateway.app(id)) {
                Some(app) => app,
                None => return admin::err(StatusCode::NOT_FOUND, "selected pool no longer exists"),
            },
            None => gateway.default_app(),
        }
    };
    // This router contains all established admin handlers; pool selection happens
    // once at this seam, not independently in each handler.
    admin_router(app).oneshot(req).await.unwrap()
}
pub(crate) fn management_router(gateway: Arc<Gateway>) -> Router {
    Router::new().fallback(dispatch)
        .layer(middleware::from_fn(admin::origin_guard))
        .with_state(gateway)
}

async fn bind_management_port(start: u16, pool_ports: &[u16]) -> std::io::Result<(tokio::net::TcpListener, u16)> {
    for offset in 0..=100u16 {
        let Some(port) = start.checked_add(offset) else { break; };
        if port == 0 || pool_ports.contains(&port) { continue; }
        match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
            Ok(listener) => return Ok((listener, port)),
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::AddrInUse, format!("no free management port in {start}..{}", start.saturating_add(100))))
}

pub async fn run(cfg: crate::config::Config, path: std::path::PathBuf) -> Result<(), String> {
    let gateway = Gateway::new(cfg, path)?;
    let cfg = gateway.config_snapshot();
    // Never move an existing pool to an unexpected port. A failed pool does not
    // prevent any other listener or the management console from starting.
    for pool in &cfg.pools {
        match tokio::net::TcpListener::bind(("127.0.0.1", pool.api_port)).await {
            Ok(listener) => {
                gateway.set_bound(&pool.id, pool.api_port, None);
                let router = api_router(gateway.app(&pool.id).unwrap(), gateway.clone());
                let g = gateway.clone();
                let id = pool.id.clone();
                println!("[gateway] pool {} ({}): http://127.0.0.1:{}/v1 [{}]", pool.name, pool.id, pool.api_port, if pool.enabled {"enabled"} else {"disabled"});
                tokio::spawn(async move {
                    if let Err(e) = axum::serve(listener, router).await { g.set_bound(&id, 0, Some(e.to_string())); }
                });
            }
            Err(e) => {
                eprintln!("[gateway] pool {} port {} unavailable: {e}", pool.name, pool.api_port);
                gateway.set_bound(&pool.id, 0, Some(e.to_string()));
            }
        }
    }
    let pool_ports: Vec<u16> = cfg.pools.iter().map(|p| p.api_port).collect();
    let (ui_listener, ui_port) = bind_management_port(cfg.ui_port, &pool_ports).await
        .map_err(|e| format!("failed to bind management port {}: {e}", cfg.ui_port))?;
    gateway.bound_ui_port.store(ui_port, Ordering::SeqCst);
    for app in gateway.all_apps() { app.bound_ui_port.store(ui_port, Ordering::SeqCst); }
    println!("[gateway] web ui: http://127.0.0.1:{ui_port}/");
    if ui_port != cfg.ui_port { eprintln!("[gateway] management port {} occupied; using {ui_port}", cfg.ui_port); }
    println!("[gateway] local-only; gateway client authentication removed.");
    let flush = gateway.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            if !flush.save_all() { eprintln!("[gateway] WARNING: failed to persist multi-pool configuration/statistics"); }
        }
    });
    let balances = gateway.clone();
    tokio::spawn(async move {
        loop {
            for app in balances.all_apps() { balance::poll_all(&app).await; }
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        }
    });
    println!("[gateway] ready.");
    axum::serve(ui_listener, management_router(gateway)).await.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ApiKey, ManagedModel, PoolConfig, Provider, StrategyMode, Config};
    use tower::ServiceExt;

    fn scratch() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("serving-pools-{}", crate::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("gateway.json")
    }

    #[tokio::test]
    async fn api_is_unauthenticated_and_does_not_fall_back_to_another_pools_key() {
        let mut cfg = Config::default();
        cfg.pools = vec![
            PoolConfig { id: "default".into(), name: "默认池".into(), api_port: 8000, enabled: true, mode: StrategyMode::Ttft },
            PoolConfig { id: "second".into(), name: "第二池".into(), api_port: 8002, enabled: true, mode: StrategyMode::Classic },
        ];
        cfg.providers.push(Provider {
            id: "provider".into(), name: "Provider".into(), base_url: "http://127.0.0.1:9/v1".into(),
            keys: vec![ApiKey { id:"key-second".into(), key:"sk-second".into(), display_name:String::new(), pool_id:"second".into(), cooldown_secs:None, seed_rpm:None, seed_tpm:None, seed_success_rate:None, seed_avg_tftt_ms:None, seed_tps:None }],
            models: vec![ManagedModel { id:"model".into(), enabled:true, context_length:None, supports_images:false }],
            model_allowlist_only:false, aliases:Default::default(), protocol:String::new(), has_bill_balance_api:false,
            price_table:Default::default(), output_price_table:Default::default(), rpm_limit:None, tpm_limit:None,
            proxy_mode:Default::default(), proxy_url:String::new(),
        });
        let gateway = Gateway::new(cfg, scratch()).unwrap();
        let default_router = api_router(gateway.app("default").unwrap(), gateway.clone());
        let models = default_router.clone().oneshot(Request::builder().uri("/v1/models").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(models.status(), StatusCode::OK, "client API no longer requires Authorization or x-api-key");
        let chat = default_router.clone().oneshot(Request::builder().method("POST").uri("/v1/chat/completions")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"model":"Provider/model","messages":[{"role":"user","content":"hello"}]}"#)).unwrap()).await.unwrap();
        assert_eq!(chat.status(), StatusCode::SERVICE_UNAVAILABLE, "default pool must not fall back to second pool's configured key");
        let responses = default_router.clone().oneshot(Request::builder().method("POST").uri("/v1/responses")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"model":"Provider/model","input":"hello"}"#)).unwrap()).await.unwrap();
        assert_eq!(responses.status(), StatusCode::SERVICE_UNAVAILABLE, "Responses must use only the selected pool's keys and must not require client auth");
        let unsupported = default_router.clone().oneshot(Request::builder().method("POST").uri("/v1/responses")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"model":"Provider/model","input":"hello","previous_response_id":"resp_old"}"#)).unwrap()).await.unwrap();
        assert_eq!(unsupported.status(), StatusCode::BAD_REQUEST);
        let streaming_tools = default_router.oneshot(Request::builder().method("POST").uri("/v1/responses")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"model":"Provider/model","input":"hello","stream":true,"tools":[{"type":"function","name":"f","parameters":{"type":"object"}}]}"#)).unwrap()).await.unwrap();
        assert_eq!(streaming_tools.status(), StatusCode::BAD_REQUEST);
    }
}
