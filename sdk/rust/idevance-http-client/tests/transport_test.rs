//! Transport-level contract tests for WP-LMMS-RUST-SDK-FIX1 (+ review-fix):
//!
//! - F-02: retry policy — only GET is retried by default; POST/PUT/DELETE
//!   require the explicit `retry_non_get` opt-in; `retry_count = 0`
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
//!
//! Fake-server lifecycle (review-fix R1): the server keeps listening beyond
//! its scripted responses for a controllable observation window, counts
//! *every* accepted connection (scripted or not), and is shut down + joined
//! explicitly so that the final count is read race-free. This is what makes
//! the no-retry assertions able to actually FAIL on an erroneous retry —
//! `fake_server_observes_connections_beyond_scripted_responses` below is the
//! reverse self-validation that the server really catches extra connections.

use idevance_http_client::client::IdevanceWebClient;
use idevance_http_client::options::IdevanceHttpOptions;
use idevance_http_client::transport::{HttpTransport, ReqwestTransport};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HTTP_OK: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";

/// Minimal TCP fake server run on a background thread.
///
/// Each accepted connection is served with the next response from the script
/// (an empty scripted response means "close the connection immediately
/// without writing anything" — a connection-level failure for the in-flight
/// request, which is what reqwest sees as a transport error eligible for
/// retry).
///
/// After the script is exhausted the server **keeps listening** until
/// [`FakeServer::shutdown`]: every extra connection is accepted, counted, and
/// closed. Under the previous design the listener exited once the script ran
/// out, so an erroneous extra retry hit connection-refused *outside* the
/// server's view and a `count == 1` assertion could pass even though a retry
/// had happened (false negative). Now an extra retry is observed, the count
/// changes, and the assertion fails.
///
/// `shutdown()` stops the accept loop, joins the server thread, and returns
/// the final count — after it returns the observation window is closed and
/// the count can no longer change, so assertions on it are race-free. Joining
/// also guarantees no listener thread leaks into other tests, and a panicked
/// server thread (e.g. an accept failure) surfaces as a test failure instead
/// of passing silently.
struct FakeServer {
    url: String,
    connections: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl FakeServer {
    fn new(responses: Vec<Vec<u8>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake server");
        let addr = listener.local_addr().expect("local addr");
        listener
            .set_nonblocking(true)
            .expect("set listener non-blocking");
        let connections = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (counter, stop_flag) = (Arc::clone(&connections), Arc::clone(&stop));
        let handle = std::thread::spawn(move || {
            let mut script = responses.into_iter();
            // Non-blocking accept polled at 1 ms so the stop flag is honored
            // promptly. Sleeps are never the only synchronization device:
            // tests synchronize through shutdown() → join.
            while !stop_flag.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        // Count FIRST, before touching the socket: even a
                        // connection we then have to drop must be observable.
                        counter.fetch_add(1, Ordering::SeqCst);
                        // Windows: the accepted socket INHERITS the
                        // listener's non-blocking mode (unlike POSIX), which
                        // made the request-head read and the response write
                        // fail intermittently with WouldBlock — silently
                        // dropping scripted responses (flaky). Restore
                        // blocking mode explicitly.
                        let _ = stream.set_nonblocking(false);
                        // Bound the request-head read so a wedged client
                        // cannot hang the server thread forever.
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        // Drain the request head so the client's write
                        // completes before we answer (prevents EPIPE on some
                        // platforms).
                        let mut buf = [0u8; 4096];
                        let _ = stream.read(&mut buf);
                        match script.next() {
                            // Scripted connection-level fault: close without
                            // writing.
                            Some(response) if response.is_empty() => drop(stream),
                            Some(response) => {
                                let _ = stream.write_all(&response);
                                let _ = stream.flush();
                            }
                            // Script exhausted: the connection was already
                            // counted above; close it so an unexpected retry
                            // still fails instead of hanging.
                            None => drop(stream),
                        }
                    }
                    // No pending connection yet — brief park, then re-check
                    // the stop flag.
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    // Listener failure must fail the test, not pass silently.
                    Err(e) => panic!("fake server accept failed: {e}"),
                }
            }
        });
        Self {
            url: format!("http://{addr}"),
            connections,
            stop,
            handle: Some(handle),
        }
    }

    /// Snapshot of the current count. For assertions, prefer [`Self::shutdown`]
    /// which closes the observation window first (race-free final value).
    fn count(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    /// Stop the accept loop, join the server thread, and return the FINAL
    /// connection count. This closes the observation window: no further
    /// connection can be accepted afterwards.
    fn shutdown(mut self) -> usize {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            // A panicked server thread (listener failure) must fail the test.
            handle.join().expect("fake server thread panicked");
        }
        self.count()
    }
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        // Fallback for assertion failures that `panic!` before shutdown():
        // stop the loop and join so no listener thread or socket leaks into
        // other tests. (Explicit shutdown() in each test remains the primary
        // contract; this only guards the panic path.)
        if let Some(handle) = self.handle.take() {
            self.stop.store(true, Ordering::SeqCst);
            let _ = handle.join();
        }
    }
}

fn transport(retry_count: u32, retry_non_get: bool) -> Arc<ReqwestTransport> {
    let options = IdevanceHttpOptions {
        retry_count,
        retry_non_get,
        connect_timeout: Duration::from_secs(2),
        read_timeout: Duration::from_secs(2),
        ..IdevanceHttpOptions::default()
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

    // Close the observation window, THEN assert: if any unexpected extra
    // connection happened before shutdown, the count would exceed 2.
    let total = server.shutdown();
    assert_eq!(total, 2, "one initial attempt + one retry, nothing more");
}

#[tokio::test]
async fn post_does_not_retry_on_connection_error() {
    // Single scripted connection, dropped. POST must NOT be resent even
    // though retry_count allows retries — non-GET default is no-retry.
    let server = FakeServer::new(vec![Vec::new()]);
    let transport = transport(3, false);

    let err = transport
        .post_json(&server.url, None, "{}")
        .await
        .expect_err("POST must fail after the dropped connection");
    assert!(
        matches!(err, idevance_http_client::SdkError::Network(_)),
        "{err:?}"
    );

    // The server listened for the whole window; an erroneous retry would
    // have been accepted AND COUNTED (instead of hitting connection-refused
    // outside the server's view), so total == 1 after shutdown really proves
    // no second connection was ever made.
    let total = server.shutdown();
    assert_eq!(
        total, 1,
        "POST must not be resent: an extra retry would be counted"
    );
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
            matches!(err, idevance_http_client::SdkError::Network(_)),
            "{name} must fail with Network: {err:?}"
        );
        let total = server.shutdown();
        assert_eq!(
            total, 1,
            "{name} must not be resent: an extra retry would be counted"
        );
    }
}

#[tokio::test]
async fn retry_non_get_opt_in_retries_post() {
    // Explicit opt-in flips POST into retryable: fail once, succeed on
    // retry — proving the configuration is honored (not a no-op flag).
    let server = FakeServer::new(vec![Vec::new(), HTTP_OK.to_vec()]);
    let transport = transport(2, true);

    let resp = transport
        .post_json(&server.url, None, "{}")
        .await
        .expect("opted-in POST must retry to success");
    assert_eq!(resp.status, 200);

    let total = server.shutdown();
    assert_eq!(total, 2, "opted-in POST must be retried exactly once");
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
        matches!(err, idevance_http_client::SdkError::Network(_)),
        "{err:?}"
    );

    let total = server.shutdown();
    assert_eq!(total, 1, "no retry attempt may be made");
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
        matches!(err, idevance_http_client::SdkError::Network(_)),
        "{err:?}"
    );

    let total = server.shutdown();
    assert_eq!(total, 3, "1 initial + exactly retry_count retries");
}

/// Reverse self-validation of the fake server (review-fix R1 §3.4): prove the
/// server doesn't merely *tolerate* extra connections but actually *catches*
/// and counts them. Under the old lifecycle this exact scenario was the false
/// negative: with one scripted fault and `retry_count = 2`, attempts 2 and 3
/// hit connection-refused outside the server's view and the count stayed at 1.
#[tokio::test]
async fn fake_server_observes_connections_beyond_scripted_responses() {
    // Script holds exactly ONE fault; a GET with retry_count=2 performs
    // 1 initial attempt + 2 retries = 3 connections. Attempts 2 and 3 have
    // no scripted response and must still be observed and counted.
    let server = FakeServer::new(vec![Vec::new()]);
    let transport = transport(2, false);

    let err = transport
        .get(&server.url, None)
        .await
        .expect_err("every attempt ends in a fault or an exhausted-script close");
    assert!(
        matches!(err, idevance_http_client::SdkError::Network(_)),
        "{err:?}"
    );

    let total = server.shutdown();
    assert_eq!(
        total, 3,
        "server must observe 1 initial + 2 unscripted retry connections"
    );
    let observed_extra = total - 1; // the script only contained one fault
    assert!(
        observed_extra > 0,
        "fake server must observe connections beyond its scripted responses"
    );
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
    ) -> Result<idevance_http_client::transport::HttpResponse, idevance_http_client::SdkError> {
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
    // 4xx/5xx bodies must survive at the transport layer (raw `HttpResponse`)
    // so upstream callers can inspect or log them if they choose. The shared
    // classifier `classify_status_error` never retains them in public error
    // `details` — see `classify_status_test.rs` for the redaction contract.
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
        idevance_http_client::SdkError::Network(msg) => {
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

    let total = server.shutdown();
    assert_eq!(
        total, 1,
        "retry_count=0: the single connection is the whole window"
    );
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
        matches!(err, idevance_http_client::SdkError::Network(ref m) if m.contains("HTTP 404")),
        "truncated 404 body must surface as Network with status context: {err:?}"
    );

    let total = server.shutdown();
    assert_eq!(total, 1);
}

#[tokio::test]
async fn client_level_builder_exposes_retry_policy() {
    // Builder-level wiring for the explicit opt-in (public API contract).
    let client = IdevanceWebClient::builder()
        .retry_count(2)
        .retry_non_get(true)
        .build()
        .expect("build client");
    assert!(client.options().retry_non_get);

    let client = IdevanceWebClient::builder().build().expect("build client");
    assert!(
        !client.options().retry_non_get,
        "default must be off: only GET retries"
    );
}

// HTTP-04 F1: token-style POST requests must not follow redirects.
#[tokio::test]
async fn post_form_does_not_follow_redirects() {
    let target = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_string("reached-target"))
        .mount(&target)
        .await;

    let source = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(307)
                .insert_header("Location", format!("{}/credential-target", target.uri())),
        )
        .mount(&source)
        .await;

    let transport = transport(0, false);
    let response = transport
        .post_form(
            &source.uri(),
            &std::collections::HashMap::from([(
                "client_secret".to_string(),
                "DO_NOT_FORWARD_SENTINEL".to_string(),
            )]),
        )
        .await
        .expect("redirect response should be surfaced, not followed");
    assert_eq!(response.status, 307);
    assert_eq!(response.body, "");
    assert!(target.received_requests().await.unwrap().is_empty());
}

// HTTP-04 F3: text response buffering is bounded while chunks are consumed.
#[tokio::test]
async fn text_response_over_one_mib_is_rejected() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'x'; 1024 * 1024 + 1]))
        .mount(&server)
        .await;

    let err = transport(0, false)
        .get(&server.uri(), None)
        .await
        .expect_err("oversized text response must be rejected");
    let rendered = format!("{err:?} {err}");
    assert!(rendered.contains("exceeds") || rendered.contains("failed"));
    assert!(!rendered.contains(&"x".repeat(128)));
}

#[tokio::test]
async fn text_response_at_one_mib_is_accepted() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'x'; 1024 * 1024]))
        .mount(&server)
        .await;

    let response = transport(0, false)
        .get(&server.uri(), None)
        .await
        .expect("response at exact limit should succeed");
    assert_eq!(response.body.len(), 1024 * 1024);
}

#[tokio::test]
async fn chunked_text_response_over_one_mib_is_rejected_without_content_length() {
    let payload = "x".repeat(1024 * 1024 + 1);
    let chunk_size = format!("{:X}", payload.len());
    let wire = format!(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{}\r\n{}\r\n0\r\n\r\n",
        chunk_size, payload
    );
    let server = FakeServer::new(vec![wire.into_bytes()]);
    let err = transport(0, false)
        .get(&server.url, None)
        .await
        .expect_err("chunked response over the limit must fail");
    let rendered = format!("{err:?} {err}");
    assert!(rendered.contains("limit") || rendered.contains("exceeds"));
    let total = server.shutdown();
    assert_eq!(total, 1);
}

// HTTP-04 F3 compatibility: this crate does not enable reqwest's `charset`
// feature, so `response.text()` decodes with `String::from_utf8_lossy`.
// Malformed bytes become U+FFFD and no BOM/charset conversion is performed.
#[tokio::test]
async fn invalid_utf8_text_response_is_lossy_decoded() {
    let server = MockServer::start().await;
    let body = b"prefix-\xff\xfe-suffix".to_vec();
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
        .mount(&server)
        .await;

    let response = transport(0, false)
        .get(&server.uri(), None)
        .await
        .expect("invalid UTF-8 must decode lossily, not surface as Network");
    assert_eq!(response.body, "prefix-\u{FFFD}\u{FFFD}-suffix");
}

#[tokio::test]
async fn valid_utf8_text_response_is_unchanged() {
    let server = MockServer::start().await;
    let body = "héllo 世界 — ok";
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .mount(&server)
        .await;

    let response = transport(0, false)
        .get(&server.uri(), None)
        .await
        .expect("valid UTF-8 response must succeed");
    assert_eq!(response.body, body);
}

#[tokio::test]
async fn utf8_bom_is_preserved_as_in_legacy_text_decoding() {
    // With `charset` disabled, reqwest's `text()` uses from_utf8_lossy and
    // does not strip the BOM — preserve that exact behavior.
    let server = MockServer::start().await;
    let mut body = vec![0xEF, 0xBB, 0xBF];
    body.extend_from_slice(b"payload");
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
        .mount(&server)
        .await;

    let response = transport(0, false)
        .get(&server.uri(), None)
        .await
        .expect("BOM-prefixed response must succeed");
    assert_eq!(response.body, "\u{FEFF}payload");
}

#[tokio::test]
async fn invalid_utf8_oversized_text_response_is_still_rejected() {
    // Lossy decoding must not weaken the 1 MiB collection bound: the check
    // runs on raw bytes before any decoding happens.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![0xFF; 1024 * 1024 + 1]))
        .mount(&server)
        .await;

    let err = transport(0, false)
        .get(&server.uri(), None)
        .await
        .expect_err("invalid UTF-8 does not exempt the size limit");
    let rendered = format!("{err:?} {err}");
    assert!(
        rendered.contains("limit") || rendered.contains("exceeds") || rendered.contains("failed")
    );
    assert!(!rendered.contains(&"\u{FFFD}".repeat(64)));
}

#[tokio::test]
async fn oversized_text_error_does_not_include_response_body() {
    let sentinel = "SERVER_BODY_SENTINEL_DO_NOT_LEAK";
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string(sentinel.repeat(40_000)))
        .mount(&server)
        .await;

    let err = transport(0, false)
        .get(&server.uri(), None)
        .await
        .expect_err("oversized text response must be rejected");
    let rendered = format!("{err:?} {err}");
    assert!(
        !rendered.contains(sentinel),
        "error leaked response body: {rendered}"
    );
}
