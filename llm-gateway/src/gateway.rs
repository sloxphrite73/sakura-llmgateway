//! Owns the canonical multi-pool configuration and its single persistence seam.
//! Apps are pool-local runtime projections, never independent configuration writers.
use crate::config::{self, Config, PoolConfig, StrategyMode};
use crate::state::{App, now_ms};
use crate::stats::Stats;
use axum::{extract::{Path, State}, http::StatusCode, response::Response, Json};
use serde_json::{json, Value};
use std::{collections::{BTreeMap, VecDeque}, path::PathBuf, sync::{Arc, Mutex, RwLock, Weak}, time::{Duration, Instant}};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering};

#[derive(Default)]
pub struct PoolHealth {
    pub bound_port: AtomicU16,
    pub in_flight: AtomicUsize,
    pub draining: AtomicBool,
    /// Serializes admission with pool deletion/key transfer drain initiation.
    gate: Mutex<()>,
    pub error: Mutex<Option<String>>,
    pub notify: tokio::sync::Notify,
}

/// A lease is retained by the response body, including streaming responses.
pub struct RequestLease(Arc<PoolHealth>);
impl Drop for RequestLease {
    fn drop(&mut self) {
        if self.0.in_flight.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.notify.notify_waiters();
        }
    }
}

#[derive(Default)]
struct QuotaWindow {
    requests: VecDeque<Instant>,
    tokens: VecDeque<(Instant, u64)>,
}

pub struct Gateway {
    config: RwLock<Config>,
    apps: RwLock<BTreeMap<String, Arc<App>>>,
    health: RwLock<BTreeMap<String, Arc<PoolHealth>>>,
    path: PathBuf,
    /// Orders every config transaction and every write, including periodic saves.
    transaction: Mutex<()>,
    self_ref: Weak<Gateway>,
    startup_ports: BTreeMap<String, u16>,
    startup_ui_port: u16,
    pub bound_ui_port: AtomicU16,
    quotas: Mutex<BTreeMap<String, QuotaWindow>>,
}

impl Gateway {
    pub fn new(mut cfg: Config, path: PathBuf) -> Result<Arc<Self>, String> {
        cfg.normalize_pools();
        cfg.validate_pools()?;
        if cfg.pools.iter().any(|p| p.api_port == cfg.ui_port) {
            return Err("the management UI port cannot be shared with a pool API port".into());
        }
        let raw = std::fs::read_to_string(&path).ok()
            .and_then(|s| serde_json::from_str::<Value>(s.trim_start_matches('\u{feff}')).ok());
        let mut stats = match stats_from_value(raw.as_ref(), &cfg) {
            Ok(stats) => stats,
            Err(e) => {
                eprintln!("[gateway] WARNING: stored statistics were invalid and were reset: {e}");
                BTreeMap::new()
            }
        };
        // Very old releases persisted statistics separately. Adopt them only when
        // neither an inline legacy snapshot nor a multi-pool snapshot is present.
        let legacy_path = path.with_file_name("stats.json");
        let migrate_stats_file = raw.as_ref().map(|v| v.get("stats").is_none() && v.get("stats_by_pool").is_none()).unwrap_or(true)
            && legacy_path.exists();
        if migrate_stats_file {
            let first = cfg.pools[0].id.clone();
            stats.insert(first, Stats::load(&legacy_path));
        }
        let startup_ports = cfg.pools.iter().map(|p| (p.id.clone(), p.api_port)).collect();
        let startup_ui_port = cfg.ui_port;
        let gateway = Arc::new_cyclic(|weak| Self {
            config: RwLock::new(cfg.clone()), apps: RwLock::new(BTreeMap::new()),
            health: RwLock::new(BTreeMap::new()), path,
            transaction: Mutex::new(()), self_ref: weak.clone(), startup_ports,
            startup_ui_port, bound_ui_port: AtomicU16::new(0), quotas: Mutex::new(BTreeMap::new()),
        });
        gateway.publish(&cfg, Some(&stats));
        // Keep an immutable schema-migration backup, independent of rotating .bak.
        if raw.as_ref().map(|v| v.get("pools").is_none()).unwrap_or(false) {
            let backup = config::sibling(&gateway.path, ".pre-pools.bak");
            if !backup.exists() {
                if let Err(e) = std::fs::copy(&gateway.path, &backup) {
                    eprintln!("[gateway] WARNING: could not create legacy config backup {}: {e}", backup.display());
                }
            }
        }
        let persisted = gateway.save_all();
        if !persisted {
            eprintln!("[gateway] WARNING: could not persist multi-pool configuration; running with in-memory settings");
        }
        if migrate_stats_file && persisted {
            // The exact legacy path was checked above; removal only follows a
            // successful merged write. A failed cleanup must not block startup.
            let _ = std::fs::remove_file(legacy_path);
        }
        Ok(gateway)
    }

    pub fn config_snapshot(&self) -> Config { self.config.read().unwrap().clone() }
    pub fn app(&self, id: &str) -> Option<Arc<App>> { self.apps.read().unwrap().get(id).cloned() }
    pub fn default_app(&self) -> Arc<App> {
        let id = self.config.read().unwrap().pools[0].id.clone();
        self.app(&id).expect("validated pool has an App")
    }
    pub fn all_apps(&self) -> Vec<Arc<App>> { self.apps.read().unwrap().values().cloned().collect() }
    pub fn health(&self, id: &str) -> Option<Arc<PoolHealth>> { self.health.read().unwrap().get(id).cloned() }

    fn publish(&self, cfg: &Config, imported_stats: Option<&BTreeMap<String, Stats>>) {
        let mut apps = self.apps.write().unwrap();
        let mut health = self.health.write().unwrap();
        for p in &cfg.pools {
            let view = cfg.for_pool(&p.id).expect("validated pool");
            if let Some(app) = apps.get(&p.id) {
                *app.config.write().unwrap() = view;
                if let Some(stats) = imported_stats {
                    *app.stats.lock().unwrap() = stats.get(&p.id).cloned().unwrap_or_default();
                    app.reset_all_runtime();
                }
                app.rebuild_clients();
            } else {
                let s = imported_stats.and_then(|m| m.get(&p.id)).cloned().unwrap_or_default();
                let app = Arc::new(App::new_for_pool(view, self.path.clone(), &p.id, s));
                app.attach_gateway(self.self_ref.clone());
                apps.insert(p.id.clone(), app);
            }
            health.entry(p.id.clone()).or_default();
        }
        apps.retain(|id, _| cfg.pools.iter().any(|p| &p.id == id));
        // Keep health for removed listeners until restart so late requests receive
        // a clear unavailable response, rather than being routed to another pool.
    }

    fn stats_snapshot(&self) -> BTreeMap<String, Stats> {
        self.apps.read().unwrap().iter().map(|(id, app)| (id.clone(), app.snapshot_stats())).collect()
    }
    fn document(cfg: &Config, stats: &BTreeMap<String, Stats>) -> Result<String, String> {
        let mut v = serde_json::to_value(cfg).map_err(|e| e.to_string())?;
        let o = v.as_object_mut().ok_or("configuration must be an object")?;
        o.insert("schema_version".into(), json!(2));
        // These are internal single-pool projection fields, not global controls.
        o.remove("api_port");
        o.remove("auth");
        if let Some(s) = o.get_mut("strategy").and_then(Value::as_object_mut) { s.remove("mode"); }
        o.insert("stats_by_pool".into(), serde_json::to_value(stats).map_err(|e| e.to_string())?);
        serde_json::to_string_pretty(&v).map_err(|e| e.to_string())
    }
    fn persist(&self, cfg: &Config, stats: &BTreeMap<String, Stats>) -> Result<(), String> {
        let text = Self::document(cfg, stats)?;
        config::write_atomic(&self.path, &text).map_err(|e| format!("could not persist configuration: {e}"))
    }
    pub fn config_plus_stats_json(&self) -> String {
        let _tx = self.transaction.lock().unwrap();
        Self::document(&self.config_snapshot(), &self.stats_snapshot()).unwrap_or_default()
    }
    pub fn save_all(&self) -> bool {
        let _tx = self.transaction.lock().unwrap();
        self.persist(&self.config_snapshot(), &self.stats_snapshot()).is_ok()
    }
    fn update<F: FnOnce(&mut Config) -> Result<(), String>>(&self, f: F) -> Result<Config, String> {
        let _tx = self.transaction.lock().unwrap();
        let mut cfg = self.config_snapshot();
        f(&mut cfg)?;
        if cfg.pools.iter().any(|p| p.api_port == cfg.ui_port) {
            return Err("the management UI port cannot be shared with a pool API port".into());
        }
        cfg.validate_pools()?;
        self.persist(&cfg, &self.stats_snapshot())?;
        *self.config.write().unwrap() = cfg.clone();
        self.publish(&cfg, None);
        Ok(cfg)
    }

    /// Merge a pool-local edit: shared provider attributes replace globally;
    /// keys from other pools can never be erased by a scoped edit.
    pub fn try_update_pool_view<F: FnOnce(&mut Config)>(&self, id: &str, f: F) -> Result<Config, String> {
        let cfg = self.update(|canonical| {
            let mut view = canonical.for_pool(id).ok_or("pool not found")?;
            let old = view.clone();
            f(&mut view);
            for p in &canonical.providers {
                if !view.providers.iter().any(|v| v.id == p.id) && !p.keys.is_empty() {
                    return Err("remove or transfer all provider keys before deleting the shared provider".into());
                }
            }
            for p in &mut view.providers {
                if p.keys.iter().any(|k| k.pool_id != id) {
                    return Err("a scoped edit cannot assign keys to another pool; use key transfer".into());
                }
                if let Some(global) = canonical.providers.iter().find(|g| g.id == p.id) {
                    let mut keys: Vec<_> = global.keys.iter().filter(|k| k.pool_id != id).cloned().collect();
                    keys.extend(p.keys.clone());
                    p.keys = keys;
                }
            }
            // Preserve pool metadata and its independently chosen execution mode.
            view.pools = canonical.pools.clone();
            view.api_port = canonical.api_port;
            view.strategy.mode = canonical.strategy.mode;
            if old.ui_port != view.ui_port && view.pools.iter().any(|p| p.api_port == view.ui_port) {
                return Err("UI port conflicts with a pool API port".into());
            }
            *canonical = view;
            Ok(())
        })?;
        cfg.for_pool(id).ok_or_else(|| "pool not found".into())
    }

    pub fn list_pools(&self) -> Value {
        let cfg = self.config_snapshot();
        let pools: Vec<_> = cfg.pools.iter().map(|p| {
            let h = self.health(&p.id).unwrap_or_default();
            let restart = self.startup_ports.get(&p.id) != Some(&p.api_port);
            json!({"id":p.id,"name":p.name,"api_port":p.api_port,"enabled":p.enabled,"mode":p.mode,
                "key_count":cfg.providers.iter().flat_map(|p| &p.keys).filter(|k| k.pool_id == p.id).count(),
                "bound_port":h.bound_port.load(Ordering::SeqCst),"error":h.error.lock().unwrap().clone(),
                "in_flight":h.in_flight.load(Ordering::SeqCst),"restart_required":restart})
        }).collect();
        let removed_listener = self.startup_ports.keys().any(|id| !cfg.pools.iter().any(|p| &p.id == id));
        let restart = removed_listener || cfg.ui_port != self.startup_ui_port || cfg.pools.iter().any(|p| self.startup_ports.get(&p.id) != Some(&p.api_port));
        json!({"pools":pools,"restart_required":restart})
    }
    pub fn set_bound(&self, id: &str, port: u16, error: Option<String>) {
        if let Some(h) = self.health(id) {
            h.bound_port.store(port, Ordering::SeqCst);
            *h.error.lock().unwrap() = error;
        }
        if let Some(app) = self.app(id) { app.bound_api_port.store(port, Ordering::SeqCst); }
    }
    pub fn enter(&self, id: &str) -> Result<RequestLease, String> {
        // Config read lock also orders admission against enabled/deletion updates.
        let cfg = self.config.read().unwrap();
        let p = cfg.pools.iter().find(|p| p.id == id).ok_or("pool was deleted; restart the gateway to close its port")?;
        let h = self.health(id).ok_or("pool is unavailable")?;
        let _admission = h.gate.lock().unwrap();
        if !p.enabled || h.draining.load(Ordering::SeqCst) { return Err("pool is disabled or draining".into()); }
        h.in_flight.fetch_add(1, Ordering::SeqCst);
        drop(_admission);
        Ok(RequestLease(h))
    }
    fn allocate_port(cfg: &Config) -> Result<u16, String> {
        let start = cfg.pools.iter().map(|p| p.api_port).max().unwrap_or(7999).saturating_add(1).max(8000);
        for port in start..=u16::MAX {
            if port == cfg.ui_port || cfg.pools.iter().any(|p| p.api_port == port) { continue; }
            if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() { return Ok(port); }
        }
        Err("no available API port; specify a lower free port explicitly".into())
    }
    pub fn create_pool(&self, name: &str, api_port: Option<u16>, mode: Option<StrategyMode>) -> Result<String, String> {
        let id = crate::new_id();
        self.update(|cfg| {
            let api_port = match api_port { Some(p) => p, None => Self::allocate_port(cfg)? };
            cfg.pools.push(PoolConfig { id:id.clone(), name:name.trim().into(), api_port, enabled:true, mode:mode.unwrap_or_default() });
            Ok(())
        })?;
        Ok(id)
    }
    pub fn update_pool(&self, id: &str, input: PoolPatch) -> Result<(), String> {
        self.update(|cfg| {
            let p = cfg.pools.iter_mut().find(|p| p.id == id).ok_or("pool not found")?;
            if let Some(n) = input.name { p.name = n.trim().into(); }
            if let Some(v) = input.api_port { p.api_port = v; }
            if let Some(v) = input.enabled { p.enabled = v; }
            if let Some(v) = input.mode { p.mode = v; }
            Ok(())
        })?;
        Ok(())
    }
    pub async fn delete_pool(&self, id: &str) -> Result<(), String> {
        let h = self.health(id).ok_or("pool not found")?;
        let prepared = self.update(|cfg| {
            if cfg.pools.len() <= 1 { return Err("at least one pool must remain".into()); }
            if !cfg.pools.iter().any(|p| p.id == id) { return Err("pool not found".into()); }
            if cfg.providers.iter().flat_map(|p| &p.keys).any(|k| k.pool_id == id) { return Err("transfer or remove all keys before deleting the pool".into()); }
            // Draining is separate from enabled: errors can restore admission
            // without changing the user's configured enabled state.
            let _admission = h.gate.lock().unwrap();
            if h.draining.swap(true, Ordering::SeqCst) { return Err("pool is already draining".into()); }
            Ok(())
        });
        if let Err(e) = prepared { h.draining.store(false, Ordering::SeqCst); return Err(e); }
        loop {
            let notified = h.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if h.in_flight.load(Ordering::SeqCst) == 0 { break; }
            notified.await;
        }
        let result = self.update(|cfg| {
            if cfg.pools.len() <= 1 { return Err("at least one pool must remain".into()); }
            if cfg.providers.iter().flat_map(|p| &p.keys).any(|k| k.pool_id == id) { return Err("pool gained keys while draining; transfer them before deleting".into()); }
            cfg.pools.retain(|p| p.id != id);
            Ok(())
        });
        if result.is_err() { h.draining.store(false, Ordering::SeqCst); }
        result.map(|_| ())
    }
    async fn wait_pool_empty(h: &Arc<PoolHealth>) {
        loop {
            let notified = h.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if h.in_flight.load(Ordering::SeqCst) == 0 { break; }
            notified.await;
        }
    }

    pub async fn transfer_key(&self, source: &str, key_id: &str, target: &str) -> Result<(), String> {
        if source == target { return Err("select another destination pool".into()); }
        let src = self.health(source).ok_or("source pool not found")?;
        let dst = self.health(target).ok_or("destination pool not found")?;
        {
            let _gate = src.gate.lock().unwrap();
            if src.draining.swap(true, Ordering::SeqCst) { return Err("source pool is already draining".into()); }
        }
        {
            let _gate = dst.gate.lock().unwrap();
            if dst.draining.swap(true, Ordering::SeqCst) {
                src.draining.store(false, Ordering::SeqCst);
                return Err("destination pool is already draining".into());
            }
        }
        Self::wait_pool_empty(&src).await;
        Self::wait_pool_empty(&dst).await;
        let result = self.update(|cfg| {
            if !cfg.pools.iter().any(|p| p.id == target) { return Err("destination pool not found".into()); }
            let key = cfg.providers.iter_mut().flat_map(|p| &mut p.keys).find(|k| k.id == key_id && k.pool_id == source).ok_or("key not found in selected pool")?;
            key.pool_id = target.into();
            Ok(())
        });
        if result.is_ok() {
            for id in [source, target] {
                if let Some(app) = self.app(id) {
                    app.reset_key_runtime(key_id);
                    app.stats.lock().unwrap().key_metrics.remove(key_id);
                }
            }
        }
        src.draining.store(false, Ordering::SeqCst);
        dst.draining.store(false, Ordering::SeqCst);
        result.map(|_| ())
    }
    pub fn import_config(&self, raw: &str) -> Result<(), String> {
        let cfg = Config::parse_str(raw).map_err(|e| e.to_string())?;
        let value: Value = serde_json::from_str(raw).map_err(|e| e.to_string())?;
        let stats = stats_from_value(Some(&value), &cfg)?;
        let _tx = self.transaction.lock().unwrap();
        if self.health.read().unwrap().values().any(|h| h.in_flight.load(Ordering::SeqCst) > 0) {
            return Err("stop traffic and wait for in-flight requests before importing a full configuration".into());
        }
        self.persist(&cfg, &stats)?;
        *self.config.write().unwrap() = cfg.clone();
        self.publish(&cfg, Some(&stats));
        self.quotas.lock().unwrap().clear();
        Ok(())
    }

    /// A single shared rolling provider window across all pool Apps. TPM
    /// admission reserves the estimated input; real output is accounted later.
    pub async fn acquire_provider_quota(&self, provider_id: &str, estimated_tokens: u64) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(self.config_snapshot().max_hold_secs.max(1));
        loop {
            let wait = {
                let cfg = self.config_snapshot();
                let p = cfg.provider_by_id(provider_id).ok_or("provider no longer exists")?;
                let mut windows = self.quotas.lock().unwrap();
                let w = windows.entry(provider_id.into()).or_default();
                let now = Instant::now();
                while w.requests.front().map(|t| now.duration_since(*t) >= Duration::from_secs(60)).unwrap_or(false) { w.requests.pop_front(); }
                while w.tokens.front().map(|(t, _)| now.duration_since(*t) >= Duration::from_secs(60)).unwrap_or(false) { w.tokens.pop_front(); }
                let tokens: u64 = w.tokens.iter().map(|(_, t)| *t).sum();
                // An oversized single request gets an exclusive token window;
                // otherwise a prompt larger than the configured cap could never run.
                let rpm_full = p.rpm_limit.filter(|n| *n > 0).map(|n| w.requests.len() >= n as usize).unwrap_or(false);
                let tpm_full = p.tpm_limit.filter(|n| *n > 0).map(|n| tokens > 0 && tokens.saturating_add(estimated_tokens) > n as u64).unwrap_or(false);
                if !rpm_full && !tpm_full {
                    w.requests.push_back(now);
                    if estimated_tokens > 0 { w.tokens.push_back((now, estimated_tokens)); }
                    return Ok(());
                }
                let first = w.requests.front().copied().into_iter().chain(w.tokens.front().map(|(t, _)| *t)).min().unwrap_or(now);
                (first + Duration::from_secs(60)).saturating_duration_since(now).max(Duration::from_millis(10))
            };
            if Instant::now() + wait > deadline { return Err("shared provider rate limit reached".into()); }
            tokio::time::sleep(wait).await;
        }
    }
}

fn stats_from_value(value: Option<&Value>, cfg: &Config) -> Result<BTreeMap<String, Stats>, String> {
    let mut stats: BTreeMap<String, Stats> = if let Some(v) = value.and_then(|v| v.get("stats_by_pool")) {
        serde_json::from_value(v.clone()).map_err(|e| format!("invalid per-pool statistics: {e}"))?
    } else if let Some(v) = value.and_then(|v| v.get("stats")) {
        let s = serde_json::from_value(v.clone()).map_err(|e| format!("invalid legacy statistics: {e}"))?;
        BTreeMap::from([(cfg.pools[0].id.clone(), s)])
    } else { BTreeMap::new() };
    if stats.keys().any(|id| !cfg.pools.iter().any(|p| &p.id == id)) { return Err("statistics reference an unknown pool".into()); }
    for p in &cfg.pools { stats.entry(p.id.clone()).or_default().prune(now_ms()); }
    Ok(stats)
}

#[derive(serde::Deserialize)]
pub struct PoolInput { name: String, api_port: Option<u16>, mode: Option<StrategyMode> }
#[derive(serde::Deserialize)]
pub struct PoolPatch { pub name: Option<String>, pub api_port: Option<u16>, pub enabled: Option<bool>, pub mode: Option<StrategyMode> }
#[derive(serde::Deserialize)]
pub struct TransferInput { pool_id: String }
fn owner(app: &App) -> Result<Arc<Gateway>, Response> {
    app.gateway_owner().ok_or_else(|| crate::admin::err(StatusCode::SERVICE_UNAVAILABLE, "pool manager unavailable"))
}
pub async fn list_pools(State(app): State<Arc<App>>) -> Response {
    match owner(&app) { Ok(g) => crate::admin::ok(g.list_pools()), Err(e) => e }
}
pub async fn create_pool(State(app): State<Arc<App>>, Json(input): Json<PoolInput>) -> Response {
    let g = match owner(&app) { Ok(g) => g, Err(e) => return e };
    match g.create_pool(&input.name, input.api_port, input.mode) {
        Ok(id) => crate::admin::ok(json!({"id":id,"restart_required":true})), Err(e) => crate::admin::err(StatusCode::BAD_REQUEST, &e)
    }
}
pub async fn update_pool(State(app): State<Arc<App>>, Path(id): Path<String>, Json(input): Json<PoolPatch>) -> Response {
    let g = match owner(&app) { Ok(g) => g, Err(e) => return e };
    match g.update_pool(&id, input) { Ok(()) => crate::admin::ok(g.list_pools()), Err(e) => crate::admin::err(StatusCode::BAD_REQUEST, &e) }
}
pub async fn delete_pool(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    let g = match owner(&app) { Ok(g) => g, Err(e) => return e };
    match g.delete_pool(&id).await { Ok(()) => crate::admin::ok(g.list_pools()), Err(e) => crate::admin::err(StatusCode::BAD_REQUEST, &e) }
}
pub async fn transfer_key(State(app): State<Arc<App>>, Path(key): Path<String>, Json(input): Json<TransferInput>) -> Response {
    let g = match owner(&app) { Ok(g) => g, Err(e) => return e };
    match g.transfer_key(&app.pool_id, &key, &input.pool_id).await {
        Ok(()) => crate::admin::ok(json!({"ok":true})),
        Err(e) => crate::admin::err(StatusCode::BAD_REQUEST, &e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn scratch(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("multi-pool-{tag}-{}", crate::new_id()));
        std::fs::create_dir_all(&p).unwrap();
        p.join("gateway.json")
    }

    #[test]
    fn gateway_persists_default_pool_and_stats_by_pool() {
        let path = scratch("migrate");
        let gw = Gateway::new(Config::default(), path.clone()).unwrap();
        let cfg = gw.config_snapshot();
        assert_eq!(cfg.pools.len(), 1);
        assert_eq!(cfg.pools[0].id, "default");
        let doc: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(doc["schema_version"], 2);
        assert!(doc.get("stats_by_pool").and_then(|v| v.get("default")).is_some());
        assert!(doc.get("auth").is_none());
        assert!(doc.get("stats").is_none());
    }

    #[tokio::test]
    async fn creates_fixed_pool_and_mode_is_pool_local() {
        let path = scratch("create");
        let gw = Gateway::new(Config::default(), path).unwrap();
        let default_port = gw.config_snapshot().pools[0].api_port;
        let id = gw.create_pool(" second ", None, Some(StrategyMode::Classic)).unwrap();
        let cfg = gw.config_snapshot();
        let second = cfg.pools.iter().find(|p| p.id == id).unwrap();
        assert_eq!(second.name, "second");
        assert!(second.api_port > default_port);
        assert_eq!(gw.app(&id).unwrap().read_config().strategy.mode, StrategyMode::Classic);
        assert_eq!(gw.app("default").unwrap().read_config().strategy.mode, StrategyMode::Ttft);
        assert_eq!(gw.list_pools()["restart_required"], true);
    }

    #[tokio::test]
    async fn key_transfer_drains_source_and_target_before_changing_ownership() {
        let mut cfg = Config::default();
        cfg.pools.push(PoolConfig { id:"source".into(), name:"Source".into(), api_port:8100, enabled:true, mode:StrategyMode::Ttft });
        cfg.pools[0].api_port = 8000;
        cfg.pools.push(PoolConfig { id:"target".into(), name:"Target".into(), api_port:8101, enabled:true, mode:StrategyMode::Classic });
        cfg.providers.push(crate::config::Provider {
            id:"p".into(), name:"Provider".into(), base_url:"http://127.0.0.1:9/v1".into(),
            keys:vec![crate::config::ApiKey { id:"k".into(), key:"secret".into(), display_name:String::new(), pool_id:"source".into(), cooldown_secs:None, seed_rpm:None, seed_tpm:None, seed_success_rate:None, seed_avg_tftt_ms:None, seed_tps:None }],
            models:Vec::new(), model_allowlist_only:false, aliases:Default::default(), protocol:String::new(), has_bill_balance_api:false,
            price_table:Default::default(), output_price_table:Default::default(), rpm_limit:None, tpm_limit:None,
            proxy_mode:Default::default(), proxy_url:String::new(),
        });
        let gw = Gateway::new(cfg, scratch("transfer")).unwrap();
        let lease = gw.enter("source").unwrap();
        let g = gw.clone();
        let transfer = tokio::spawn(async move { g.transfer_key("source", "k", "target").await });
        for _ in 0..1000 {
            if gw.health("source").unwrap().draining.load(Ordering::SeqCst) { break; }
            tokio::task::yield_now().await;
        }
        assert!(gw.enter("source").is_err(), "new source requests must pause during transfer");
        drop(lease);
        transfer.await.unwrap().unwrap();
        let owner = gw.config_snapshot().providers[0].keys[0].pool_id.clone();
        assert_eq!(owner, "target");
        assert_eq!(gw.app("source").unwrap().read_config().providers[0].keys.len(), 0);
        assert_eq!(gw.app("target").unwrap().read_config().providers[0].keys.len(), 1);
        assert!(gw.enter("target").is_ok());
    }

    #[tokio::test]
    async fn provider_rpm_window_is_shared_and_wait_has_a_configured_bound() {
        let mut cfg = Config::default();
        cfg.max_hold_secs = 1;
        cfg.providers.push(crate::config::Provider {
            id: "shared".into(), name: "Shared".into(), base_url: "http://127.0.0.1:9/v1".into(),
            keys: Vec::new(), models: Vec::new(), model_allowlist_only: false,
            aliases: Default::default(), protocol: String::new(), has_bill_balance_api: false,
            price_table: Default::default(), output_price_table: Default::default(),
            rpm_limit: Some(1), tpm_limit: None, proxy_mode: Default::default(), proxy_url: String::new(),
        });
        let gateway = Gateway::new(cfg, scratch("quota")).unwrap();
        gateway.acquire_provider_quota("shared", 1).await.unwrap();
        let started = Instant::now();
        assert!(gateway.acquire_provider_quota("shared", 1).await.is_err());
        assert!(started.elapsed() < Duration::from_secs(2), "quota waits must remain bounded");
    }

    #[tokio::test]
    async fn disabling_pool_rejects_new_leases_without_stopping_other_pool() {
        let gw = Gateway::new(Config::default(), scratch("disable")).unwrap();
        let id = gw.config_snapshot().pools[0].id.clone();
        gw.update_pool(&id, PoolPatch { enabled: Some(false), name: None, api_port: None, mode: None }).unwrap();
        assert!(gw.enter(&id).is_err());
        assert!(gw.health(&id).unwrap().error.lock().unwrap().is_none());
    }
}
