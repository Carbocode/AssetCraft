use crate::palette::{format_hex, parse_hex_color, srgb_to_oklab};
use crate::{Appearance, Asset};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const DEFAULT_COLOR_TOLERANCE: f32 = 0.16;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColorFilter {
    #[serde(deserialize_with = "deserialize_color_hex")]
    pub hex: String,
    #[serde(
        default = "default_color_tolerance",
        deserialize_with = "deserialize_color_tolerance"
    )]
    pub tolerance: f32,
}

fn default_color_tolerance() -> f32 {
    DEFAULT_COLOR_TOLERANCE
}

fn deserialize_color_hex<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    let rgb = parse_hex_color(&raw)
        .ok_or_else(|| serde::de::Error::custom(format!("invalid hex color: {raw}")))?;
    Ok(format_hex(rgb))
}

fn deserialize_color_tolerance<'de, D>(deserializer: D) -> Result<f32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let tolerance = f32::deserialize(deserializer)?;
    Ok(if tolerance.is_finite() && tolerance > 0.0 {
        tolerance.clamp(0.01, 1.0)
    } else {
        DEFAULT_COLOR_TOLERANCE
    })
}

impl ColorFilter {
    pub fn from_hex(hex: &str, tolerance: f32) -> Option<Self> {
        let rgb = parse_hex_color(hex)?;
        let tol = if tolerance.is_finite() && tolerance > 0.0 {
            tolerance.clamp(0.01, 1.0)
        } else {
            DEFAULT_COLOR_TOLERANCE
        };
        Some(Self {
            hex: format_hex(rgb),
            tolerance: tol,
        })
    }

    pub fn oklab(&self) -> Option<[f32; 3]> {
        parse_hex_color(&self.hex).map(srgb_to_oklab)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchMode {
    #[default]
    Hybrid,
    Keyword,
    Semantic,
}

impl SearchMode {
    pub fn from_cli_name(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "hybrid" => Some(Self::Hybrid),
            "keyword" | "exact" | "fts" => Some(Self::Keyword),
            "semantic" | "vector" => Some(Self::Semantic),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OrientationFilter {
    Landscape,
    Portrait,
    Square,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SmartFolderRules {
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub include_tags: Vec<String>,
    #[serde(default)]
    pub exclude_tags: Vec<String>,
    #[serde(default)]
    pub formats: Vec<String>,
    #[serde(default)]
    pub colors: Vec<ColorFilter>,
    #[serde(default)]
    pub min_rating: Option<u8>,
    #[serde(default)]
    pub favorite_only: bool,
    #[serde(default)]
    pub untagged_only: bool,
    #[serde(default)]
    pub has_alpha: Option<bool>,
    #[serde(default)]
    pub is_animated: Option<bool>,
    #[serde(default)]
    pub is_hdr: Option<bool>,
    #[serde(default)]
    pub has_text: Option<bool>,
    #[serde(default)]
    pub orientation: Option<OrientationFilter>,
    #[serde(default)]
    pub min_width: Option<u32>,
    #[serde(default)]
    pub min_height: Option<u32>,
    #[serde(default)]
    pub source_url_contains: String,
    #[serde(default)]
    pub has_c2pa: Option<bool>,
    #[serde(default)]
    pub is_ai_generated: Option<bool>,
    #[serde(default)]
    pub license: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SmartFolder {
    pub id: Uuid,
    pub name: String,
    pub appearance: Appearance,
    pub rules: SmartFolderRules,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagInfo {
    pub name: String,
    pub color: Option<String>,
    pub parent: Option<String>,
    pub aliases: Vec<String>,
    pub count: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuplicateKind {
    ExactSha256,
    VisualPerceptual { max_distance: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateGroup {
    pub kind: DuplicateKind,
    pub assets: Vec<Asset>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParsedQuery {
    pub include_terms: Vec<String>,
    pub exclude_terms: Vec<String>,
    pub include_tags: Vec<String>,
    pub exclude_tags: Vec<String>,
    pub formats: Vec<String>,
    pub extensions: Vec<String>,
    pub colors: Vec<ColorFilter>,
    pub untagged_only: bool,
    pub has_alpha: Option<bool>,
    pub is_animated: Option<bool>,
    pub is_hdr: Option<bool>,
    pub has_text: Option<bool>,
    pub min_rating: Option<u8>,
    pub orientation: Option<OrientationFilter>,
    pub has_c2pa: Option<bool>,
    pub is_ai_generated: Option<bool>,
    pub license: Option<String>,
}

impl ParsedQuery {
    pub fn is_empty(&self) -> bool {
        self.include_terms.is_empty()
            && self.exclude_terms.is_empty()
            && self.include_tags.is_empty()
            && self.exclude_tags.is_empty()
            && self.formats.is_empty()
            && self.extensions.is_empty()
            && self.colors.is_empty()
            && !self.untagged_only
            && self.has_alpha.is_none()
            && self.is_animated.is_none()
            && self.is_hdr.is_none()
            && self.has_text.is_none()
            && self.min_rating.is_none()
            && self.orientation.is_none()
            && self.has_c2pa.is_none()
            && self.is_ai_generated.is_none()
            && self.license.is_none()
    }

    pub fn has_structured_filters(&self) -> bool {
        !self.exclude_terms.is_empty()
            || !self.include_tags.is_empty()
            || !self.exclude_tags.is_empty()
            || !self.formats.is_empty()
            || !self.extensions.is_empty()
            || !self.colors.is_empty()
            || self.untagged_only
            || self.has_alpha.is_some()
            || self.is_animated.is_some()
            || self.is_hdr.is_some()
            || self.has_text.is_some()
            || self.min_rating.is_some()
            || self.orientation.is_some()
            || self.has_c2pa.is_some()
            || self.is_ai_generated.is_some()
            || self.license.is_some()
    }

    /// Build a safe SQLite FTS5 MATCH expression for positive terms (with prefix matching
    /// on single-word terms and exact phrase matching for multi-word quoted terms).
    pub fn fts_match_expr(&self) -> Option<String> {
        let mut parts = Vec::new();
        for term in &self.include_terms {
            if let Some(expr) = fts_term(term) {
                parts.push(expr);
            }
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(" AND "))
        }
    }

    /// Positive terms that `fts_match_expr()` intentionally omitted (such as SQL wildcard
    /// characters `%`, `*`, `?`) and therefore must be matched via literal substring predicates.
    pub fn literal_include_terms(&self) -> Vec<&str> {
        self.include_terms
            .iter()
            .filter(|t| !t.trim().is_empty() && fts_term(t).is_none())
            .map(String::as_str)
            .collect()
    }

    pub fn fts_exclude_expr(&self) -> Option<String> {
        let mut parts = Vec::new();
        for term in &self.exclude_terms {
            if let Some(expr) = fts_term(term) {
                parts.push(expr);
            }
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(" OR "))
        }
    }

    /// Negative terms that `fts_exclude_expr()` intentionally omitted and therefore must be
    /// excluded via literal substring predicates.
    pub fn literal_exclude_terms(&self) -> Vec<&str> {
        self.exclude_terms
            .iter()
            .filter(|t| !t.trim().is_empty() && fts_term(t).is_none())
            .map(String::as_str)
            .collect()
    }
}

fn fts_term(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Keep SQL-like wildcard symbols out of FTS5 tokenization so literal queries
    // such as "Icon%" fall back to exact substring matching instead of matching "Icon".
    if trimmed.contains(['%', '*', '?']) {
        return None;
    }
    let escaped = trimmed.replace('"', "\"\"");
    if trimmed.chars().any(char::is_whitespace) {
        Some(format!("\"{escaped}\""))
    } else if trimmed.chars().all(|c| c.is_alphanumeric() || c == '_') {
        Some(format!("\"{escaped}\"*"))
    } else {
        Some(format!("\"{escaped}\""))
    }
}

/// Parse natural search input with intuitive operators:
/// `"exact phrase"`, `-exclude`, `tag:ui`, `-tag:draft`, `format:png`, `color:#1e40af`,
/// `untagged`, `has:alpha`, `is:animated`, `is:hdr`, `rating:4`, `orient:landscape`.
pub fn parse_search_query(input: &str) -> ParsedQuery {
    let mut parsed = ParsedQuery::default();
    let tokens = tokenize(input);
    for (raw, quoted) in tokens {
        if quoted {
            if !raw.is_empty() {
                parsed.include_terms.push(raw);
            }
            continue;
        }
        let lower = raw.to_ascii_lowercase();
        if lower == "untagged" || lower == "is:untagged" {
            parsed.untagged_only = true;
            continue;
        }
        if lower == "has:alpha" || lower == "has:transparency" {
            parsed.has_alpha = Some(true);
            continue;
        }
        if lower == "-has:alpha" || lower == "no:alpha" {
            parsed.has_alpha = Some(false);
            continue;
        }
        if lower == "is:animated" || lower == "has:animation" {
            parsed.is_animated = Some(true);
            continue;
        }
        if lower == "is:hdr" {
            parsed.is_hdr = Some(true);
            continue;
        }
        if lower == "has:text" || lower == "has:ocr" {
            parsed.has_text = Some(true);
            continue;
        }
        if lower == "-has:text" || lower == "no:text" {
            parsed.has_text = Some(false);
            continue;
        }
        if lower == "has:c2pa" || lower == "is:c2pa" {
            parsed.has_c2pa = Some(true);
            continue;
        }
        if lower == "-has:c2pa" || lower == "no:c2pa" {
            parsed.has_c2pa = Some(false);
            continue;
        }
        if lower == "is:ai" || lower == "is:ai-generated" || lower == "is:ai_generated" {
            parsed.is_ai_generated = Some(true);
            continue;
        }
        if lower == "-is:ai" || lower == "no:ai" || lower == "-is:ai-generated" {
            parsed.is_ai_generated = Some(false);
            continue;
        }
        if let Some(rest) = raw
            .strip_prefix("license:")
            .or_else(|| raw.strip_prefix("LICENSE:"))
        {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                parsed.license = Some(trimmed.to_owned());
            }
            continue;
        }
        if let Some(rest) = lower.strip_prefix("format:") {
            if !rest.is_empty() {
                parsed.formats.push(rest.to_owned());
            }
            continue;
        }
        if let Some(rest) = lower.strip_prefix("ext:") {
            let ext = rest.trim_start_matches('.');
            if !ext.is_empty() {
                parsed.extensions.push(ext.to_owned());
            }
            continue;
        }
        if let Some(rest) = lower.strip_prefix("color:") {
            if let Some(cf) = ColorFilter::from_hex(rest, DEFAULT_COLOR_TOLERANCE) {
                parsed.colors.push(cf);
            }
            continue;
        }
        if let Some(rest) = lower.strip_prefix("rating:") {
            let digits = rest.trim_start_matches(">=").trim_start_matches('>');
            if let Ok(r) = digits.parse::<u8>()
                && r <= 5
            {
                parsed.min_rating = Some(r);
            }
            continue;
        }
        if let Some(rest) = lower
            .strip_prefix("orient:")
            .or_else(|| lower.strip_prefix("orientation:"))
        {
            match rest {
                "landscape" | "horizontal" => {
                    parsed.orientation = Some(OrientationFilter::Landscape)
                }
                "portrait" | "vertical" => parsed.orientation = Some(OrientationFilter::Portrait),
                "square" => parsed.orientation = Some(OrientationFilter::Square),
                _ => {}
            }
            continue;
        }
        if let Some(rest) = raw
            .strip_prefix("tag:")
            .or_else(|| raw.strip_prefix("TAG:"))
        {
            if !rest.is_empty() {
                parsed.include_tags.push(rest.to_owned());
            }
            continue;
        }
        if let Some(rest) = raw
            .strip_prefix("-tag:")
            .or_else(|| raw.strip_prefix("-TAG:"))
        {
            if !rest.is_empty() {
                parsed.exclude_tags.push(rest.to_owned());
            }
            continue;
        }
        if let Some(rest) = raw.strip_prefix('-')
            && !rest.is_empty()
        {
            parsed.exclude_terms.push(rest.to_owned());
            continue;
        }
        if !raw.is_empty() {
            parsed.include_terms.push(raw);
        }
    }
    parsed
}

fn tokenize(input: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut chars = input.chars().peekable();
    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }
        if ch == '"' {
            chars.next();
            let mut phrase = String::new();
            for c in chars.by_ref() {
                if c == '"' {
                    break;
                }
                phrase.push(c);
            }
            out.push((phrase, true));
        } else {
            let mut token = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() {
                    break;
                }
                token.push(c);
                chars.next();
            }
            out.push((token, false));
        }
    }
    out
}
