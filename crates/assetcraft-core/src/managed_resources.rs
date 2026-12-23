mod advanced;

use crate::{Error, Format};
use cap_primitives::fs;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::{Component, Path, PathBuf};

const MAX_METADATA: u64 = 64 << 20;
const MAX_RESOURCES: usize = 1024;

#[derive(Default, PartialEq, Eq)]
pub(super) struct Resources {
    pub local: BTreeSet<PathBuf>,
    pub unresolved: BTreeSet<PathBuf>,
}

pub(super) fn missing_for_linked(asset: &crate::Asset) -> Result<Vec<PathBuf>, Error> {
    let directory = asset
        .path
        .parent()
        .ok_or(Error::InvalidRecord("asset folder"))?;
    let resources = discover(
        asset.format,
        &mut crate::local_file::open_read(&asset.path)?,
        directory,
        asset.path.file_stem(),
    )?;
    if resources.local.is_empty() {
        return Ok(resources.unresolved.into_iter().collect());
    }
    let root = fs::open_ambient_dir(directory, cap_primitives::ambient_authority())?;
    let mut missing: Vec<_> = resources.unresolved.into_iter().collect();
    for path in resources.local {
        match open_resource(&root, &path) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => missing.push(path),
            Err(error) => return Err(resource_error(&path, error).into()),
        }
    }
    Ok(missing)
}

pub(super) fn discover(
    format: Format,
    file: &mut File,
    directory: &Path,
    primary_stem: Option<&OsStr>,
) -> Result<Resources, Error> {
    let mut unresolved = BTreeSet::new();
    let mut decoded_budget = MAX_METADATA;
    let direct = discover_direct(
        format,
        file,
        directory,
        Path::new(""),
        primary_stem,
        &mut decoded_budget,
        &mut unresolved,
    )?;
    let mut resources = BTreeSet::new();
    for path in direct {
        let normalized = normalize_nested_child(Path::new(""), &path)?;
        add(&mut resources, normalized)?;
    }
    if resources.is_empty() {
        return Ok(Resources {
            local: resources,
            unresolved,
        });
    }
    let root = fs::open_ambient_dir(directory, cap_primitives::ambient_authority())?;
    let mut pending: Vec<_> = resources.iter().cloned().collect();
    let mut budget = MAX_METADATA;
    while let Some(path) = pending.pop() {
        let format = path
            .extension()
            .and_then(|ext| ext.to_str())
            .and_then(|ext| match ext.to_ascii_lowercase().as_str() {
                "svg" => Some(Format::Svg),
                "svgz" => Some(Format::Svgz),
                "dae" => Some(Format::Dae),
                "mtlx" => Some(Format::MaterialX),
                "fbx" => Some(Format::Fbx),
                "usd" | "usda" | "usdc" => Some(Format::Usd),
                "dxf" => Some(Format::Dxf),
                "dwg" => Some(Format::Dwg),
                "aep" => Some(Format::Aep),
                "aepx" => Some(Format::Aepx),
                "gltf" => Some(Format::Gltf),
                "glb" => Some(Format::Glb),
                "obj" => Some(Format::Obj),
                "json" => Some(Format::Lottie),
                "lottie" => Some(Format::DotLottie),
                _ => None,
            });
        let stylesheet = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("css"));
        if format.is_none() && !stylesheet {
            continue;
        }
        let mut nested = match open_resource(&root, &path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(resource_error(&path, error).into()),
        };
        budget = budget
            .checked_sub(nested.metadata()?.len())
            .ok_or_else(|| {
                io::Error::other("External resource metadata exceeds the verification limit")
            })?;
        let parent = path
            .parent()
            .ok_or(Error::InvalidRecord("resource directory"))?;
        let children = if let Some(format) = format {
            discover_direct(
                format,
                &mut nested,
                directory,
                parent,
                None,
                &mut decoded_budget,
                &mut unresolved,
            )?
        } else {
            let mut children = BTreeSet::new();
            advanced::css(&read_text(&mut nested)?, &mut children)?;
            children
        };
        for child in children {
            let child = normalize_nested_child(parent, &child)?;
            if !resources.contains(&child) {
                add(&mut resources, child.clone())?;
                pending.push(child);
            }
        }
    }
    if resources.len() + unresolved.len() > MAX_RESOURCES {
        return Err(io::Error::other("Too many external resources to verify").into());
    }
    Ok(Resources {
        local: resources,
        unresolved,
    })
}

fn discover_direct(
    format: Format,
    file: &mut File,
    directory: &Path,
    document_parent: &Path,
    primary_stem: Option<&OsStr>,
    decoded_budget: &mut u64,
    unresolved: &mut BTreeSet<PathBuf>,
) -> Result<BTreeSet<PathBuf>, Error> {
    let mut resources = BTreeSet::new();
    if format.is_video() {
        discover_video_subtitles(directory, primary_stem, &mut resources)?;
        return Ok(resources);
    }
    match format {
        Format::Gltf | Format::Glb => {
            let len = file.metadata()?.len();
            let json_len = if format == Format::Glb {
                let mut header = [0; 20];
                file.read_exact(&mut header)?;
                if &header[..4] != b"glTF" || &header[16..20] != b"JSON" {
                    return Err(
                        io::Error::other("Could not verify the GLB model dependencies").into(),
                    );
                }
                let length = u64::from(u32::from_le_bytes(header[12..16].try_into().unwrap()));
                if length > len.saturating_sub(20) {
                    return Err(io::Error::other("The GLB model metadata is truncated").into());
                }
                length
            } else {
                len
            };
            check_size(json_len)?;
            let json: serde_json::Value =
                serde_json::from_reader(BufReader::new(file.take(json_len)))
                    .map_err(io::Error::other)?;
            for key in ["buffers", "images"] {
                for item in json[key].as_array().into_iter().flatten() {
                    let Some(uri) = item.get("uri") else { continue };
                    let uri = uri
                        .as_str()
                        .ok_or(Error::InvalidRecord("glTF resource URI"))?;
                    if uri.starts_with("data:") {
                        continue;
                    }
                    if uri.contains(['?', '#']) {
                        return Err(unsafe_reference(uri).into());
                    }
                    add(&mut resources, uri_path(uri)?)?;
                }
            }
        }
        Format::Lottie => {
            check_size(file.metadata()?.len())?;
            let json: serde_json::Value =
                serde_json::from_reader(BufReader::new(file.take(MAX_METADATA + 1)))
                    .map_err(io::Error::other)?;
            for asset in json["assets"].as_array().into_iter().flatten() {
                let Some(name) = asset["p"].as_str() else {
                    continue;
                };
                if name.is_empty() || name.starts_with("data:") {
                    continue;
                }
                let folder = asset["u"].as_str().unwrap_or_default();
                if name.contains(['?', '#']) || folder.contains(['?', '#']) {
                    return Err(unsafe_reference(name).into());
                }
                let path = uri_path(&format!("{folder}{name}"))?;
                add(&mut resources, path)?;
            }
        }
        Format::Svg | Format::Svgz | Format::Dae | Format::MaterialX => {
            check_size(file.metadata()?.len())?;
            let mut xml = Vec::new();
            if format == Format::Svgz {
                flate2::read::GzDecoder::new(file)
                    .take(*decoded_budget + 1)
                    .read_to_end(&mut xml)?;
                *decoded_budget =
                    decoded_budget
                        .checked_sub(xml.len() as u64)
                        .ok_or_else(|| {
                            io::Error::other("Decoded SVG metadata exceeds the verification limit")
                        })?;
            } else {
                file.take(MAX_METADATA + 1).read_to_end(&mut xml)?;
            }
            check_size(xml.len() as u64)?;
            xml_resources(format, &xml, &mut resources)?;
        }
        Format::Fbx | Format::Usd | Format::Dxf | Format::Dwg | Format::Aep | Format::Aepx => {
            check_size(file.metadata()?.len())?;
            let mut bytes = Vec::new();
            file.take(MAX_METADATA + 1).read_to_end(&mut bytes)?;
            check_size(bytes.len() as u64)?;
            advanced::discover(format, &bytes, &mut resources, unresolved)?;
        }
        Format::Obj => {
            let text = read_text(file)?;
            let directory = fs::open_ambient_dir(directory, cap_primitives::ambient_authority())?;
            let open = |path: &Path| {
                open_resource(&directory, &normalize_nested_child(document_parent, path)?)
            };
            let mut capacity = MAX_METADATA;
            for (_, name) in directives(&text).filter(|(key, _)| *key == "mtllib") {
                let library = relative(name)?;
                let names = match open(&library) {
                    Ok(_) => vec![library],
                    Err(error)
                        if error.kind() == io::ErrorKind::NotFound
                            && name.split_whitespace().count() > 1 =>
                    {
                        name.split_whitespace()
                            .map(relative)
                            .collect::<io::Result<Vec<_>>>()?
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => vec![library],
                    Err(error) => return Err(resource_error(&library, error).into()),
                };
                for library in names {
                    if resources.contains(&library) {
                        continue;
                    }
                    let mut material = match open(&library) {
                        Ok(file) => file,
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {
                            add(&mut resources, library)?;
                            continue;
                        }
                        Err(error) => return Err(resource_error(&library, error).into()),
                    };
                    capacity = capacity
                        .checked_sub(material.metadata()?.len())
                        .ok_or_else(|| {
                            io::Error::other("Material metadata exceeds the verification limit")
                        })?;
                    let bytes = read_text(&mut material)?;
                    let (_, images) =
                        craft::mesh::obj::read_mtl(bytes.as_bytes(), &Default::default())
                            .map_err(io::Error::other)?;
                    let mut mtl_texture_names: Vec<String> =
                        images.into_iter().filter_map(|image| image.uri).collect();
                    for (key, value) in directives(&bytes) {
                        if matches!(
                            key.to_ascii_lowercase().as_str(),
                            "map_pr"
                                | "map_pm"
                                | "map_ks"
                                | "map_ns"
                                | "map_ke"
                                | "map_bump"
                                | "bump"
                                | "norm"
                        ) && let Some(tex) = value.split_whitespace().last()
                        {
                            let tex = tex.trim_matches('"');
                            if !tex.is_empty() && !mtl_texture_names.iter().any(|n| n == tex) {
                                mtl_texture_names.push(tex.to_owned());
                            }
                        }
                    }
                    for name in mtl_texture_names {
                        let texture = relative(&name)?;
                        let beside_material =
                            library.parent().unwrap_or(Path::new("")).join(&texture);
                        match open(&beside_material) {
                            Ok(_) => add(&mut resources, beside_material)?,
                            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                                // Some exporters anchor texture paths at the OBJ instead of the MTL.
                                match open(&texture) {
                                    Ok(_) => add(&mut resources, texture)?,
                                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                                        add(&mut resources, beside_material)?;
                                    }
                                    Err(error) => {
                                        return Err(resource_error(&texture, error).into());
                                    }
                                }
                            }
                            Err(error) => {
                                return Err(resource_error(&beside_material, error).into());
                            }
                        }
                    }
                    add(&mut resources, library)?;
                }
            }
        }
        _ => {}
    }
    Ok(resources)
}

fn discover_video_subtitles(
    directory: &Path,
    primary_stem: Option<&OsStr>,
    resources: &mut BTreeSet<PathBuf>,
) -> Result<(), Error> {
    let Some(video_stem) = primary_stem.and_then(|s| s.to_str()) else {
        return Ok(());
    };
    if video_stem.is_empty() {
        return Ok(());
    }
    let stem_lower = video_stem.to_ascii_lowercase();
    let prefix_lower = format!("{stem_lower}.");
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(_) => return Ok(()),
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let path = entry.path();
        let is_sub = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("srt") || e.eq_ignore_ascii_case("vtt"));
        if !is_sub {
            continue;
        }
        let Some(sub_stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let sub_stem_lower = sub_stem.to_ascii_lowercase();
        if (sub_stem_lower == stem_lower || sub_stem_lower.starts_with(&prefix_lower))
            && let Some(name) = path.file_name()
        {
            add(resources, PathBuf::from(name))?;
        }
    }
    Ok(())
}

fn xml_resources(
    format: Format,
    xml: &[u8],
    resources: &mut BTreeSet<PathBuf>,
) -> Result<(), Error> {
    use craft::xml::{Local, Options};
    if matches!(format, Format::Svg | Format::Svgz) {
        use craft::xml::Event;
        let xml_text = craft::xml::to_utf8(xml);
        let options = Options::default();
        let mut events = options.events(&xml_text);
        while let Some(event) = events.next().map_err(io::Error::other)? {
            match event {
                Event::Pi { target, data } if target == "xml-stylesheet" => {
                    let attributes = format!("<stylesheet {data}/>");
                    let node = options
                        .parse(attributes.as_bytes())
                        .map_err(io::Error::other)?;
                    if let Some(href) = node.attr("href") {
                        add_uri(resources, href)?;
                    }
                }
                Event::Start { .. } => break,
                _ => {}
            }
        }
    }
    let root = Options::default().parse(xml).map_err(io::Error::other)?;
    let mut elements = vec![(&root, PathBuf::new())];
    while let Some((element, mut base)) = elements.pop() {
        let svg = matches!(format, Format::Svg | Format::Svgz);
        if svg && let Some(value) = element.attr("xml:base").filter(|value| !value.is_empty()) {
            if value.contains(['?', '#']) {
                return Err(unsafe_reference(value).into());
            }
            // Resolve a marker for directory bases so dot and parent components are handled as URI directories.
            if value.ends_with('/') || matches!(value.rsplit('/').next(), Some("." | "..")) {
                base.push(uri_path(&format!("{value}/base"))?);
            } else {
                base.push(uri_path(value)?);
            }
            base.pop();
        }
        let mut local = BTreeSet::new();
        let name = element.local();
        let uri = match format {
            Format::Svg | Format::Svgz if matches!(name, "image" | "feImage" | "use") => {
                element.attr("href").or_else(|| element.attr("xlink:href"))
            }
            Format::Dae if name.starts_with("instance_") => element.attr("url"),
            Format::MaterialX if name == "include" => element.attr("href"),
            Format::MaterialX if element.attr("type") == Some("filename") => element.attr("value"),
            _ => None,
        };
        if let Some(uri) = uri {
            add_uri(&mut local, uri)?;
        }
        if matches!(format, Format::Svg | Format::Svgz) {
            if name == "style" {
                advanced::css(&element.text(), &mut local)?;
            }
            for attribute in [
                "style",
                "fill",
                "stroke",
                "filter",
                "clip-path",
                "mask",
                "marker",
                "marker-start",
                "marker-mid",
                "marker-end",
                "cursor",
            ] {
                if let Some(value) = element.attr(attribute) {
                    advanced::css(value, &mut local)?;
                }
            }
        }
        if format == Format::Dae && name == "image" {
            for source in element.children(Local("init_from")) {
                let uri = source.child(Local("ref")).unwrap_or(source).text();
                add_uri(resources, uri.trim())?;
            }
        }
        for path in local {
            add(resources, base.join(path))?;
        }
        elements.extend(element.elements().map(|child| (child, base.clone())));
    }
    Ok(())
}

fn add_uri(resources: &mut BTreeSet<PathBuf>, uri: &str) -> io::Result<()> {
    if uri.is_empty() || uri.starts_with("data:") || uri.starts_with('#') {
        return Ok(());
    }
    let file = uri.split_once('#').map_or(uri, |(file, _)| file);
    if file.contains('?') {
        return Err(unsafe_reference(uri));
    }
    add(resources, uri_path(file)?)
}

fn uri_path(uri: &str) -> io::Result<PathBuf> {
    let name = craft::mesh::gltf::uri_decode_strict(uri).ok_or_else(|| unsafe_reference(uri))?;
    relative(&name)
}

fn directives(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.trim_start_matches('\u{feff}')
        .lines()
        .filter_map(|line| {
            let line = line.split('#').next()?.trim();
            line.split_once(char::is_whitespace)
                .map(|(key, value)| (key, value.trim()))
        })
}

fn check_size(size: u64) -> io::Result<()> {
    if size > MAX_METADATA {
        Err(io::Error::other(
            "Resource metadata is too large to verify for Managed storage",
        ))
    } else {
        Ok(())
    }
}

fn read_text(file: &mut File) -> io::Result<String> {
    check_size(file.metadata()?.len())?;
    let mut contents = String::new();
    file.take(MAX_METADATA + 1).read_to_string(&mut contents)?;
    check_size(contents.len() as u64)?;
    Ok(contents)
}

fn unsafe_reference(name: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("Resource must be local and inside the asset folder: {name}"),
    )
}

fn relative(name: &str) -> io::Result<PathBuf> {
    let path = Path::new(name);
    if name.is_empty()
        || name.contains([':', '\\', '\0'])
        || path.components().any(|part| {
            !matches!(
                part,
                Component::Normal(_) | Component::CurDir | Component::ParentDir
            )
        })
        || path.file_name().is_none()
    {
        return Err(unsafe_reference(name));
    }
    let mut normalized: Vec<Component<'_>> = Vec::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(normalized.last(), Some(Component::Normal(_))) {
                    normalized.pop();
                } else {
                    normalized.push(Component::ParentDir);
                }
            }
            Component::Normal(_) => normalized.push(part),
            _ => return Err(unsafe_reference(name)),
        }
    }
    if normalized.is_empty() || matches!(normalized.last(), Some(Component::ParentDir)) {
        return Err(unsafe_reference(name));
    }
    Ok(normalized.into_iter().collect())
}

fn normalize_nested_child(parent: &Path, child: &Path) -> io::Result<PathBuf> {
    let mut parts = Vec::new();
    for component in parent.components().chain(child.components()) {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => parts.push(part),
            Component::ParentDir => {
                if parts.pop().is_none() {
                    return Err(unsafe_reference(&child.display().to_string()));
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(unsafe_reference(&child.display().to_string()));
            }
        }
    }
    if parts.is_empty() {
        return Err(unsafe_reference(&child.display().to_string()));
    }
    Ok(parts.into_iter().collect())
}

fn add(resources: &mut BTreeSet<PathBuf>, path: PathBuf) -> io::Result<()> {
    resources.insert(path);
    if resources.len() > MAX_RESOURCES {
        return Err(io::Error::other("Too many external resources to verify"));
    }
    Ok(())
}

pub(super) fn open_resource(directory: &File, relative: &Path) -> io::Result<File> {
    let options = crate::local_file::cap_read_options();
    let file = fs::open(directory, relative, &options)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected a regular resource file",
        ));
    }
    Ok(file)
}

pub(super) fn resource_error(path: &Path, error: io::Error) -> io::Error {
    io::Error::new(
        error.kind(),
        format!("Resource {}: {error}", path.display()),
    )
}
