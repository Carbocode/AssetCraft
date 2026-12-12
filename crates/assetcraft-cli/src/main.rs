#![forbid(unsafe_code)]

mod mcp;

use assetcraft::{
    Added, Catalog, ComputeDevicePreference, DEFAULT_BACKGROUND_PDF_MAX_PAGES,
    DEFAULT_EG2_SOFT_TOKENS, EagleImportOptions, EmbeddingModality, LicenseUpdate,
    LocalSemanticEngine, OcrsEngine, PaletteExportFormat, SearchMode, SemanticEngine,
    SemanticModelProfile, SmartFolderRules, decode_external_image_rgb8, default_extensions_dir,
    discover_extensions, download_ocrs_models, download_semantic_models, extension_source_search,
    format_palette, import_from_extension_source, import_semantic_models_from_dir,
    load_extensions_state, ocrs_model_status, run_extension_action_on_catalog,
    save_extensions_state, semantic_model_status,
};
use futures_executor::block_on;
use std::collections::BTreeMap;
use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use uuid::Uuid;

const USAGE: &str = "assetcraft-cli create <catalog> <name>\n\
                     assetcraft-cli add <catalog> <file>...\n\
                     assetcraft-cli import-eagle <catalog> <source> [--extract-dir <dir>] [--skip-trashed] [--no-smart-folders]\n\
                     assetcraft-cli find <catalog> <query> [--mode hybrid|keyword|semantic] [--model standard|max] [--device auto|gpu|cpu]\n\
                     assetcraft-cli reconcile <catalog>\n\
                     assetcraft-cli index <catalog> [limit]\n\
                     assetcraft-cli ocr <catalog> [--download-models] [--force] [--asset <id>] [--limit <n>] [--max-pages <n>]\n\
                     assetcraft-cli embed <catalog> [--model standard|max] [--device auto|gpu|cpu] [--download-models] [--import-models <dir>] [--reset] [--asset <id>] [--limit <n>] [--max-tokens <70|140|280>]\n\
                     assetcraft-cli similar <catalog> <asset-id | image-path> [--model standard|max] [--device auto|gpu|cpu] [--limit <n>]\n\
                     assetcraft-cli suggest-tags <catalog> <asset-id> [--model standard|max] [--device auto|gpu|cpu] [--library-only] [--limit <n>]\n\
                     assetcraft-cli colors <catalog> <asset-id> [--format table|gpl|css|tailwind|json] [--output <file>]\n\
                     assetcraft-cli provenance <catalog> <asset-id>\n\
                     assetcraft-cli set-license <catalog> <asset-id> [--license <id>] [--author <text>] [--url <url>] [--notes <text>] [--commercial true|false|clear]\n\
                     assetcraft-cli mcp [--catalog <path>] [--allow-write] [--automation-read-root <dir>]... [--automation-write-root <dir>]...\n\
                     assetcraft-cli duplicates <catalog> [max-hamming]\n\
                     assetcraft-cli smart-folders <catalog>\n\
                     assetcraft-cli rebuild-fts <catalog>\n\
                     assetcraft-cli compact-managed <catalog>\n\
                     assetcraft-cli comment-add <catalog> <asset-id> [<relative-x> <relative-y>] <text> [--at <seconds>]\n\
                     assetcraft-cli comment-edit <catalog> <asset-id> <comment-id> <text>\n\
                     assetcraft-cli comment-move <catalog> <asset-id> <comment-id> <relative-x> <relative-y>\n\
                     assetcraft-cli comment-delete <catalog> <asset-id> <comment-id>\n\
                     assetcraft-cli comments <catalog> <asset-id>\n\
                     assetcraft-cli watch-list <catalog>\n\
                     assetcraft-cli watch-add <catalog> <folder> [--category <uuid>] [--recursive]\n\
                     assetcraft-cli watch-remove <catalog> <watch-id>\n\
                     assetcraft-cli watch-scan <catalog>\n\
                     assetcraft-cli ext-list\n\
                     assetcraft-cli ext-enable <extension-id>\n\
                     assetcraft-cli ext-disable <extension-id>\n\
                     assetcraft-cli ext-run <catalog> <extension-id>:<action-id> [--asset <uuid>]... [--output-dir <dir>] [--option <key=value>]...\n\
                     assetcraft-cli ext-search <extension-id>:<source-id> [query] [--filter <key=value>]... [--limit <n>]\n\
                     assetcraft-cli ext-import <catalog> <extension-id>:<source-id> <item-id> [--variant <id>] [--dest <dir>]";

fn text_arg(argument: &OsStr) -> Result<&str, io::Error> {
    argument
        .to_str()
        .ok_or_else(|| io::Error::other("The argument must be UTF-8"))
}

fn parse_device_arg(raw: &str) -> Result<ComputeDevicePreference, io::Error> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "auto" => Ok(ComputeDevicePreference::Auto),
        "gpu" => Ok(ComputeDevicePreference::Gpu),
        "cpu" | "cpu_only" => Ok(ComputeDevicePreference::CpuOnly),
        _ => Err(io::Error::other("expected --device auto|gpu|cpu")),
    }
}

fn parse_ext_target(raw: &str) -> Result<(&str, &str), io::Error> {
    let (ext_id, cap_id) = raw.split_once(':').ok_or_else(|| {
        io::Error::other("expected `<extension-id>:<action-or-source-id>` target")
    })?;
    if ext_id.trim().is_empty() || cap_id.trim().is_empty() {
        return Err(io::Error::other(
            "expected `<extension-id>:<action-or-source-id>` target",
        ));
    }
    Ok((ext_id.trim(), cap_id.trim()))
}

fn parse_kv_option(raw: &str) -> Result<(String, serde_json::Value), io::Error> {
    let (k, v) = raw
        .split_once('=')
        .ok_or_else(|| io::Error::other(format!("expected `key=value`, got `{raw}`")))?;
    let key = k.trim();
    if key.is_empty() {
        return Err(io::Error::other("option key must not be empty"));
    }
    let val = serde_json::from_str::<serde_json::Value>(v)
        .unwrap_or_else(|_| serde_json::Value::String(v.to_owned()));
    Ok((key.to_owned(), val))
}

struct CommentAddArgs {
    point: [f64; 2],
    body: String,
    timestamp_ms: Option<u64>,
}

fn parse_comment_add_args(rest: &[OsString]) -> Result<CommentAddArgs, Box<dyn Error>> {
    let mut timestamp_ms = None;
    let mut positional = Vec::new();
    let mut idx = 0usize;
    while idx < rest.len() {
        let arg = text_arg(&rest[idx])?;
        if arg == "--at" {
            idx += 1;
            let raw = rest
                .get(idx)
                .ok_or_else(|| io::Error::other("missing value for --at"))?;
            let seconds: f64 = text_arg(raw)?.parse()?;
            if !seconds.is_finite() || seconds < 0.0 || seconds * 1000.0 > i64::MAX as f64 {
                return Err(io::Error::other(
                    "expected a finite non-negative number of seconds for --at",
                )
                .into());
            }
            timestamp_ms = Some((seconds * 1000.0).round() as u64);
        } else {
            positional.push(arg);
        }
        idx += 1;
    }
    match positional.as_slice() {
        [x, y, body] => Ok(CommentAddArgs {
            point: [x.parse()?, y.parse()?],
            body: (*body).to_owned(),
            timestamp_ms,
        }),
        [body] if timestamp_ms.is_some() => Ok(CommentAddArgs {
            point: [0.5, 0.5],
            body: (*body).to_owned(),
            timestamp_ms,
        }),
        _ => Err(io::Error::other(
            "expected <relative-x> <relative-y> <text> [--at <seconds>] or --at <seconds> <text>",
        )
        .into()),
    }
}

async fn run(args: &[OsString]) -> Result<ExitCode, Box<dyn Error>> {
    match args {
        [flag] if flag == "--help" || flag == "-h" => println!("{USAGE}"),
        [command, path, name] if command == "create" => {
            let name = name
                .to_str()
                .ok_or_else(|| io::Error::other("The library name must be UTF-8"))?;
            let catalog = Catalog::create(Path::new(path), name).await?;
            let id = catalog.library().id;
            let name = catalog.library().name.clone();
            catalog.close().await?;
            println!("created\t{id}\t{name:?}");
        }
        [command, path, files @ ..] if command == "add" && !files.is_empty() => {
            let files: Vec<PathBuf> = files.iter().map(PathBuf::from).collect();
            let mut catalog = Catalog::open(Path::new(path)).await?;
            let added = catalog
                .add_to_category_tracking_originals(&files, None)
                .await;
            let closed = catalog.close().await;
            let (outcomes, originals) = added?;
            closed?;
            for warning in originals.into_warnings() {
                eprintln!("assetcraft: {warning}");
            }
            let mut rejected = false;
            for outcome in outcomes {
                match outcome {
                    Added::Imported(asset) => {
                        println!("added\t{}\t{:?}", asset.id, asset.path);
                    }
                    Added::Existing(asset) => {
                        println!("existing\t{}\t{:?}", asset.id, asset.path);
                    }
                    Added::Rejected { path, error } => {
                        rejected = true;
                        eprintln!("{path:?}: {error}");
                    }
                }
            }
            if rejected {
                return Ok(ExitCode::FAILURE);
            }
        }
        [command, path, source, rest @ ..] if command == "import-eagle" => {
            let mut options = EagleImportOptions::default();
            let mut idx = 0usize;
            while idx < rest.len() {
                match text_arg(&rest[idx])? {
                    "--extract-dir" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --extract-dir"))?;
                        options.extract_dir = Some(PathBuf::from(raw));
                    }
                    "--skip-trashed" => {
                        options.skip_trashed = true;
                    }
                    "--no-smart-folders" => {
                        options.skip_smart_folders = true;
                    }
                    other => {
                        return Err(io::Error::other(format!(
                            "unknown import-eagle flag: {other}"
                        ))
                        .into());
                    }
                }
                idx += 1;
            }
            let mut catalog = Catalog::open(Path::new(path)).await?;
            let imported = catalog.import_eagle(Path::new(source), &options).await;
            let closed = catalog.close().await;
            let report = imported?;
            closed?;
            for warning in &report.warnings {
                eprintln!("assetcraft: warning: {warning}");
            }
            for rejected in &report.rejected {
                eprintln!(
                    "assetcraft: rejected {:?}: {}",
                    rejected.path, rejected.reason
                );
            }
            println!(
                "imported_eagle\timported\t{}\tskipped_existing\t{}\ttrashed\t{}\tcategories\t{}\tsmart_folders\t{}\tcomments\t{}\twarnings\t{}\trejected\t{}",
                report.imported,
                report.skipped_existing,
                report.trashed,
                report.categories_created,
                report.smart_folders_created,
                report.comments_imported,
                report.warnings.len(),
                report.rejected.len(),
            );
        }
        [command, path] if command == "compact-managed" => {
            let mut catalog = Catalog::open(Path::new(path)).await?;
            let compacted = catalog.compact_managed().await;
            let closed = catalog.close().await;
            let compacted = compacted?;
            closed?;
            for warning in compacted.warnings {
                eprintln!("assetcraft: {warning}");
            }
            println!(
                "compacted\t{}\t{}",
                compacted.removed_copies, compacted.removed_bytes
            );
        }
        [command, path, query, rest @ ..] if command == "find" => {
            let query = query
                .to_str()
                .ok_or_else(|| io::Error::other("The search query must be UTF-8"))?;
            let mut mode = SearchMode::Keyword;
            let mut profile = SemanticModelProfile::CompactSiglip2;
            let mut device = ComputeDevicePreference::Auto;
            let mut idx = 0usize;
            while idx < rest.len() {
                match text_arg(&rest[idx])? {
                    "--mode" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --mode"))?;
                        mode = SearchMode::from_cli_name(text_arg(raw)?).ok_or_else(|| {
                            io::Error::other("expected --mode hybrid|keyword|semantic")
                        })?;
                    }
                    "--model" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --model"))?;
                        profile = SemanticModelProfile::from_cli_name(text_arg(raw)?)
                            .ok_or_else(|| io::Error::other("expected --model standard|max"))?;
                    }
                    "--device" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --device"))?;
                        device = parse_device_arg(text_arg(raw)?)?;
                    }
                    other => {
                        return Err(io::Error::other(format!("unknown find flag: {other}")).into());
                    }
                }
                idx += 1;
            }
            let assets = if mode == SearchMode::Keyword {
                Catalog::find_at(Path::new(path), query).await?
            } else {
                let engine = LocalSemanticEngine::open_default(profile, device)?;
                let query_vec = engine.embed_text_query(query)?;
                let mut catalog = Catalog::open_read_only(Path::new(path)).await?;
                let rules = SmartFolderRules {
                    query: query.to_owned(),
                    ..SmartFolderRules::default()
                };
                let rows = catalog
                    .find_hybrid_with_thresholds(
                        &rules,
                        mode,
                        Some(&query_vec),
                        Some(engine.model_id()),
                        engine.similarity_thresholds(),
                    )
                    .await;
                let closed = catalog.close().await;
                let rows = rows?;
                closed?;
                rows.into_iter().map(|(asset, _)| asset).collect()
            };
            for asset in assets {
                let availability = if asset.path.is_file() {
                    "available"
                } else {
                    "unavailable"
                };
                println!(
                    "{}\t{}\t{}\t{:?}\t{:?}",
                    asset.id,
                    asset.format.as_str(),
                    availability,
                    asset.display_name,
                    asset.path
                );
            }
        }
        [command, path] if command == "reconcile" => {
            let mut catalog = Catalog::open(Path::new(path)).await?;
            let report = catalog.reconcile_library().await;
            let closed = catalog.close().await;
            let report = report?;
            closed?;
            println!(
                "reconciled\t{}\tstale_metadata\t{}\tstale_ocr\t{}\tstale_semantic\t{}",
                report.checked, report.stale_metadata, report.stale_ocr, report.stale_semantic
            );
        }
        [command, path] if command == "index" => {
            let mut catalog = Catalog::open(Path::new(path)).await?;
            let _ = catalog.reconcile_library().await?;
            let indexed = catalog.index_unindexed(usize::MAX).await;
            let remaining = catalog.unindexed_count().await;
            let closed = catalog.close().await;
            let indexed = indexed?;
            let remaining = remaining?;
            closed?;
            println!("indexed\t{indexed}\tremaining\t{remaining}");
        }
        [command, path, limit] if command == "index" => {
            let limit: usize = text_arg(limit)?.parse()?;
            let mut catalog = Catalog::open(Path::new(path)).await?;
            let _ = catalog.reconcile_library().await?;
            let indexed = catalog.index_unindexed(limit).await;
            let remaining = catalog.unindexed_count().await;
            let closed = catalog.close().await;
            let indexed = indexed?;
            let remaining = remaining?;
            closed?;
            println!("indexed\t{indexed}\tremaining\t{remaining}");
        }
        [command, path, rest @ ..] if command == "ocr" => {
            let mut download_models = false;
            let mut force = false;
            let mut asset_id: Option<Uuid> = None;
            let mut limit = usize::MAX;
            let mut max_pages = DEFAULT_BACKGROUND_PDF_MAX_PAGES;
            let mut idx = 0usize;
            while idx < rest.len() {
                match text_arg(&rest[idx])? {
                    "--download-models" => download_models = true,
                    "--force" => force = true,
                    "--asset" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --asset"))?;
                        asset_id = Some(Uuid::parse_str(text_arg(raw)?)?);
                    }
                    "--limit" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --limit"))?;
                        limit = text_arg(raw)?.parse()?;
                    }
                    "--max-pages" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --max-pages"))?;
                        max_pages = text_arg(raw)?.parse()?;
                    }
                    other => {
                        return Err(io::Error::other(format!("unknown ocr flag: {other}")).into());
                    }
                }
                idx += 1;
            }
            if max_pages == 0 {
                return Err(io::Error::other("--max-pages must be at least 1").into());
            }

            if !ocrs_model_status().installed {
                if download_models {
                    eprintln!("Downloading OCR models (~12 MB)...");
                    download_ocrs_models(|_| true)?;
                } else {
                    return Err(io::Error::other(
                        "OCR models are not installed. Re-run with --download-models to download them (~12 MB).",
                    )
                    .into());
                }
            }
            let engine = OcrsEngine::load_default()?;
            let mut catalog = Catalog::open(Path::new(path)).await?;
            if let Some(id) = asset_id {
                let text = catalog.ocr_asset(id, &engine, max_pages, force).await;
                let closed = catalog.close().await;
                let text = text?;
                closed?;
                println!("{text}");
            } else {
                let _ = catalog.reconcile_library().await?;
                let report = catalog
                    .ocr_batch_report(&engine, limit, max_pages, force)
                    .await;
                let remaining = catalog.ocr_pending_count().await;
                let closed = catalog.close().await;
                let report = report?;
                let processed = report.processed_or_error()?;
                let remaining = remaining?;
                closed?;
                println!("ocr\t{processed}\tremaining\t{remaining}");
                if let Some(first) = report.first_skip {
                    eprintln!(
                        "Skipped {} assets. First skipped asset: {first}",
                        report.skipped
                    );
                }
                if force && remaining > 0 {
                    eprintln!(
                        "Note: {remaining} assets still need OCR refresh; re-run without --force to continue."
                    );
                }
            }
        }
        [command, path, rest @ ..] if command == "embed" => {
            let mut profile = SemanticModelProfile::CompactSiglip2;
            let mut device = ComputeDevicePreference::Auto;
            let mut download_models = false;
            let mut import_dir: Option<PathBuf> = None;
            let mut reset = false;
            let mut asset_id: Option<Uuid> = None;
            let mut limit = usize::MAX;
            let mut max_tokens = DEFAULT_EG2_SOFT_TOKENS;
            let mut idx = 0usize;
            while idx < rest.len() {
                match text_arg(&rest[idx])? {
                    "--model" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --model"))?;
                        profile = SemanticModelProfile::from_cli_name(text_arg(raw)?)
                            .ok_or_else(|| io::Error::other("expected --model standard|max"))?;
                    }
                    "--device" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --device"))?;
                        device = parse_device_arg(text_arg(raw)?)?;
                    }
                    "--download-models" => download_models = true,
                    "--import-models" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --import-models"))?;
                        import_dir = Some(PathBuf::from(raw));
                    }
                    "--reset" => reset = true,
                    "--asset" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --asset"))?;
                        asset_id = Some(Uuid::parse_str(text_arg(raw)?)?);
                    }
                    "--limit" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --limit"))?;
                        limit = text_arg(raw)?.parse()?;
                    }
                    "--max-tokens" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --max-tokens"))?;
                        max_tokens = text_arg(raw)?.parse()?;
                    }
                    other => {
                        return Err(io::Error::other(format!("unknown embed flag: {other}")).into());
                    }
                }
                idx += 1;
            }

            if reset && asset_id.is_some() {
                return Err(io::Error::other(
                    "--reset cannot be combined with --asset; omit --asset to reset the library embeddings for this model",
                )
                .into());
            }

            if let Some(src_dir) = import_dir {
                import_semantic_models_from_dir(profile, &src_dir)?;
            } else if !semantic_model_status(profile).installed {
                if download_models {
                    let status = semantic_model_status(profile);
                    let mb = status.total_download_bytes / (1024 * 1024);
                    eprintln!(
                        "Downloading {} semantic models (~{mb} MB)...",
                        profile.display_name()
                    );
                    download_semantic_models(profile, |_| true)?;
                } else {
                    let status = semantic_model_status(profile);
                    let mb = status.total_download_bytes / (1024 * 1024);
                    return Err(io::Error::other(format!(
                        "{} models are not installed (~{mb} MB). Re-run with --download-models or --import-models <dir>.",
                        profile.display_name()
                    ))
                    .into());
                }
            }

            let engine = LocalSemanticEngine::open_default(profile, device)?
                .with_eg2_max_soft_tokens(max_tokens);
            let mut catalog = Catalog::open(Path::new(path)).await?;
            if let Some(id) = asset_id {
                let report = catalog.embed_asset(id, &engine).await;
                let closed = catalog.close().await;
                let report = report?;
                closed?;
                println!(
                    "embedded\t{}\tvisual\t{}\ttext\t{}\treused\t{}",
                    engine.model_id(),
                    report.visual_embedded,
                    report.text_embedded,
                    report.reused_by_hash
                );
            } else {
                let _ = catalog.reconcile_library().await?;
                if reset {
                    catalog.reset_semantic(Some(engine.model_id())).await?;
                }
                let processed = catalog.embed_unindexed(&engine, limit).await;
                let remaining = catalog.semantic_pending_count(engine.model_id()).await;
                let closed = catalog.close().await;
                let processed = processed?;
                let remaining = remaining?;
                closed?;
                println!(
                    "embedded\t{}\tprocessed\t{processed}\tremaining\t{remaining}",
                    engine.model_id()
                );
            }
        }
        [command, path, target, rest @ ..] if command == "similar" => {
            let mut profile = SemanticModelProfile::CompactSiglip2;
            let mut device = ComputeDevicePreference::Auto;
            let mut limit = 20usize;
            let mut idx = 0usize;
            while idx < rest.len() {
                match text_arg(&rest[idx])? {
                    "--model" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --model"))?;
                        profile = SemanticModelProfile::from_cli_name(text_arg(raw)?)
                            .ok_or_else(|| io::Error::other("expected --model standard|max"))?;
                    }
                    "--device" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --device"))?;
                        device = parse_device_arg(text_arg(raw)?)?;
                    }
                    "--limit" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --limit"))?;
                        limit = text_arg(raw)?.parse()?;
                    }
                    other => {
                        return Err(
                            io::Error::other(format!("unknown similar flag: {other}")).into()
                        );
                    }
                }
                idx += 1;
            }
            let target_str = text_arg(target)?;
            let mut catalog = Catalog::open(Path::new(path)).await?;
            let matches = if let Ok(asset_id) = Uuid::parse_str(target_str) {
                catalog
                    .find_similar_assets(asset_id, profile.model_id(), limit)
                    .await
            } else {
                let engine = LocalSemanticEngine::open_default(profile, device)?;
                let (rgb, w, h) = decode_external_image_rgb8(Path::new(target))?;
                let vec = engine.embed_rgb8(&rgb, w, h)?;
                catalog
                    .find_similar_to_vector(
                        &vec,
                        engine.model_id(),
                        Some(EmbeddingModality::Visual),
                        0.0,
                        limit,
                    )
                    .await
            };
            let closed = catalog.close().await;
            let matches = matches?;
            closed?;
            for m in matches {
                println!(
                    "{}\t{:.4}\t{:?}\t{:?}",
                    m.asset.id, m.score, m.asset.display_name, m.asset.path
                );
            }
        }
        [command, path, asset, rest @ ..] if command == "suggest-tags" => {
            let asset_id = Uuid::parse_str(text_arg(asset)?)?;
            let mut profile = SemanticModelProfile::CompactSiglip2;
            let mut device = ComputeDevicePreference::Auto;
            let mut include_builtin = true;
            let mut limit = 8usize;
            let mut idx = 0usize;
            while idx < rest.len() {
                match text_arg(&rest[idx])? {
                    "--model" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --model"))?;
                        profile = SemanticModelProfile::from_cli_name(text_arg(raw)?)
                            .ok_or_else(|| io::Error::other("expected --model standard|max"))?;
                    }
                    "--device" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --device"))?;
                        device = parse_device_arg(text_arg(raw)?)?;
                    }
                    "--library-only" => include_builtin = false,
                    "--limit" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --limit"))?;
                        limit = text_arg(raw)?.parse()?;
                    }
                    other => {
                        return Err(io::Error::other(format!(
                            "unknown suggest-tags flag: {other}"
                        ))
                        .into());
                    }
                }
                idx += 1;
            }
            let engine = LocalSemanticEngine::open_default(profile, device)?;
            let mut catalog = Catalog::open(Path::new(path)).await?;
            let suggestions = catalog
                .suggest_tags_for_asset(asset_id, &engine, include_builtin, limit)
                .await;
            let closed = catalog.close().await;
            let suggestions = suggestions?;
            closed?;
            for s in suggestions {
                let source = if s.is_library_tag {
                    "library"
                } else {
                    "builtin"
                };
                println!("{}\t{:.4}\t{source}", s.tag, s.score);
            }
        }
        [command, path, asset, rest @ ..] if command == "colors" => {
            let asset_id = Uuid::parse_str(text_arg(asset)?)?;
            let mut export_format: Option<PaletteExportFormat> = None;
            let mut output_path: Option<PathBuf> = None;
            let mut idx = 0usize;
            while idx < rest.len() {
                match text_arg(&rest[idx])? {
                    "--format" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --format"))?;
                        let val = text_arg(raw)?;
                        if val.eq_ignore_ascii_case("table") {
                            export_format = None;
                        } else {
                            export_format =
                                Some(PaletteExportFormat::from_cli_name(val).ok_or_else(|| {
                                    io::Error::other(
                                        "expected --format table|gpl|css|tailwind|json",
                                    )
                                })?);
                        }
                    }
                    "--output" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --output"))?;
                        output_path = Some(PathBuf::from(raw));
                    }
                    other => {
                        return Err(
                            io::Error::other(format!("unknown colors flag: {other}")).into()
                        );
                    }
                }
                idx += 1;
            }
            let mut catalog = Catalog::open_read_only(Path::new(path)).await?;
            let found = catalog.asset(asset_id).await;
            let asset = match found {
                Ok(Some((asset, _))) => asset,
                Ok(None) => {
                    let _ = catalog.close().await;
                    return Err(io::Error::other(format!("asset not found: {asset_id}")).into());
                }
                Err(err) => {
                    let _ = catalog.close().await;
                    return Err(err.into());
                }
            };
            let asset_name = asset.display_name;
            let colors = catalog.asset_colors(asset_id).await;
            let closed = catalog.close().await;
            let colors = colors?;
            closed?;
            let rendered = match export_format {
                Some(fmt) => format_palette(fmt, &asset_name, &colors),
                None => {
                    let mut lines = String::new();
                    for color in colors {
                        lines.push_str(&format!("{}\t{:.4}\n", color.hex, color.weight));
                    }
                    lines
                }
            };
            if let Some(dest) = output_path {
                craft::atomic::atomic_write(&dest, rendered.as_bytes())?;
                println!("exported\t{}", dest.display());
            } else if export_format.is_some() {
                println!("{rendered}");
            } else {
                print!("{rendered}");
            }
        }
        [command, path] | [command, path, _] if command == "duplicates" => {
            let max_hamming: u32 = match args.get(2) {
                Some(raw) => text_arg(raw)?.parse()?,
                None => 6,
            };
            let mut catalog = Catalog::open(Path::new(path)).await?;
            let groups = catalog.find_duplicates(max_hamming).await;
            let closed = catalog.close().await;
            let groups = groups?;
            closed?;
            for (idx, group) in groups.iter().enumerate() {
                let kind = match group.kind {
                    assetcraft::DuplicateKind::ExactSha256 => "exact".to_owned(),
                    assetcraft::DuplicateKind::VisualPerceptual { max_distance } => {
                        format!("visual:{max_distance}")
                    }
                };
                for asset in &group.assets {
                    println!(
                        "group-{idx}\t{kind}\t{}\t{:?}",
                        asset.id, asset.display_name
                    );
                }
            }
        }
        [command, path] if command == "smart-folders" => {
            let mut catalog = Catalog::open(Path::new(path)).await?;
            let folders = catalog.smart_folders().await;
            let closed = catalog.close().await;
            let folders = folders?;
            closed?;
            for folder in folders {
                println!("{}\t{:?}", folder.id, folder.name);
            }
        }
        [command, path] if command == "rebuild-fts" => {
            let mut catalog = Catalog::open(Path::new(path)).await?;
            let rebuilt = catalog.rebuild_fts_index().await;
            let closed = catalog.close().await;
            rebuilt?;
            closed?;
            println!("rebuilt");
        }
        [command, path, asset, rest @ ..] if command == "comment-add" => {
            let asset = Uuid::parse_str(text_arg(asset)?)?;
            let parsed = parse_comment_add_args(rest)?;
            let mut catalog = Catalog::open(Path::new(path)).await?;
            let added = catalog
                .add_comment_with_timestamp(asset, parsed.point, &parsed.body, parsed.timestamp_ms)
                .await;
            let closed = catalog.close().await;
            let comment = added?;
            closed?;
            if let Some(ts) = comment.formatted_timestamp() {
                println!("added\t{}\t{ts}", comment.id);
            } else {
                println!("added\t{}", comment.id);
            }
        }
        [command, path, asset, id, body] if command == "comment-edit" => {
            let asset = Uuid::parse_str(text_arg(asset)?)?;
            let id = text_arg(id)?.parse()?;
            let body = text_arg(body)?;
            let mut catalog = Catalog::open(Path::new(path)).await?;
            let edited = catalog.edit_point_comment(asset, id, body).await;
            let closed = catalog.close().await;
            edited?;
            closed?;
            println!("edited\t{id}");
        }
        [command, path, asset, id, x, y] if command == "comment-move" => {
            let asset = Uuid::parse_str(text_arg(asset)?)?;
            let id = text_arg(id)?.parse()?;
            let point = [text_arg(x)?.parse()?, text_arg(y)?.parse()?];
            let mut catalog = Catalog::open(Path::new(path)).await?;
            let moved = catalog.move_point_comment(asset, id, point).await;
            let closed = catalog.close().await;
            moved?;
            closed?;
            println!("moved\t{id}");
        }
        [command, path, asset, id] if command == "comment-delete" => {
            let asset = Uuid::parse_str(text_arg(asset)?)?;
            let id = text_arg(id)?.parse()?;
            let mut catalog = Catalog::open(Path::new(path)).await?;
            let deleted = catalog.delete_point_comment(asset, id).await;
            let closed = catalog.close().await;
            deleted?;
            closed?;
            println!("deleted\t{id}");
        }
        [command, path, asset] if command == "provenance" => {
            let asset_id = Uuid::parse_str(text_arg(asset)?)?;
            let mut catalog = Catalog::open_read_only(Path::new(path)).await?;
            let exists = catalog.asset(asset_id).await;
            let prov = if exists.as_ref().is_ok_and(Option::is_some) {
                catalog.asset_provenance(asset_id).await
            } else {
                Ok(None)
            };
            let lic = if exists.as_ref().is_ok_and(Option::is_some) {
                catalog.asset_license(asset_id).await
            } else {
                Ok(assetcraft::AssetLicense::default())
            };
            let closed = catalog.close().await;
            let exists = exists?;
            let prov = prov?;
            let lic = lic?;
            closed?;
            if exists.is_none() {
                return Err(io::Error::other(format!("Asset `{asset_id}` not found")).into());
            }
            let payload = serde_json::json!({
                "asset_id": asset_id.to_string(),
                "provenance": prov,
                "license": if lic.is_empty() { serde_json::Value::Null } else { serde_json::to_value(&lic)? },
            });
            println!("{}", serde_json::to_string_pretty(&payload)?);
        }
        [command, path, asset, rest @ ..] if command == "set-license" => {
            let asset_id = Uuid::parse_str(text_arg(asset)?)?;
            let mut update = LicenseUpdate::default();
            let mut idx = 0usize;
            while idx < rest.len() {
                match text_arg(&rest[idx])? {
                    "--license" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --license"))?;
                        update.license_id = Some(text_arg(raw)?.to_owned());
                    }
                    "--author" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --author"))?;
                        update.author_credit = Some(text_arg(raw)?.to_owned());
                    }
                    "--url" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --url"))?;
                        update.license_url = Some(text_arg(raw)?.to_owned());
                    }
                    "--notes" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --notes"))?;
                        update.rights_notes = Some(text_arg(raw)?.to_owned());
                    }
                    "--commercial" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --commercial"))?;
                        let val = match text_arg(raw)?.trim().to_ascii_lowercase().as_str() {
                            "true" | "yes" | "1" => Some(true),
                            "false" | "no" | "0" => Some(false),
                            "clear" | "unspecified" | "none" => None,
                            _ => {
                                return Err(io::Error::other(
                                    "expected --commercial true|false|clear",
                                )
                                .into());
                            }
                        };
                        update.commercial_use = Some(val);
                    }
                    other => {
                        return Err(
                            io::Error::other(format!("unknown set-license flag: {other}")).into(),
                        );
                    }
                }
                idx += 1;
            }
            if update.is_empty() {
                return Err(io::Error::other(
                    "provide at least one of --license, --author, --url, --notes, or --commercial",
                )
                .into());
            }
            let mut catalog = Catalog::open(Path::new(path)).await?;
            let saved = catalog.update_asset_license(asset_id, &update).await;
            let closed = catalog.close().await;
            let saved = saved?;
            closed?;
            let payload = serde_json::json!({
                "asset_id": asset_id.to_string(),
                "license": saved,
            });
            println!("{}", serde_json::to_string_pretty(&payload)?);
        }
        [command, path, asset] if command == "comments" => {
            let asset = Uuid::parse_str(text_arg(asset)?)?;
            let comments = Catalog::point_comments_at(Path::new(path), asset).await?;
            for comment in comments {
                if let Some(ts) = comment.formatted_timestamp() {
                    println!(
                        "{}\t{}\t{}\t{}\t{:?}",
                        comment.id, comment.point[0], comment.point[1], ts, comment.body
                    );
                } else {
                    println!(
                        "{}\t{}\t{}\t{:?}",
                        comment.id, comment.point[0], comment.point[1], comment.body
                    );
                }
            }
        }
        [command, path] if command == "watch-list" => {
            let mut catalog = Catalog::open_read_only(Path::new(path)).await?;
            let watches = catalog.list_watch_folders().await;
            let closed = catalog.close().await;
            let watches = watches?;
            closed?;
            for watch in watches {
                let category = watch
                    .category_id
                    .map_or_else(|| "-".to_owned(), |id| id.to_string());
                let last_scan = watch
                    .last_scan_unix_ms
                    .map_or_else(|| "-".to_owned(), |ts| ts.to_string());
                println!(
                    "{}\t{:?}\t{}\t{}\t{}\t{}",
                    watch.id,
                    watch.folder_path,
                    category,
                    watch.recursive,
                    watch.enabled,
                    last_scan
                );
            }
        }
        [command, path, folder, rest @ ..] if command == "watch-add" => {
            let mut category_id: Option<Uuid> = None;
            let mut recursive = false;
            let mut idx = 0usize;
            while idx < rest.len() {
                match text_arg(&rest[idx])? {
                    "--category" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --category"))?;
                        category_id = Some(Uuid::parse_str(text_arg(raw)?)?);
                    }
                    "--recursive" => {
                        recursive = true;
                    }
                    other => {
                        return Err(
                            io::Error::other(format!("unknown watch-add flag: {other}")).into()
                        );
                    }
                }
                idx += 1;
            }
            let mut catalog = Catalog::open(Path::new(path)).await?;
            let added = catalog
                .add_watch_folder(Path::new(folder), category_id, recursive)
                .await;
            let closed = catalog.close().await;
            let watch = added?;
            closed?;
            println!(
                "watch-added\t{}\t{:?}\t{}",
                watch.id, watch.folder_path, watch.recursive
            );
        }
        [command, path, watch_id] if command == "watch-remove" => {
            let watch_id = Uuid::parse_str(text_arg(watch_id)?)?;
            let mut catalog = Catalog::open(Path::new(path)).await?;
            let removed = catalog.remove_watch_folder(watch_id).await;
            let closed = catalog.close().await;
            let removed = removed?;
            closed?;
            if !removed {
                return Err(
                    io::Error::other(format!("watch folder `{watch_id}` not found")).into(),
                );
            }
            println!("watch-removed\t{watch_id}");
        }
        [command, path] if command == "watch-scan" => {
            let mut catalog = Catalog::open(Path::new(path)).await?;
            let summaries = catalog.scan_enabled_watch_folders().await;
            let closed = catalog.close().await;
            let summaries = summaries?;
            closed?;
            for summary in summaries {
                for err in &summary.errors {
                    eprintln!("assetcraft: {err}");
                }
                println!(
                    "watch-scanned\t{}\t{:?}\tdiscovered={}\timported={}\tskipped={}\tindexed={}",
                    summary.watch_id,
                    summary.folder_path,
                    summary.discovered,
                    summary.imported,
                    summary.skipped,
                    summary.indexed
                );
            }
        }
        [command] if command == "ext-list" => {
            let root = default_extensions_dir()
                .ok_or_else(|| io::Error::other("Could not determine extensions directory"))?;
            let registry = discover_extensions(&root);
            println!("extensions-dir\t{}", registry.root_dir.display());
            for ext in &registry.extensions {
                let status = if ext.enabled { "enabled" } else { "disabled" };
                let perms: Vec<&str> = ext
                    .manifest
                    .permissions
                    .iter()
                    .map(|p| p.as_str())
                    .collect();
                let actions: Vec<&str> =
                    ext.manifest.actions.iter().map(|a| a.id.as_str()).collect();
                let sources: Vec<&str> =
                    ext.manifest.sources.iter().map(|s| s.id.as_str()).collect();
                println!(
                    "extension\t{}\t{}\t{}\t{}\tperms={}\tactions={}\tsources={}",
                    ext.manifest.id,
                    ext.manifest.version,
                    status,
                    ext.manifest.name,
                    perms.join(","),
                    actions.join(","),
                    sources.join(",")
                );
            }
            for err in &registry.errors {
                eprintln!(
                    "assetcraft: invalid extension at {}: {}",
                    err.dir.display(),
                    err.message
                );
            }
        }
        [command, ext_id] if command == "ext-enable" || command == "ext-disable" => {
            let ext_id = text_arg(ext_id)?;
            let enable = command == "ext-enable";
            let root = default_extensions_dir()
                .ok_or_else(|| io::Error::other("Could not determine extensions directory"))?;
            let registry = discover_extensions(&root);
            let ext = registry
                .find(ext_id)
                .ok_or_else(|| io::Error::other(format!("Extension `{ext_id}` not found")))?;
            let mut state = load_extensions_state(&root)?;
            state.set_enabled_for(ext_id, &ext.fingerprint, enable);
            save_extensions_state(&root, &state)?;
            println!(
                "extension-{}\t{ext_id}",
                if enable { "enabled" } else { "disabled" }
            );
        }
        [command, path, target, rest @ ..] if command == "ext-run" => {
            let (ext_id, action_id) = parse_ext_target(text_arg(target)?)?;
            let mut asset_ids = Vec::new();
            let mut output_dir: Option<PathBuf> = None;
            let mut options = BTreeMap::new();
            let mut idx = 0usize;
            while idx < rest.len() {
                match text_arg(&rest[idx])? {
                    "--asset" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --asset"))?;
                        asset_ids.push(Uuid::parse_str(text_arg(raw)?)?);
                    }
                    "--output-dir" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --output-dir"))?;
                        output_dir = Some(PathBuf::from(raw));
                    }
                    "--option" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --option"))?;
                        let (k, v) = parse_kv_option(text_arg(raw)?)?;
                        options.insert(k, v);
                    }
                    other => {
                        return Err(
                            io::Error::other(format!("unknown ext-run flag: {other}")).into()
                        );
                    }
                }
                idx += 1;
            }
            let root = default_extensions_dir()
                .ok_or_else(|| io::Error::other("Could not determine extensions directory"))?;
            let registry = discover_extensions(&root);
            let ext = registry
                .find(ext_id)
                .ok_or_else(|| io::Error::other(format!("Extension `{ext_id}` not found")))?;
            let mut catalog = Catalog::open(Path::new(path)).await?;
            let cancel = Arc::new(AtomicBool::new(false));
            let outcome = run_extension_action_on_catalog(
                &mut catalog,
                ext,
                action_id,
                &asset_ids,
                options,
                output_dir.as_deref(),
                None,
                None,
                cancel,
                &mut |_| {},
            )
            .await;
            let closed = catalog.close().await;
            let report = outcome?;
            closed?;
            for rejected in &report.rejected_files {
                eprintln!("assetcraft: rejected file: {rejected}");
            }
            println!(
                "ext-ran\t{ext_id}:{action_id}\timported={}\trejected={}\tmessage={}",
                report.imported_asset_ids.len(),
                report.rejected_files.len(),
                report.message
            );
            for id in &report.imported_asset_ids {
                println!("imported\t{id}");
            }
        }
        [command, target, rest @ ..] if command == "ext-search" => {
            let (ext_id, source_id) = parse_ext_target(text_arg(target)?)?;
            let mut query = String::new();
            let mut filters = BTreeMap::new();
            let mut limit = 20usize;
            let mut idx = 0usize;
            while idx < rest.len() {
                match text_arg(&rest[idx])? {
                    "--filter" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --filter"))?;
                        let (k, v) = parse_kv_option(text_arg(raw)?)?;
                        filters.insert(k, v);
                    }
                    "--limit" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --limit"))?;
                        limit = text_arg(raw)?.parse()?;
                    }
                    arg if !arg.starts_with("--") && query.is_empty() => {
                        query = arg.to_owned();
                    }
                    other => {
                        return Err(
                            io::Error::other(format!("unknown ext-search flag: {other}")).into(),
                        );
                    }
                }
                idx += 1;
            }
            let root = default_extensions_dir()
                .ok_or_else(|| io::Error::other("Could not determine extensions directory"))?;
            let registry = discover_extensions(&root);
            let ext = registry
                .find(ext_id)
                .ok_or_else(|| io::Error::other(format!("Extension `{ext_id}` not found")))?;
            let result = extension_source_search(ext, source_id, &query, filters, None, limit)?;
            for item in &result.items {
                let variants: Vec<&str> = item.variants.iter().map(|v| v.id.as_str()).collect();
                println!(
                    "source-item\t{}\t{}\tlicense={}\tvariants={}",
                    item.id,
                    item.title,
                    item.license.as_deref().unwrap_or("-"),
                    variants.join(",")
                );
            }
        }
        [command, path, target, item_id, rest @ ..] if command == "ext-import" => {
            let (ext_id, source_id) = parse_ext_target(text_arg(target)?)?;
            let item_id = text_arg(item_id)?;
            let mut variant: Option<String> = None;
            let mut dest: Option<PathBuf> = None;
            let mut idx = 0usize;
            while idx < rest.len() {
                match text_arg(&rest[idx])? {
                    "--variant" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --variant"))?;
                        variant = Some(text_arg(raw)?.to_owned());
                    }
                    "--dest" => {
                        idx += 1;
                        let raw = rest
                            .get(idx)
                            .ok_or_else(|| io::Error::other("missing value for --dest"))?;
                        dest = Some(PathBuf::from(raw));
                    }
                    other => {
                        return Err(
                            io::Error::other(format!("unknown ext-import flag: {other}")).into(),
                        );
                    }
                }
                idx += 1;
            }
            let root = default_extensions_dir()
                .ok_or_else(|| io::Error::other("Could not determine extensions directory"))?;
            let registry = discover_extensions(&root);
            let ext = registry
                .find(ext_id)
                .ok_or_else(|| io::Error::other(format!("Extension `{ext_id}` not found")))?;
            let mut catalog = Catalog::open(Path::new(path)).await?;
            let cancel = Arc::new(AtomicBool::new(false));
            let outcome = import_from_extension_source(
                &mut catalog,
                ext,
                source_id,
                item_id,
                variant.as_deref(),
                dest.as_deref(),
                cancel,
                &mut |_| {},
            )
            .await;
            let closed = catalog.close().await;
            let report = outcome?;
            closed?;
            for rejected in &report.rejected_files {
                eprintln!("assetcraft: rejected file: {rejected}");
            }
            println!(
                "ext-imported\t{ext_id}:{source_id}\t{item_id}\timported={}\trejected={}\tmessage={}",
                report.imported_asset_ids.len(),
                report.rejected_files.len(),
                report.message
            );
            for id in &report.imported_asset_ids {
                println!("imported\t{id}");
            }
        }
        _ => {
            eprintln!("Usage:\n{USAGE}");
            return Ok(ExitCode::from(2));
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    if let Some(code) = craft::dwg::serve_if_asked() {
        std::process::exit(code);
    }
    craft::dwg::use_own_worker();
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let Some((first, rest)) = args.split_first()
        && first == "mcp"
    {
        return match mcp::parse_mcp_args(rest).and_then(mcp::serve_stdio) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("assetcraft: {error}");
                ExitCode::FAILURE
            }
        };
    }
    match block_on(run(&args)) {
        Ok(status) => status,
        Err(error) => {
            eprintln!("assetcraft: {error}");
            ExitCode::FAILURE
        }
    }
}
