use super::*;

impl Desktop {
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

    pub(super) fn manage_tags_dialog(&mut self, ui: &mut Ui) {
        const TAG_NAME: ColumnKey = ColumnKey::new("tag-name");
        const TAG_USES: ColumnKey = ColumnKey::new("tag-uses");
        let visible = self.tag_draft.is_some() && self.library.is_some();
        let mut open = visible;
        let idle = self.idle();
        let mut empty = String::new();
        let draft = self.tag_draft.as_mut().unwrap_or(&mut empty);
        let buttons = [
            FooterButton::new(Word::plain("Create tag"), DialogRole::Accept)
                .enabled(idle && !draft.trim().is_empty())
                .stays_open(true),
            FooterButton::new(Word::plain("Close"), DialogRole::Cancel),
        ];
        let shown = Dialog::prompt(Word::plain("Manage tags"))
            .opened(Bind::bound(&mut open))
            .buttons(buttons)
            .show(ui, |ui, _| {
                set_tag_dialog_width(ui);
                if let Some(status) = &self.status {
                    Notice::new(status.tone, status.summary.clone()).show(ui);
                }
                let entered = TextField::new(Word::plain("Tag name"), Bind::bound(&mut *draft))
                    .placeholder(Word::plain("New tag name"))
                    .submits()
                    .enabled(idle)
                    .sizing(Sizing::FillWidth)
                    .show(ui)
                    .submitted;
                let entries: Vec<_> = self.organization.tags.iter().collect();
                let source = keyed(&entries, |(tag, _)| (*tag).clone())
                    .with_text(|(tag, _)| Cow::Borrowed(tag.as_str()));
                let columns = vec![
                    ColumnSpec::new(TAG_NAME, Word::plain("Tag"), ColumnWidth::fill(1.0)),
                    ColumnSpec::new(TAG_USES, Word::plain("Uses"), ColumnWidth::Content),
                ];
                List::new(Word::plain("Library tags"))
                    .columns(columns)
                    .header(false)
                    .natural_height(true)
                    .max_rows(8)
                    .empty(Word::plain("No tags in this library"))
                    .sizing(Sizing::FillWidth)
                    .show_items(ui, &source, &mut |tag, cx| {
                        ListRow::new(tag.clone())
                            .cells(cx.cells())
                            .cell(TAG_USES, self.organization.tags[tag].to_string())
                            .cell_muted(TAG_USES)
                            .tooltip(tag.clone())
                    });
                entered
            });
        if visible && shown.output.closed.is_some() {
            self.tag_draft = None;
        } else if visible
            && idle
            && (shown.output.picked == Some(0) || shown.inner.unwrap_or(false))
            && !draft.trim().is_empty()
            && let Some(library) = &self.library
        {
            let tag = draft.trim().to_owned();
            self.submit(
                Operation::CreateTag(library.path.clone(), tag),
                Word::plain("Creating tag…"),
            );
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

    #[cfg(target_os = "linux")]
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
                                                .show(ui)
                                                .clicked()
                                            {
                                                dismiss_report = Some(index);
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
}
