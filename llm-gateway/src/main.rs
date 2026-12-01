mod admin;
mod balance;
mod config;
mod free_catalog;
mod logger;
mod protocol;
mod proxy;
mod state;
mod stats;
mod strategy;
mod tokenizer;
mod ui;

use axum::routing::{delete, get, post, put};
use axum::Router;
use state::App;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Config locations (config-relocation consensus, 2026-12):
///   1. `<exe dir>/gateway.json` — the portable-exe home. Everything the
///      gateway writes (config, stats, log, .bak) lives beside the exe, and
///      the gateway writes ONLY this one active path.
///   2. `%LOCALAPPDATA%/sakura-llmgateway/gateway.json` — the per-user
///      fallback from the era when the exe dir could be unwritable. A config
///      found here is MIGRATED to the exe side at startup (verbatim bytes).
///   3. `./gateway.json` (cwd) — LEGACY one-time rescue only: consulted when
///      1+2 hold nothing usable; if it loads it also migrates to the exe
///      side. After that cwd never participates. Android (`--config` from
///      GatewayService) and start.bat (`cd %~dp0` + `--config`) always pass
///      an explicit path and never reach here.
struct ConfigPaths {
    exe: Option<PathBuf>,
    user_data: PathBuf,
    cwd: PathBuf,
}

fn config_paths() -> ConfigPaths {
    let exe = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join("gateway.json")));
    let data_dir = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("sakura-llmgateway");
    let _ = std::fs::create_dir_all(&data_dir);
    ConfigPaths {
        exe,
        user_data: data_dir.join("gateway.json"),
        cwd: PathBuf::from("gateway.json"),
    }
}

/// Why the implicit config search produced no usable config: the file a reader
/// should look at, plus a label and detail for the startup banner. "Unreadable"
/// (a damaged file) and "not writable" (a denied directory) send the operator to
/// completely different fixes, so they must never be reported as each other.
#[derive(Debug)]
struct ConfigFailure {
    path: PathBuf,
    label: &'static str,
    detail: String,
}

/// Load the config, resolving the active location per the search order:
/// exe side → user-data side → legacy cwd rescue → create at the exe side.
/// Within each location the file itself is tried first, then its own
/// gateway.json.bak (Config::load's local recovery) — a damaged file must
/// exhaust its local backup before the search moves on. A config found at
/// step 2 or 3 migrates to the exe side; a config already at the exe side
/// wins as-is (a stale user-data copy is never silently relocated INTO the
/// exe side over a good exe-side file).
fn resolve_config(paths: &ConfigPaths) -> Result<(config::Config, PathBuf), ConfigFailure> {
    let mut first_err: Option<(PathBuf, String)> = None;
    // The first damaged location is the one the banner should point at.
    let mut remember = |p: &Path, e: String| {
        if first_err.is_none() {
            first_err = Some((p.to_path_buf(), e));
        }
    };

    // 1. exe side: exists (even damaged) → it is the home; damaged falls
    //    through to 2 (which may heal it from a user-data copy).
    if let Some(exe) = &paths.exe {
        if exe.exists() {
            match config::Config::load(exe) {
                Ok(cfg) => return Ok((cfg, exe.clone())),
                Err(e) => {
                    remember(exe, format!("failed to load config {}: {e}", exe.display()));
                }
            }
        }
    }
    // 2. user-data side: found here → migrate to the exe side.
    if paths.user_data.exists() {
        match config::Config::load(&paths.user_data) {
            Ok(cfg) => {
                let active = migrate_to(paths, &paths.user_data, "user data dir");
                return Ok((cfg, active));
            }
            Err(e) => {
                remember(&paths.user_data, format!("failed to load config {}: {e}", paths.user_data.display()));
            }
        }
    }
    // 3. legacy cwd rescue: both primary locations hold nothing usable.
    if paths.cwd.exists() {
        match config::Config::load(&paths.cwd) {
            Ok(cfg) => {
                let active = migrate_to(paths, &paths.cwd, "working dir (legacy)");
                return Ok((cfg, active));
            }
            Err(e) => {
                remember(&paths.cwd, format!("failed to load config {}: {e}", paths.cwd.display()));
            }
        }
    }
    // 4. Files exist somewhere but every one of them is damaged (own .bak
    //    included): report, never create over a damaged file.
    if let Some((path, detail)) = first_err {
        return Err(ConfigFailure { path, label: "UNREADABLE", detail });
    }
    // 5. Nothing exists anywhere → create at the exe side, else user data.
    let mut errors = Vec::new();
    for p in paths.exe.iter().chain(std::iter::once(&paths.user_data)) {
        match config::Config::load(p) {
            Ok(c) => return Ok((c, p.clone())),
            Err(e) => errors.push(format!("{}: {e}", p.display())),
        }
    }
    Err(ConfigFailure {
        path: paths.user_data.clone(),
        label: "NOT WRITABLE",
        detail: format!(
            "no writable config location (tried {}), cwd={}: {}",
            paths.exe.iter().count() + 1,
            std::env::current_dir()
                .map(|d| d.display().to_string())
                .unwrap_or_else(|_| "?".into()),
            errors.join(" | ")
        ),
    })
}

/// Move a just-loaded config to the exe side so the gateway has exactly one
/// active config next to the exe. Verbatim bytes (write_atomic): the file
/// also carries the `stats` block, and re-serializing would zero the
/// historical token counters (the same rule as .bak recovery). Best-effort:
/// on failure the found file stays the active config (a warning says so) and
/// the next startup tries again. The old file is never deleted — it becomes
/// a rescue copy for downgrades and manual recovery.
fn migrate_to(paths: &ConfigPaths, from: &Path, from_label: &str) -> PathBuf {
    let Some(target) = paths.exe.as_ref().filter(|t| *t != from) else {
        return from.to_path_buf();
    };
    let raw = match std::fs::read_to_string(from) {
        Ok(r) => r,
        Err(_) => return from.to_path_buf(), // raced away? stay put
    };
    match config::write_atomic(target, &raw) {
        Ok(()) => {
            eprintln!(
                "[gateway] config migrated: {} -> {} (from {from_label}; the old file stays in place)",
                from.display(),
                target.display()
            );
            target.clone()
        }
        Err(e) => {
            eprintln!(
                "[gateway] WARNING: could not migrate config {} -> {}: {e} — using {} as the active config",
                from.display(),
                target.display(),
                from.display()
            );
            from.to_path_buf()
        }
    }
}

/// Startup failure a user may need to read: log it (exe dir, else %TEMP%) and,
/// when attached to a terminal (double-click), wait for Enter so the window
/// doesn't vanish before the message can be seen. Never waits when stdio is
/// redirected (service/CI/`start.bat` piping).
fn fatal(msg: &str) -> ! {
    eprintln!("[gateway] {msg}");
    let mut written: Option<PathBuf> = None;
    let mut targets: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            targets.push(dir.join("startup-error.log"));
        }
    }
    let data_dir = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("sakura-llmgateway");
    let _ = std::fs::create_dir_all(&data_dir);
    targets.push(data_dir.join("startup-error.log"));
    for t in targets {
        if std::fs::write(&t, format!("{msg}\n")).is_ok() {
            written = Some(t);
            break;
        }
    }
    match written {
        Some(p) => eprintln!("[gateway] details written to {}", p.display()),
        None => eprintln!("[gateway] could not write a startup log anywhere"),
    }
    eprintln!(
        "[gateway] hint: run from a writable folder (e.g. Desktop/Documents), or pass \
         --config <writable path>\\gateway.json"
    );
    use std::io::IsTerminal;
    if std::io::stdin().is_terminal() {
        eprintln!("[gateway] press Enter to close this window…");
        let mut buf = String::new();
        let _ = std::io::stdin().read_line(&mut buf);
    }
    std::process::exit(1);
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let explicit = args
        .iter()
        .position(|a| a == "--config")
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from);

    // Print where we are running from: with three candidate config locations the
    // diagnostics must show which one was actually used (and the CWD/exe path
    // make a permission problem obvious at a glance).
    eprintln!(
        "[gateway] cwd:  {}",
        std::env::current_dir()
            .map(|d| d.display().to_string())
            .unwrap_or_else(|_| "?".into())
    );
    if let Ok(exe) = std::env::current_exe() {
        eprintln!("[gateway] exe:  {}", exe.display());
    }

    // Never refuse to start because the config file cannot be written: a local
    // gateway that runs with an in-memory config is far more useful than a
    // window that flashes an "access denied" and quits (seen on machines where
    // the exe's folder denies file creation). Persistence is the only loss, and
    // the warning says so.
    let mut failure: Option<ConfigFailure> = None;
    let (cfg, config_path) = match &explicit {
        Some(p) => match config::Config::load(p) {
            Ok(c) => (c, p.clone()),
            Err(e) => fatal(&format!("failed to load config {}: {e}", p.display())),
        },
        None => match resolve_config(&config_paths()) {
            Ok((c, p)) => (c, p),
            Err(f) => {
                eprintln!("[gateway] WARNING: {}", f.detail);
                eprintln!(
                    "[gateway] WARNING: running on the built-in defaults in memory — providers, \
                     keys and settings added now will be LOST on exit."
                );
                match f.label {
                    "UNREADABLE" => eprintln!(
                        "[gateway] WARNING: the config file exists but cannot be read; fix or \
                         delete it (a gateway.json.bak beside it is picked up automatically), or \
                         pass --config <path>."
                    ),
                    _ => eprintln!(
                        "[gateway] WARNING: to persist, put a writable gateway.json next to the \
                         exe, move the exe to a writable folder, or pass --config <path>."
                    ),
                }
                let path = f.path.clone();
                failure = Some(f);
                (config::Config::default(), path)
            }
        },
    };

    println!(
        "[gateway] config file: {}{}",
        config_path.display(),
        match &failure {
            None => "",
            Some(f) => match f.label {
                "UNREADABLE" => " (UNREADABLE — built-in defaults in memory)",
                _ => " (NOT WRITABLE — built-in defaults in memory)",
            },
        }
    );
    // Bound ports are printed after binding (they may differ from config if the
    // configured port was occupied and the fallback walked to a free one).
    if cfg.auth.enabled {
        println!("[gateway] auth:       ENABLED ({} keys)", cfg.auth.keys.len());
    } else {
        println!("[gateway] auth:       disabled");
    }

    // Runtime log: next to the config when writable, else under %LOCALAPPDATA%.
    // Everything the gateway reports (rotation, cooldowns, fallback counting) is
    // appended here so a closed console doesn't lose the evidence.
    let mut log_path = config_path.with_file_name("sakura-gateway.log");
    if std::fs::OpenOptions::new().create(true).append(true).open(&log_path).is_err() {
        let dir = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("sakura-llmgateway");
        let _ = std::fs::create_dir_all(&dir);
        log_path = dir.join("sakura-gateway.log");
    }
    logger::init(log_path);

    let app = Arc::new(App::new(cfg, config_path));

    // Local OpenAI-compatible API
    let api = Router::new()
        .route("/v1/chat/completions", post(proxy::chat_completions))
        .route("/v1/messages", post(proxy::anthropic_messages))
        .route("/v1/messages/count_tokens", post(proxy::anthropic_count_tokens))
        .route("/v1/models", get(proxy::list_models))
        // axum's `Json` extractor caps bodies at 2 MiB by default — that rejects
        // long-context requests (≈500 K tokens already overflows) and any request
        // carrying a base64 image. Lift it: the upstream enforces its own limits.
        .layer(axum::extract::DefaultBodyLimit::disable())
        .with_state(app.clone());

    // Admin REST API + Web UI
    let admin = Router::new()
        .route("/", get(ui::index))
        .route("/static/{*name}", get(ui::asset))
        .route("/api/themes", get(ui::list_themes))
        .route("/themes/{id}/{*path}", get(ui::theme_asset))
        .route("/api/providers", get(admin::list_providers).post(admin::create_provider))
        .route(
            "/api/providers/{id}",
            put(admin::update_provider).delete(admin::delete_provider),
        )
        .route("/api/providers/{id}/price-table", put(admin::update_price_table))
        .route("/api/providers/{id}/rate-limits", put(admin::set_rate_limits))
        .route("/api/providers/{id}/models", post(admin::add_model))
        .route(
            "/api/providers/{id}/models/{model_id}",
            delete(admin::delete_model).put(admin::toggle_model),
        )
        .route("/api/providers/{id}/models/import", post(admin::import_models))
        .route(
            "/api/providers/{id}/models/{model_id}/context-length",
            put(admin::set_model_context),
        )
        .route(
            "/api/providers/{id}/models/{model_id}/supports-images",
            put(admin::set_model_images),
        )
        .route(
            "/api/providers/{id}/upstream-models",
            get(admin::upstream_models),
        )
        .route("/api/providers/{id}/keys", post(admin::add_key))
        .route("/api/providers/{id}/keys/{key_id}", delete(admin::delete_key).put(admin::update_key_seed))
        .route("/api/keys/{key_id}/cooldown", delete(admin::clear_key_cooldown))
        .route("/api/providers/{id}/aliases", post(admin::set_alias))
        .route(
            "/api/providers/{id}/aliases/{alias}",
            delete(admin::delete_alias),
        )
        .route("/api/settings", put(admin::update_settings))
        .route("/api/strategy", get(admin::get_strategy))
        .route("/api/strategy/dry-run", post(admin::strategy_dry_run))
        .route("/api/proxy/test", post(admin::proxy_test))
        .route(
            "/api/model-groups",
            get(admin::list_model_groups).put(admin::update_model_groups),
        )
        .route("/api/status", get(admin::status))
        .route("/api/stats", get(admin::get_stats))
        .route("/api/config/export", get(admin::export_config))
        .route("/api/config/import", post(admin::import_config))
        .route("/api/config/import-legacy", post(admin::import_legacy_config))
        .route("/api/free-catalog", get(free_catalog::get_catalog))
        .route("/api/free-catalog/refresh", post(free_catalog::refresh_catalog))
        // CSRF guard (bug-ledger 九-3): a present `Origin` must be loopback —
        // a cross-site page driving the local console (read keys via
        // /api/config/export, rewrite config, delete keys) is rejected;
        // origin-less clients (curl, scripts) keep working. See
        // admin::origin_guard.
        .layer(axum::middleware::from_fn(admin::origin_guard))
        .with_state(app.clone());

    // Background flushers: stats.json every 5s; gateway.json debounced 10s after the
    // last learned-cooldown change (so 429 storms don't churn the config file).
    let stats_app = app.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            stats_app.flush_stats();
        }
    });
    let config_app = app.clone();
    tokio::spawn(async move {
        let mut last_change: Option<std::time::Instant> = None;
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            config_app.flush_config_if_due(&mut last_change);
        }
    });
    // Flush stats on shutdown is best-effort: the 5s loop bounds the loss.

    // Background bill-balance poller (strategy §2.2 `bill_balance`, decisions
    // ③A/④A): every 60s, poll Tier-A providers flagged has_bill_balance_api,
    // normalize to USD, cache via set_bill_balance. Off the request hot path.
    let balance_app = app.clone();
    tokio::spawn(async move {
        loop {
            balance::poll_all(&balance_app).await;
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        }
    });

    // Bind with a transient-retry + free-port fallback. A stale twin process
    // (e.g. the Android service racing a restart) may hold the ports for a few
    // seconds — retry the configured port briefly for that. A PERMANENT occupant
    // (another gateway instance, or anything else on the port) used to crash the
    // gateway; now, after the retry window, we walk up (preferred+1, +2, …) and
    // bind the first free port — never crash on AddrInUse. Returns the listener
    // and the port it actually bound.
    async fn bind_with_fallback(preferred: u16) -> std::io::Result<(tokio::net::TcpListener, u16)> {
        // Retry window ~4s total: long enough for a stale twin to release the
        // port (Android service racing a restart), short enough that a genuinely
        // occupied port falls back fast — the old 17.5s budget made a
        // double-click next to a running instance look like a hang (17s × 2
        // ports before the UI port even started binding).
        let mut delay = std::time::Duration::from_millis(300);
        for _ in 0..5 {
            match tokio::net::TcpListener::bind(("127.0.0.1", preferred)).await {
                Ok(l) => return Ok((l, preferred)),
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(std::time::Duration::from_secs(2));
                }
                Err(e) => return Err(e),
            }
        }
        // Configured port still occupied after the retry window → walk up.
        const CAP: u16 = 100;
        for off in 1..=CAP {
            let p = preferred.wrapping_add(off);
            if p == 0 {
                continue;
            }
            match tokio::net::TcpListener::bind(("127.0.0.1", p)).await {
                Ok(l) => {
                    eprintln!("[gateway] port {preferred} occupied; fell back to {p}");
                    return Ok((l, p));
                }
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => continue,
                Err(e) => return Err(e),
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::AddrInUse,
            format!("no free port in {preferred}..={}", preferred.wrapping_add(CAP)),
        ))
    }

    let cfg_api = app.read_config().api_port;
    let cfg_ui = app.read_config().ui_port;
    // Ports exhausted is a user-readable failure too (panic would flash-close).
    let (api_listener, api_port) = match bind_with_fallback(cfg_api).await {
        Ok(v) => v,
        Err(e) => fatal(&format!("failed to bind api port ({cfg_api}): {e}")),
    };
    let (ui_listener, ui_port) = match bind_with_fallback(cfg_ui).await {
        Ok(v) => v,
        Err(e) => fatal(&format!("failed to bind ui port ({cfg_ui}): {e}")),
    };
    app.bound_api_port
        .store(api_port, std::sync::atomic::Ordering::Relaxed);
    app.bound_ui_port
        .store(ui_port, std::sync::atomic::Ordering::Relaxed);

    println!("[gateway] web ui:        http://127.0.0.1:{ui_port}/");
    println!("[gateway] openai api:    http://127.0.0.1:{api_port}/v1");
    println!("[gateway] anthropic api: http://127.0.0.1:{api_port}/v1/messages");
    if api_port != cfg_api || ui_port != cfg_ui {
        eprintln!(
            "[gateway] NOTE: configured ports ({cfg_api}/{cfg_ui}) were occupied; actual ports above."
        );
    }
    println!("[gateway] ready.");
    tokio::try_join!(
        axum::serve(api_listener, api),
        axum::serve(ui_listener, admin)
    )
    .expect("server error");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cfgloc-{tag}-{}", crate::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Three injected locations (exe side / user data / legacy cwd) — each in
    /// its own subdirectory so tests can populate them independently.
    fn paths(root: &Path) -> ConfigPaths {
        for sub in ["exe", "user", "cwd"] {
            std::fs::create_dir_all(root.join(sub)).unwrap();
        }
        ConfigPaths {
            exe: Some(root.join("exe").join("gateway.json")),
            user_data: root.join("user").join("gateway.json"),
            cwd: root.join("cwd").join("gateway.json"),
        }
    }

    /// A distinct marker per location (the theme field doubles as one, same
    /// trick as the config.rs round-trip tests).
    fn write_cfg(path: &Path, marker: &str) {
        let mut cfg = Config::default();
        cfg.theme = Some(marker.to_string());
        cfg.save(path).unwrap();
    }

    fn theme_of(path: &Path) -> String {
        Config::load(path)
            .unwrap()
            .theme
            .unwrap_or_default()
    }

    #[test]
    fn exe_side_wins_as_is_and_never_relocates_a_good_file() {
        let d = scratch("exewins");
        let p = paths(&d);
        write_cfg(p.exe.as_ref().unwrap(), "exe");
        write_cfg(&p.user_data, "user");
        let (cfg, active) = resolve_config(&p).unwrap();
        assert_eq!(cfg.theme.as_deref(), Some("exe"));
        assert_eq!(active, p.exe.clone().unwrap());
        // The stale user-data copy is left exactly where it was (never deleted).
        assert_eq!(theme_of(&p.user_data), "user");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn user_data_config_migrates_to_exe_side_verbatim() {
        let d = scratch("migrate");
        let p = paths(&d);
        write_cfg(&p.user_data, "user");
        let (cfg, active) = resolve_config(&p).unwrap();
        assert_eq!(cfg.theme.as_deref(), Some("user"), "the loaded config is the user-data one");
        assert_eq!(active, p.exe.clone().unwrap(), "but the ACTIVE path is the exe side");
        // Verbatim migration: the exe-side file parses to the same content
        // (stats included — re-serializing would drop them).
        assert_eq!(theme_of(p.exe.as_ref().unwrap()), "user");
        assert!(p.user_data.exists(), "the old file stays in place");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn damaged_exe_side_is_healed_from_user_data() {
        let d = scratch("heal");
        let p = paths(&d);
        let exe = p.exe.clone().unwrap();
        write_cfg(&exe, "exe");
        let size = std::fs::metadata(&exe).unwrap().len() as usize;
        std::fs::write(&exe, vec![0u8; size]).unwrap(); // the NUL damage shape
        write_cfg(&p.user_data, "user");
        let (cfg, active) = resolve_config(&p).unwrap();
        assert_eq!(cfg.theme.as_deref(), Some("user"));
        assert_eq!(active, exe, "healed in place at the exe side");
        assert_eq!(theme_of(&exe), "user");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn cwd_rescue_when_both_primary_locations_are_empty() {
        let d = scratch("cwdrescue");
        let p = paths(&d);
        write_cfg(&p.cwd, "cwd");
        let (cfg, active) = resolve_config(&p).unwrap();
        assert_eq!(cfg.theme.as_deref(), Some("cwd"));
        assert_eq!(active, p.exe.clone().unwrap(), "rescued config migrates to the exe side");
        assert_eq!(theme_of(p.exe.as_ref().unwrap()), "cwd");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn user_data_outranks_the_cwd_rescue() {
        // Both exist: the user-data side is checked before the legacy cwd.
        let d = scratch("uservscwd");
        let p = paths(&d);
        write_cfg(&p.user_data, "user");
        write_cfg(&p.cwd, "cwd");
        let (cfg, active) = resolve_config(&p).unwrap();
        assert_eq!(cfg.theme.as_deref(), Some("user"));
        assert_eq!(active, p.exe.clone().unwrap());
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn nothing_anywhere_creates_at_the_exe_side() {
        let d = scratch("create");
        let p = paths(&d);
        let (cfg, active) = resolve_config(&p).unwrap();
        assert_eq!(cfg.theme, None, "a fresh default config");
        assert_eq!(active, p.exe.clone().unwrap());
        assert!(p.exe.as_ref().unwrap().exists(), "created on disk");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn all_damaged_is_unreadable_and_never_created_over() {
        let d = scratch("alldamaged");
        let p = paths(&d);
        let exe = p.exe.clone().unwrap();
        for path in [&exe, &p.user_data, &p.cwd] {
            std::fs::write(path, vec![0u8; 4096]).unwrap();
        }
        let err = resolve_config(&p).unwrap_err();
        assert_eq!(err.label, "UNREADABLE");
        assert_eq!(err.path, exe, "the banner points at the first damaged location");
        // Nothing was overwritten: every damaged file is still NUL.
        for path in [&exe, &p.user_data, &p.cwd] {
            assert_eq!(
                std::fs::read(path).unwrap(),
                vec![0u8; 4096],
                "damaged files must be preserved for manual repair"
            );
        }
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn unwritable_exe_side_keeps_the_user_data_config_active() {
        // exe path's parent is a FILE → any write under it fails.
        let d = scratch("unwritable");
        let p = paths(&d);
        let exe = p.exe.clone().unwrap();
        std::fs::remove_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(exe.parent().unwrap(), "not a dir").unwrap();
        write_cfg(&p.user_data, "user");
        let (cfg, active) = resolve_config(&p).unwrap();
        assert_eq!(cfg.theme.as_deref(), Some("user"));
        assert_eq!(active, p.user_data, "migration failed → the found file stays active");
        assert_eq!(theme_of(&p.user_data), "user");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn creation_falls_back_to_user_data_when_exe_side_is_unwritable() {
        let d = scratch("createfb");
        let p = paths(&d);
        let exe = p.exe.clone().unwrap();
        std::fs::remove_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(exe.parent().unwrap(), "not a dir").unwrap();
        let (cfg, active) = resolve_config(&p).unwrap();
        assert_eq!(cfg.theme, None, "fresh default");
        assert_eq!(active, p.user_data, "created at the user-data fallback");
        assert!(p.user_data.exists());
        std::fs::remove_dir_all(&d).ok();
    }
}
