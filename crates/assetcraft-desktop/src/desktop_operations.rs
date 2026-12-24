use super::*;
use assetcraft::SemanticEngine;

impl Operation {
    pub(super) fn file_manager_operation(&self) -> bool {
        match self {
            Self::ReadDirectory(..)
            | Self::RefreshDirectory(_)
            | Self::ReadTrash
            | Self::MoveInto(..)
            | Self::OpenFile(_)
            | Self::InspectFile(..)
            | Self::PrepareManagedPreview(_, true)
            | Self::EditDisk(..)
            | Self::BatchDiskEdit(..)
            | Self::ExportLibraryAssetsToFolder { .. }
            | Self::SaveClipboardImageToFolder { .. }
            | Self::RunFileHistory { .. } => true,
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            Self::EmptySystemTrash | Self::RestoreTrash(_) => true,
            _ => false,
        }
    }

    pub(super) fn record_file_job(&self) -> bool {
        match self {
            Self::MoveInto(..)
            | Self::EditDisk(..)
            | Self::BatchDiskEdit(..)
            | Self::ExportLibraryAssetsToFolder { .. }
            | Self::SaveClipboardImageToFolder { .. }
            | Self::RunFileHistory { .. } => true,
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            Self::EmptySystemTrash | Self::RestoreTrash(_) => true,
            _ => false,
        }
    }

    pub(super) fn background_catalog(&self) -> Option<&PathBuf> {
        match self {
            Self::Add(import, _) => Some(&import.catalog),
            Self::ImportClipboardImage { catalog, .. }
            | Self::CopyLibraryAssetsToClipboard { catalog, .. }
            | Self::ExportLibraryAssetsToFolder { catalog, .. } => Some(catalog),
            Self::ImportEagle(path, ..)
            | Self::ConvertLibrary(path, ..)
            | Self::ApplyRelink(path, ..)
            | Self::OpenManagedAsset(path, ..)
            | Self::EmptyTrash(path, ..) => Some(path),
            _ => None,
        }
    }

    pub(super) fn protected_paths(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        if let Some(catalog) = self.background_catalog() {
            paths.push(catalog_protected_root(catalog));
        }
        match self {
            Self::Add(import, _) => paths.extend(import.paths.iter().cloned()),
            Self::ImportEagle(_, source, options, _) => {
                paths.push(source.clone());
                if let Some(dir) = &options.extract_dir {
                    paths.push(dir.clone());
                }
            }
            Self::ConvertLibrary(_, location, _) => paths.push(location.clone()),
            Self::ApplyRelink(_, plan, _) => paths.push(plan.destination().to_path_buf()),
            _ => {}
        }
        paths
    }

    pub(super) fn mutated_paths(&self) -> Vec<PathBuf> {
        fn push_edit(folder: &std::path::Path, edit: &FileEdit, out: &mut Vec<PathBuf>) {
            match edit {
                FileEdit::NewFolder(name) => out.push(folder.join(name)),
                FileEdit::Rename(source, name) => {
                    out.push(source.clone());
                    out.push(folder.join(name));
                }
                FileEdit::Copy(source) => {
                    if let Some(name) = source.file_name() {
                        out.push(folder.join(name));
                    }
                }
                FileEdit::Move(source) => {
                    out.push(source.clone());
                    if let Some(name) = source.file_name() {
                        out.push(folder.join(name));
                    }
                }
                FileEdit::Trash(source) => out.push(source.clone()),
                FileEdit::Extract(_) => out.push(folder.to_path_buf()),
            }
        }
        let mut paths = Vec::new();
        match self {
            Self::MoveInto(sources, target, _) => {
                paths.extend(sources.iter().cloned());
                paths.push(target.clone());
            }
            Self::EditDisk(folder, edit) => push_edit(folder, edit, &mut paths),
            Self::BatchDiskEdit(target, _, edits, _) => {
                for edit in edits {
                    push_edit(target, edit, &mut paths);
                }
            }
            Self::SaveClipboardImageToFolder { folder, .. } => paths.push(folder.clone()),
            Self::ExportLibraryAssetsToFolder { destination, .. } => {
                paths.push(destination.clone());
            }
            Self::RunFileHistory { entry, .. } => {
                paths.extend(entry.affected_paths());
            }
            _ => {}
        }
        paths
    }

    pub(super) fn error_alert(&self) -> Option<&'static str> {
        match self {
            Self::Open(_) | Self::Upgrade(..) => Some("Could not import library"),
            Self::Create(..) => Some("Could not create library"),
            Self::ConvertLibrary(..) => Some("Could not convert library"),
            Self::EmptyTrash(..) => Some("Could not empty trash"),
            Self::ImportEagle(..) => Some("Could not import from Eagle"),
            Self::CheckRelink(..) | Self::ApplyRelink(..) => Some("Could not relink folder"),
            _ => None,
        }
    }

    pub(super) async fn run(self, transfer: Option<&FileTransfer>) -> Result<Update, Error> {
        let progress = |bytes| transfer.map_or(Ok(()), |transfer| transfer.advance(bytes));
        let edit_disk = |edit: FileEdit, target: &std::path::Path| {
            edit.apply(
                target,
                &progress,
                #[cfg(any(target_os = "linux", target_os = "macos", windows))]
                transfer,
            )
        };
        let upgrade = matches!(&self, Self::Upgrade(..));
        let copy = matches!(&self, Self::Upgrade(_, true));
        match self {
            Self::ReadTrash => Ok(Update::TrashRead(desktop_trash::read())),
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            Self::EmptySystemTrash => Ok(Update::SystemTrashEmptied(
                desktop_trash::empty(),
                desktop_trash::read(),
            )),
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            Self::RestoreTrash(item) => Ok(Update::TrashRestored(
                desktop_trash::restore(&item),
                desktop_trash::read(),
            )),
            Self::RefreshDirectory(path) => Ok(Update::DirectoryRefreshed(Directory::read(path))),
            Self::ReadDirectory(path, history, reveal) => Ok(Update::DirectoryRead(
                Directory::read(path)?,
                history,
                reveal,
            )),
            Self::MoveInto(sources, target, current) => {
                let mut moved = 0;
                let mut failures = Vec::new();
                let mut undo_ops = Vec::new();
                for source in sources {
                    match edit_disk(FileEdit::Move(source.clone()), &target) {
                        Ok((_, warning, undo_op)) => {
                            moved += 1;
                            failures.extend(warning);
                            if let Some(op) = undo_op {
                                undo_ops.push(op);
                            }
                        }
                        Err(error) => {
                            failures.push(format!("{}: {error}", source.display()));
                            if transfer.is_some_and(|job| job.cancel.is_cancelled()) {
                                break;
                            }
                        }
                    }
                }
                let undo_entry = (!undo_ops.is_empty()).then(|| desktop_undo::FileUndoEntry {
                    label: if undo_ops.len() == 1 {
                        "Move item".to_owned()
                    } else {
                        format!("Move {} items", undo_ops.len())
                    },
                    ops: undo_ops,
                });
                Ok(Update::FilesMoved(
                    moved,
                    Directory::read(current),
                    failures,
                    undo_entry,
                ))
            }
            Self::EditDisk(category, edit) => {
                let label = match &edit {
                    FileEdit::NewFolder(_) => "New folder",
                    FileEdit::Rename(..) => "Rename",
                    FileEdit::Move(_) => "Move item",
                    FileEdit::Trash(_) => "Move to system trash",
                    FileEdit::Copy(_) => "Copy item",
                    FileEdit::Extract(_) => "Extract archive",
                };
                let (moved, warning, undo_op) = edit_disk(edit, &category)?;
                let undo_entry = undo_op.map(|op| desktop_undo::FileUndoEntry {
                    label: label.to_owned(),
                    ops: vec![op],
                });
                Ok(Update::DiskEdited(
                    moved,
                    Directory::read(category),
                    warning,
                    undo_entry,
                ))
            }
            Self::BatchDiskEdit(target, current, edits, summary) => {
                let mut succeeded = 0;
                let mut any_moved = false;
                let mut failures = Vec::new();
                let mut undo_ops = Vec::new();
                for edit in edits {
                    let label = match &edit {
                        FileEdit::Copy(path)
                        | FileEdit::Move(path)
                        | FileEdit::Trash(path)
                        | FileEdit::Extract(path)
                        | FileEdit::Rename(path, _) => path.display().to_string(),
                        FileEdit::NewFolder(name) => name.clone(),
                    };
                    match edit_disk(edit, &target) {
                        Ok((moved, warning, undo_op)) => {
                            failures.extend(warning);
                            succeeded += 1;
                            any_moved |= moved;
                            if let Some(op) = undo_op {
                                undo_ops.push(op);
                            }
                        }
                        Err(error) => {
                            failures.push(format!("{label}: {error}"));
                            if transfer.is_some_and(|job| job.cancel.is_cancelled()) {
                                break;
                            }
                        }
                    }
                }
                let undo_entry = (!undo_ops.is_empty()).then(|| desktop_undo::FileUndoEntry {
                    label: summary.to_owned(),
                    ops: undo_ops,
                });
                Ok(Update::DiskBatchEdited {
                    summary,
                    succeeded,
                    moved: any_moved,
                    directory: Directory::read(current),
                    failures,
                    undo_entry,
                })
            }
            Self::CopyLibraryAssetsToClipboard {
                catalog: catalog_path,
                library_kind,
                assets,
                cut_from_category,
            } => {
                let mut os_paths = Vec::new();
                let mut staged_managed = None;
                if library_kind == LibraryKind::Managed {
                    let stage = tempfile::Builder::new()
                        .prefix("assetcraft-clip-")
                        .tempdir()?;
                    let mut catalog = Catalog::open(&catalog_path).await?;
                    for (idx, item) in assets.iter().enumerate() {
                        let slot = stage.path().join(format!("{idx}"));
                        if let Some(materialized) =
                            catalog.materialize_managed_asset(item.id, &slot).await?
                        {
                            os_paths.push(materialized);
                        } else if item.path.exists() {
                            os_paths.push(item.path.clone());
                        }
                    }
                    catalog.close().await?;
                    if !os_paths.is_empty() {
                        staged_managed = Some(stage);
                    }
                } else {
                    for item in &assets {
                        if item.path.exists() {
                            os_paths.push(item.path.clone());
                        }
                    }
                }
                Ok(Update::LibraryAssetsCopiedToClipboard {
                    catalog: catalog_path,
                    library_kind,
                    assets,
                    cut_from_category,
                    os_paths,
                    staged_managed,
                })
            }
            Self::ExportLibraryAssetsToFolder {
                catalog: catalog_path,
                assets,
                destination,
                current_dir,
            } => {
                let mut copied = 0u64;
                let mut failures = Vec::new();
                let mut catalog = Catalog::open(&catalog_path).await?;
                let is_managed = catalog.library().kind == LibraryKind::Managed;
                for item in assets {
                    let res: std::io::Result<()> = if is_managed {
                        let stage = tempfile::Builder::new()
                            .prefix("assetcraft-paste-")
                            .tempdir()?;
                        match catalog
                            .materialize_managed_asset(item.id, &stage.path().join("asset"))
                            .await
                        {
                            Ok(Some(materialized)) => {
                                desktop_files::copy_into_folder(&materialized, &destination)
                                    .map(|_| ())
                            }
                            Ok(None) => desktop_files::copy_into_folder(&item.path, &destination)
                                .map(|_| ()),
                            Err(err) => Err(std::io::Error::other(err.to_string())),
                        }
                    } else {
                        desktop_files::copy_into_folder(&item.path, &destination).map(|_| ())
                    };
                    match res {
                        Ok(()) => copied += 1,
                        Err(err) => failures.push(format!("{}: {err}", item.display_name)),
                    }
                }
                catalog.close().await?;
                Ok(Update::LibraryAssetsExportedToFolder {
                    copied,
                    directory: Directory::read(current_dir),
                    failures,
                })
            }
            Self::SaveClipboardImageToFolder {
                folder,
                current_dir,
                png_bytes,
            } => {
                let saved = desktop_clipboard::write_clipboard_png_unique(&folder, &png_bytes)?;
                Ok(Update::ClipboardImageSavedToFolder {
                    path: saved,
                    directory: Directory::read(current_dir),
                })
            }
            Self::ImportClipboardImage {
                catalog: catalog_path,
                library_kind,
                png_bytes,
                browse,
            } => {
                let (_temp_guard, image_path) = if library_kind == LibraryKind::Managed {
                    let temp = tempfile::Builder::new()
                        .prefix("assetcraft-clip-import-")
                        .tempdir()?;
                    let path =
                        desktop_clipboard::write_clipboard_png_unique(temp.path(), &png_bytes)?;
                    (Some(temp), path)
                } else {
                    let dir = desktop_clipboard::linked_clipboard_dir(&catalog_path);
                    let path = desktop_clipboard::write_clipboard_png_unique(&dir, &png_bytes)?;
                    (None, path)
                };
                let mut catalog = Catalog::open(&catalog_path).await?;
                let (outcomes, originals) = catalog
                    .add_to_category_tracking_originals(&[image_path], browse.category())
                    .await?;
                for outcome in &outcomes {
                    if let Added::Imported(asset) = outcome {
                        let _ = catalog.index_asset(asset.id).await;
                    }
                }
                let warnings = originals.into_warnings();
                let rows = refresh(&mut catalog, &browse).await;
                catalog.close().await?;
                // `_temp_guard` drops here automatically after Managed ingestion completes.
                Ok(Update::Added(outcomes, rows, warnings))
            }
            Self::ApplyLibrarySteps {
                catalog: catalog_path,
                steps,
                browse,
                semantic_ctx,
                label,
                history_entry,
                is_undo,
            } => {
                let mut catalog = Catalog::open(&catalog_path).await?;
                desktop_undo::apply_library_steps(&mut catalog, &steps).await?;
                let has_category_move = steps.iter().any(|step| {
                    matches!(step, desktop_undo::LibraryCatalogStep::MoveCategory { .. })
                });
                let categories = if has_category_move {
                    catalog.categories().await.ok()
                } else {
                    None
                };
                let result = refresh_with_mode(&mut catalog, &browse, semantic_ctx).await;
                catalog.close().await?;
                Ok(Update::LibraryStepsApplied {
                    label,
                    history_entry,
                    is_undo,
                    categories,
                    result,
                })
            }
            Self::RunFileHistory {
                entry,
                is_undo,
                current_dir,
            } => {
                let result = desktop_undo::apply_file_history(&entry, is_undo);
                Ok(Update::FileHistoryApplied {
                    entry,
                    is_undo,
                    result,
                    directory: Directory::read(current_dir),
                })
            }
            Self::InspectFile(path, index) => {
                let format = desktop_files::preview_format(&path)?;
                Ok(Update::FileInspected(path, index, format))
            }
            Self::OpenFile(path) => {
                desktop_files::open_file(&path)?;
                Ok(Update::FileOpened)
            }
            Self::PrepareManagedPreview(preview, reveal) => {
                let id = preview.asset;
                let (folder, path) = preview.prepare().await?;
                Ok(Update::ManagedPreviewReady(id, folder, path, reveal))
            }
            Self::OpenManagedAsset(catalog_path, id, original) => {
                let mut catalog = Catalog::open(&catalog_path).await?;
                let folder = tempfile::Builder::new()
                    .prefix("assetcraft-open-")
                    .tempdir()?;
                let materialized = catalog
                    .materialize_managed_asset(id, &folder.path().join("asset"))
                    .await?;
                catalog.close().await?;
                if let Some(path) = materialized {
                    desktop_files::open_file(&path)?;
                    // Keep the TempDir alive until AssetCraft exits (or eviction) instead of leaking forever.
                    Ok(Update::ManagedAssetOpened(folder))
                } else {
                    desktop_files::open_file(&original)?;
                    Ok(Update::FileOpened)
                }
            }
            Self::ReadManagedResources(path, id, digest) => {
                let mut catalog = Catalog::open(&path).await?;
                let files = catalog.managed_asset_files(id).await?;
                let dependents = catalog.managed_dependents(digest).await?;
                catalog.close().await?;
                Ok(Update::ManagedResourcesRead(ManagedResources {
                    files,
                    dependents,
                }))
            }
            Self::Open(path) | Self::Upgrade(path, _) => {
                let path = path.canonicalize().map_err(|error| {
                    if error.kind() == std::io::ErrorKind::NotFound {
                        std::io::Error::new(error.kind(), format!(
                            "The library is no longer at {}. Restore its folder if it is in the system Trash, or import it from its current location.",
                            path.display(),
                        ))
                    } else {
                        error
                    }
                })?;
                if !upgrade && Catalog::needs_upgrade(&path).await? {
                    return Ok(Update::UpgradeRequired(path));
                }
                let (path, mut warnings) = if copy {
                    copy_library_for_upgrade(&path).await?
                } else {
                    (path, Vec::new())
                };
                let mut catalog = Catalog::open(&path).await?;
                let library = catalog.library().clone();
                warnings.extend(upgrade_layout(&mut catalog).await?);
                let rows = lookup(&mut catalog, &Browse::default()).await?;
                let categories = catalog.categories().await?;
                let organization = catalog.organization().await?;
                let watch_folders = catalog.list_watch_folders().await?;
                catalog.close().await?;
                let recents = desktop_recents::remember(&path, &library);
                Ok(Update::Opened(
                    OpenLibrary {
                        path,
                        library,
                        watch_folders,
                    },
                    rows,
                    categories,
                    organization,
                    warnings,
                    false,
                    recents,
                ))
            }
            Self::EmptyTrash(path, kind, browse) => {
                let mut catalog = Catalog::open(&path).await?;
                if catalog.library().kind != kind {
                    return Err(std::io::Error::other(
                        "The library type changed. Reopen it and try again",
                    )
                    .into());
                }
                let outcome = catalog
                    .empty_trash(desktop_files::move_to_system_trash)
                    .await?;
                let rows = refresh(&mut catalog, &browse).await;
                let _ = catalog.close().await;
                Ok(Update::TrashEmptied(outcome, rows))
            }
            Self::ConvertLibrary(source, location, trash_originals) => {
                let (path, library, mut warnings) =
                    convert_library(&source, &location, trash_originals).await?;
                let refreshed = async {
                    let mut catalog = Catalog::open(&path).await?;
                    let browse = Browse::default();
                    let (assets, categories, organization) = catalog
                        .browse_snapshot(browse.view.clone(), "", None, true)
                        .await?;
                    let _ = catalog.close().await;
                    Ok::<_, Error>((browse_rows(assets, &browse), categories, organization))
                }
                .await;
                let needs_reload = refreshed.is_err();
                let (rows, categories, organization) = refreshed.unwrap_or_else(|error| {
                    warnings.push(format!(
                        "Could not refresh the library. Reopen it from Libraries: {error}"
                    ));
                    Default::default()
                });
                let recents = desktop_recents::replace(&source, &path, &library);
                Ok(Update::Opened(
                    OpenLibrary {
                        path,
                        library,
                        watch_folders: Vec::new(),
                    },
                    rows,
                    categories,
                    organization,
                    warnings,
                    needs_reload,
                    recents,
                ))
            }
            Self::Create(draft) => {
                let (path, catalog) = create_library_folder(&draft).await?;
                let path = path.canonicalize().unwrap_or(path);
                let library = catalog.library().clone();
                catalog.close().await?;
                let recents = desktop_recents::remember(&path, &library);
                Ok(Update::Opened(
                    OpenLibrary {
                        path,
                        library,
                        watch_folders: Vec::new(),
                    },
                    Vec::new(),
                    Vec::new(),
                    Organization::default(),
                    Vec::new(),
                    false,
                    recents,
                ))
            }
            Self::Add(import, trash_originals) => {
                let mut catalog = Catalog::open(&import.catalog).await?;
                let (outcomes, originals) = catalog
                    .add_to_category_tracking_originals(&import.paths, import.browse.category())
                    .await?;
                for outcome in &outcomes {
                    if let Added::Imported(asset) = outcome {
                        let _ = catalog.index_asset(asset.id).await;
                    }
                }
                let warnings = if trash_originals && catalog.library().kind == LibraryKind::Managed
                {
                    originals
                        .trash_verified(&import.catalog, desktop_files::trash_verified_original)
                } else {
                    originals.into_warnings()
                };
                let rows = refresh(&mut catalog, &import.browse).await;
                catalog.close().await?;
                Ok(Update::Added(outcomes, rows, warnings))
            }
            Self::ImportEagle(catalog_path, source, options, browse) => {
                let mut catalog = Catalog::open(&catalog_path).await?;
                let report = catalog.import_eagle(&source, &options).await?;
                let categories = catalog.categories().await;
                let rows = refresh(&mut catalog, &browse).await;
                catalog.close().await?;
                Ok(Update::EagleImported(report, categories, rows))
            }
            Self::CheckRelink(path, source, destination) => {
                let mut catalog = Catalog::open(&path).await?;
                let plan = catalog.plan_relink(&source, &destination).await?;
                let _ = catalog.close().await;
                Ok(Update::RelinkReview(RelinkReview {
                    catalog: path,
                    source,
                    plan,
                }))
            }
            Self::ApplyRelink(path, plan, browse) => {
                let mut catalog = Catalog::open(&path).await?;
                let outcome = finish_relink(&mut catalog, plan, &browse).await;
                let _ = catalog.close().await;
                outcome
            }
            Self::Find(path, browse, semantic_ctx, preserve_workspace) => {
                let mut catalog = Catalog::open(&path).await?;
                let rules = browse.filters.to_rules();
                let (mut assets, categories, organization) = catalog
                    .browse_snapshot_with_rules(
                        browse.view.clone(),
                        &browse.query,
                        browse.filters.tag.as_deref(),
                        !browse.hide_subcategories,
                        rules.as_ref(),
                    )
                    .await?;

                // When semantic search is active (Hybrid or Semantic mode) and the query has text,
                // fuse FTS5 results with semantic embeddings via RRF while keeping view/category
                // scope applied inside the core before the relative similarity cutoff.
                let mut applied_search_mode = assetcraft::SearchMode::Keyword;
                if let Some(ctx) = semantic_ctx
                    && ctx.mode != assetcraft::SearchMode::Keyword
                    && browse.view != AssetView::Trash
                    && !browse.query.trim().is_empty()
                    && assetcraft::semantic_model_status(ctx.profile).installed
                {
                    let query_vec = {
                        let _interactive = ctx.engine.acquire_interactive();
                        ctx.engine
                            .get_or_load(ctx.profile, ctx.eg2_soft_tokens, ctx.compute)
                            .and_then(|eng| {
                                let v = eng
                                    .embed_text_query(&browse.query)
                                    .map_err(|e| e.to_string())?;
                                Ok((v, eng.model_id().to_owned(), eng.similarity_thresholds()))
                            })
                    };
                    if let Ok((q_vec, model_id, thresholds)) = query_vec {
                        ctx.engine.touch();
                        let full_rules = hybrid_rules(&browse, rules);
                        if let Ok(scoped) = catalog
                            .find_hybrid_in_view_with_thresholds(
                                browse.view.clone(),
                                !browse.hide_subcategories,
                                &full_rules,
                                ctx.mode,
                                Some(&q_vec),
                                Some(&model_id),
                                thresholds,
                            )
                            .await
                            && (!scoped.is_empty() || ctx.mode == assetcraft::SearchMode::Semantic)
                        {
                            assets = scoped;
                            applied_search_mode = ctx.mode;
                        }
                    }
                }
                catalog.close().await?;
                let rows = browse_rows(assets, &browse);
                Ok(Update::Found {
                    browse,
                    rows,
                    categories,
                    organization,
                    search_mode: applied_search_mode,
                    preserve_workspace,
                })
            }
            Self::FindSimilarAsset(path, asset_id, label, ctx, browse) => {
                let _interactive = ctx.engine.acquire_interactive();
                let engine = ctx
                    .engine
                    .get_or_load(ctx.profile, ctx.eg2_soft_tokens, ctx.compute)
                    .map_err(|msg| Error::Io(std::io::Error::other(msg)))?;
                let mut catalog = Catalog::open(&path).await?;
                let provider = crate::desktop_semantic::DesktopMediaProvider;
                let _ = catalog
                    .embed_asset_with_providers(asset_id, engine.as_ref(), &provider, &provider)
                    .await?;
                let thumb = catalog
                    .find("")
                    .await
                    .ok()
                    .and_then(|all| all.into_iter().find(|a| a.id == asset_id))
                    .and_then(|a| {
                        use assetcraft::VisualFrameProvider;
                        provider
                            .extract_frames(&a.path, a.format)
                            .ok()
                            .and_then(|mut f| f.drain(..).next())
                    })
                    .and_then(|frame| {
                        downscale_rgb8_for_banner(&frame.rgb, frame.width, frame.height)
                    });
                let matches = catalog
                    .find_similar_assets(asset_id, engine.model_id(), 60)
                    .await?;
                let categories = catalog.categories().await?;
                let organization = catalog.organization().await?;
                catalog.close().await?;
                ctx.engine.touch();
                let scores: HashMap<Uuid, f32> =
                    matches.iter().map(|m| (m.asset.id, m.score)).collect();
                let pairs: Vec<(Asset, AssetState)> =
                    matches.into_iter().map(|m| (m.asset, m.state)).collect();
                let mut similar_browse = browse.clone();
                similar_browse.order = AssetOrder::ViewDefault;
                let rows = browse_rows(pairs, &similar_browse);
                Ok(Update::SimilarFound {
                    label,
                    thumb,
                    scores,
                    rows,
                    categories,
                    organization,
                })
            }
            Self::FindSimilarImage(path, image_path, ctx, browse) => {
                let _interactive = ctx.engine.acquire_interactive();
                let label = image_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("image")
                    .to_owned();
                let (rgb, w, h) = assetcraft::decode_external_image_rgb8(&image_path)
                    .map_err(|err| Error::Io(std::io::Error::other(err.to_string())))?;
                let thumb = downscale_rgb8_for_banner(&rgb, w, h);
                let engine = ctx
                    .engine
                    .get_or_load(ctx.profile, ctx.eg2_soft_tokens, ctx.compute)
                    .map_err(|msg| Error::Io(std::io::Error::other(msg)))?;
                let vec = engine
                    .embed_rgb8(&rgb, w, h)
                    .map_err(|err| Error::Io(std::io::Error::other(err.to_string())))?;
                let mut catalog = Catalog::open(&path).await?;
                let matches = catalog
                    .find_similar_to_vector(
                        &vec,
                        engine.model_id(),
                        Some(assetcraft::EmbeddingModality::Visual),
                        0.0,
                        60,
                    )
                    .await?;
                let categories = catalog.categories().await?;
                let organization = catalog.organization().await?;
                catalog.close().await?;
                ctx.engine.touch();
                let scores: HashMap<Uuid, f32> =
                    matches.iter().map(|m| (m.asset.id, m.score)).collect();
                let pairs: Vec<(Asset, AssetState)> =
                    matches.into_iter().map(|m| (m.asset, m.state)).collect();
                let mut similar_browse = browse.clone();
                similar_browse.order = AssetOrder::ViewDefault;
                let rows = browse_rows(pairs, &similar_browse);
                Ok(Update::SimilarFound {
                    label,
                    thumb,
                    scores,
                    rows,
                    categories,
                    organization,
                })
            }
            Self::ApplySuggestedTags(path, asset_ids, tags, browse, semantic_ctx) => {
                let mut catalog = Catalog::open(&path).await?;
                for tag in &tags {
                    match catalog.create_tag(tag).await {
                        Ok(()) | Err(assetcraft::Error::TagExists) => {}
                        Err(err) => {
                            let _ = catalog.close().await;
                            return Err(err);
                        }
                    }
                }
                let applied_count = tags.len();
                catalog
                    .edit_metadata(
                        &asset_ids,
                        &MetadataEdit::Tags {
                            add: tags,
                            remove: Vec::new(),
                        },
                    )
                    .await?;
                let result = refresh_with_mode(&mut catalog, &browse, semantic_ctx).await;
                catalog.close().await?;
                let msg = if applied_count > 1 {
                    "Tags applied"
                } else {
                    "Tag applied"
                };
                Ok(Update::Edited(msg, result))
            }
            Self::CreateCategory(path, category) => {
                let mut catalog = Catalog::open(&path).await?;
                let id = catalog
                    .create_category_with_appearance(
                        category.parent,
                        &category.name,
                        &category.appearance,
                    )
                    .await?;
                let categories = catalog.categories().await?;
                catalog.close().await?;
                Ok(Update::CategoryCreated(id, category.parent, categories))
            }
            Self::SetCategoryAppearance(path, id, appearance) => {
                let mut catalog = Catalog::open(&path).await?;
                catalog.set_category_appearance(id, &appearance).await?;
                catalog.close().await?;
                Ok(Update::CategoryAppearanceChanged(id, appearance))
            }
            Self::MoveCategory(path, id, new_parent, new_index, browse, semantic_ctx) => {
                let mut catalog = Catalog::open(&path).await?;
                catalog
                    .move_category(id, new_parent, Some(new_index))
                    .await?;
                let categories = catalog.categories().await?;
                let result = refresh_with_mode(&mut catalog, &browse, semantic_ctx).await;
                catalog.close().await?;
                Ok(Update::CategoryMoved(categories, result))
            }
            Self::SetLibraryAppearance(path, appearance) => {
                let mut catalog = Catalog::open(&path).await?;
                catalog.set_library_appearance(appearance).await?;
                let library = catalog.library().clone();
                catalog.close().await?;
                let recents = desktop_recents::remember(&path, &library);
                Ok(Update::LibraryAppearanceChanged(path, library, recents))
            }
            Self::ForgetLibrary(path) => {
                let recents = desktop_recents::forget(&path);
                Ok(Update::LibraryForgotten(path, false, recents))
            }
            Self::ForgetMissingLibraries(paths) => Ok(Update::MissingLibrariesForgotten(
                desktop_recents::forget_missing(&paths),
            )),
            Self::DeleteLibrary(path) => {
                Catalog::validate_for_trash(&path).await?;
                let target = library_package_folder(&path).unwrap_or(&path);
                desktop_files::move_to_system_trash(target)?;
                let recents = desktop_recents::forget(&path);
                Ok(Update::LibraryForgotten(path, true, recents))
            }
            Self::CreateTag(path, name, color, parent, aliases) => {
                let mut catalog = Catalog::open(&path).await?;
                catalog
                    .create_tag_with_config(&name, color.as_deref(), parent.as_deref(), &aliases)
                    .await?;
                let organization = catalog.organization().await?;
                catalog.close().await?;
                Ok(Update::TagCreated(name, organization))
            }
            Self::UpdateTag(path, old_name, new_name, color, parent, aliases) => {
                let mut catalog = Catalog::open(&path).await?;
                catalog
                    .update_tag(
                        &old_name,
                        &new_name,
                        color.as_deref(),
                        parent.as_deref(),
                        &aliases,
                    )
                    .await?;
                let organization = catalog.organization().await?;
                catalog.close().await?;
                Ok(Update::TagsUpdated(organization, "Tag saved"))
            }
            Self::SaveNote(path, id, text) => {
                let result = async {
                    let mut catalog = Catalog::open(&path).await?;
                    catalog
                        .edit_metadata(&[id], &MetadataEdit::Notes(text.clone()))
                        .await?;
                    catalog.close().await
                }
                .await;
                Ok(Update::NoteSaved(path, id, text, result))
            }
            Self::EditComment(path, asset, edit) => {
                let retry = match &edit {
                    CommentEdit::Move(id, _) => Some(*id),
                    _ => None,
                };
                let result = async {
                    let mut catalog = Catalog::open(&path).await?;
                    let change = match edit {
                        CommentEdit::Add(point, body) => CommentChange::Upsert(
                            catalog.add_point_comment(asset, point, &body).await?,
                        ),
                        CommentEdit::AddTimed(timestamp_ms, body) => CommentChange::Upsert(
                            catalog
                                .add_timed_comment(asset, timestamp_ms, &body)
                                .await?,
                        ),
                        CommentEdit::Text(id, body) => CommentChange::Upsert(
                            catalog.edit_point_comment(asset, id, &body).await?,
                        ),
                        CommentEdit::Move(id, point) => CommentChange::Upsert(
                            catalog.move_point_comment(asset, id, point).await?,
                        ),
                        CommentEdit::Delete(id) => {
                            catalog.delete_point_comment(asset, id).await?;
                            CommentChange::Deleted(id)
                        }
                    };
                    let _ = catalog.close().await;
                    Ok(change)
                }
                .await;
                Ok(Update::CommentChanged(asset, retry, result))
            }
            Self::Metadata(path, assets, edit, browse, semantic_ctx) => {
                let mut catalog = Catalog::open(&path).await?;
                catalog.edit_metadata(&assets, &edit).await?;
                let result = refresh_with_mode(&mut catalog, &browse, semantic_ctx).await;
                catalog.close().await?;
                Ok(Update::Edited("Asset details saved", result))
            }
            Self::UpdateLicense(path, assets, update, browse, semantic_ctx) => {
                let mut catalog = Catalog::open(&path).await?;
                catalog.update_assets_license(&assets, &update).await?;
                let result = refresh_with_mode(&mut catalog, &browse, semantic_ctx).await;
                catalog.close().await?;
                Ok(Update::Edited("Asset license saved", result))
            }
            Self::DeleteCategory(path, id, mut browse) => {
                let mut catalog = Catalog::open(&path).await?;
                catalog.delete_category(id).await?;
                let categories = catalog.categories().await?;
                if let Some(id) = browse.category()
                    && !categories.iter().any(|category| category.id == id)
                {
                    browse.view = AssetView::All;
                    browse.query.clear();
                }
                let (rows, organization) = refresh(&mut catalog, &browse).await?;
                catalog.close().await?;
                Ok(Update::CategoryDeleted(
                    categories,
                    browse,
                    rows,
                    organization,
                ))
            }
            Self::CreateSmartFolder(path, name, appearance, rules) => {
                let mut catalog = Catalog::open(&path).await?;
                let folder = catalog
                    .create_smart_folder(&name, appearance, &rules)
                    .await?;
                let organization = catalog.organization().await?;
                catalog.close().await?;
                Ok(Update::SmartFolderSaved(
                    Box::new(folder),
                    organization,
                    None,
                ))
            }
            Self::UpdateSmartFolder(path, id, name, appearance, rules, browse) => {
                let mut catalog = Catalog::open(&path).await?;
                catalog
                    .update_smart_folder(id, &name, appearance.clone(), &rules)
                    .await?;
                let refreshed = if browse.view == AssetView::SmartFolder(id) {
                    let (rows, organization) = refresh(&mut catalog, &browse).await?;
                    Some((browse, rows, organization))
                } else {
                    None
                };
                let (organization, view_update) = match refreshed {
                    Some((browse, rows, org)) => (org, Some((browse, rows))),
                    None => (catalog.organization().await?, None),
                };
                catalog.close().await?;
                Ok(Update::SmartFolderSaved(
                    Box::new(assetcraft::SmartFolder {
                        id,
                        name,
                        appearance,
                        rules,
                    }),
                    organization,
                    view_update,
                ))
            }
            Self::DeleteSmartFolder(path, id, mut browse) => {
                let mut catalog = Catalog::open(&path).await?;
                catalog.delete_smart_folder(id).await?;
                if browse.view == AssetView::SmartFolder(id) {
                    browse.view = AssetView::All;
                    browse.query.clear();
                }
                let (rows, organization) = refresh(&mut catalog, &browse).await?;
                catalog.close().await?;
                Ok(Update::SmartFolderDeleted(browse, rows, organization))
            }
            Self::FindDuplicates(path, kind) => {
                let mut catalog = Catalog::open(&path).await?;
                let max_hamming = match kind {
                    assetcraft::DuplicateKind::ExactSha256 => 0,
                    assetcraft::DuplicateKind::VisualPerceptual { max_distance } => max_distance,
                };
                let groups = catalog
                    .find_duplicates(max_hamming)
                    .await?
                    .into_iter()
                    .filter(|group| match kind {
                        assetcraft::DuplicateKind::ExactSha256 => {
                            matches!(group.kind, assetcraft::DuplicateKind::ExactSha256)
                        }
                        assetcraft::DuplicateKind::VisualPerceptual { .. } => {
                            matches!(
                                group.kind,
                                assetcraft::DuplicateKind::VisualPerceptual { .. }
                            )
                        }
                    })
                    .collect();
                catalog.close().await?;
                Ok(Update::DuplicatesFound(path, kind, groups))
            }
            Self::MergeDuplicates(path, keep, others, trash_others, browse) => {
                let mut catalog = Catalog::open(&path).await?;
                catalog
                    .merge_duplicates(keep, &others, trash_others)
                    .await?;
                let result = refresh(&mut catalog, &browse).await;
                catalog.close().await?;
                Ok(Update::DuplicatesMerged(
                    path,
                    others.len(),
                    trash_others,
                    result,
                ))
            }
            Self::ListWatchFolders(path) => {
                let mut catalog = Catalog::open(&path).await?;
                let watches = catalog.list_watch_folders().await?;
                catalog.close().await?;
                Ok(Update::WatchFolders(path, watches, None))
            }
            Self::AddWatchFolder(path, folder, category_id, recursive) => {
                let mut catalog = Catalog::open(&path).await?;
                let added = catalog
                    .add_watch_folder(&folder, category_id, recursive)
                    .await;
                let watches = if added.is_ok() {
                    catalog.list_watch_folders().await
                } else {
                    Ok(Vec::new())
                };
                let closed = catalog.close().await;
                let added = added?;
                let watches = watches?;
                closed?;
                Ok(Update::WatchFolders(
                    path,
                    watches,
                    Some(format!("Watching {}", added.folder_path.display())),
                ))
            }
            Self::RemoveWatchFolder(path, watch_id) => {
                let mut catalog = Catalog::open(&path).await?;
                let removed = catalog.remove_watch_folder(watch_id).await;
                let watches = if removed.is_ok() {
                    catalog.list_watch_folders().await
                } else {
                    Ok(Vec::new())
                };
                let closed = catalog.close().await;
                let _ = removed?;
                let watches = watches?;
                closed?;
                Ok(Update::WatchFolders(
                    path,
                    watches,
                    Some("Removed watched folder".to_owned()),
                ))
            }
            Self::SetWatchFolderEnabled(path, watch_id, enabled) => {
                let mut catalog = Catalog::open(&path).await?;
                let updated = catalog.set_watch_folder_enabled(watch_id, enabled).await;
                let watches = if updated.is_ok() {
                    catalog.list_watch_folders().await
                } else {
                    Ok(Vec::new())
                };
                let closed = catalog.close().await;
                let _ = updated?;
                let watches = watches?;
                closed?;
                Ok(Update::WatchFolders(path, watches, None))
            }
            Self::ScanWatchFolder(path, watch_id) => {
                let mut catalog = Catalog::open(&path).await?;
                let summaries = match watch_id {
                    Some(id) => catalog.scan_watch_folder(id).await.map(|s| vec![s]),
                    None => catalog.scan_enabled_watch_folders().await,
                };
                let watches = if summaries.is_ok() {
                    catalog.list_watch_folders().await
                } else {
                    Ok(Vec::new())
                };
                let closed = catalog.close().await;
                let summaries = summaries?;
                let watches = watches?;
                closed?;
                let imported: usize = summaries.iter().map(|s| s.imported).sum();
                let indexed: usize = summaries.iter().map(|s| s.indexed).sum();
                let errors: Vec<String> = summaries.into_iter().flat_map(|s| s.errors).collect();
                Ok(Update::WatchScanned(
                    path, watches, imported, indexed, errors,
                ))
            }
            Self::ExportAssetsToFolder(catalog_path, kind, asset_ids, destination_dir) => {
                let copied = desktop_drag_out::export_library_assets_to_folder(
                    &catalog_path,
                    kind,
                    &asset_ids,
                    &destination_dir,
                )
                .await
                .map_err(std::io::Error::other)?;
                Ok(Update::ExportedAssets(copied, destination_dir))
            }
            Self::RunExtensionAction {
                catalog: path,
                extension,
                action_id,
                asset_ids,
                options,
                browse,
            } => {
                let mut catalog = Catalog::open(&path).await?;
                let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let run_outcome = assetcraft::run_extension_action_on_catalog(
                    &mut catalog,
                    &extension,
                    &action_id,
                    &asset_ids,
                    options,
                    None,
                    None,
                    None,
                    cancel,
                    &mut |_| {},
                )
                .await
                .map_err(|err| Error::Io(std::io::Error::other(err.to_string())));
                let refreshed = match &run_outcome {
                    Ok(_) => {
                        let categories = catalog.categories().await;
                        let found = refresh_with_mode(&mut catalog, &browse, None).await;
                        Some((categories, found))
                    }
                    Err(_) => None,
                };
                let closed = catalog.close().await;
                let report = run_outcome?;
                let (categories, found) = refreshed.ok_or_else(|| {
                    Error::Io(std::io::Error::other(
                        "Missing refresh snapshot after extension run",
                    ))
                })?;
                let categories = categories?;
                let (rows, organization, search_mode) = found?;
                closed?;
                Ok(Update::ExtensionActionFinished {
                    catalog: path,
                    report,
                    rows,
                    categories,
                    organization,
                    search_mode,
                })
            }
            Self::SearchExtensionSource {
                extension,
                source_id,
                query,
                filters,
                generation,
            } => {
                let ext_id = extension.manifest.id.clone();
                let result = assetcraft::extension_source_search(
                    &extension, &source_id, &query, filters, None, 30,
                )
                .map_err(|err| Error::Io(std::io::Error::other(err.to_string())))?;
                Ok(Update::ExtensionSourceSearched {
                    extension_id: ext_id,
                    source_id,
                    generation,
                    result,
                })
            }
            Self::ImportFromExtensionSource {
                catalog: path,
                extension,
                source_id,
                item_id,
                variant_id,
                linked_dest_dir,
                browse,
            } => {
                let mut catalog = Catalog::open(&path).await?;
                let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let import_outcome = assetcraft::import_from_extension_source(
                    &mut catalog,
                    &extension,
                    &source_id,
                    &item_id,
                    variant_id.as_deref(),
                    linked_dest_dir.as_deref(),
                    cancel,
                    &mut |_| {},
                )
                .await
                .map_err(|err| Error::Io(std::io::Error::other(err.to_string())));
                let refreshed = match &import_outcome {
                    Ok(_) => {
                        let categories = catalog.categories().await;
                        let found = refresh_with_mode(&mut catalog, &browse, None).await;
                        Some((categories, found))
                    }
                    Err(_) => None,
                };
                let closed = catalog.close().await;
                let report = import_outcome?;
                let (categories, found) = refreshed.ok_or_else(|| {
                    Error::Io(std::io::Error::other(
                        "Missing refresh snapshot after source import",
                    ))
                })?;
                let categories = categories?;
                let (rows, organization, search_mode) = found?;
                closed?;
                Ok(Update::ExtensionSourceImported {
                    catalog: path,
                    report,
                    rows,
                    categories,
                    organization,
                    search_mode,
                })
            }
            Self::ExtensionSourceAuthStart {
                extension,
                source_id,
                generation,
            } => {
                let ext_id = extension.manifest.id.clone();
                let start = assetcraft::extension_source_auth_start(&extension, &source_id)
                    .map_err(|err| Error::Io(std::io::Error::other(err.to_string())))?;
                Ok(Update::ExtensionSourceAuthStarted {
                    extension_id: ext_id,
                    source_id,
                    generation,
                    start,
                })
            }
            Self::ExtensionSourceAuthComplete {
                extension,
                source_id,
                code,
                generation,
            } => {
                let ext_id = extension.manifest.id.clone();
                let status =
                    assetcraft::extension_source_auth_complete(&extension, &source_id, &code)
                        .map_err(|err| Error::Io(std::io::Error::other(err.to_string())))?;
                Ok(Update::ExtensionSourceAuthCompleted {
                    extension_id: ext_id,
                    source_id,
                    generation,
                    status,
                })
            }
            Self::Edit(path, id, edit, browse, semantic_ctx) => {
                let mut catalog = Catalog::open(&path).await?;
                let message = match edit {
                    AssetEdit::Favorite(value) => {
                        catalog.set_favorite(id, value).await?;
                        if value {
                            "Added to favorites"
                        } else {
                            "Removed from favorites"
                        }
                    }
                    AssetEdit::Trash(value) => {
                        catalog.set_trashed(id, value).await?;
                        if value {
                            "Moved to trash"
                        } else {
                            "Restored from trash"
                        }
                    }
                };
                let rows = refresh_with_mode(&mut catalog, &browse, semantic_ctx).await;
                catalog.close().await?;
                Ok(Update::Edited(message, rows))
            }
        }
    }
}

pub(super) fn library_package_folder(path: &std::path::Path) -> Option<&std::path::Path> {
    if path.file_name()? != LIBRARY_CATALOG {
        return None;
    }
    path.parent()
        .filter(|folder| folder.extension().is_some_and(|ext| ext == "assetcraft"))
}

pub(super) fn publish_converted_library(
    stage: &std::path::Path,
    parent: &std::path::Path,
    stem: &std::ffi::OsStr,
) -> std::io::Result<PathBuf> {
    use std::io::{Error, ErrorKind};

    for attempt in 0..1000 {
        let mut name = stem.to_os_string();
        match attempt {
            0 => {}
            1 => name.push(" - Managed"),
            _ => name.push(format!(" - Managed ({attempt})")),
        }
        name.push(".assetcraft");
        let destination = parent.join(name);
        match destination.symlink_metadata() {
            Ok(_) => continue,
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        match desktop_files::publish_library_folder(stage, &destination) {
            Ok(()) => return Ok(destination),
            Err(error)
                if error.kind() == ErrorKind::AlreadyExists
                    || destination.symlink_metadata().is_ok() => {}
            Err(error) => return Err(error),
        }
    }
    Err(Error::new(
        ErrorKind::AlreadyExists,
        "No available name for the managed library",
    ))
}

async fn upgrade_layout(catalog: &mut Catalog) -> Result<Vec<String>, Error> {
    if catalog.library().kind == LibraryKind::Managed && catalog.library_format_version() == 1 {
        Ok(catalog.compact_managed().await?.warnings)
    } else {
        Ok(Vec::new())
    }
}

async fn copy_library_for_upgrade(
    source: &std::path::Path,
) -> Result<(PathBuf, Vec<String>), Error> {
    let package = library_package_folder(source);
    let original = package.unwrap_or(source);
    let parent = original
        .parent()
        .ok_or(Error::InvalidRecord("library parent"))?;
    let mut stem = original
        .file_stem()
        .ok_or(Error::InvalidRecord("library name"))?
        .to_owned();
    stem.push(" - Upgraded");
    let stage = tempfile::Builder::new()
        .prefix(".upgrade-")
        .suffix(".assetcraft")
        .tempdir_in(parent)?;
    Catalog::copy_before_upgrade(source, &stage.path().join(LIBRARY_CATALOG), || {
        if let Some(package) = package {
            for entry in std::fs::read_dir(package)? {
                let entry = entry?;
                if matches!(
                    entry.file_name().to_str(),
                    Some(
                        "catalog.sqlite"
                            | "catalog.sqlite-journal"
                            | "catalog.sqlite-wal"
                            | "catalog.sqlite-shm"
                    )
                ) {
                    continue;
                }
                desktop_files::copy_package_entry(
                    &entry.path(),
                    &stage.path().join(entry.file_name()),
                )?;
            }
        }
        Ok(())
    })
    .await?;
    let mut staged = Catalog::open(&stage.path().join(LIBRARY_CATALOG)).await?;
    let result = upgrade_layout(&mut staged).await;
    let closed = staged.close().await;
    let mut warnings = result?;
    closed?;
    use craft::atomic::{AtomicFs, RealFs};
    sync_tree(stage.path())?;
    let folder = publish_converted_library(stage.path(), parent, &stem)?;
    if let Err(error) = RealFs.sync_dir(parent) {
        warnings.push(format!(
            "Upgrade copy published at {}. Could not sync parent: {error}",
            folder.display()
        ));
    }
    Ok((folder.join(LIBRARY_CATALOG), warnings))
}

fn sync_tree(root: &std::path::Path) -> std::io::Result<()> {
    use craft::atomic::{AtomicFs, RealFs};
    let mut stack = vec![root.to_path_buf()];
    let mut dirs = Vec::new();
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let meta = std::fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                #[cfg(unix)]
                {
                    let file = std::fs::File::open(&path)?;
                    RealFs.sync(&file)?;
                }
                #[cfg(windows)]
                {
                    let was_readonly = meta.permissions().readonly();
                    if was_readonly {
                        let mut perms = meta.permissions();
                        #[expect(
                            clippy::permissions_set_readonly_false,
                            reason = "Windows-only: temporarily clears FILE_ATTRIBUTE_READONLY so FlushFileBuffers can run"
                        )]
                        perms.set_readonly(false);
                        std::fs::set_permissions(&path, perms)?;
                    }
                    let sync_result = std::fs::OpenOptions::new()
                        .write(true)
                        .open(&path)
                        .and_then(|file| RealFs.sync(&file));
                    if was_readonly {
                        let mut perms = meta.permissions();
                        perms.set_readonly(true);
                        let restore = std::fs::set_permissions(&path, perms);
                        sync_result?;
                        restore?;
                    } else {
                        sync_result?;
                    }
                }
            }
        }
        dirs.push(dir);
    }
    for dir in dirs.into_iter().rev() {
        RealFs.sync_dir(&dir)?;
    }
    Ok(())
}

pub(super) async fn convert_library(
    source: &std::path::Path,
    location: &std::path::Path,
    trash_originals: bool,
) -> Result<(PathBuf, Library, Vec<String>), Error> {
    use craft::atomic::{AtomicFs, RealFs};

    let stem = library_package_folder(source)
        .unwrap_or(source)
        .file_stem()
        .ok_or(Error::InvalidRecord("library file name"))?;
    std::fs::create_dir_all(location)?;
    let parent = &location.canonicalize()?;
    let stage = tempfile::Builder::new()
        .prefix(".conversion-")
        .suffix(".assetcraft")
        .tempdir_in(parent)?;
    let staged_catalog = stage.path().join(LIBRARY_CATALOG);
    let originals = Catalog::stage_linked_catalog(source, &staged_catalog).await?;
    let staged = Catalog::open(&staged_catalog).await?;
    let library = staged.library().clone();
    staged.close().await?;
    RealFs.sync_dir(stage.path())?;
    let destination = publish_converted_library(stage.path(), parent, stem)?;
    let mut warnings = Vec::new();
    if let Err(error) = RealFs.sync_dir(parent) {
        warnings.extend(originals.into_warnings());
        warnings.push(format!(
            "The library was published at {}, but the parent directory could not be synced: {error}",
            destination.display()
        ));
        if trash_originals {
            warnings.push(
                "Original files were kept because the package publication could not be synced."
                    .to_owned(),
            );
        }
    } else if trash_originals {
        warnings.extend(originals.trash_verified(
            &destination.join(LIBRARY_CATALOG),
            desktop_files::trash_verified_original,
        ));
    } else {
        warnings.extend(originals.into_warnings());
    }
    Ok((destination.join(LIBRARY_CATALOG), library, warnings))
}

pub(super) fn default_library_location() -> Option<PathBuf> {
    craft::settings::paths::data_dir(APP_ID).map(|path| path.join("libraries"))
}

pub(super) async fn create_library_folder(
    draft: &LibraryDraft,
) -> Result<(PathBuf, Catalog), Error> {
    let name = draft.name.trim();
    if name.is_empty() {
        return Err(Error::EmptyName);
    }
    let location = draft
        .location
        .clone()
        .or_else(default_library_location)
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "Choose a location for the library",
            )
        })?;
    // Validate the name before appending the suffix so "." and ".." are rejected too.
    desktop_files::child(&location, name)?;
    let folder = desktop_files::child(&location, &format!("{name}.assetcraft"))?;
    if draft.location.is_none() {
        std::fs::create_dir_all(&location)?;
    }
    std::fs::create_dir(&folder).map_err(|error| {
        std::io::Error::new(
            error.kind(),
            format!("Could not create {}: {error}", folder.display()),
        )
    })?;
    let path = folder.join(LIBRARY_CATALOG);
    match Catalog::create_with_kind(&path, name, &draft.appearance, draft.kind).await {
        Ok(catalog) => Ok((path, catalog)),
        Err(error) => {
            // Only an empty folder created by this operation may be removed.
            let _ = std::fs::remove_dir(&folder);
            Err(error)
        }
    }
}

pub(super) async fn finish_relink(
    catalog: &mut Catalog,
    plan: RelinkPlan,
    browse: &Browse,
) -> Result<Update, Error> {
    let count = catalog.apply_relink(plan).await?;
    Ok(Update::Relinked(count, refresh(catalog, browse).await))
}

pub(super) async fn refresh(
    catalog: &mut Catalog,
    browse: &Browse,
) -> Result<(Vec<Row>, Organization), Error> {
    Ok((
        lookup(catalog, browse).await?,
        catalog.organization().await?,
    ))
}

/// Extend the browse-derived structured rules with the text query and tag constraint used by
/// every hybrid/semantic call site (`refresh_with_mode` and `Operation::Find`).
pub(super) fn hybrid_rules(
    browse: &Browse,
    rules: Option<assetcraft::SmartFolderRules>,
) -> assetcraft::SmartFolderRules {
    let mut full_rules = rules.unwrap_or_default();
    full_rules.query = browse.query.clone();
    if let Some(ref tag) = browse.filters.tag {
        full_rules.include_tags.push(tag.clone());
    }
    full_rules
}

pub(super) async fn refresh_with_mode(
    catalog: &mut Catalog,
    browse: &Browse,
    semantic_ctx: Option<SemanticSearchCtx>,
) -> Result<(Vec<Row>, Organization, assetcraft::SearchMode), Error> {
    let rules = browse.filters.to_rules();
    let (mut assets, _, organization) = catalog
        .browse_snapshot_with_rules(
            browse.view.clone(),
            &browse.query,
            browse.filters.tag.as_deref(),
            !browse.hide_subcategories,
            rules.as_ref(),
        )
        .await?;
    let mut applied_mode = assetcraft::SearchMode::Keyword;
    if let Some(ctx) = semantic_ctx
        && ctx.mode != assetcraft::SearchMode::Keyword
        && browse.view != AssetView::Trash
        && !browse.query.trim().is_empty()
        && assetcraft::semantic_model_status(ctx.profile).installed
    {
        let query_vec = {
            let _interactive = ctx.engine.acquire_interactive();
            ctx.engine
                .get_or_load(ctx.profile, ctx.eg2_soft_tokens, ctx.compute)
                .and_then(|eng| {
                    let v = eng
                        .embed_text_query(&browse.query)
                        .map_err(|e| e.to_string())?;
                    Ok((v, eng.model_id().to_owned(), eng.similarity_thresholds()))
                })
        };
        if let Ok((q_vec, model_id, thresholds)) = query_vec {
            ctx.engine.touch();
            let full_rules = hybrid_rules(browse, rules);
            if let Ok(scoped) = catalog
                .find_hybrid_in_view_with_thresholds(
                    browse.view.clone(),
                    !browse.hide_subcategories,
                    &full_rules,
                    ctx.mode,
                    Some(&q_vec),
                    Some(&model_id),
                    thresholds,
                )
                .await
                && (!scoped.is_empty() || ctx.mode == assetcraft::SearchMode::Semantic)
            {
                assets = scoped;
                applied_mode = ctx.mode;
            }
        }
    }
    Ok((browse_rows(assets, browse), organization, applied_mode))
}

pub(super) async fn lookup(catalog: &mut Catalog, browse: &Browse) -> Result<Vec<Row>, Error> {
    let rules = browse.filters.to_rules();
    let assets = catalog
        .find_filtered_with_rules(
            browse.view.clone(),
            &browse.query,
            browse.filters.tag.as_deref(),
            !browse.hide_subcategories,
            rules.as_ref(),
        )
        .await?;
    Ok(browse_rows(assets, browse))
}

pub(super) fn browse_rows(assets: Vec<(Asset, AssetState)>, browse: &Browse) -> Vec<Row> {
    let mut rows: Vec<_> = assets
        .into_iter()
        .filter(|(asset, _)| {
            browse
                .filters
                .format
                .is_none_or(|filter| filter.matches(asset.format))
        })
        .map(|(asset, state)| {
            let file = std::fs::metadata(&asset.path)
                .ok()
                .filter(|file| file.is_file())
                .map(|file| FileInfo {
                    bytes: file.len(),
                    created: file.created().ok(),
                    modified: file.modified().ok(),
                });
            let preview_path = if asset.managed_compound {
                asset.path.with_file_name(format!(
                    "{}.{}",
                    asset.id.simple(),
                    asset.format.as_str()
                ))
            } else {
                asset.path.clone()
            };
            Row {
                preview_path,
                available: file.is_some(),
                file,
                state,
                asset,
            }
        })
        .filter(|row| {
            browse
                .filters
                .available
                .is_none_or(|available| available == row.available)
        })
        .collect();
    match browse.order {
        AssetOrder::Random => {
            rows.sort_by_cached_key(|row| {
                let mut hash = std::collections::hash_map::DefaultHasher::new();
                (browse.shuffle, row.asset.id).hash(&mut hash);
                (hash.finish(), row.asset.id)
            });
        }
        AssetOrder::ViewDefault if browse.view == AssetView::Random => {
            rows.sort_by_cached_key(|row| {
                let mut hash = std::collections::hash_map::DefaultHasher::new();
                (browse.shuffle, row.asset.id).hash(&mut hash);
                (hash.finish(), row.asset.id)
            });
        }
        AssetOrder::ViewDefault => {}
        AssetOrder::Name => rows.sort_by(|a, b| a.asset.display_name.cmp(&b.asset.display_name)),
        AssetOrder::NameDescending => {
            rows.sort_by(|a, b| b.asset.display_name.cmp(&a.asset.display_name))
        }
        AssetOrder::Newest => {
            rows.sort_by_key(|row| std::cmp::Reverse(row.asset.imported_at_unix_ms))
        }
        AssetOrder::Oldest => rows.sort_by_key(|row| row.asset.imported_at_unix_ms),
    }
    rows
}

fn downscale_rgb8_for_banner(rgb: &[u8], width: u32, height: u32) -> Option<(Vec<u8>, u32, u32)> {
    if width == 0 || height == 0 || rgb.len() < (width as usize) * (height as usize) * 3 {
        return None;
    }
    let mut rgba = Vec::with_capacity((width as usize) * (height as usize) * 4);
    for px in rgb.as_chunks::<3>().0 {
        rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
    }
    Some(assetcraft::rgba_to_rgb8_white_bg(&rgba, width, height, 72))
}

#[cfg(test)]
mod upgrade_tests {
    use super::*;
    use sqlx::{Connection, SqliteConnection, sqlite::SqliteConnectOptions};

    #[test]
    fn upgrading_a_copy_keeps_the_old_catalog_and_package_files() {
        block_on(async {
            let fixture = tempfile::tempdir().unwrap();
            for kind in [LibraryKind::Linked, LibraryKind::Managed] {
                let package = fixture.path().join(format!("{kind:?}.assetcraft"));
                std::fs::create_dir(&package).unwrap();
                let path = package.join(LIBRARY_CATALOG);
                Catalog::create_with_kind(&path, "Legacy", &Appearance::default(), kind)
                    .await
                    .unwrap()
                    .close()
                    .await
                    .unwrap();
                let mut db =
                    SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&path))
                        .await
                        .unwrap();
                sqlx::query("PRAGMA user_version=18")
                    .execute(&mut db)
                    .await
                    .unwrap();
                if kind == LibraryKind::Managed {
                    sqlx::query("UPDATE library_format SET version=1")
                        .execute(&mut db)
                        .await
                        .unwrap();
                }
                db.close().await.unwrap();
                std::fs::write(package.join("extra.txt"), b"package data").unwrap();
                let before = std::fs::read(&path).unwrap();
                assert!(matches!(
                    Operation::Open(path.clone()).run(None).await.unwrap(),
                    Update::UpgradeRequired(_)
                ));
                let (copy, _) = copy_library_for_upgrade(&path).await.unwrap();
                assert_eq!(std::fs::read(path).unwrap(), before);
                assert_eq!(
                    std::fs::read(copy.parent().unwrap().join("extra.txt")).unwrap(),
                    b"package data"
                );
                assert!(!Catalog::needs_upgrade(&copy).await.unwrap());
                let catalog = Catalog::open(&copy).await.unwrap();
                assert_eq!(catalog.library().kind, kind);
                catalog.close().await.unwrap();
            }
        });
    }
}
