//! 带时点的转写：解析在线字幕、保存时点信息，并渲染成交给模型的带时间戳文本。
//!
//! Whisper 的响应与在线字幕都带分段时间，`transcript.txt` 只保留纯文本，这里额外
//! 把分段写进 `transcript.timed.json`，供「启用视觉校验」按转写时点抽帧。

use serde::{Deserialize, Serialize};

/// 时点转写落盘的文件名。
pub const TIMED_TRANSCRIPT_FILE: &str = "transcript.timed.json";

/// 一段带起止时点的转写文字；时间单位为秒。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

#[derive(Serialize, Deserialize)]
struct TimedTranscript {
    segments: Vec<Segment>,
}

/// 把分段序列化成 `transcript.timed.json` 的正文。
pub fn timed_json(segments: &[Segment]) -> Result<String, String> {
    serde_json::to_string(&TimedTranscript {
        segments: segments.to_vec(),
    })
    .map_err(|error| format!("时点转写序列化失败：{error}"))
}

/// 读回 `transcript.timed.json`；格式不对或没有有效分段都返回 `None`。
pub fn parse_timed_json(text: &str) -> Option<Vec<Segment>> {
    let file: TimedTranscript = serde_json::from_str(text).ok()?;
    let segments: Vec<Segment> = file
        .segments
        .into_iter()
        .filter_map(normalize_segment)
        .collect();
    (!segments.is_empty()).then_some(segments)
}

fn normalize_segment(mut segment: Segment) -> Option<Segment> {
    segment.text = segment.text.trim().to_string();
    if segment.text.is_empty() || !segment.start.is_finite() || !segment.end.is_finite() {
        return None;
    }
    if segment.start < 0.0 {
        segment.start = 0.0;
    }
    if segment.end < segment.start {
        segment.end = segment.start;
    }
    Some(segment)
}

/// 只保留正文，一行一段，和旧版 `transcript.txt` 的形状一致。
pub fn plain_text(segments: &[Segment]) -> String {
    segments
        .iter()
        .map(|segment| segment.text.trim())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// 渲染给模型看的时间轴：`[开始 - 结束] 正文`，按字符上限截断。
pub fn format_timed(segments: &[Segment], max_chars: usize) -> String {
    let mut out = String::new();
    for segment in segments {
        let text = segment.text.trim();
        if text.is_empty() {
            continue;
        }
        out.push('[');
        out.push_str(&clock_ms(segment.start));
        out.push_str(" - ");
        out.push_str(&clock_ms(segment.end));
        out.push_str("] ");
        out.push_str(text);
        out.push('\n');
    }
    let out = out.trim_end().to_string();
    truncate_chars(&out, max_chars)
}

/// `HH:MM:SS.mmm` 形式的时钟；负数与非法值按 0 处理。
pub fn clock_ms(seconds: f64) -> String {
    let seconds = if seconds.is_finite() && seconds > 0.0 {
        seconds
    } else {
        0.0
    };
    let total_ms = (seconds * 1000.0).round() as u64;
    let hours = total_ms / 3_600_000;
    let minutes = (total_ms % 3_600_000) / 60_000;
    let secs = (total_ms % 60_000) / 1000;
    let millis = total_ms % 1000;
    format!("{hours:02}:{minutes:02}:{secs:02}.{millis:03}")
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push('…');
    out
}

/// 解析在线字幕为带时点的分段；支持 SRT / VTT / ASS / SSA。
pub fn parse_subtitle(content: &str, extension: &str) -> Vec<Segment> {
    let normalized = content
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let extension = extension.trim_start_matches('.').to_ascii_lowercase();
    let looks_like_ass = normalized.contains("[Events]")
        && normalized
            .lines()
            .any(|line| line.trim_start().starts_with("Dialogue:"));
    if extension == "ass" || extension == "ssa" || looks_like_ass {
        return parse_ass(&normalized);
    }
    parse_cues(&normalized)
}

/// SRT 与 VTT 都是「空行分块 + 一行时间轴 + 若干正文行」；VTT 的头部与 NOTE 块
/// 没有时间轴，自动跳过。
fn parse_cues(content: &str) -> Vec<Segment> {
    let mut segments = Vec::new();
    for block in content.split("\n\n") {
        let lines: Vec<&str> = block
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        let Some(timing_index) = lines.iter().position(|line| line.contains("-->")) else {
            continue;
        };
        let Some((start, end)) = parse_cue_timing(lines[timing_index]) else {
            continue;
        };
        let text = lines[timing_index + 1..]
            .iter()
            .map(|line| strip_subtitle_markup(line))
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if text.is_empty() {
            continue;
        }
        segments.push(Segment { start, end, text });
    }
    segments
}

fn parse_cue_timing(line: &str) -> Option<(f64, f64)> {
    let (left, right) = line.split_once("-->")?;
    let start = parse_timecode(left)?;
    let end_token = right.split_whitespace().next()?;
    let end = parse_timecode(end_token)?;
    Some((start, end))
}

fn parse_timecode(text: &str) -> Option<f64> {
    let text = text.trim().replace(',', ".");
    let seconds = match text.split(':').collect::<Vec<_>>().as_slice() {
        [hours, minutes, seconds] => {
            hours.parse::<f64>().ok()? * 3600.0
                + minutes.parse::<f64>().ok()? * 60.0
                + seconds.parse::<f64>().ok()?
        }
        [minutes, seconds] => minutes.parse::<f64>().ok()? * 60.0 + seconds.parse::<f64>().ok()?,
        _ => return None,
    };
    seconds.is_finite().then_some(seconds)
}

/// ASS / SSA 的 `[Events]`：`Format:` 给出字段顺序，`Dialogue:` 之后是正文。
fn parse_ass(content: &str) -> Vec<Segment> {
    let mut fields: Vec<String> = Vec::new();
    let mut segments = Vec::new();
    for raw in content.lines() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("Format:") {
            fields = rest
                .split(',')
                .map(|field| field.trim().to_ascii_lowercase())
                .collect();
            continue;
        }
        let Some(rest) = line.strip_prefix("Dialogue:") else {
            continue;
        };
        if fields.is_empty() {
            continue;
        }
        let values: Vec<&str> = rest.trim_start().splitn(fields.len(), ',').collect();
        if values.len() < fields.len() {
            continue;
        }
        let value = |name: &str| {
            fields
                .iter()
                .position(|field| field == name)
                .and_then(|index| values.get(index))
                .copied()
        };
        let Some(start) = value("start").and_then(parse_timecode) else {
            continue;
        };
        let Some(end) = value("end").and_then(parse_timecode) else {
            continue;
        };
        let text = value("text")
            .unwrap_or("")
            .replace("\\N", " ")
            .replace("\\n", " ")
            .replace("\\h", " ");
        let text = strip_subtitle_markup(&text);
        if text.is_empty() {
            continue;
        }
        segments.push(Segment { start, end, text });
    }
    segments
}

/// 去掉 `<i>` / `<c>` 这类标签与 ASS 的 `{...}` 样式覆盖，压成一行。
fn strip_subtitle_markup(line: &str) -> String {
    let mut out = String::new();
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '<' {
            for next in chars.by_ref() {
                if next == '>' {
                    break;
                }
            }
            out.push(' ');
        } else if ch == '{' {
            for next in chars.by_ref() {
                if next == '}' {
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::{
        Segment, clock_ms, format_timed, parse_subtitle, parse_timed_json, plain_text, timed_json,
    };

    #[test]
    fn srt_and_vtt_keep_their_timing() {
        let srt = "1\r\n00:00:01,000 --> 00:00:02,000\r\n你好 <i>世界</i>\r\n\r\n2\r\n00:00:03,500 --> 00:00:04,250\r\n第二句\r\n";
        let segments = parse_subtitle(srt, "srt");
        assert_eq!(segments.len(), 2);
        assert!((segments[0].start - 1.0).abs() < 1e-9);
        assert!((segments[0].end - 2.0).abs() < 1e-9);
        assert_eq!(segments[0].text, "你好 世界");
        assert!((segments[1].start - 3.5).abs() < 1e-9);
        assert!((segments[1].end - 4.25).abs() < 1e-9);
        assert_eq!(plain_text(&segments), "你好 世界\n第二句");

        let vtt = "WEBVTT\n\nNOTE skip this\n\n1\n00:00:01.000 --> 00:00:02.000 align:start\nHello <c>world</c>\n";
        let segments = parse_subtitle(vtt, "vtt");
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].text, "Hello world");
    }

    #[test]
    fn ass_dialogue_lines_are_parsed_without_style_noise() {
        let ass = "[Script Info]\nTitle: test\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:08.55,0:00:09.92,Default,,0,0,0,,{\\b1}当生产完成以后{\\b0}\nDialogue: 0,0:00:10.00,0:00:11.00,Default,,0,0,0,,第一行\\N第二行\n";
        let segments = parse_subtitle(ass, "ass");
        assert_eq!(segments.len(), 2);
        assert!((segments[0].start - 8.55).abs() < 1e-6);
        assert!((segments[0].end - 9.92).abs() < 1e-6);
        assert_eq!(segments[0].text, "当生产完成以后");
        assert_eq!(segments[1].text, "第一行 第二行");
    }

    #[test]
    fn timed_transcript_round_trips_and_formats_for_the_model() {
        let segments = vec![
            Segment {
                start: 8.55,
                end: 9.92,
                text: "当生产完成以后".to_string(),
            },
            Segment {
                start: 9.96,
                end: 11.11,
                text: "你形成的库存商品".to_string(),
            },
        ];
        let json = timed_json(&segments).unwrap();
        let parsed = parse_timed_json(&json).unwrap();
        assert_eq!(parsed, segments);
        assert_eq!(clock_ms(8.55), "00:00:08.550");
        let text = format_timed(&parsed, 10_000);
        assert!(
            text.contains("[00:00:08.550 - 00:00:09.920] 当生产完成以后"),
            "{text}"
        );
        assert!(
            text.contains("[00:00:09.960 - 00:00:11.110] 你形成的库存商品"),
            "{text}"
        );
    }

    #[test]
    fn bad_timed_payloads_are_ignored() {
        assert!(parse_timed_json("not json").is_none());
        assert!(parse_timed_json(r#"{"segments":[]}"#).is_none());
        assert!(parse_timed_json(r#"{"segments":[{"start":1,"end":2,"text":"  "}]}"#).is_none());
    }

    #[test]
    fn timed_text_truncates_by_chars() {
        let segments = vec![Segment {
            start: 1.0,
            end: 2.0,
            text: "一二三四".to_string(),
        }];
        assert!(format_timed(&segments, 10).ends_with('…'));
    }
}
