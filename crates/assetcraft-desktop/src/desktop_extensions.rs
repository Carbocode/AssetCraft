use super::*;
use assetcraft::{
    ActionCapability, ExtensionRegistry, FieldKind, FieldSchema, InstalledExtension,
    SourceAuthMode, SourceAuthStart, SourceAuthStatus, SourceCapability, SourceItem,
    default_extensions_dir, discover_extensions, load_extensions_state, save_extensions_state,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Clone)]
pub(super) struct ExtensionsManagerDialog {
    pub(super) registry: ExtensionRegistry,
    pub(super) editing_settings_for: Option<String>,
    pub(super) settings_draft: BTreeMap<String, String>,
    pub(super) status: Option<String>,
}

impl ExtensionsManagerDialog {
    pub(super) fn open() -> Self {
        let root = default_extensions_dir().unwrap_or_else(|| PathBuf::from("extensions"));
        let registry = discover_extensions(&root);
        Self {
            registry,
            editing_settings_for: None,
            settings_draft: BTreeMap::new(),
            status: None,
        }
    }

    pub(super) fn reload(&mut self) {
        self.registry = discover_extensions(&self.registry.root_dir);
    }
}

#[derive(Clone)]
pub(super) struct ExtensionActionDialog {
    pub(super) catalog_path: PathBuf,
    pub(super) extension: InstalledExtension,
    pub(super) action: ActionCapability,
    pub(super) asset_ids: Vec<Uuid>,
    pub(super) option_values: BTreeMap<String, String>,
}

impl ExtensionActionDialog {
    pub(super) fn new(
        catalog_path: PathBuf,
        extension: InstalledExtension,
        action: ActionCapability,
        asset_ids: Vec<Uuid>,
    ) -> Self {
        let option_values = initial_field_strings(&action.options, &BTreeMap::new());
        Self {
            catalog_path,
            extension,
            action,
            asset_ids,
            option_values,
        }
    }
}

#[derive(Clone)]
pub(super) struct ExtensionSourcesDialog {
    pub(super) catalog_path: PathBuf,
    pub(super) library_id: Uuid,
    pub(super) library_kind: LibraryKind,
    pub(super) selected_source_idx: usize,
    pub(super) generation: u64,
    pub(super) active_source_key: Option<(String, String)>,
    pub(super) query: String,
    pub(super) filter_values: BTreeMap<String, String>,
    pub(super) items: Vec<SourceItem>,
    pub(super) selected_variants: BTreeMap<String, String>,
    pub(super) linked_dest_dir: Option<PathBuf>,
    pub(super) auth_status: Option<SourceAuthStatus>,
    pub(super) auth_start: Option<SourceAuthStart>,
    pub(super) auth_code_input: String,
    pub(super) status: Option<String>,
}

impl ExtensionSourcesDialog {
    pub(super) fn new(
        catalog_path: PathBuf,
        library_id: Uuid,
        library_kind: LibraryKind,
        registry: &ExtensionRegistry,
    ) -> Self {
        let mut dialog = Self {
            catalog_path,
            library_id,
            library_kind,
            selected_source_idx: 0,
            generation: 0,
            active_source_key: None,
            query: String::new(),
            filter_values: BTreeMap::new(),
            items: Vec::new(),
            selected_variants: BTreeMap::new(),
            linked_dest_dir: None,
            auth_status: None,
            auth_start: None,
            auth_code_input: String::new(),
            status: None,
        };
        dialog.sync_selected_source(registry);
        dialog
    }

    pub(super) fn sync_selected_source(&mut self, registry: &ExtensionRegistry) {
        self.generation = self.generation.saturating_add(1);
        let sources = registry.enabled_sources();
        if sources.is_empty() {
            self.selected_source_idx = 0;
            self.active_source_key = None;
            self.filter_values.clear();
            self.linked_dest_dir = None;
            return;
        }
        if self.selected_source_idx >= sources.len() {
            self.selected_source_idx = 0;
        }
        let (ext, source) = sources[self.selected_source_idx];
        self.active_source_key = Some((ext.manifest.id.clone(), source.id.clone()));
        self.filter_values = initial_field_strings(&source.filters, &BTreeMap::new());
        self.linked_dest_dir = load_extensions_state(&registry.root_dir)
            .ok()
            .and_then(|state| {
                state
                    .source_download_dir(self.library_id, &ext.manifest.id, &source.id)
                    .map(Path::to_path_buf)
            });
        self.auth_status = None;
        self.auth_start = None;
        self.auth_code_input.clear();
    }
}

pub(super) fn initial_field_strings(
    fields: &[FieldSchema],
    saved: &BTreeMap<String, Value>,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for field in fields {
        let val = saved.get(&field.key).or(field.default.as_ref());
        let text = match val {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Bool(b)) => b.to_string(),
            Some(Value::Number(n)) => n.to_string(),
            _ => match field.kind {
                FieldKind::Bool => "false".to_owned(),
                FieldKind::Select => field
                    .options
                    .first()
                    .map(|opt| opt.value.clone())
                    .unwrap_or_default(),
                _ => String::new(),
            },
        };
        out.insert(field.key.clone(), text);
    }
    out
}

pub(super) fn field_strings_to_json(
    fields: &[FieldSchema],
    values: &BTreeMap<String, String>,
) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    for field in fields {
        let raw = values
            .get(&field.key)
            .map(String::as_str)
            .unwrap_or_default();
        let val = match field.kind {
            FieldKind::Bool => Value::Bool(raw.eq_ignore_ascii_case("true")),
            FieldKind::Number => raw
                .trim()
                .parse::<f64>()
                .ok()
                .and_then(serde_json::Number::from_f64)
                .map(Value::Number)
                .unwrap_or_else(|| Value::String(raw.to_owned())),
            _ => Value::String(raw.to_owned()),
        };
        out.insert(field.key.clone(), val);
    }
    out
}

fn render_declarative_fields(
    ui: &mut Ui,
    fields: &[FieldSchema],
    values: &mut BTreeMap<String, String>,
) {
    for field in fields {
        let entry = values.entry(field.key.clone()).or_default();
        match field.kind {
            FieldKind::Bool => {
                let mut checked = entry.eq_ignore_ascii_case("true");
                let prev = checked;
                Checkbox::new(Bind::bound(&mut checked))
                    .label(field.label.clone())
                    .show(ui);
                if checked != prev {
                    *entry = checked.to_string();
                }
            }
            FieldKind::Select => {
                ui.horizontal(|ui| {
                    Text::new(format!("{}:", field.label))
                        .role(TypeRole::Caption)
                        .show(ui);
                    for opt in &field.options {
                        let active = *entry == opt.value;
                        let label = if active {
                            format!("• {}", opt.label)
                        } else {
                            opt.label.clone()
                        };
                        if Button::new(label).size(ControlSize::Sm).show(ui).clicked() {
                            *entry = opt.value.clone();
                        }
                    }
                });
            }
            FieldKind::Secret => {
                Text::new(field.label.clone())
                    .role(TypeRole::Caption)
                    .show(ui);
                ui.add(craft::egui::TextEdit::singleline(entry).password(true));
            }
            _ => {
                Text::new(field.label.clone())
                    .role(TypeRole::Caption)
                    .show(ui);
                ui.text_edit_singleline(entry);
            }
        }
        if !field.description.is_empty() {
            Text::new(field.description.clone())
                .role(TypeRole::Caption)
                .shade(Shade::Muted)
                .show(ui);
        }
    }
}

impl Desktop {
    pub(super) fn reload_extensions_registry(&mut self) {
        let root = default_extensions_dir().unwrap_or_else(|| PathBuf::from("extensions"));
        self.extensions_registry = discover_extensions(&root);
    }

    pub(super) fn extensions_manager_dialog(&mut self, ui: &mut Ui) {
        let Some(mut dialog) = self.extensions_dialog.take() else {
            return;
        };
        let mut open = true;
        let mut open_folder = false;
        let mut reload_now = false;
        let mut toggle_ext: Option<(String, String, bool)> = None;
        let mut save_settings: Option<(String, String, BTreeMap<String, Value>)> = None;

        let shown = Dialog::prompt(Word::plain("Extensions"))
            .opened(Bind::bound(&mut open))
            .buttons([FooterButton::new(Word::plain("Close"), DialogRole::Cancel)])
            .show(ui, |ui, _| {
                ui.horizontal(|ui| {
                    Text::new(format!(
                        "Extension API v{} · {}",
                        assetcraft::EXTENSION_API_VERSION,
                        dialog.registry.root_dir.display()
                    ))
                    .role(TypeRole::Caption)
                    .shade(Shade::Muted)
                    .show(ui);
                    if Button::new(Word::plain("Open folder"))
                        .size(ControlSize::Sm)
                        .show(ui)
                        .clicked()
                    {
                        open_folder = true;
                    }
                    if Button::new(Word::plain("Reload"))
                        .size(ControlSize::Sm)
                        .show(ui)
                        .clicked()
                    {
                        reload_now = true;
                    }
                });
                Divider::horizontal().show(ui);

                if let Some(status) = &dialog.status {
                    Text::new(status.clone())
                        .role(TypeRole::Caption)
                        .show(ui);
                }

                if dialog.registry.extensions.is_empty() {
                    Text::new(Word::plain(
                        "No third-party extensions installed yet. Place extension folders containing a manifest.json inside the extensions directory and click Reload.",
                    ))
                    .shade(Shade::Muted)
                    .show(ui);
                } else {
                    craft::egui::ScrollArea::vertical()
                        .max_height(360.0)
                        .show(ui, |ui| {
                            for ext in &dialog.registry.extensions {
                                ui.group(|ui| {
                                    ui.horizontal(|ui| {
                                        Text::new(format!(
                                            "{} v{}",
                                            ext.manifest.name, ext.manifest.version
                                        ))
                                        .show(ui);
                                        Text::new(format!("(API {})", ext.manifest.api_version))
                                            .role(TypeRole::Caption)
                                            .shade(Shade::Muted)
                                            .show(ui);
                                        let mut enabled = ext.enabled;
                                        let prev = enabled;
                                        Checkbox::new(Bind::bound(&mut enabled))
                                            .label(Word::plain("Enabled"))
                                            .show(ui);
                                        if enabled != prev {
                                            toggle_ext = Some((
                                                ext.manifest.id.clone(),
                                                ext.fingerprint.clone(),
                                                enabled,
                                            ));
                                        }
                                    });
                                    if !ext.manifest.description.is_empty() {
                                        Text::new(ext.manifest.description.clone())
                                            .role(TypeRole::Caption)
                                            .shade(Shade::Muted)
                                            .show(ui);
                                    }
                                    let perms: Vec<&str> = ext
                                        .manifest
                                        .permissions
                                        .iter()
                                        .map(|p| p.label())
                                        .collect();
                                    Text::new(format!(
                                        "ID: {} · Permissions: {}",
                                        ext.manifest.id,
                                        if perms.is_empty() {
                                            "None".to_owned()
                                        } else {
                                            perms.join(", ")
                                        }
                                    ))
                                    .role(TypeRole::Caption)
                                    .shade(Shade::Muted)
                                    .show(ui);

                                    if !ext.manifest.settings.is_empty() {
                                        let is_editing = dialog.editing_settings_for.as_deref()
                                            == Some(ext.manifest.id.as_str());
                                        let btn_label = if is_editing {
                                            Word::plain("Hide settings")
                                        } else {
                                            Word::plain("Settings…")
                                        };
                                        if Button::new(btn_label)
                                            .size(ControlSize::Sm)
                                            .show(ui)
                                            .clicked()
                                        {
                                            if is_editing {
                                                dialog.editing_settings_for = None;
                                            } else {
                                                dialog.editing_settings_for =
                                                    Some(ext.manifest.id.clone());
                                                dialog.settings_draft = initial_field_strings(
                                                    &ext.manifest.settings,
                                                    &ext.settings,
                                                );
                                            }
                                        }
                                        if is_editing {
                                            render_declarative_fields(
                                                ui,
                                                &ext.manifest.settings,
                                                &mut dialog.settings_draft,
                                            );
                                            if Button::new(Word::plain("Save settings"))
                                                .size(ControlSize::Sm)
                                                .show(ui)
                                                .clicked()
                                            {
                                                let parsed = field_strings_to_json(
                                                    &ext.manifest.settings,
                                                    &dialog.settings_draft,
                                                );
                                                save_settings = Some((
                                                    ext.manifest.id.clone(),
                                                    ext.fingerprint.clone(),
                                                    parsed,
                                                ));
                                            }
                                        }
                                    }
                                });
                            }
                        });
                }

                if !dialog.registry.errors.is_empty() {
                    Divider::horizontal().show(ui);
                    Text::new(Word::plain("Invalid extensions:"))
                        .role(TypeRole::Caption)
                        .show(ui);
                    for err in &dialog.registry.errors {
                        Text::new(format!("{}: {}", err.dir.display(), err.message))
                            .role(TypeRole::Caption)
                            .shade(Shade::Muted)
                            .show(ui);
                    }
                }
            });

        if open_folder {
            let _ = std::fs::create_dir_all(&dialog.registry.root_dir);
            self.browse_directory(dialog.registry.root_dir.clone());
        }
        if let Some((ext_id, fingerprint, enabled)) = toggle_ext {
            match load_extensions_state(&dialog.registry.root_dir) {
                Ok(mut state) => {
                    state.set_enabled_for(&ext_id, &fingerprint, enabled);
                    match save_extensions_state(&dialog.registry.root_dir, &state) {
                        Ok(()) => {
                            dialog.reload();
                            self.extensions_registry = dialog.registry.clone();
                            dialog.status = Some(format!(
                                "{} `{ext_id}`",
                                if enabled { "Enabled" } else { "Disabled" }
                            ));
                        }
                        Err(err) => {
                            dialog.status = Some(format!("Failed saving extension state: {err}"));
                        }
                    }
                }
                Err(err) => {
                    dialog.status = Some(format!(
                        "Cannot modify extensions while state file is unreadable: {err}"
                    ));
                }
            }
        }
        if let Some((ext_id, fingerprint, values)) = save_settings {
            match load_extensions_state(&dialog.registry.root_dir) {
                Ok(mut state) => {
                    state.set_settings_for(&ext_id, &fingerprint, values);
                    match save_extensions_state(&dialog.registry.root_dir, &state) {
                        Ok(()) => {
                            dialog.reload();
                            self.extensions_registry = dialog.registry.clone();
                            dialog.editing_settings_for = None;
                            dialog.status = Some(format!("Saved settings for `{ext_id}`"));
                        }
                        Err(err) => {
                            dialog.status = Some(format!("Failed saving settings: {err}"));
                        }
                    }
                }
                Err(err) => {
                    dialog.status = Some(format!(
                        "Cannot save settings while state file is unreadable: {err}"
                    ));
                }
            }
        }
        if reload_now {
            dialog.reload();
            self.extensions_registry = dialog.registry.clone();
            dialog.status = Some("Reloaded extensions".to_owned());
        }

        if shown.output.closed.is_none() {
            self.extensions_dialog = Some(dialog);
        }
    }

    pub(super) fn extension_action_dialog(&mut self, ui: &mut Ui) {
        let Some(mut dialog) = self.extension_action_dialog.take() else {
            return;
        };
        let mut open = true;
        let title = format!(
            "{} — {}",
            dialog.extension.manifest.name, dialog.action.label
        );
        let shown = Dialog::prompt(title)
            .opened(Bind::bound(&mut open))
            .buttons([
                FooterButton::new(Word::plain("Run"), DialogRole::Accept),
                FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel),
            ])
            .show(ui, |ui, _| {
                if !dialog.action.description.is_empty() {
                    Text::new(dialog.action.description.clone())
                        .role(TypeRole::Caption)
                        .shade(Shade::Muted)
                        .show(ui);
                }
                Text::new(format!("Selected assets: {}", dialog.asset_ids.len()))
                    .role(TypeRole::Caption)
                    .show(ui);
                if !dialog.action.options.is_empty() {
                    Divider::horizontal().show(ui);
                    render_declarative_fields(
                        ui,
                        &dialog.action.options,
                        &mut dialog.option_values,
                    );
                }
            });

        if shown.output.closed.is_some() {
            if shown.output.picked == Some(0) && self.idle() {
                let options = field_strings_to_json(&dialog.action.options, &dialog.option_values);
                self.submit(
                    Operation::RunExtensionAction {
                        catalog: dialog.catalog_path,
                        extension: dialog.extension,
                        action_id: dialog.action.id,
                        asset_ids: dialog.asset_ids,
                        options,
                        browse: self.browse.clone(),
                    },
                    Word::plain("Running extension…"),
                );
            }
        } else {
            self.extension_action_dialog = Some(dialog);
        }
    }

    pub(super) fn extension_sources_dialog(&mut self, ui: &mut Ui) {
        let Some(mut dialog) = self.extension_sources_dialog.take() else {
            return;
        };
        let mut open = true;
        let idle = self.idle();
        let sources: Vec<(InstalledExtension, SourceCapability)> = self
            .extensions_registry
            .enabled_sources()
            .into_iter()
            .map(|(ext, src)| (ext.clone(), src.clone()))
            .collect();

        let mut pick_dest_folder = false;
        let mut run_search: Option<(InstalledExtension, String, String, BTreeMap<String, Value>)> =
            None;
        let mut run_auth_start: Option<(InstalledExtension, String)> = None;
        let mut run_auth_complete: Option<(InstalledExtension, String, String)> = None;
        struct PendingSourceImport {
            extension: InstalledExtension,
            source_id: String,
            item_id: String,
            variant_id: Option<String>,
            linked_dest_dir: Option<PathBuf>,
        }
        let mut run_import: Option<PendingSourceImport> = None;

        let shown = Dialog::prompt(Word::plain("Browse Extension Sources"))
            .opened(Bind::bound(&mut open))
            .buttons([FooterButton::new(Word::plain("Close"), DialogRole::Cancel)])
            .show(ui, |ui, _| {
                if sources.is_empty() {
                    Text::new(Word::plain(
                        "No enabled source extensions. Enable a source extension in Extensions first.",
                    ))
                    .shade(Shade::Muted)
                    .show(ui);
                    return;
                }
                if dialog.selected_source_idx >= sources.len() {
                    dialog.selected_source_idx = 0;
                }
                ui.horizontal(|ui| {
                    for (idx, (ext, src)) in sources.iter().enumerate() {
                        let active = idx == dialog.selected_source_idx;
                        let label = if active {
                            format!("• {} · {}", ext.manifest.name, src.label)
                        } else {
                            format!("{} · {}", ext.manifest.name, src.label)
                        };
                        if Button::new(label).size(ControlSize::Sm).show(ui).clicked() {
                            dialog.selected_source_idx = idx;
                            dialog.sync_selected_source(&self.extensions_registry);
                            dialog.items.clear();
                        }
                    }
                });

                let (ext, src) = sources[dialog.selected_source_idx].clone();
                if src.auth != SourceAuthMode::None {
                    ui.horizontal(|ui| {
                        let auth_text = match &dialog.auth_status {
                            Some(st) if st.authenticated => format!(
                                "Signed in{}",
                                st.account
                                    .as_deref()
                                    .map(|a| format!(" as {a}"))
                                    .unwrap_or_default()
                            ),
                            _ => "Sign-in required for owned/protected assets".to_owned(),
                        };
                        Text::new(auth_text).role(TypeRole::Caption).show(ui);
                        if Button::new(Word::plain("Sign in…"))
                            .size(ControlSize::Sm)
                            .enabled(idle)
                            .show(ui)
                            .clicked()
                        {
                            run_auth_start = Some((ext.clone(), src.id.clone()));
                        }
                    });
                    if let Some(start) = &dialog.auth_start {
                        if let Some(url) = &start.auth_url
                            && Button::new(Word::plain("Open sign-in page"))
                                .size(ControlSize::Sm)
                                .show(ui)
                                .clicked()
                        {
                            ui.ctx().open_url(craft::egui::OpenUrl::new_tab(url.clone()));
                        }
                        if !start.instructions.is_empty() {
                            Text::new(start.instructions.clone())
                                .role(TypeRole::Caption)
                                .shade(Shade::Muted)
                                .show(ui);
                        }
                        ui.horizontal(|ui| {
                            ui.add(
                                craft::egui::TextEdit::singleline(&mut dialog.auth_code_input)
                                    .password(true)
                                    .hint_text("Paste authorization code or token"),
                            );
                            if Button::new(Word::plain("Submit"))
                                .size(ControlSize::Sm)
                                .enabled(idle && !dialog.auth_code_input.trim().is_empty())
                                .show(ui)
                                .clicked()
                            {
                                run_auth_complete = Some((
                                    ext.clone(),
                                    src.id.clone(),
                                    dialog.auth_code_input.trim().to_owned(),
                                ));
                            }
                        });
                    }
                }

                if dialog.library_kind == LibraryKind::Linked {
                    ui.horizontal(|ui| {
                        let dest_label = dialog
                            .linked_dest_dir
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| "Not chosen yet".to_owned());
                        Text::new(format!("Save folder (Linked): {dest_label}"))
                            .role(TypeRole::Caption)
                            .show(ui);
                        if Button::new(Word::plain("Choose folder…"))
                            .size(ControlSize::Sm)
                            .show(ui)
                            .clicked()
                        {
                            pick_dest_folder = true;
                        }
                    });
                }

                ui.horizontal(|ui| {
                    ui.text_edit_singleline(&mut dialog.query);
                    if Button::new(Word::plain("Search"))
                        .size(ControlSize::Sm)
                        .enabled(idle)
                        .show(ui)
                        .clicked()
                    {
                        let filters = field_strings_to_json(&src.filters, &dialog.filter_values);
                        run_search =
                            Some((ext.clone(), src.id.clone(), dialog.query.clone(), filters));
                    }
                });
                if !src.filters.is_empty() {
                    render_declarative_fields(ui, &src.filters, &mut dialog.filter_values);
                }

                if let Some(status) = &dialog.status {
                    Text::new(status.clone())
                        .role(TypeRole::Caption)
                        .show(ui);
                }

                Divider::horizontal().show(ui);
                craft::egui::ScrollArea::vertical()
                    .max_height(320.0)
                    .show(ui, |ui| {
                        if dialog.items.is_empty() {
                            Text::new(Word::plain("Run a search to browse available assets."))
                                .shade(Shade::Muted)
                                .show(ui);
                        }
                        for item in &dialog.items {
                            ui.group(|ui| {
                                ui.horizontal(|ui| {
                                    Text::new(item.title.clone()).show(ui);
                                    if let Some(lic) = &item.license {
                                        Text::new(format!("({lic})"))
                                            .role(TypeRole::Caption)
                                            .shade(Shade::Muted)
                                            .show(ui);
                                    }
                                });
                                if let Some(summary) = &item.summary {
                                    Text::new(summary.clone())
                                        .role(TypeRole::Caption)
                                        .shade(Shade::Muted)
                                        .show(ui);
                                }
                                ui.horizontal(|ui| {
                                    let chosen_variant = dialog
                                        .selected_variants
                                        .entry(item.id.clone())
                                        .or_insert_with(|| {
                                            item.variants
                                                .first()
                                                .map(|v| v.id.clone())
                                                .unwrap_or_default()
                                        });
                                    for v in &item.variants {
                                        let active = *chosen_variant == v.id;
                                        let label = if active {
                                            format!("• {}", v.label)
                                        } else {
                                            v.label.clone()
                                        };
                                        if Button::new(label).size(ControlSize::Sm).show(ui).clicked()
                                        {
                                            *chosen_variant = v.id.clone();
                                        }
                                    }
                                    let can_import = idle
                                        && (dialog.library_kind == LibraryKind::Managed
                                            || dialog.linked_dest_dir.is_some());
                                    if Button::new(Word::plain("Download & Import"))
                                        .size(ControlSize::Sm)
                                        .enabled(can_import)
                                        .show(ui)
                                        .clicked()
                                    {
                                        let variant = (!chosen_variant.is_empty())
                                            .then(|| chosen_variant.clone());
                                        run_import = Some(PendingSourceImport {
                                            extension: ext.clone(),
                                            source_id: src.id.clone(),
                                            item_id: item.id.clone(),
                                            variant_id: variant,
                                            linked_dest_dir: dialog.linked_dest_dir.clone(),
                                        });
                                    }
                                });
                            });
                        }
                    });
            });

        if pick_dest_folder {
            self.pick(
                Pick::ExtensionSourceDest,
                PickRequest::folder("ext-source-dest").title("Choose download folder"),
            );
        }
        if let Some((ext, source_id)) = run_auth_start {
            self.submit(
                Operation::ExtensionSourceAuthStart {
                    extension: ext,
                    source_id,
                    generation: dialog.generation,
                },
                Word::plain("Starting extension sign-in…"),
            );
        }
        if let Some((ext, source_id, code)) = run_auth_complete {
            self.submit(
                Operation::ExtensionSourceAuthComplete {
                    extension: ext,
                    source_id,
                    code,
                    generation: dialog.generation,
                },
                Word::plain("Completing extension sign-in…"),
            );
        }
        if let Some((ext, source_id, query, filters)) = run_search {
            self.submit(
                Operation::SearchExtensionSource {
                    extension: ext,
                    source_id,
                    query,
                    filters,
                    generation: dialog.generation,
                },
                Word::plain("Searching extension source…"),
            );
        }
        if let Some(PendingSourceImport {
            extension: ext,
            source_id,
            item_id,
            variant_id,
            linked_dest_dir,
        }) = run_import
        {
            if let Some(dest) = &linked_dest_dir
                && let Ok(mut state) = load_extensions_state(&self.extensions_registry.root_dir)
            {
                state.set_source_download_dir(
                    dialog.library_id,
                    &ext.manifest.id,
                    &source_id,
                    dest.clone(),
                );
                let _ = save_extensions_state(&self.extensions_registry.root_dir, &state);
            }
            self.submit(
                Operation::ImportFromExtensionSource {
                    catalog: dialog.catalog_path.clone(),
                    extension: ext,
                    source_id,
                    item_id,
                    variant_id,
                    linked_dest_dir,
                    browse: self.browse.clone(),
                },
                Word::plain("Downloading & importing from source…"),
            );
        }

        if shown.output.closed.is_none() {
            self.extension_sources_dialog = Some(dialog);
        }
    }
}
