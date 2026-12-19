pub mod auth;
pub mod authz;
pub mod config;
pub mod db;
pub mod dto;
pub mod error;
pub mod mail;
pub mod middleware;
pub mod models;
pub mod openapi;
pub use idevance_common_event::outbox_archive;
pub mod routes;
pub mod service;
pub mod state;

pub use config::{load_config, load_config_with_env, Config};

/// Start the background service-JWT renewal loop for this service's
/// `ServiceJwtCache`, fed from the shared shutdown watch channel (SJA-02).
///
/// The sender must outlive the loop: `main` holds it until process
/// shutdown. Dropping it early stops the loop by design — the library
/// exits on channel closure instead of spinning (Phase A finding N-1),
/// so this is defense in depth, not the normal stop path.
pub fn start_service_jwt_refresh_loop(
    service_jwt: std::sync::Arc<idevance_common_jwt::ServiceJwtCache>,
    shutdown: &tokio::sync::watch::Sender<bool>,
) -> tokio::task::JoinHandle<()> {
    let rx = shutdown.subscribe();
    service_jwt.spawn_refresh_loop(rx)
}

// 显式引用（匿名 use）：本 crate 的方言 feature 需要转发 `idevance_common` 的
// 同名 feature（见 Cargo.toml `[features]`），而 cargo 的 unused_dependencies
// lint 不把 feature 转发计为使用，需在代码里留一个真实引用点。
use idevance_common as _;

#[cfg(test)]
mod service_jwt_refresh_wiring_tests {
    //! T-1 (SJA-02): prove the wiring helper that `main` calls actually
    //! runs the renewal loop and stops it on shutdown. Library-level only:
    //! no database, no real token-service.

    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    /// Counting origin standing in for token-service; answers every mint
    /// with a unique token and the given `expires_in` (0 = always
    /// inside the refresh window, so the loop renews every tick).
    struct CountingOrigin {
        uri: String,
        mints: Arc<AtomicUsize>,
    }

    async fn spawn_counting_origin(expires_in: u64) -> CountingOrigin {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mints = Arc::new(AtomicUsize::new(0));
        let seq = Arc::new(AtomicUsize::new(0));
        let (m2, s2) = (mints.clone(), seq.clone());
        tokio::spawn(async move {
            loop {
                let (sock, _) = match listener.accept().await {
                    Ok(x) => x,
                    Err(_) => break,
                };
                let (m, s) = (m2.clone(), s2.clone());
                tokio::spawn(async move {
                    let _ = answer(sock, expires_in, m, s).await;
                });
            }
        });
        CountingOrigin {
            uri: format!("http://{addr}"),
            mints,
        }
    }

    async fn answer(
        mut sock: TcpStream,
        expires_in: u64,
        mints: Arc<AtomicUsize>,
        seq: Arc<AtomicUsize>,
    ) -> std::io::Result<()> {
        let mut data = Vec::new();
        let mut buf = [0u8; 2048];
        loop {
            let n = sock.read(&mut buf).await?;
            if n == 0 {
                return Ok(());
            }
            data.extend_from_slice(&buf[..n]);
            if data.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
            if data.len() > 64 * 1024 {
                return Ok(());
            }
        }
        mints.fetch_add(1, Ordering::SeqCst);
        let n = seq.fetch_add(1, Ordering::SeqCst) + 1;
        let body = format!(r#"{{"access_token":"jwt-{n}","expires_in":{expires_in}}}"#);
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        sock.write_all(resp.as_bytes()).await?;
        sock.shutdown().await?;
        Ok(())
    }

    fn cache(uri: &str, skew: Duration) -> Arc<idevance_common_jwt::ServiceJwtCache> {
        Arc::new(idevance_common_jwt::ServiceJwtCache::new(
            idevance_common_jwt::ServiceJwtConfig {
                token_service_url: uri.to_string(),
                bootstrap_token: "test-bootstrap".into(),
                caller_service_name: "iam-service".into(),
                caller_tenant: 1,
                refresh_skew: skew,
                request_timeout: Duration::from_secs(2),
            },
            reqwest::Client::new(),
            String::new(), // not used on the HTTP mint path
        ))
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn start_service_jwt_refresh_loop_starts_and_stops_the_loop() {
        let origin = spawn_counting_origin(0).await;
        let c = cache(&origin.uri, Duration::from_millis(200));
        // Seed through the real request path; expires_in 0 keeps the key
        // inside the window so the loop must renew it every tick.
        let _ = c.get("token-service").await.unwrap();
        let (tx, _rx_unused) = tokio::sync::watch::channel(false);
        let handle = super::start_service_jwt_refresh_loop(c.clone(), &tx);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(
            origin.mints.load(Ordering::SeqCst) >= 2,
            "the wiring helper must have started a live renewal loop, mints={}",
            origin.mints.load(Ordering::SeqCst)
        );
        tx.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("loop must exit after shutdown")
            .unwrap();
        let stopped = origin.mints.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            origin.mints.load(Ordering::SeqCst),
            stopped,
            "no mints after shutdown"
        );
    }
}
