//! URL 与主机名的小工具：日志、站点分派与抖音 provider 共用。

/// 从 URL 里取出主机名 (含端口)。
///
/// 日志与错误信息都靠它回答「是哪一台服务器拒绝的」：B 站同一个视频的流会分派到
/// `upos-sz-mirrorcos.bilivideo.com` 这类源站或 `*.mcdn.bilivideo.cn` 这类边缘节点，
/// 两者的防盗链策略并不一样。
pub(crate) fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url);
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let host = &rest[..end];
    // 去掉可能存在的 user:password@ 前缀。
    host.rsplit('@').next().unwrap_or(host)
}

/// 把文本里 URL 的查询串裁掉；错误 / 日志落盘前统一过一遍。
///
/// 签名直链、tracking 参数与某些服务的 key 都可能出现在查询串里；只保留协议、
/// 主机与路径，排障时仍能看出是哪一台服务器。
pub(crate) fn redact_urls(text: &str) -> String {
    map_words(text, |token| {
        if !token.contains("://") {
            return token.to_string();
        }
        let without_query = token.split(['?', '#']).next().unwrap_or(token);
        strip_userinfo(without_query)
    })
}

/// 去掉 URL 里的 `user:pass@`：凭据不能进日志。
fn strip_userinfo(url: &str) -> String {
    let Some(scheme_end) = url.find("://") else {
        return url.to_string();
    };
    let rest = &url[scheme_end + 3..];
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let Some(at) = authority.rfind('@') else {
        return url.to_string();
    };
    format!("{}***@{}", &url[..scheme_end + 3], &rest[at + 1..])
}

/// 读取 HTTP 响应体，带硬上限：网关挂死或返回超大页面时不能把内存吃光。
///
/// 读失败不再吞成空串：调用方要拿到错误，而不是把空响应当成「接口返回空内容」。
pub(crate) fn read_limited_body(
    reader: impl std::io::Read,
    limit: usize,
) -> Result<String, String> {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    reader
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("读取响应体失败：{error}"))?;
    if bytes.len() > limit {
        return Err(format!("响应体超过 {limit} 字节上限"));
    }
    String::from_utf8(bytes).map_err(|error| format!("响应体不是 UTF-8：{error}"))
}

/// 抹掉常见的密钥写法：`Bearer <token>` 与 `sk-` 开头的密钥。
///
/// 只处理「词」级别：`Bearer` 后面那个词整段换成 `***`，`sk-` 开头的词只保留前缀。
/// 空白原样不动，panic backtrace 这类多行文本的缩进不会被压平。
pub(crate) fn redact_secrets(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut redact_next_word = false;
    while !rest.is_empty() {
        let start = rest
            .find(|ch: char| !ch.is_whitespace())
            .unwrap_or(rest.len());
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        if rest.is_empty() {
            break;
        }
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let token = &rest[..end];
        rest = &rest[end..];
        if redact_next_word {
            out.push_str("***");
            redact_next_word = false;
        } else if token.eq_ignore_ascii_case("bearer") {
            out.push_str(token);
            redact_next_word = true;
        } else {
            out.push_str(&redact_sk_keys(token));
        }
    }
    out
}

/// 落日志 / 进状态栏前的统一脱敏：URL 查询串与常见密钥一起处理。
pub(crate) fn redact_text(text: &str) -> String {
    redact_secrets(&redact_urls(text))
}

/// 逐词替换，空白分隔符原样保留。
fn map_words(text: &str, mut map: impl FnMut(&str) -> String) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let start = rest
            .find(|ch: char| !ch.is_whitespace())
            .unwrap_or(rest.len());
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        if rest.is_empty() {
            break;
        }
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        out.push_str(&map(&rest[..end]));
        rest = &rest[end..];
    }
    out
}

/// 一个词里所有 `sk-` 开头的密钥都换成 `sk-***`，词的其余部分保留。
fn redact_sk_keys(token: &str) -> String {
    let mut out = String::with_capacity(token.len());
    let mut rest = token;
    while let Some(index) = rest.find("sk-") {
        let mut cursor = index + 3;
        // 密钥到第一个非 [A-Za-z0-9-_] 字符为止；后面可能还跟着标点或引号。
        while let Some(ch) = rest[cursor..].chars().next() {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                cursor += ch.len_utf8();
            } else {
                break;
            }
        }
        if cursor == index + 3 {
            // 只是 "sk-" 字样，后面没有密钥内容。
            out.push_str(&rest[..cursor]);
        } else {
            out.push_str(&rest[..index]);
            out.push_str("sk-***");
        }
        rest = &rest[cursor..];
    }
    out.push_str(rest);
    out
}

/// 只接受 http(s) 绝对地址。
///
/// 下载入口与 yt-dlp 参数都靠它挡住以 `-` 开头的输入：`--config-location=\host\share`
/// 这类文本会被 yt-dlp 当成选项解析。
pub(crate) fn is_http_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// 域名后缀匹配：裸域或 `.后缀`；大小写由调用方先归一。
pub(crate) fn host_matches(host: &str, suffix: &str) -> bool {
    host == suffix
        || host
            .strip_suffix(suffix)
            .is_some_and(|head| head.ends_with('.'))
}

#[cfg(test)]
mod tests {
    use super::{host_matches, host_of};

    #[test]
    fn hosts_are_pulled_out_of_stream_urls() {
        assert_eq!(
            host_of("https://upos-sz-mirrorcos.bilivideo.com/upgcxcode/x.m4s?e=1"),
            "upos-sz-mirrorcos.bilivideo.com"
        );
        assert_eq!(
            host_of("https://xy150x138x144x47xy.mcdn.bilivideo.cn:8082/v1/resource/x"),
            "xy150x138x144x47xy.mcdn.bilivideo.cn:8082"
        );
        assert_eq!(host_of("https://user:pass@host.example/v"), "host.example");
        assert_eq!(host_of("http://a.b/"), "a.b");
        assert_eq!(host_of("no-scheme.example/path"), "no-scheme.example");
    }

    #[test]
    fn query_strings_and_common_secrets_are_stripped_for_logs() {
        let text =
            "POST https://api.example/v1?key=sk-abc123 failed：Authorization: Bearer sk-test (401)";
        let cleaned = super::redact_text(text);
        assert!(!cleaned.contains("key="), "{cleaned}");
        assert!(!cleaned.contains("abc123"), "{cleaned}");
        assert!(!cleaned.contains("sk-test"), "{cleaned}");
        assert!(cleaned.contains("Bearer ***"), "{cleaned}");
        assert!(cleaned.contains("https://api.example/v1"), "{cleaned}");

        // 多行文本的换行与缩进保持原样，panic backtrace 还要靠它读。
        let backtrace = "线程 panic：boom\n    at src/main.rs:1\n  request https://x/y?q=1\n";
        let cleaned = super::redact_text(backtrace);
        assert_eq!(
            cleaned,
            "线程 panic：boom\n    at src/main.rs:1\n  request https://x/y\n"
        );

        // 不是密钥的词原样保留。
        assert_eq!(super::redact_text("task sk- done"), "task sk- done");
    }

    #[test]
    fn only_http_urls_are_accepted() {
        assert!(super::is_http_url("https://www.bilibili.com/video/BV1"));
        assert!(super::is_http_url("HTTP://example.com/v"));
        assert!(!super::is_http_url("--config-location=cfg"));
        assert!(!super::is_http_url("ftp://example.com/v"));
        assert!(!super::is_http_url("file:///C:/v.mp4"));
        assert!(!super::is_http_url("www.bilibili.com/video/BV1"));
    }

    #[test]
    fn userinfo_is_stripped_from_urls() {
        assert_eq!(
            super::redact_text("https://user:pass@host.example/v?token=1"),
            "https://***@host.example/v"
        );
        assert_eq!(
            super::redact_text("见 http://a:b@x.example:8080/y 处"),
            "见 http://***@x.example:8080/y 处"
        );
        // 没有 userinfo 的地址原样保留。
        assert_eq!(
            super::redact_text("https://host.example/v"),
            "https://host.example/v"
        );
    }

    #[test]
    fn oversized_bodies_are_rejected_instead_of_read_to_end() {
        let body = std::io::Cursor::new(vec![b'a'; 32]);
        let error = super::read_limited_body(body, 8).unwrap_err();
        assert!(error.contains("上限"), "{error}");

        let body = std::io::Cursor::new(b"hello".to_vec());
        assert_eq!(super::read_limited_body(body, 8).unwrap(), "hello");
    }

    #[test]
    fn host_suffixes_match_whole_labels_only() {
        assert!(host_matches("bilibili.com", "bilibili.com"));
        assert!(host_matches("www.bilibili.com", "bilibili.com"));
        assert!(host_matches("b23.tv", "b23.tv"));
        assert!(!host_matches("evilbilibili.com", "bilibili.com"));
        assert!(!host_matches("bilibili.com.evil.example", "bilibili.com"));
        assert!(!host_matches("notb23.tv", "b23.tv"));
    }
}
