//! External subtitle (`.srt` / `.vtt`) parsing, sidecar discovery, timed cue lookup,
//! and global subtitle display preferences.

use std::{
    io::Read,
    path::{Path, PathBuf},
};

use assetcraft::local_file;
use serde::{Deserialize, Serialize};

use crate::desktop_movie_audio::language_display_name;

/// Relative font scale for the video player's subtitle overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubtitleFontSize {
    Small,
    #[default]
    Medium,
    Large,
    ExtraLarge,
}

impl SubtitleFontSize {
    #[allow(dead_code)]
    pub fn scale(self) -> f32 {
        match self {
            Self::Small => 0.80,
            Self::Medium => 1.0,
            Self::Large => 1.25,
            Self::ExtraLarge => 1.50,
        }
    }
}

/// Vertical placement of the subtitle overlay inside the video frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubtitlePosition {
    #[default]
    Bottom,
    Top,
}

/// Background style behind rendered subtitle text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubtitleBackground {
    #[default]
    SemiTransparent,
    Solid,
    OutlineOnly,
}

/// Text color preset for the subtitle overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubtitleColor {
    #[default]
    White,
    Yellow,
    Cyan,
}

impl SubtitleColor {
    #[allow(dead_code)]
    pub fn to_rgb(self) -> [u8; 3] {
        match self {
            Self::White => [255, 255, 255],
            Self::Yellow => [255, 232, 92],
            Self::Cyan => [125, 238, 255],
        }
    }
}

fn default_true() -> bool {
    true
}

/// Global user preferences for video subtitle discovery and overlay appearance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtitlePreferences {
    #[serde(default = "default_true")]
    pub auto_load: bool,
    #[serde(default)]
    pub font_size: SubtitleFontSize,
    #[serde(default)]
    pub position: SubtitlePosition,
    #[serde(default)]
    pub background: SubtitleBackground,
    #[serde(default)]
    pub color: SubtitleColor,
}

impl Default for SubtitlePreferences {
    fn default() -> Self {
        Self {
            auto_load: true,
            font_size: SubtitleFontSize::Medium,
            position: SubtitlePosition::Bottom,
            background: SubtitleBackground::SemiTransparent,
            color: SubtitleColor::White,
        }
    }
}

const MAX_SUBTITLE_BYTES: u64 = 16 << 20;
const MAX_CUES: usize = 100_000;
const MAX_SIDECARS: usize = 32;

/// A single timed subtitle cue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubtitleCue {
    pub start_ns: i64,
    pub end_ns: i64,
    pub text: String,
}

/// A parsed external subtitle file ready for timed overlay rendering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubtitleTrack {
    pub path: PathBuf,
    pub label: String,
    pub cues: Vec<SubtitleCue>,
}

impl SubtitleTrack {
    /// Return the combined subtitle text active at `position_ns`, if any.
    pub fn active_text(&self, position_ns: i64) -> Option<String> {
        if self.cues.is_empty() || position_ns < 0 {
            return None;
        }
        // Cues are sorted by `start_ns`; stop scanning once `start_ns > position_ns`.
        let upper = self.cues.partition_point(|cue| cue.start_ns <= position_ns);
        let mut active: Vec<&str> = Vec::new();
        for cue in &self.cues[..upper] {
            if position_ns < cue.end_ns && !cue.text.is_empty() {
                active.push(&cue.text);
            }
        }
        if active.is_empty() {
            None
        } else {
            Some(active.join("\n"))
        }
    }
}

/// Returns `true` if `path` has a supported subtitle extension (`.srt` or `.vtt`).
pub fn is_subtitle_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("srt") || ext.eq_ignore_ascii_case("vtt"))
}

/// Load and parse an external `.srt` or `.vtt` subtitle file.
pub fn load_subtitle_file(path: &Path) -> Result<SubtitleTrack, String> {
    let file = local_file::open_read(path)
        .map_err(|error| format!("Could not open subtitle file: {error}"))?;
    let meta = file
        .metadata()
        .map_err(|error| format!("Could not read subtitle metadata: {error}"))?;
    if !meta.is_file() {
        return Err(String::from("Subtitle path is not a regular file"));
    }
    if meta.len() > MAX_SUBTITLE_BYTES {
        return Err(String::from("Subtitle file exceeds the 16 MiB limit"));
    }
    let mut bytes = Vec::with_capacity(meta.len().min(MAX_SUBTITLE_BYTES) as usize);
    file.take(MAX_SUBTITLE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("Could not read subtitle file: {error}"))?;
    if bytes.len() as u64 > MAX_SUBTITLE_BYTES {
        return Err(String::from("Subtitle file exceeds the 16 MiB limit"));
    }
    let ext = path.extension().and_then(|e| e.to_str());
    let cues = parse_subtitle_bytes(&bytes, ext)?;
    Ok(SubtitleTrack {
        path: path.to_path_buf(),
        label: subtitle_label(path, None),
        cues,
    })
}

/// Auto-discover and load `.srt` / `.vtt` sidecar files matching `video_path` in the same folder.
///
/// Matches `<stem>.srt`, `<stem>.vtt`, and language/variant sidecars such as `<stem>.en.srt`
/// or `<stem>.ja.vtt` against both `video_path`'s stem and an optional `display_name` stem
/// (so materialized Managed library previews whose primary file is `<uuid>.mp4` still match
/// companion sidecars named after the original video). Unreadable or invalid sidecars are
/// skipped so video playback still opens.
pub fn discover_sidecars(video_path: &Path, display_name: Option<&str>) -> Vec<SubtitleTrack> {
    let Some(parent) = video_path.parent() else {
        return Vec::new();
    };
    let mut stems: Vec<String> = Vec::new();
    if let Some(stem) = video_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
    {
        stems.push(stem.to_owned());
    }
    if let Some(display_stem) = display_name
        .and_then(|name| Path::new(name).file_stem())
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        && !stems.iter().any(|s| s.eq_ignore_ascii_case(display_stem))
    {
        stems.push(display_stem.to_owned());
    }
    if stems.is_empty() {
        return Vec::new();
    }

    let Ok(entries) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut candidates: Vec<(bool, String, PathBuf, String)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !is_subtitle_path(&path) {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let Some(sub_stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let sub_stem_lower = sub_stem.to_ascii_lowercase();
        let matched = stems.iter().find_map(|stem| {
            let stem_lower = stem.to_ascii_lowercase();
            let prefix_lower = format!("{stem_lower}.");
            let exact = sub_stem_lower == stem_lower;
            if exact || sub_stem_lower.starts_with(&prefix_lower) {
                Some((exact, stem.clone()))
            } else {
                None
            }
        });
        let Some((exact, matched_stem)) = matched else {
            continue;
        };
        let sort_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        candidates.push((!exact, sort_name, path, matched_stem));
    }
    candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    candidates.truncate(MAX_SIDECARS);

    let mut tracks = Vec::new();
    for (_, _, path, matched_stem) in candidates {
        if let Ok(mut track) = load_subtitle_file(&path)
            && !track.cues.is_empty()
        {
            track.label = subtitle_label(&path, Some(&matched_stem));
            tracks.push(track);
        }
    }
    tracks
}

/// Build a concise user-facing label for a subtitle file.
pub fn subtitle_label(path: &Path, video_stem: Option<&str>) -> String {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_uppercase());
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("Subtitles");
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return file_name.to_owned();
    };
    let suffix = video_stem
        .and_then(|vs| {
            if stem.len() > vs.len() + 1
                && stem
                    .get(..vs.len())
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(vs))
                && stem.as_bytes().get(vs.len()) == Some(&b'.')
            {
                stem.get(vs.len() + 1..)
            } else {
                None
            }
        })
        .or_else(|| stem.rsplit_once('.').map(|(_, tag)| tag))
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(tag) = suffix {
        if let Some(name) = language_display_name(tag) {
            return match ext {
                Some(ext) => format!("{name} ({tag}) · {ext}"),
                None => format!("{name} ({tag})"),
            };
        }
        if video_stem.is_some() {
            return match ext {
                Some(ext) => format!("{tag} · {ext}"),
                None => tag.to_owned(),
            };
        }
    }
    file_name.to_owned()
}

/// Parse `.srt` or `.vtt` subtitle bytes into sorted timed cues.
pub fn parse_subtitle_bytes(
    bytes: &[u8],
    extension: Option<&str>,
) -> Result<Vec<SubtitleCue>, String> {
    if bytes.len() as u64 > MAX_SUBTITLE_BYTES {
        return Err(String::from("Subtitle file exceeds the 16 MiB limit"));
    }
    let text = decode_text(bytes);
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed_start = normalized.trim_start_matches('\u{feff}').trim_start();
    let is_vtt = trimmed_start.starts_with("WEBVTT")
        || extension.is_some_and(|e| e.eq_ignore_ascii_case("vtt"));
    let mut cues = if is_vtt {
        parse_vtt(&normalized)?
    } else {
        parse_srt(&normalized)?
    };
    cues.sort_by_key(|cue| (cue.start_ns, cue.end_ns));
    Ok(cues)
}

fn decode_text(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return decode_utf8_or_latin1(rest);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_be_bytes(c))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    decode_utf8_or_latin1(bytes)
}

fn decode_utf8_or_latin1(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_owned(),
        Err(_) => bytes.iter().map(|&b| b as char).collect(),
    }
}

fn parse_srt(input: &str) -> Result<Vec<SubtitleCue>, String> {
    let mut cues = Vec::new();
    let lines: Vec<&str> = input.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        // Skip blank lines
        while i < lines.len() && lines[i].trim().is_empty() {
            i += 1;
        }
        if i >= lines.len() {
            break;
        }
        // Optional cue sequence number line
        let timing_line = if lines[i].contains("-->") {
            lines[i]
        } else if i + 1 < lines.len() && lines[i + 1].contains("-->") {
            i += 1;
            lines[i]
        } else {
            i += 1;
            continue;
        };
        i += 1;

        let Some((start_ns, end_ns)) = parse_timing_line(timing_line) else {
            continue;
        };
        let mut text_lines = Vec::new();
        while i < lines.len() && !lines[i].trim().is_empty() {
            text_lines.push(lines[i]);
            i += 1;
        }
        let cleaned = clean_cue_text(&text_lines.join("\n"));
        if !cleaned.is_empty() && end_ns > start_ns {
            if cues.len() >= MAX_CUES {
                return Err(String::from("Subtitle file exceeds the cue limit"));
            }
            cues.push(SubtitleCue {
                start_ns,
                end_ns,
                text: cleaned,
            });
        }
    }
    Ok(cues)
}

fn parse_vtt(input: &str) -> Result<Vec<SubtitleCue>, String> {
    let mut cues = Vec::new();
    let lines: Vec<&str> = input.lines().collect();
    let mut i = 0;
    // Skip optional WEBVTT header block
    while i < lines.len() && lines[i].trim().is_empty() {
        i += 1;
    }
    if i < lines.len()
        && lines[i]
            .trim_start_matches('\u{feff}')
            .starts_with("WEBVTT")
    {
        while i < lines.len() && !lines[i].trim().is_empty() {
            i += 1;
        }
    }
    while i < lines.len() {
        while i < lines.len() && lines[i].trim().is_empty() {
            i += 1;
        }
        if i >= lines.len() {
            break;
        }
        let first = lines[i].trim();
        // Skip WebVTT NOTE / STYLE / REGION blocks
        if first.starts_with("NOTE") || first == "STYLE" || first == "REGION" {
            while i < lines.len() && !lines[i].trim().is_empty() {
                i += 1;
            }
            continue;
        }
        let timing_line = if lines[i].contains("-->") {
            lines[i]
        } else if i + 1 < lines.len() && lines[i + 1].contains("-->") {
            i += 1;
            lines[i]
        } else {
            i += 1;
            continue;
        };
        i += 1;

        let Some((start_ns, end_ns)) = parse_timing_line(timing_line) else {
            continue;
        };
        let mut text_lines = Vec::new();
        while i < lines.len() && !lines[i].trim().is_empty() {
            text_lines.push(lines[i]);
            i += 1;
        }
        let cleaned = clean_cue_text(&text_lines.join("\n"));
        if !cleaned.is_empty() && end_ns > start_ns {
            if cues.len() >= MAX_CUES {
                return Err(String::from("Subtitle file exceeds the cue limit"));
            }
            cues.push(SubtitleCue {
                start_ns,
                end_ns,
                text: cleaned,
            });
        }
    }
    Ok(cues)
}

fn parse_timing_line(line: &str) -> Option<(i64, i64)> {
    let (left, right) = line.split_once("-->")?;
    let start_token = left.split_whitespace().next()?;
    let end_token = right.split_whitespace().next()?;
    let start_ns = parse_timestamp_ns(start_token)?;
    let end_ns = parse_timestamp_ns(end_token)?;
    Some((start_ns, end_ns))
}

fn parse_timestamp_ns(token: &str) -> Option<i64> {
    let token = token.trim();
    let (hms, frac) = match token.split_once([',', '.']) {
        Some((a, b)) => (a, Some(b)),
        None => (token, None),
    };
    let mut parts = hms.split(':');
    let first = parts.next()?.parse::<u64>().ok()?;
    let second = parts.next()?.parse::<u64>().ok()?;
    let (hours, minutes, seconds) = match parts.next() {
        Some(third) => {
            if parts.next().is_some() {
                return None;
            }
            (first, second, third.parse::<u64>().ok()?)
        }
        None => (0, first, second),
    };
    if minutes >= 60 || seconds >= 60 {
        return None;
    }
    let millis: u64 = match frac {
        Some(f) if !f.is_empty() => {
            let digits: String = f.chars().take(3).collect();
            let val = digits.parse::<u64>().ok()?;
            match digits.len() {
                1 => val * 100,
                2 => val * 10,
                _ => val,
            }
        }
        _ => 0,
    };
    let total_secs = hours
        .checked_mul(3600)?
        .checked_add(minutes.checked_mul(60)?)?
        .checked_add(seconds)?;
    let ns = total_secs
        .checked_mul(1_000_000_000)?
        .checked_add(millis.checked_mul(1_000_000)?)?;
    i64::try_from(ns).ok()
}

fn clean_cue_text(raw: &str) -> String {
    let mut stripped = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '<' => {
                // Skip HTML / WebVTT tags such as <i>, </b>, <c.yellow>, <v Speaker>, <00:01:02.000>
                for inner in chars.by_ref() {
                    if inner == '>' {
                        break;
                    }
                }
            }
            '{' if chars.peek() == Some(&'\\') => {
                // Skip SSA/ASS override tags such as {\an8}
                for inner in chars.by_ref() {
                    if inner == '}' {
                        break;
                    }
                }
            }
            _ => stripped.push(ch),
        }
    }
    let decoded = decode_basic_entities(&stripped);
    decoded
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn decode_basic_entities(text: &str) -> String {
    text.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_srt_cues_with_bom_crlf_and_tags() {
        let srt = "\u{feff}1\r\n00:00:01,500 --> 00:00:03,250\r\n<i>Hello</i> &amp; <b>world</b>!\r\n{\\an8}Second line\r\n\r\n2\r\n00:00:05,000 --> 00:00:06,500\r\nNext cue\r\n";
        let cues = parse_subtitle_bytes(srt.as_bytes(), Some("srt")).unwrap();
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].start_ns, 1_500_000_000);
        assert_eq!(cues[0].end_ns, 3_250_000_000);
        assert_eq!(cues[0].text, "Hello & world!\nSecond line");
        assert_eq!(cues[1].start_ns, 5_000_000_000);
        assert_eq!(cues[1].end_ns, 6_500_000_000);
        assert_eq!(cues[1].text, "Next cue");
    }

    #[test]
    fn parses_webvtt_with_header_notes_and_mm_ss_timestamps() {
        let vtt = "WEBVTT - Demo\n\nNOTE This is a comment\n\nSTYLE\n::cue { color: white; }\n\ncue-1\n00:02.500 --> 00:04.000 align:center\n<v Alice>Welcome &lt;everyone&gt;\n\n00:00:04.000 --> 00:00:06.100\nLine two\n";
        let cues = parse_subtitle_bytes(vtt.as_bytes(), Some("vtt")).unwrap();
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].start_ns, 2_500_000_000);
        assert_eq!(cues[0].end_ns, 4_000_000_000);
        assert_eq!(cues[0].text, "Welcome <everyone>");
        assert_eq!(cues[1].start_ns, 4_000_000_000);
        assert_eq!(cues[1].end_ns, 6_100_000_000);
        assert_eq!(cues[1].text, "Line two");
    }

    #[test]
    fn parses_utf16_le_srt() {
        let content = "1\n00:00:01,000 --> 00:00:02,000\nUTF-16 line\n";
        let mut bytes = vec![0xFF, 0xFE];
        for unit in content.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let cues = parse_subtitle_bytes(&bytes, Some("srt")).unwrap();
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].text, "UTF-16 line");
    }

    #[test]
    fn active_text_handles_boundaries_and_overlapping_cues() {
        let track = SubtitleTrack {
            path: PathBuf::from("test.srt"),
            label: String::from("test.srt"),
            cues: vec![
                SubtitleCue {
                    start_ns: 1_000_000_000,
                    end_ns: 3_000_000_000,
                    text: String::from("First"),
                },
                SubtitleCue {
                    start_ns: 2_000_000_000,
                    end_ns: 4_000_000_000,
                    text: String::from("Second"),
                },
            ],
        };
        assert_eq!(track.active_text(500_000_000), None);
        assert_eq!(track.active_text(1_000_000_000).as_deref(), Some("First"));
        assert_eq!(
            track.active_text(2_500_000_000).as_deref(),
            Some("First\nSecond")
        );
        assert_eq!(track.active_text(3_000_000_000).as_deref(), Some("Second"));
        assert_eq!(track.active_text(4_000_000_000), None);
    }

    #[test]
    fn discovers_matching_sidecars_and_ignores_unrelated_files() {
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("episode_01.mp4");
        std::fs::write(&video, b"video").unwrap();
        let exact = dir.path().join("episode_01.srt");
        std::fs::write(&exact, "1\n00:00:00,500 --> 00:00:02,000\nExact\n").unwrap();
        let ja = dir.path().join("episode_01.ja.vtt");
        std::fs::write(&ja, "WEBVTT\n\n00:00:00.500 --> 00:00:02.000\nJapanese\n").unwrap();
        let other = dir.path().join("episode_02.srt");
        std::fs::write(&other, "1\n00:00:00,500 --> 00:00:02,000\nOther\n").unwrap();

        let sidecars = discover_sidecars(&video, None);
        assert_eq!(sidecars.len(), 2);
        assert_eq!(sidecars[0].path, exact);
        assert_eq!(sidecars[1].path, ja);
        assert_eq!(sidecars[1].label, "Japanese (ja) · VTT");

        // Materialized Managed preview with UUID primary filename still matches via display_name.
        let managed_video = dir.path().join("0123456789abcdef0123456789abcdef.mp4");
        std::fs::write(&managed_video, b"video").unwrap();
        let managed_sidecars = discover_sidecars(&managed_video, Some("episode_01.mp4"));
        assert_eq!(managed_sidecars.len(), 2);
        assert_eq!(managed_sidecars[0].path, exact);
        assert_eq!(managed_sidecars[1].path, ja);
    }

    #[test]
    fn subtitle_label_handles_multibyte_utf8_stems_without_panicking() {
        // Multi-byte UTF-8 video stem whose byte length (5) lands mid-character in an emoji stem.
        let label = subtitle_label(Path::new("🎉🎉.srt"), Some("café"));
        assert_eq!(label, "🎉🎉.srt");

        let matched = subtitle_label(Path::new("café.it.srt"), Some("café"));
        assert_eq!(matched, "Italian (it) · SRT");
    }

    #[test]
    fn subtitle_preferences_default_and_round_trip_through_json() {
        let defaults = SubtitlePreferences::default();
        assert!(defaults.auto_load);
        assert_eq!(defaults.font_size, SubtitleFontSize::Medium);
        assert_eq!(defaults.position, SubtitlePosition::Bottom);
        assert_eq!(defaults.background, SubtitleBackground::SemiTransparent);
        assert_eq!(defaults.color, SubtitleColor::White);

        let custom = SubtitlePreferences {
            auto_load: false,
            font_size: SubtitleFontSize::Large,
            position: SubtitlePosition::Top,
            background: SubtitleBackground::OutlineOnly,
            color: SubtitleColor::Yellow,
        };
        let encoded = serde_json::to_string(&custom).unwrap();
        let decoded: SubtitlePreferences = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, custom);
    }
}
