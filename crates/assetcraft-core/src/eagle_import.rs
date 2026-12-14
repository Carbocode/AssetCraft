use crate::palette::{format_hex, parse_hex_color};
use crate::search::{ColorFilter, DEFAULT_COLOR_TOLERANCE, OrientationFilter, SmartFolderRules};
use crate::{Added, Appearance, Catalog, CategoryAppearance, Error, LibraryKind, MetadataEdit};
use craft::zip::{SeekableArchive, SeekableLimits};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use tempfile::TempDir;
use uuid::Uuid;

const MAX_FOLDER_DEPTH: usize = 64;
const MAX_JSON_BYTES: u64 = 32 * 1024 * 1024;
const MAX_EAGLEPACK_ENTRIES: u64 = 100_000;
const MAX_EAGLEPACK_METADATA_BYTES: u64 = 32 * 1024 * 1024;
const MAX_EAGLEPACK_TOTAL_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_EAGLEPACK_ENTRY_BYTES: u64 = 512 * 1024 * 1024;
const MAX_COMMENT_CHARS: usize = 4096;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EagleImportOptions {
    /// Target directory where `.eaglepack` originals are extracted before linking.
    /// Required when importing a `.eaglepack` archive into a `LibraryKind::Linked` library;
    /// ignored for `.library` directories and `LibraryKind::Managed` libraries.
    pub extract_dir: Option<PathBuf>,
    /// Skip Eagle items marked `isDeleted: true` instead of importing them into Trash.
    pub skip_trashed: bool,
    /// Skip importing Eagle `smartFolders` into AssetCraft Smart Folders.
    pub skip_smart_folders: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EagleRejectedItem {
    pub path: PathBuf,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EagleImportReport {
    pub source_version: Option<String>,
    pub imported: usize,
    pub skipped_existing: usize,
    pub trashed: usize,
    pub categories_created: usize,
    pub smart_folders_created: usize,
    pub comments_imported: usize,
    pub warnings: Vec<String>,
    pub rejected: Vec<EagleRejectedItem>,
}

// ---------------------------------------------------------------------------
// Permissive Eagle JSON models (Eagle 1.x / 2.x / 3.x / 4.x)
// ---------------------------------------------------------------------------

fn strip_utf8_bom(raw: &str) -> &str {
    raw.strip_prefix('\u{FEFF}').unwrap_or(raw)
}

fn deserialize_vec_null_as_default<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Option::<Vec<T>>::deserialize(deserializer)?.unwrap_or_default())
}

fn deserialize_bool_null_as_false<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(match val {
        Some(serde_json::Value::Bool(b)) => b,
        Some(serde_json::Value::Number(n)) => n.as_u64().unwrap_or(0) != 0,
        Some(serde_json::Value::String(s)) => {
            matches!(s.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes")
        }
        _ => false,
    })
}

fn deserialize_opt_string_flexible<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(match val {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        }
        Some(serde_json::Value::Number(n)) => Some(n.to_string()),
        Some(serde_json::Value::Bool(b)) => Some(b.to_string()),
        _ => None,
    })
}

fn deserialize_opt_f64_flexible<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(match val {
        Some(serde_json::Value::Number(n)) => n.as_f64().filter(|v| v.is_finite()),
        Some(serde_json::Value::String(s)) => {
            s.trim().parse::<f64>().ok().filter(|v| v.is_finite())
        }
        _ => None,
    })
}

fn deserialize_opt_star<'de, D>(deserializer: D) -> Result<Option<u8>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Option::<serde_json::Value>::deserialize(deserializer)?;
    let parsed = match val {
        Some(serde_json::Value::Number(n)) => n
            .as_u64()
            .or_else(|| n.as_f64().filter(|v| *v >= 0.0).map(|v| v.round() as u64)),
        Some(serde_json::Value::String(s)) => s.trim().parse::<u64>().ok(),
        _ => None,
    };
    Ok(parsed.and_then(|v| {
        if (1..=5).contains(&v) {
            Some(v as u8)
        } else {
            None
        }
    }))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EagleRootMetadata {
    #[serde(default, deserialize_with = "deserialize_opt_string_flexible")]
    application_version: Option<String>,
    #[serde(default, deserialize_with = "deserialize_vec_null_as_default")]
    folders: Vec<EagleFolder>,
    #[serde(default, deserialize_with = "deserialize_vec_null_as_default")]
    smart_folders: Vec<EagleSmartFolder>,
    #[serde(
        default,
        alias = "tagGroups",
        deserialize_with = "deserialize_vec_null_as_default"
    )]
    tags_groups: Vec<EagleTagGroup>,
    #[serde(default, deserialize_with = "deserialize_vec_null_as_default")]
    images: Vec<EagleItemMetadata>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EagleFolder {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default, deserialize_with = "deserialize_vec_null_as_default")]
    children: Vec<EagleFolder>,
    #[serde(default, deserialize_with = "deserialize_opt_string_flexible")]
    icon_color: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_string_flexible")]
    description: Option<String>,
    #[serde(default, deserialize_with = "deserialize_vec_null_as_default")]
    tags: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EagleTagGroup {
    #[serde(default, deserialize_with = "deserialize_opt_string_flexible")]
    color: Option<String>,
    #[serde(default, deserialize_with = "deserialize_vec_null_as_default")]
    tags: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EagleSmartFolder {
    #[serde(default)]
    name: String,
    #[serde(default, deserialize_with = "deserialize_opt_string_flexible")]
    icon_color: Option<String>,
    #[serde(default, deserialize_with = "deserialize_vec_null_as_default")]
    conditions: Vec<EagleSmartCondition>,
    #[serde(default, deserialize_with = "deserialize_vec_null_as_default")]
    rules: Vec<EagleSmartRule>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EagleSmartCondition {
    #[serde(
        default,
        rename = "match",
        deserialize_with = "deserialize_opt_string_flexible"
    )]
    match_mode: Option<String>,
    #[serde(default, deserialize_with = "deserialize_vec_null_as_default")]
    rules: Vec<EagleSmartRule>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EagleSmartRule {
    #[serde(default)]
    property: String,
    #[serde(default)]
    method: String,
    #[serde(default)]
    value: serde_json::Value,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EagleItemMetadata {
    #[serde(default, deserialize_with = "deserialize_opt_string_flexible")]
    id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_string_flexible")]
    name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_string_flexible")]
    ext: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_f64_flexible")]
    width: Option<f64>,
    #[serde(default, deserialize_with = "deserialize_opt_f64_flexible")]
    height: Option<f64>,
    #[serde(default, deserialize_with = "deserialize_vec_null_as_default")]
    tags: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_vec_null_as_default")]
    folders: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_bool_null_as_false")]
    is_deleted: bool,
    #[serde(default, deserialize_with = "deserialize_opt_string_flexible")]
    url: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_string_flexible")]
    annotation: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_star")]
    star: Option<u8>,
    #[serde(default, deserialize_with = "deserialize_vec_null_as_default")]
    comments: Vec<EagleComment>,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EagleComment {
    #[serde(default, deserialize_with = "deserialize_opt_f64_flexible")]
    x: Option<f64>,
    #[serde(default, deserialize_with = "deserialize_opt_f64_flexible")]
    y: Option<f64>,
    #[serde(
        default,
        alias = "content",
        alias = "text",
        alias = "body",
        deserialize_with = "deserialize_opt_string_flexible"
    )]
    annotation: Option<String>,
}

struct FolderImportState<'a> {
    existing_by_parent_name: HashMap<(Option<Uuid>, String), Uuid>,
    folder_map: HashMap<String, Uuid>,
    visited_ids: HashSet<String>,
    tag_colors: &'a HashMap<String, String>,
    report: &'a mut EagleImportReport,
}

// ---------------------------------------------------------------------------
// Public entry point on Catalog
// ---------------------------------------------------------------------------

impl Catalog {
    /// Non-destructively import an Eagle `.library` directory or `.eaglepack` ZIP archive
    /// (supporting Eagle 1.x, 2.x, 3.x, and 4.x formats) into this catalog.
    ///
    /// Works identically for both `LibraryKind::Linked` and `LibraryKind::Managed` libraries:
    /// - `.library` folders are read strictly read-only; Linked libraries reference originals in
    ///   place, while Managed libraries copy verified originals into `content/sha256`.
    /// - `.eaglepack` archives are unpacked safely into a cleaned-up temporary directory for
    ///   Managed libraries, or into `options.extract_dir` for Linked libraries.
    pub async fn import_eagle(
        &mut self,
        source: &Path,
        options: &EagleImportOptions,
    ) -> Result<EagleImportReport, Error> {
        let meta = fs::metadata(source).map_err(|err| {
            Error::EagleImport(format!(
                "Cannot access Eagle source {}: {err}",
                source.display()
            ))
        })?;

        if meta.is_dir() {
            self.import_eagle_library_dir(source, options).await
        } else if meta.is_file() {
            self.import_eagle_pack_file(source, options).await
        } else {
            Err(Error::EagleImport(format!(
                "Eagle source {} must be a .library directory or .eaglepack file",
                source.display()
            )))
        }
    }

    async fn import_eagle_library_dir(
        &mut self,
        library_dir: &Path,
        options: &EagleImportOptions,
    ) -> Result<EagleImportReport, Error> {
        let canon_library_dir = fs::canonicalize(library_dir)?;
        let root_meta_path = library_dir.join("metadata.json");
        let images_dir = library_dir.join("images");
        if !root_meta_path.is_file() && !images_dir.is_dir() {
            return Err(Error::EagleImport(format!(
                "{} does not look like an Eagle .library directory (missing metadata.json and images/)",
                library_dir.display()
            )));
        }

        if root_meta_path.symlink_metadata().is_ok() {
            match fs::canonicalize(&root_meta_path) {
                Ok(canon_root_meta) => {
                    if !canon_root_meta.starts_with(&canon_library_dir) {
                        return Err(Error::EagleImport(format!(
                            "Refusing to read root metadata.json escaping Eagle library root: {}",
                            root_meta_path.display()
                        )));
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    // Dangling symlink: fall through to missing-metadata warning and item scan.
                }
                Err(err) => return Err(err.into()),
            }
        }
        if images_dir.symlink_metadata().is_ok() {
            let canon_images = fs::canonicalize(&images_dir)?;
            if !canon_images.starts_with(&canon_library_dir) {
                return Err(Error::EagleImport(format!(
                    "Refusing to scan images directory escaping Eagle library root: {}",
                    images_dir.display()
                )));
            }
        }

        let mut report = EagleImportReport::default();
        let root_meta = if root_meta_path.is_file() {
            match read_json_file::<EagleRootMetadata>(&root_meta_path) {
                Ok(parsed) => parsed,
                Err(err) => {
                    report.warnings.push(format!(
                        "Could not parse root metadata.json ({err}); continuing with item scan"
                    ));
                    EagleRootMetadata::default()
                }
            }
        } else {
            report.warnings.push(
                "Root metadata.json is missing; importing items without folder/smart-folder tree"
                    .to_owned(),
            );
            EagleRootMetadata::default()
        };

        report.source_version = root_meta.application_version.clone();

        let (folder_map, tag_colors) = self
            .import_eagle_root_metadata(&root_meta, options, &mut report)
            .await?;

        if !images_dir.is_dir() {
            return Ok(report);
        }

        let canon_images_dir = fs::canonicalize(&images_dir).map_err(|err| {
            Error::EagleImport(format!(
                "Could not canonicalize Eagle images directory {}: {err}",
                images_dir.display()
            ))
        })?;

        let mut info_dirs: Vec<PathBuf> = Vec::new();
        for entry in fs::read_dir(&images_dir)? {
            let entry = entry?;
            let path = entry.path();
            let file_name = entry.file_name();
            let name_str = file_name.to_string_lossy();
            if !name_str.ends_with(".info") {
                continue;
            }
            let sym_meta = match fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(err) => {
                    report.rejected.push(EagleRejectedItem {
                        path,
                        reason: format!("Cannot read entry metadata: {err}"),
                    });
                    continue;
                }
            };
            if sym_meta.file_type().is_symlink() {
                match fs::canonicalize(&path) {
                    Ok(canon) if canon.starts_with(&canon_images_dir) && canon.is_dir() => {}
                    _ => {
                        report.rejected.push(EagleRejectedItem {
                            path,
                            reason: "Rejected symlink escaping Eagle images directory".to_owned(),
                        });
                        continue;
                    }
                }
            } else if !sym_meta.is_dir() {
                continue;
            }
            info_dirs.push(path);
        }
        info_dirs.sort();

        for info_dir in info_dirs {
            let item_meta_path = info_dir.join("metadata.json");
            let item_meta = if item_meta_path.symlink_metadata().is_ok() {
                match fs::canonicalize(&item_meta_path) {
                    Ok(canon) if canon.starts_with(&canon_library_dir) && canon.is_file() => {
                        match read_json_file::<EagleItemMetadata>(&canon) {
                            Ok(parsed) => parsed,
                            Err(err) => {
                                report.rejected.push(EagleRejectedItem {
                                    path: item_meta_path,
                                    reason: format!("Malformed item metadata.json: {err}"),
                                });
                                continue;
                            }
                        }
                    }
                    _ => {
                        report.rejected.push(EagleRejectedItem {
                            path: item_meta_path,
                            reason: "Rejected item metadata.json escaping Eagle library root"
                                .to_owned(),
                        });
                        continue;
                    }
                }
            } else {
                report.warnings.push(format!(
                    "Item directory {} is missing metadata.json; attempting file scan fallback",
                    info_dir.display()
                ));
                EagleItemMetadata::default()
            };

            if item_meta.is_deleted && options.skip_trashed {
                continue;
            }

            let original = match resolve_original_in_info_dir(&info_dir, &item_meta, &mut report) {
                Some(path) => path,
                None => {
                    report.rejected.push(EagleRejectedItem {
                        path: info_dir,
                        reason: "Could not locate a valid original asset file in .info directory"
                            .to_owned(),
                    });
                    continue;
                }
            };

            self.import_single_eagle_item(
                &original,
                &item_meta,
                &folder_map,
                &tag_colors,
                &mut report,
            )
            .await?;
        }

        Ok(report)
    }

    async fn import_eagle_pack_file(
        &mut self,
        pack_path: &Path,
        options: &EagleImportOptions,
    ) -> Result<EagleImportReport, Error> {
        let is_linked = self.library.kind == LibraryKind::Linked;
        let linked_extract_root = if is_linked {
            let Some(dir) = options.extract_dir.as_ref() else {
                return Err(Error::EagleImport(
                    "Importing a .eaglepack archive into a Linked library requires extract_dir"
                        .to_owned(),
                ));
            };
            if dir.exists() {
                let meta = fs::symlink_metadata(dir).map_err(|err| {
                    Error::EagleImport(format!(
                        "Cannot inspect extract_dir {}: {err}",
                        dir.display()
                    ))
                })?;
                if meta.file_type().is_symlink() {
                    return Err(Error::EagleImport(format!(
                        "extract_dir {} must not be a symlink",
                        dir.display()
                    )));
                }
                if !meta.is_dir() {
                    return Err(Error::EagleImport(format!(
                        "extract_dir {} must be a directory",
                        dir.display()
                    )));
                }
            } else {
                fs::create_dir_all(dir).map_err(|err| {
                    Error::EagleImport(format!(
                        "Could not create extract_dir {}: {err}",
                        dir.display()
                    ))
                })?;
            }
            Some(fs::canonicalize(dir).map_err(|err| {
                Error::EagleImport(format!(
                    "Could not canonicalize extract_dir {}: {err}",
                    dir.display()
                ))
            })?)
        } else {
            None
        };

        // Pre-validate ZIP central directory for Unix symlinks before opening.
        let mut raw_file = File::open(pack_path).map_err(|err| {
            Error::EagleImport(format!(
                "Cannot open .eaglepack {}: {err}",
                pack_path.display()
            ))
        })?;
        reject_zip_symlinks(&mut raw_file)?;
        raw_file.seek(SeekFrom::Start(0))?;

        let mut archive = SeekableArchive::open(
            raw_file,
            SeekableLimits {
                max_entries: MAX_EAGLEPACK_ENTRIES,
                max_metadata_bytes: MAX_EAGLEPACK_METADATA_BYTES,
                max_total_bytes: MAX_EAGLEPACK_TOTAL_BYTES,
            },
        )
        .map_err(|err| {
            Error::EagleImport(format!(
                "Invalid .eaglepack archive {}: {err}",
                pack_path.display()
            ))
        })?;

        if archive.has_duplicate_names() {
            return Err(Error::EagleImport(
                "Rejected .eaglepack archive containing duplicate ZIP entry names".to_owned(),
            ));
        }
        if archive
            .has_overlapping_files()
            .map_err(|err| Error::EagleImport(format!("Invalid .eaglepack archive: {err}")))?
        {
            return Err(Error::EagleImport(
                "Rejected .eaglepack archive containing overlapping ZIP entries".to_owned(),
            ));
        }
        if archive.has_traversal_component() {
            return Err(Error::EagleImport(
                "Rejected .eaglepack archive containing path traversal ZIP entry".to_owned(),
            ));
        }

        // Validate every entry path and declared size upfront (zip-slip & bomb protection).
        let entry_count = archive.len();
        let mut validated_entries: Vec<(usize, String, bool)> = Vec::with_capacity(entry_count);
        let mut total_declared_bytes: u64 = 0;

        for idx in 0..entry_count {
            let Some(name) = archive
                .entry_name(idx)
                .map_err(|err| Error::EagleImport(format!("Invalid ZIP entry: {err}")))?
            else {
                return Err(Error::EagleImport(
                    "Rejected .eaglepack archive containing unsafe path ZIP entry".to_owned(),
                ));
            };
            let is_dir = archive
                .entry_is_dir(idx)
                .map_err(|err| Error::EagleImport(format!("Invalid ZIP entry: {err}")))?
                .unwrap_or(false);
            validate_zip_entry_path(&name, is_dir)?;
            if !is_dir {
                let (declared, _) = archive
                    .entry_sizes(idx)
                    .map_err(|err| Error::EagleImport(format!("Invalid ZIP entry: {err}")))?
                    .unwrap_or((0, 0));
                if declared > MAX_EAGLEPACK_ENTRY_BYTES {
                    return Err(Error::EagleImport(format!(
                        "Archive entry `{name}` exceeds maximum allowed size of {MAX_EAGLEPACK_ENTRY_BYTES} bytes"
                    )));
                }
                total_declared_bytes = total_declared_bytes
                    .checked_add(declared)
                    .filter(|&sum| sum <= MAX_EAGLEPACK_TOTAL_BYTES)
                    .ok_or_else(|| {
                        Error::EagleImport(format!(
                            "Archive uncompressed size exceeds maximum limit of {MAX_EAGLEPACK_TOTAL_BYTES} bytes"
                        ))
                    })?;
            }
            validated_entries.push((idx, name, is_dir));
        }

        // Managed libraries extract into a temporary directory cleaned up on drop;
        // Linked libraries extract original files cleanly into `linked_extract_root`.
        let temp_dir_guard: Option<TempDir> = if linked_extract_root.is_none() {
            Some(TempDir::new().map_err(|err| {
                Error::EagleImport(format!(
                    "Could not create temporary staging directory for .eaglepack: {err}"
                ))
            })?)
        } else {
            None
        };

        let mut report = EagleImportReport::default();

        // Parse root pack.json (or metadata.json) directly from the archive.
        let mut root_meta = EagleRootMetadata::default();
        let mut found_root_json = false;
        for &(idx, ref name, is_dir) in &validated_entries {
            if is_dir {
                continue;
            }
            if name.eq_ignore_ascii_case("pack.json") || name.eq_ignore_ascii_case("metadata.json")
            {
                let bytes = archive
                    .read_index(idx, MAX_JSON_BYTES)
                    .map_err(|err| Error::EagleImport(format!("Could not read `{name}`: {err}")))?
                    .unwrap_or_default();
                match parse_json_bytes::<EagleRootMetadata>(&bytes) {
                    Ok(parsed) => {
                        root_meta = parsed;
                        found_root_json = true;
                        break;
                    }
                    Err(err) => {
                        report.warnings.push(format!(
                            "Could not parse `{name}` in .eaglepack ({err}); continuing with item entries"
                        ));
                    }
                }
            }
        }

        // Group archive entries by `<item-id>.info` directory (supporting both
        // `images/<id>.info/...` and root `<id>.info/...`).
        let mut pack_items_by_id: HashMap<String, EagleItemMetadata> = HashMap::new();
        for item in &root_meta.images {
            if let Some(id) = item.id.as_ref().filter(|s| !s.is_empty()) {
                pack_items_by_id.insert(id.clone(), item.clone());
            }
        }

        let mut info_groups: BTreeMap<String, Vec<(usize, String)>> = BTreeMap::new();
        for &(idx, ref name, is_dir) in &validated_entries {
            if is_dir {
                continue;
            }
            if let Some((item_id, rel_file)) = split_eaglepack_info_entry(name) {
                info_groups
                    .entry(item_id)
                    .or_default()
                    .push((idx, rel_file));
            }
        }

        if !found_root_json && info_groups.is_empty() {
            return Err(Error::EagleImport(format!(
                "{} does not contain pack.json or any .info asset entries",
                pack_path.display()
            )));
        }

        report.source_version = root_meta.application_version.clone();
        let (folder_map, tag_colors) = self
            .import_eagle_root_metadata(&root_meta, options, &mut report)
            .await?;

        let extract_base: PathBuf = if let Some(ref linked_dir) = linked_extract_root {
            linked_dir.clone()
        } else if let Some(ref tmp) = temp_dir_guard {
            fs::canonicalize(tmp.path()).unwrap_or_else(|_| tmp.path().to_path_buf())
        } else {
            return Err(Error::EagleImport(
                "Internal error: missing extraction base directory".to_owned(),
            ));
        };

        let mut total_extracted_bytes: u64 = 0;

        for (item_id, entries) in info_groups {
            // Read per-item metadata.json if present; otherwise fall back to pack.json entry.
            let mut item_meta = pack_items_by_id.get(&item_id).cloned();
            let mut metadata_error: Option<String> = None;

            for &(idx, ref rel_file) in &entries {
                if rel_file.eq_ignore_ascii_case("metadata.json") {
                    match archive.read_index(idx, MAX_JSON_BYTES) {
                        Ok(Some(bytes)) => match parse_json_bytes::<EagleItemMetadata>(&bytes) {
                            Ok(parsed) => item_meta = Some(parsed),
                            Err(err) => {
                                metadata_error =
                                    Some(format!("Malformed item metadata.json: {err}"));
                            }
                        },
                        Ok(None) => {}
                        Err(err) => {
                            metadata_error =
                                Some(format!("Could not read item metadata.json: {err}"));
                        }
                    }
                    break;
                }
            }

            if let Some(reason) = metadata_error {
                report.rejected.push(EagleRejectedItem {
                    path: pack_path.join(format!("{item_id}.info/metadata.json")),
                    reason,
                });
                continue;
            }

            let item_meta = item_meta.unwrap_or_default();
            if item_meta.is_deleted && options.skip_trashed {
                continue;
            }

            // Pick the original file entry among the entries in this `.info` group.
            let chosen = select_original_entry_from_zip(&entries, &item_meta);
            let Some((entry_idx, rel_file)) = chosen else {
                report.rejected.push(EagleRejectedItem {
                    path: pack_path.join(format!("{item_id}.info")),
                    reason: "Could not locate an original asset file in .eaglepack item".to_owned(),
                });
                continue;
            };

            let safe_item_dir =
                sanitize_single_segment(&item_id).unwrap_or_else(|| "item".to_owned());
            let safe_file_name = Path::new(&rel_file)
                .file_name()
                .and_then(|s| s.to_str())
                .and_then(sanitize_single_segment)
                .ok_or_else(|| {
                    Error::EagleImport(format!("Invalid filename `{rel_file}` in .eaglepack"))
                })?;

            let dest_dir = extract_base.join(&safe_item_dir);
            ensure_safe_dir(&dest_dir, &extract_base)?;
            let dest_path = dest_dir.join(&safe_file_name);
            if let Ok(sym) = fs::symlink_metadata(&dest_path)
                && (sym.file_type().is_symlink() || sym.is_dir())
            {
                return Err(Error::EagleImport(format!(
                    "Refusing to overwrite non-regular path {}",
                    dest_path.display()
                )));
            }

            let extracted_bytes = extract_zip_entry_to_file(
                &mut archive,
                entry_idx,
                &dest_path,
                &mut total_extracted_bytes,
            )?;
            let _ = extracted_bytes;

            self.import_single_eagle_item(
                &dest_path,
                &item_meta,
                &folder_map,
                &tag_colors,
                &mut report,
            )
            .await?;
        }

        // `temp_dir_guard` drops here for Managed libraries, cleaning up all staging files.
        drop(temp_dir_guard);
        Ok(report)
    }

    async fn import_eagle_root_metadata(
        &mut self,
        root_meta: &EagleRootMetadata,
        options: &EagleImportOptions,
        report: &mut EagleImportReport,
    ) -> Result<(HashMap<String, Uuid>, HashMap<String, String>), Error> {
        // 1. Tag groups -> pre-register tag colors.
        let mut tag_colors: HashMap<String, String> = HashMap::new();
        for group in &root_meta.tags_groups {
            let color_hex = group.color.as_deref().and_then(normalize_eagle_color);
            for raw_tag in &group.tags {
                let tag = raw_tag.trim();
                if tag.is_empty() {
                    continue;
                }
                if let Some(ref hex) = color_hex {
                    tag_colors
                        .entry(tag.to_owned())
                        .or_insert_with(|| hex.clone());
                }
                self.ensure_eagle_tag(tag, color_hex.as_deref()).await?;
            }
        }

        // 2. Folder hierarchy -> AssetCraft categories.
        let existing_categories = self.categories().await?;
        let existing_by_parent_name: HashMap<(Option<Uuid>, String), Uuid> = existing_categories
            .into_iter()
            .map(|c| ((c.parent, c.name), c.id))
            .collect();

        let mut folder_state = FolderImportState {
            existing_by_parent_name,
            folder_map: HashMap::new(),
            visited_ids: HashSet::new(),
            tag_colors: &tag_colors,
            report,
        };

        self.import_eagle_folders_recursive(&root_meta.folders, None, 0, &mut folder_state)
            .await?;

        let folder_map = folder_state.folder_map;

        // 3. Smart folders.
        if !options.skip_smart_folders {
            let existing_smart: HashSet<String> = self
                .smart_folders()
                .await?
                .into_iter()
                .map(|sf| sf.name)
                .collect();

            for sf in &root_meta.smart_folders {
                let name = sf.name.trim();
                if name.is_empty() {
                    report
                        .warnings
                        .push("Skipped unnamed Eagle smart folder".to_owned());
                    continue;
                }
                if existing_smart.contains(name) {
                    report.warnings.push(format!(
                        "Smart folder `{name}` already exists in catalog; skipped"
                    ));
                    continue;
                }
                let (rules, mapped_any) = convert_eagle_smart_folder(sf, report);
                if !mapped_any {
                    report.warnings.push(format!(
                        "Smart folder `{name}` had no compatible AssetCraft rules; skipped"
                    ));
                    continue;
                }
                let appearance = Appearance {
                    icon: "sparkles".to_owned(),
                    color: sf.icon_color.as_deref().and_then(normalize_eagle_color),
                };
                match self.create_smart_folder(name, appearance, &rules).await {
                    Ok(_) => report.smart_folders_created += 1,
                    Err(Error::CategoryNameExists) => {
                        report.warnings.push(format!(
                            "Smart folder `{name}` already exists in catalog; skipped"
                        ));
                    }
                    Err(err) => {
                        report
                            .warnings
                            .push(format!("Could not create smart folder `{name}`: {err}"));
                    }
                }
            }
        }

        Ok((folder_map, tag_colors))
    }

    async fn import_eagle_folders_recursive(
        &mut self,
        folders: &[EagleFolder],
        parent: Option<Uuid>,
        depth: usize,
        state: &mut FolderImportState<'_>,
    ) -> Result<(), Error> {
        if depth >= MAX_FOLDER_DEPTH {
            state.report.warnings.push(format!(
                "Eagle folder hierarchy exceeded maximum depth of {MAX_FOLDER_DEPTH}; deeper subfolders skipped"
            ));
            return Ok(());
        }

        for folder in folders {
            let folder_id = folder.id.trim();
            if !folder_id.is_empty() && !state.visited_ids.insert(folder_id.to_owned()) {
                state.report.warnings.push(format!(
                    "Duplicate or cyclic Eagle folder ID `{folder_id}` skipped"
                ));
                continue;
            }

            let name = folder.name.trim();
            if name.is_empty() {
                state
                    .report
                    .warnings
                    .push("Skipped unnamed Eagle folder".to_owned());
                continue;
            }

            for raw_tag in &folder.tags {
                let tag = raw_tag.trim();
                if !tag.is_empty() {
                    let color = state.tag_colors.get(tag).map(String::as_str);
                    self.ensure_eagle_tag(tag, color).await?;
                }
            }

            let key = (parent, name.to_owned());
            let category_id = if let Some(&existing_id) = state.existing_by_parent_name.get(&key) {
                existing_id
            } else {
                let appearance = CategoryAppearance {
                    icon: "folder".to_owned(),
                    color: folder.icon_color.as_deref().and_then(normalize_eagle_color),
                };
                match self
                    .create_category_with_appearance(parent, name, &appearance)
                    .await
                {
                    Ok(id) => {
                        state.report.categories_created += 1;
                        state.existing_by_parent_name.insert(key, id);
                        id
                    }
                    Err(Error::CategoryNameExists) => {
                        let cats = self.categories().await?;
                        if let Some(found) = cats
                            .into_iter()
                            .find(|c| c.parent == parent && c.name == name)
                        {
                            state.existing_by_parent_name.insert(key, found.id);
                            found.id
                        } else {
                            continue;
                        }
                    }
                    Err(err) => return Err(err),
                }
            };

            if !folder_id.is_empty() {
                state.folder_map.insert(folder_id.to_owned(), category_id);
            }
            if let Some(ref desc) = folder.description
                && !desc.trim().is_empty()
            {
                // AssetCraft categories do not currently store descriptions; no-op.
            }

            if !folder.children.is_empty() {
                Box::pin(self.import_eagle_folders_recursive(
                    &folder.children,
                    Some(category_id),
                    depth + 1,
                    state,
                ))
                .await?;
            }
        }

        Ok(())
    }

    async fn ensure_eagle_tag(&mut self, name: &str, color: Option<&str>) -> Result<(), Error> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        match self.create_tag_with_config(trimmed, color, None, &[]).await {
            Ok(()) => Ok(()),
            Err(Error::TagExists) => {
                if let Some(c) = color {
                    // Apply color if the tag currently has none.
                    let existing = self.tags_info().await?;
                    if let Some(info) = existing.into_iter().find(|t| t.name == trimmed)
                        && info.color.is_none()
                    {
                        let _ = self
                            .set_tag_metadata(trimmed, Some(c), info.parent.as_deref())
                            .await;
                    }
                }
                Ok(())
            }
            Err(err) => Err(err),
        }
    }

    async fn import_single_eagle_item(
        &mut self,
        original_path: &Path,
        item: &EagleItemMetadata,
        folder_map: &HashMap<String, Uuid>,
        tag_colors: &HashMap<String, String>,
        report: &mut EagleImportReport,
    ) -> Result<(), Error> {
        let mut mapped_categories: Vec<Uuid> = Vec::new();
        for fid in &item.folders {
            let trimmed = fid.trim();
            if let Some(&cat_id) = folder_map.get(trimmed)
                && !mapped_categories.contains(&cat_id)
            {
                mapped_categories.push(cat_id);
            }
        }

        let primary_category = mapped_categories.first().copied();
        let outcomes = self
            .add_to_category(&[original_path.to_path_buf()], primary_category)
            .await?;

        let Some(outcome) = outcomes.into_iter().next() else {
            return Ok(());
        };

        let asset = match outcome {
            Added::Imported(asset) => {
                report.imported += 1;
                asset
            }
            Added::Existing(_) => {
                report.skipped_existing += 1;
                return Ok(());
            }
            Added::Rejected { path, error } => {
                report.rejected.push(EagleRejectedItem {
                    path,
                    reason: error.to_string(),
                });
                return Ok(());
            }
        };

        // Additional categories beyond the primary one.
        for &cat_id in mapped_categories.iter().skip(1) {
            self.edit_metadata(
                &[asset.id],
                &MetadataEdit::Category {
                    id: cat_id,
                    linked: true,
                },
            )
            .await?;
        }

        // Tags
        let mut clean_tags: Vec<String> = Vec::new();
        for raw_tag in &item.tags {
            let tag = raw_tag.trim();
            if tag.is_empty() || clean_tags.iter().any(|t| t == tag) {
                continue;
            }
            let color = tag_colors.get(tag).map(String::as_str);
            self.ensure_eagle_tag(tag, color).await?;
            clean_tags.push(tag.to_owned());
        }
        if !clean_tags.is_empty() {
            self.edit_metadata(
                &[asset.id],
                &MetadataEdit::Tags {
                    add: clean_tags,
                    remove: Vec::new(),
                },
            )
            .await?;
        }

        // Star rating (1..=5; 0/null ignored)
        if let Some(star) = item.star
            && (1..=5).contains(&star)
        {
            self.edit_metadata(&[asset.id], &MetadataEdit::Rating(star))
                .await?;
        }

        // Annotation -> Notes
        if let Some(ref annotation) = item.annotation {
            let trimmed = annotation.trim();
            if !trimmed.is_empty() {
                self.edit_metadata(&[asset.id], &MetadataEdit::Notes(trimmed.to_owned()))
                    .await?;
            }
        }

        // URL -> source_url
        if let Some(ref url) = item.url {
            let trimmed = url.trim();
            if !trimmed.is_empty() {
                self.edit_metadata(&[asset.id], &MetadataEdit::SourceUrl(trimmed.to_owned()))
                    .await?;
            }
        }

        // Point comments
        for comment in &item.comments {
            let Some(ref raw_body) = comment.annotation else {
                continue;
            };
            let cleaned: String = raw_body.trim().chars().filter(|&c| c != '\0').collect();
            if cleaned.is_empty() {
                continue;
            }
            let body: String = if cleaned.chars().count() > MAX_COMMENT_CHARS {
                report.warnings.push(format!(
                    "Truncated Eagle comment on `{}` to {MAX_COMMENT_CHARS} characters",
                    asset.display_name
                ));
                cleaned.chars().take(MAX_COMMENT_CHARS).collect()
            } else {
                cleaned
            };

            let Some(point) =
                convert_eagle_comment_point(comment.x, comment.y, item.width, item.height)
            else {
                report.warnings.push(format!(
                    "Skipped Eagle comment with invalid coordinates on `{}`",
                    asset.display_name
                ));
                continue;
            };

            match self.add_point_comment(asset.id, point, &body).await {
                Ok(_) => report.comments_imported += 1,
                Err(err) => {
                    report.warnings.push(format!(
                        "Could not import comment on `{}`: {err}",
                        asset.display_name
                    ));
                }
            }
        }

        // Trash state
        if item.is_deleted {
            self.set_trashed(asset.id, true).await?;
            report.trashed += 1;
        }

        // Index immediately so FTS5, EXIF, dimensions, and color palettes are populated.
        if let Err(err) = self.index_asset(asset.id).await {
            report.warnings.push(format!(
                "Imported `{}` but indexing failed: {err}",
                asset.display_name
            ));
        }

        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Helpers: JSON reading, colors, comments, smart folders, filename resolution
// ---------------------------------------------------------------------------

fn read_json_file<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, String> {
    let meta = fs::metadata(path).map_err(|e| e.to_string())?;
    if meta.len() > MAX_JSON_BYTES {
        return Err(format!(
            "JSON file exceeds maximum allowed size of {MAX_JSON_BYTES} bytes"
        ));
    }
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    parse_json_bytes(&bytes)
}

fn parse_json_bytes<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T, String> {
    let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
    let clean = strip_utf8_bom(text);
    serde_json::from_str(clean).map_err(|e| e.to_string())
}

fn normalize_eagle_color(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let named = match trimmed.to_ascii_lowercase().as_str() {
        "red" => Some("#ef4444"),
        "orange" => Some("#f97316"),
        "yellow" => Some("#eab308"),
        "green" => Some("#22c55e"),
        "aqua" | "cyan" | "teal" => Some("#06b6d4"),
        "blue" => Some("#3b82f6"),
        "purple" | "violet" => Some("#a855f7"),
        "pink" | "magenta" => Some("#ec4899"),
        "gray" | "grey" => Some("#6b7280"),
        _ => None,
    };
    if let Some(hex) = named {
        return Some(hex.to_owned());
    }
    parse_hex_color(trimmed).map(format_hex)
}

fn convert_eagle_comment_point(
    x: Option<f64>,
    y: Option<f64>,
    width: Option<f64>,
    height: Option<f64>,
) -> Option<[f64; 2]> {
    let (raw_x, raw_y) = (x?, y?);
    if !raw_x.is_finite() || !raw_y.is_finite() {
        return None;
    }
    let (nx, ny) = if (0.0..=1.0).contains(&raw_x) && (0.0..=1.0).contains(&raw_y) {
        (raw_x, raw_y)
    } else if let (Some(w), Some(h)) = (width, height)
        && w.is_finite()
        && h.is_finite()
        && w > 0.0
        && h > 0.0
    {
        (raw_x / w, raw_y / h)
    } else {
        (raw_x, raw_y)
    };

    if !nx.is_finite() || !ny.is_finite() {
        return None;
    }
    Some([nx.clamp(0.0, 1.0), ny.clamp(0.0, 1.0)])
}

fn convert_eagle_smart_folder(
    sf: &EagleSmartFolder,
    report: &mut EagleImportReport,
) -> (SmartFolderRules, bool) {
    let mut rules = SmartFolderRules::default();
    let mut query_parts: Vec<String> = Vec::new();
    let mut mapped_any = false;

    let mut all_groups: Vec<(&str, &[EagleSmartRule])> = Vec::new();
    for cond in &sf.conditions {
        let mode = cond.match_mode.as_deref().unwrap_or("AND");
        all_groups.push((mode, &cond.rules));
    }
    if !sf.rules.is_empty() {
        all_groups.push(("AND", &sf.rules));
    }

    if all_groups.len() > 1 {
        report.warnings.push(format!(
            "Smart folder `{}` has multiple Eagle condition groups; flattened with AND semantics",
            sf.name.trim()
        ));
    }

    for (mode, group_rules) in all_groups {
        if mode.eq_ignore_ascii_case("OR") && group_rules.len() > 1 {
            report.warnings.push(format!(
                "Smart folder `{}` uses OR condition matching; AssetCraft Smart Folders use AND semantics",
                sf.name.trim()
            ));
        }
        for rule in group_rules {
            if apply_eagle_smart_rule(rule, &mut rules, &mut query_parts) {
                mapped_any = true;
            } else {
                report.warnings.push(format!(
                    "Smart folder `{}`: unsupported Eagle rule property=`{}` method=`{}` skipped",
                    sf.name.trim(),
                    rule.property,
                    rule.method
                ));
            }
        }
    }

    if !query_parts.is_empty() {
        rules.query = query_parts.join(" ");
    }

    (rules, mapped_any)
}

fn json_value_strings(val: &serde_json::Value) -> Vec<String> {
    match val {
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Vec::new()
            } else {
                vec![trimmed.to_owned()]
            }
        }
        serde_json::Value::Array(arr) => arr
            .iter()
            .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
            .map(str::to_owned)
            .collect(),
        serde_json::Value::Number(n) => vec![n.to_string()],
        _ => Vec::new(),
    }
}

fn json_value_u64(val: &serde_json::Value) -> Option<u64> {
    match val {
        serde_json::Value::Number(n) => n
            .as_u64()
            .or_else(|| n.as_f64().filter(|v| *v >= 0.0).map(|v| v.round() as u64)),
        serde_json::Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }
}

fn push_query_term(query_parts: &mut Vec<String>, term: &str, negate: bool) {
    let trimmed = term.trim();
    if trimmed.is_empty() {
        return;
    }
    let clean = trimmed.replace('"', "");
    if clean.contains(char::is_whitespace) {
        if negate {
            // AssetCraft query parser supports `-word`; fall back to individual negated words.
            for word in clean.split_whitespace() {
                query_parts.push(format!("-{word}"));
            }
        } else {
            query_parts.push(format!("\"{clean}\""));
        }
    } else if negate {
        query_parts.push(format!("-{clean}"));
    } else {
        query_parts.push(clean);
    }
}

fn apply_eagle_smart_rule(
    rule: &EagleSmartRule,
    out: &mut SmartFolderRules,
    query_parts: &mut Vec<String>,
) -> bool {
    let prop = rule.property.trim().to_ascii_lowercase();
    let method = rule.method.trim().to_ascii_lowercase();

    match prop.as_str() {
        "name" | "annotation" => {
            let terms = json_value_strings(&rule.value);
            if terms.is_empty() {
                return false;
            }
            match method.as_str() {
                "contain" | "contains" | "equal" | "equals" | "startwith" | "startswith"
                | "endwith" | "endswith" => {
                    for t in terms {
                        push_query_term(query_parts, &t, false);
                    }
                    true
                }
                "notcontain" | "notcontains" | "notequal" | "notequals" => {
                    for t in terms {
                        push_query_term(query_parts, &t, true);
                    }
                    true
                }
                _ => false,
            }
        }
        "tags" | "tag" => match method.as_str() {
            "empty" | "isempty" => {
                out.untagged_only = true;
                true
            }
            "contain" | "contains" | "equal" | "equals" | "intersection" | "union" | "include" => {
                let tags = json_value_strings(&rule.value);
                if tags.is_empty() {
                    return false;
                }
                for t in tags {
                    if !out.include_tags.iter().any(|existing| existing == &t) {
                        out.include_tags.push(t);
                    }
                }
                true
            }
            "notcontain" | "notcontains" | "notequal" | "notequals" | "exclude" => {
                let tags = json_value_strings(&rule.value);
                if tags.is_empty() {
                    return false;
                }
                for t in tags {
                    if !out.exclude_tags.iter().any(|existing| existing == &t) {
                        out.exclude_tags.push(t);
                    }
                }
                true
            }
            _ => false,
        },
        "ext" | "type" | "format" => match method.as_str() {
            "equal" | "equals" | "contain" | "contains" | "include" => {
                let exts = json_value_strings(&rule.value);
                if exts.is_empty() {
                    return false;
                }
                for ext in exts {
                    let clean = ext.trim_start_matches('.').to_ascii_lowercase();
                    if !clean.is_empty() && !out.formats.contains(&clean) {
                        out.formats.push(clean);
                    }
                }
                !out.formats.is_empty()
            }
            _ => false,
        },
        "rating" | "star" => {
            let Some(val) = json_value_u64(&rule.value) else {
                return false;
            };
            let min_r = match method.as_str() {
                "equal" | "equals" | "greaterthanorequal" | "gte" | ">=" => {
                    if val == 0 {
                        return false;
                    }
                    val.min(5) as u8
                }
                "greaterthan" | "gt" | ">" => val.saturating_add(1).clamp(1, 5) as u8,
                _ => return false,
            };
            out.min_rating = Some(out.min_rating.map_or(min_r, |cur| cur.max(min_r)));
            true
        }
        "url" => {
            let vals = json_value_strings(&rule.value);
            let Some(first) = vals.into_iter().next() else {
                return false;
            };
            match method.as_str() {
                "contain" | "contains" | "equal" | "equals" | "startwith" | "startswith" => {
                    out.source_url_contains = first;
                    true
                }
                _ => false,
            }
        }
        "color" => {
            let hex = match &rule.value {
                serde_json::Value::String(s) => normalize_eagle_color(s),
                serde_json::Value::Array(arr) if arr.len() >= 3 => {
                    let r = arr[0].as_u64().and_then(|v| u8::try_from(v).ok());
                    let g = arr[1].as_u64().and_then(|v| u8::try_from(v).ok());
                    let b = arr[2].as_u64().and_then(|v| u8::try_from(v).ok());
                    match (r, g, b) {
                        (Some(r), Some(g), Some(b)) => Some(format_hex([r, g, b])),
                        _ => None,
                    }
                }
                _ => None,
            };
            let Some(hex) = hex else {
                return false;
            };
            match method.as_str() {
                "equal" | "equals" | "similar" | "contain" | "contains" | "" => {
                    if let Some(cf) = ColorFilter::from_hex(&hex, DEFAULT_COLOR_TOLERANCE) {
                        out.colors.push(cf);
                        true
                    } else {
                        false
                    }
                }
                _ => false,
            }
        }
        "width" => {
            let Some(val) = json_value_u64(&rule.value).and_then(|v| u32::try_from(v).ok()) else {
                return false;
            };
            match method.as_str() {
                "greaterthanorequal" | "gte" | ">=" | "equal" | "equals" => {
                    out.min_width = Some(out.min_width.map_or(val, |cur| cur.max(val)));
                    true
                }
                "greaterthan" | "gt" | ">" => {
                    let next = val.saturating_add(1);
                    out.min_width = Some(out.min_width.map_or(next, |cur| cur.max(next)));
                    true
                }
                _ => false,
            }
        }
        "height" => {
            let Some(val) = json_value_u64(&rule.value).and_then(|v| u32::try_from(v).ok()) else {
                return false;
            };
            match method.as_str() {
                "greaterthanorequal" | "gte" | ">=" | "equal" | "equals" => {
                    out.min_height = Some(out.min_height.map_or(val, |cur| cur.max(val)));
                    true
                }
                "greaterthan" | "gt" | ">" => {
                    let next = val.saturating_add(1);
                    out.min_height = Some(out.min_height.map_or(next, |cur| cur.max(next)));
                    true
                }
                _ => false,
            }
        }
        "shape" | "orientation" => {
            let vals = json_value_strings(&rule.value);
            let Some(first) = vals.into_iter().next() else {
                return false;
            };
            let orient = match first.to_ascii_lowercase().as_str() {
                "landscape" | "horizontal" => OrientationFilter::Landscape,
                "portrait" | "vertical" => OrientationFilter::Portrait,
                "square" => OrientationFilter::Square,
                _ => return false,
            };
            out.orientation = Some(orient);
            true
        }
        _ => false,
    }
}

fn is_excluded_info_filename(name: &str) -> bool {
    if name.starts_with('.') {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    if lower == "metadata.json" || lower.ends_with(".bak") {
        return true;
    }
    if let Some(stem) = Path::new(&lower).file_stem().and_then(|s| s.to_str())
        && stem.ends_with("_thumbnail")
    {
        return true;
    }
    lower.ends_with("_thumbnail")
}

/// Normalize a filename for fallback matching across case differences and
/// decomposed/composed Unicode variations (strips combining marks in U+0300..=U+036F
/// and lowercases).
fn loose_filename_key(name: &str) -> String {
    name.chars()
        .filter(|&c| !('\u{0300}'..='\u{036F}').contains(&c))
        .flat_map(char::to_lowercase)
        .collect()
}

fn expected_filename(item: &EagleItemMetadata) -> Option<String> {
    let name = item.name.as_deref()?.trim();
    if name.is_empty() || name.contains('/') || name.contains('\\') || name == "." || name == ".." {
        return None;
    }
    match item.ext.as_deref().map(str::trim).filter(|e| !e.is_empty()) {
        Some(ext) if !ext.contains('/') && !ext.contains('\\') => {
            let clean_ext = ext.trim_start_matches('.');
            if clean_ext.is_empty() {
                Some(name.to_owned())
            } else {
                Some(format!("{name}.{clean_ext}"))
            }
        }
        _ => Some(name.to_owned()),
    }
}

fn is_safe_contained_file(candidate: &Path, canon_info_dir: &Path) -> Result<bool, String> {
    let sym_meta = match fs::symlink_metadata(candidate) {
        Ok(m) => m,
        Err(_) => return Ok(false),
    };
    if sym_meta.file_type().is_symlink() {
        let canon = fs::canonicalize(candidate).map_err(|_| {
            format!(
                "Rejected broken or escaping symlink {}",
                candidate.display()
            )
        })?;
        if !canon.starts_with(canon_info_dir) {
            return Err(format!(
                "Rejected symlink escaping .info directory: {}",
                candidate.display()
            ));
        }
        return Ok(canon.is_file());
    }
    if !sym_meta.is_file() {
        return Ok(false);
    }
    let canon = fs::canonicalize(candidate).map_err(|e| e.to_string())?;
    Ok(canon.starts_with(canon_info_dir))
}

fn resolve_original_in_info_dir(
    info_dir: &Path,
    item: &EagleItemMetadata,
    report: &mut EagleImportReport,
) -> Option<PathBuf> {
    let canon_info_dir = fs::canonicalize(info_dir).ok()?;

    // 1. Exact `<name>.<ext>` match
    let expected = expected_filename(item);
    if let Some(ref exp) = expected {
        let direct = info_dir.join(exp);
        match is_safe_contained_file(&direct, &canon_info_dir) {
            Ok(true) => return Some(direct),
            Ok(false) => {}
            Err(msg) => {
                report.warnings.push(msg);
                return None;
            }
        }
    }

    // Read directory entries once, deterministically sorted.
    let mut entries: Vec<(String, PathBuf)> = Vec::new();
    let read_dir = fs::read_dir(info_dir).ok()?;
    for entry in read_dir.flatten() {
        let file_name = entry.file_name();
        let name_str = file_name.to_string_lossy().into_owned();
        let path = entry.path();
        if is_excluded_info_filename(&name_str) {
            continue;
        }
        match is_safe_contained_file(&path, &canon_info_dir) {
            Ok(true) => entries.push((name_str, path)),
            Ok(false) => {}
            Err(msg) => report.warnings.push(msg),
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    // 2. Case-insensitive / Unicode-normalized fallback
    if let Some(ref exp) = expected {
        let exp_lower = exp.to_lowercase();
        if let Some((_, path)) = entries.iter().find(|(n, _)| n.to_lowercase() == exp_lower) {
            return Some(path.clone());
        }
        let exp_loose = loose_filename_key(exp);
        if let Some((_, path)) = entries
            .iter()
            .find(|(n, _)| loose_filename_key(n) == exp_loose)
        {
            return Some(path.clone());
        }
    }

    // 3. Safe directory scan fallback: prefer matching extension, else first remaining file
    if let Some(ext) = item
        .ext
        .as_deref()
        .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|e| !e.is_empty())
        && let Some((_, path)) = entries.iter().find(|(_, p)| {
            p.extension()
                .and_then(|s| s.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case(&ext))
        })
    {
        return Some(path.clone());
    }

    entries.into_iter().next().map(|(_, p)| p)
}

// ---------------------------------------------------------------------------
// Helpers: .eaglepack ZIP security & extraction
// ---------------------------------------------------------------------------

fn validate_zip_entry_path(name: &str, is_dir: bool) -> Result<(), Error> {
    if name.is_empty() || name.contains('\0') {
        return Err(Error::EagleImport(
            "Rejected .eaglepack archive with empty or null-byte entry path".to_owned(),
        ));
    }
    if name.contains('\\') || name.starts_with('/') {
        return Err(Error::EagleImport(format!(
            "Rejected unsafe path `{name}` in .eaglepack archive"
        )));
    }
    let trimmed = if is_dir {
        name.trim_end_matches('/')
    } else {
        name
    };
    if trimmed.is_empty() {
        return Ok(());
    }
    let path = Path::new(trimmed);
    for comp in path.components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s.is_empty() || s.contains(':') {
                    return Err(Error::EagleImport(format!(
                        "Rejected unsafe path `{name}` in .eaglepack archive"
                    )));
                }
            }
            Component::CurDir
            | Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_) => {
                return Err(Error::EagleImport(format!(
                    "Rejected path traversal entry `{name}` in .eaglepack archive"
                )));
            }
        }
    }
    Ok(())
}

/// Scan the ZIP central directory directly to detect Unix symlink entries
/// (`version_made_by >> 8 == 3` and `(external_attrs >> 16) & 0o170000 == 0o120000`).
fn reject_zip_symlinks(file: &mut File) -> Result<(), Error> {
    const EOCD_SIG: [u8; 4] = *b"PK\x05\x06";
    const CD_SIG: [u8; 4] = *b"PK\x01\x02";
    const MAX_EOCD_SCAN: u64 = 65_535 + 22;

    let file_len = file.metadata()?.len();
    if file_len < 22 {
        return Err(Error::EagleImport(
            "File is too small to be a valid .eaglepack ZIP archive".to_owned(),
        ));
    }

    let scan_len = file_len.min(MAX_EOCD_SCAN) as usize;
    let scan_start = file_len - scan_len as u64;
    file.seek(SeekFrom::Start(scan_start))?;
    let mut tail = vec![0u8; scan_len];
    file.read_exact(&mut tail)?;

    // Locate EOCD record from the end.
    let eocd_pos = (0..=tail.len().saturating_sub(22))
        .rev()
        .find(|&i| tail[i..i + 4] == EOCD_SIG)
        .ok_or_else(|| {
            Error::EagleImport("Not a valid .eaglepack ZIP archive (missing EOCD)".to_owned())
        })?;

    let cd_size = u32::from_le_bytes([
        tail[eocd_pos + 12],
        tail[eocd_pos + 13],
        tail[eocd_pos + 14],
        tail[eocd_pos + 15],
    ]) as u64;
    let cd_offset = u32::from_le_bytes([
        tail[eocd_pos + 16],
        tail[eocd_pos + 17],
        tail[eocd_pos + 18],
        tail[eocd_pos + 19],
    ]) as u64;

    // For ZIP64 (0xFFFF_FFFF), skip manual CD scan and let SeekableArchive validate.
    if cd_size == u32::MAX as u64 || cd_offset == u32::MAX as u64 {
        return Ok(());
    }
    if cd_size > MAX_EAGLEPACK_METADATA_BYTES
        || cd_offset
            .checked_add(cd_size)
            .is_none_or(|end| end > file_len)
    {
        return Err(Error::EagleImport(
            "ZIP central directory bounds exceed archive size or metadata limit".to_owned(),
        ));
    }

    file.seek(SeekFrom::Start(cd_offset))?;
    let mut consumed: u64 = 0;
    let mut entries_seen: u64 = 0;
    while consumed < cd_size {
        entries_seen += 1;
        if entries_seen > MAX_EAGLEPACK_ENTRIES {
            return Err(Error::EagleImport(format!(
                "Archive declares more than {MAX_EAGLEPACK_ENTRIES} entries"
            )));
        }
        let mut header = [0u8; 46];
        if file.read_exact(&mut header).is_err() {
            break;
        }
        if header[0..4] != CD_SIG {
            break;
        }
        let version_made_by = u16::from_le_bytes([header[4], header[5]]);
        let name_len = u16::from_le_bytes([header[28], header[29]]) as u64;
        let extra_len = u16::from_le_bytes([header[30], header[31]]) as u64;
        let comment_len = u16::from_le_bytes([header[32], header[33]]) as u64;
        let ext_attrs = u32::from_le_bytes([header[38], header[39], header[40], header[41]]);

        let made_by_unix = (version_made_by >> 8) == 3;
        let unix_file_type = (ext_attrs >> 16) & 0o170000;
        if made_by_unix && unix_file_type == 0o120000 {
            return Err(Error::EagleImport(
                "Rejected .eaglepack archive containing a symlink entry".to_owned(),
            ));
        }

        let skip = name_len
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(comment_len))
            .ok_or_else(|| Error::EagleImport("ZIP central directory overflow".to_owned()))?;
        let record_len = 46u64
            .checked_add(skip)
            .ok_or_else(|| Error::EagleImport("ZIP central directory overflow".to_owned()))?;
        consumed = consumed
            .checked_add(record_len)
            .ok_or_else(|| Error::EagleImport("ZIP central directory overflow".to_owned()))?;
        if skip > 0 {
            let skip_i64 = i64::try_from(skip).map_err(|_| {
                Error::EagleImport("ZIP central directory record too large".to_owned())
            })?;
            file.seek(SeekFrom::Current(skip_i64))?;
        }
    }
    Ok(())
}

fn split_eaglepack_info_entry(entry_name: &str) -> Option<(String, String)> {
    let mut parts = entry_name.split('/');
    let first = parts.next()?;
    let (info_seg, rest_iter) = if first.eq_ignore_ascii_case("images") {
        (parts.next()?, parts)
    } else {
        (first, parts)
    };
    let item_id = info_seg.strip_suffix(".info")?;
    if item_id.is_empty() {
        return None;
    }
    let rel: Vec<&str> = rest_iter.collect();
    if rel.len() != 1 || rel[0].is_empty() {
        return None;
    }
    Some((item_id.to_owned(), rel[0].to_owned()))
}

fn select_original_entry_from_zip(
    entries: &[(usize, String)],
    item: &EagleItemMetadata,
) -> Option<(usize, String)> {
    let mut candidates: Vec<(usize, String)> = entries
        .iter()
        .filter(|(_, name)| !is_excluded_info_filename(name))
        .cloned()
        .collect();
    candidates.sort_by(|a, b| a.1.cmp(&b.1));

    if let Some(exp) = expected_filename(item) {
        if let Some(found) = candidates.iter().find(|(_, n)| n == &exp) {
            return Some(found.clone());
        }
        let exp_lower = exp.to_lowercase();
        if let Some(found) = candidates
            .iter()
            .find(|(_, n)| n.to_lowercase() == exp_lower)
        {
            return Some(found.clone());
        }
        let exp_loose = loose_filename_key(&exp);
        if let Some(found) = candidates
            .iter()
            .find(|(_, n)| loose_filename_key(n) == exp_loose)
        {
            return Some(found.clone());
        }
    }

    if let Some(ext) = item
        .ext
        .as_deref()
        .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|e| !e.is_empty())
        && let Some(found) = candidates.iter().find(|(_, n)| {
            Path::new(n)
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case(&ext))
        })
    {
        return Some(found.clone());
    }

    candidates.into_iter().next()
}

fn sanitize_single_segment(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
        || trimmed.contains(':')
    {
        return None;
    }
    Some(trimmed.to_owned())
}

fn ensure_safe_dir(dir: &Path, canon_base: &Path) -> Result<(), Error> {
    if dir.exists() {
        let sym = fs::symlink_metadata(dir)?;
        if sym.file_type().is_symlink() || !sym.is_dir() {
            return Err(Error::EagleImport(format!(
                "Refusing to extract into non-directory or symlink {}",
                dir.display()
            )));
        }
    } else {
        fs::create_dir_all(dir)?;
    }
    let canon = fs::canonicalize(dir)?;
    if !canon.starts_with(canon_base) {
        return Err(Error::EagleImport(format!(
            "Extraction directory {} escapes authorized root",
            dir.display()
        )));
    }
    Ok(())
}

fn extract_zip_entry_to_file<R: Read + Seek>(
    archive: &mut SeekableArchive<R>,
    entry_idx: usize,
    dest_path: &Path,
    total_extracted_bytes: &mut u64,
) -> Result<u64, Error> {
    let Some(mut reader) = archive
        .open_entry_index(entry_idx, MAX_EAGLEPACK_ENTRY_BYTES)
        .map_err(|err| Error::EagleImport(format!("Could not read .eaglepack entry: {err}")))?
    else {
        return Err(Error::EagleImport("Missing .eaglepack entry".to_owned()));
    };

    let parent = dest_path.parent().ok_or_else(|| {
        Error::EagleImport(format!(
            "Extraction path has no parent directory: {}",
            dest_path.display()
        ))
    })?;
    let tmp_path = parent.join(format!(".assetcraft-extract-{}.tmp", Uuid::new_v4()));
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)?;
    let mut buf = [0u8; 64 * 1024];
    let mut written: u64 = 0;

    loop {
        let n = reader.read(&mut buf).map_err(|err| {
            let _ = fs::remove_file(&tmp_path);
            Error::EagleImport(format!("Failed while extracting .eaglepack entry: {err}"))
        })?;
        if n == 0 {
            break;
        }
        written = written
            .checked_add(n as u64)
            .filter(|&w| w <= MAX_EAGLEPACK_ENTRY_BYTES)
            .ok_or_else(|| {
                let _ = fs::remove_file(&tmp_path);
                Error::EagleImport(format!(
                    "Extracted entry exceeds maximum size of {MAX_EAGLEPACK_ENTRY_BYTES} bytes"
                ))
            })?;
        *total_extracted_bytes = total_extracted_bytes
            .checked_add(n as u64)
            .filter(|&sum| sum <= MAX_EAGLEPACK_TOTAL_BYTES)
            .ok_or_else(|| {
                let _ = fs::remove_file(&tmp_path);
                Error::EagleImport(format!(
                    "Total extracted bytes exceed maximum limit of {MAX_EAGLEPACK_TOTAL_BYTES} bytes"
                ))
            })?;
        out.write_all(&buf[..n]).map_err(|err| {
            let _ = fs::remove_file(&tmp_path);
            Error::Io(err)
        })?;
    }
    out.flush().map_err(|err| {
        let _ = fs::remove_file(&tmp_path);
        Error::Io(err)
    })?;
    drop(out);
    if let Ok(sym) = fs::symlink_metadata(dest_path)
        && (sym.file_type().is_symlink() || sym.is_dir())
    {
        let _ = fs::remove_file(&tmp_path);
        return Err(Error::EagleImport(format!(
            "Refusing to overwrite non-regular path {}",
            dest_path.display()
        )));
    }
    if let Err(err) = fs::rename(&tmp_path, dest_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(Error::Io(err));
    }
    Ok(written)
}
