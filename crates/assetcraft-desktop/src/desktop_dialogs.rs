use super::*;

impl Desktop {
    pub(super) fn missing_recent_catalogs_dialog(&mut self, ui: &mut Ui) {
        let count = self.missing_recent_catalogs.len();
        if count == 0 {
            return;
        }
        let idle = self.catalog_idle();
        let mut open = true;
        let shown = Dialog::prompt(Word::plain("Missing recent libraries"))
            .id_salt("missing-recent-catalogs")
            .opened(Bind::bound(&mut open))
            .buttons([
                FooterButton::new(Word::plain("Remove references"), DialogRole::Accept)
                    .enabled(idle),
                FooterButton::new(Word::plain("Keep references"), DialogRole::Cancel),
            ])
            .show(ui, |ui, _| {
                Text::new(if count == 1 {
                    "One recent library is missing its catalog file.".to_owned()
                } else {
                    format!("{count} recent libraries are missing their catalog files.")
                })
                .show(ui);
                Text::new(Word::plain(
                    "Remove the missing entries from the library list?",
                ))
                .show(ui);
            });
        if shown.output.closed.is_some() {
            let paths = std::mem::take(&mut self.missing_recent_catalogs);
            if shown.output.picked == Some(0) && idle {
                self.submit(
                    Operation::ForgetMissingLibraries(paths),
                    Word::plain("Removing missing library references…"),
                );
            }
        }
    }

    pub(super) fn import_options_dialog(&mut self, ui: &mut Ui) {
        let Some(draft) = &self.import_draft else {
            return;
        };
        let count = draft.paths.len();
        let mut open = true;
        let shown = Dialog::prompt(Word::plain("Import into Managed library"))
            .opened(Bind::bound(&mut open))
            .buttons([
                FooterButton::new(Word::plain("Import"), DialogRole::Accept),
                FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel),
            ])
            .show(ui, |ui, _| {
                Text::new(format!("Files selected: {count}")).show(ui);
                Checkbox::new(Bind::bound(&mut self.trash_import_originals))
                    .label(Word::plain("Move originals to system Trash after import"))
                    .show(ui);
                Text::new(Word::plain(
                    "Moving originals to Trash may break links from other catalogs.",
                ))
                .role(TypeRole::Caption)
                .show(ui);
            });
        if shown.output.closed.is_some()
            && let Some(draft) = self.import_draft.take()
            && shown.output.picked == Some(0)
        {
            self.submit(
                Operation::Add(draft, self.trash_import_originals),
                Word::plain("Adding files…"),
            );
        }
    }

    pub(super) fn category_delete_dialog(&mut self, ui: &mut Ui) {
        let category = self
            .delete_category
            .and_then(|id| self.categories.iter().find(|category| category.id == id));
        let mut open = category.is_some();
        let buttons = [
            FooterButton::new(Word::plain("Delete category"), DialogRole::Accept),
            FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel),
        ];
        let shown = Dialog::prompt(Word::plain("Delete category"))
            .opened(Bind::bound(&mut open))
            .buttons(buttons)
            .show(ui, |ui, _| {
                if let Some(category) = category {
                    Text::new(format!("Delete “{}”?", category.name)).show(ui);
                    if self
                        .categories
                        .iter()
                        .any(|child| child.parent == Some(category.id))
                    {
                        Text::new(Word::plain("Its subcategories will also be deleted.")).show(ui);
                    }
                    Text::new(Word::plain("The assets will stay in the library.")).show(ui);
                }
            });
        if shown.output.closed.is_some() {
            if shown.output.picked == Some(0)
                && self.idle()
                && let (Some(id), Some(library)) = (self.delete_category, &self.library)
            {
                self.submit(
                    Operation::DeleteCategory(library.path.clone(), id, self.browse.clone()),
                    Word::plain("Deleting category…"),
                );
            }
            self.delete_category = None;
        }
    }

    pub(super) fn smart_folder_dialog(&mut self, ui: &mut Ui) {
        let idle = self.idle();
        let Some(mut draft) = self.smart_folder_draft.take() else {
            return;
        };
        let mut open = true;
        let title = if draft.editing.is_some() {
            Word::plain("Edit Smart Folder")
        } else {
            Word::plain("New Smart Folder")
        };
        let accept_label = if draft.editing.is_some() {
            Word::plain("Save")
        } else {
            Word::plain("Create")
        };
        let buttons = [
            FooterButton::new(accept_label, DialogRole::Accept)
                .enabled(idle && !draft.name.trim().is_empty()),
            FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel),
        ];
        let shown = Dialog::prompt(title)
            .opened(Bind::bound(&mut open))
            .buttons(buttons)
            .show(ui, |ui, _| {
                ui.set_min_width(460.0);
                ui.set_max_width(500.0);

                Text::new(Word::plain("Name"))
                    .role(TypeRole::Caption)
                    .shade(Shade::Muted)
                    .show(ui);
                TextField::new(Word::plain("Name"), Bind::bound(&mut draft.name))
                    .placeholder(Word::plain("e.g. Transparent PNGs"))
                    .sizing(Sizing::FillWidth)
                    .enabled(idle)
                    .show(ui);

                ui.add_space(6.0);
                Text::new(Word::plain("Search text (optional)"))
                    .role(TypeRole::Caption)
                    .shade(Shade::Muted)
                    .show(ui);
                TextField::new(Word::plain("Search text"), Bind::bound(&mut draft.query))
                    .placeholder(Word::plain("Keywords, filename, notes, or text"))
                    .sizing(Sizing::FillWidth)
                    .enabled(idle)
                    .show(ui);

                ui.add_space(6.0);
                Text::new(Word::plain("Source URL contains (optional)"))
                    .role(TypeRole::Caption)
                    .shade(Shade::Muted)
                    .show(ui);
                TextField::new(
                    Word::plain("Source URL contains"),
                    Bind::bound(&mut draft.source_url_contains),
                )
                .placeholder(Word::plain("e.g. unsplash.com"))
                .sizing(Sizing::FillWidth)
                .enabled(idle)
                .show(ui);

                ui.add_space(8.0);
                Text::new(Word::plain("Filters"))
                    .role(TypeRole::SectionCaption)
                    .shade(Shade::Muted)
                    .show(ui);
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    let include_label = if draft.include_tags.is_empty() {
                        "Include tags: Any".to_owned()
                    } else {
                        format!("Include tags ({})", draft.include_tags.len())
                    };
                    let include_btn = Button::new(include_label)
                        .size(ControlSize::Sm)
                        .enabled(idle && !self.organization.tags.is_empty())
                        .show(ui);
                    let _ = Menu::new(Word::plain("Include tags"))
                        .opened_by(&include_btn, Trigger::Click)
                        .show(ui, |ui, _| {
                            if !draft.include_tags.is_empty()
                                && MenuItem::new(Word::plain("Clear included tags"))
                                    .show(ui)
                                    .ran
                            {
                                draft.include_tags.clear();
                            }
                            for tag in self.organization.tags.keys() {
                                let selected = draft.include_tags.contains(tag);
                                if MenuItem::new(tag.clone())
                                    .icon(tag_icon(&self.organization.tag_infos, tag))
                                    .check(selected)
                                    .show(ui)
                                    .ran
                                {
                                    if selected {
                                        draft.include_tags.remove(tag);
                                    } else {
                                        draft.exclude_tags.remove(tag);
                                        draft.include_tags.insert(tag.clone());
                                    }
                                }
                            }
                        });

                    let exclude_label = if draft.exclude_tags.is_empty() {
                        "Exclude tags: None".to_owned()
                    } else {
                        format!("Exclude tags ({})", draft.exclude_tags.len())
                    };
                    let exclude_btn = Button::new(exclude_label)
                        .size(ControlSize::Sm)
                        .enabled(idle && !self.organization.tags.is_empty())
                        .show(ui);
                    let _ = Menu::new(Word::plain("Exclude tags"))
                        .opened_by(&exclude_btn, Trigger::Click)
                        .show(ui, |ui, _| {
                            if !draft.exclude_tags.is_empty()
                                && MenuItem::new(Word::plain("Clear excluded tags"))
                                    .show(ui)
                                    .ran
                            {
                                draft.exclude_tags.clear();
                            }
                            for tag in self.organization.tags.keys() {
                                let selected = draft.exclude_tags.contains(tag);
                                if MenuItem::new(tag.clone())
                                    .icon(tag_icon(&self.organization.tag_infos, tag))
                                    .check(selected)
                                    .show(ui)
                                    .ran
                                {
                                    if selected {
                                        draft.exclude_tags.remove(tag);
                                    } else {
                                        draft.include_tags.remove(tag);
                                        draft.exclude_tags.insert(tag.clone());
                                    }
                                }
                            }
                        });

                    let formats_label = if draft.formats.is_empty() {
                        "Formats: Any".to_owned()
                    } else {
                        format!("Formats ({})", draft.formats.len())
                    };
                    let formats_btn = Button::new(formats_label)
                        .size(ControlSize::Sm)
                        .enabled(idle)
                        .show(ui);
                    let _ = Menu::new(Word::plain("Formats"))
                        .opened_by(&formats_btn, Trigger::Click)
                        .show(ui, |ui, _| {
                            if !draft.formats.is_empty()
                                && MenuItem::new(Word::plain("Any format")).show(ui).ran
                            {
                                draft.formats.clear();
                            }
                            for &fmt in Format::ALL {
                                let key = fmt.as_str();
                                let selected = draft.formats.contains(key);
                                if MenuItem::new(Word::plain(fmt.name()))
                                    .check(selected)
                                    .show(ui)
                                    .ran
                                {
                                    if selected {
                                        draft.formats.remove(key);
                                    } else {
                                        draft.formats.insert(key.to_owned());
                                    }
                                }
                            }
                        });

                    let color_label = match draft.color {
                        Some([r, g, b]) => format!("Color: #{r:02x}{g:02x}{b:02x}"),
                        None => "Color: Any".to_owned(),
                    };
                    let mut color_btn =
                        Button::new(color_label).size(ControlSize::Sm).enabled(idle);
                    if let Some([r, g, b]) = draft.color {
                        color_btn = color_btn.icon(IconSpec::swatch(craft::theme::Srgba::rgb(
                            f32::from(r) / 255.0,
                            f32::from(g) / 255.0,
                            f32::from(b) / 255.0,
                        )));
                    }
                    let color_btn = color_btn.show(ui);
                    if color_btn.clicked() {
                        draft.color_picker_open = !draft.color_picker_open;
                    }
                    let mut close_picker = false;
                    let _ = Popover::new(
                        Word::plain("Smart folder color"),
                        Bind::bound(&mut draft.color_picker_open),
                    )
                    .opened_by(&color_btn)
                    .show(ui, |ui, _| {
                        let _ = ColorPicker::new(
                            Word::plain("Filter color"),
                            Bind::bound(&mut draft.color_picked).policy(EditPolicy::WriteThrough),
                        )
                        .show(ui);
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if Button::new(Word::plain("Apply"))
                                .size(ControlSize::Sm)
                                .show(ui)
                                .clicked()
                            {
                                let s = draft.color_picked.color;
                                draft.color = Some([
                                    (s.r.clamp(0.0, 1.0) * 255.0).round() as u8,
                                    (s.g.clamp(0.0, 1.0) * 255.0).round() as u8,
                                    (s.b.clamp(0.0, 1.0) * 255.0).round() as u8,
                                ]);
                                close_picker = true;
                            }
                            if draft.color.is_some()
                                && Button::new(Word::plain("Clear"))
                                    .size(ControlSize::Sm)
                                    .show(ui)
                                    .clicked()
                            {
                                draft.color = None;
                                close_picker = true;
                            }
                        });
                    });
                    if close_picker {
                        draft.color_picker_open = false;
                    }

                    let orient_label = match draft.orientation {
                        None => "Orientation: Any",
                        Some(assetcraft::OrientationFilter::Landscape) => "Orientation: Landscape",
                        Some(assetcraft::OrientationFilter::Portrait) => "Orientation: Portrait",
                        Some(assetcraft::OrientationFilter::Square) => "Orientation: Square",
                    };
                    let orient_btn = Button::new(Word::plain(orient_label))
                        .size(ControlSize::Sm)
                        .enabled(idle)
                        .show(ui);
                    let _ = Menu::new(Word::plain("Orientation"))
                        .opened_by(&orient_btn, Trigger::Click)
                        .show(ui, |ui, _| {
                            for (opt, lbl) in [
                                (None, "Any orientation"),
                                (Some(assetcraft::OrientationFilter::Landscape), "Landscape"),
                                (Some(assetcraft::OrientationFilter::Portrait), "Portrait"),
                                (Some(assetcraft::OrientationFilter::Square), "Square"),
                            ] {
                                if MenuItem::new(Word::plain(lbl))
                                    .check(draft.orientation == opt)
                                    .show(ui)
                                    .ran
                                {
                                    draft.orientation = opt;
                                }
                            }
                        });

                    let rating_label = match draft.min_rating {
                        None => "Rating: Any".to_owned(),
                        Some(5) => "Rating: 5★".to_owned(),
                        Some(r) => format!("Rating: {r}+★"),
                    };
                    let rating_btn = Button::new(rating_label)
                        .size(ControlSize::Sm)
                        .enabled(idle)
                        .show(ui);
                    let _ = Menu::new(Word::plain("Minimum rating"))
                        .opened_by(&rating_btn, Trigger::Click)
                        .show(ui, |ui, _| {
                            for (opt, lbl) in [
                                (None, "Any rating"),
                                (Some(1), "1+ stars"),
                                (Some(2), "2+ stars"),
                                (Some(3), "3+ stars"),
                                (Some(4), "4+ stars"),
                                (Some(5), "5 stars"),
                            ] {
                                if MenuItem::new(Word::plain(lbl))
                                    .check(draft.min_rating == opt)
                                    .show(ui)
                                    .ran
                                {
                                    draft.min_rating = opt;
                                }
                            }
                        });
                });

                if !draft.include_tags.is_empty()
                    || !draft.exclude_tags.is_empty()
                    || !draft.formats.is_empty()
                {
                    let max_width = ui.available_width();
                    let mut remove_inc = None;
                    let mut remove_exc = None;
                    let mut remove_fmt = None;
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        for tag in &draft.include_tags {
                            if membership_chip(
                                ui,
                                ("sf-inc-tag", tag),
                                tag_icon(&self.organization.tag_infos, tag),
                                format!("+{tag}"),
                                format!("Remove included tag: {tag}"),
                                max_width,
                                idle,
                            ) {
                                remove_inc = Some(tag.clone());
                            }
                        }
                        for tag in &draft.exclude_tags {
                            if membership_chip(
                                ui,
                                ("sf-exc-tag", tag),
                                tag_icon(&self.organization.tag_infos, tag),
                                format!("-{tag}"),
                                format!("Remove excluded tag: {tag}"),
                                max_width,
                                idle,
                            ) {
                                remove_exc = Some(tag.clone());
                            }
                        }
                        for fmt in &draft.formats {
                            if membership_chip(
                                ui,
                                ("sf-fmt", fmt),
                                IconSpec::svg(IconId::new("file")),
                                fmt.to_uppercase(),
                                format!("Remove format: {fmt}"),
                                max_width,
                                idle,
                            ) {
                                remove_fmt = Some(fmt.clone());
                            }
                        }
                    });
                    if let Some(tag) = remove_inc {
                        draft.include_tags.remove(&tag);
                    }
                    if let Some(tag) = remove_exc {
                        draft.exclude_tags.remove(&tag);
                    }
                    if let Some(fmt) = remove_fmt {
                        draft.formats.remove(&fmt);
                    }
                }

                ui.add_space(6.0);
                Text::new(Word::plain("Properties"))
                    .role(TypeRole::SectionCaption)
                    .shade(Shade::Muted)
                    .show(ui);
                ui.add_space(2.0);
                ui.horizontal_wrapped(|ui| {
                    Checkbox::new(Bind::bound(&mut draft.favorite_only))
                        .label(Word::plain("Favorites only"))
                        .enabled(idle)
                        .show(ui);
                    Checkbox::new(Bind::bound(&mut draft.untagged_only))
                        .label(Word::plain("Untagged only"))
                        .enabled(idle)
                        .show(ui);
                    Checkbox::new(Bind::bound(&mut draft.has_alpha))
                        .label(Word::plain("Transparent"))
                        .enabled(idle)
                        .show(ui);
                    Checkbox::new(Bind::bound(&mut draft.is_animated))
                        .label(Word::plain("Animated"))
                        .enabled(idle)
                        .show(ui);
                    Checkbox::new(Bind::bound(&mut draft.is_hdr))
                        .label(Word::plain("HDR"))
                        .enabled(idle)
                        .show(ui);
                    Checkbox::new(Bind::bound(&mut draft.has_text))
                        .label(Word::plain("Has text"))
                        .enabled(idle)
                        .show(ui);
                    Checkbox::new(Bind::bound(&mut draft.has_c2pa))
                        .label(Word::plain("Has C2PA"))
                        .enabled(idle)
                        .show(ui);
                    Checkbox::new(Bind::bound(&mut draft.is_ai_generated))
                        .label(Word::plain("AI-generated"))
                        .enabled(idle)
                        .show(ui);
                });
                ui.add_space(6.0);
                Text::new(Word::plain("License"))
                    .role(TypeRole::SectionCaption)
                    .shade(Shade::Muted)
                    .show(ui);
                TextField::new(Word::plain("License"), Bind::bound(&mut draft.license))
                    .id_salt("smart-folder-license")
                    .placeholder(Word::plain("e.g. CC0-1.0, MIT, any, or none"))
                    .sizing(Sizing::FillWidth)
                    .enabled(idle)
                    .show(ui);
                if let Some(note) = &draft.availability_note {
                    ui.add_space(6.0);
                    Text::new(note.clone())
                        .role(TypeRole::Caption)
                        .tone(Tone::Warn)
                        .show(ui);
                }
            });
        if shown.output.closed.is_some() {
            if shown.output.picked == Some(0)
                && idle
                && !draft.name.trim().is_empty()
                && let Some(library) = &self.library
            {
                let name = draft.name.trim().to_owned();
                let rules = draft.to_rules();
                if let Some(id) = draft.editing {
                    self.submit(
                        Operation::UpdateSmartFolder(
                            library.path.clone(),
                            id,
                            name,
                            draft.appearance,
                            rules,
                            self.browse.clone(),
                        ),
                        Word::plain("Updating smart folder…"),
                    );
                } else {
                    self.submit(
                        Operation::CreateSmartFolder(
                            library.path.clone(),
                            name,
                            draft.appearance,
                            rules,
                        ),
                        Word::plain("Creating smart folder…"),
                    );
                }
            }
        } else {
            self.smart_folder_draft = Some(draft);
        }
    }

    pub(super) fn smart_folder_delete_dialog(&mut self, ui: &mut Ui) {
        let visible = self.delete_smart_folder.is_some();
        let mut open = visible;
        let folder = self.delete_smart_folder.and_then(|id| {
            self.organization
                .smart_folders
                .iter()
                .find(|sf| sf.id == id)
        });
        let buttons = [
            FooterButton::new(Word::plain("Delete smart folder"), DialogRole::Destructive)
                .enabled(self.idle()),
            FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel),
        ];
        let shown = Dialog::prompt(Word::plain("Delete smart folder"))
            .opened(Bind::bound(&mut open))
            .buttons(buttons)
            .show(ui, |ui, _| {
                if let Some(folder) = folder {
                    Text::new(format!("Delete smart folder \"{}\"?", folder.name)).show(ui);
                    Text::new(Word::plain("The assets will stay in the library.")).show(ui);
                }
            });
        if shown.output.closed.is_some() {
            if shown.output.picked == Some(0)
                && self.idle()
                && let (Some(id), Some(library)) = (self.delete_smart_folder, &self.library)
            {
                self.submit(
                    Operation::DeleteSmartFolder(library.path.clone(), id, self.browse.clone()),
                    Word::plain("Deleting smart folder…"),
                );
            }
            self.delete_smart_folder = None;
        }
    }

    pub(super) fn duplicates_dialog(&mut self, ui: &mut Ui) {
        let idle = self.idle();
        let Some(mut state) = self.duplicates.take() else {
            return;
        };
        let mut open = true;
        let mut rescan_kind: Option<assetcraft::DuplicateKind> = None;
        let mut merge_request: Option<(Uuid, Vec<Uuid>, bool)> = None;
        let title = format!("Duplicates · {}", state.library_name);
        let buttons = [FooterButton::new(Word::plain("Close"), DialogRole::Cancel)];
        let shown = Dialog::prompt(title)
            .opened(Bind::bound(&mut open))
            .buttons(buttons)
            .show(ui, |ui, _| {
                ui.set_min_width(520.0);
                ui.set_max_width(560.0);
                if let Some(status) = &self.status {
                    Notice::new(status.tone, status.summary.clone()).show(ui);
                }
                ui.horizontal_wrapped(|ui| {
                    for (kind, label) in [
                        (assetcraft::DuplicateKind::ExactSha256, "Exact (SHA-256)"),
                        (
                            assetcraft::DuplicateKind::VisualPerceptual { max_distance: 6 },
                            "Visual (Strict)",
                        ),
                        (
                            assetcraft::DuplicateKind::VisualPerceptual { max_distance: 10 },
                            "Visual (Balanced)",
                        ),
                        (
                            assetcraft::DuplicateKind::VisualPerceptual { max_distance: 14 },
                            "Visual (Loose)",
                        ),
                    ] {
                        let active = state.kind == kind;
                        let mut btn = Button::new(Word::plain(label))
                            .size(ControlSize::Sm)
                            .enabled(idle && !state.loading);
                        if active {
                            btn = btn.variant(Variant::PRIMARY);
                        }
                        if btn.show(ui).clicked() && !active {
                            rescan_kind = Some(kind);
                        }
                    }
                });
                ui.add_space(6.0);
                if state.loading {
                    Text::new(Word::plain("Scanning for duplicates…"))
                        .shade(Shade::Muted)
                        .show(ui);
                } else if state.groups.is_empty() {
                    Text::new(Word::plain("No duplicates found for this mode."))
                        .shade(Shade::Muted)
                        .show(ui);
                } else {
                    Text::new(format!(
                        "{} duplicate group(s) found. Select which asset to keep, then merge metadata.",
                        state.groups.len()
                    ))
                    .role(TypeRole::Caption)
                    .shade(Shade::Muted)
                    .show(ui);
                    ui.add_space(4.0);
                    craft::egui::ScrollArea::vertical()
                        .id_salt("duplicates-scroll")
                        .max_height(360.0)
                        .show(ui, |ui| {
                            for (g_idx, group) in state.groups.iter().enumerate() {
                                let kept_id = state
                                    .kept
                                    .get(&g_idx)
                                    .copied()
                                    .or_else(|| group.assets.first().map(|a| a.id));
                                let kind_label = match group.kind {
                                    assetcraft::DuplicateKind::ExactSha256 => "Exact match",
                                    assetcraft::DuplicateKind::VisualPerceptual { .. } => {
                                        "Visual match"
                                    }
                                };
                                ui.push_id(("dup-group", g_idx), |ui| {
                                    ui.add_space(4.0);
                                    Text::new(format!(
                                        "Group {} · {} ({} files)",
                                        g_idx + 1,
                                        kind_label,
                                        group.assets.len()
                                    ))
                                    .role(TypeRole::SectionCaption)
                                    .shade(Shade::Muted)
                                    .show(ui);
                                    for asset in &group.assets {
                                        let is_kept = kept_id == Some(asset.id);
                                        ui.horizontal(|ui| {
                                            let mut keep_btn = Button::new(Word::plain(
                                                if is_kept { "Kept" } else { "Keep" },
                                            ))
                                            .size(ControlSize::Sm)
                                            .enabled(idle);
                                            if is_kept {
                                                keep_btn = keep_btn.variant(Variant::PRIMARY);
                                            }
                                            if keep_btn.show(ui).clicked() {
                                                state.kept.insert(g_idx, asset.id);
                                            }
                                            Text::new(format!(
                                                "{} ({})",
                                                asset.display_name,
                                                asset.format.name()
                                            ))
                                            .elide(Elide::Middle)
                                            .show(ui)
                                            .on_hover_text(asset.path.display().to_string());
                                        });
                                    }
                                    if let Some(keep) = kept_id {
                                        let others: Vec<Uuid> = group
                                            .assets
                                            .iter()
                                            .map(|a| a.id)
                                            .filter(|&id| id != keep)
                                            .collect();
                                        if !others.is_empty() {
                                            ui.horizontal(|ui| {
                                                if Button::new(Word::plain(
                                                    "Merge metadata into kept",
                                                ))
                                                .size(ControlSize::Sm)
                                                .enabled(idle)
                                                .show(ui)
                                                .clicked()
                                                {
                                                    merge_request =
                                                        Some((keep, others.clone(), false));
                                                }
                                                if Button::new(Word::plain(
                                                    "Merge & trash others",
                                                ))
                                                .size(ControlSize::Sm)
                                                .enabled(idle)
                                                .show(ui)
                                                .clicked()
                                                {
                                                    merge_request = Some((keep, others, true));
                                                }
                                            });
                                        }
                                    }
                                    Divider::horizontal().show(ui);
                                });
                            }
                        });
                }
            });
        if shown.output.closed.is_none() {
            if let Some(kind) = rescan_kind {
                state.kind = kind;
                state.loading = true;
                let catalog = state.catalog.clone();
                self.submit(
                    Operation::FindDuplicates(catalog, kind),
                    Word::plain("Scanning duplicates…"),
                );
            } else if let Some((keep, others, trash_others)) = merge_request {
                let catalog = state.catalog.clone();
                self.submit(
                    Operation::MergeDuplicates(
                        catalog,
                        keep,
                        others,
                        trash_others,
                        self.browse.clone(),
                    ),
                    Word::plain("Merging duplicates…"),
                );
            }
            self.duplicates = Some(state);
        }
    }

    pub(super) fn add_tags_dialog(&mut self, ui: &mut Ui) {
        let idle = self.idle();
        let Some(draft) = &mut self.add_tags_draft else {
            return;
        };
        let mut open = true;
        let has_selection = Cell::new(!draft.selected.is_empty());
        let buttons = [
            FooterButton::new(Word::plain("Add selected tags"), DialogRole::Accept)
                .enabled(idle && has_selection.get()),
            FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel),
        ];
        let shown = Dialog::prompt(Word::plain("Add tags"))
            .opened(Bind::bound(&mut open))
            .buttons(buttons)
            .settle_buttons(|_, buttons| buttons[0].set_enabled(idle && has_selection.get()))
            .show(ui, |ui, _| {
                set_tag_dialog_width(ui);
                let height = Env::of(ui).tokens.size.control.sm;
                let gap = ui.spacing().item_spacing.y;
                let visible = draft.available.len().min(8);
                let list_height = height * visible as f32 + gap * visible.saturating_sub(1) as f32;
                let (list_rect, _) = ui.allocate_exact_size(
                    craft::egui::vec2(ui.available_width(), list_height),
                    craft::egui::Sense::hover(),
                );
                Stack::new()
                    .id_salt("add-tags-list")
                    .scroll(Scroll::vertical())
                    .show_at(ui, list_rect, |ui, _| {
                        for tag in &draft.available {
                            let previous = draft.selected.contains(tag);
                            let mut selected = previous;
                            let uses = self.organization.tags.get(tag).copied().unwrap_or_default();
                            ui.allocate_ui_with_layout(
                                craft::egui::vec2(ui.available_width(), height),
                                Layout::left_to_right(Align::Center),
                                |ui| {
                                    Checkbox::new(Bind::bound(&mut selected))
                                        .id_salt(tag)
                                        .label(tag.clone())
                                        .size(ControlSize::Sm)
                                        .enabled(idle)
                                        .show(ui);
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        Text::new(uses.to_string()).shade(Shade::Muted).show(ui);
                                    });
                                },
                            );
                            if selected != previous {
                                if selected {
                                    draft.selected.insert(tag.clone());
                                } else {
                                    draft.selected.remove(tag);
                                }
                            }
                        }
                    });
                has_selection.set(!draft.selected.is_empty());
            });
        if shown.output.closed.is_some()
            && let Some(draft) = self.add_tags_draft.take()
            && shown.output.picked == Some(0)
            && !draft.selected.is_empty()
        {
            self.edit_metadata(
                draft.assets,
                MetadataEdit::Tags {
                    add: draft.selected.into_iter().collect(),
                    remove: Vec::new(),
                },
            );
        }
    }

    pub(super) fn tag_editor_dialog(&mut self, ui: &mut Ui) {
        let idle = self.idle();
        let Some(mut draft) = self.tag_editor_draft.take() else {
            return;
        };
        if self.library.is_none() {
            return;
        }
        let is_editing = draft.editing.is_some();
        let title = if is_editing {
            Word::plain("Edit tag")
        } else {
            Word::plain("New tag")
        };
        let accept_label = if is_editing {
            Word::plain("Save")
        } else {
            Word::plain("Create tag")
        };
        let mut open = true;
        let buttons = [
            FooterButton::new(accept_label, DialogRole::Accept)
                .enabled(idle && !draft.name.trim().is_empty()),
            FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel),
        ];
        let shown = Dialog::prompt(title)
            .opened(Bind::bound(&mut open))
            .buttons(buttons)
            .show(ui, |ui, _| {
                ui.set_min_width(420.0);
                ui.set_max_width(460.0);
                Text::new(Word::plain("Name"))
                    .role(TypeRole::Caption)
                    .shade(Shade::Muted)
                    .show(ui);
                TextField::new(Word::plain("Tag name"), Bind::bound(&mut draft.name))
                    .placeholder(Word::plain("e.g. icons"))
                    .enabled(idle)
                    .sizing(Sizing::FillWidth)
                    .show(ui);

                ui.add_space(8.0);
                Text::new(Word::plain("Appearance & hierarchy"))
                    .role(TypeRole::Caption)
                    .shade(Shade::Muted)
                    .show(ui);
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    let color_label = draft
                        .color
                        .as_deref()
                        .map(|hex| format!("Color: {hex}"))
                        .unwrap_or_else(|| "Color: None".to_owned());
                    let mut color_btn =
                        Button::new(color_label).size(ControlSize::Sm).enabled(idle);
                    if let Some(hex) = draft.color.as_deref()
                        && let Some([r, g, b]) = assetcraft::palette::parse_hex_color(hex)
                    {
                        color_btn = color_btn.icon(IconSpec::swatch(craft::theme::Srgba::rgb(
                            f32::from(r) / 255.0,
                            f32::from(g) / 255.0,
                            f32::from(b) / 255.0,
                        )));
                    }
                    let color_btn = color_btn.show(ui);
                    let _ = Menu::new(Word::plain("Tag color"))
                        .opened_by(&color_btn, Trigger::Click)
                        .show(ui, |ui, _| {
                            if MenuItem::new(Word::plain("No color"))
                                .check(draft.color.is_none())
                                .show(ui)
                                .ran
                            {
                                draft.color = None;
                            }
                            for &(label, [r, g, b]) in &STANDARD_FILTER_COLORS {
                                let hex = format!("#{r:02x}{g:02x}{b:02x}");
                                let swatch = IconSpec::swatch(craft::theme::Srgba::rgb(
                                    f32::from(r) / 255.0,
                                    f32::from(g) / 255.0,
                                    f32::from(b) / 255.0,
                                ));
                                if MenuItem::new(Word::plain(label))
                                    .icon(swatch)
                                    .check(
                                        draft
                                            .color
                                            .as_deref()
                                            .is_some_and(|c| c.eq_ignore_ascii_case(&hex)),
                                    )
                                    .show(ui)
                                    .ran
                                {
                                    draft.color = Some(hex);
                                }
                            }
                        });

                    let parent_label = draft
                        .parent
                        .as_deref()
                        .map(|p| format!("Parent: {p}"))
                        .unwrap_or_else(|| "Parent: None".to_owned());
                    let has_other_tags = self
                        .organization
                        .tags
                        .keys()
                        .any(|candidate| draft.editing.as_deref() != Some(candidate.as_str()));
                    let parent_btn = Button::new(parent_label)
                        .size(ControlSize::Sm)
                        .enabled(idle && has_other_tags)
                        .show(ui);
                    let _ = Menu::new(Word::plain("Parent tag"))
                        .opened_by(&parent_btn, Trigger::Click)
                        .show(ui, |ui, _| {
                            if MenuItem::new(Word::plain("None"))
                                .check(draft.parent.is_none())
                                .show(ui)
                                .ran
                            {
                                draft.parent = None;
                            }
                            for candidate in self.organization.tags.keys() {
                                if draft.editing.as_deref() == Some(candidate.as_str()) {
                                    continue;
                                }
                                if MenuItem::new(candidate.clone())
                                    .icon(tag_icon(&self.organization.tag_infos, candidate))
                                    .check(draft.parent.as_deref() == Some(candidate.as_str()))
                                    .show(ui)
                                    .ran
                                {
                                    draft.parent = Some(candidate.clone());
                                }
                            }
                        });
                });

                ui.add_space(8.0);
                Text::new(Word::plain("Aliases (optional)"))
                    .role(TypeRole::Caption)
                    .shade(Shade::Muted)
                    .show(ui);
                if !draft.aliases.is_empty() {
                    let max_width = ui.available_width();
                    let mut remove_idx = None;
                    ui.horizontal_wrapped(|ui| {
                        for (idx, alias) in draft.aliases.iter().enumerate() {
                            if membership_chip(
                                ui,
                                ("tag-editor-alias", idx, alias),
                                IconSpec::svg(IconId::new("bookmark")),
                                alias.clone(),
                                format!("Remove alias: {alias}"),
                                max_width,
                                idle,
                            ) {
                                remove_idx = Some(idx);
                            }
                        }
                    });
                    if let Some(idx) = remove_idx {
                        draft.aliases.remove(idx);
                    }
                }
                ui.horizontal(|ui| {
                    let submitted = TextField::new(
                        Word::plain("Add alias"),
                        Bind::bound(&mut draft.alias_input),
                    )
                    .placeholder(Word::plain("e.g. synonym or alternate spelling"))
                    .submits()
                    .enabled(idle)
                    .sizing(Sizing::FillWidth)
                    .show(ui)
                    .submitted;
                    let trimmed = draft.alias_input.trim().to_owned();
                    let can_add = idle
                        && !trimmed.is_empty()
                        && !draft
                            .aliases
                            .iter()
                            .any(|existing| existing.eq_ignore_ascii_case(&trimmed));
                    if (Button::new(Word::plain("Add"))
                        .size(ControlSize::Sm)
                        .enabled(can_add)
                        .show(ui)
                        .clicked()
                        || submitted)
                        && can_add
                    {
                        draft.aliases.push(trimmed);
                        draft.alias_input.clear();
                    }
                });
            });
        if shown.output.closed.is_some() {
            if shown.output.picked == Some(0)
                && idle
                && !draft.name.trim().is_empty()
                && let Some(library) = &self.library
            {
                let mut aliases = draft.aliases;
                let pending_alias = draft.alias_input.trim().to_owned();
                if !pending_alias.is_empty()
                    && !aliases
                        .iter()
                        .any(|a| a.eq_ignore_ascii_case(&pending_alias))
                {
                    aliases.push(pending_alias);
                }
                let new_name = draft.name.trim().to_owned();
                if let Some(old_name) = draft.editing {
                    self.submit(
                        Operation::UpdateTag(
                            library.path.clone(),
                            old_name,
                            new_name,
                            draft.color,
                            draft.parent,
                            aliases,
                        ),
                        Word::plain("Saving tag…"),
                    );
                } else {
                    self.submit(
                        Operation::CreateTag(
                            library.path.clone(),
                            new_name,
                            draft.color,
                            draft.parent,
                            aliases,
                        ),
                        Word::plain("Creating tag…"),
                    );
                }
            }
        } else {
            self.tag_editor_draft = Some(draft);
        }
    }

    pub(super) fn library_conversion_dialog(&mut self, ui: &mut Ui) {
        let Some(path) = &self.convert_library else {
            return;
        };
        let location = self
            .conversion_location
            .clone()
            .or_else(default_library_location);
        let can_schedule = self.can_schedule_conversion(path);
        let idle = can_schedule && location.is_some();
        let action = if self.catalog_job.is_some() {
            "Queue conversion"
        } else {
            "Convert"
        };
        let mut open = true;
        let shown = Dialog::prompt(Word::plain("Convert to Managed library?"))
            .opened(Bind::bound(&mut open))
            .buttons([
                FooterButton::new(Word::plain(action), DialogRole::Accept).enabled(idle),
                FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel),
            ])
            .show(ui, |ui, _| {
                Text::new(Word::plain("AssetCraft will copy and verify the assets.")).show(ui);
                Checkbox::new(Bind::bound(&mut self.trash_conversion_originals))
                    .label(Word::plain(
                        "Move originals to system Trash after conversion",
                    ))
                    .enabled(can_schedule)
                    .show(ui);
                Text::new(Word::plain(
                    "Moving originals to Trash may break links from other catalogs.",
                ))
                .show(ui);
                if let Some(location) = &location {
                    Text::new(format!("Managed library location: {}", location.display())).show(ui);
                } else {
                    Text::new(Word::plain("Choose a folder for the Managed library."))
                        .tone(Tone::Warn)
                        .show(ui);
                }
                ui.horizontal(|ui| {
                    let change = Button::new(Word::plain("Choose folder…"))
                        .enabled(can_schedule)
                        .show(ui)
                        .clicked();
                    let reset = self.conversion_location.is_some()
                        && Button::new(Word::plain("Use default"))
                            .enabled(can_schedule)
                            .show(ui)
                            .clicked();
                    (change, reset)
                })
                .inner
            });
        let (change, reset) = shown.inner.unwrap_or_default();
        if shown.output.closed.is_some()
            && let Some(path) = self.convert_library.take()
            && shown.output.picked == Some(0)
            && idle
            && let Some(location) = location
        {
            self.submit(
                Operation::ConvertLibrary(path, location, self.trash_conversion_originals),
                Word::plain("Copying and verifying library assets…"),
            );
        } else if change {
            self.pick(
                Pick::ConversionLocation,
                PickRequest::folder("managed-conversion-location")
                    .title("Choose where to save the Managed library"),
            );
        } else if reset {
            self.conversion_location = None;
        }
    }

    pub(super) fn library_delete_dialog(&mut self, ui: &mut Ui) {
        let Some(path) = &self.delete_library else {
            return;
        };
        let folder = library_package_folder(path);
        let target = folder.unwrap_or(path);
        let message = if folder.is_some() {
            "The entire library folder and its contents will be moved to the system trash."
        } else {
            "The library catalog file will be moved to the system trash."
        };
        let idle = self.catalog_idle()
            && !self
                .pending_notes
                .keys()
                .any(|(catalog, _)| catalog == path);
        let mut open = true;
        let shown = Dialog::prompt(Word::plain("Delete library?"))
            .opened(Bind::bound(&mut open))
            .buttons([
                FooterButton::new(Word::plain("Move to Trash"), DialogRole::Destructive)
                    .enabled(idle),
                FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel),
            ])
            .show(ui, |ui, _| {
                Text::new(Word::plain(message)).show(ui);
                Text::new(target.display().to_string())
                    .elide(Elide::Path)
                    .show(ui);
            });
        if shown.output.closed.is_some()
            && let Some(path) = self.delete_library.take()
            && shown.output.picked == Some(0)
            && idle
        {
            self.submit(
                Operation::DeleteLibrary(path),
                Word::plain("Moving library to system trash…"),
            );
        }
    }

    pub(super) fn unsaved_notes_dialog(&mut self, ui: &mut Ui) {
        if !self.close_note_dialog {
            return;
        }
        let mut open = true;
        let shown = Dialog::prompt(Word::plain("Notes could not be saved"))
            .opened(Bind::bound(&mut open))
            .buttons([
                FooterButton::new(Word::plain("Retry saving"), DialogRole::Accept),
                FooterButton::new(Word::plain("Discard and close"), DialogRole::Destructive),
                FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel),
            ])
            .show(ui, |ui, _| {
                Text::new(Word::plain(
                    "Retry saving, or copy the unsaved notes before closing.",
                ))
                .show(ui);
                if Button::new(Word::plain("Copy unsaved notes"))
                    .show(ui)
                    .clicked()
                {
                    let mut notes: Vec<_> = self.pending_notes.iter().collect();
                    notes.sort_by_key(|(key, _)| *key);
                    let text = notes
                        .into_iter()
                        .map(|((path, id), note)| {
                            format!("{} · {id}\n{}", path.display(), note.text)
                        })
                        .collect::<Vec<_>>()
                        .join("\n\n");
                    ui.ctx().copy_text(text);
                }
            });
        if shown.output.closed.is_some() {
            self.close_note_dialog = false;
            match shown.output.picked {
                Some(0) => self.closing = true,
                Some(1) => {
                    self.pending_notes.clear();
                    self.closing = true;
                }
                _ => {}
            }
            ui.ctx().request_repaint();
        }
    }

    pub(super) fn relink_dialogs(&mut self, ui: &mut Ui) {
        if let Some(original) = &self.relink_original {
            let mut open = true;
            let idle = self.idle();
            let shown = Dialog::prompt(Word::plain("Relink folder"))
                .opened(Bind::bound(&mut open))
                .buttons([FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel)])
                .show(ui, |ui, _| {
                    Text::new(Word::plain("Which folder did you move?")).show(ui);
                    craft::egui::ScrollArea::vertical()
                        .max_height(ui.spacing().interact_size.y * 8.0)
                        .show(ui, |ui| {
                            let mut selected = None;
                            for folder in original
                                .ancestors()
                                .skip(1)
                                .filter(|path| path.is_absolute())
                            {
                                if Button::new(folder.display().to_string())
                                    .enabled(idle)
                                    .show(ui)
                                    .clicked()
                                {
                                    selected = Some(folder.to_path_buf());
                                }
                            }
                            selected
                        })
                        .inner
                });
            if let Some(source) = shown.inner.flatten() {
                self.relink_original = None;
                self.pick_relink_folder(source);
            } else if shown.output.closed.is_some() {
                self.relink_original = None;
            }
        }
        let Some(review) = &self.relink_review else {
            return;
        };
        let mut open = true;
        let idle = self.idle();
        let verified = review.plan.verified_count();
        let issues = review.plan.issues();
        let shown = Dialog::prompt(Word::plain("Review folder matches"))
            .opened(Bind::bound(&mut open))
            .buttons([
                FooterButton::new(Word::plain("Choose another folder…"), DialogRole::Accept)
                    .enabled(idle),
                FooterButton::new(Word::plain("Relink verified files"), DialogRole::Alternate)
                    .enabled(idle && verified > 0),
                FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel),
            ])
            .show(ui, |ui, _| {
                Text::new(format!(
                    "{verified} files verified. {} need attention.",
                    issues.len()
                ))
                .show(ui);
                craft::egui::ScrollArea::vertical()
                    .max_height(ui.spacing().interact_size.y * 8.0)
                    .show(ui, |ui| {
                        for issue in issues {
                            Text::new(format!(
                                "{}: {}",
                                issue.relative_path.display(),
                                issue.reason
                            ))
                            .show(ui);
                        }
                    });
            });
        if shown.output.closed.is_some()
            && let Some(review) = self.relink_review.take()
        {
            match shown.output.picked {
                Some(0) => self.pick_relink_folder(review.source),
                Some(1) if verified > 0 => self.submit(
                    Operation::ApplyRelink(review.catalog, review.plan, self.browse.clone()),
                    Word::plain("Relinking originals…"),
                ),
                _ => {}
            }
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    pub(super) fn move_recovery_dialog(&mut self, ui: &mut Ui) {
        let Some(notice) = &self.recovery_notice else {
            return;
        };
        let mut open = true;
        let shown = Dialog::prompt(Word::plain("Review retained move originals"))
            .opened(Bind::bound(&mut open))
            .buttons([FooterButton::new(Word::plain("Remind me next time"), DialogRole::Cancel),
                      FooterButton::new(Word::plain("Acknowledge"), DialogRole::Accept)])
            .show(ui, |ui, _| {
                Text::new(notice.message.clone()).show(ui);
                Text::new(Word::plain("Inspect the files before choosing which copy to keep. Acknowledging dismisses this reminder and keeps both copies.")).show(ui);
            });
        if shown.output.picked == Some(1) {
            if let Some(notice) = self.recovery_notice.take()
                && let Err(error) = notice.acknowledge()
            {
                self.alert = Some(Alert {
                    title: "Could not dismiss move reminder",
                    message: error.to_string(),
                });
            }
        } else if shown.output.closed.is_some() || shown.output.picked.is_some() {
            self.recovery_notice = None;
        }
    }

    pub(super) fn upgrade_dialog(&mut self, ui: &mut Ui) {
        let Some(path) = self.upgrade.as_ref() else {
            return;
        };
        let idle = self.catalog_idle();
        let mut open = true;
        let shown = Dialog::prompt(Word::plain("Upgrade library?")).opened(Bind::bound(&mut open))
            .close_on_enter(false)
            .buttons([
                FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel),
                FooterButton::new(Word::plain("Upgrade original"), DialogRole::Destructive).enabled(idle),
                FooterButton::new(Word::plain("Upgrade a copy"), DialogRole::Accept).enabled(idle),
            ]).show(ui, |ui, _| {
                Text::new(format!("{} needs an upgrade. Earlier versions cannot open the upgraded library. Upgrading a copy creates a separate library alongside the original. Linked files stay in place.", path.display())).show(ui);
            });
        if let Some(choice @ (1 | 2)) = shown.output.picked {
            if idle && let Some(path) = self.upgrade.take() {
                self.submit(
                    Operation::Upgrade(path, choice == 2),
                    Word::plain("Upgrading library…"),
                );
            }
        } else if shown.output.closed.is_some() || shown.output.picked.is_some() {
            self.upgrade = None;
        }
    }

    pub(super) fn alert_dialog(&mut self, ui: &mut Ui) {
        let Some(title) = self.alert.as_ref().map(|alert| alert.title) else {
            return;
        };
        let message = self
            .alert
            .as_ref()
            .map(|alert| alert.message.clone())
            .unwrap_or_default();
        let mut open = true;
        let shown = Dialog::prompt(Word::plain(title))
            .opened(Bind::bound(&mut open))
            .buttons([FooterButton::new(Word::plain("OK"), DialogRole::Accept)])
            .show(ui, |ui, _| {
                Text::new(message.clone()).show(ui);
            });
        if shown.output.closed.is_some() || shown.output.picked.is_some() {
            self.alert = None;
        }
    }

    pub(super) fn create_library_dialog(&mut self, ui: &mut Ui) {
        let visible = self.catalog_idle() && self.library_draft.is_some();
        let mut open = visible;
        let mut empty = LibraryDraft::default();
        let draft = self.library_draft.as_mut().unwrap_or(&mut empty);
        let buttons = [
            FooterButton::new(Word::plain("Create"), DialogRole::Accept)
                .enabled(!draft.name.trim().is_empty())
                .stays_open(true),
            FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel),
        ];
        let shown = Dialog::prompt(Word::plain("Create library"))
            .opened(Bind::bound(&mut open))
            .buttons(buttons)
            .show(ui, |ui, _| {
                let tokens = &Env::of(ui).tokens;
                let dialog_width = tokens.size.dialog.wrap.min(
                    (ui.ctx().content_rect().width() - 4.0 * tokens.space.gap.section).max(0.0),
                );
                ui.set_width(dialog_width);
                if let Some(status) = &self.status {
                    Notice::new(status.tone, status.summary.clone())
                        .lines(status.details.iter().cloned())
                        .show(ui);
                }
                Text::new(Word::plain("Library name"))
                    .role(TypeRole::BodyStrong)
                    .show(ui);
                let focus_name = !craft::ui::runtime::measure::active(ui.ctx())
                    && std::mem::take(&mut draft.focus_name);
                let entered = ui
                    .horizontal(|ui| {
                        let opener = chrome_icon_with(
                            appearance_icon(&draft.appearance),
                            "Library appearance",
                        )
                        .show(ui);
                        let mut field = TextField::new(
                            Word::plain("Library name"),
                            Bind::bound(&mut draft.name),
                        )
                        .placeholder(Word::plain("Library name"))
                        .sizing(Sizing::FillWidth)
                        .submits();
                        if focus_name {
                            field = field.request_focus(FocusRequest::Take);
                        }
                        let entered = field.show(ui).submitted;
                        let mut appearance = None;
                        let _ = Menu::new(Word::plain("Library appearance"))
                            .opened_by(&opener, Trigger::Click)
                            .show(ui, |ui, _| {
                                appearance = appearance_menu(ui, &draft.appearance)
                            });
                        if let Some(appearance) = appearance {
                            draft.appearance = appearance;
                        }
                        entered
                    })
                    .inner;
                ui.add_space(Env::of(ui).tokens.space.gap.section);
                Text::new(Word::plain("Location"))
                    .role(TypeRole::BodyStrong)
                    .show(ui);
                let change = ui
                    .horizontal(|ui| {
                        let location = match &draft.location {
                            Some(path) => Text::new(path.display().to_string()),
                            None => Text::new(Word::plain("AssetCraft libraries")),
                        };
                        let button_width = tokens.size.dialog.button;
                        let text_width =
                            (dialog_width - button_width - ui.spacing().item_spacing.x).max(0.0);
                        ui.allocate_ui_with_layout(
                            craft::egui::vec2(text_width, ui.spacing().interact_size.y),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                ui.set_width(text_width);
                                location.elide(Elide::Middle).show(ui);
                            },
                        );
                        Button::new(Word::plain("Change…"))
                            .sizing(Sizing::FillWidth)
                            .show(ui)
                            .clicked()
                    })
                    .inner;
                ui.add_space(tokens.space.gap.section);
                Text::new(Word::plain("Library type"))
                    .role(TypeRole::BodyStrong)
                    .show(ui);
                let choices = [
                    Entry::new(LibraryKind::Linked, Word::plain("Linked")),
                    Entry::new(LibraryKind::Managed, Word::plain("Managed")),
                ];
                let _ = Segmented::new(
                    Word::plain("Library type"),
                    Bind::bound(&mut draft.kind),
                    &choices,
                )
                .sizing(Sizing::Content)
                .show(ui);
                let description = match draft.kind {
                    LibraryKind::Linked => "Keep files in their current locations.",
                    LibraryKind::Managed => "Copy files into this library.",
                };
                Text::new(Word::plain(description))
                    .shade(Shade::Muted)
                    .show(ui);
                (entered, change)
            });
        if !visible {
            return;
        }
        let (entered, change) = shown.inner.unwrap_or_default();
        if shown.output.closed.is_some() {
            self.library_draft = None;
            self.status = None;
        } else if (shown.output.picked == Some(0) || entered) && !draft.name.trim().is_empty() {
            let draft = draft.clone();
            self.submit(Operation::Create(draft), Word::plain("Creating library…"));
        } else if change {
            self.pick(
                Pick::CreateLocation,
                PickRequest::folder("create-library-location")
                    .title("Choose where to create the library"),
            );
        }
    }

    pub(super) fn jobs_dialog(&mut self, ui: &mut Ui) {
        if !self.job_history_open {
            return;
        }
        let viewport = ui.ctx().content_rect();
        let width = (viewport.width() - 72.0).clamp(120.0, 480.0);
        let max_height = (viewport.height() * 0.55).clamp(48.0, 400.0);
        let active = usize::from(self.catalog_job.is_some())
            + usize::from(self.work.is_some())
            + self.background_jobs.active_count();
        let queued = self.queued_catalog_jobs.len() + self.background_jobs.queued().len();
        let paused = self.background_jobs.paused().len();
        let rows = active + queued + paused + self.job_reports.len();
        let detail_lines: usize = self
            .job_reports
            .iter()
            .map(|(_, status)| status.details.len())
            .sum();
        let height = (48.0 * rows.max(1) as f32 + 20.0 * detail_lines as f32).min(max_height);
        let mut open = true;
        let mut pause_bg_id: Option<u64> = None;
        let mut cancel_queued_bg: Option<u64> = None;
        let mut resume_paused_bg: Option<u64> = None;
        let mut dismiss_paused_bg: Option<u64> = None;
        let mut dismiss_report: Option<usize> = None;
        let mut copied_report = false;
        let mut cancel_transfer = false;
        let shown = Dialog::prompt(Word::plain("Jobs"))
            .opened(Bind::bound(&mut open))
            .buttons([FooterButton::new(Word::plain("Close"), DialogRole::Accept)])
            .show(ui, |ui, _| {
                let (area, _) = ui.allocate_exact_size(
                    craft::egui::vec2(width, height),
                    craft::egui::Sense::hover(),
                );
                let _ = Stack::new()
                    .id_salt("jobs-list")
                    .scroll(Scroll::vertical())
                    .show_at(ui, area, |ui, _| {
                        ui.set_min_width(area.width());
                        let row_with_actions =
                            |ui: &mut Ui,
                             icon: &'static str,
                             title: String,
                             status: &str,
                             details: &[String],
                             actions: &mut dyn FnMut(&mut Ui)| {
                                let row_width = ui.available_width();
                                ui.horizontal_top(|ui| {
                                    ui.set_min_width(row_width);
                                    Icon::new(IconSpec::svg(IconId::new(icon)))
                                        .size(ControlSize::Sm)
                                        .show(ui);
                                    let rest_width = ui.available_width();
                                    let action_reserve = 64.0;
                                    let text_width = (rest_width - action_reserve).max(80.0);
                                    ui.vertical(|ui| {
                                        ui.set_min_width(text_width);
                                        ui.set_max_width(text_width);
                                        Text::new(title).role(TypeRole::BodyStrong).show(ui);
                                        Text::new(status.to_owned())
                                            .role(TypeRole::Caption)
                                            .shade(Shade::Muted)
                                            .show(ui);
                                        if !details.is_empty() {
                                            let message = details.join("\n");
                                            SelectableText::new(
                                                Word::plain("Job details"),
                                                &message,
                                            )
                                            .multiline()
                                            .show(ui);
                                        }
                                    });
                                    ui.with_layout(
                                        craft::egui::Layout::right_to_left(craft::egui::Align::TOP),
                                        |ui| {
                                            actions(ui);
                                        },
                                    );
                                });
                            };

                        if let Some(job) = &self.catalog_job {
                            row_with_actions(ui, "play", job.label(), "Running", &[], &mut |_| {});
                        }
                        for job in self.background_jobs.active_jobs() {
                            let id = job.id;
                            let title = job.title();
                            let progress = job.progress_label();
                            let pausing = job.is_pausing();
                            row_with_actions(ui, "play", title, &progress, &[], &mut |ui| {
                                if chrome_icon("pause", "Pause job")
                                    .enabled(!pausing)
                                    .show(ui)
                                    .clicked()
                                {
                                    pause_bg_id = Some(id);
                                }
                            });
                            ui.ctx().request_repaint_after(Duration::from_millis(200));
                        }
                        if let Some(work) = self.work {
                            let progress = self.file_transfer.as_ref().map_or_else(
                                || "Running".to_owned(),
                                |transfer| {
                                    let bytes = transfer.bytes.load(Ordering::Relaxed);
                                    if transfer.cancel.is_cancelled() {
                                        "Cancelling…".to_owned()
                                    } else if bytes != 0 {
                                        format!("{:.1} MiB copied", bytes as f64 / 1_048_576.0)
                                    } else {
                                        "Running".to_owned()
                                    }
                                },
                            );
                            let cancellable = self
                                .file_transfer
                                .as_ref()
                                .map(|t| !t.cancel.is_cancelled());
                            row_with_actions(
                                ui,
                                "play",
                                work.english.to_owned(),
                                &progress,
                                &[],
                                &mut |ui| {
                                    if let Some(can_cancel) = cancellable
                                        && chrome_icon("close", "Cancel transfer")
                                            .enabled(can_cancel)
                                            .show(ui)
                                            .clicked()
                                    {
                                        cancel_transfer = true;
                                    }
                                },
                            );
                            if self.file_transfer.is_some() {
                                ui.ctx().request_repaint_after(Duration::from_millis(150));
                            }
                        }
                        for (job, _) in &self.queued_catalog_jobs {
                            row_with_actions(ui, "clock", job.label(), "Queued", &[], &mut |_| {});
                        }
                        for job in self.background_jobs.queued() {
                            let id = job.id;
                            row_with_actions(
                                ui,
                                "clock",
                                job.task.title(&job.library_name),
                                "Queued",
                                &[],
                                &mut |ui| {
                                    if chrome_icon("close", "Remove queued job").show(ui).clicked()
                                    {
                                        cancel_queued_bg = Some(id);
                                    }
                                },
                            );
                        }
                        for job in self.background_jobs.paused() {
                            let id = job.id;
                            row_with_actions(
                                ui,
                                "pause",
                                job.title(),
                                &job.status_label(),
                                &[],
                                &mut |ui| {
                                    if chrome_icon("close", "Dismiss paused job")
                                        .show(ui)
                                        .clicked()
                                    {
                                        dismiss_paused_bg = Some(id);
                                    }
                                    if chrome_icon("play", "Resume job").show(ui).clicked() {
                                        resume_paused_bg = Some(id);
                                    }
                                },
                            );
                        }
                        {
                            if !self.job_reports.is_empty()
                                && (active != 0 || queued != 0 || paused != 0)
                            {
                                ui.separator();
                            }
                            if self.job_reports.is_empty()
                                && active == 0
                                && queued == 0
                                && paused == 0
                            {
                                Text::new(Word::plain("No recent jobs"))
                                    .role(TypeRole::Caption)
                                    .show(ui);
                            }
                            for (index, (title, status)) in self.job_reports.iter().enumerate() {
                                let icon = match status.tone {
                                    Tone::Good => "check",
                                    Tone::Bad => "close",
                                    _ => "info",
                                };
                                ui.push_id(("job-report", index), |ui| {
                                    row_with_actions(
                                        ui,
                                        icon,
                                        title.clone(),
                                        &status.summary,
                                        &status.details,
                                        &mut |ui| {
                                            if chrome_icon("close", "Dismiss notification")
                                                .size(ControlSize::Sm)
                                                .show(ui)
                                                .clicked()
                                            {
                                                dismiss_report = Some(index);
                                            }
                                            if chrome_icon("copy", "Copy job report")
                                                .size(ControlSize::Sm)
                                                .show(ui)
                                                .clicked()
                                            {
                                                let mut report =
                                                    format!("{title}\n{}", status.summary);
                                                if !status.details.is_empty() {
                                                    report.push('\n');
                                                    report.push_str(&status.details.join("\n"));
                                                }
                                                ui.ctx().copy_text(report);
                                                copied_report = true;
                                            }
                                        },
                                    );
                                });
                            }
                        }
                    });
            });
        if let Some(id) = pause_bg_id {
            self.background_jobs.pause_job(id);
        }
        if let Some(id) = cancel_queued_bg {
            self.background_jobs.cancel_queued(id);
        }
        if let Some(id) = resume_paused_bg {
            self.background_jobs.resume_paused(id);
        }
        if let Some(id) = dismiss_paused_bg {
            self.background_jobs.dismiss_paused(id);
        }
        if copied_report {
            self.announcement = Some(Word::plain("Job report copied").english.to_owned());
        }
        if let Some(index) = dismiss_report
            && index < self.job_reports.len()
        {
            self.job_reports.remove(index);
        }
        if cancel_transfer && let Some(transfer) = &self.file_transfer {
            transfer.cancel.cancel();
        }
        if shown.output.closed.is_some() || shown.output.picked.is_some() {
            self.job_history_open = false;
        }
    }

    pub(super) fn managed_resources_dialog(&mut self, ui: &mut Ui) {
        let Some(resources) = &self.managed_resources else {
            return;
        };
        let viewport = ui.ctx().content_rect();
        let width = (viewport.width() - 72.0).clamp(120.0, 480.0);
        let line_count = resources.files.len() + resources.dependents.len() + 4;
        let height = (line_count as f32 * 25.0).min((viewport.height() * 0.55).clamp(48.0, 400.0));
        let mut open = true;
        let shown = Dialog::prompt(Word::plain("Dependencies and usage"))
            .opened(Bind::bound(&mut open))
            .buttons([FooterButton::new(Word::plain("Close"), DialogRole::Accept)])
            .show(ui, |ui, _| {
                let (area, _) = ui.allocate_exact_size(
                    craft::egui::vec2(width, height),
                    craft::egui::Sense::hover(),
                );
                let _ = Stack::new()
                    .id_salt("managed-dependencies")
                    .scroll(Scroll::vertical())
                    .show_at(ui, area, |ui, _| {
                        Text::new(Word::plain("Dependencies"))
                            .role(TypeRole::BodyStrong)
                            .show(ui);
                        if resources.files.is_empty() {
                            Text::new(Word::plain("This import has no recorded dependencies."))
                                .show(ui);
                        } else if resources.files.len() == 1 {
                            Text::new(Word::plain("No external resources.")).show(ui);
                        }
                        for file in resources
                            .files
                            .iter()
                            .filter(|file| !file.relative_path.as_os_str().is_empty())
                        {
                            let path = file.relative_path.display();
                            if file.digest.is_none() {
                                Text::new(format!("{path} · Missing"))
                                    .tone(Tone::Warn)
                                    .show(ui);
                            } else {
                                Text::new(path.to_string()).show(ui);
                            }
                        }
                        ui.separator();
                        Text::new(Word::plain("Used by"))
                            .role(TypeRole::BodyStrong)
                            .show(ui);
                        if resources.dependents.is_empty() {
                            Text::new(Word::plain("No assets use this version.")).show(ui);
                        }
                        for dependent in &resources.dependents {
                            let name = if dependent.trashed {
                                format!("{} · In Trash", dependent.name)
                            } else {
                                dependent.name.clone()
                            };
                            Text::new(name).show(ui);
                        }
                    });
            });
        if shown.output.closed.is_some() || shown.output.picked.is_some() {
            self.managed_resources = None;
        }
    }

    pub(super) fn empty_trash_dialog(&mut self, ui: &mut Ui) {
        if !self.empty_trash_open {
            return;
        }
        let Some(library) = &self.library else {
            self.empty_trash_open = false;
            return;
        };
        let enabled = self.can_empty_trash();
        let kind = library.library.kind;
        let message = match kind {
            LibraryKind::Linked => {
                "All asset references in Trash will be permanently removed from this library. The original files will stay where they are."
            }
            LibraryKind::Managed => {
                "The managed files in Trash will be moved to the system trash. Their entries will be removed from this library."
            }
        };
        let shown = Dialog::prompt(Word::plain("Empty Trash?"))
            .opened(Bind::bound(&mut self.empty_trash_open))
            .buttons([
                FooterButton::new(Word::plain("Empty Trash"), DialogRole::Destructive)
                    .enabled(enabled),
                FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel),
            ])
            .show(ui, |ui, _| {
                Text::new(Word::plain(message)).show(ui);
            });
        if shown.output.closed.is_some() && shown.output.picked == Some(0) && enabled {
            self.submit(
                Operation::EmptyTrash(library.path.clone(), kind, self.browse.clone()),
                Word::plain("Emptying trash…"),
            );
        }
    }

    pub(super) fn ocr_download_dialog(&mut self, ui: &mut Ui) {
        let Some(dialog) = self.ocr_download_dialog.as_mut() else {
            return;
        };
        let downloading = dialog.is_downloading();
        let snap = dialog.snapshot();
        let mb = (dialog.approx_bytes as f64) / (1024.0 * 1024.0);
        let install_dir = dialog.install_dir.clone();
        let mut open = true;
        let buttons = if downloading {
            vec![FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel)]
        } else {
            vec![
                FooterButton::new(Word::plain("Download (~12 MB)"), DialogRole::Accept),
                FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel),
            ]
        };
        let shown = Dialog::prompt(Word::plain("Download local OCR models"))
            .opened(Bind::bound(&mut open))
            .buttons(buttons)
            .show(ui, |ui, _| {
                Text::new(Word::plain(
                    "AssetCraft uses local pure-Rust OCR (ocrs + rten) to extract searchable text from images and scanned PDFs 100% offline.",
                ))
                .show(ui);
                ui.add_space(Env::of(ui).tokens.space.gap.row);
                Text::new(format!(
                    "Download size: ~{mb:.1} MB (verified with SHA-256)\nShared Craft cache: {install_dir}"
                ))
                .role(TypeRole::Caption)
                .shade(Shade::Muted)
                .show(ui);
                if downloading {
                    ui.add_space(Env::of(ui).tokens.space.gap.section);
                    let pct = if snap.total_bytes > 0 {
                        (snap.downloaded_bytes as f32 / snap.total_bytes as f32).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let label = if snap.file_name.is_empty() {
                        format!("Downloading… {:.0}%", pct * 100.0)
                    } else {
                        format!("Downloading {} ({:.0}%)", snap.file_name, pct * 100.0)
                    };
                    Text::new(label).role(TypeRole::Caption).show(ui);
                    ui.add(craft::egui::ProgressBar::new(pct).animate(true));
                }
            });
        if shown.output.closed.is_some() || !open {
            if downloading {
                dialog.cancel();
                self.ocr_download_dialog = None;
            } else if shown.output.picked == Some(0) {
                desktop_recents::mark_ocr_prompt_seen();
                dialog.start_download();
            } else {
                desktop_recents::mark_ocr_prompt_seen();
                self.ocr_download_dialog = None;
            }
        }
    }

    pub(super) fn semantic_model_dialog(&mut self, ui: &mut Ui) {
        let Some(dialog) = self.semantic_download_dialog.as_mut() else {
            return;
        };
        let downloading = dialog.is_downloading();
        let snap = dialog.snapshot();
        let selected = dialog.selected_profile;
        let status = assetcraft::semantic_model_status(selected);
        let mb = (status.total_download_bytes as f64) / (1024.0 * 1024.0);
        let install_dir = status
            .install_dir
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "Platform cache directory".to_owned());
        let memory_state = self.background_jobs.shared_semantic_engine().memory_state();
        let active_compute_info = self
            .background_jobs
            .shared_semantic_engine()
            .active_device_info(self.semantic_compute);
        let audio_status = assetcraft::semantic_audio_addon_status();
        let audio_mb = (audio_status.total_download_bytes as f64) / (1024.0 * 1024.0);
        let lib_info = dialog.library.clone();
        let lib_stats = dialog.library_stats_for_selected(ui.ctx());
        let mut open = true;
        let mut pick_offline = false;
        let mut delete_cache = false;
        let mut unload_now = false;
        let mut download_audio_addon = false;
        let mut delete_audio_addon = false;
        let mut index_library_now = false;
        let mut new_profile = selected;
        let mut new_perf = self.semantic_perf;
        let mut new_compute = self.semantic_compute;

        let buttons = if downloading && dialog.is_offline_import() {
            vec![FooterButton::new(Word::plain("Importing…"), DialogRole::Cancel).enabled(false)]
        } else if downloading {
            vec![FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel)]
        } else if status.installed {
            vec![
                FooterButton::new(Word::plain("Use this model"), DialogRole::Accept),
                FooterButton::new(Word::plain("Close"), DialogRole::Cancel),
            ]
        } else {
            vec![
                FooterButton::new(format!("Download (~{mb:.0} MB)"), DialogRole::Accept),
                FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel),
            ]
        };

        let shown = Dialog::prompt(Word::plain("Local Semantic AI Models"))
            .id_salt("semantic-model-dialog")
            .opened(Bind::bound(&mut open))
            .buttons(buttons)
            .show(ui, |ui, _| {
                let gap_tight = Env::of(ui).tokens.space.gap.tight;
                let gap_row = Env::of(ui).tokens.space.gap.row;
                let gap_section = Env::of(ui).tokens.space.gap.section;

                Text::new(Word::plain(
                    "100% local, offline Apache-2.0 models for natural-language search, Find Similar, and zero-shot tag suggestions.",
                ))
                .role(TypeRole::Caption)
                .shade(Shade::Muted)
                .show(ui);
                ui.add_space(gap_row);

                // Section 1: Model profile cards (Standard vs Max).
                Text::new(Word::plain("Model profile"))
                    .role(TypeRole::SectionCaption)
                    .shade(Shade::Muted)
                    .show(ui);
                ui.add_space(gap_tight);

                for profile in assetcraft::SemanticModelProfile::ALL {
                    let p_status = assetcraft::semantic_model_status(profile);
                    let p_mb = (p_status.total_download_bytes as f64) / (1024.0 * 1024.0);
                    let is_selected = new_profile == profile;
                    let is_active = self.semantic_profile == profile && p_status.installed;
                    let (title, subtitle, specs) = match profile {
                        assetcraft::SemanticModelProfile::CompactSiglip2 => (
                            "Standard · SigLIP 2 Base",
                            "Fast CPU-first multimodal search across images, PDFs, 3D & video.",
                            format!("~{p_mb:.0} MB download · ~495 MB RAM"),
                        ),
                        assetcraft::SemanticModelProfile::MaxEmbeddingGemma2 => (
                            "Max · EmbeddingGemma 2",
                            "Highest IT/EN accuracy, 8K chunked documents & optional audio search.",
                            format!("~{p_mb:.0} MB download · ~1.9 GB RAM (auto-unload)"),
                        ),
                    };
                    let badge = if is_active {
                        "Active"
                    } else if p_status.installed {
                        "Installed"
                    } else {
                        "Not installed"
                    };

                    let visuals = ui.visuals();
                    let fill = if is_selected {
                        visuals.selection.bg_fill.gamma_multiply(0.28)
                    } else {
                        visuals.faint_bg_color
                    };
                    let stroke = if is_selected {
                        visuals.selection.stroke
                    } else {
                        visuals.widgets.noninteractive.bg_stroke
                    };
                    let card = craft::egui::Frame::new()
                        .fill(fill)
                        .stroke(stroke)
                        .corner_radius(craft::egui::CornerRadius::same(6))
                        .inner_margin(craft::egui::Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                Text::new(title).role(TypeRole::BodyStrong).show(ui);
                                ui.with_layout(
                                    Layout::right_to_left(Align::Center),
                                    |ui| {
                                        let tone = if is_active || p_status.installed {
                                            Tone::Good
                                        } else {
                                            Tone::Info
                                        };
                                        Text::new(badge)
                                            .role(TypeRole::Caption)
                                            .tone(tone)
                                            .show(ui);
                                    },
                                );
                            });
                            Text::new(subtitle)
                                .role(TypeRole::Caption)
                                .shade(Shade::Muted)
                                .show(ui);
                            Text::new(specs)
                                .role(TypeRole::Caption)
                                .shade(Shade::Muted)
                                .show(ui);
                        });
                    if !downloading
                        && !craft::ui::runtime::measure::active(ui.ctx())
                        && !ui.is_sizing_pass()
                        && ui
                            .interact(
                                card.response.rect,
                                ui.make_persistent_id(("semantic-model-profile", profile.model_id())),
                                craft::egui::Sense::click(),
                            )
                            .clicked()
                    {
                        new_profile = profile;
                    }
                    ui.add_space(gap_tight);
                }

                // Optional Audio add-on nested cleanly under Max when installed.
                if !downloading
                    && selected == assetcraft::SemanticModelProfile::MaxEmbeddingGemma2
                    && status.installed
                {
                    craft::egui::Frame::new()
                        .fill(ui.visuals().faint_bg_color)
                        .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
                        .corner_radius(craft::egui::CornerRadius::same(6))
                        .inner_margin(craft::egui::Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal_wrapped(|ui| {
                                let audio_label = if audio_status.installed {
                                    "Audio search add-on: Installed (WAV/MP3/FLAC/M4A/OGG/AIFF)"
                                        .to_owned()
                                } else {
                                    format!(
                                        "Optional audio search add-on (~{audio_mb:.0} MB): natural-language search over audio"
                                    )
                                };
                                Text::new(audio_label)
                                    .role(TypeRole::Caption)
                                    .shade(Shade::Muted)
                                    .show(ui);
                                if audio_status.installed {
                                    if Button::new(Word::plain("Remove audio add-on"))
                                        .size(ControlSize::Sm)
                                        .variant(Variant::DANGER)
                                        .show(ui)
                                        .clicked()
                                    {
                                        delete_audio_addon = true;
                                    }
                                } else if Button::new(format!(
                                    "Download audio add-on (~{audio_mb:.0} MB)"
                                ))
                                .size(ControlSize::Sm)
                                .show(ui)
                                .clicked()
                                {
                                    download_audio_addon = true;
                                }
                            });
                        });
                    ui.add_space(gap_tight);
                }

                // Section 2: Current open library live index status.
                if let Some((_, ref lib_name)) = lib_info {
                    ui.add_space(gap_tight);
                    Divider::horizontal().show(ui);
                    ui.add_space(gap_tight);
                    Text::new(format!("Library index · {lib_name}"))
                        .role(TypeRole::SectionCaption)
                        .shade(Shade::Muted)
                        .show(ui);
                    ui.add_space(gap_tight);
                    match &lib_stats {
                        Some(Ok(stats)) => {
                            let summary = if stats.audio_count > 0
                                || (selected == assetcraft::SemanticModelProfile::MaxEmbeddingGemma2
                                    && audio_status.installed)
                            {
                                format!(
                                    "{} visual · {} text · {} audio indexed · {} pending",
                                    stats.visual_count,
                                    stats.text_count,
                                    stats.audio_count,
                                    stats.pending_assets
                                )
                            } else {
                                format!(
                                    "{} visual · {} text indexed · {} pending",
                                    stats.visual_count, stats.text_count, stats.pending_assets
                                )
                            };
                            ui.horizontal_wrapped(|ui| {
                                Text::new(summary)
                                    .role(TypeRole::Caption)
                                    .shade(Shade::Muted)
                                    .show(ui);
                                if !downloading
                                    && status.installed
                                    && stats.pending_assets > 0
                                    && Button::new(Word::plain("Index library now"))
                                        .size(ControlSize::Sm)
                                        .variant(Variant::PRIMARY)
                                        .show(ui)
                                        .clicked()
                                {
                                    index_library_now = true;
                                }
                            });
                        }
                        Some(Err(err)) => {
                            Text::new(format!("Could not read library index stats: {err}"))
                                .role(TypeRole::Caption)
                                .tone(Tone::Warn)
                                .show(ui);
                        }
                        None => {
                            Text::new(Word::plain("Checking library index…"))
                                .role(TypeRole::Caption)
                                .shade(Shade::Muted)
                                .show(ui);
                        }
                    }
                }

                // Section 3: Background performance & memory.
                ui.add_space(gap_tight);
                Divider::horizontal().show(ui);
                ui.add_space(gap_tight);
                Text::new(Word::plain("Performance & memory"))
                    .role(TypeRole::SectionCaption)
                    .shade(Shade::Muted)
                    .show(ui);
                ui.add_space(gap_tight);
                ui.horizontal_wrapped(|ui| {
                    for perf in desktop_semantic::SemanticPerfProfile::ALL {
                        let active = new_perf == perf;
                        let mut btn = Button::new(Word::plain(perf.label()))
                            .size(ControlSize::Sm)
                            .enabled(!downloading);
                        if active {
                            btn = btn.variant(Variant::PRIMARY);
                        }
                        if btn.show(ui).clicked() {
                            new_perf = perf;
                        }
                    }
                });

                ui.add_space(gap_tight);
                ui.horizontal_wrapped(|ui| {
                    Text::new(Word::plain("Compute:"))
                        .role(TypeRole::Caption)
                        .shade(Shade::Muted)
                        .show(ui);
                    for pref in assetcraft::ComputeDevicePreference::ALL {
                        let active = new_compute == pref;
                        let mut btn = Button::new(Word::plain(pref.label()))
                            .size(ControlSize::Sm)
                            .enabled(!downloading);
                        if active {
                            btn = btn.variant(Variant::PRIMARY);
                        }
                        if btn.show(ui).clicked() {
                            new_compute = pref;
                        }
                    }
                });

                ui.add_space(gap_tight);
                let compute_desc = if active_compute_info.is_gpu {
                    let prec = if active_compute_info.supports_f16 {
                        "FP16"
                    } else {
                        "FP32"
                    };
                    format!("Active compute: GPU · {} ({prec})", active_compute_info.label)
                } else {
                    format!("Active compute: {}", active_compute_info.label)
                };
                if active_compute_info.is_gpu {
                    Text::new(compute_desc)
                        .role(TypeRole::Caption)
                        .tone(Tone::Good)
                        .show(ui);
                } else {
                    Text::new(compute_desc)
                        .role(TypeRole::Caption)
                        .shade(Shade::Muted)
                        .show(ui);
                }

                let mem_state = match memory_state {
                    Some(true) if active_compute_info.is_gpu => "Loaded in VRAM/RAM",
                    Some(true) => "Loaded in RAM",
                    Some(false) => "Unloaded (0 MB)",
                    None => "Model in use",
                };
                Text::new(format!("Engine memory: {mem_state} · SHA-256 verified"))
                    .role(TypeRole::Caption)
                    .shade(Shade::Muted)
                    .show(ui);
                Text::new(format!("Cache: {install_dir}"))
                    .role(TypeRole::Caption)
                    .shade(Shade::Muted)
                    .elide(Elide::Middle)
                    .show(ui)
                    .on_hover_text(install_dir.clone());

                if !downloading {
                    ui.add_space(gap_row);
                    ui.horizontal_wrapped(|ui| {
                        if Button::new(Word::plain("Import offline folder…"))
                            .size(ControlSize::Sm)
                            .show(ui)
                            .clicked()
                        {
                            pick_offline = true;
                        }
                        if memory_state == Some(true)
                            && Button::new(Word::plain(if active_compute_info.is_gpu {
                                "Unload from VRAM/RAM"
                            } else {
                                "Unload from RAM"
                            }))
                            .size(ControlSize::Sm)
                            .show(ui)
                            .clicked()
                        {
                            unload_now = true;
                        }
                        if status.installed
                            && Button::new(Word::plain("Delete cached model"))
                                .size(ControlSize::Sm)
                                .variant(Variant::DANGER)
                                .show(ui)
                                .clicked()
                        {
                            delete_cache = true;
                        }
                    });
                }

                if downloading {
                    ui.add_space(gap_section);
                    if dialog.is_offline_import() {
                        let label = if snap.file_name.is_empty() {
                            "Importing offline models…".to_owned()
                        } else {
                            snap.file_name.clone()
                        };
                        Text::new(label).role(TypeRole::Caption).show(ui);
                        ui.add(craft::egui::ProgressBar::new(0.5).animate(true));
                    } else {
                        let pct = if snap.total_bytes > 0 {
                            (snap.downloaded_bytes as f32 / snap.total_bytes as f32)
                                .clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        let label = if snap.file_name.is_empty() {
                            format!("Downloading… {:.0}%", pct * 100.0)
                        } else {
                            format!("Downloading {} ({:.0}%)", snap.file_name, pct * 100.0)
                        };
                        Text::new(label).role(TypeRole::Caption).show(ui);
                        ui.add(craft::egui::ProgressBar::new(pct).animate(true));
                    }
                }
            });

        if new_profile != selected {
            dialog.selected_profile = new_profile;
            dialog.refresh_library_stats();
        }
        if new_perf != self.semantic_perf {
            self.set_semantic_perf(new_perf);
        }
        if new_compute != self.semantic_compute {
            self.set_semantic_compute(new_compute);
        }
        if unload_now {
            self.background_jobs.shared_semantic_engine().unload();
            notify_model_result(
                ui.ctx(),
                Tone::Good,
                "Semantic AI models unloaded from memory",
                Vec::new(),
            );
        }
        if delete_cache {
            let shared = self.background_jobs.shared_semantic_engine();
            if let Some(d) = self.semantic_download_dialog.as_mut() {
                match d.delete_selected_cache(&shared) {
                    Ok(()) => notify_model_result(
                        ui.ctx(),
                        Tone::Good,
                        format!(
                            "Removed cached {} models",
                            d.selected_profile.display_name()
                        ),
                        Vec::new(),
                    ),
                    Err(err) => notify_model_result(
                        ui.ctx(),
                        Tone::Bad,
                        "Could not remove cached models",
                        vec![err],
                    ),
                }
            }
        }
        if download_audio_addon && let Some(d) = self.semantic_download_dialog.as_mut() {
            d.start_audio_addon_download();
        }
        if delete_audio_addon {
            let shared = self.background_jobs.shared_semantic_engine();
            if let Some(d) = self.semantic_download_dialog.as_mut() {
                match d.delete_audio_addon(&shared) {
                    Ok(()) => {
                        d.refresh_library_stats();
                        notify_model_result(
                            ui.ctx(),
                            Tone::Good,
                            "Removed EmbeddingGemma 2 audio encoder add-on",
                            Vec::new(),
                        );
                    }
                    Err(err) => notify_model_result(
                        ui.ctx(),
                        Tone::Bad,
                        "Could not remove the audio encoder add-on",
                        vec![err],
                    ),
                }
            }
        }
        if pick_offline {
            self.pick(
                Pick::ImportSemanticModels,
                PickRequest::folder("import-semantic-models")
                    .title("Choose folder containing downloaded model files"),
            );
        }
        if index_library_now && let Some((path, name)) = lib_info {
            self.set_semantic_profile(new_profile);
            self.semantic_download_dialog = None;
            self.request_library_semantic(path, name, false);
            return;
        }

        if shown.output.closed.is_some() || !open {
            if downloading {
                if !self
                    .semantic_download_dialog
                    .as_ref()
                    .is_some_and(|d| d.is_offline_import())
                {
                    if let Some(d) = self.semantic_download_dialog.as_ref() {
                        d.cancel();
                    }
                    self.semantic_download_dialog = None;
                }
            } else if shown.output.picked == Some(0) {
                let chosen_profile = self
                    .semantic_download_dialog
                    .as_ref()
                    .map(|d| d.selected_profile)
                    .unwrap_or(self.semantic_profile);
                if assetcraft::semantic_model_status(chosen_profile).installed {
                    self.set_semantic_profile(chosen_profile);
                    let pending = self
                        .semantic_download_dialog
                        .take()
                        .and_then(|d| d.pending_action);
                    self.run_pending_semantic_action(pending);
                } else if let Some(d) = self.semantic_download_dialog.as_mut() {
                    d.start_download();
                }
            } else {
                self.semantic_download_dialog = None;
            }
        }
    }

    pub(super) fn watch_folders_dialog(&mut self, ui: &mut Ui) {
        let idle = self.idle();
        let Some(mut state) = self.watch_folders_dialog.take() else {
            return;
        };

        let mut open = true;
        let mut pick_folder = false;
        let mut add_watch: Option<(PathBuf, Option<Uuid>, bool)> = None;
        let mut toggle_watch: Option<(Uuid, bool)> = None;
        let mut scan_one: Option<Uuid> = None;
        let mut remove_one: Option<Uuid> = None;
        let mut scan_all = false;

        let any_enabled = state.watches.iter().any(|w| w.enabled);
        let categories = self.categories.clone();
        let can_pick_categories = self
            .library
            .as_ref()
            .is_some_and(|lib| lib.path == state.catalog_path);

        let title = format!("Watched Folders — {}", state.library_name);
        let buttons = [
            FooterButton::new(Word::plain("Scan all now"), DialogRole::Accept)
                .enabled(idle && !state.loading && any_enabled),
            FooterButton::new(Word::plain("Close"), DialogRole::Cancel),
        ];

        let shown = Dialog::prompt(title)
            .opened(Bind::bound(&mut open))
            .buttons(buttons)
            .show(ui, |ui, _| {
                ui.set_min_width(560.0);
                ui.set_max_width(640.0);

                Text::new(Word::plain(
                    "Watched folders automatically import newly added creative files into this library.",
                ))
                .role(TypeRole::Caption)
                .shade(Shade::Muted)
                .show(ui);

                if let Some(status) = &state.status {
                    ui.add_space(6.0);
                    Text::new(status.clone())
                        .role(TypeRole::Caption)
                        .show(ui);
                }

                ui.add_space(10.0);
                Text::new(Word::plain("Add watched folder"))
                    .role(TypeRole::SectionCaption)
                    .shade(Shade::Muted)
                    .show(ui);
                ui.add_space(4.0);

                ui.horizontal_wrapped(|ui| {
                    let folder_label = state
                        .draft_folder
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "Choose folder…".to_owned());
                    if Button::new(folder_label)
                        .size(ControlSize::Sm)
                        .enabled(idle)
                        .show(ui)
                        .clicked()
                    {
                        pick_folder = true;
                    }

                    if can_pick_categories {
                        let category_label = state
                            .draft_category
                            .and_then(|cid| categories.iter().find(|c| c.id == cid))
                            .map(|c| format!("Category: {}", c.name))
                            .unwrap_or_else(|| "Category: None".to_owned());
                        let cat_btn = Button::new(category_label)
                            .size(ControlSize::Sm)
                            .enabled(idle)
                            .show(ui);
                        let _ = Menu::new(Word::plain("Target category"))
                            .opened_by(&cat_btn, Trigger::Click)
                            .show(ui, |ui, _| {
                                if MenuItem::new(Word::plain("None (All assets)"))
                                    .check(state.draft_category.is_none())
                                    .show(ui)
                                    .ran
                                {
                                    state.draft_category = None;
                                }
                                for cat in &categories {
                                    if MenuItem::new(cat.name.clone())
                                        .check(state.draft_category == Some(cat.id))
                                        .show(ui)
                                        .ran
                                    {
                                        state.draft_category = Some(cat.id);
                                    }
                                }
                            });
                    }

                    Checkbox::new(Bind::bound(&mut state.draft_recursive))
                        .label(Word::plain("Recursive"))
                        .enabled(idle)
                        .show(ui);

                    if Button::new(Word::plain("Add"))
                        .size(ControlSize::Sm)
                        .enabled(idle && state.draft_folder.is_some())
                        .show(ui)
                        .clicked()
                        && let Some(folder) = state.draft_folder.clone()
                    {
                        add_watch = Some((folder, state.draft_category, state.draft_recursive));
                    }
                });

                ui.add_space(12.0);
                Divider::horizontal().show(ui);
                ui.add_space(8.0);

                Text::new(Word::plain("Configured folders"))
                    .role(TypeRole::SectionCaption)
                    .shade(Shade::Muted)
                    .show(ui);
                ui.add_space(4.0);

                if state.loading {
                    Text::new(Word::plain("Loading watched folders…"))
                        .shade(Shade::Muted)
                        .show(ui);
                } else if state.watches.is_empty() {
                    Text::new(Word::plain("No watched folders configured yet."))
                        .shade(Shade::Muted)
                        .show(ui);
                } else {
                    craft::egui::ScrollArea::vertical()
                        .max_height(260.0)
                        .show(ui, |ui| {
                            for watch in &state.watches {
                                ui.horizontal(|ui| {
                                    let mut enabled = watch.enabled;
                                    Checkbox::new(Bind::bound(&mut enabled))
                                        .enabled(idle)
                                        .show(ui);
                                    if enabled != watch.enabled {
                                        toggle_watch = Some((watch.id, enabled));
                                    }

                                    ui.vertical(|ui| {
                                        Text::new(watch.folder_path.display().to_string()).show(ui);
                                        let mut detail_parts = Vec::new();
                                        detail_parts.push(if watch.recursive {
                                            "Recursive".to_owned()
                                        } else {
                                            "Top-level only".to_owned()
                                        });
                                        if let Some(cid) = watch.category_id {
                                            let cat_name = categories
                                                .iter()
                                                .find(|c| c.id == cid)
                                                .map(|c| c.name.as_str())
                                                .unwrap_or("Category");
                                            detail_parts.push(format!("→ {cat_name}"));
                                        }
                                        Text::new(detail_parts.join(" · "))
                                            .role(TypeRole::Caption)
                                            .shade(Shade::Muted)
                                            .show(ui);
                                    });

                                    ui.with_layout(
                                        craft::egui::Layout::right_to_left(
                                            craft::egui::Align::Center,
                                        ),
                                        |ui| {
                                            if Button::new(Word::plain("Remove"))
                                                .size(ControlSize::Sm)
                                                .enabled(idle)
                                                .show(ui)
                                                .clicked()
                                            {
                                                remove_one = Some(watch.id);
                                            }
                                            if Button::new(Word::plain("Scan now"))
                                                .size(ControlSize::Sm)
                                                .enabled(idle)
                                                .show(ui)
                                                .clicked()
                                            {
                                                scan_one = Some(watch.id);
                                            }
                                        },
                                    );
                                });
                                ui.add_space(4.0);
                            }
                        });
                }
            });

        if shown.output.picked == Some(0) {
            scan_all = true;
        }

        let keep_open = shown.output.closed.is_none() || scan_all;
        if keep_open {
            if let Some((folder, category_id, recursive)) = add_watch {
                state.draft_folder = None;
                let catalog_path = state.catalog_path.clone();
                self.watch_folders_dialog = Some(state);
                self.submit(
                    Operation::AddWatchFolder(catalog_path, folder, category_id, recursive),
                    Word::plain("Adding watched folder…"),
                );
            } else if let Some((watch_id, enabled)) = toggle_watch {
                let catalog_path = state.catalog_path.clone();
                self.watch_folders_dialog = Some(state);
                self.submit(
                    Operation::SetWatchFolderEnabled(catalog_path, watch_id, enabled),
                    Word::plain("Updating watched folder…"),
                );
            } else if let Some(watch_id) = scan_one {
                let catalog_path = state.catalog_path.clone();
                self.watch_folders_dialog = Some(state);
                self.submit(
                    Operation::ScanWatchFolder(catalog_path, Some(watch_id)),
                    Word::plain("Scanning watched folder…"),
                );
            } else if let Some(watch_id) = remove_one {
                let catalog_path = state.catalog_path.clone();
                self.watch_folders_dialog = Some(state);
                self.submit(
                    Operation::RemoveWatchFolder(catalog_path, watch_id),
                    Word::plain("Removing watched folder…"),
                );
            } else if scan_all {
                let catalog_path = state.catalog_path.clone();
                self.watch_folders_dialog = Some(state);
                self.submit(
                    Operation::ScanWatchFolder(catalog_path, None),
                    Word::plain("Scanning watched folders…"),
                );
            } else {
                self.watch_folders_dialog = Some(state);
                if pick_folder {
                    self.pick(
                        Pick::WatchFolder,
                        PickRequest::folder("watch-folder").title("Choose folder to watch"),
                    );
                }
            }
        }
    }
}
