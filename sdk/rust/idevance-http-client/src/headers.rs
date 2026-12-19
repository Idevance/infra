//! HTTP-01 v0.3 §4.1：请求选项、确定性 header 合并算法、transport-owned
//! header 拒绝与 URL 脱敏。
//!
//! 本模块不含任何 reqwest 类型：公共 vocabulary 一律使用 re-export 的
//! `http`/`bytes` 类型（见 crate 根 §13 re-export）。

use crate::error::IdevanceHttpError;
use http::HeaderMap;

/// V1 请求选项（HTTP-01 v0.3 §4.1）：仅携带调用方自定义 header。
///
/// 连接超时与总请求超时保持 client 级配置（[`crate::options::IdevanceHttpOptions`]）；
/// 请求级超时覆盖与流级 idle 超时明确不在 V1 范围内，以避免 client 默认值
/// 与单次调用之间的优先级歧义。
#[derive(Debug, Clone, Default)]
pub struct HttpRequestOptions {
    pub headers: HeaderMap,
}

impl HttpRequestOptions {
    /// 空 options（无自定义 header）。
    pub fn new() -> Self {
        Self::default()
    }
}

/// Transport-owned header 名（HTTP-01 v0.3 §4.1）。
///
/// - `authorization`：仅 bearer 解析路径构造；
/// - `host`：由连接层决定；
/// - `content-length`：由 body 编码决定；
/// - `content-type`：**仅 multipart 请求** owned（boundary 由 encoder 生成，
///   调用方不得提供冲突值）。JSON/form 请求的方法默认 Content-Type 按
///   §4.1 合并算法可被调用方同名 header 替换；bytes 请求按 §6.3 仅使用
///   调用方显式提供的 Content-Type。
const OWNED_HEADERS: &[&str] = &["authorization", "host", "content-length"];

/// 校验调用方 header 不触碰 transport-owned header。
///
/// `include_content_type` 仅在 multipart 路径为 `true`。任何命中都在
/// **网络 I/O 之前**返回 [`IdevanceHttpError::InvalidHeader`]，reason 为不含
/// 被拒值的安全静态分类。
pub(crate) fn reject_owned_headers(
    caller: &HeaderMap,
    include_content_type: bool,
) -> Result<(), IdevanceHttpError> {
    for name in caller.keys() {
        let name_str = name.as_str();
        if OWNED_HEADERS
            .iter()
            .any(|owned| owned.eq_ignore_ascii_case(name_str))
        {
            return Err(IdevanceHttpError::InvalidHeader {
                reason: "reserved header override",
            });
        }
        if include_content_type && name_str.eq_ignore_ascii_case("content-type") {
            return Err(IdevanceHttpError::InvalidHeader {
                reason: "multipart content-type is transport-owned",
            });
        }
    }
    Ok(())
}

/// HTTP-01 v0.3 §4.1 确定性 header 合并算法。
///
/// 将调用方 header 合并进 transport 默认 header 的克隆：对每个调用方提供
/// 的不同 header 名，先移除默认克隆中该名的**全部**值，再按调用方 map 的
/// 迭代顺序追加该名的所有值。同名多值保留；不同名互不影响；替换而非叠加。
pub(crate) fn merge_headers(defaults: &HeaderMap, caller: &HeaderMap) -> HeaderMap {
    let mut merged = defaults.clone();
    for name in caller.keys() {
        merged.remove(name);
    }
    for (name, value) in caller.iter() {
        merged.append(name, value.clone());
    }
    merged
}

/// HTTP-01 v0.3 §7：URL 脱敏 —— 去掉 query string 与 fragment，仅保留
/// scheme://host/path。用于所有错误消息与日志（含 retry warning）。
pub(crate) fn redact_url(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(mut parsed) => {
            // User-info is credential material and must never reach diagnostics.
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
            parsed.set_query(None);
            parsed.set_fragment(None);
            parsed.to_string()
        }
        Err(_) => "<invalid-url>".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_url_strips_user_info_query_and_fragment() {
        assert_eq!(
            redact_url("https://svc:8080/v1/files?token=secret&x=1#frag"),
            "https://svc:8080/v1/files"
        );
        assert_eq!(redact_url("https://svc/v1/files"), "https://svc/v1/files");
        assert_eq!(
            redact_url("https://svc/v1/files?q=1"),
            "https://svc/v1/files"
        );
        assert_eq!(
            redact_url("https://svc/v1/files#frag"),
            "https://svc/v1/files"
        );
        assert_eq!(redact_url(""), "<invalid-url>");
        assert_eq!(
            redact_url("https://alice:password@svc:8443/v1?q=secret#frag"),
            "https://svc:8443/v1"
        );
        assert_eq!(redact_url("https://alice@svc/v1"), "https://svc/v1");
        assert_eq!(redact_url("https://:password@svc/v1"), "https://svc/v1");
        assert_eq!(
            redact_url("https://alice:password@[::1]:8443/v1?q=x"),
            "https://[::1]:8443/v1"
        );
    }

    #[test]
    fn merge_headers_replaces_and_preserves_multi_values() {
        let mut defaults = HeaderMap::new();
        defaults.insert("content-type", "application/json".parse().unwrap());
        defaults.insert("x-trace", "default".parse().unwrap());

        let mut caller = HeaderMap::new();
        caller.insert("content-type", "text/csv".parse().unwrap());
        caller.append("x-trace", "a".parse().unwrap());
        caller.append("x-trace", "b".parse().unwrap());

        let merged = merge_headers(&defaults, &caller);
        // 同名替换默认值
        assert_eq!(merged.get("content-type").unwrap(), "text/csv");
        // 同名多值按调用方顺序保留
        let traces: Vec<_> = merged.get_all("x-trace").iter().collect();
        assert_eq!(traces.len(), 2);
        assert_eq!(traces[0], "a");
        assert_eq!(traces[1], "b");
    }

    #[test]
    fn owned_header_rejection_is_case_insensitive() {
        let mut caller = HeaderMap::new();
        caller.insert("AUTHORIZATION", "Bearer x".parse().unwrap());
        let err = reject_owned_headers(&caller, false).unwrap_err();
        assert!(
            matches!(err, IdevanceHttpError::InvalidHeader { reason } if reason == "reserved header override")
        );

        let mut ct = HeaderMap::new();
        ct.insert("Content-Type", "multipart/form-data".parse().unwrap());
        // 非 multipart 请求：Content-Type 可由调用方提供
        assert!(reject_owned_headers(&ct, false).is_ok());
        // multipart 请求：Content-Type owned，拒绝
        let err = reject_owned_headers(&ct, true).unwrap_err();
        assert!(matches!(err, IdevanceHttpError::InvalidHeader { .. }));
    }
}
