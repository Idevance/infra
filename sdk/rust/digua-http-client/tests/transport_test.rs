//! Transport-level contract tests for WP-LMMS-RUST-SDK-FIX1:
//!
//! - F-02: retry policy — only GET is retried by default; POST/PUT/DELETE
//!   require the explicit `retry_non_idempotent` opt-in; `retry_count = 0`
//!   disables retrying entirely; repeated failures surface as `Network`.
//! - F-03: body read failures surface as `Network` with operation context —
//!   never silently substituted with an empty string — while normal and
//!   error-status bodies are preserved verbatim.
//!
//! Connection-level faults (accept-then-drop, truncated responses) cannot be
//! expressed with wiremock, which only models application-layer HTTP
//! responses, so these tests use a minimal hand-rolled TCP fake server that
//! speaks just enough HTTP/1.1 for reqwest to parse. Status-code scenarios
//! that wiremock can express use wiremock for parity with the rest of the
//! SDK test suite.

use digua_http_client::client::KudiWebClient;
use digua_http_client::options::KudiHttpOptions;
use digua_http_client::transport::{HttpTransport, ReqwestTransport};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HTTP_OK: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";

/// Minimal TCP fake server run on a background thread.
///
/// Each accepted connection is served with the next response from the list
/// (an empty response means "close the connection immediately without
/// writing anything" — i.e. a connection-level failure for the in-flight
/// request). Extra connections beyond the list are dropped.
struct FakeServer {
    url: String,
    connections: Arc<AtomicUsize>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl FakeServer {
    fn new(responses: Vec<Vec<u8>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake server");
        let addr = listener.local_addr().expect("local addr");
        let connections = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&connections);
        let handle = std::thread::spawn(move || {
            for (i, response) in responses.into_iter().enumerate() {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                counter.fetch_add(1, Ordering::SeqCst);
                if response.is_empty() {
                    // Close without answering: the in-flight request fails at
                    // the connection/read level, which is what reqwest sees
                    // as a transport error eligible for retry.
                    drop(stream);
                    continue;
                }
                // Drain the request head so the client's write completes
                // before we answer (prevents EPIPE on some platforms).
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(&response);
                let _ = stream.flush();
                let _ = i; // one-based index only needed for debugging
            }
        });
        Self {
            url: format!("http://{addr}"),
            connections,
            handle: Some(handle),
        }
    }

    fn count(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        // Closing the listener happens implicitly when dropped; joining keeps
        // the test from leaking threads and sockets into the next test.
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn transport(retry_count: u32, retry_non_idempotent: bool) -> Arc<ReqwestTransport> {
    let options = KudiHttpOptions {
        retry_count,
        retry_non_idempotent,
        connect_timeout: Duration::from_secs(2),
        read_timeout: Duration::from_secs(2),
        ..KudiHttpOptions::default()
    };
    ReqwestTransport::new(options).expect("build transport")
}

// ── F-02: retry policy ──────────────────────────────────────────────────

#[tokio::test]
async fn get_retries_on_connection_error_then_succeeds() {
    // Connection 1: accept then drop (transport failure). Connection 2: a
    // valid HTTP 200. GET must retry and surface the second response.
    let server = FakeServer::new(vec![Vec::new(), HTTP_OK.to_vec()]);
    let transport = transport(2, false);

    let resp = transport
        .get(&server.url, None)
        .await
        .expect("GET must retry to success");
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body, "ok");
    assert_eq!(server.count(), 2, "one initial attempt + one retry");
}

#[tokio::test]
async fn post_does_not_retry_on_connection_error() {
    // Single connection, dropped. POST must NOT be resent even though
    // retry_count allows retries — non-idempotent default is no-retry.
    let server = FakeServer::new(vec![Vec::new()]);
    let transport = transport(3, false);

    let err = transport
        .post_json(&server.url, None, "{}")
        .await
        .expect_err("POST must fail after the dropped connection");
    assert!(
        matches!(err, digua_http_client::SdkError::Network(_)),
        "{err:?}"
    );
    assert_eq!(server.count(), 1, "POST must not be resent");
}

#[tokio::test]
async fn put_and_delete_do_not_retry_by_default() {
    // Same contract as POST: conservative no-retry until explicitly enabled.
    for (name, send) in [("PUT", SendFn::Put), ("DELETE", SendFn::Delete)] {
        let server = FakeServer::new(vec![Vec::new()]);
        let transport = transport(3, false);
        let err = send
            .run(&transport, &server.url)
            .await
            .expect_err("{name} must fail after the dropped connection");
        assert!(
            matches!(err, digua_http_client::SdkError::Network(_)),
            "{name} must fail with Network: {err:?}"
        );
        assert_eq!(server.count(), 1, "{name} must not be resent");
    }
}

#[tokio::test]
async fn retry_non_idempotent_opt_in_retries_post() {
    // Explicit opt-in flips POST into retryable: fail once, succeed on
    // retry — proving the configuration is honored (not a no-op flag).
    let server = FakeServer::new(vec![Vec::new(), HTTP_OK.to_vec()]);
    let transport = transport(2, true);

    let resp = transport
        .post_json(&server.url, None, "{}")
        .await
        .expect("opted-in POST must retry to success");
    assert_eq!(resp.status, 200);
    assert_eq!(server.count(), 2, "opted-in POST must be retried");
}

#[tokio::test]
async fn retry_count_zero_disables_retry_even_for_get() {
    let server = FakeServer::new(vec![Vec::new()]);
    let transport = transport(0, false);

    let err = transport
        .get(&server.url, None)
        .await
        .expect_err("GET must fail with retry_count=0");
    assert!(
        matches!(err, digua_http_client::SdkError::Network(_)),
        "{err:?}"
    );
    assert_eq!(server.count(), 1, "no retry attempt may be made");
}

#[tokio::test]
async fn repeated_connection_failures_return_network_after_configured_retries() {
    // retry_count=2 → at most 1 initial + 2 retries = 3 connections, all
    // dropped; the final error must be Network.
    let server = FakeServer::new(vec![Vec::new(), Vec::new(), Vec::new()]);
    let transport = transport(2, false);

    let err = transport
        .get(&server.url, None)
        .await
        .expect_err("GET must fail after all retries");
    assert!(
        matches!(err, digua_http_client::SdkError::Network(_)),
        "{err:?}"
    );
    assert_eq!(server.count(), 3, "1 initial + exactly retry_count retries");
}

enum SendFn {
    Put,
    Delete,
}

impl SendFn {
    async fn run(
        &self,
        transport: &Arc<ReqwestTransport>,
        url: &str,
    ) -> Result<digua_http_client::transport::HttpResponse, digua_http_client::SdkError> {
        match self {
            SendFn::Put => transport.put_json(url, None, "{}").await,
            SendFn::Delete => transport.delete(url, None).await,
        }
    }
}

// ── F-03: body read semantics ───────────────────────────────────────────

#[tokio::test]
async fn empty_success_body_is_returned_as_empty_string() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/empty"))
        .respond_with(ResponseTemplate::new(200).set_body_string(""))
        .mount(&server)
        .await;

    let resp = transport(0, false)
        .get(&format!("{}/empty", server.uri()), None)
        .await
        .expect("empty body must be a normal success");
    assert_eq!(resp.status, 200);
    assert_eq!(
        resp.body, "",
        "empty body stays empty — but via a real read"
    );
}

#[tokio::test]
async fn non_empty_success_body_is_preserved() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/data"))
        .respond_with(ResponseTemplate::new(200).set_body_string("hello-payload"))
        .mount(&server)
        .await;

    let resp = transport(0, false)
        .get(&format!("{}/data", server.uri()), None)
        .await
        .unwrap();
    assert_eq!(resp.body, "hello-payload");
}

#[tokio::test]
async fn error_status_body_is_preserved_for_upstream_classification() {
    // 4xx/5xx bodies must survive so ensure_success/classify_status_error can
    // put them into SdkError::details.
    for status in [400u16, 404, 409, 429, 500] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x"))
            .respond_with(ResponseTemplate::new(status).set_body_string("boom-detail"))
            .mount(&server)
            .await;
        let resp = transport(0, false)
            .get(&format!("{}/x", server.uri()), None)
            .await
            .unwrap_or_else(|e| panic!("status {status}: transport must not fail: {e:?}"));
        assert_eq!(resp.status, status);
        assert_eq!(resp.body, "boom-detail", "error body must be preserved");
    }
}

#[tokio::test]
async fn truncated_body_read_failure_surfaces_as_network_with_context() {
    // Advertise Content-Length: 100 but send 10 bytes then close: reqwest's
    // body read fails. This must return Network (with method/URL/status
    // context), NOT an Ok(HttpResponse) with a silently-empty body.
    let body = "HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\nshort-only";
    let server = FakeServer::new(vec![body.as_bytes().to_vec()]);
    let transport = transport(0, false);

    let err = transport
        .get(&server.url, None)
        .await
        .expect_err("truncated body must be a Network error");
    match err {
        digua_http_client::SdkError::Network(msg) => {
            assert!(
                msg.contains("read response body"),
                "error must name the failed operation: {msg}"
            );
            assert!(
                msg.contains("GET"),
                "error must carry the HTTP method context: {msg}"
            );
            assert!(
                msg.contains("HTTP 200"),
                "error must carry the response status context: {msg}"
            );
        }
        other => panic!("expected Network, got {other:?}"),
    }
}

#[tokio::test]
async fn truncated_error_body_on_4xx_also_surfaces_as_network() {
    // Even on a 4xx, a body read failure is a transport failure: the SDK
    // contract keeps status-errors (server answered + body readable) and
    // network errors (body unreadable) strictly distinct.
    let body = "HTTP/1.1 404 Not Found\r\nContent-Length: 50\r\nConnection: close\r\n\r\nx";
    let server = FakeServer::new(vec![body.as_bytes().to_vec()]);
    let transport = transport(0, false);

    let err = transport
        .get(&server.url, None)
        .await
        .expect_err("must fail");
    assert!(
        matches!(err, digua_http_client::SdkError::Network(ref m) if m.contains("HTTP 404")),
        "truncated 404 body must surface as Network with status context: {err:?}"
    );
}

#[tokio::test]
async fn client_level_builder_exposes_retry_policy() {
    // Builder-level wiring for the explicit opt-in (public API contract).
    let client = KudiWebClient::builder()
        .retry_count(2)
        .retry_non_idempotent(true)
        .build()
        .expect("build client");
    assert!(client.options().retry_non_idempotent);

    let client = KudiWebClient::builder().build().expect("build client");
    assert!(
        !client.options().retry_non_idempotent,
        "default must be off: only GET retries"
    );
}
