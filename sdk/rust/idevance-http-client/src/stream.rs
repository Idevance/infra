//! HTTP-01 v0.3 §4.3/§6.1/§6.4：流式响应类型、绝对 deadline 流包装与
//! 有界错误 body 收集助手。
//!
//! 语义要点（均为规范要求）：
//! - 流是单消费者的；保持 chunk 顺序；不聚合整个 body；
//! - deadline 覆盖整个流生命周期（含调用方在两次 poll 之间的暂停），
//!   过期后**恰好产出一个** timeout/network 错误然后终止（EOF）；
//! - 中途读取失败以错误项浮出，绝不静默转成 EOF，也绝不重试；
//! - drop 流即释放底层响应；不存在任何后台缓冲任务。

use crate::error::IdevanceHttpError;
use bytes::Bytes;
use futures_core::Stream;
use std::pin::Pin;
use std::task::{Context, Poll};

/// 公共流类型（HTTP-01 v0.3 §4.3）：boxed、Send、单消费者。
///
/// crate 根 re-export 了 `futures_core::Stream`，消费方无需直依赖
/// futures-core 即可命名该类型。
pub type HttpByteStream =
    Pin<Box<dyn Stream<Item = Result<Bytes, IdevanceHttpError>> + Send + 'static>>;

/// 流式响应：status 与响应 header 在 header 阶段即返回给调用方；body 的
/// 所有权转移给调用方（HTTP-01 v0.3 §4.3）。
///
/// Debug 为手动实现：status/headers 可打印，body 有意不透明——boxed 流
/// 不是 Debug，也避免任何底层响应状态被隐式展开打印（防泄密面）。
pub struct HttpStreamResponse {
    pub status: u16,
    pub headers: http::HeaderMap,
    pub body: HttpByteStream,
}

impl std::fmt::Debug for HttpStreamResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpStreamResponse")
            .field("status", &self.status)
            .field("headers", &self.headers)
            .finish_non_exhaustive()
    }
}

/// deadline 语义常量：deadline 过期的错误文本（v0.3 §6.1/§7——消息不得
/// 包含 URL query、bearer 或 header 值）。
pub(crate) const REQUEST_TIMED_OUT: &str = "request timed out";

/// 有界错误 body 收集结果（v0.3 §6.1）：到达 limit 不是网络错误；
/// `truncated` 单独报告截断。
#[derive(Debug, Clone)]
pub struct CollectedErrorBody {
    pub body: Bytes,
    pub truncated: bool,
}

/// 有界收集流式错误 body（HTTP-01 v0.3 §6.1，规范签名）。
///
/// 最多读取 `limit + 1` 字节以探测截断；返回至多 `limit` 字节；当探测
/// 字节存在时 `truncated = true` 并立即丢弃未读余量。`limit = 0` 合法
/// （读 1 字节即判截断）。助手没有无界默认值——调用方自行选择并文档化
/// 其有限 limit。
pub async fn collect_error_body(
    mut stream: HttpByteStream,
    limit: usize,
) -> Result<CollectedErrorBody, IdevanceHttpError> {
    let max_read = limit.saturating_add(1);
    let mut buf: Vec<u8> = Vec::new();
    let mut truncated = false;
    loop {
        let item = std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await;
        match item {
            None => break,
            Some(Ok(chunk)) => {
                let capacity = max_read - buf.len();
                if capacity == 0 {
                    // 已达 limit+1：探测字节就位，立即丢弃流及其余量。
                    truncated = true;
                    break;
                }
                let take = capacity.min(chunk.len());
                buf.extend_from_slice(&chunk[..take]);
                if buf.len() == max_read {
                    truncated = true;
                    break;
                }
            }
            Some(Err(e)) => return Err(e),
        }
    }
    if buf.len() > limit {
        buf.truncate(limit);
        truncated = true;
    }
    Ok(CollectedErrorBody {
        body: Bytes::from(buf),
        truncated,
    })
}

/// 内部包装：给 reqwest body 流加绝对 deadline 与单错误终止语义。
/// （脱敏映射由内层 RawChunks 完成；本层只负责 deadline 语义。）
///
/// 唤醒模型：inner 流的 waker 与一个**持久化的** deadline `Sleep` 分别向
/// 当前任务的 waker 注册（手写 or-combine）。持久化 Sleep 保证 deadline
/// 定时器条目跨多次 poll 存活，不依赖每次 poll 重建 Timeout。
pub(crate) struct DeadlineStream {
    inner: HttpByteStream,
    deadline: tokio::time::Instant,
    /// 持久化的绝对 deadline 定时器；跨 poll 复用，确保唤醒注册不丢失。
    deadline_sleep: Option<Pin<Box<tokio::time::Sleep>>>,
    /// 终止标志：产出过一个错误项（超时或中途失败）后，后续 poll 一律
    /// 返回 None（EOF）。
    terminated: bool,
}

impl DeadlineStream {
    pub(crate) fn new(inner: HttpByteStream, deadline: tokio::time::Instant) -> Self {
        Self {
            inner,
            deadline,
            deadline_sleep: None,
            terminated: false,
        }
    }
}

impl Stream for DeadlineStream {
    type Item = Result<Bytes, IdevanceHttpError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.terminated {
            return Poll::Ready(None);
        }
        // 先查 deadline：调用方暂停后再 poll 时，已过期的 deadline 在本次
        // poll 即浮出（v0.3 §6.4 允许"paused caller receives an
        // already-expired timeout on its next poll"）。
        if tokio::time::Instant::now() >= this.deadline {
            this.terminated = true;
            return Poll::Ready(Some(Err(IdevanceHttpError::Network(
                REQUEST_TIMED_OUT.into(),
            ))));
        }

        // deadline 尚未到：先注册持久化 Sleep（幂等），保证到点唤醒；
        let sleep_ready = {
            let sleep = this
                .deadline_sleep
                .get_or_insert_with(|| Box::pin(tokio::time::sleep_until(this.deadline)));
            std::future::Future::poll(sleep.as_mut(), cx).is_ready()
        };
        if sleep_ready {
            // Sleep 在本次 poll 期间就绪（deadline 恰在本 poll 内到达）。
            this.terminated = true;
            return Poll::Ready(Some(Err(IdevanceHttpError::Network(
                REQUEST_TIMED_OUT.into(),
            ))));
        }

        // 再 poll inner。Ready 路径在返回前复查 deadline（数据与过期同时
        // 到达时，deadline 语义优先）。
        let mut inner = this.inner.as_mut();
        match inner.as_mut().poll_next(cx) {
            Poll::Pending => Poll::Pending,
            // EOF：置终止位——此后即使 deadline 已过，也不会在 None 之后
            // 再浮出虚假的超时错误项（流契约：终止后不得再有项）。
            Poll::Ready(None) => {
                this.terminated = true;
                Poll::Ready(None)
            }
            Poll::Ready(Some(Ok(chunk))) => Poll::Ready(Some(Ok(chunk))),
            Poll::Ready(Some(Err(e))) => {
                // 底层 chunk 失败（RawChunks 已完成脱敏映射）：若 deadline
                // 已过则按规范输出统一的 timeout 语义；否则原样浮出传输
                // 错误。二者均恰好一个错误项然后终止。
                this.terminated = true;
                if tokio::time::Instant::now() >= this.deadline {
                    Poll::Ready(Some(Err(IdevanceHttpError::Network(
                        REQUEST_TIMED_OUT.into(),
                    ))))
                } else {
                    Poll::Ready(Some(Err(e)))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 把若干 chunk 组成测试流（无延时）。
    fn stream_of(chunks: Vec<Result<Bytes, IdevanceHttpError>>) -> HttpByteStream {
        let steps = chunks
            .into_iter()
            .map(|item| (std::time::Duration::ZERO, item))
            .collect();
        Box::pin(TimedChunks::new(steps))
    }

    fn network(msg: &str) -> Result<Bytes, IdevanceHttpError> {
        Err(IdevanceHttpError::Network(msg.to_string()))
    }

    async fn next(stream: &mut HttpByteStream) -> Option<Result<Bytes, IdevanceHttpError>> {
        std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await
    }

    /// 按 (延时, item) 序列产出 chunk 的测试流；全部产出后 EOF。
    struct TimedChunks {
        steps: Vec<(std::time::Duration, Result<Bytes, IdevanceHttpError>)>,
        idx: usize,
        delay: Option<Pin<Box<tokio::time::Sleep>>>,
    }

    impl TimedChunks {
        fn new(steps: Vec<(std::time::Duration, Result<Bytes, IdevanceHttpError>)>) -> Self {
            Self {
                steps,
                idx: 0,
                delay: None,
            }
        }
    }

    impl Stream for TimedChunks {
        type Item = Result<Bytes, IdevanceHttpError>;

        fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            let this = self.get_mut();
            if this.idx >= this.steps.len() {
                return Poll::Ready(None);
            }
            if this.delay.is_none() {
                this.delay = Some(Box::pin(tokio::time::sleep(this.steps[this.idx].0)));
            }
            match std::future::Future::poll(this.delay.as_mut().unwrap().as_mut(), cx) {
                Poll::Pending => Poll::Pending,
                Poll::Ready(()) => {
                    this.delay = None;
                    let item = std::mem::replace(&mut this.steps[this.idx].1, network("consumed"));
                    this.idx += 1;
                    Poll::Ready(Some(item))
                }
            }
        }
    }

    #[tokio::test]
    async fn collect_respects_limit_and_detects_truncation() {
        // 恰好 limit 字节 → 不截断
        let s = stream_of(vec![Ok(Bytes::from_static(b"12345"))]);
        let out = collect_error_body(s, 5).await.unwrap();
        assert_eq!(out.body.as_ref(), b"12345");
        assert!(!out.truncated);

        // limit+1 探测字节到达 → truncated，body 截到 limit
        let s = stream_of(vec![Ok(Bytes::from_static(b"123456"))]);
        let out = collect_error_body(s, 5).await.unwrap();
        assert_eq!(out.body.as_ref(), b"12345");
        assert!(out.truncated);

        // 多 chunk 累计到达 limit+1
        let s = stream_of(vec![
            Ok(Bytes::from_static(b"123")),
            Ok(Bytes::from_static(b"456")),
        ]);
        let out = collect_error_body(s, 5).await.unwrap();
        assert_eq!(out.body.as_ref(), b"12345");
        assert!(out.truncated);

        // zero limit：读到 1 字节即截断
        let s = stream_of(vec![Ok(Bytes::from_static(b"abc"))]);
        let out = collect_error_body(s, 0).await.unwrap();
        assert!(out.body.is_empty());
        assert!(out.truncated);

        // 空流：不截断
        let s = stream_of(vec![]);
        let out = collect_error_body(s, 4).await.unwrap();
        assert!(out.body.is_empty());
        assert!(!out.truncated);

        // 错误传播（截断发生前）
        let s = stream_of(vec![Ok(Bytes::from_static(b"12")), network("boom")]);
        let err = collect_error_body(s, 10).await.unwrap_err();
        assert!(matches!(err, IdevanceHttpError::Network(m) if m == "boom"));
    }

    #[tokio::test]
    async fn deadline_stream_terminates_after_one_error() {
        use std::time::Duration;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(80);
        // 第一块在 deadline 前到达；第二块 scheduled 在 deadline 之后很久
        // → wrapper 必须在 deadline 处终止。
        let inner: HttpByteStream = Box::pin(TimedChunks::new(vec![
            (Duration::from_millis(10), Ok(Bytes::from_static(b"a"))),
            (Duration::from_secs(3600), Ok(Bytes::from_static(b"b"))),
        ]));
        let mut stream: HttpByteStream = Box::pin(DeadlineStream::new(inner, deadline));
        let first = next(&mut stream).await.unwrap().unwrap();
        assert_eq!(first.as_ref(), b"a");
        let second = next(&mut stream).await.unwrap().unwrap_err();
        assert!(matches!(second, IdevanceHttpError::Network(m) if m == REQUEST_TIMED_OUT));
        // 恰好一个错误，然后 EOF
        assert!(next(&mut stream).await.is_none());
        assert!(next(&mut stream).await.is_none());
    }

    #[tokio::test]
    async fn deadline_stream_maps_late_underlying_error_to_timeout() {
        use std::time::Duration;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(40);
        // 底层在 deadline 之后才产出错误 → 必须映射为规范的 timeout 语义。
        let inner: HttpByteStream = Box::pin(TimedChunks::new(vec![(
            Duration::from_millis(120),
            network("late failure"),
        )]));
        let mut stream: HttpByteStream = Box::pin(DeadlineStream::new(inner, deadline));
        let err = next(&mut stream).await.unwrap().unwrap_err();
        assert!(matches!(err, IdevanceHttpError::Network(m) if m == REQUEST_TIMED_OUT));
        assert!(next(&mut stream).await.is_none());
    }

    #[tokio::test]
    async fn deadline_stream_surfaces_mid_stream_error_then_eof() {
        use std::time::Duration;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        // 中途失败（deadline 未到）→ 错误原样浮出，然后 EOF。
        let inner: HttpByteStream = Box::pin(TimedChunks::new(vec![
            (Duration::from_millis(1), Ok(Bytes::from_static(b"x"))),
            (Duration::from_millis(1), network("boom")),
        ]));
        let mut stream: HttpByteStream = Box::pin(DeadlineStream::new(inner, deadline));
        let first = next(&mut stream).await.unwrap().unwrap();
        assert_eq!(first.as_ref(), b"x");
        let err = next(&mut stream).await.unwrap().unwrap_err();
        assert!(matches!(err, IdevanceHttpError::Network(m) if m.contains("boom")));
        assert!(next(&mut stream).await.is_none());
    }
}
