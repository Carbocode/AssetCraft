use super::{
    AssetCraftTools, DEFAULT_SEARCH_LIMIT, DEFAULT_SIMILAR_LIMIT, DEFAULT_SUGGEST_LIMIT,
    MAX_SEARCH_LIMIT, MAX_SIMILAR_LIMIT, MAX_SUGGEST_LIMIT, arg_str, arg_string_vec, arg_usize,
    asset_meta_json, asset_summary_json, library_kind_str, parse_device_opt, parse_profile_opt,
    parse_required_uuid, search_mode_str, watch_folder_json,
};
use assetcraft::search::DEFAULT_COLOR_TOLERANCE;
use assetcraft::{
    Asset, AssetState, AssetView, ColorFilter, DuplicateKind, EmbeddingModality, OrientationFilter,
    PaletteExportFormat, SearchMode, SemanticEngine, SemanticModelProfile, asset_moniker,
    decode_external_image_rgb8, discover_shared_model_folders, format_palette, ocrs_model_status,
    semantic_model_status,
};
use craft::image_codecs::{self, EncodeOptions};
use futures_executor::block_on;
use serde_json::{Value, json};
use uuid::Uuid;

impl AssetCraftTools {
    pub(super) fn tool_library_info(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), false)?;
        block_on(async move {
            let mut catalog = catalog_ref.open_read_only().await?;
            let lib = catalog.library().clone();
            let format_version = catalog.library_format_version();
            let org = catalog.organization().await.map_err(|e| e.to_string());
            let categories = catalog.categories().await.map_err(|e| e.to_string());
            let unindexed = catalog.unindexed_count().await.map_err(|e| e.to_string());
            let ocr_pending = catalog.ocr_pending_count().await.map_err(|e| e.to_string());
            let closed = catalog.close().await.map_err(|e| e.to_string());

            let org = org?;
            let categories = categories?;
            let unindexed = unindexed?;
            let ocr_pending = ocr_pending?;
            closed?;

            let ocr_status = ocrs_model_status();
            let std_sem = semantic_model_status(SemanticModelProfile::CompactSiglip2);
            let max_sem = semantic_model_status(SemanticModelProfile::MaxEmbeddingGemma2);
            let shared_folders: Vec<String> = discover_shared_model_folders()
                .into_iter()
                .map(|f| f.path.display().to_string())
                .collect();

            Ok(json!({
                "id": lib.id.to_string(),
                "name": lib.name,
                "kind": library_kind_str(lib.kind),
                "format_version": format_version,
                "asset_count": org.counts.get(&AssetView::All).copied().unwrap_or(0),
                "favorite_count": org.counts.get(&AssetView::Favorites).copied().unwrap_or(0),
                "untagged_count": org.counts.get(&AssetView::Untagged).copied().unwrap_or(0),
                "trashed_count": org.counts.get(&AssetView::Trash).copied().unwrap_or(0),
                "category_count": categories.len(),
                "tag_count": org.tag_infos.len(),
                "smart_folder_count": org.smart_folders.len(),
                "unindexed_count": unindexed,
                "ocr_pending_count": ocr_pending,
                "ocr_models_installed": ocr_status.installed,
                "semantic_models": {
                    "standard_installed": std_sem.installed,
                    "max_installed": max_sem.installed,
                },
                "shared_model_folders": shared_folders,
            }))
        })
    }

    pub(super) fn tool_list_categories(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), false)?;
        block_on(async move {
            let mut catalog = catalog_ref.open_read_only().await?;
            let categories = catalog.categories().await.map_err(|e| e.to_string());
            let org = catalog.organization().await.map_err(|e| e.to_string());
            let closed = catalog.close().await.map_err(|e| e.to_string());
            let categories = categories?;
            let org = org?;
            closed?;

            let list: Vec<Value> = categories
                .into_iter()
                .map(|c| {
                    let count = org
                        .counts
                        .get(&AssetView::Category(c.id))
                        .copied()
                        .unwrap_or(0);
                    json!({
                        "id": c.id.to_string(),
                        "parent_id": c.parent.map(|p| p.to_string()),
                        "name": c.name,
                        "icon": c.appearance.icon,
                        "color": c.appearance.color,
                        "sort_order": c.sort_order,
                        "asset_count": count,
                    })
                })
                .collect();
            Ok(json!({ "categories": list }))
        })
    }

    pub(super) fn tool_list_tags(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), false)?;
        block_on(async move {
            let mut catalog = catalog_ref.open_read_only().await?;
            let tags = catalog.tags_info().await.map_err(|e| e.to_string());
            let closed = catalog.close().await.map_err(|e| e.to_string());
            let tags = tags?;
            closed?;
            Ok(json!({ "tags": tags }))
        })
    }

    pub(super) fn tool_list_smart_folders(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), false)?;
        block_on(async move {
            let mut catalog = catalog_ref.open_read_only().await?;
            let folders = catalog.smart_folders().await.map_err(|e| e.to_string());
            let closed = catalog.close().await.map_err(|e| e.to_string());
            let folders = folders?;
            closed?;
            let list: Vec<Value> = folders
                .into_iter()
                .map(|sf| {
                    json!({
                        "id": sf.id.to_string(),
                        "name": sf.name,
                        "icon": sf.appearance.icon,
                        "color": sf.appearance.color,
                        "rules": sf.rules,
                    })
                })
                .collect();
            Ok(json!({ "smart_folders": list }))
        })
    }

    pub(super) fn tool_search_assets(&mut self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), false)?;
        let requested_mode = match arg_str(args, "mode") {
            Some(raw) => SearchMode::from_cli_name(raw)
                .ok_or_else(|| "mode must be one of hybrid, keyword, semantic".to_owned())?,
            None => SearchMode::Keyword,
        };
        let profile = parse_profile_opt(arg_str(args, "model"))?;
        let device = parse_device_opt(arg_str(args, "device"))?;
        let limit = arg_usize(args, "limit", DEFAULT_SEARCH_LIMIT).clamp(1, MAX_SEARCH_LIMIT);
        let offset = arg_usize(args, "offset", 0);

        let category_id = match arg_str(args, "category_id") {
            Some(raw) => {
                Some(Uuid::parse_str(raw).map_err(|_| "category_id must be a valid UUID")?)
            }
            None => None,
        };
        let smart_folder_ref = arg_str(args, "smart_folder").map(str::to_owned);
        let tag_filter = arg_str(args, "tag").map(str::to_owned);
        let query_arg = arg_str(args, "query").unwrap_or("").trim().to_owned();

        let color_hex = arg_str(args, "color_hex").map(str::to_owned);
        let color_tolerance = args
            .get("color_tolerance")
            .and_then(Value::as_f64)
            .map(|v| v as f32)
            .unwrap_or(DEFAULT_COLOR_TOLERANCE);
        let orientation = match arg_str(args, "orientation") {
            Some("landscape") => Some(OrientationFilter::Landscape),
            Some("portrait") => Some(OrientationFilter::Portrait),
            Some("square") => Some(OrientationFilter::Square),
            Some(other) => {
                return Err(format!(
                    "invalid orientation `{other}`; expected landscape, portrait, or square"
                ));
            }
            None => None,
        };
        let min_rating = args
            .get("min_rating")
            .and_then(Value::as_u64)
            .map(|v| v.min(5) as u8);
        let favorite_only = args
            .get("favorite_only")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let untagged_only = args
            .get("untagged_only")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let has_alpha = args.get("has_alpha").and_then(Value::as_bool);
        let is_animated = args.get("is_animated").and_then(Value::as_bool);
        let is_hdr = args.get("is_hdr").and_then(Value::as_bool);
        let has_text = args.get("has_text").and_then(Value::as_bool);
        let has_c2pa = args.get("has_c2pa").and_then(Value::as_bool);
        let is_ai_generated = args.get("is_ai_generated").and_then(Value::as_bool);
        let license = arg_str(args, "license").map(str::to_owned);
        let formats = arg_string_vec(args, "formats")?;

        // Load organization & resolve any referenced Smart Folder FIRST so its saved query
        // participates in mode selection and semantic embedding.
        let (library_id, org, saved_sf_rules) = block_on(async {
            let mut catalog = catalog_ref.open_read_only().await?;
            let library_id = catalog.library().id;
            let org = catalog.organization().await.map_err(|e| e.to_string());
            let closed = catalog.close().await.map_err(|e| e.to_string());
            let org = org?;
            closed?;
            let saved = if let Some(ref sf_ref) = smart_folder_ref {
                let sf = org
                    .smart_folders
                    .iter()
                    .find(|sf| {
                        sf.name.eq_ignore_ascii_case(sf_ref)
                            || Uuid::parse_str(sf_ref).is_ok_and(|id| sf.id == id)
                    })
                    .cloned();
                match sf {
                    Some(sf) => Some(sf.rules),
                    None => return Err(format!("Smart folder `{sf_ref}` not found")),
                }
            } else {
                None
            };
            Ok::<_, String>((library_id, org, saved))
        })?;

        let mut rules = saved_sf_rules.unwrap_or_default();
        if !query_arg.is_empty() {
            rules.query = query_arg;
        }
        if let Some(tag) = tag_filter
            && !tag.trim().is_empty()
            && !rules.include_tags.contains(&tag)
        {
            rules.include_tags.push(tag);
        }
        if let Some(hex) = color_hex {
            let Some(filter) = ColorFilter::from_hex(&hex, color_tolerance) else {
                return Err(format!("Invalid hex color `{hex}`"));
            };
            rules.colors.push(filter);
        }
        if let Some(o) = orientation {
            rules.orientation = Some(o);
        }
        if let Some(r) = min_rating {
            rules.min_rating = Some(r);
        }
        if favorite_only {
            rules.favorite_only = true;
        }
        if untagged_only {
            rules.untagged_only = true;
        }
        if let Some(v) = has_alpha {
            rules.has_alpha = Some(v);
        }
        if let Some(v) = is_animated {
            rules.is_animated = Some(v);
        }
        if let Some(v) = is_hdr {
            rules.is_hdr = Some(v);
        }
        if let Some(v) = has_text {
            rules.has_text = Some(v);
        }
        if let Some(v) = has_c2pa {
            rules.has_c2pa = Some(v);
        }
        if let Some(v) = is_ai_generated {
            rules.is_ai_generated = Some(v);
        }
        if let Some(v) = license
            && !v.trim().is_empty()
        {
            rules.license = v;
        }
        if !formats.is_empty() {
            rules.formats = formats;
        }

        let effective_query = rules.query.trim().to_owned();
        let mut mode_used = requested_mode;
        let mut semantic_note: Option<String> = None;
        let semantic_query = if !effective_query.is_empty() && requested_mode != SearchMode::Keyword
        {
            if semantic_model_status(profile).installed {
                let engine = self.semantic_engine(profile, device)?;
                let vec = engine
                    .embed_text_query(&effective_query)
                    .map_err(|e| e.to_string())?;
                Some((
                    vec,
                    engine.model_id().to_owned(),
                    engine.similarity_thresholds(),
                ))
            } else if requested_mode == SearchMode::Semantic {
                return Err(format!(
                    "{} semantic models are not installed. Use mode='keyword' or install semantic models first.",
                    profile.display_name()
                ));
            } else {
                mode_used = SearchMode::Keyword;
                semantic_note = Some(
                    "Semantic models are not installed; fell back to keyword search.".to_owned(),
                );
                None
            }
        } else {
            if requested_mode == SearchMode::Semantic && effective_query.is_empty() {
                return Err("mode='semantic' requires a non-empty query".to_owned());
            }
            if requested_mode == SearchMode::Hybrid && effective_query.is_empty() {
                mode_used = SearchMode::Keyword;
            }
            None
        };

        block_on(async move {
            let mut catalog = catalog_ref.open_read_only().await?;
            let view = category_id.map_or(AssetView::All, AssetView::Category);
            let rows: Result<Vec<(Asset, AssetState)>, String> =
                if let Some((ref qvec, ref model_id, thresholds)) = semantic_query {
                    catalog
                        .find_hybrid_in_view_with_thresholds(
                            view,
                            true,
                            &rules,
                            mode_used,
                            Some(qvec.as_slice()),
                            Some(model_id.as_str()),
                            thresholds,
                        )
                        .await
                        .map_err(|e| e.to_string())
                } else {
                    catalog
                        .find_filtered_with_rules(view, "", None, true, Some(&rules))
                        .await
                        .map_err(|e| e.to_string())
                };
            let closed = catalog.close().await.map_err(|e| e.to_string());
            let rows = rows?;
            closed?;

            let total = rows.len();
            let items: Vec<Value> = rows
                .into_iter()
                .skip(offset)
                .take(limit)
                .map(|(asset, state)| {
                    let details = org.assets.get(&asset.id);
                    let mut entry = asset_summary_json(&asset, state, details);
                    if let Ok(moniker) = asset_moniker(library_id, &asset) {
                        entry["moniker"] = json!(moniker.to_string());
                    }
                    entry
                })
                .collect();

            let mut out = json!({
                "total": total,
                "offset": offset,
                "limit": limit,
                "mode_used": search_mode_str(mode_used),
                "items": items,
            });
            if let Some(note) = semantic_note {
                out["note"] = json!(note);
            }
            Ok(out)
        })
    }

    pub(super) fn tool_find_similar(&mut self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), false)?;
        let asset_id_raw = arg_str(args, "asset_id");
        let image_path_raw = arg_str(args, "image_path");
        if asset_id_raw.is_some() == image_path_raw.is_some() {
            return Err("Provide exactly one of 'asset_id' or 'image_path'.".to_owned());
        }
        let profile = parse_profile_opt(arg_str(args, "model"))?;
        let device = parse_device_opt(arg_str(args, "device"))?;
        let limit = arg_usize(args, "limit", DEFAULT_SIMILAR_LIMIT).clamp(1, MAX_SIMILAR_LIMIT);

        let image_query = if let Some(img_raw) = image_path_raw {
            let img_path = self.resolve_read_file_path(img_raw, "image_path")?;
            let engine = self.semantic_engine(profile, device)?;
            let (rgb, w, h) = decode_external_image_rgb8(&img_path).map_err(|e| e.to_string())?;
            let vec = engine.embed_rgb8(&rgb, w, h).map_err(|e| e.to_string())?;
            Some((vec, engine.model_id().to_owned()))
        } else {
            None
        };

        let asset_id = match asset_id_raw {
            Some(raw) => Some(Uuid::parse_str(raw).map_err(|_| "asset_id must be a valid UUID")?),
            None => None,
        };

        block_on(async move {
            let mut catalog = catalog_ref.open_read_only().await?;
            let (model_id, matches) = if let Some(id) = asset_id {
                let mid = profile.model_id().to_owned();
                let res = catalog
                    .find_similar_assets(id, &mid, limit)
                    .await
                    .map_err(|e| e.to_string());
                (mid, res)
            } else if let Some((vec, mid)) = image_query {
                let res = catalog
                    .find_similar_to_vector(&vec, &mid, Some(EmbeddingModality::Visual), 0.0, limit)
                    .await
                    .map_err(|e| e.to_string());
                (mid, res)
            } else {
                let _ = catalog.close().await;
                return Err("Provide exactly one of 'asset_id' or 'image_path'.".to_owned());
            };
            let closed = catalog.close().await.map_err(|e| e.to_string());
            let matches = matches?;
            closed?;

            let items: Vec<Value> = matches
                .into_iter()
                .map(|m| {
                    json!({
                        "id": m.asset.id.to_string(),
                        "score": m.score,
                        "display_name": m.asset.display_name,
                        "format": m.asset.format.as_str(),
                        "path": m.asset.path.display().to_string(),
                        "available": m.asset.path.is_file(),
                    })
                })
                .collect();
            Ok(json!({
                "model_id": model_id,
                "items": items,
            }))
        })
    }

    pub(super) fn tool_get_asset(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), false)?;
        let asset_id = parse_required_uuid(args, "asset_id")?;

        block_on(async move {
            let mut catalog = catalog_ref.open_read_only().await?;
            let library_id = catalog.library().id;
            let found = catalog.asset(asset_id).await.map_err(|e| e.to_string());
            let Some((asset, state)) = (match found {
                Ok(v) => v,
                Err(err) => {
                    let _ = catalog.close().await;
                    return Err(err);
                }
            }) else {
                let _ = catalog.close().await;
                return Err(format!("Asset `{asset_id}` not found"));
            };

            let org = catalog.organization().await.map_err(|e| e.to_string());
            let ocr_engine = catalog
                .asset_ocr_engine(asset_id)
                .await
                .map_err(|e| e.to_string());
            let text = catalog
                .asset_text(asset_id)
                .await
                .map_err(|e| e.to_string());
            let comments = catalog
                .point_comments(asset_id)
                .await
                .map_err(|e| e.to_string());
            let closed = catalog.close().await.map_err(|e| e.to_string());

            let org = org?;
            let ocr_engine = ocr_engine?;
            let text = text?;
            let comments = comments?;
            closed?;

            let details = org.assets.get(&asset_id);
            let colors: Vec<Value> = details
                .map(|d| {
                    d.colors
                        .iter()
                        .map(|c| {
                            json!({
                                "hex": c.hex,
                                "rgb": c.rgb,
                                "oklab": c.oklab,
                                "weight": c.weight,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let comments_json: Vec<Value> = comments
                .into_iter()
                .map(|c| {
                    let timestamp = c.formatted_timestamp();
                    json!({
                        "id": c.id,
                        "point": c.point,
                        "body": c.body,
                        "timestamp_ms": c.timestamp_ms,
                        "timestamp": timestamp,
                    })
                })
                .collect();

            let moniker = asset_moniker(library_id, &asset)
                .ok()
                .map(|m| m.to_string());
            Ok(json!({
                "id": asset.id.to_string(),
                "moniker": moniker,
                "display_name": asset.display_name,
                "format": asset.format.as_str(),
                "path": asset.path.display().to_string(),
                "available": asset.path.is_file(),
                "favorite": state.favorite,
                "trashed": state.trashed,
                "rating": details.map(|d| d.rating).unwrap_or(0),
                "notes": details.map(|d| d.notes.as_str()).unwrap_or(""),
                "source_url": details.map(|d| d.source_url.as_str()).unwrap_or(""),
                "tags": details.map(|d| d.tags.clone()).unwrap_or_default(),
                "categories": details
                    .map(|d| d.categories.iter().map(Uuid::to_string).collect::<Vec<_>>())
                    .unwrap_or_default(),
                "meta": details.and_then(|d| d.meta.as_ref()).map(asset_meta_json),
                "provenance": details
                    .and_then(|d| d.provenance.as_ref())
                    .filter(|p| !p.is_empty())
                    .map(super::asset_provenance_json),
                "license": details
                    .map(|d| &d.license)
                    .filter(|l| !l.is_empty())
                    .map(super::asset_license_json),
                "colors": colors,
                "native_text": text.native_text,
                "ocr_text": text.ocr_text,
                "ocr_engine": ocr_engine,
                "comments": comments_json,
            }))
        })
    }

    pub(super) fn tool_read_text_preview(&self, args: &Value) -> Result<Value, String> {
        let asset = self.preview_asset(args)?;
        if asset.format != assetcraft::Format::Text {
            return Err("The asset is not a plain-text document".to_owned());
        }
        let file = self.open_preview_source(&asset)?;
        let preview =
            assetcraft::text_preview::TextPreview::read(file).map_err(|err| err.to_string())?;
        Ok(json!({
            "asset_id": asset.id.to_string(),
            "text": preview.text,
            "truncated": preview.truncated,
        }))
    }

    pub(super) fn tool_read_blender_preview(&self, args: &Value) -> Result<Value, String> {
        let asset = self.preview_asset(args)?;
        if asset.format != assetcraft::Format::Blend {
            return Err("The asset is not a Blender project".to_owned());
        }
        let file = self.open_preview_source(&asset)?;
        let image = assetcraft::blender_preview::thumbnail(file)
            .map_err(|err| err.to_string())?
            .ok_or_else(|| "No preview was saved in this Blender file".to_owned())?;
        let (width, height) = image.dimensions();
        let png =
            image_codecs::encode(&image, image_codecs::Format::Png, &EncodeOptions::default())
                .map_err(|err| err.to_string())?;
        Ok(craft::mcp_server::image_result(
            &png,
            "image/png",
            format!(
                "Saved Blender thumbnail for asset {} ({width} × {height})",
                asset.id
            ),
        ))
    }

    fn preview_asset(&self, args: &Value) -> Result<Asset, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), false)?;
        let asset_id = parse_required_uuid(args, "asset_id")?;
        block_on(async move {
            let mut catalog = catalog_ref.open_read_only().await?;
            let found = catalog.asset(asset_id).await.map_err(|err| err.to_string());
            let closed = catalog.close().await.map_err(|err| err.to_string());
            let (asset, _) = found?.ok_or_else(|| format!("Asset `{asset_id}` not found"))?;
            closed?;
            Ok(asset)
        })
    }

    fn open_preview_source(&self, asset: &Asset) -> Result<std::fs::File, String> {
        let path = asset
            .path
            .canonicalize()
            .map_err(|err| format!("Preview source is not accessible: {err}"))?;
        let root = Self::best_matching_root(&path, &self.config.read_roots).ok_or_else(|| {
            "Access denied: preview source is outside the authorized --automation-read-root boundaries.".to_owned()
        })?;
        root.open_read_file(&path).map_err(|err| err.to_string())
    }

    pub(super) fn tool_export_palette(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), false)?;
        let asset_id = parse_required_uuid(args, "asset_id")?;
        let fmt_raw = arg_str(args, "format").ok_or_else(|| "missing format".to_owned())?;
        let format = PaletteExportFormat::from_cli_name(fmt_raw)
            .ok_or_else(|| "format must be one of gpl, css, tailwind, json".to_owned())?;

        block_on(async move {
            let mut catalog = catalog_ref.open_read_only().await?;
            let asset = catalog.asset(asset_id).await.map_err(|e| e.to_string());
            let Some((asset, _)) = (match asset {
                Ok(v) => v,
                Err(err) => {
                    let _ = catalog.close().await;
                    return Err(err);
                }
            }) else {
                let _ = catalog.close().await;
                return Err(format!("Asset `{asset_id}` not found"));
            };
            let colors = catalog
                .asset_colors(asset_id)
                .await
                .map_err(|e| e.to_string());
            let closed = catalog.close().await.map_err(|e| e.to_string());
            let colors = colors?;
            closed?;

            let content = format_palette(format, &asset.display_name, &colors);
            Ok(json!({
                "asset_id": asset.id.to_string(),
                "display_name": asset.display_name,
                "format": format.cli_name(),
                "extension": format.extension(),
                "color_count": colors.len(),
                "content": content,
            }))
        })
    }

    pub(super) fn tool_find_duplicates(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), false)?;
        let max_hamming = args
            .get("max_hamming")
            .and_then(Value::as_u64)
            .unwrap_or(6)
            .min(64) as u32;
        block_on(async move {
            let mut catalog = catalog_ref.open_read_only().await?;
            let groups = catalog
                .find_duplicates(max_hamming)
                .await
                .map_err(|e| e.to_string());
            let closed = catalog.close().await.map_err(|e| e.to_string());
            let groups = groups?;
            closed?;
            let items: Vec<Value> = groups
                .into_iter()
                .map(|g| {
                    let (kind, max_distance) = match g.kind {
                        DuplicateKind::ExactSha256 => ("exact", None),
                        DuplicateKind::VisualPerceptual { max_distance } => {
                            ("visual", Some(max_distance))
                        }
                    };
                    let assets: Vec<Value> = g
                        .assets
                        .into_iter()
                        .map(|a| {
                            json!({
                                "id": a.id.to_string(),
                                "display_name": a.display_name,
                                "format": a.format.as_str(),
                                "path": a.path.display().to_string(),
                            })
                        })
                        .collect();
                    json!({
                        "kind": kind,
                        "max_distance": max_distance,
                        "assets": assets,
                    })
                })
                .collect();
            Ok(json!({ "groups": items }))
        })
    }

    pub(super) fn tool_suggest_tags(&mut self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), false)?;
        let asset_id = parse_required_uuid(args, "asset_id")?;
        let profile = parse_profile_opt(arg_str(args, "model"))?;
        let device = parse_device_opt(arg_str(args, "device"))?;
        let include_builtin = !args
            .get("library_only")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let limit = arg_usize(args, "limit", DEFAULT_SUGGEST_LIMIT).clamp(1, MAX_SUGGEST_LIMIT);

        if !semantic_model_status(profile).installed {
            return Err(format!(
                "{} semantic models are not installed. Install them in AssetCraft Desktop or CLI before calling suggest_tags.",
                profile.display_name()
            ));
        }
        let engine = self.semantic_engine(profile, device)?;
        let model_id = engine.model_id().to_owned();

        block_on(async {
            let mut catalog = catalog_ref.open_read_only().await?;
            let suggestions = catalog
                .suggest_tags_for_asset_read_only(asset_id, engine, include_builtin, limit)
                .await
                .map_err(|e| e.to_string());
            let closed = catalog.close().await.map_err(|e| e.to_string());
            let suggestions = suggestions?;
            closed?;
            let items: Vec<Value> = suggestions
                .into_iter()
                .map(|s| {
                    json!({
                        "tag": s.tag,
                        "score": s.score,
                        "source": if s.is_library_tag { "library" } else { "builtin" },
                    })
                })
                .collect();
            Ok(json!({
                "asset_id": asset_id.to_string(),
                "model_id": model_id,
                "suggestions": items,
            }))
        })
    }

    pub(super) fn tool_list_watch_folders(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), false)?;
        block_on(async move {
            let mut catalog = catalog_ref.open_read_only().await?;
            let watches = catalog
                .list_watch_folders()
                .await
                .map_err(|e| e.to_string());
            let closed = catalog.close().await.map_err(|e| e.to_string());
            let watches = watches?;
            closed?;
            let items: Vec<Value> = watches.iter().map(watch_folder_json).collect();
            Ok(json!({ "watch_folders": items }))
        })
    }

    pub(super) fn tool_list_extensions(&self, _args: &Value) -> Result<Value, String> {
        let root = assetcraft::default_extensions_dir()
            .ok_or_else(|| "Could not determine extensions directory".to_owned())?;
        let registry = assetcraft::discover_extensions(&root);
        let extensions: Vec<Value> = registry
            .extensions
            .iter()
            .map(|ext| {
                json!({
                    "id": ext.manifest.id,
                    "api_version": ext.manifest.api_version,
                    "name": ext.manifest.name,
                    "version": ext.manifest.version,
                    "description": ext.manifest.description,
                    "author": ext.manifest.author,
                    "enabled": ext.enabled,
                    "permissions": ext.manifest.permissions.iter().map(|p| p.as_str()).collect::<Vec<_>>(),
                    "actions": ext.manifest.actions,
                    "sources": ext.manifest.sources,
                })
            })
            .collect();
        let errors: Vec<Value> = registry
            .errors
            .iter()
            .map(|err| {
                json!({
                    "dir": err.dir.display().to_string(),
                    "message": err.message,
                })
            })
            .collect();
        Ok(json!({
            "extension_api_version": assetcraft::EXTENSION_API_VERSION,
            "extensions_dir": registry.root_dir.display().to_string(),
            "extensions": extensions,
            "errors": errors,
        }))
    }
}
