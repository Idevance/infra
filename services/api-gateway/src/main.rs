mod cli;

use axum::extract::{Request, State};
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::middleware as axum_mw;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use clap::Parser;
use prometheus::{Encoder, TextEncoder};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing_opentelemetry::OpenTelemetrySpanExt;
use utoipa::OpenApi;

use api_gateway::resilience_metrics::GatewayMetricsObserver;
use api_gateway::template::Template;
use api_gateway::{
    blacklist, config as gw_config, middleware, router, routes_loader, AppState, GatewayConfig,
    RouteConfig, RouteTable, RouterConfig,
};
use cli::{Cli, Cmd};
use idevance_common_http::ResilientClient;
fn find_and_render(routes: &[RouteConfig], path_and_query: &str) -> Option<(RouteConfig, String)> {
    for r in routes {
        let up = match Template::parse(&r.upstream) {
            Ok(t) => t,
            Err(_) => continue,
        };
        let dict = match up.extract(path_and_query) {
            Ok(d) => d,
            Err(_) => continue,
        };
        let down = match Template::parse(&r.downstream) {
            Ok(t) => t,
            Err(_) => continue,
        };
        let target = match down.render(&dict) {
            Ok(s) => s,
            Err(_) => continue,
        };
        return Some((r.clone(), target));
    }
    None
}

fn load_global_config() -> GatewayConfig {
    gw_config::load_config_with_env("config/api-gateway", |k| std::env::var(k).ok())
        .expect("failed to load api-gateway config")
}

/// Load per-route rate-limit overrides from `config/api-gateway/rate-limits.toml`.
/// Falls back to `RateLimitConfig::default()` (100 rps / 200 burst) if the file
/// is missing or malformed — keeps startup non-fatal in dev / single-file deploys.
fn load_rate_limit_config() -> middleware::rate_limit::RateLimitConfig {
    const PATH: &str = "config/api-gateway/rate-limits.toml";
    match std::fs::read_to_string(PATH) {
        Ok(s) => match toml::from_str::<middleware::rate_limit::RateLimitConfig>(&s) {
            Ok(cfg) => {
                tracing::info!(
                    paths = cfg.routes.len(),
                    "loaded rate-limit overrides from {PATH}"
                );
                cfg
            }
            Err(e) => {
                tracing::warn!("{PATH} malformed ({e}); using defaults");
                middleware::rate_limit::RateLimitConfig::default()
            }
        },
        Err(_) => middleware::rate_limit::RateLimitConfig::default(),
    }
}

fn print_routes(table: &RouteTable) {
    println!("routes:");
    for r in &table.routes {
        let access = if r.deny {
            "deny"
        } else if r.public {
            "public"
        } else {
            "protected"
        };
        println!(
            "  - {}  ->  {} ({})  =>  {}",
            r.upstream, r.service, access, r.downstream,
        );
    }
}

fn do_reload(
    dir: &Path,
    swap: &arc_swap::ArcSwap<RouteTable>,
) -> Result<usize, routes_loader::LoadError> {
    let t = routes_loader::load_routes(dir)?;
    let n = t.routes.len();
    swap.store(Arc::new(t));
    Ok(n)
}

/// Resolve the routes directory. `GW_ROUTES_DIR` (env) overrides any
/// value passed via the CLI / clap default. The override lets operators
/// re-point the gateway at a new config dir (k8s ConfigMap rollout,
/// VM operator change, etc.) without rebuilding the image.
fn resolve_routes_dir(cli_routes: PathBuf) -> PathBuf {
    std::env::var_os("GW_ROUTES_DIR")
        .map(PathBuf::from)
        .unwrap_or(cli_routes)
}

#[tokio::main]
async fn main() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    idevance_common_telemetry::init_tracing("api-gateway");
    middleware::rate_limit::init_metrics();

    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Validate { routes } => match routes_loader::load_routes(&routes) {
            Ok(t) => {
                println!("OK: {} routes from {}", t.routes.len(), routes.display());
                print_routes(&t);
                std::process::exit(0);
            }
            Err(e) => {
                eprintln!("FAIL: {e}");
                std::process::exit(1);
            }
        },
        Cmd::Serve { routes, admin_port } => serve(routes, admin_port).await,
    };

    idevance_common_telemetry::shutdown();
}

async fn serve(routes_dir: PathBuf, admin_port: u16) {
    let routes_dir = resolve_routes_dir(routes_dir);
    let cfg = load_global_config();

    println!("========== api-gateway config ==========");
    println!("server.host          : {}", cfg.server.host);
    println!("server.port          : {}", cfg.server.port);
    println!("issuer               : {}", cfg.issuer);
    println!("jwks_url             : {}", cfg.jwks_url);
    println!("redis.url            : {}", cfg.redis.url);
    println!("redis.prefix         : {}", cfg.redis.prefix);
    println!("consul.address       : {}", cfg.consul_addr);
    println!("routes.dir           : {}", routes_dir.display());
    println!("admin.port           : {}", admin_port);

    if !routes_dir.exists() {
        tracing::warn!(
            "routes dir {} does not exist; creating it",
            routes_dir.display()
        );
        if let Err(e) = std::fs::create_dir_all(&routes_dir) {
            tracing::error!(
                "failed to create routes dir {}: {e}; starting with empty route table",
                routes_dir.display()
            );
        }
    }
    println!("routes.dir.exists()  : {}", routes_dir.exists());

    let table = routes_loader::load_routes(&routes_dir).unwrap_or_else(|e| {
        tracing::warn!(
            "failed to load routes from {}: {}; starting with empty route table",
            routes_dir.display(),
            e
        );
        RouteTable { routes: vec![] }
    });

    print_routes(&table);
    println!("========================================");

    let http_client = reqwest::Client::new();
    use idevance_common_jwt::{JWKSCache, JwksConfig};

    let jwks_cache = Arc::new(JWKSCache::new(
        JwksConfig {
            url: cfg.jwks_url.clone(),
            ..Default::default()
        },
        http_client.clone(),
    ));
    // Block up to 30s on startup retry + spawn periodic refresh loop.
    // Fixes docker-compose boot race: token-service may not be listening yet
    // when api-gateway comes up; previously a single failed `refresh()` was
    // warn-ignored and the cache stayed empty forever (401 on every verify).
    let jwks_shutdown = Arc::clone(&jwks_cache)
        .init_with_refresh_loop(std::time::Duration::from_secs(30))
        .await;

    let redis_conn = blacklist::connect(&cfg.redis.url)
        .await
        .expect("failed to connect to redis");
    tracing::info!("connected to redis at {}", cfg.redis.url);

    let resilient = Arc::new(ResilientClient::new(
        reqwest::Client::new(),
        cfg.resilience.clone(),
        Arc::new(GatewayMetricsObserver),
    ));
    let router_cfg = Arc::new(RouterConfig {
        resilient,
        egress_map: Arc::new(cfg.egress_map.clone()),
    });

    let route_table = Arc::new(arc_swap::ArcSwap::from_pointee(table));

    // SIGHUP handler (POSIX only)
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::hangup()) {
            Ok(mut sighup) => {
                let rt = route_table.clone();
                let dir = routes_dir.clone();
                tokio::spawn(async move {
                    while sighup.recv().await.is_some() {
                        match do_reload(&dir, &rt) {
                            Ok(n) => tracing::info!("SIGHUP reload ok: {} routes", n),
                            Err(e) => tracing::error!("SIGHUP reload failed: {e}"),
                        }
                    }
                });
                tracing::info!("SIGHUP handler installed");
            }
            Err(e) => tracing::warn!("failed to install SIGHUP handler: {e}"),
        }
    }

    let blacklist_svc = idevance_common_cache::TokenBlacklistService::new(
        Arc::new(idevance_common_cache::SharedRedisCache::new(
            redis_conn.clone(),
        )),
        cfg.redis.prefix.clone(),
    );

    let state = Arc::new(AppState {
        jwks_cache,
        perm_epoch_cache: api_gateway::perm_epoch_cache::PermEpochCache::new(
            std::time::Duration::from_secs(5),
        ),
        redis_conn,
        redis_prefix: cfg.redis.prefix.clone(),
        blacklist: blacklist_svc,
        router_cfg: router_cfg.clone(),
        route_table: route_table.clone(),
        route_limiters: {
            let rate_limit_cfg = load_rate_limit_config();
            let redis_client =
                redis::Client::open(cfg.redis.url.as_str()).expect("invalid redis url");
            let rate_limit_conn = redis::aio::ConnectionManager::new(redis_client)
                .await
                .expect("failed to create redis connection manager for rate limiter");
            middleware::rate_limit::RouteLimiterSet::new(rate_limit_conn, &rate_limit_cfg)
        },
    });

    // Phase 4.4: backfill consumer — subscribe iam.permission.changed and
    // set-if-greater perm_epoch, closing iam's direct-write fail-open window.
    {
        let conn = state.redis_conn.clone();
        let prefix = cfg.redis.prefix.clone();
        let ttl = cfg.perm_epoch_ttl_sec;
        let url = cfg.event_bus_url.clone();
        let perm_cache = state.perm_epoch_cache.clone();
        tokio::spawn(async move {
            if let Err(e) =
                api_gateway::perm_consumer::run(conn, prefix, ttl, url, perm_cache).await
            {
                tracing::warn!("perm_epoch consumer exited: {e}");
            }
        });
    }

    async fn metrics() -> axum::response::Html<String> {
        let encoder = TextEncoder::new();
        let metric_families = prometheus::gather();
        let mut buffer = Vec::new();
        encoder.encode(&metric_families, &mut buffer).unwrap();
        axum::response::Html(String::from_utf8(buffer).unwrap())
    }

    let health_route = Router::new()
        .route(
            "/health",
            get(|| async { axum::Json(serde_json::json!({"status": "ok"})) }),
        )
        .route("/metrics", get(metrics))
        .route(
            "/api-docs/openapi.json",
            get(|| async { axum::Json(api_gateway::openapi::ApiDoc::openapi()) }),
        );

    let api_routes = Router::new()
        .route(
            "/{*key}",
            get(proxy_handler)
                .post(proxy_handler)
                .put(proxy_handler)
                .patch(proxy_handler)
                .delete(proxy_handler),
        )
        .route_layer(axum_mw::from_fn_with_state(
            state.clone(),
            middleware::auth_middleware,
        ))
        .route_layer(axum_mw::from_fn_with_state(
            state.clone(),
            middleware::rate_limit::rate_limit_middleware,
        ))
        .route_layer(axum_mw::from_fn(
            idevance_common_telemetry_axum::trace_request_middleware,
        ))
        // Last-added layer runs first: reject dot-segment / backslash paths
        // before authorization and forwarding (2026-11-05 review P0-3).
        .route_layer(axum_mw::from_fn(middleware::path_sanitize_middleware))
        .without_v07_checks();

    let app = Router::new()
        .merge(health_route)
        .merge(api_routes)
        .with_state(state);

    let addr = format!("{}:{}", cfg.server.host, cfg.server.port);
    tracing::info!("api-gateway listening on {}", addr);
    let listener = tokio::net::TcpListener::bind(&addr).await.unwrap();

    // 自注册（libs/common-consul）：SERVICE_NAME 未设时为 no-op。
    let consul_guard = idevance_common_consul::consul_guard();
    tokio::spawn(async move {
        // SIGINT + SIGTERM（docker stop 走 SIGTERM；旧代码只听 ctrl_c，
        // SIGTERM 无人消费 → 超时 SIGKILL，注销路径从未真正执行）。
        idevance_common_consul::wait_for_shutdown_signal().await;
        tracing::info!("received shutdown signal");
        let _ = jwks_shutdown.send(true);
        consul_guard.deregister().await;
        std::process::exit(0);
    });

    if admin_port > 0 {
        spawn_admin_server(admin_port, routes_dir.clone(), route_table.clone()).await;
    }

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await
    .unwrap();
}

async fn spawn_admin_server(
    port: u16,
    routes_dir: PathBuf,
    route_table: Arc<arc_swap::ArcSwap<RouteTable>>,
) {
    let admin = Router::new().route(
        "/__admin/reload",
        post(move || {
            let rt = route_table.clone();
            let dir = routes_dir.clone();
            async move {
                match do_reload(&dir, &rt) {
                    Ok(n) => (
                        StatusCode::OK,
                        axum::Json(serde_json::json!({"reloaded": n})),
                    )
                        .into_response(),
                    Err(e) => (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        axum::Json(serde_json::json!({"error": e.to_string()})),
                    )
                        .into_response(),
                }
            }
        }),
    );

    let addr = format!("0.0.0.0:{}", port);
    match tokio::net::TcpListener::bind(&addr).await {
        Ok(listener) => {
            tracing::info!("admin server listening on {}", addr);
            tokio::spawn(async move {
                if let Err(e) = axum::serve(listener, admin).await {
                    tracing::error!("admin server error: {e}");
                }
            });
        }
        Err(e) => tracing::warn!("failed to bind admin server on {}: {}", addr, e),
    }
}

async fn proxy_handler(State(state): State<Arc<AppState>>, mut request: Request) -> Response {
    let path = request.uri().path().to_string();
    let query = request.uri().query().map(|q| q.to_string());
    let table = state.route_table.load();

    let (route, mut target) = match find_and_render(&table.routes, &path) {
        Some(x) => x,
        None => {
            let pq = request
                .uri()
                .path_and_query()
                .map(|pq| pq.as_str().to_string())
                .unwrap_or_else(|| path.clone());
            tracing::warn!("no route matched for path: {}", pq);
            return (StatusCode::NOT_FOUND, "unknown service").into_response();
        }
    };

    // deny 路由（内部端点隔离）：网关层直接 404，不转发上游。
    if route.deny {
        tracing::warn!(
            path = %path,
            service = %route.service,
            "denied route blocked at gateway"
        );
        return (
            StatusCode::NOT_FOUND,
            axum::Json(serde_json::json!({ "error": "not_found" })),
        )
            .into_response();
    }

    if let Some(q) = query {
        if !target.contains('?') {
            target.push('?');
            target.push_str(&q);
        } else {
            target.push('&');
            target.push_str(&q);
        }
    }

    // 注入 headers（启动期已校验合法，运行期同样 graceful）
    for (k, v) in &route.headers {
        if let (Ok(name), Ok(val)) = (k.parse::<HeaderName>(), v.parse::<HeaderValue>()) {
            request.headers_mut().insert(name, val);
        }
    }

    // Inject W3C trace context so downstream services chain into our trace.
    opentelemetry::global::get_text_map_propagator(|propagator| {
        use opentelemetry::propagation::Injector;
        struct Hd<'a>(&'a mut axum::http::HeaderMap);
        impl<'a> Injector for Hd<'a> {
            fn set(&mut self, key: &str, value: String) {
                if let (Ok(name), Ok(val)) = (
                    key.parse::<axum::http::HeaderName>(),
                    axum::http::HeaderValue::from_str(&value),
                ) {
                    self.0.insert(name, val);
                }
            }
        }
        propagator.inject_context(
            &tracing::Span::current().context(),
            &mut Hd(request.headers_mut()),
        );
    });

    router::forward_to_service(
        state.router_cfg.clone(),
        request,
        &route.service,
        &target,
        route.ws,
        route.timeout_ms,
    )
    .await
}

#[cfg(test)]
mod resolve_routes_dir_tests {
    //! These tests mutate process-global env vars. `cargo test` runs each
    //! integration test binary on a single thread by default; if you ever
    //! parallelise them, serialise env mutations via a Mutex.
    use super::resolve_routes_dir;
    use std::path::PathBuf;

    #[test]
    fn env_overrides_cli() {
        // SAFETY (test context): single-thread, env var scoped to this process.
        std::env::set_var("GW_ROUTES_DIR", "/env/override");
        let got = resolve_routes_dir(PathBuf::from("/cli/path"));
        std::env::remove_var("GW_ROUTES_DIR");
        assert_eq!(got, PathBuf::from("/env/override"));
    }

    #[test]
    fn cli_used_when_env_unset() {
        std::env::remove_var("GW_ROUTES_DIR");
        let got = resolve_routes_dir(PathBuf::from("/cli/path"));
        assert_eq!(got, PathBuf::from("/cli/path"));
    }

    #[test]
    fn empty_env_value_does_not_fall_back_to_cli() {
        std::env::set_var("GW_ROUTES_DIR", "");
        let got = resolve_routes_dir(PathBuf::from("/cli/path"));
        std::env::remove_var("GW_ROUTES_DIR");
        // var_os("") is Some("") → PathBuf::from("") → empty PathBuf.
        // Empty env var does NOT fall back; the gateway then fails to load
        // routes at "" and prints "failed to load routes" / falls back to an
        // empty RouteTable. Documented (not masked) so future operators
        // don't accidentally crash a deploy with `GW_ROUTES_DIR=`.
        assert_eq!(got, PathBuf::new());
    }
}

#[cfg(test)]
mod internal_route_isolation_tests {
    //! DEV-TASK-188 / IVP-AI-PM-NOTIFICATION-001 §4：网关必须拒绝
    //! `/v1/notification/internal` 与 `/v1/notification/internal/*`，
    //! 且不得影响通知域其它用户面路由。
    use super::find_and_render;
    use api_gateway::routes_loader::load_routes;
    use std::path::Path;

    fn production_routes() -> Vec<api_gateway::RouteConfig> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/routes");
        load_routes(&dir)
            .expect("load production gateway routes")
            .routes
    }

    #[test]
    fn notification_internal_paths_hit_deny_routes() {
        let routes = production_routes();
        for path in [
            "/v1/notification/internal",
            "/v1/notification/internal/",
            "/v1/notification/internal/notifications",
            "/v1/notification/internal/notifications/extra",
        ] {
            let (route, _target) = find_and_render(&routes, path)
                .unwrap_or_else(|| panic!("path {path} must match a deny route"));
            assert!(
                route.deny,
                "path {path} must be denied at the gateway, matched {}",
                route.upstream
            );
        }
    }

    #[test]
    fn regular_notification_paths_are_not_denied() {
        let routes = production_routes();
        for path in [
            "/v1/notification/announcements",
            "/v1/notification/unread-count",
            "/v1/notification/announcements/42/read",
            "/v1/notification/health",
            "/v1/notification/ws",
        ] {
            let (route, _target) =
                find_and_render(&routes, path).unwrap_or_else(|| panic!("path {path} must route"));
            assert!(
                !route.deny,
                "path {path} must stay reachable, matched deny route {}",
                route.upstream
            );
        }
        let (route, target) = find_and_render(&routes, "/v1/notification/unread-count").unwrap();
        assert_eq!(route.upstream, "/v1/notification/{rest}");
        assert_eq!(target, "/notification/unread-count");
    }
}
