//! 供集成测试共享的最小 raw TCP HTTP/1.1 测试服务器。
//!
//! wiremock 无法精确控制 chunk 时序、中途断连与"接受请求后停滞"等
//! HTTP-01 v0.3 §6.4/§9 必须证明的行为，这里提供一个手动挡服务器：
//! - 每个连接交给调用方提供的 handler（重试会产生多次连接）；
//! - 记录每个连接读到的请求（head + body）供断言；
//! - chunk 延时、content-length 欺骗、中途 close、无限 chunk 均可表达。

#![allow(dead_code)]

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

pub type ConnFuture = Pin<Box<dyn Future<Output = ()> + Send>>;
pub type ConnHandler = Arc<dyn Fn(TcpStream) -> ConnFuture + Send + Sync>;

/// 每个连接捕获到的请求：head（含请求行与全部 header）+ body 字节。
#[derive(Debug, Clone)]
pub struct CapturedRequest {
    pub head: String,
    pub body: Vec<u8>,
}

impl CapturedRequest {
    /// 从 head 中取第一个匹配的 header 值（大小写不敏感）。
    pub fn header(&self, name: &str) -> Option<String> {
        for line in self.head.lines().skip(1) {
            if let Some((k, v)) = line.split_once(':') {
                if k.trim().eq_ignore_ascii_case(name) {
                    return Some(v.trim().to_string());
                }
            }
        }
        None
    }

    pub fn has_header(&self, name: &str) -> bool {
        self.header(name).is_some()
    }
}

pub struct RawServer {
    pub addr: SocketAddr,
    pub requests: Arc<Mutex<Vec<CapturedRequest>>>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join: tokio::task::JoinHandle<()>,
}

impl RawServer {
    /// 启动服务器；`handler` 逐连接调用（接收已连接的 TcpStream）。
    pub async fn start(handler: ConnHandler) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test server");
        let addr = listener.local_addr().expect("local addr");
        let requests: Arc<Mutex<Vec<CapturedRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let req_for_task = requests.clone();

        let join = tokio::spawn(async move {
            let mut shutdown = shutdown_rx;
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, _)) => {
                                let captured = req_for_task.clone();
                                let handler = handler.clone();
                                tokio::spawn(async move {
                                    let stream = capture_request(stream, captured).await;
                                    handler(stream).await;
                                });
                            }
                            Err(_) => break,
                        }
                    }
                    _ = &mut shutdown => break,
                }
            }
        });

        Self {
            addr,
            requests,
            shutdown_tx: Some(shutdown_tx),
            join,
        }
    }

    pub fn url(&self, path_and_query: &str) -> String {
        format!("http://{}{}", self.addr, path_and_query)
    }

    pub fn captured(&self) -> Vec<CapturedRequest> {
        self.requests.lock().unwrap().clone()
    }

    pub async fn stop(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        let _ = self.join.await;
    }
}

/// 读取请求 head（至 `\r\n\r\n`），若带 content-length 则继续读 body，
/// 记录后把流原样交还 handler。
async fn capture_request(
    mut stream: TcpStream,
    sink: Arc<Mutex<Vec<CapturedRequest>>>,
) -> TcpStream {
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    // 读到 head 结束
    let head_end = loop {
        match stream.read(&mut chunk).await {
            Ok(0) => return stream,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(_) => return stream,
        }
        if let Some(pos) = find_head_end(&buf) {
            break pos;
        }
        if buf.len() > 1 << 20 {
            return stream;
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let content_length = head
        .lines()
        .skip(1)
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            if k.trim().eq_ignore_ascii_case("content-length") {
                v.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);
    let mut body: Vec<u8> = buf[head_end + 4..].to_vec();
    while body.len() < content_length {
        match stream.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => body.extend_from_slice(&chunk[..n]),
            Err(_) => break,
        }
    }
    body.truncate(content_length);
    sink.lock().unwrap().push(CapturedRequest { head, body });
    stream
}

fn find_head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

/// 便捷 handler 构件：写响应（含 headers 与完整 body）后关闭。
pub async fn respond_then_close(
    stream: &mut TcpStream,
    status_line: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) {
    let mut resp = format!("{status_line}\r\n");
    for (k, v) in headers {
        resp.push_str(&format!("{k}: {v}\r\n"));
    }
    resp.push_str(&format!("content-length: {}\r\n", body.len()));
    resp.push_str("connection: close\r\n\r\n");
    let _ = stream.write_all(resp.as_bytes()).await;
    let _ = stream.write_all(body).await;
    let _ = stream.flush().await;
}

/// chunked 响应逐块写入器：按 (延时, chunk) 序列写真实 chunked 帧；
/// 结束时写终止帧并关闭（`finish = true`）或直接断开（`finish = false`，
/// 用于中途失败）。每块写完 flush，保证客户端逐块收到。
pub struct ChunkedWriter<'a> {
    pub stream: &'a mut TcpStream,
}

impl<'a> ChunkedWriter<'a> {
    pub async fn start(stream: &'a mut TcpStream, extra_headers: &[(&str, &str)]) {
        let mut resp = String::from("HTTP/1.1 200 OK\r\n");
        for (k, v) in extra_headers {
            resp.push_str(&format!("{k}: {v}\r\n"));
        }
        resp.push_str("transfer-encoding: chunked\r\n\r\n");
        let _ = stream.write_all(resp.as_bytes()).await;
        let _ = stream.flush().await;
    }

    pub async fn send_chunk(&mut self, data: &[u8]) -> std::io::Result<()> {
        self.stream
            .write_all(format!("{:x}\r\n", data.len()).as_bytes())
            .await?;
        self.stream.write_all(data).await?;
        self.stream.write_all(b"\r\n").await?;
        self.stream.flush().await
    }

    pub async fn finish(self) {
        let _ = self.stream.write_all(b"0\r\n\r\n").await;
        let _ = self.stream.flush().await;
        let _ = self.stream.shutdown().await;
    }

    pub async fn abort(self) {
        // 不写终止帧直接断开 → 客户端流上产生中途读取失败。
        let _ = self.stream.shutdown().await;
    }
}
