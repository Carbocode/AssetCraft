use super::{MAX_METADATA, MAX_RESOURCES, add, add_uri, relative, unsafe_reference};
use crate::{Error, Format};
use std::collections::BTreeSet;
use std::io;
use std::path::PathBuf;

pub(super) fn discover(
    format: Format,
    bytes: &[u8],
    resources: &mut BTreeSet<PathBuf>,
    unresolved: &mut BTreeSet<PathBuf>,
) -> Result<(), Error> {
    match format {
        Format::Fbx => {
            let scene =
                craft::mesh::fbx::read(bytes, &Default::default(), &mut craft::mesh::no_external)
                    .map_err(io::Error::other)?;
            for image in scene.images {
                if image.data.is_none()
                    && let Some(path) = image.uri.filter(|path| !path.is_empty())
                {
                    add_path(resources, &path)?;
                }
            }
        }
        Format::Usd => usd(bytes, resources)?,
        Format::Dxf => cad(bytes, resources)?,
        Format::Dwg => {
            let (dxf, warnings) = craft::dwg::decode(
                bytes,
                craft::dwg::Limits {
                    max_dwg_bytes: MAX_METADATA as usize,
                    max_dxf_bytes: MAX_METADATA as usize,
                },
            )
            .map_err(io::Error::other)?;
            if let Some(warning) = warnings.iter().find(|message| {
                let message = message.to_ascii_lowercase();
                [
                    "xref",
                    "underlay",
                    "imagedef",
                    "external",
                    "couldn't be read",
                ]
                .iter()
                .any(|kind| message.contains(kind))
            }) {
                return Err(io::Error::other(format!(
                    "Could not verify DWG external references: {warning}"
                ))
                .into());
            }
            cad(&dxf, resources)?;
        }
        Format::Aep | Format::Aepx => after_effects(bytes, resources, unresolved)?,
        _ => return Err(Error::InvalidRecord("resource format")),
    }
    Ok(())
}

fn add_path(resources: &mut BTreeSet<PathBuf>, path: &str) -> io::Result<()> {
    add(resources, relative(&path.replace('\\', "/"))?)
}

fn cad(bytes: &[u8], resources: &mut BTreeSet<PathBuf>) -> Result<(), Error> {
    let tags = craft::dxf::parse(bytes).map_err(io::Error::other)?;
    for (name, record) in craft::dxf::record_slices(&tags) {
        let path_code = match name.as_str() {
            "BLOCK"
                if record
                    .iter()
                    .any(|tag| tag.code == 70 && tag.i64() & 12 != 0) =>
            {
                1
            }
            "IMAGEDEF" => 1,
            "PDFDEFINITION" | "DWFDEFINITION" | "DGNDEFINITION" => 1,
            _ => continue,
        };
        if let Some(path) = record
            .iter()
            .find(|tag| tag.code == path_code)
            .and_then(|tag| tag.str_ref())
            && !path.trim().is_empty()
        {
            add_path(resources, path.trim())?;
        }
    }
    Ok(())
}

fn after_effects(
    bytes: &[u8],
    resources: &mut BTreeSet<PathBuf>,
    unresolved: &mut BTreeSet<PathBuf>,
) -> Result<(), Error> {
    use craft::aep::{ItemKind, Project, parse_any};
    let file = parse_any(bytes).map_err(io::Error::other)?;
    let project = Project::new(&file).ok_or(Error::InvalidRecord("After Effects project"))?;
    if project.items_unreadable() {
        return Err(Error::InvalidRecord("After Effects project items"));
    }
    let mut pending = project.items().collect::<Vec<_>>();
    while let Some(item) = pending.pop() {
        pending.extend(item.children());
        if item.kind() != Some(ItemKind::Footage) {
            continue;
        }
        let footage = item
            .footage()
            .ok_or(Error::InvalidRecord("After Effects footage"))?;
        if footage.is_solid {
            continue;
        }
        let path = footage
            .path
            .ok_or(Error::InvalidRecord("After Effects footage path"))?;
        let normalized = path.replace('\\', "/");
        let folder_or_file = match relative(&normalized) {
            Ok(local) => local,
            Err(_) if !path.is_empty() && !path.contains('\0') => {
                // Keep the original label for relinking. Never open this reference.
                add(unresolved, PathBuf::from(path))?;
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        if footage.is_sequence {
            let sequence = item
                .sequence_info()
                .ok_or(Error::InvalidRecord("After Effects image sequence"))?;
            if sequence.frame_count() as usize > MAX_RESOURCES || sequence.frame_count() == 0 {
                return Err(io::Error::other(
                    "After Effects image sequence exceeds the resource limit or is empty",
                )
                .into());
            }
            let frames = if sequence.files.is_empty() {
                (sequence.start..=sequence.end)
                    .map(|frame| sequence.file_name(frame))
                    .collect::<Vec<_>>()
            } else {
                sequence.files
            };
            for frame in frames {
                add(resources, folder_or_file.join(relative(&frame)?))?;
            }
        } else {
            add(resources, folder_or_file)?;
        }
    }
    Ok(())
}

fn usd(bytes: &[u8], resources: &mut BTreeSet<PathBuf>) -> Result<(), Error> {
    if bytes.starts_with(b"PXR-USDC") {
        use craft::usd::scene::{Val, read_layer};
        let layer = read_layer(bytes).map_err(io::Error::other)?;
        if layer.warnings.iter().any(|warning| {
            warning.contains("sublayers")
                || warning.contains("external references")
                || warning.contains("payloads")
        }) {
            return Err(io::Error::other("External composition arcs in binary USDC cannot be verified. Save the layer as USDA before importing.").into());
        }
        for property in layer
            .prims
            .into_iter()
            .flat_map(|prim| prim.props.into_values())
        {
            if matches!(property.type_name.as_str(), "asset" | "asset[]")
                && let Some(Val::Tok(paths)) = property.value
            {
                for path in paths {
                    usd_path(resources, &path)?;
                }
            }
        }
        return Ok(());
    }

    let text = std::str::from_utf8(bytes).map_err(io::Error::other)?;
    if !text.trim_start_matches('\u{feff}').starts_with("#usda ") {
        return Err(io::Error::other("The USD file is not a readable USDA or USDC layer").into());
    }
    let mut text = text;
    while let Some((index, token)) = text
        .char_indices()
        .find(|(_, ch)| matches!(ch, '@' | '"' | '\'' | '#'))
    {
        text = &text[index..];
        match token {
            '#' => text = text.split_once('\n').map_or("", |(_, rest)| rest),
            '"' => {
                let delimiter = if text.starts_with("\"\"\"") {
                    "\"\"\""
                } else {
                    "\""
                };
                let (_, remainder) = delimited(&text[delimiter.len()..], delimiter)?;
                text = remainder;
            }
            '\'' => {
                let delimiter = if text.starts_with("'''") { "'''" } else { "'" };
                let (_, remainder) = delimited(&text[delimiter.len()..], delimiter)?;
                text = remainder;
            }
            '@' => {
                let delimiter = if text.starts_with("@@@") { "@@@" } else { "@" };
                let (asset, remainder) = delimited(&text[delimiter.len()..], delimiter)?;
                usd_path(resources, asset)?;
                text = remainder;
            }
            _ => unreachable!(),
        }
    }
    Ok(())
}

fn delimited<'a>(text: &'a str, delimiter: &str) -> io::Result<(&'a str, &'a str)> {
    let mut rest = text;
    while let Some(index) = rest.find(['\\', delimiter.chars().next().unwrap_or_default()]) {
        rest = &rest[index..];
        if let Some(remainder) = rest.strip_prefix(delimiter) {
            let length = text.len() - rest.len();
            return Ok((&text[..length], remainder));
        }
        let mut chars = rest.chars();
        if chars.next() == Some('\\') {
            chars.next();
        }
        rest = chars.as_str();
    }
    Err(io::Error::other("Unterminated USDA string or asset path"))
}

fn usd_path(resources: &mut BTreeSet<PathBuf>, path: &str) -> io::Result<()> {
    if path.is_empty() {
        return Ok(());
    }
    if path.contains(['[', ']', '<', '>', '$', '\\']) {
        return Err(unsafe_reference(path));
    }
    add_path(resources, path)
}

pub(super) fn css(mut text: &str, resources: &mut BTreeSet<PathBuf>) -> io::Result<()> {
    while !text.is_empty() {
        let rest = text.trim_start();
        if rest.is_empty() {
            break;
        }
        if let Some(comment) = rest.strip_prefix("/*") {
            text = comment.split_once("*/").map_or("", |(_, tail)| tail);
        } else if let Some(quote) = rest.chars().next().filter(|ch| matches!(ch, '\'' | '"')) {
            let (_, tail) = delimited(&rest[1..], if quote == '"' { "\"" } else { "'" })?;
            text = tail;
        } else if let Some(import) = rest
            .get(..7)
            .filter(|word| word.eq_ignore_ascii_case("@import"))
        {
            let mut value = rest[import.len()..].trim_start();
            while let Some(comment) = value.strip_prefix("/*") {
                value = comment
                    .split_once("*/")
                    .map_or("", |(_, tail)| tail.trim_start());
            }
            if let Some(quote) = value.chars().next().filter(|ch| matches!(ch, '\'' | '"')) {
                let (path, tail) = delimited(&value[1..], if quote == '"' { "\"" } else { "'" })?;
                add_uri(resources, path)?;
                text = tail;
            } else {
                text = value;
            }
        } else {
            let end = rest
                .find(|ch: char| !ch.is_ascii_alphanumeric() && !matches!(ch, '_' | '-'))
                .unwrap_or(rest.len());
            if end == 0 {
                text = rest.chars().next().map_or("", |ch| &rest[ch.len_utf8()..]);
                continue;
            }
            text = &rest[end..];
            if rest[..end].eq_ignore_ascii_case("url")
                && let Some(value) = text.trim_start().strip_prefix('(')
            {
                let value = value.trim_start();
                let (path, tail) = if let Some(quote) =
                    value.chars().next().filter(|ch| matches!(ch, '\'' | '"'))
                {
                    let (path, tail) =
                        delimited(&value[1..], if quote == '"' { "\"" } else { "'" })?;
                    (
                        path,
                        tail.trim_start()
                            .strip_prefix(')')
                            .ok_or_else(|| io::Error::other("Unterminated CSS resource URL"))?,
                    )
                } else {
                    value
                        .split_once(')')
                        .ok_or_else(|| io::Error::other("Unterminated CSS resource URL"))?
                };
                add_uri(resources, path.trim())?;
                text = tail;
            }
        }
    }
    Ok(())
}
