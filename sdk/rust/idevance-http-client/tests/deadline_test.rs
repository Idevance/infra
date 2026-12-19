//! HTTP-01 v0.3 §6.2/§6.4 与 §9-2/§9-3：所有尝试与 backoff 共享一个绝对
//! deadline；重试不得重置或延长；deadline 在 backoff 期间过期则不再尝试；
//! deadline 覆盖连接、发送、响应头与全部 body 消费。

mod common;

use common::RawServer;
use idevance_http_client::client::IdevanceWebClient;
use idevance_http_client::{Bytes, HttpRequestOptions, SdkError};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;

fn client(read_timeout_ms: u64, retry_count: u32) -> IdevanceWebClient {
    IdevanceWebClient::builder()
        .read_timeout_ms(read_timeout_ms)
        .connect_timeout_ms(2_000)
        .retry_count(retry_count)
        .build()
        .expect("build client")
}

fn assert_timeout_error(err: &SdkError) {
    assert!(
        matches!(err, SdkError::Network(m) if m == "request timed out"),
        "expected normative deadline error, got {err:?}"
    );
}

/// 重试共享一个绝对 deadline：服务器对每个连接立即断开（连接级失败，
/// 触发 GET 重试）。read_timeout=800ms、retry_count=50——若无共享
/// deadline，50 次尝试的累计 backoff（200ms+400ms+800ms+…）会远超
/// deadline；共享 deadline 下逻辑操作必须在 deadline 处终止。
#[tokio::test]
async fn retries_and_backoff_share_one_absolute_deadline() {
    let server = RawServer::start(Arc::new(|mut sock| {
        Box::pin(async move {
            // 接受连接但不回应，直接断开 → reqwest send 失败（EOF）。
            let _ = sock.shutdown().await;
        })
    }))
    .await;

    let started = Instant::now();
    let err = client(800, 50)
        .get(server.url("/flaky").as_str(), None)
        .await
        .expect_err("must terminate at the shared deadline");
    let elapsed = started.elapsed();

    assert_timeout_error(&err);
    // 必须实际发生过多次重试（不是首败即返）。
    let attempts = server.captured().len();
    assert!(
        attempts >= 2,
        "expected multiple retry attempts, got {attempts}"
    );
    // 总时长被 deadline 封顶：800ms + 进程调度 slack。
    assert!(elapsed >= Duration::from_millis(400), "elapsed {elapsed:?}");
    assert!(
        elapsed < Duration::from_millis(3_000),
        "elapsed {elapsed:?}"
    );

    server.stop().await;
}

/// deadline 覆盖缓冲响应 body 的完整收集：服务器声明 content-length=1000
/// 但只发 10 字节后停滞。get_bytes 必须在 deadline 处以规范 timeout 错误
/// 终止（若 body 阶段重置 deadline，会多等一个 read_timeout）。
#[tokio::test]
async fn buffered_bytes_deadline_covers_body_collection() {
    let server = RawServer::start(Arc::new(|mut sock| {
        Box::pin(async move {
            use tokio::io::AsyncWriteExt;
            let head = "HTTP/1.1 200 OK\r\ncontent-length: 1000\r\nconnection: close\r\n\r\n";
            let _ = sock.write_all(head.as_bytes()).await;
            let _ = sock.write_all(&[0u8; 10]).await;
            let _ = sock.flush().await;
            // 停滞：既不发剩余 body 也不关闭。
            tokio::time::sleep(Duration::from_secs(10)).await;
        })
    }))
    .await;

    let started = Instant::now();
    let err = client(600, 0)
        .get_bytes(
            server.url("/short-body").as_str(),
            None,
            &HttpRequestOptions::default(),
        )
        .await
        .expect_err("stalled body must hit the deadline");
    let elapsed = started.elapsed();

    assert_timeout_error(&err);
    assert!(elapsed >= Duration::from_millis(300), "elapsed {elapsed:?}");
    assert!(
        elapsed < Duration::from_millis(1_500),
        "elapsed {elapsed:?} — body phase must not reset the deadline"
    );

    server.stop().await;
}

/// 发送/等待响应头阶段受 deadline 约束：服务器接受请求但永不响应。
#[tokio::test]
async fn send_phase_deadline_no_response() {
    let server = RawServer::start(Arc::new(|sock| {
        Box::pin(async move {
            // 读取请求后永不响应。socket 必须被 move 进 future 持有，
            // 否则闭包返回时连接被立即关闭。
            let _held = sock;
            tokio::time::sleep(Duration::from_secs(30)).await;
        })
    }))
    .await;

    let started = Instant::now();
    let err = client(500, 0)
        .get(server.url("/stall").as_str(), None)
        .await
        .expect_err("stalled server must hit the deadline");
    let elapsed = started.elapsed();

    assert_timeout_error(&err);
    assert!(elapsed >= Duration::from_millis(300), "elapsed {elapsed:?}");
    assert!(
        elapsed < Duration::from_millis(1_500),
        "elapsed {elapsed:?}"
    );

    server.stop().await;
}

/// get_stream 的重试仅发生在响应交还之前（§6.2）：headers 未返回前的
/// 失败在共享 deadline 内重试；deadline 过期后整个操作终止。
#[tokio::test]
async fn get_stream_establishment_retries_stay_within_deadline() {
    let server = RawServer::start(Arc::new(|mut sock| {
        Box::pin(async move {
            let _ = sock.shutdown().await;
        })
    }))
    .await;

    let started = Instant::now();
    let err = client(700, 10)
        .get_stream(
            server.url("/never-headers").as_str(),
            None,
            &HttpRequestOptions::default(),
        )
        .await
        .expect_err("must terminate at the shared deadline");
    let elapsed = started.elapsed();

    assert_timeout_error(&err);
    assert!(
        elapsed < Duration::from_millis(3_000),
        "elapsed {elapsed:?}"
    );
    let attempts = server.captured().len();
    assert!(
        attempts >= 2,
        "retries before headers are permitted, got {attempts}"
    );

    server.stop().await;
}

/// post_bytes（非 GET、非重放策略）不自动重试：连接失败 → 单次尝试即
/// 返回 Network 错误，服务器只见到一次连接（§6.2：byte POST 不得静默
/// 变为可重试）。
#[tokio::test]
async fn post_bytes_is_not_auto_retried() {
    let server = RawServer::start(Arc::new(|mut sock| {
        Box::pin(async move {
            let _ = sock.shutdown().await;
        })
    }))
    .await;

    let err = client(2_000, 5)
        .post_bytes(
            server.url("/once").as_str(),
            None,
            Bytes::from_static(b"x"),
            &HttpRequestOptions::default(),
        )
        .await
        .expect_err("send failure must surface");
    assert!(
        matches!(&err, SdkError::Network(m) if m.contains("send request")),
        "got {err:?}"
    );

    let attempts = server.captured().len();
    assert_eq!(
        attempts, 1,
        "non-GET must not be retried without opt-in, got {attempts}"
    );

    server.stop().await;
}

/// deadline 在 backoff 期间过期 → 不再发起尝试（§6.2）：backoff 以剩余
/// deadline 封顶，服务器连接计数在 deadline 后不再增长。
#[tokio::test]
async fn no_attempt_after_deadline_expires_during_backoff() {
    let server = RawServer::start(Arc::new(|mut sock| {
        Box::pin(async move {
            let _ = sock.shutdown().await;
        })
    }))
    .await;

    let err = client(400, 100)
        .get(server.url("/burst").as_str(), None)
        .await
        .expect_err("deadline bounded");
    assert_timeout_error(&err);

    // 等待 deadline 前最后一次尝试的捕获落账（straggler 连接），再取基线。
    tokio::time::sleep(Duration::from_millis(150)).await;
    let attempts_at_error = server.captured().len();
    // 给潜在的"过期后多余尝试"留 600ms；连接数不得再增长。
    tokio::time::sleep(Duration::from_millis(600)).await;
    let attempts_after = server.captured().len();
    assert_eq!(
        attempts_at_error, attempts_after,
        "no attempt may start after the deadline expires"
    );

    server.stop().await;
}
