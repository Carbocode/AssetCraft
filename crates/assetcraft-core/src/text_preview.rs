use std::borrow::Cow;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

/// Maximum number of source bytes decoded for a preview.
pub const MAX_BYTES: usize = 128 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub struct TextPreview {
    pub text: String,
    pub truncated: bool,
}

impl TextPreview {
    pub fn open(path: &Path) -> io::Result<Self> {
        Self::read(crate::local_file::open_read(path)?)
    }

    pub fn read(file: File) -> io::Result<Self> {
        if !file.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Not a regular file",
            ));
        }
        let mut bytes = Vec::new();
        file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
        let truncated = bytes.len() > MAX_BYTES;
        bytes.truncate(MAX_BYTES);
        let text = decode(&bytes, truncated).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "Preview requires UTF-8 or UTF-16 text with a byte order mark for UTF-16",
            )
        })?;
        Ok(Self {
            text: text.into_owned(),
            truncated,
        })
    }
}

/// Names for which readable contents may be treated as plain text after specialized formats.
pub fn has_text_name(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    [
        "txt", "text", "md", "markdown", "rst", "adoc", "log", "csv", "tsv", "json", "jsonl",
        "xml", "yaml", "yml", "toml", "ini", "cfg", "conf", "html", "htm", "css", "js", "jsx",
        "ts", "tsx", "rs", "py", "sh", "sql", "c", "h", "cpp", "hpp", "go", "java", "rb",
    ]
    .iter()
    .any(|candidate| extension.eq_ignore_ascii_case(candidate))
        || [
            "README",
            "LICENSE",
            "COPYING",
            "CHANGELOG",
            "Makefile",
            "Dockerfile",
        ]
        .iter()
        .any(|candidate| name.eq_ignore_ascii_case(candidate))
}

pub(crate) fn decode(bytes: &[u8], partial: bool) -> Option<Cow<'_, str>> {
    let text = if let [0xff, 0xfe, rest @ ..] | [0xfe, 0xff, rest @ ..] = bytes {
        let (pairs, remainder) = rest.as_chunks::<2>();
        if !partial && !remainder.is_empty() {
            return None;
        }
        let decode_unit = if bytes[0] == 0xff {
            u16::from_le_bytes
        } else {
            u16::from_be_bytes
        };
        let mut units: Vec<_> = pairs.iter().copied().map(decode_unit).collect();
        if partial
            && units
                .last()
                .is_some_and(|last| (0xd800..=0xdbff).contains(last))
        {
            units.pop();
        }
        Cow::Owned(String::from_utf16(&units).ok()?)
    } else {
        let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
        let text = match std::str::from_utf8(bytes) {
            Ok(text) => text,
            Err(error) if partial && error.error_len().is_none() => {
                std::str::from_utf8(&bytes[..error.valid_up_to()]).ok()?
            }
            Err(_) => return None,
        };
        Cow::Borrowed(text)
    };
    text.chars()
        .all(|ch| !ch.is_control() || matches!(ch, '\t' | '\r' | '\n' | '\x0c'))
        .then_some(text)
}
