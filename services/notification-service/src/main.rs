#![allow(dead_code)]

mod auth;
mod config;
mod consumer;
mod db;
mod error;
mod iam_client;
mod internal;
mod migration_state_route;
mod models;
mod recipient_resolver;
mod redis_cli;
mod rest;
mod scheduler;
mod service;
mod store;
mod ws;
mod ws_hub;

use axum::routing::get;
use axum::Router;
use config::AppConfig;
use db::Db;
use iam_client::IamMemberClient;
use idevance_common_http::{NoopObserver, ResilienceConfig, ResilientClient};
use idevance_common_jwt::{JWKSCache, JwksConfig, ServiceJwtCache, ServiceJwtConfig};
use prometheus::{Encoder, TextEncoder};
use redis_cli::RedisCli;
use std::sync::Arc;
use std::time::Duration;
use utoipa::OpenApi;
use utoipa_swagger_ui::SwaggerUi;
use ws_hub::WsHub;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    idevance_common_telemetry::init_tracing("notification-service");
    idevance_common_ratelimit::init_metrics("notification-service");
    // Tell rate-limit middleware which service it is (for metric labels)
    std::env::set_var("SERVICE_NAME", "notification-service");

    let cfg = AppConfig::load()?;
    // Startup config log must go through the redacting helper below — never
    // Debug/Display/serialize the whole AppConfig (it carries db/redis/event-bus
    // credentials).
    tracing::info!("{}", log_config(&cfg));

    let db = Db::connect(&cfg.mysql.url, cfg.mysql.max_connections).await?;
    db.ensure_schema().await?;
    tracing::info!("notification-service schema ensured");
    let redis = RedisCli::connect(&cfg.redis.url).await?;
    let hub = WsHub::new();

    // Phase 5-B: JWKS cache + service-jwt cache.
    let http_for_jwt = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()?;
    let jwks = Arc::new(JWKSCache::new(
        JwksConfig {
            url: std::env::var("JWKS_URL")
                .unwrap_or_else(|_| "http://token-service:8082/.well-known/jwks.json".into()),
            refresh_interval: Duration::from_secs(3600),
            request_timeout: Duration::from_secs(5),
        },
        http_for_jwt.clone(),
    ));
    // Block up to 30s on startup retry + spawn periodic refresh loop.
    // Fixes docker-compose boot race: token-service may not be listening yet
    // when this service comes up; previously a single failed `refresh()` was
    // warn-ignored and the cache stayed empty forever (401 on every verify).
    let jwks_shutdown = Arc::clone(&jwks)
        .init_with_refresh_loop(Duration::from_secs(30))
        .await;
    let service_jwt = Arc::new(ServiceJwtCache::new(
        ServiceJwtConfig {
            token_service_url: std::env::var("TOKEN_SERVICE_URL")
                .unwrap_or_else(|_| "http://token-service:8082".into()),
            bootstrap_token: std::env::var("SERVICE_BOOTSTRAP_TOKEN")
                .expect("SERVICE_BOOTSTRAP_TOKEN required"),
            caller_service_name: "notification-service".into(),
            caller_tenant: std::env::var("TENANT_ID")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(1i64),
            refresh_skew: Duration::from_secs(60),
            request_timeout: Duration::from_secs(5),
        },
        http_for_jwt,
        String::new(),
    ));

    // SJA-02: background service-JWT renewal, fed from the same shutdown
    // channel as the JWKS loop. The shutdown task sends `true` before the
    // process exits; a mint still in flight (≤ request_timeout) is abandoned
    // by `exit(0)` — harmless, recorded in the SJA-02 design.
    let _service_jwt_loop =
        notification_service::start_service_jwt_refresh_loop(service_jwt.clone(), &jwks_shutdown);

    let resilient = Arc::new(ResilientClient::new(
        reqwest::Client::new(),
        ResilienceConfig::default(),
        Arc::new(NoopObserver),
    ));
    let iam_client = Arc::new(IamMemberClient::new(
        resilient,
        cfg.iam_base_url.clone(),
        service_jwt.clone(),
    ));

    // Phase 5B-fu3: bootstrap local user membership projection from iam.
    // Must happen BEFORE the membership consumer starts, so the consumer
    // doesn't see a half-empty projection on its first events.
    if let Err(e) = service::projection::bootstrap(&db, &iam_client).await {
        tracing::error!(error = %e, "membership bootstrap failed — projection empty; consumer will heal as events flow");
        // Fail-fast alternative: return Err(e). For now, log + continue
        // (consumer will eventually fill the projection via events; readiness
        // probe should reflect degraded state separately).
    } else {
        tracing::info!("membership bootstrap complete");
    }

    let rest_state = rest::RestState {
        db: db.clone(),
        rate_limiter: idevance_common_ratelimit::RateLimiter::new(
            redis.conn.clone(),
            rest::default_limits(),
        ),
        iam_client: iam_client.clone(),
        jwks: jwks.clone(),
    };
    let ws_state = ws::WsState {
        hub: hub.clone(),
        jwks: jwks.clone(),
    };

    async fn metrics() -> axum::response::Html<String> {
        let encoder = TextEncoder::new();
        let metric_families = prometheus::gather();
        let mut buffer = Vec::new();
        encoder.encode(&metric_families, &mut buffer).unwrap();
        axum::response::Html(String::from_utf8(buffer).unwrap())
    }

    let swagger_enabled = std::env::var("SWAGGER_ENABLED")
        .map(|v| v != "false" && v != "0")
        .unwrap_or(true);

    let mut app = Router::new()
        .nest("/notification", rest::router(rest_state.clone()))
        // 内部投递端点（service-jwt，独立于用户面：不套用户限流层）：
        // POST /notification/internal/notifications（IVP-AI-PM-NOTIFICATION-001）。
        .merge(internal::router(rest_state.clone()))
        .merge(migration_state_route::routes(rest_state.clone()).layer(
            axum::middleware::from_fn_with_state(
                rest_state.clone(),
                idevance_authz::verify_aud_principal_middleware::<rest::RestState>(
                    "notification-service",
                ),
            ),
        ))
        .route("/notification/ws", get(ws::upgrade).with_state(ws_state))
        .route(
            "/health",
            get(|| async { axum::Json(serde_json::json!({"status": "ok"})) }),
        )
        .route("/metrics", get(metrics))
        .layer(axum::middleware::from_fn(
            idevance_common_telemetry_axum::trace_request_middleware,
        ));

    if swagger_enabled {
        app = app.merge(SwaggerUi::new("/swagger-ui").url(
            "/api-docs/openapi.json",
            notification_service::openapi::ApiDoc::openapi(),
        ));
        tracing::info!("swagger ui enabled at /swagger-ui");
    }

    let db_for_sched = db.clone();
    let tick = cfg.scheduler.tick_secs;
    tokio::spawn(async move {
        scheduler::run(db_for_sched, tick).await;
    });

    let db_for_consumer = db.clone();
    let outbox_repo_for_consumer = db.outbox_repo.clone();
    let event_bus_url = cfg.event_bus.url.clone();
    tokio::spawn(async move {
        if let Err(e) = consumer::run(
            db_for_consumer.pool.clone(),
            outbox_repo_for_consumer,
            event_bus_url,
        )
        .await
        {
            tracing::warn!("notification consumer exited: {}", e);
        }
    });

    let hub_for_ann = hub.clone();
    let ann_event_bus_url = cfg.event_bus.url.clone();
    tokio::spawn(async move {
        if let Err(e) = consumer::announcement_run(hub_for_ann, ann_event_bus_url).await {
            tracing::warn!("announcement consumer exited: {}", e);
        }
    });

    // Phase 5B-fu3: membership event consumer (notification.membership-events)
    let db_for_membership = db.clone();
    let membership_event_bus_url = cfg.event_bus.url.clone();
    tokio::spawn(async move {
        if let Err(e) = consumer::membership::run(db_for_membership, membership_event_bus_url).await
        {
            tracing::warn!("membership consumer exited: {}", e);
        }
    });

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

    let listener = tokio::net::TcpListener::bind(&cfg.server.http_addr).await?;
    tracing::info!("notification-service listening on {}", cfg.server.http_addr);
    axum::serve(listener, app).await?;
    Ok(())
}

/// Schemes we know how to redact and are allowed to echo back (host/port/db
/// name kept, userinfo and sensitive query values masked). Any other scheme —
/// including one that merely *parses* as an opaque `scheme:rest` URL like
/// `localhost:3306/db` — fails closed: the whole string is replaced by a
/// placeholder instead of being logged verbatim.
const REDACT_ALLOWED_SCHEMES: [&str; 8] = [
    "mysql",
    "postgres",
    "postgresql",
    "redis",
    "rediss",
    "amqp",
    "http",
    "https",
];

/// Query-parameter keys (matched case-insensitively by substring) whose values
/// must never appear in logs. Covers the well-known credential spellings
/// across drivers (password / pwd / token / secret / api_key / credential...).
/// Note: intentionally no bare "auth" — it would also match "author".
fn is_sensitive_query_key(key: &str) -> bool {
    const NEEDLES: [&str; 10] = [
        "password",
        "passwd",
        "pwd",
        "secret",
        "token",
        "api_key",
        "apikey",
        "access_key",
        "accesskey",
        "credential",
    ];
    let key = key.to_ascii_lowercase();
    NEEDLES.iter().any(|n| key.contains(n))
}

/// Redact credentials from a connection URL for logging.
///
/// - userinfo (username AND password) is replaced with `***`;
/// - sensitive query-parameter values are replaced with `***`;
/// - protocol / host / port / path / db name are preserved (non-sensitive);
/// - unparseable input or a scheme outside [`REDACT_ALLOWED_SCHEMES`] is
///   hidden wholesale (fail-closed), never echoed back.
fn redact_url(raw: &str) -> String {
    let Ok(mut u) = url::Url::parse(raw) else {
        return "<redacted: unparseable connection string>".to_string();
    };
    if !REDACT_ALLOWED_SCHEMES.contains(&u.scheme()) {
        return "<redacted: unsupported connection string>".to_string();
    }
    // A parseable URL is not necessarily a hierarchical connection URL.
    // Opaque forms such as "mysql:user:secret@host/db" have no authority,
    // so userinfo accessors cannot see the embedded credentials. Never echo
    // these values; require a host for every scheme we allow to log.
    if u.host().is_none() {
        return "<redacted: connection URL has no host>".to_string();
    }
    if !u.username().is_empty() {
        let _ = u.set_username("***");
    }
    if u.password().is_some() {
        let _ = u.set_password(Some("***"));
    }
    if u.query().is_some() {
        let pairs: Vec<(String, String)> = u.query_pairs().into_owned().collect();
        let redacted = pairs.iter().map(|(k, v)| {
            if is_sensitive_query_key(k) {
                (k.as_str(), "***")
            } else {
                (k.as_str(), v.as_str())
            }
        });
        let q = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(redacted)
            .finish();
        u.set_query(Some(&q));
    }
    u.to_string()
}

/// Build the startup config log line. Returns the full text (pure function so
/// tests can assert on exactly what would be logged); `main` feeds it to
/// `tracing::info!`. Every connection URL goes through `redact_url` — this is
/// the only permitted path for config logging at startup.
fn log_config(cfg: &AppConfig) -> String {
    format!(
        "notification-service config:\n\
         \x20 server.http_addr      : {}\n\
         \x20 mysql.url             : {} (max_connections={})\n\
         \x20 redis.url             : {}\n\
         \x20 event_bus.url         : {}\n\
         \x20 iam_base_url          : {}\n\
         \x20 consul.addr           : {} (service_name={})\n\
         \x20 scheduler.tick_secs   : {}\n\
         \x20 log.level             : {}",
        cfg.server.http_addr,
        redact_url(&cfg.mysql.url),
        cfg.mysql.max_connections,
        redact_url(&cfg.redis.url),
        redact_url(&cfg.event_bus.url),
        redact_url(&cfg.iam_base_url),
        redact_url(&cfg.consul.addr),
        cfg.consul.service_name,
        cfg.scheduler.tick_secs,
        cfg.log.level,
    )
}

#[cfg(test)]
mod config_logging_tests {
    use super::*;

    // (1) MySQL URL userinfo
    #[test]
    fn redacts_mysql_username_and_password() {
        let out = redact_url("mysql://app_user:s3cret@db-primary:3306/lmms");
        assert!(!out.contains("app_user"), "out: {out}");
        assert!(!out.contains("s3cret"), "out: {out}");
        assert!(
            out.starts_with("mysql://***:***@db-primary:3306/lmms"),
            "out: {out}"
        );
    }

    // (2) PostgreSQL URL userinfo
    #[test]
    fn redacts_postgres_username_and_password() {
        let out = redact_url("postgres://pgadmin:PgPass@pg-host:5432/lmms?sslmode=disable");
        assert!(!out.contains("pgadmin"), "out: {out}");
        assert!(!out.contains("PgPass"), "out: {out}");
        assert!(out.contains("pg-host:5432/lmms"), "out: {out}");
        assert!(out.contains("sslmode=disable"), "out: {out}");
    }

    // (3) Redis auth (empty username + password, and default:password forms)
    #[test]
    fn redacts_redis_password() {
        for raw in [
            "redis://:redis-pass@cache:6379",
            "redis://default:redis-pass@cache:6379",
            "rediss://:redis-pass@cache:6379",
        ] {
            let out = redact_url(raw);
            assert!(!out.contains("redis-pass"), "raw {raw} -> {out}");
            assert!(out.contains("cache:6379"), "raw {raw} -> {out}");
        }
    }

    // (4) Event bus (amqp) credentials
    #[test]
    fn redacts_amqp_credentials() {
        let out = redact_url("amqp://guest:guest@rabbitmq:5672/%2f");
        assert!(!out.contains("guest"), "out: {out}");
        assert!(out.contains("rabbitmq:5672"), "out: {out}");
    }

    // (5)(6)(7) sensitive query params: password / token / secret / api_key / credential
    #[test]
    fn redacts_sensitive_query_param_values() {
        let cases = [
            ("mysql://db-host/lmms?password=top-secret", "top-secret"),
            (
                "mysql://db-host/lmms?connectTimeout=1000&token=jwt-raw",
                "jwt-raw",
            ),
            ("mysql://db-host/lmms?secret=k-123&pool=1", "k-123"),
            ("mysql://db-host/lmms?api_key=ak-99", "ak-99"),
            ("mysql://db-host/lmms?credential=cred-7", "cred-7"),
        ];
        for (raw, needle) in cases {
            let out = redact_url(raw);
            assert!(!out.contains(needle), "raw {raw} -> {out}");
            assert!(out.contains("***"), "raw {raw} -> {out}");
            assert!(out.contains("db-host"), "raw {raw} -> {out}");
        }
    }

    // (8) URL without credentials keeps non-sensitive connection info intact
    #[test]
    fn keeps_non_sensitive_url_intact() {
        assert_eq!(
            redact_url("mysql://db-host:3306/lmms?useSSL=false"),
            "mysql://db-host:3306/lmms?useSSL=false"
        );
        // WHATWG normalization appends "/" to special-scheme empty paths.
        assert_eq!(redact_url("http://consul:8500"), "http://consul:8500/");
    }

    // (9) unparseable / unsupported strings fail closed, never echoed back
    #[test]
    fn unparseable_or_unsupported_url_redacted_wholesale() {
        for raw in [
            "",
            "not a url",
            "db-host:3306/lmms",              // parses as opaque scheme "db-host"
            "localhost:3306/lmms?password=p", // opaque scheme, would leak via query
            "ftp://user:pass@host/file",
            "://broken",
        ] {
            let out = redact_url(raw);
            assert_ne!(out, raw, "echoed back verbatim: {raw}");
            assert!(!out.contains("password=p"), "raw {raw} -> {out}");
            assert!(!out.contains("db-host"), "raw {raw} -> {out}");
            assert!(!out.contains("user:pass"), "raw {raw} -> {out}");
        }
    }

    #[test]
    fn opaque_urls_with_allowed_schemes_are_redacted_wholesale() {
        for raw in [
            "mysql:user:secret@host/db",
            "postgres:pgadmin:PgPass@host/db",
            "redis:default:redis-pass@cache:6379",
            "amqp:guest:guest@rabbitmq:5672/%2f",
        ] {
            let out = redact_url(raw);
            assert_ne!(out, raw, "echoed back verbatim: {raw}");
            assert!(!out.contains("secret"), "raw {raw} -> {out}");
            assert!(!out.contains("PgPass"), "raw {raw} -> {out}");
            assert!(!out.contains("redis-pass"), "raw {raw} -> {out}");
            assert!(!out.contains("guest"), "raw {raw} -> {out}");
            assert!(!out.contains("pgadmin"), "raw {raw} -> {out}");
        }
    }

    // (10) the actual startup path: log_config() output carries no credentials
    // and keeps the non-sensitive fields. main() logs exactly this text.
    #[test]
    fn startup_log_config_output_has_no_credentials() {
        let mut cfg: AppConfig = serde_yaml::from_str(config::DEFAULT_YAML).unwrap();
        cfg.mysql.url = "mysql://app_user:s3cret@db-primary:3306/lmms".into();
        cfg.redis.url = "redis://:redis-pass@cache:6379".into();
        cfg.event_bus.url = "amqp://guest:guest@rabbitmq:5672/%2f".into();
        let out = log_config(&cfg);

        for secret in ["app_user", "s3cret", "redis-pass", "guest"] {
            assert!(!out.contains(secret), "leaked {secret} in:\n{out}");
        }
        // non-sensitive connection info survives
        assert!(out.contains("db-primary:3306/lmms"), "out:\n{out}");
        assert!(out.contains("cache:6379"), "out:\n{out}");
        assert!(out.contains("rabbitmq:5672"), "out:\n{out}");
        assert!(out.contains("0.0.0.0:8083"), "out:\n{out}");
        assert!(out.contains("notification-service config:"), "out:\n{out}");
    }

    #[test]
    fn startup_log_config_handles_blank_urls_from_default_yaml() {
        // DEFAULT_YAML ships empty mysql/redis urls; logging must not panic and
        // must not echo empty strings as if they were urls.
        let cfg: AppConfig = serde_yaml::from_str(config::DEFAULT_YAML).unwrap();
        let out = log_config(&cfg);
        assert!(out.contains("notification-service config:"), "out:\n{out}");
    }
}
