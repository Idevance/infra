//! HTTP-01 v0.3 §9-7/§9-8/§9-9 与 §6.4：流式 chunk 顺序（不聚合）、中途
//! 失败以错误浮出（非 EOF）、drop 停止消费并释放资源、绝对 deadline 覆盖
//! 流生命周期（含调用方 poll 之间的暂停）。

mod common;

use common::{ChunkedWriter, RawServer};
use idevance_http_client::client::IdevanceWebClient;
use idevance_http_client::{Bytes, HttpRequestOptions, SdkError};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn client(read_timeout_ms: u64) -> IdevanceWebClient {
    IdevanceWebClient::builder()
        .read_timeout_ms(read_timeout_ms)
        .connect_timeout_ms(2_000)
        .build()
        .expect("build client")
}

async fn next(
    stream: &mut idevance_http_client::HttpByteStream,
) -> Option<Result<Bytes, SdkError>> {
    std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await
}

#[tokio::test]
async fn stream_yields_chunks_in_order_without_aggregating() {
    let server = RawServer::start(Arc::new(|mut sock| {
        Box::pin(async move {
            ChunkedWriter::start(&mut sock, &[]).await;
            let mut w = ChunkedWriter { stream: &mut sock };
            let _ = w.send_chunk(&[1u8; 100]).await;
            tokio::time::sleep(Duration::from_millis(80)).await;
            let _ = w.send_chunk(&[2u8; 80]).await;
            tokio::time::sleep(Duration::from_millis(80)).await;
            let _ = w.send_chunk(&[3u8; 60]).await;
            w.finish().await;
        })
    }))
    .await;

    let mut resp = client(10_000)
        .get_stream(
            server.url("/dl").as_str(),
            None,
            &HttpRequestOptions::default(),
        )
        .await
        .expect("headers phase ok");
    assert_eq!(resp.status, 200);

    // 每个 HTTP chunk 作为一个独立 item 到达——顺序精确保留，且不存在
    // 整体聚合（逐块大小可辨）。
    let c1 = next(&mut resp.body).await.unwrap().unwrap();
    assert_eq!(c1.len(), 100);
    assert!(c1.iter().all(|b| *b == 1));
    let c2 = next(&mut resp.body).await.unwrap().unwrap();
    assert_eq!(c2.len(), 80);
    assert!(c2.iter().all(|b| *b == 2));
    let c3 = next(&mut resp.body).await.unwrap().unwrap();
    assert_eq!(c3.len(), 60);
    assert!(c3.iter().all(|b| *b == 3));
    assert!(
        next(&mut resp.body).await.is_none(),
        "clean EOF after final chunk"
    );

    server.stop().await;
}

#[tokio::test]
async fn stream_mid_stream_failure_is_error_not_eof() {
    let server = RawServer::start(Arc::new(|mut sock| {
        Box::pin(async move {
            ChunkedWriter::start(&mut sock, &[]).await;
            let mut w = ChunkedWriter { stream: &mut sock };
            let _ = w.send_chunk(b"part-one").await;
            let _ = w.send_chunk(b"part-two").await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            // 中途强制断开（不写终止帧）→ 客户端必须收到错误项，而不是
            // 静默 EOF。
            w.abort().await;
        })
    }))
    .await;

    let mut resp = client(10_000)
        .get_stream(
            server.url("/dl").as_str(),
            None,
            &HttpRequestOptions::default(),
        )
        .await
        .expect("headers phase ok");

    let c1 = next(&mut resp.body).await.unwrap().unwrap();
    assert_eq!(c1.as_ref(), b"part-one");
    let c2 = next(&mut resp.body).await.unwrap().unwrap();
    assert_eq!(c2.as_ref(), b"part-two");

    let err = next(&mut resp.body)
        .await
        .expect("mid-stream failure must surface as an item, never silent EOF")
        .expect_err("item must be an error");
    match &err {
        SdkError::Network(msg) => {
            // URL 脱敏（§7）：操作上下文保留，query 不出现。
            assert!(
                !msg.contains('?'),
                "error must not carry query string: {msg}"
            );
        }
        other => panic!("expected Network error, got {other:?}"),
    }
    assert!(
        next(&mut resp.body).await.is_none(),
        "exactly one error then EOF"
    );

    server.stop().await;
}

#[tokio::test]
async fn stream_drop_stops_body_consumption_and_releases_resources() {
    // 服务器持续发送 chunk（每 40ms 一块），直到写入失败（客户端断开）。
    // 记录"写入失败"事件：客户端 drop 流之后服务器必须很快观察到断开，
    // 证明 reqwest response 已被释放、无后台任务继续消费。
    let closed: Arc<std::sync::Mutex<Option<Instant>>> = Arc::new(std::sync::Mutex::new(None));
    let closed_for_handler = closed.clone();
    let server = RawServer::start(Arc::new(move |mut sock| {
        let closed = closed_for_handler.clone();
        Box::pin(async move {
            ChunkedWriter::start(&mut sock, &[]).await;
            let mut w = ChunkedWriter { stream: &mut sock };
            // 大块连续写（无间隔）：socket 缓冲很快填满，客户端 drop 之后的
            // 写入会迅速失败——避免小 chunk + sleep 被 TCP 缓冲吸收导致
            // 断连感知被人为推迟。
            loop {
                let payload = vec![b'x'; 256 * 1024];
                if w.send_chunk(&payload).await.is_err() {
                    *closed.lock().unwrap() = Some(Instant::now());
                    return;
                }
            }
        })
    }))
    .await;

    let mut resp = client(30_000)
        .get_stream(
            server.url("/endless").as_str(),
            None,
            &HttpRequestOptions::default(),
        )
        .await
        .expect("headers phase ok");

    // 只消费一个 chunk 然后丢弃整个流。
    // reqwest 按底层 socket 读拆分大 chunk：单项是任意 <=chunk 前缀长度。
    let c1 = next(&mut resp.body).await.unwrap().unwrap();
    assert!(!c1.is_empty(), "first item must carry data");
    let dropped_at = Instant::now();
    drop(resp);

    // 服务器应在短时间内观察到连接断开（写入失败）。
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut observed = None;
    while Instant::now() < deadline {
        if let Some(t) = *closed.lock().unwrap() {
            observed = Some(t);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let t = observed.expect("server must observe the disconnect after drop");
    assert!(
        t >= dropped_at - Duration::from_millis(50),
        "disconnect must happen at/after drop"
    );
    assert!(
        t - dropped_at < Duration::from_secs(3),
        "disconnect must happen promptly after drop (no background buffering task)"
    );

    server.stop().await;
}

#[tokio::test]
async fn stream_deadline_covers_pause_between_polls_and_cannot_extend() {
    // 服务器：chunk1 立即，chunk2 在 2s 后。read_timeout = 700ms。
    // 客户端读 chunk1 后暂停 100ms 再 poll——pause 不延长 deadline；
    // 第二个 chunk 永远不该到达；超时恰好在绝对 deadline 处浮出。
    let server = RawServer::start(Arc::new(|mut sock| {
        Box::pin(async move {
            ChunkedWriter::start(&mut sock, &[]).await;
            let mut w = ChunkedWriter { stream: &mut sock };
            let _ = w.send_chunk(b"early").await;
            tokio::time::sleep(Duration::from_secs(2)).await;
            let _ = w.send_chunk(b"late-never-consumed").await;
            w.finish().await;
        })
    }))
    .await;

    let started = Instant::now();
    let mut resp = client(700)
        .get_stream(
            server.url("/slow?secret=abc").as_str(),
            None,
            &HttpRequestOptions::default(),
        )
        .await
        .expect("headers phase ok");
    let _first = next(&mut resp.body).await.unwrap().unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await; // caller pause

    let err = next(&mut resp.body)
        .await
        .expect("deadline expiry must surface as an item")
        .expect_err("must be the deadline error");
    let elapsed = started.elapsed();
    assert!(
        matches!(&err, SdkError::Network(m) if m == "request timed out"),
        "normative deadline error, got {err:?}"
    );
    // deadline（700ms）+ slack，且远小于第二个 chunk 的 2s：证明 pause
    // 与慢 chunk 都不能延长逻辑操作。
    assert!(elapsed >= Duration::from_millis(500), "elapsed {elapsed:?}");
    assert!(elapsed < Duration::from_millis(1800), "elapsed {elapsed:?}");
    // 恰好一个终止错误，然后 EOF。
    assert!(next(&mut resp.body).await.is_none());

    server.stop().await;
}

#[tokio::test]
async fn stream_status_and_headers_preserved_before_body() {
    let server = RawServer::start(Arc::new(|mut sock| {
        Box::pin(async move {
            ChunkedWriter::start(
                &mut sock,
                &[
                    ("content-disposition", "attachment; filename=\"f.bin\""),
                    ("etag", "\"v1\""),
                ],
            )
            .await;
            let mut w = ChunkedWriter { stream: &mut sock };
            let _ = w.send_chunk(b"data").await;
            w.finish().await;
        })
    }))
    .await;

    let resp = client(10_000)
        .get_stream(
            server.url("/meta").as_str(),
            None,
            &HttpRequestOptions::default(),
        )
        .await
        .expect("headers phase");
    assert_eq!(resp.status, 200);
    assert_eq!(
        resp.headers.get("content-disposition").unwrap(),
        "attachment; filename=\"f.bin\""
    );
    assert_eq!(resp.headers.get("etag").unwrap(), "\"v1\"");

    server.stop().await;
}

#[tokio::test]
async fn collect_error_body_reports_truncation_and_drops_remainder() {
    // 服务器：非 2xx 状态 + 巨大流式 body。SDK 用法示例（§6.1）：先查
    // status，再用有界助手收集错误 body。
    let server = RawServer::start(Arc::new(|mut sock| {
        Box::pin(async move {
            ChunkedWriter::start(&mut sock, &[]).await;
            let mut w = ChunkedWriter { stream: &mut sock };
            let _ = w.send_chunk(&[b'a'; 512]).await;
            let _ = w.send_chunk(&[b'b'; 512]).await;
            w.finish().await;
        })
    }))
    .await;

    let resp = client(10_000)
        .get_stream(
            server.url("/big").as_str(),
            None,
            &HttpRequestOptions::default(),
        )
        .await
        .expect("headers phase");
    assert_eq!(resp.status, 200);

    let collected = idevance_http_client::collect_error_body(resp.body, 100)
        .await
        .unwrap();
    assert_eq!(collected.body.len(), 100, "returns at most limit bytes");
    assert!(collected.truncated, "detection byte existed");
    // 已截断：body 全部是第一个 chunk 的 'a'，余量被丢弃。
    assert!(collected.body.iter().all(|b| *b == b'a'));

    server.stop().await;
}
