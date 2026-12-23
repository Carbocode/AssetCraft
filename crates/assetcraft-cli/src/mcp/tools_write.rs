use super::{
    AssetCraftTools, MAX_IMPORT_BATCH, arg_str, arg_string_vec, parse_device_opt,
    parse_optional_positive_usize, parse_optional_uuid, parse_profile_opt, parse_required_uuid,
    parse_target_asset_ids, watch_folder_json,
};
use assetcraft::{
    Added, Appearance, CategoryAppearance, DEFAULT_BACKGROUND_PDF_MAX_PAGES,
    DEFAULT_EG2_SOFT_TOKENS, EagleImportOptions, MetadataEdit, SemanticEngine, SmartFolderRules,
    ocrs_model_status, semantic_model_status,
};
use futures_executor::block_on;
use serde_json::{Value, json};
use std::path::PathBuf;
use uuid::Uuid;

impl AssetCraftTools {
    pub(super) fn tool_set_asset_tags(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), true)?;
        let asset_ids = parse_target_asset_ids(args)?;
        let add = arg_string_vec(args, "add_tags")?;
        let remove = arg_string_vec(args, "remove_tags")?;
        if add.is_empty() && remove.is_empty() {
            return Err("Provide at least one tag in 'add_tags' or 'remove_tags'.".to_owned());
        }
        block_on(catalog_ref.ensure_assets_exist(&asset_ids))?;

        block_on(async move {
            let mut catalog = catalog_ref.open().await?;
            for &id in &asset_ids {
                if catalog
                    .asset(id)
                    .await
                    .map_err(|e| e.to_string())?
                    .is_none()
                {
                    let _ = catalog.close().await;
                    return Err(format!("Asset `{id}` not found"));
                }
            }
            for tag in &add {
                match catalog.create_tag(tag).await {
                    Ok(()) | Err(assetcraft::Error::TagExists) => {}
                    Err(err) => {
                        let _ = catalog.close().await;
                        return Err(err.to_string());
                    }
                }
            }
            let edited = catalog
                .edit_metadata(&asset_ids, &MetadataEdit::Tags { add, remove })
                .await
                .map_err(|e| e.to_string());
            if let Err(err) = edited {
                let _ = catalog.close().await;
                return Err(err);
            }
            let org = catalog.organization().await.map_err(|e| e.to_string());
            let closed = catalog.close().await.map_err(|e| e.to_string());
            let org = org?;
            closed?;

            if asset_ids.len() == 1 {
                let id = asset_ids[0];
                let tags = org
                    .assets
                    .get(&id)
                    .map(|d| d.tags.clone())
                    .unwrap_or_default();
                Ok(json!({
                    "asset_id": id.to_string(),
                    "tags": tags,
                }))
            } else {
                let updated: Vec<Value> = asset_ids
                    .iter()
                    .map(|id| {
                        let tags = org
                            .assets
                            .get(id)
                            .map(|d| d.tags.clone())
                            .unwrap_or_default();
                        json!({ "asset_id": id.to_string(), "tags": tags })
                    })
                    .collect();
                Ok(json!({ "updated": updated }))
            }
        })
    }

    pub(super) fn tool_set_asset_metadata(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), true)?;
        let asset_ids = parse_target_asset_ids(args)?;
        let notes = arg_str(args, "notes").map(str::to_owned);
        let source_url = arg_str(args, "source_url").map(str::to_owned);
        let favorite = args.get("favorite").and_then(Value::as_bool);
        let rating = match args.get("rating").and_then(Value::as_u64) {
            Some(v) if v <= 5 => Some(v as u8),
            Some(_) => return Err("rating must be between 0 and 5".to_owned()),
            None => None,
        };
        if notes.is_none() && source_url.is_none() && favorite.is_none() && rating.is_none() {
            return Err(
                "Provide at least one of 'notes', 'rating', 'favorite', or 'source_url'."
                    .to_owned(),
            );
        }
        block_on(catalog_ref.ensure_assets_exist(&asset_ids))?;

        block_on(async move {
            let mut catalog = catalog_ref.open().await?;
            for &id in &asset_ids {
                if catalog
                    .asset(id)
                    .await
                    .map_err(|e| e.to_string())?
                    .is_none()
                {
                    let _ = catalog.close().await;
                    return Err(format!("Asset `{id}` not found"));
                }
            }
            if let Some(notes_val) = notes
                && let Err(err) = catalog
                    .edit_metadata(&asset_ids, &MetadataEdit::Notes(notes_val))
                    .await
            {
                let _ = catalog.close().await;
                return Err(err.to_string());
            }
            if let Some(url_val) = source_url
                && let Err(err) = catalog
                    .edit_metadata(&asset_ids, &MetadataEdit::SourceUrl(url_val))
                    .await
            {
                let _ = catalog.close().await;
                return Err(err.to_string());
            }
            if let Some(rating_val) = rating
                && let Err(err) = catalog
                    .edit_metadata(&asset_ids, &MetadataEdit::Rating(rating_val))
                    .await
            {
                let _ = catalog.close().await;
                return Err(err.to_string());
            }
            if let Some(fav_val) = favorite {
                for &id in &asset_ids {
                    if let Err(err) = catalog.set_favorite(id, fav_val).await {
                        let _ = catalog.close().await;
                        return Err(err.to_string());
                    }
                }
            }

            let org = catalog.organization().await.map_err(|e| e.to_string());
            let mut states = Vec::with_capacity(asset_ids.len());
            for &id in &asset_ids {
                let st = catalog
                    .asset(id)
                    .await
                    .map_err(|e| e.to_string())?
                    .map(|(_, s)| s)
                    .unwrap_or_default();
                states.push((id, st));
            }
            let closed = catalog.close().await.map_err(|e| e.to_string());
            let org = org?;
            closed?;

            if states.len() == 1 {
                let (id, state) = states[0];
                let details = org.assets.get(&id);
                Ok(json!({
                    "asset_id": id.to_string(),
                    "favorite": state.favorite,
                    "rating": details.map(|d| d.rating).unwrap_or(0),
                    "notes": details.map(|d| d.notes.as_str()).unwrap_or(""),
                    "source_url": details.map(|d| d.source_url.as_str()).unwrap_or(""),
                }))
            } else {
                let updated: Vec<Value> = states
                    .into_iter()
                    .map(|(id, state)| {
                        let details = org.assets.get(&id);
                        json!({
                            "asset_id": id.to_string(),
                            "favorite": state.favorite,
                            "rating": details.map(|d| d.rating).unwrap_or(0),
                            "notes": details.map(|d| d.notes.as_str()).unwrap_or(""),
                            "source_url": details.map(|d| d.source_url.as_str()).unwrap_or(""),
                        })
                    })
                    .collect();
                Ok(json!({ "updated": updated }))
            }
        })
    }

    pub(super) fn tool_set_asset_license(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), true)?;
        let asset_ids = parse_target_asset_ids(args)?;
        let mut update = assetcraft::LicenseUpdate::default();
        if let Some(v) = arg_str(args, "license_id") {
            update.license_id = Some(v.to_owned());
        }
        if let Some(v) = arg_str(args, "license_url") {
            update.license_url = Some(v.to_owned());
        }
        if let Some(v) = arg_str(args, "author_credit") {
            update.author_credit = Some(v.to_owned());
        }
        if let Some(v) = arg_str(args, "rights_notes") {
            update.rights_notes = Some(v.to_owned());
        }
        if let Some(val) = args.get("commercial_use") {
            if val.is_null() {
                update.commercial_use = Some(None);
            } else if let Some(b) = val.as_bool() {
                update.commercial_use = Some(Some(b));
            } else {
                return Err("commercial_use must be a boolean or null".to_owned());
            }
        }
        if update.is_empty() {
            return Err(
                "Provide at least one of 'license_id', 'license_url', 'author_credit', 'rights_notes', or 'commercial_use'."
                    .to_owned(),
            );
        }
        block_on(catalog_ref.ensure_assets_exist(&asset_ids))?;

        block_on(async move {
            let mut catalog = catalog_ref.open().await?;
            let saved = catalog
                .update_assets_license(&asset_ids, &update)
                .await
                .map_err(|e| e.to_string());
            let closed = catalog.close().await.map_err(|e| e.to_string());
            let saved = saved?;
            closed?;

            if saved.len() == 1 {
                let (id, lic) = &saved[0];
                Ok(json!({
                    "asset_id": id.to_string(),
                    "license": super::asset_license_json(lic),
                }))
            } else {
                let updated: Vec<Value> = saved
                    .iter()
                    .map(|(id, lic)| {
                        json!({
                            "asset_id": id.to_string(),
                            "license": super::asset_license_json(lic),
                        })
                    })
                    .collect();
                Ok(json!({ "updated": updated }))
            }
        })
    }

    pub(super) fn tool_set_asset_categories(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), true)?;
        let asset_ids = parse_target_asset_ids(args)?;
        let category_id = parse_required_uuid(args, "category_id")?;
        let linked = args.get("linked").and_then(Value::as_bool).unwrap_or(true);
        block_on(catalog_ref.ensure_assets_exist(&asset_ids))?;

        block_on(async move {
            let mut catalog = catalog_ref.open().await?;
            for &id in &asset_ids {
                if catalog
                    .asset(id)
                    .await
                    .map_err(|e| e.to_string())?
                    .is_none()
                {
                    let _ = catalog.close().await;
                    return Err(format!("Asset `{id}` not found"));
                }
            }
            let edited = catalog
                .edit_metadata(
                    &asset_ids,
                    &MetadataEdit::Category {
                        id: category_id,
                        linked,
                    },
                )
                .await
                .map_err(|e| e.to_string());
            let closed = catalog.close().await.map_err(|e| e.to_string());
            edited?;
            closed?;

            Ok(json!({
                "category_id": category_id.to_string(),
                "linked": linked,
                "asset_ids": asset_ids.iter().map(Uuid::to_string).collect::<Vec<_>>(),
            }))
        })
    }

    pub(super) fn tool_set_asset_trashed(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), true)?;
        let asset_ids = parse_target_asset_ids(args)?;
        let trashed = args
            .get("trashed")
            .and_then(Value::as_bool)
            .ok_or_else(|| "missing boolean `trashed`".to_owned())?;
        block_on(catalog_ref.ensure_assets_exist(&asset_ids))?;

        block_on(async move {
            let mut catalog = catalog_ref.open().await?;
            for &id in &asset_ids {
                if catalog
                    .asset(id)
                    .await
                    .map_err(|e| e.to_string())?
                    .is_none()
                {
                    let _ = catalog.close().await;
                    return Err(format!("Asset `{id}` not found"));
                }
            }
            for &id in &asset_ids {
                if let Err(err) = catalog.set_trashed(id, trashed).await {
                    let _ = catalog.close().await;
                    return Err(err.to_string());
                }
            }
            catalog.close().await.map_err(|e| e.to_string())?;
            Ok(json!({
                "trashed": trashed,
                "asset_ids": asset_ids.iter().map(Uuid::to_string).collect::<Vec<_>>(),
            }))
        })
    }

    pub(super) fn tool_create_category(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), true)?;
        let name = arg_str(args, "name")
            .ok_or_else(|| "missing `name`".to_owned())?
            .to_owned();
        let parent_id = match arg_str(args, "parent_id") {
            Some(raw) if !raw.trim().is_empty() => {
                Some(Uuid::parse_str(raw).map_err(|_| "parent_id must be a valid UUID")?)
            }
            _ => None,
        };
        let mut appearance = CategoryAppearance::default();
        if let Some(icon) = arg_str(args, "icon")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            appearance.icon = icon.to_owned();
        }
        if let Some(color) = arg_str(args, "color")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            appearance.color = Some(color.to_owned());
        }

        block_on(async move {
            let mut catalog = catalog_ref.open().await?;
            let created = catalog
                .create_category_with_appearance(parent_id, &name, &appearance)
                .await
                .map_err(|e| e.to_string());
            let closed = catalog.close().await.map_err(|e| e.to_string());
            let id = created?;
            closed?;
            Ok(json!({
                "id": id.to_string(),
                "parent_id": parent_id.map(|p| p.to_string()),
                "name": name.trim(),
                "icon": appearance.icon,
                "color": appearance.color,
            }))
        })
    }

    pub(super) fn tool_move_category(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), true)?;
        let raw_id =
            arg_str(args, "category_id").ok_or_else(|| "missing `category_id`".to_owned())?;
        let category_id =
            Uuid::parse_str(raw_id).map_err(|_| "category_id must be a valid UUID".to_owned())?;
        let parent_id = match arg_str(args, "parent_id") {
            Some(raw) if !raw.trim().is_empty() => Some(
                Uuid::parse_str(raw.trim())
                    .map_err(|_| "parent_id must be a valid UUID".to_owned())?,
            ),
            _ => None,
        };
        let position = args
            .get("position")
            .and_then(Value::as_u64)
            .map(|n| n as usize);

        block_on(async move {
            let mut catalog = catalog_ref.open().await?;
            let moved = catalog
                .move_category(category_id, parent_id, position)
                .await
                .map_err(|e| e.to_string());
            let categories = if moved.is_ok() {
                catalog.categories().await.map_err(|e| e.to_string())
            } else {
                Ok(Vec::new())
            };
            let closed = catalog.close().await.map_err(|e| e.to_string());
            moved?;
            let categories = categories?;
            closed?;
            let updated = categories.into_iter().find(|c| c.id == category_id);
            Ok(json!({
                "id": category_id.to_string(),
                "parent_id": parent_id.map(|p| p.to_string()),
                "sort_order": updated.as_ref().map(|c| c.sort_order),
                "name": updated.map(|c| c.name),
            }))
        })
    }

    pub(super) fn tool_create_smart_folder(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), true)?;
        let name = arg_str(args, "name")
            .ok_or_else(|| "missing `name`".to_owned())?
            .to_owned();
        let rules_val = args
            .get("rules")
            .ok_or_else(|| "missing `rules`".to_owned())?;
        let rules: SmartFolderRules = serde_json::from_value(rules_val.clone())
            .map_err(|e| format!("invalid smart folder rules: {e}"))?;
        let appearance = Appearance {
            icon: arg_str(args, "icon")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("sparkles")
                .to_owned(),
            color: arg_str(args, "color")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        };

        block_on(async move {
            let mut catalog = catalog_ref.open().await?;
            let sf = catalog
                .create_smart_folder(&name, appearance, &rules)
                .await
                .map_err(|e| e.to_string());
            let closed = catalog.close().await.map_err(|e| e.to_string());
            let sf = sf?;
            closed?;
            Ok(json!({
                "id": sf.id.to_string(),
                "name": sf.name,
                "icon": sf.appearance.icon,
                "color": sf.appearance.color,
                "rules": sf.rules,
            }))
        })
    }

    pub(super) fn tool_update_smart_folder(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), true)?;
        let id = parse_required_uuid(args, "smart_folder_id")?;
        let name = arg_str(args, "name")
            .ok_or_else(|| "missing `name`".to_owned())?
            .to_owned();
        let rules_val = args
            .get("rules")
            .ok_or_else(|| "missing `rules`".to_owned())?;
        let rules: SmartFolderRules = serde_json::from_value(rules_val.clone())
            .map_err(|e| format!("invalid smart folder rules: {e}"))?;
        let icon_supplied = args.get("icon");
        let color_supplied = args.get("color");

        block_on(async move {
            let mut catalog = catalog_ref.open().await?;
            let existing = catalog
                .smart_folders()
                .await
                .map_err(|e| e.to_string())?
                .into_iter()
                .find(|sf| sf.id == id);
            let Some(existing) = existing else {
                let _ = catalog.close().await;
                return Err(format!("Smart folder `{id}` not found"));
            };
            let icon = match icon_supplied {
                Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_owned(),
                Some(Value::Null) | Some(Value::String(_)) => "sparkles".to_owned(),
                Some(_) => {
                    let _ = catalog.close().await;
                    return Err("`icon` must be a string or null".to_owned());
                }
                None => existing.appearance.icon,
            };
            let color = match color_supplied {
                Some(Value::String(s)) => {
                    let trimmed = s.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_owned())
                    }
                }
                Some(Value::Null) => None,
                Some(_) => {
                    let _ = catalog.close().await;
                    return Err("`color` must be a string or null".to_owned());
                }
                None => existing.appearance.color,
            };
            let appearance = Appearance { icon, color };
            let updated = catalog
                .update_smart_folder(id, &name, appearance.clone(), &rules)
                .await
                .map_err(|e| e.to_string());
            let closed = catalog.close().await.map_err(|e| e.to_string());
            updated?;
            closed?;
            Ok(json!({
                "id": id.to_string(),
                "name": name.trim(),
                "icon": appearance.icon,
                "color": appearance.color,
                "rules": rules,
            }))
        })
    }

    pub(super) fn tool_delete_smart_folder(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), true)?;
        let id = parse_required_uuid(args, "smart_folder_id")?;
        block_on(async move {
            let mut catalog = catalog_ref.open().await?;
            let deleted = catalog
                .delete_smart_folder(id)
                .await
                .map_err(|e| e.to_string());
            let closed = catalog.close().await.map_err(|e| e.to_string());
            deleted?;
            closed?;
            Ok(json!({ "deleted": id.to_string() }))
        })
    }

    pub(super) fn tool_update_tag(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), true)?;
        let old_name = arg_str(args, "name")
            .ok_or_else(|| "missing `name`".to_owned())?
            .to_owned();
        let new_name = arg_str(args, "new_name")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&old_name)
            .to_owned();
        let color = arg_str(args, "color").map(str::to_owned);
        let parent = arg_str(args, "parent").map(str::to_owned);
        let aliases = arg_string_vec(args, "aliases")?;

        block_on(async move {
            let mut catalog = catalog_ref.open().await?;
            let updated = catalog
                .update_tag(
                    &old_name,
                    &new_name,
                    color.as_deref(),
                    parent.as_deref(),
                    &aliases,
                )
                .await
                .map_err(|e| e.to_string());
            let tags = if updated.is_ok() {
                catalog.tags_info().await.map_err(|e| e.to_string())
            } else {
                Ok(Vec::new())
            };
            let closed = catalog.close().await.map_err(|e| e.to_string());
            updated?;
            let tags = tags?;
            closed?;
            let tag_info = tags
                .into_iter()
                .find(|t| t.name.eq_ignore_ascii_case(new_name.trim()));
            Ok(json!({ "tag": tag_info }))
        })
    }

    pub(super) fn tool_add_point_comment(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), true)?;
        let asset_id = parse_required_uuid(args, "asset_id")?;
        let timestamp_ms = match args.get("timestamp_ms") {
            None | Some(Value::Null) => None,
            Some(value) => {
                let ts = value
                    .as_u64()
                    .ok_or_else(|| "expected non-negative integer `timestamp_ms`".to_owned())?;
                Some(ts)
            }
        };
        let x = match args.get("x") {
            Some(value) => value
                .as_f64()
                .ok_or_else(|| "missing numeric `x`".to_owned())?,
            None if timestamp_ms.is_some() => 0.5,
            None => return Err("missing numeric `x`".to_owned()),
        };
        let y = match args.get("y") {
            Some(value) => value
                .as_f64()
                .ok_or_else(|| "missing numeric `y`".to_owned())?,
            None if timestamp_ms.is_some() => 0.5,
            None => return Err("missing numeric `y`".to_owned()),
        };
        let body = arg_str(args, "body")
            .ok_or_else(|| "missing `body`".to_owned())?
            .to_owned();

        block_on(async move {
            let mut catalog = catalog_ref.open().await?;
            let added = catalog
                .add_comment_with_timestamp(asset_id, [x, y], &body, timestamp_ms)
                .await
                .map_err(|e| e.to_string());
            let closed = catalog.close().await.map_err(|e| e.to_string());
            let comment = added?;
            closed?;
            Ok(json!({
                "id": comment.id,
                "asset_id": asset_id.to_string(),
                "point": comment.point,
                "body": comment.body,
                "timestamp_ms": comment.timestamp_ms,
                "timestamp": comment.formatted_timestamp(),
            }))
        })
    }

    pub(super) fn tool_edit_point_comment(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), true)?;
        let asset_id = parse_required_uuid(args, "asset_id")?;
        let comment_id = args
            .get("comment_id")
            .and_then(Value::as_i64)
            .ok_or_else(|| "missing integer `comment_id`".to_owned())?;
        let body = arg_str(args, "body")
            .ok_or_else(|| "missing `body`".to_owned())?
            .to_owned();

        block_on(async move {
            let mut catalog = catalog_ref.open().await?;
            let edited = catalog
                .edit_point_comment(asset_id, comment_id, &body)
                .await
                .map_err(|e| e.to_string());
            let closed = catalog.close().await.map_err(|e| e.to_string());
            let comment = edited?;
            closed?;
            Ok(json!({
                "id": comment.id,
                "asset_id": asset_id.to_string(),
                "point": comment.point,
                "body": comment.body,
                "timestamp_ms": comment.timestamp_ms,
                "timestamp": comment.formatted_timestamp(),
            }))
        })
    }

    pub(super) fn tool_move_point_comment(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), true)?;
        let asset_id = parse_required_uuid(args, "asset_id")?;
        let comment_id = args
            .get("comment_id")
            .and_then(Value::as_i64)
            .ok_or_else(|| "missing integer `comment_id`".to_owned())?;
        let x = args
            .get("x")
            .and_then(Value::as_f64)
            .ok_or_else(|| "missing numeric `x`".to_owned())?;
        let y = args
            .get("y")
            .and_then(Value::as_f64)
            .ok_or_else(|| "missing numeric `y`".to_owned())?;

        block_on(async move {
            let mut catalog = catalog_ref.open().await?;
            let moved = catalog
                .move_point_comment(asset_id, comment_id, [x, y])
                .await
                .map_err(|e| e.to_string());
            let closed = catalog.close().await.map_err(|e| e.to_string());
            let comment = moved?;
            closed?;
            Ok(json!({
                "id": comment.id,
                "asset_id": asset_id.to_string(),
                "point": comment.point,
                "body": comment.body,
                "timestamp_ms": comment.timestamp_ms,
                "timestamp": comment.formatted_timestamp(),
            }))
        })
    }

    pub(super) fn tool_delete_point_comment(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), true)?;
        let asset_id = parse_required_uuid(args, "asset_id")?;
        let comment_id = args
            .get("comment_id")
            .and_then(Value::as_i64)
            .ok_or_else(|| "missing integer `comment_id`".to_owned())?;

        block_on(async move {
            let mut catalog = catalog_ref.open().await?;
            let deleted = catalog
                .delete_point_comment(asset_id, comment_id)
                .await
                .map_err(|e| e.to_string());
            let closed = catalog.close().await.map_err(|e| e.to_string());
            deleted?;
            closed?;
            Ok(json!({
                "asset_id": asset_id.to_string(),
                "deleted_comment_id": comment_id,
            }))
        })
    }

    pub(super) fn tool_import_assets(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), true)?;
        let raw_paths = arg_string_vec(args, "paths")?;
        if raw_paths.is_empty() {
            return Err("`paths` must contain at least one file path.".to_owned());
        }
        if raw_paths.len() > MAX_IMPORT_BATCH {
            return Err(format!(
                "At most {MAX_IMPORT_BATCH} files may be imported in a single call."
            ));
        }
        let category_id = match arg_str(args, "category_id") {
            Some(raw) if !raw.trim().is_empty() => {
                Some(Uuid::parse_str(raw).map_err(|_| "category_id must be a valid UUID")?)
            }
            _ => None,
        };

        let mut verified_paths: Vec<PathBuf> = Vec::with_capacity(raw_paths.len());
        for raw in &raw_paths {
            verified_paths.push(self.resolve_read_file_path(raw, "paths[]")?);
        }

        block_on(async move {
            let mut catalog = catalog_ref.open().await?;
            let res = catalog
                .add_to_category_tracking_originals(&verified_paths, category_id)
                .await
                .map_err(|e| e.to_string());
            let closed = catalog.close().await.map_err(|e| e.to_string());
            let (outcomes, originals) = res?;
            closed?;

            let mut imported = Vec::new();
            let mut existing = Vec::new();
            let mut rejected = Vec::new();
            for outcome in outcomes {
                match outcome {
                    Added::Imported(asset) => imported.push(json!({
                        "id": asset.id.to_string(),
                        "display_name": asset.display_name,
                        "format": asset.format.as_str(),
                        "path": asset.path.display().to_string(),
                    })),
                    Added::Existing(asset) => existing.push(json!({
                        "id": asset.id.to_string(),
                        "display_name": asset.display_name,
                        "path": asset.path.display().to_string(),
                    })),
                    Added::Rejected { path, error } => rejected.push(json!({
                        "path": path.display().to_string(),
                        "error": error.to_string(),
                    })),
                }
            }
            let warnings: Vec<String> = originals.into_warnings();
            Ok(json!({
                "imported": imported,
                "existing": existing,
                "rejected": rejected,
                "warnings": warnings,
            }))
        })
    }

    pub(super) fn tool_import_eagle(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), true)?;
        let raw_source = arg_str(args, "source").ok_or_else(|| "missing `source`".to_owned())?;
        let source = self.resolve_read_path(raw_source, "source")?;
        let extract_dir = match arg_str(args, "extract_dir")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw_dir) => Some(self.resolve_write_dir_path(raw_dir, "extract_dir")?),
            None => None,
        };
        let skip_trashed = args
            .get("skip_trashed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let skip_smart_folders = args
            .get("no_smart_folders")
            .or_else(|| args.get("skip_smart_folders"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let options = EagleImportOptions {
            extract_dir,
            skip_trashed,
            skip_smart_folders,
        };

        block_on(async move {
            let mut catalog = catalog_ref.open().await?;
            let imported = catalog
                .import_eagle(&source, &options)
                .await
                .map_err(|e| e.to_string());
            let closed = catalog.close().await.map_err(|e| e.to_string());
            let report = imported?;
            closed?;

            let rejected: Vec<Value> = report
                .rejected
                .iter()
                .map(|r| {
                    json!({
                        "path": r.path.display().to_string(),
                        "reason": r.reason,
                    })
                })
                .collect();

            Ok(json!({
                "source_version": report.source_version,
                "imported": report.imported,
                "skipped_existing": report.skipped_existing,
                "trashed": report.trashed,
                "categories_created": report.categories_created,
                "smart_folders_created": report.smart_folders_created,
                "comments_imported": report.comments_imported,
                "warnings": report.warnings,
                "rejected": rejected,
            }))
        })
    }

    pub(super) fn tool_index_library(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), true)?;
        let limit = parse_optional_positive_usize(args, "limit", usize::MAX)?;

        block_on(async move {
            let mut catalog = catalog_ref.open().await?;
            let reconcile = catalog.reconcile_library().await.map_err(|e| e.to_string());
            let indexed = if reconcile.is_ok() {
                catalog
                    .index_unindexed(limit)
                    .await
                    .map_err(|e| e.to_string())
            } else {
                Ok(0)
            };
            let remaining = if indexed.is_ok() {
                catalog.unindexed_count().await.map_err(|e| e.to_string())
            } else {
                Ok(0)
            };
            let closed = catalog.close().await.map_err(|e| e.to_string());
            let reconcile = reconcile?;
            let indexed = indexed?;
            let remaining = remaining?;
            closed?;

            Ok(json!({
                "checked": reconcile.checked,
                "stale_metadata": reconcile.stale_metadata,
                "stale_ocr": reconcile.stale_ocr,
                "stale_semantic": reconcile.stale_semantic,
                "indexed": indexed,
                "remaining": remaining,
            }))
        })
    }

    pub(super) fn tool_run_ocr(&mut self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), true)?;
        let asset_id = parse_optional_uuid(args, "asset_id")?;
        let limit = parse_optional_positive_usize(args, "limit", 20)?.min(200);
        let max_pages =
            parse_optional_positive_usize(args, "max_pages", DEFAULT_BACKGROUND_PDF_MAX_PAGES)?
                .min(100);
        let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);

        if !ocrs_model_status().installed {
            return Err(
                "Local OCR models are not installed. Download them with user consent in AssetCraft Desktop or `assetcraft-cli ocr --download-models` first."
                    .to_owned(),
            );
        }
        let engine = self.ocr_engine()?;

        block_on(async {
            let mut catalog = catalog_ref.open().await?;
            if let Some(id) = asset_id {
                let text = catalog
                    .ocr_asset(id, engine, max_pages, force)
                    .await
                    .map_err(|e| e.to_string());
                let closed = catalog.close().await.map_err(|e| e.to_string());
                let text = text?;
                closed?;
                Ok(json!({
                    "asset_id": id.to_string(),
                    "ocr_text": text,
                }))
            } else {
                let _ = catalog
                    .reconcile_library()
                    .await
                    .map_err(|e| e.to_string())?;
                let report = catalog
                    .ocr_batch_report(engine, limit, max_pages, force)
                    .await
                    .map_err(|e| e.to_string());
                let remaining = if report.is_ok() {
                    catalog.ocr_pending_count().await.map_err(|e| e.to_string())
                } else {
                    Ok(0)
                };
                let closed = catalog.close().await.map_err(|e| e.to_string());
                let report = report?;
                let processed = report.processed_or_error().map_err(|e| e.to_string())?;
                let remaining = remaining?;
                closed?;
                let mut out = json!({
                    "processed": processed,
                    "remaining": remaining,
                });
                if let Some(first) = report.first_skip {
                    out["skipped"] = json!(report.skipped);
                    out["first_skipped_asset"] = json!(first);
                }
                if force && remaining > 0 {
                    out["continuation_hint"] = json!(
                        "Call run_ocr again with force=false to continue refreshing remaining assets."
                    );
                }
                Ok(out)
            }
        })
    }

    pub(super) fn tool_merge_duplicates(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), true)?;
        let keep_id = parse_required_uuid(args, "keep_asset_id")?;
        let raw_dups = arg_string_vec(args, "duplicate_asset_ids")?;
        if raw_dups.is_empty() {
            return Err("`duplicate_asset_ids` must contain at least one asset UUID".to_owned());
        }
        let mut duplicate_ids = Vec::with_capacity(raw_dups.len());
        for raw in raw_dups {
            let parsed = Uuid::parse_str(&raw)
                .map_err(|_| format!("invalid UUID `{raw}` in `duplicate_asset_ids`"))?;
            if parsed != keep_id && !duplicate_ids.contains(&parsed) {
                duplicate_ids.push(parsed);
            }
        }
        if duplicate_ids.is_empty() {
            return Err(
                "`duplicate_asset_ids` must contain at least one UUID different from `keep_asset_id`"
                    .to_owned(),
            );
        }
        let trash_duplicates = args
            .get("trash_duplicates")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        block_on(async move {
            let mut catalog = catalog_ref.open().await?;
            let merged = catalog
                .merge_duplicates(keep_id, &duplicate_ids, trash_duplicates)
                .await
                .map_err(|e| e.to_string());
            let closed = catalog.close().await.map_err(|e| e.to_string());
            merged?;
            closed?;
            Ok(json!({
                "keep_asset_id": keep_id.to_string(),
                "merged_count": duplicate_ids.len(),
                "trashed_duplicates": trash_duplicates,
            }))
        })
    }

    pub(super) fn tool_embed_library(&mut self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), true)?;
        let asset_id = parse_optional_uuid(args, "asset_id")?;
        let limit = parse_optional_positive_usize(args, "limit", 20)?.min(200);
        let profile = parse_profile_opt(arg_str(args, "model"))?;
        let device = parse_device_opt(arg_str(args, "device"))?;
        let _max_tokens =
            parse_optional_positive_usize(args, "max_tokens", DEFAULT_EG2_SOFT_TOKENS)?;

        if !semantic_model_status(profile).installed {
            return Err(format!(
                "{} semantic models are not installed. Install them in AssetCraft Desktop or `assetcraft-cli embed --download-models` first.",
                profile.display_name()
            ));
        }
        let engine = self.semantic_engine(profile, device)?;
        let model_id = engine.model_id().to_owned();

        block_on(async {
            let mut catalog = catalog_ref.open().await?;
            if let Some(id) = asset_id {
                let report = catalog
                    .embed_asset(id, engine)
                    .await
                    .map_err(|e| e.to_string());
                let closed = catalog.close().await.map_err(|e| e.to_string());
                let report = report?;
                closed?;
                Ok(json!({
                    "model_id": model_id,
                    "asset_id": id.to_string(),
                    "visual_embedded": report.visual_embedded,
                    "text_embedded": report.text_embedded,
                    "audio_embedded": report.audio_embedded,
                    "reused_by_hash": report.reused_by_hash,
                    "skipped": report.skipped,
                }))
            } else {
                let _ = catalog
                    .reconcile_library()
                    .await
                    .map_err(|e| e.to_string())?;
                let processed = catalog
                    .embed_unindexed(engine, limit)
                    .await
                    .map_err(|e| e.to_string());
                let remaining = if processed.is_ok() {
                    catalog
                        .semantic_pending_count(&model_id)
                        .await
                        .map_err(|e| e.to_string())
                } else {
                    Ok(0)
                };
                let closed = catalog.close().await.map_err(|e| e.to_string());
                let processed = processed?;
                let remaining = remaining?;
                closed?;
                Ok(json!({
                    "model_id": model_id,
                    "processed": processed,
                    "remaining": remaining,
                }))
            }
        })
    }

    pub(super) fn tool_add_watch_folder(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), true)?;
        let raw_folder = arg_str(args, "folder_path").ok_or("missing `folder_path`")?;
        let folder_path = self.resolve_read_dir_path(raw_folder, "folder_path")?;
        let category_id = parse_optional_uuid(args, "category_id")?;
        let recursive = args
            .get("recursive")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        block_on(async move {
            let mut catalog = catalog_ref.open().await?;
            let added = catalog
                .add_watch_folder(&folder_path, category_id, recursive)
                .await
                .map_err(|e| e.to_string());
            let closed = catalog.close().await.map_err(|e| e.to_string());
            let watch = added?;
            closed?;
            Ok(json!({ "watch_folder": watch_folder_json(&watch) }))
        })
    }

    pub(super) fn tool_remove_watch_folder(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), true)?;
        let watch_id = parse_required_uuid(args, "watch_id")?;

        block_on(async move {
            let mut catalog = catalog_ref.open().await?;
            let removed = catalog
                .remove_watch_folder(watch_id)
                .await
                .map_err(|e| e.to_string());
            let closed = catalog.close().await.map_err(|e| e.to_string());
            let removed = removed?;
            closed?;
            if !removed {
                return Err(format!("Watched folder `{watch_id}` not found"));
            }
            Ok(json!({
                "removed": true,
                "watch_id": watch_id.to_string(),
            }))
        })
    }

    pub(super) fn tool_scan_watch_folders(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), true)?;
        let target_id = parse_optional_uuid(args, "watch_id")?;

        block_on(async {
            let mut catalog = catalog_ref.open().await?;
            let watches = catalog
                .list_watch_folders()
                .await
                .map_err(|e| e.to_string());
            let watches = match watches {
                Ok(w) => w,
                Err(err) => {
                    let _ = catalog.close().await;
                    return Err(err);
                }
            };

            let selected: Vec<_> = match target_id {
                Some(id) => {
                    let found = watches.into_iter().find(|w| w.id == id);
                    match found {
                        Some(w) => vec![w],
                        None => {
                            let _ = catalog.close().await;
                            return Err(format!("Watched folder `{id}` not found"));
                        }
                    }
                }
                None => watches.into_iter().filter(|w| w.enabled).collect(),
            };

            for watch in &selected {
                if let Err(err) = self.ensure_read_dir_allowed(&watch.folder_path, "folder_path") {
                    let _ = catalog.close().await;
                    return Err(err);
                }
            }

            let mut results = Vec::with_capacity(selected.len());
            for watch in selected {
                match catalog.scan_watch_folder(watch.id).await {
                    Ok(summary) => results.push(json!({
                        "watch_id": summary.watch_id.to_string(),
                        "folder_path": summary.folder_path.display().to_string(),
                        "discovered": summary.discovered,
                        "imported": summary.imported,
                        "skipped": summary.skipped,
                        "indexed": summary.indexed,
                        "errors": summary.errors,
                    })),
                    Err(err) => results.push(json!({
                        "watch_id": watch.id.to_string(),
                        "folder_path": watch.folder_path.display().to_string(),
                        "discovered": 0,
                        "imported": 0,
                        "skipped": 0,
                        "indexed": 0,
                        "errors": [err.to_string()],
                    })),
                }
            }
            catalog.close().await.map_err(|e| e.to_string())?;
            Ok(json!({ "scans": results }))
        })
    }

    pub(super) fn tool_run_extension_action(&self, args: &Value) -> Result<Value, String> {
        let catalog_ref = self.resolve_catalog(arg_str(args, "catalog"), true)?;
        let ext_id = arg_str(args, "extension_id")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "missing required parameter `extension_id`".to_owned())?;
        let action_id = arg_str(args, "action_id")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "missing required parameter `action_id`".to_owned())?;
        let asset_ids = parse_target_asset_ids(args)?;
        let options: std::collections::BTreeMap<String, Value> = match args.get("options") {
            None | Some(Value::Null) => std::collections::BTreeMap::new(),
            Some(Value::Object(map)) => map.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            Some(_) => return Err("`options` must be a JSON object".to_owned()),
        };

        let root = assetcraft::default_extensions_dir()
            .ok_or_else(|| "Could not determine extensions directory".to_owned())?;
        let registry = assetcraft::discover_extensions(&root);
        let ext = registry
            .find(ext_id)
            .ok_or_else(|| format!("Extension `{ext_id}` not found"))?
            .clone();
        if !ext.enabled {
            return Err(format!("Extension `{ext_id}` is disabled"));
        }
        if ext
            .manifest
            .has_permission(assetcraft::ExtensionPermission::Network)
        {
            return Err(format!(
                "Extension `{ext_id}` declares `network` permission and cannot be run via MCP"
            ));
        }
        let action = ext
            .manifest
            .action(action_id)
            .ok_or_else(|| format!("Action `{action_id}` not found in extension `{ext_id}`"))?
            .clone();

        let explicit_output_dir = match arg_str(args, "output_dir") {
            Some(raw) => Some(self.resolve_write_dir_path(raw, "output_dir")?),
            None => None,
        };
        let needs_linked_write_pin = action.produces_files;

        block_on(async {
            if !asset_ids.is_empty() {
                catalog_ref.ensure_assets_exist(&asset_ids).await?;
            }
            let mut catalog = catalog_ref.open().await?;
            let mut explicit_pin: Option<assetcraft::CatalogRootPin> = None;
            let mut per_asset_pins: Option<
                std::collections::HashMap<Uuid, assetcraft::CatalogRootPin>,
            > = None;
            if catalog.library().kind == assetcraft::LibraryKind::Linked && needs_linked_write_pin {
                if let Some(dir) = &explicit_output_dir {
                    if let Err(err) = std::fs::create_dir_all(dir) {
                        let _ = catalog.close().await;
                        return Err(format!("Failed creating output_dir: {err}"));
                    }
                    match assetcraft::CatalogRootPin::open(dir) {
                        Ok(pin) => explicit_pin = Some(pin),
                        Err(err) => {
                            let _ = catalog.close().await;
                            return Err(format!("Could not pin output directory: {err}"));
                        }
                    }
                } else {
                    let mut map = std::collections::HashMap::new();
                    for &id in &asset_ids {
                        if let Ok(Some((asset, _))) = catalog.asset(id).await
                            && let Some(parent) = asset.path.parent()
                        {
                            let parent_str = parent.to_string_lossy();
                            let verified =
                                match self.resolve_write_dir_path(&parent_str, "output_dir") {
                                    Ok(p) => p,
                                    Err(err) => {
                                        let _ = catalog.close().await;
                                        return Err(err);
                                    }
                                };
                            match assetcraft::CatalogRootPin::open(&verified) {
                                Ok(pin) => {
                                    map.insert(id, pin);
                                }
                                Err(err) => {
                                    let _ = catalog.close().await;
                                    return Err(format!("Could not pin output directory: {err}"));
                                }
                            }
                        }
                    }
                    if map.is_empty() {
                        let _ = catalog.close().await;
                        return Err(
                            "Linked output requires `output_dir` inside --automation-write-root"
                                .to_owned(),
                        );
                    }
                    per_asset_pins = Some(map);
                }
            }
            let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let outcome = assetcraft::run_extension_action_on_catalog(
                &mut catalog,
                &ext,
                action_id,
                &asset_ids,
                options,
                explicit_output_dir.as_deref(),
                explicit_pin.as_ref(),
                per_asset_pins.as_ref(),
                cancel,
                &mut |_| {},
            )
            .await
            .map_err(|e| e.to_string());
            let closed = catalog.close().await.map_err(|e| e.to_string());
            let report = outcome?;
            closed?;
            Ok(json!({
                "extension_id": ext_id,
                "action_id": action_id,
                "message": report.message,
                "imported_asset_ids": report.imported_asset_ids.iter().map(ToString::to_string).collect::<Vec<_>>(),
                "updated_asset_ids": report.updated_asset_ids.iter().map(ToString::to_string).collect::<Vec<_>>(),
                "saved_paths": report.saved_paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
                "rejected_files": report.rejected_files,
            }))
        })
    }
}
