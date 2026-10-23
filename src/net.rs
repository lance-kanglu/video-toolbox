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
    fn host_suffixes_match_whole_labels_only() {
        assert!(host_matches("bilibili.com", "bilibili.com"));
        assert!(host_matches("www.bilibili.com", "bilibili.com"));
        assert!(host_matches("b23.tv", "b23.tv"));
        assert!(!host_matches("evilbilibili.com", "bilibili.com"));
        assert!(!host_matches("bilibili.com.evil.example", "bilibili.com"));
        assert!(!host_matches("notb23.tv", "b23.tv"));
    }
}

/// 把文本里 URL 的查询串裁掉；错误 / 日志落盘前统一过一遍。
///
/// 签名直链、tracking 参数与某些服务的 key 都可能出现在查询串里；只保留协议、
/// 主机与路径，排障时仍能看出是哪一台服务器。
pub(crate) fn redact_urls(text: &str) -> String {
    text.split_whitespace()
        .map(|token| {
            if token.contains("://") {
                token.split(['?', '#']).next().unwrap_or(token)
            } else {
                token
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}
