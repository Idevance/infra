use audit_service::{
    config::AppConfig,
    create_state,
    db::{ensure_schema, init_pool},
    routes,
};
use idevance_common_jwt::{JWKSCache, JwksConfig};
use idevance_common_telemetry::init_tracing;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tracing::{info, warn};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    init_tracing("audit-service");
    audit_service::risk::init_metrics();

    let config = AppConfig::from_env()?;
    info!("Starting audit-service on {}", config.server_addr);

    let pool = init_pool(&config.database_url)
        .await
        .expect("Failed to initialize database pool");

    if let Err(e) = ensure_schema(&pool).await {
        warn!("ensure_schema failed: {}", e);
    }

    // Start the RabbitMQ consumer that ingests iam.* events into audit_events.
    let event_bus_url = std::env::var("EVENT_BUS_URL")
        .unwrap_or_else(|_| "amqp://guest:guest@localhost:5672/%2f".to_string());
    {
        let pool = pool.clone();
        let event_bus_url = event_bus_url.clone();
        tokio::spawn(async move {
            if let Err(e) = audit_service::consumer::run(pool, event_bus_url).await {
                warn!("audit consumer failed to start: {}", e);
            }
        });
    }

    // Phase 9: parallel consumer for the pmd.* routing-key subspace
    // (audit.pmd-events queue, pmd.# binding). Same persist() handler;
    // independent top-level reconnect loop in the consumer module.
    {
        let pool = pool.clone();
        let event_bus_url = event_bus_url.clone();
        tokio::spawn(async move {
            if let Err(e) = audit_service::consumer::run_pmd(pool, event_bus_url).await {
                warn!("pmd audit consumer failed to start: {}", e);
            }
        });
    }

    // 风控 consumer（独立队列 audit.login-risk）
    {
        let opts = audit_service::risk::RiskOptions {
            threshold: config.login_risk_threshold,
            window_secs: config.login_risk_window_secs,
        };
        let redis_url = config.redis_url.clone();
        tokio::spawn(async move {
            match audit_service::redis_cli::RedisCli::connect(&redis_url).await {
                Ok(redis) => {
                    if let Err(e) = audit_service::risk::run(redis, event_bus_url, opts).await {
                        warn!("risk consumer exited: {}", e);
                    }
                }
                Err(e) => warn!("risk consumer: redis connect failed: {}", e),
            }
        });
    }

    // Phase 5-B: JWKS cache.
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
        http_for_jwt,
    ));
    // Block up to 30s on startup retry + spawn periodic refresh loop.
    // Fixes docker-compose boot race: token-service may not be listening yet
    // when this service comes up; previously a single failed `refresh()` was
    // warn-ignored and the cache stayed empty forever (401 on every verify).
    let jwks_shutdown = Arc::clone(&jwks)
        .init_with_refresh_loop(Duration::from_secs(30))
        .await;

    let state = create_state(pool, jwks);

    let addr: SocketAddr = config.server_addr.parse().expect("Invalid server address");
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("Failed to bind");
    info!("audit-service listening on {}", addr);

    let app = routes::routes(state);

    let swagger_enabled = std::env::var("SWAGGER_ENABLED")
        .map(|v| v != "false" && v != "0")
        .unwrap_or(false);
    let app = if swagger_enabled {
        use utoipa::OpenApi;
        use utoipa_swagger_ui::SwaggerUi;
        info!("swagger ui enabled at /swagger-ui");
        app.merge(SwaggerUi::new("/swagger-ui").url(
            "/api-docs/openapi.json",
            audit_service::openapi::ApiDoc::openapi(),
        ))
    } else {
        app
    };

    // 自注册（libs/common-consul）：SERVICE_NAME 未设时为 no-op。
    let consul_guard = idevance_common_consul::consul_guard();
    tokio::spawn(async move {
        // SIGINT + SIGTERM（docker stop 走 SIGTERM；旧代码只听 ctrl_c，
        // SIGTERM 无人消费 → 超时 SIGKILL，注销路径从未真正执行）。
        idevance_common_consul::wait_for_shutdown_signal().await;
        info!("received shutdown signal, deregistering from consul");
        let _ = jwks_shutdown.send(true);
        consul_guard.deregister().await;
        std::process::exit(0);
    });

    axum::serve(listener, app).await.expect("Server error");
    Ok(())
}
