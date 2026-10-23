//! 总结：把转写出来的文字交给 OpenAI 兼容的 `chat/completions` 接口，要回一份 Markdown。
//!
//! 协议按 OpenAI 那份写 (Bearer 鉴权、`messages`、`choices[0].message.content`)，只发
//! 各服务商都认的字段：`model`、`messages`、`temperature`、`stream`。不认识的字段一律
//! 不发，免得某些兼容实现直接 400。
//!
//! 这个模块是纯同步逻辑，不碰 GPUI：调用方负责把它扔到后台线程 (见 `download::spawn_job`)。

use crate::config::AiConfig;
use serde_json::{Value, json};
use std::time::Duration;

/// 生成一次总结的整次调用预算；长转写 + 慢模型也够用。
const SUMMARY_TIMEOUT: Duration = Duration::from_secs(180);

/// 转写文字超过这个长度就截断：再长会撞上模型的上下文上限，而且总结也不需要全文。
const MAX_TRANSCRIPT_CHARS: usize = 60_000;
/// 单次读取响应体的上限：网关错误页可能很大，不能无限读进内存。
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
/// 重试等待的上限：防止服务端给出夸张的 `Retry-After`。
const MAX_RETRY_WAIT: Duration = Duration::from_secs(30);
/// 值得重试的状态码：限流与网关 / 服务端临时故障；500 这类服务端代码错误重试也没用。
const RETRYABLE_STATUSES: [u16; 4] = [429, 502, 503, 504];

/// 把一段转写文字总结成 Markdown。
pub fn summarize(config: &AiConfig, transcript: &str) -> Result<String, String> {
    if !config.is_configured() {
        return Err("请先在「设置 → AI 模型」里填写 API Key".to_string());
    }
    let transcript = transcript.trim();
    if transcript.is_empty() {
        return Err("转写结果为空，无法总结".to_string());
    }

    let transcript = truncate(transcript, MAX_TRANSCRIPT_CHARS);
    let body = json!({
        "model": config.model,
        "messages": [
            {"role": "system", "content": config.prompt},
            {"role": "user", "content": format!("以下是视频的转写文字：\n\n{transcript}")},
        ],
        "temperature": config.temperature,
        "stream": false,
    });

    crate::logger::info(format!(
        "请求总结：{} · 模型 {} · 转写 {} 字",
        crate::net::redact_text(&config.chat_endpoint()),
        config.model,
        transcript.chars().count()
    ));
    let text = post_chat(config, &body, SUMMARY_TIMEOUT)?;
    let content = extract_content(&text)?.trim().to_string();
    if content.is_empty() {
        return Err("接口返回了空内容".to_string());
    }
    Ok(strip_code_fence(&content).to_string())
}

/// 发一次 chat 请求：最多四趟，只对网络错误与 429 / 502 / 503 / 504 重试。
fn post_chat(config: &AiConfig, body: &Value, timeout: Duration) -> Result<String, String> {
    let url = config.chat_endpoint();
    let payload =
        serde_json::to_string(body).map_err(|error| format!("请求体序列化失败：{error}"))?;
    let authorization = format!("Bearer {}", config.api_key.trim());

    let mut last_error: Option<String> = None;
    // 服务端给了 Retry-After 就按它等，否则按指数退避。
    let mut wait: Option<Duration> = None;
    for attempt in 0..4u32 {
        if attempt > 0 {
            let backoff = Duration::from_millis(800 * (1 << attempt.min(2)));
            std::thread::sleep(wait.take().unwrap_or(backoff).min(MAX_RETRY_WAIT));
        }

        let response = ureq::post(&url)
            .header("Authorization", &authorization)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .config()
            .http_status_as_error(false)
            .timeout_global(Some(timeout))
            .build()
            .send(payload.as_str());

        let mut response = match response {
            Ok(response) => response,
            Err(error) => {
                let message = crate::net::redact_text(&format!("请求 {url} 失败：{error}"));
                crate::logger::warn(format!(
                    "请求 {} 失败 (第 {} 次)：{message}",
                    crate::net::redact_text(&url),
                    attempt + 1
                ));
                last_error = Some(message);
                continue;
            }
        };

        let status = response.status().as_u16();
        // 先读 Retry-After：后面要把 body 借走。
        let retry_after = parse_retry_after(
            response
                .headers()
                .get("Retry-After")
                .and_then(|value| value.to_str().ok()),
        );
        let text =
            crate::net::read_limited_body(response.body_mut().as_reader(), MAX_RESPONSE_BYTES)
                .map_err(|error| format!("总结接口返回 {status} 后读取响应体失败：{error}"))?;
        if (200..300).contains(&status) {
            return Ok(text);
        }

        let detail = extract_error_message(&text).unwrap_or_else(|| truncate(&text, 300));
        // 服务商的报错里可能回显请求地址或 key，进日志与状态栏之前先脱敏。
        let message = crate::net::redact_text(&describe_status(status, &detail));
        if !should_retry(status) {
            crate::logger::error(format!("总结接口返回 {status}：{message}"));
            return Err(message);
        }
        if attempt + 1 < 4 {
            crate::logger::warn(format!(
                "总结接口返回 {status} (第 {} 次)，{:?} 后重试",
                attempt + 1,
                retry_after
                    .unwrap_or_else(|| Duration::from_millis(800 * (1 << (attempt + 1).min(2))))
            ));
        }
        wait = retry_after;
        last_error = Some(message);
    }

    Err(last_error.unwrap_or_else(|| "请求接口失败".to_string()))
}

/// 这个状态码值不值得重试。
fn should_retry(status: u16) -> bool {
    RETRYABLE_STATUSES.contains(&status)
}

/// `Retry-After` 的秒数写法；日期写法少见，交给指数退避兜底。
fn parse_retry_after(value: Option<&str>) -> Option<Duration> {
    value?.trim().parse::<u64>().ok().map(Duration::from_secs)
}

/// 状态码 + 服务商给的原文，拼成一句能照着排查的中文。
fn describe_status(status: u16, detail: &str) -> String {
    let hint = match status {
        400 => "请求格式有问题 (也可能是不支持某个可选参数)",
        401 => "API Key 无效或已失效",
        402 => "账户余额不足",
        403 => "该 Key 无权访问此模型",
        404 => "路径不存在，检查地址是不是少写了 /v1 或服务商要求的路径前缀",
        422 => "请求参数不被接受",
        429 => "请求过于频繁或额度不足",
        500..=599 => "服务端临时故障",
        _ => "接口返回异常",
    };
    format!("接口返回 {status} ({hint})：{detail}")
}

fn extract_content(text: &str) -> Result<String, String> {
    let value: Value = serde_json::from_str(text)
        .map_err(|error| format!("响应不是合法 JSON：{error} (原文：{})", truncate(text, 200)))?;
    let content = value
        .get("choices")
        .and_then(|choices| choices.get(0))
        .and_then(|choice| choice.get("message"))
        .and_then(|message| message.get("content"))
        .and_then(Value::as_str)
        .ok_or_else(|| {
            format!(
                "响应里没有 choices[0].message.content (原文：{})",
                truncate(text, 200)
            )
        })?;
    Ok(content.to_string())
}

fn extract_error_message(text: &str) -> Option<String> {
    let value: Value = serde_json::from_str(text).ok()?;
    value
        .get("error")
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str)
        .or_else(|| value.get("message").and_then(Value::as_str))
        .map(str::to_string)
}

/// 有些模型会把整篇 Markdown 包进 ```` ```markdown ```` 里，剥掉再渲染。
fn strip_code_fence(text: &str) -> &str {
    let text = text.trim();
    let Some(rest) = text.strip_prefix("```") else {
        return text;
    };
    // 跳过语言标注那一行。
    let Some(rest) = rest.split_once('\n').map(|(_, body)| body) else {
        return text;
    };
    rest.strip_suffix("```").map(str::trim).unwrap_or(rest)
}

/// 按字符 (而非字节) 截断，避免把中文切坏。
fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::{describe_status, extract_content, strip_code_fence, summarize, truncate};
    use crate::config::AiConfig;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::time::Duration;

    /// 起一个只应答一次的本地 HTTP 服务，返回它的根地址与「收到的请求」。
    ///
    /// 读到 300 毫秒没有新数据就当作请求发完了：ureq 用的是 keep-alive，
    /// 客户端在拿到响应之前不会主动断开。
    fn serve_once(status: u16, body: &'static str) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_millis(300)))
                .unwrap();
            let mut request = Vec::new();
            let mut buffer = [0u8; 4096];
            // 读到「头部结束 + Content-Length 指定的正文长度」为止；读超时兜底。
            let mut expected: Option<usize> = None;
            loop {
                match stream.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(read) => {
                        request.extend_from_slice(&buffer[..read]);
                        if expected.is_none()
                            && let Some(index) = request.windows(4).position(|w| w == b"\r\n\r\n")
                        {
                            let headers = String::from_utf8_lossy(&request[..index]).to_lowercase();
                            let length = headers
                                .split("\r\n")
                                .find_map(|line| line.strip_prefix("content-length:"))
                                .and_then(|value| value.trim().parse::<usize>().ok())
                                .unwrap_or(0);
                            expected = Some(index + 4 + length);
                        }
                        if expected.is_some_and(|total| request.len() >= total) {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let response = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
            String::from_utf8_lossy(&request).to_string()
        });
        (format!("http://{address}"), handle)
    }

    #[test]
    fn summary_round_trip_sends_bearer_and_reads_the_first_choice() {
        let (base_url, server) = serve_once(
            200,
            r###"{"choices":[{"message":{"content":"## 总结"}}]}"###,
        );
        let config = AiConfig {
            base_url,
            api_key: "sk-test".to_string(),
            ..Default::default()
        };
        let summary = summarize(&config, "转写文字").unwrap();
        assert_eq!(summary, "## 总结");

        let request = server.join().unwrap();
        assert!(request.starts_with("POST /chat/completions"), "{request}");
        assert!(
            request
                .to_lowercase()
                .contains("authorization: bearer sk-test"),
            "{request}"
        );
        assert!(request.contains("转写文字"), "{request}");
    }

    #[test]
    fn a_rejected_key_reads_as_a_key_problem() {
        let (base_url, server) = serve_once(401, r#"{"error":{"message":"bad key"}}"#);
        let config = AiConfig {
            base_url,
            api_key: "sk-test".to_string(),
            ..Default::default()
        };
        let error = summarize(&config, "文字").unwrap_err();
        assert!(error.contains("API Key"), "{error}");
        assert!(error.contains("bad key"), "{error}");
        server.join().unwrap();
    }

    #[test]
    fn error_bodies_are_redacted_before_reaching_the_status_bar() {
        let (base_url, server) = serve_once(
            401,
            r#"{"error":{"message":"bad key sk-secret at https://api.example/v1?key=sk-secret2"}}"#,
        );
        let config = AiConfig {
            base_url,
            api_key: "sk-test".to_string(),
            ..Default::default()
        };
        let error = summarize(&config, "文字").unwrap_err();
        assert!(!error.contains("sk-secret"), "密钥不能进状态栏：{error}");
        assert!(!error.contains("key="), "查询串不能进状态栏：{error}");
        assert!(error.contains("API Key"), "{error}");
        server.join().unwrap();
    }

    #[test]
    fn a_missing_key_is_reported_before_any_request() {
        let error = summarize(&AiConfig::default(), "文字").unwrap_err();
        assert!(error.contains("API Key"), "{error}");
    }

    #[test]
    fn content_comes_from_the_first_choice() {
        let text = "{\"choices\":[{\"message\":{\"content\":\"## 标题\\n正文\"}}]}";
        assert_eq!(extract_content(text).unwrap(), "## 标题\n正文");
    }

    #[test]
    fn a_payload_without_choices_is_an_error() {
        assert!(extract_content(r#"{"data":[]}"#).is_err());
        assert!(extract_content("not json").is_err());
    }

    #[test]
    fn statuses_map_to_actionable_hints() {
        assert!(describe_status(401, "bad key").contains("API Key"));
        assert!(describe_status(404, "nope").contains("/v1"));
        assert!(describe_status(503, "down").contains("服务端"));
    }

    #[test]
    fn only_transient_statuses_are_retried() {
        for status in [429, 502, 503, 504] {
            assert!(super::should_retry(status), "{status} 应当重试");
        }
        for status in [400, 401, 403, 404, 500, 501, 505] {
            assert!(!super::should_retry(status), "{status} 不该重试");
        }
        assert_eq!(
            super::parse_retry_after(Some(" 7 ")),
            Some(Duration::from_secs(7))
        );
        assert_eq!(
            super::parse_retry_after(Some("Wed, 21 Oct 2015 07:28:00 GMT")),
            None
        );
        assert_eq!(super::parse_retry_after(None), None);
    }

    #[test]
    fn code_fences_are_stripped_but_plain_text_is_kept() {
        assert_eq!(strip_code_fence("```markdown\n## 标题\n```"), "## 标题");
        assert_eq!(strip_code_fence("## 标题"), "## 标题");
    }

    #[test]
    fn truncate_counts_chars_not_bytes() {
        assert_eq!(truncate("中文", 10), "中文");
        assert_eq!(truncate("一二三四", 2), "一二…");
    }
    #[test]
    fn the_documented_summary_timeout_is_180_seconds() {
        assert_eq!(super::SUMMARY_TIMEOUT.as_secs(), 180);
    }
}
