//! HTTP-01 v0.3 §4.4/§10.2：multipart 请求公共模型与输入校验。
//!
//! 公共面不暴露 reqwest multipart 类型（设计原则 2）；reqwest 的
//! multipart encoder 仅在 transport 内部使用（boundary 与 multipart
//! Content-Type 均由 encoder 生成，调用方无法提供）。

use crate::error::IdevanceHttpError;
use bytes::Bytes;

/// V1 multipart 表单：`parts` 顺序即线上顺序；同名 part 重复保留为独立
/// part（§4.4）。
#[derive(Debug, Clone, Default)]
pub struct MultipartForm {
    pub parts: Vec<MultipartPart>,
}

/// 单个 part。文本字段表示为 `filename: None`、`content_type: None` 且
/// `body` 为 UTF-8 字节的 part。V1 仅支持内存中的 owned byte part；流式
/// multipart 上传明确不在范围内。
#[derive(Debug, Clone)]
pub struct MultipartPart {
    pub name: String,
    pub filename: Option<String>,
    pub content_type: Option<String>,
    pub body: Bytes,
}

/// part name 允许的 ASCII token 字符集（HTTP-01 v0.3 §10.2）：字母、数字
/// 与 ``!#$%&'*+-.^_`|~``。
fn is_token_char(b: u8) -> bool {
    matches!(b,
        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9'
        | b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.'
        | b'^' | b'_' | b'`' | b'|' | b'~'
    )
}

/// 校验单个 part 的元数据（HTTP-01 v0.3 §10.2）。
///
/// 全部校验在**网络 I/O 之前**完成；失败返回
/// [`IdevanceHttpError::InvalidHeader`]，reason 为不含被拒值的安全静态分类；
/// 不做任何规范化或改写（"must not silently rewrite invalid metadata"）。
pub(crate) fn validate_part(part: &MultipartPart) -> Result<(), IdevanceHttpError> {
    // name：非空且仅 ASCII token 字符；拒绝空白、引号、反斜杠、分隔符、
    // 非 ASCII 与全部控制字符。
    if part.name.is_empty() || !part.name.bytes().all(is_token_char) {
        return Err(IdevanceHttpError::InvalidHeader {
            reason: "invalid multipart part name",
        });
    }

    // filename：单一无路径文件名成分——拒绝 `/`、`\`、CR、LF、NUL、全部
    // Unicode 控制字符，以及精确值 `.` 与 `..`；不规范化、不剥离路径成分。
    // File SDK 的领域级文件名策略由其自行负责；transport 只负责阻断
    // header 注入。
    if let Some(filename) = &part.filename {
        if filename == "." || filename == ".." {
            return Err(IdevanceHttpError::InvalidHeader {
                reason: "invalid multipart filename",
            });
        }
        let invalid = filename
            .chars()
            .any(|c| matches!(c, '/' | '\\' | '\r' | '\n' | '\0') || c.is_control());
        if invalid {
            return Err(IdevanceHttpError::InvalidHeader {
                reason: "invalid multipart filename",
            });
        }
    }

    // content_type：必须可解析为合法 MIME 类型，且可表示为合法 header 值。
    if let Some(ct) = &part.content_type {
        if !is_valid_mime_type(ct) {
            return Err(IdevanceHttpError::InvalidHeader {
                reason: "invalid multipart content type",
            });
        }
        if http::HeaderValue::from_str(ct).is_err() {
            return Err(IdevanceHttpError::InvalidHeader {
                reason: "invalid multipart content type",
            });
        }
    }

    Ok(())
}

/// 校验整个表单（按 parts 顺序，短路于第一个非法 part）。
pub(crate) fn validate_form(form: &MultipartForm) -> Result<(), IdevanceHttpError> {
    form.parts.iter().try_for_each(validate_part)
}

/// 保守的 MIME 类型校验：`type/subtype`（token 字符），可选若干
/// `; token=value`（value 为 token 或带引号字符串）。不引入未经批准的
/// 外部 mime crate。
fn is_valid_mime_type(ct: &str) -> bool {
    let ct = ct.trim();
    let mut segments = ct.split(';');
    let base = match segments.next() {
        Some(b) => b.trim(),
        None => return false,
    };
    // type/subtype
    let mut base_parts = base.split('/');
    let is_token_str = |s: &str| {
        !s.is_empty()
            && s.bytes().all(|b| {
                matches!(b,
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9'
            | b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.'
            | b'^' | b'_' | b'`' | b'|' | b'~')
            })
    };
    match (base_parts.next(), base_parts.next(), base_parts.next()) {
        (Some(t), Some(st), None) => {
            if !is_token_str(t.trim()) || !is_token_str(st.trim()) {
                return false;
            }
        }
        _ => return false,
    }
    // 可选参数：; key=value
    for param in segments {
        let param = param.trim();
        if param.is_empty() {
            return false;
        }
        let mut kv = param.splitn(2, '=');
        let key = kv.next().unwrap_or("").trim();
        let value = kv.next().unwrap_or("");
        if !is_token_str(key) {
            return false;
        }
        let value = value.trim();
        let value_ok = is_token_str(value)
            || (value.len() >= 2
                && value.starts_with('"')
                && value.ends_with('"')
                && !value[1..value.len() - 1]
                    .chars()
                    .any(|c| c == '"' || c.is_control()));
        if !value_ok {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(name: &str, filename: Option<&str>, ct: Option<&str>) -> MultipartPart {
        MultipartPart {
            name: name.to_string(),
            filename: filename.map(str::to_string),
            content_type: ct.map(str::to_string),
            body: Bytes::from_static(b"data"),
        }
    }

    #[test]
    fn valid_parts_pass() {
        assert!(validate_part(&part("field", None, None)).is_ok());
        assert!(validate_part(&part("file_1", Some("a-b.C.txt"), Some("text/plain"))).is_ok());
        assert!(validate_part(&part(
            "doc",
            Some("report.pdf"),
            Some("application/pdf; charset=utf-8")
        ))
        .is_ok());
        assert!(validate_part(&part("q", None, Some("application/octet-stream"))).is_ok());
    }

    #[test]
    fn invalid_part_names_rejected() {
        for name in [
            "", "a b", "a;b", "a\"b", "a\\b", "a/b", "名", "a\nb", "a\u{0}b",
        ] {
            assert!(
                validate_part(&part(name, None, None)).is_err(),
                "name {:?} must be rejected",
                name
            );
        }
    }

    #[test]
    fn invalid_filenames_rejected() {
        for f in [
            ".", "..", "a/b", "a\\b", "a\nb", "a\rb", "a\u{0}b", "a\u{7}b", "a\u{1f}b",
        ] {
            assert!(
                validate_part(&part("f", Some(f), None)).is_err(),
                "filename {:?} must be rejected",
                f
            );
        }
    }

    #[test]
    fn invalid_content_types_rejected() {
        for ct in [
            "",
            "text",
            "text/",
            "/plain",
            "text/pl ain",
            "text/plain\n",
            "text/plain;",
        ] {
            assert!(
                validate_part(&part("f", None, Some(ct))).is_err(),
                "content-type {:?} must be rejected",
                ct
            );
        }
    }
}
