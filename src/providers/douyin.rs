//! 抖音分享页解析 provider。
//!
//! yt-dlp 的 Douyin 提取器在 web detail JSON 这一步被反爬挡住时，改走
//! `iesdouyin.com/share/video/<id>` 的 `_ROUTER_DATA`。这里只做「URL / HTML → 视频模型」，
//! 下载编排由 `download` 负责；纯函数都可以在离线单测里覆盖。

use crate::net::{host_matches, host_of};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use ureq::ResponseExt as _;

/// 抖音分享页只认移动端 UA；桌面 UA 会被跳到需要签名校验的 `www.douyin.com`。
const DOUYIN_MOBILE_UA: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) \
     AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Mobile/15E148 Safari/604.1";
/// 抖音媒体流的防盗链不严格，但带上站点根地址与浏览器一致。
pub(crate) const DOUYIN_REFERER: &str = "https://www.douyin.com/";

/// 抖音分享页解析出来的一份视频信息。
struct DouyinMedia {
    id: String,
    title: String,
    uploader: Option<String>,
    duration: Option<i64>,
    width: Option<u32>,
    height: Option<u32>,
    cover: Option<String>,
    play_url: String,
}

/// 在后台线程里抓分享页：ureq 是阻塞 API，不能直接占用 tokio worker。
pub(crate) async fn fetch(
    url: &str,
    cookies: Option<&Path>,
) -> Result<yt_dlp::model::Video, String> {
    let url = url.to_string();
    let cookies = cookies.map(Path::to_path_buf);
    tokio::task::spawn_blocking(move || fetch_douyin_video_blocking(&url, cookies.as_deref()))
        .await
        .map_err(|error| format!("抖音分享页解析任务异常：{error}"))?
}

fn fetch_douyin_video_blocking(
    url: &str,
    cookies: Option<&Path>,
) -> Result<yt_dlp::model::Video, String> {
    let cookies = cookies.ok_or_else(|| "抖音分享页解析需要 cookies.txt".to_string())?;
    let id = match douyin_id_from_url(url) {
        Some(id) => id,
        None => {
            let final_url = resolve_douyin_url(url)?;
            douyin_id_from_url(&final_url)
                .ok_or_else(|| format!("无法从抖音链接里解析出视频 ID：{final_url}"))?
        }
    };
    let html = fetch_douyin_share_page(&id, cookies)?;
    let media = parse_douyin_router_data(&html)?;
    crate::logger::info(format!(
        "抖音分享页兜底解析：{} · {} · {} 秒",
        media.title,
        media.uploader.as_deref().unwrap_or("未知作者"),
        media.duration.unwrap_or(0)
    ));
    douyin_video(media)
}

/// 抖音短链 (`v.douyin.com/...`) 先跟一次重定向，拿到真正的 `/video/<id>`。
fn resolve_douyin_url(url: &str) -> Result<String, String> {
    let response = ureq::get(url)
        .header("User-Agent", DOUYIN_MOBILE_UA)
        .header(
            "Accept",
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        )
        .header("Accept-Language", "zh-CN,zh;q=0.9,en;q=0.8")
        .config()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .call()
        .map_err(|error| format!("解析抖音短链接失败：{error}"))?;
    let status = response.status().as_u16();
    let final_url = response.get_uri().to_string();
    if !(200..300).contains(&status) {
        return Err(format!("抖音短链接返回 HTTP {status}"));
    }
    Ok(final_url)
}

/// 带 cookies 请求 `iesdouyin.com` 的分享页；移动端 UA 才会把视频数据渲染进 HTML。
fn fetch_douyin_share_page(id: &str, cookies: &Path) -> Result<String, String> {
    let path = format!("/share/video/{id}/");
    let url = format!("https://www.iesdouyin.com{path}");
    let cookie = douyin_cookie_header(cookies, "www.iesdouyin.com", &path)?;
    if cookie.is_empty() {
        return Err("cookies.txt 里没有可用于 iesdouyin.com 的 cookies".to_string());
    }
    let mut response = ureq::get(&url)
        .header("User-Agent", DOUYIN_MOBILE_UA)
        .header(
            "Accept",
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        )
        .header("Accept-Language", "zh-CN,zh;q=0.9,en;q=0.8")
        .header("Referer", DOUYIN_REFERER)
        .header("Cookie", &cookie)
        .config()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .call()
        .map_err(|error| format!("请求抖音分享页失败：{error}"))?;
    let status = response.status().as_u16();
    let text = response.body_mut().read_to_string().unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(format!("抖音分享页返回 HTTP {status}"));
    }
    if text.is_empty() {
        return Err("抖音分享页返回了空内容".to_string());
    }
    Ok(text)
}

/// 从 cookies.txt 里挑出适用于目标主机与路径的 cookies，拼成 `Cookie` 请求头。
///
/// 分享页只需要 `.iesdouyin.com` 的 `ttwid`；部分浏览器导出只留了 `.douyin.com` 的
/// 同名 cookie，所以匹配不到时退而求其次，把所有 `douyin.com` 域的 cookie 都带上。
fn douyin_cookie_header(cookies: &Path, host: &str, path: &str) -> Result<String, String> {
    let bytes =
        std::fs::read(cookies).map_err(|error| format!("读取 cookies.txt 失败：{error}"))?;
    let text = String::from_utf8_lossy(&bytes);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);
    Ok(cookie_header_from_text(&text, host, path, now))
}

fn cookie_header_from_text(text: &str, host: &str, path: &str, now: u64) -> String {
    let mut matched = Vec::new();
    let mut douyin_fallback = Vec::new();
    for line in text.lines() {
        let line = line.strip_prefix("#HttpOnly_").unwrap_or(line);
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.splitn(7, '\t').collect();
        if fields.len() < 7 {
            continue;
        }
        let domain = fields[0];
        let cookie_path = fields[2];
        let expires = fields[4].parse::<u64>().unwrap_or(0);
        if expires > 0 && expires < now {
            continue;
        }
        if !cookie_path_matches(cookie_path, path) {
            continue;
        }
        let pair = format!("{}={}", fields[5], fields[6]);
        if cookie_domain_matches(domain, host) {
            matched.push(pair);
        } else if domain
            .trim_start_matches('.')
            .eq_ignore_ascii_case("douyin.com")
            || domain
                .trim_start_matches('.')
                .to_ascii_lowercase()
                .ends_with(".douyin.com")
        {
            douyin_fallback.push(pair);
        }
    }
    let mut chosen = matched;
    if chosen.is_empty() {
        chosen = douyin_fallback;
    } else if !chosen.iter().any(|pair| pair.starts_with("ttwid="))
        && let Some(ttwid) = douyin_fallback
            .into_iter()
            .find(|pair| pair.starts_with("ttwid="))
    {
        // 目标域只导出了别的 cookie 时，用 `.douyin.com` 的同名 `ttwid` 补上。
        chosen.push(ttwid);
    }
    chosen.join("; ")
}

fn cookie_domain_matches(domain: &str, host: &str) -> bool {
    let domain = domain.trim_start_matches('.');
    host.eq_ignore_ascii_case(domain)
        || host
            .to_ascii_lowercase()
            .ends_with(&format!(".{}", domain.to_ascii_lowercase()))
}

fn cookie_path_matches(cookie_path: &str, request_path: &str) -> bool {
    if cookie_path == "/" {
        return true;
    }
    request_path == cookie_path || request_path.starts_with(&format!("{cookie_path}/"))
}

/// 抖音链接统一落到 `/video/<id>` 或 `/share/video/<id>` 这两种形态。
fn douyin_id_from_url(url: &str) -> Option<String> {
    let rest = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url);
    let path = rest.split(['?', '#']).next().unwrap_or(rest);
    let marker = "/video/";
    let start = path.find(marker)? + marker.len();
    let id: String = path[start..]
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect();
    (!id.is_empty()).then_some(id)
}

pub(crate) fn is_douyin_url(url: &str) -> bool {
    let host = host_of(url);
    let host = host.split(':').next().unwrap_or(host);
    is_douyin_host(host)
}

fn is_douyin_host(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    host_matches(&host, "douyin.com") || host_matches(&host, "iesdouyin.com")
}

/// 分享页把数据放在 `window._ROUTER_DATA = {...}` 里；从标记后截出配对的花括号。
fn json_object_after<'a>(text: &'a str, marker: &str) -> Option<&'a str> {
    let start = text.find(marker)? + marker.len();
    let rest = &text[start..];
    let brace = rest.find('{')?;
    let rest = &rest[brace..];
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (index, ch) in rest.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&rest[..=index]);
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_douyin_router_data(html: &str) -> Result<DouyinMedia, String> {
    let json = json_object_after(html, "window._ROUTER_DATA")
        .ok_or_else(|| "抖音分享页里没有 _ROUTER_DATA".to_string())?;
    let value: serde_json::Value = serde_json::from_str(json)
        .map_err(|error| format!("解析抖音 _ROUTER_DATA 失败：{error}"))?;
    let item = find_video_info_item(&value)
        .ok_or_else(|| "抖音分享页里没有视频信息 (videoInfoRes)".to_string())?;
    parse_douyin_item(item)
}

fn find_video_info_item(value: &serde_json::Value) -> Option<&serde_json::Value> {
    if let Some(item) = value
        .get("videoInfoRes")
        .and_then(|info| info.get("item_list"))
        .and_then(serde_json::Value::as_array)
        .and_then(|items| items.first())
    {
        return Some(item);
    }
    match value {
        serde_json::Value::Object(map) => map.values().find_map(find_video_info_item),
        serde_json::Value::Array(items) => items.iter().find_map(find_video_info_item),
        _ => None,
    }
}

fn parse_douyin_item(item: &serde_json::Value) -> Result<DouyinMedia, String> {
    let id = item
        .get("aweme_id")
        .or_else(|| item.get("group_id_str"))
        .and_then(serde_json::Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| "抖音视频信息里没有 ID".to_string())?
        .to_string();
    let title = item
        .get("desc")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim();
    let title = if title.is_empty() {
        format!("抖音视频 {id}")
    } else {
        title.to_string()
    };
    let uploader = item
        .pointer("/author/nickname")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    let video = item
        .get("video")
        .ok_or_else(|| "抖音视频信息里没有 video 字段".to_string())?;
    let duration = video
        .get("duration")
        .and_then(serde_json::Value::as_i64)
        .or_else(|| item.get("duration").and_then(serde_json::Value::as_i64))
        .map(|millis| (millis.max(0) + 500) / 1000);
    let width = video
        .get("width")
        .and_then(serde_json::Value::as_u64)
        .and_then(|value| u32::try_from(value).ok());
    let height = video
        .get("height")
        .and_then(serde_json::Value::as_u64)
        .and_then(|value| u32::try_from(value).ok());
    let cover = video
        .pointer("/cover/url_list/0")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    let play_url = ["play_addr", "download_addr", "play_addr_h264"]
        .iter()
        .find_map(|key| {
            video
                .get(*key)
                .and_then(|addr| addr.get("url_list"))
                .and_then(serde_json::Value::as_array)
                .and_then(|urls| urls.first())
                .and_then(serde_json::Value::as_str)
                .filter(|url| url.starts_with("http"))
        })
        .ok_or_else(|| "抖音分享页里没有可用的视频地址".to_string())?;
    // 分享页给的是带水印的 `playwm`；同一套 CDN 的 `play` 返回无水印版本。
    let play_url = play_url.replace("/playwm/", "/play/");
    // 分享页默认只要 720p；源分辨率更高时把清晰度参数提到 1080p。
    let play_url = if width.is_some_and(|width| width > 1080) {
        prefer_douyin_hd(&play_url)
    } else {
        play_url
    };

    Ok(DouyinMedia {
        id,
        title,
        uploader,
        duration,
        width,
        height,
        cover,
        play_url,
    })
}

/// 把抖音直链的 `ratio` 查询参数改成 `1080p`；没有这个参数就补一个。
fn prefer_douyin_hd(url: &str) -> String {
    let Some(start) = url.find("ratio=") else {
        let separator = if url.contains('?') { '&' } else { '?' };
        return format!("{url}{separator}ratio=1080p");
    };
    let value_start = start + "ratio=".len();
    let value_end = url[value_start..]
        .find('&')
        .map(|offset| value_start + offset)
        .unwrap_or(url.len());
    format!("{}ratio=1080p{}", &url[..start], &url[value_end..])
}

/// 把分享页的数据拼成 yt-dlp 的模型：只放一条音视频合流格式，后面的流程会像处理
/// YouTube SABR 的合流格式一样，整段下载后再按需抽出 `audio.m4a`。
fn douyin_video(media: DouyinMedia) -> Result<yt_dlp::model::Video, String> {
    let resolution = match (media.width, media.height) {
        (Some(width), Some(height)) => Some(format!("{width}x{height}")),
        _ => None,
    };
    let webpage_url = format!("https://www.douyin.com/video/{}", media.id);
    let value = serde_json::json!({
        "id": media.id,
        "title": media.title.clone(),
        "description": media.title,
        "duration": media.duration,
        "webpage_url": webpage_url.clone(),
        "original_url": webpage_url,
        "uploader": media.uploader,
        "thumbnail": media.cover,
        "formats": [{
            "format": "douyin",
            "format_id": "douyin",
            "format_note": "分享页合流",
            "url": media.play_url,
            "ext": "mp4",
            "protocol": "https",
            "vcodec": "h264",
            "acodec": "aac",
            "width": media.width,
            "height": media.height,
            "resolution": resolution,
            "http_headers": {
                "User-Agent": DOUYIN_MOBILE_UA,
                "Accept": "*/*",
                "Accept-Language": "zh-CN,zh;q=0.9",
                "Sec-Fetch-Mode": "navigate"
            }
        }],
        "age_limit": 0,
        "live_status": "",
        "playable_in_embed": false,
        "extractor": "Douyin",
        "extractor_key": "Douyin",
        "_version": {"version": "", "repository": "yt-dlp/yt-dlp"},
        "_type": "video"
    });
    let mut video: yt_dlp::model::Video =
        serde_json::from_value(value).map_err(|error| format!("构造抖音视频信息失败：{error}"))?;
    for format in &mut video.formats {
        format.video_id = Some(video.id.clone());
    }
    Ok(video)
}

#[cfg(test)]
mod tests {
    use super::{
        cookie_header_from_text, douyin_id_from_url, douyin_video, parse_douyin_router_data,
        prefer_douyin_hd,
    };

    const NORMAL_HTML: &str = include_str!("../../tests/fixtures/douyin/normal.html");
    const IMAGE_POST_HTML: &str = include_str!("../../tests/fixtures/douyin/image_post.html");
    const NO_MEDIA_HTML: &str = include_str!("../../tests/fixtures/douyin/no_media.html");

    #[test]
    fn douyin_urls_yield_the_video_id() {
        assert_eq!(
            douyin_id_from_url("https://www.douyin.com/video/7687984383789174035").as_deref(),
            Some("7687984383789174035")
        );
        assert_eq!(
            douyin_id_from_url(
                "https://www.iesdouyin.com/share/video/7687984383789174035/?region=CN"
            )
            .as_deref(),
            Some("7687984383789174035")
        );
        // 短链不含 ID，要先跟重定向。
        assert_eq!(
            douyin_id_from_url("https://v.douyin.com/W0wo60dbWgo/"),
            None
        );
    }

    #[test]
    fn normal_share_page_becomes_a_muxed_format() {
        let media = parse_douyin_router_data(NORMAL_HTML).expect("分享页数据");
        assert_eq!(media.title, "肩颈脊椎友好的五个动作");
        assert_eq!(media.uploader.as_deref(), Some("瑜伽老师JJ"));
        assert_eq!(media.duration, Some(118));
        assert!(!media.play_url.contains("/playwm/"));
        assert!(media.play_url.contains("/play/"));
        assert!(media.play_url.contains("ratio=1080p"));

        let video = douyin_video(media).expect("构造视频模型");
        assert_eq!(video.id, "7687984383789174035");
        assert_eq!(video.title, "肩颈脊椎友好的五个动作");
        assert_eq!(video.duration, Some(118));
        assert_eq!(video.formats.len(), 1);
        assert!(video.formats[0].format_type().is_audio_and_video());
        assert_eq!(video.formats[0].download_info.ext.as_str(), "mp4");
        assert_eq!(
            video.webpage_url.as_deref(),
            Some("https://www.douyin.com/video/7687984383789174035")
        );
    }

    #[test]
    fn image_posts_are_not_downloadable_videos() {
        match parse_douyin_router_data(IMAGE_POST_HTML) {
            Ok(_) => panic!("图文没有 video 字段，不能当成视频"),
            Err(error) => assert!(error.contains("video"), "错误里应当说明缺少 video：{error}"),
        }
    }

    #[test]
    fn an_item_without_a_play_url_is_rejected() {
        match parse_douyin_router_data(NO_MEDIA_HTML) {
            Ok(_) => panic!("没有播放地址的条目不能当成视频"),
            Err(error) => assert!(
                error.contains("没有可用的视频地址"),
                "错误里应当说明缺少地址：{error}"
            ),
        }
    }

    #[test]
    fn douyin_play_urls_are_pushed_to_1080p() {
        assert_eq!(
            prefer_douyin_hd("https://aweme.snssdk.com/aweme/v1/play/?ratio=720p&video_id=v1"),
            "https://aweme.snssdk.com/aweme/v1/play/?ratio=1080p&video_id=v1"
        );
        assert_eq!(
            prefer_douyin_hd("https://aweme.snssdk.com/aweme/v1/play/?video_id=v1"),
            "https://aweme.snssdk.com/aweme/v1/play/?video_id=v1&ratio=1080p"
        );
    }

    #[test]
    fn douyin_cookies_are_filtered_by_domain_and_expiry() {
        let text = "\
# Netscape HTTP Cookie File
.iesdouyin.com\tTRUE\t/\tTRUE\t4102444800\tttwid\tabc
.douyin.com\tTRUE\t/\tTRUE\t4102444800\tttwid\tdef
.douyin.com\tTRUE\t/\tTRUE\t10\texpired\told
";
        assert_eq!(
            cookie_header_from_text(text, "www.iesdouyin.com", "/share/video/1/", 100),
            "ttwid=abc"
        );
        assert_eq!(
            cookie_header_from_text(text, "www.douyin.com", "/video/1/", 100),
            "ttwid=def"
        );
        // 只有过期的抖音 cookie 时不能把空值或过期值塞给请求。
        let expired = ".douyin.com\tTRUE\t/\tTRUE\t10\texpired\told";
        assert!(cookie_header_from_text(expired, "www.douyin.com", "/", 100).is_empty());

        // 目标域有别的 cookie 但缺 ttwid 时，从 `.douyin.com` 补一个。
        let mixed = "\
.iesdouyin.com\tTRUE\t/\tTRUE\t4102444800\tother\t1
.douyin.com\tTRUE\t/\tTRUE\t4102444800\tttwid\tdef
";
        assert_eq!(
            cookie_header_from_text(mixed, "www.iesdouyin.com", "/share/video/1/", 100),
            "other=1; ttwid=def"
        );
    }
}
