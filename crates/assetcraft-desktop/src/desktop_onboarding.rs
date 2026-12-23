use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use assetcraft::{
    ComputeDevicePreference, OcrDownloadProgress, SemanticDownloadProgress, SemanticModelProfile,
    download_ocrs_models, download_semantic_models, ocrs_model_status, semantic_model_status,
};
use craft::egui::{ProgressBar, Ui};
use craft::theme::TypeRole;
use craft::theme::variant::Tone;
use craft::theme_store::SelectionChange;
use craft::theme_store::ui::AppearancePage;
use craft::ui::choice::Checkbox;
use craft::ui::contract::{Bind, Entry, Props as _, Show as _, ShowContainer as _};
use craft::ui::dialog::Dialog;
use craft::ui::display::{Shade, Text};
use craft::ui::pickers::Select;
use craft::ui::runtime::env::{Env, Word};
use craft::ui::sections::{DialogRole, FooterButton};

use super::desktop_preferences::SuiteThemeState;
use super::desktop_semantic::SemanticPerfProfile;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OnboardingStep {
    Appearance,
    LocalAi,
    Ready,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SemanticInstallChoice {
    Skip,
    Standard,
    Max,
}

#[derive(Clone, Debug, Default)]
struct OnboardingDownloadSnapshot {
    stage_label: String,
    file_name: String,
    downloaded_bytes: u64,
    total_bytes: u64,
    done: bool,
    cancelled: bool,
    error: Option<String>,
    installed_ocr: bool,
    installed_semantic: Option<SemanticModelProfile>,
}

/// Outcome returned by [`OnboardingDialog::show`] each frame.
pub(super) struct OnboardingOutcome {
    pub(super) close: bool,
    pub(super) finish_action: Option<OnboardingFinishAction>,
    pub(super) apply_ai_prefs: Option<OnboardingAiSettings>,
    pub(super) toast: Option<(Tone, String)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OnboardingFinishAction {
    StartBrowsing,
    CreateLibrary,
    OpenLibrary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct OnboardingAiSettings {
    pub(super) auto_ocr: bool,
    pub(super) semantic_profile: SemanticModelProfile,
    pub(super) semantic_perf: SemanticPerfProfile,
    pub(super) semantic_compute: ComputeDevicePreference,
}

pub(super) struct OnboardingDialog {
    pub(super) step: OnboardingStep,
    disable_all_ai: bool,
    install_ocr: bool,
    auto_ocr: bool,
    semantic_choice: SemanticInstallChoice,
    semantic_perf: SemanticPerfProfile,
    semantic_compute: ComputeDevicePreference,
    cancel: Arc<AtomicBool>,
    download_state: Arc<Mutex<OnboardingDownloadSnapshot>>,
    downloading: bool,
}

impl OnboardingDialog {
    pub(super) fn new(
        disable_all_ai: bool,
        auto_ocr: bool,
        semantic_profile: SemanticModelProfile,
        semantic_perf: SemanticPerfProfile,
        semantic_compute: ComputeDevicePreference,
    ) -> Self {
        let ocr_installed = ocrs_model_status().installed;
        let semantic_choice = if semantic_model_status(semantic_profile).installed {
            match semantic_profile {
                SemanticModelProfile::CompactSiglip2 => SemanticInstallChoice::Standard,
                SemanticModelProfile::MaxEmbeddingGemma2 => SemanticInstallChoice::Max,
            }
        } else {
            SemanticInstallChoice::Skip
        };
        Self {
            step: OnboardingStep::Appearance,
            disable_all_ai,
            install_ocr: ocr_installed,
            auto_ocr,
            semantic_choice,
            semantic_perf,
            semantic_compute,
            cancel: Arc::new(AtomicBool::new(false)),
            download_state: Arc::new(Mutex::new(OnboardingDownloadSnapshot::default())),
            downloading: false,
        }
    }

    fn selected_semantic_profile(&self) -> Option<SemanticModelProfile> {
        match self.semantic_choice {
            SemanticInstallChoice::Skip => None,
            SemanticInstallChoice::Standard => Some(SemanticModelProfile::CompactSiglip2),
            SemanticInstallChoice::Max => Some(SemanticModelProfile::MaxEmbeddingGemma2),
        }
    }

    fn needs_download(&self) -> (bool, Option<SemanticModelProfile>) {
        let need_ocr = self.install_ocr && !ocrs_model_status().installed;
        let need_semantic = self
            .selected_semantic_profile()
            .filter(|profile| !semantic_model_status(*profile).installed);
        (need_ocr, need_semantic)
    }

    fn start_downloads(&mut self, need_ocr: bool, need_semantic: Option<SemanticModelProfile>) {
        if self.downloading {
            return;
        }
        self.downloading = true;
        self.cancel.store(false, Ordering::Relaxed);
        if let Ok(mut guard) = self.download_state.lock() {
            *guard = OnboardingDownloadSnapshot::default();
        }
        let cancel = Arc::clone(&self.cancel);
        let state = Arc::clone(&self.download_state);
        if let Err(err) = std::thread::Builder::new()
            .name("assetcraft-onboarding-download".to_owned())
            .spawn(move || {
                struct FinishGuard(Arc<Mutex<OnboardingDownloadSnapshot>>);
                impl Drop for FinishGuard {
                    fn drop(&mut self) {
                        if let Ok(mut guard) = self.0.lock()
                            && !guard.done
                        {
                            if guard.error.is_none() && !guard.cancelled {
                                guard.error = Some(
                                    "Model download stopped unexpectedly before finishing."
                                        .to_owned(),
                                );
                            }
                            guard.done = true;
                        }
                    }
                }
                let _guard = FinishGuard(Arc::clone(&state));

                if need_ocr {
                    if let Ok(mut guard) = state.lock() {
                        guard.stage_label = "Downloading Local OCR models…".to_owned();
                        guard.downloaded_bytes = 0;
                        guard.total_bytes = ocrs_model_status().total_download_bytes;
                    }
                    let res = download_ocrs_models(|progress: OcrDownloadProgress| {
                        if let Ok(mut guard) = state.lock() {
                            guard.file_name = progress.file_name;
                            guard.downloaded_bytes = progress.downloaded_bytes;
                            guard.total_bytes = progress.total_bytes;
                        }
                        !cancel.load(Ordering::Relaxed)
                    });
                    match res {
                        Ok(_) => {
                            if let Ok(mut guard) = state.lock() {
                                guard.installed_ocr = true;
                            }
                        }
                        Err(assetcraft::OcrError::Cancelled) => {
                            if let Ok(mut guard) = state.lock() {
                                guard.cancelled = true;
                                guard.done = true;
                            }
                            return;
                        }
                        Err(err) => {
                            if let Ok(mut guard) = state.lock() {
                                guard.error = Some(format!("OCR download failed: {err}"));
                                guard.done = true;
                            }
                            return;
                        }
                    }
                }

                if let Some(profile) = need_semantic {
                    if let Ok(mut guard) = state.lock() {
                        guard.stage_label = format!("Downloading {}…", profile.display_name());
                        guard.file_name.clear();
                        guard.downloaded_bytes = 0;
                        guard.total_bytes = semantic_model_status(profile).total_download_bytes;
                    }
                    let res =
                        download_semantic_models(profile, |progress: SemanticDownloadProgress| {
                            if let Ok(mut guard) = state.lock() {
                                guard.file_name = progress.file_name;
                                guard.downloaded_bytes = progress.downloaded_bytes;
                                guard.total_bytes = progress.total_bytes;
                            }
                            !cancel.load(Ordering::Relaxed)
                        });
                    match res {
                        Ok(_) => {
                            if let Ok(mut guard) = state.lock() {
                                guard.installed_semantic = Some(profile);
                            }
                        }
                        Err(assetcraft::SemanticError::Cancelled) => {
                            if let Ok(mut guard) = state.lock() {
                                guard.cancelled = true;
                                guard.done = true;
                            }
                            return;
                        }
                        Err(err) => {
                            if let Ok(mut guard) = state.lock() {
                                guard.error =
                                    Some(format!("Semantic model download failed: {err}"));
                                guard.done = true;
                            }
                            return;
                        }
                    }
                }

                if let Ok(mut guard) = state.lock() {
                    guard.done = true;
                }
            })
            && let Ok(mut guard) = self.download_state.lock()
        {
            guard.error = Some(format!("Could not start download worker: {err}"));
            guard.done = true;
        }
    }

    fn ai_settings(&self) -> OnboardingAiSettings {
        let semantic_profile = self
            .selected_semantic_profile()
            .unwrap_or(SemanticModelProfile::CompactSiglip2);
        OnboardingAiSettings {
            auto_ocr: self.auto_ocr,
            semantic_profile,
            semantic_perf: self.semantic_perf,
            semantic_compute: self.semantic_compute,
        }
    }

    pub(super) fn show(
        &mut self,
        ui: &mut Ui,
        theme_state: &mut SuiteThemeState,
        system_dark: bool,
    ) -> OnboardingOutcome {
        let mut outcome = OnboardingOutcome {
            close: false,
            finish_action: None,
            apply_ai_prefs: None,
            toast: None,
        };

        // Poll active downloads
        if self.downloading {
            let snap = self
                .download_state
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default();
            if snap.done {
                self.downloading = false;
                if snap.cancelled {
                    outcome.toast = Some((Tone::Neutral, "Model download cancelled.".to_owned()));
                } else if let Some(err) = snap.error {
                    outcome.toast = Some((Tone::Bad, err));
                } else {
                    outcome.apply_ai_prefs = Some(self.ai_settings());
                    let msg = match (snap.installed_ocr, snap.installed_semantic) {
                        (true, Some(profile)) => {
                            format!("Installed Local OCR and {} models.", profile.display_name())
                        }
                        (true, None) => "Installed Local OCR models.".to_owned(),
                        (false, Some(profile)) => {
                            format!("Installed {} models.", profile.display_name())
                        }
                        (false, None) => "Local AI settings saved.".to_owned(),
                    };
                    outcome.toast = Some((Tone::Good, msg));
                    self.step = OnboardingStep::Ready;
                }
            } else {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(80));
            }
        }

        if self.disable_all_ai && self.step == OnboardingStep::LocalAi {
            self.step = OnboardingStep::Ready;
        }
        let (need_ocr, need_semantic) = if self.disable_all_ai {
            (false, None)
        } else {
            self.needs_download()
        };
        let has_downloads = need_ocr || need_semantic.is_some();

        let (title, buttons) = match self.step {
            OnboardingStep::Appearance => (
                if self.disable_all_ai {
                    "Welcome to AssetCraft (1 of 2)"
                } else {
                    "Welcome to AssetCraft (1 of 3)"
                },
                vec![
                    FooterButton::new(Word::plain("Next"), DialogRole::Accept),
                    FooterButton::new(Word::plain("Skip"), DialogRole::Cancel),
                ],
            ),
            OnboardingStep::LocalAi if self.downloading => (
                "Local AI & OCR (2 of 3)",
                vec![FooterButton::new(
                    Word::plain("Cancel download"),
                    DialogRole::Cancel,
                )],
            ),
            OnboardingStep::LocalAi => (
                "Local AI & OCR (2 of 3)",
                vec![
                    FooterButton::new(
                        Word::plain(if has_downloads {
                            "Download & Continue"
                        } else {
                            "Next"
                        }),
                        DialogRole::Accept,
                    ),
                    FooterButton::new(Word::plain("Back"), DialogRole::Alternate),
                    FooterButton::new(Word::plain("Skip"), DialogRole::Cancel),
                ],
            ),
            OnboardingStep::Ready => (
                if self.disable_all_ai {
                    "You're Ready (2 of 2)"
                } else {
                    "You're Ready (3 of 3)"
                },
                vec![
                    FooterButton::new(Word::plain("Start browsing"), DialogRole::Accept),
                    FooterButton::new(Word::plain("Create library…"), DialogRole::Alternate),
                    FooterButton::new(Word::plain("Open library…"), DialogRole::Alternate),
                    FooterButton::new(Word::plain("Back"), DialogRole::Cancel),
                ],
            ),
        };

        let mut open = true;
        let shown = Dialog::prompt(Word::plain(title))
            .id_salt("assetcraft-onboarding-dialog")
            .opened(Bind::bound(&mut open))
            .buttons(buttons)
            .show(ui, |ui, _| {
                let gap_row = Env::of(ui).tokens.space.gap.row;
                let gap_section = Env::of(ui).tokens.space.gap.section;

                match self.step {
                    OnboardingStep::Appearance => {
                        Text::new(Word::plain(
                            "Browse, organize, and preview creative assets locally — in place or in a portable package.",
                        ))
                        .show(ui);
                        ui.add_space(gap_row);
                        Text::new(Word::plain(
                            "Choose your appearance. Themes are shared across all Craft Suite apps.",
                        ))
                        .role(TypeRole::Caption)
                        .shade(Shade::Muted)
                        .show(ui);
                        ui.add_space(gap_section);

                        let suite_view = theme_state.view();
                        let mut live_change = SelectionChange::default();
                        ui.push_id("onboarding-appearance-body", |ui| {
                            let ap_out =
                                AppearancePage::new(&suite_view, Bind::bound(&mut live_change))
                                    .can_favorite(false)
                                    .text_size(false)
                                    .contrast(false)
                                    .system_dark(system_dark)
                                    .show(ui);
                            if ap_out.changed {
                                theme_state.apply_change(live_change);
                            }
                        });
                    }
                    OnboardingStep::LocalAi => {
                        Text::new(Word::plain(
                            "Optional local AI models run 100% offline on your CPU or GPU (Vulkan/Metal). Nothing is downloaded without your consent.",
                        ))
                        .show(ui);
                        ui.add_space(gap_section);

                        let ocr_status = ocrs_model_status();
                        let ocr_mb = (ocr_status.total_download_bytes as f64) / (1024.0 * 1024.0);
                        ui.push_id("onboarding-ocr-section", |ui| {
                            Text::new(Word::plain("Local OCR (Text Extraction)"))
                                .role(TypeRole::Label)
                                .show(ui);
                            ui.add_space(gap_row * 0.5);
                            if ocr_status.installed {
                                Text::new(Word::plain(
                                    "OCR models are already installed on this machine.",
                                ))
                                .role(TypeRole::Caption)
                                .tone(Tone::Good)
                                .show(ui);
                            } else {
                                Checkbox::new(Bind::bound(&mut self.install_ocr))
                                    .label(format!(
                                        "Install Local OCR (~{ocr_mb:.0} MB, SHA-256 verified)"
                                    ))
                                    .id_salt("onboarding-install-ocr")
                                    .enabled(!self.downloading)
                                    .show(ui);
                            }
                            Checkbox::new(Bind::bound(&mut self.auto_ocr))
                                .label(Word::plain(
                                    "Run OCR automatically in background for new assets",
                                ))
                                .id_salt("onboarding-auto-ocr")
                                .enabled(!self.downloading)
                                .show(ui);
                        });

                        ui.add_space(gap_section);

                        let std_status =
                            semantic_model_status(SemanticModelProfile::CompactSiglip2);
                        let max_status =
                            semantic_model_status(SemanticModelProfile::MaxEmbeddingGemma2);
                        let std_mb = (std_status.total_download_bytes as f64) / (1024.0 * 1024.0);
                        let max_mb = (max_status.total_download_bytes as f64) / (1024.0 * 1024.0);
                        let std_label = if std_status.installed {
                            "Standard — SigLIP 2 INT8 (Installed)".to_owned()
                        } else {
                            format!("Standard — SigLIP 2 INT8 (~{std_mb:.0} MB, fast CPU & GPU)")
                        };
                        let max_label = if max_status.installed {
                            "Max — EmbeddingGemma 2 FP16 (Installed)".to_owned()
                        } else {
                            format!(
                                "Max — EmbeddingGemma 2 FP16 (~{max_mb:.0} MB, highest quality)"
                            )
                        };

                        ui.push_id("onboarding-semantic-section", |ui| {
                            Text::new(Word::plain("Multimodal Semantic Search & Similar Assets"))
                                .role(TypeRole::Label)
                                .show(ui);
                            ui.add_space(gap_row * 0.5);
                            let choices = [
                                Entry::new(
                                    SemanticInstallChoice::Skip,
                                    "Skip for now (keyword, color & filter search)".to_owned(),
                                ),
                                Entry::new(SemanticInstallChoice::Standard, std_label),
                                Entry::new(SemanticInstallChoice::Max, max_label),
                            ];
                            Select::new(
                                Word::plain("Semantic AI model"),
                                Bind::bound(&mut self.semantic_choice),
                                &choices,
                            )
                            .id_salt("onboarding-semantic-choice")
                            .enabled(!self.downloading)
                            .show(ui);

                            if self.semantic_choice != SemanticInstallChoice::Skip {
                                ui.add_space(gap_row);
                                let compute_choices = [
                                    Entry::new(
                                        ComputeDevicePreference::Auto,
                                        Word::plain("Auto (GPU with CPU fallback)"),
                                    ),
                                    Entry::new(
                                        ComputeDevicePreference::Gpu,
                                        Word::plain("Force GPU"),
                                    ),
                                    Entry::new(
                                        ComputeDevicePreference::CpuOnly,
                                        Word::plain("CPU only"),
                                    ),
                                ];
                                Select::new(
                                    Word::plain("Compute device"),
                                    Bind::bound(&mut self.semantic_compute),
                                    &compute_choices,
                                )
                                .id_salt("onboarding-semantic-compute")
                                .enabled(!self.downloading)
                                .show(ui);
                            }
                        });

                        if self.downloading {
                            let snap = self
                                .download_state
                                .lock()
                                .map(|g| g.clone())
                                .unwrap_or_default();
                            ui.add_space(gap_section);
                            let pct = if snap.total_bytes > 0 {
                                (snap.downloaded_bytes as f32 / snap.total_bytes as f32)
                                    .clamp(0.0, 1.0)
                            } else {
                                0.0
                            };
                            let detail = if snap.file_name.is_empty() {
                                format!("{} ({:.0}%)", snap.stage_label, pct * 100.0)
                            } else {
                                format!(
                                    "{} {} ({:.0}%)",
                                    snap.stage_label,
                                    snap.file_name,
                                    pct * 100.0
                                )
                            };
                            Text::new(detail).role(TypeRole::Caption).show(ui);
                            ui.add(ProgressBar::new(pct).animate(true));
                        }
                    }
                    OnboardingStep::Ready => {
                        Text::new(Word::plain("AssetCraft is configured and ready to use."))
                            .show(ui);
                        if !self.disable_all_ai {
                            ui.add_space(gap_row);
                            let ocr_summary = if ocrs_model_status().installed {
                                if self.auto_ocr {
                                    "Local OCR: Installed (automatic background OCR on)"
                                } else {
                                    "Local OCR: Installed (manual on-demand)"
                                }
                            } else {
                                "Local OCR: Not installed (available anytime in Preferences)"
                            };
                            let semantic_summary = match self.selected_semantic_profile() {
                                Some(profile) if semantic_model_status(profile).installed => {
                                    format!("Semantic AI: {} installed", profile.display_name())
                                }
                                _ => {
                                    "Semantic AI: Not installed (available anytime in Preferences)"
                                        .to_owned()
                                }
                            };
                            Text::new(format!("• {ocr_summary}\n• {semantic_summary}"))
                                .role(TypeRole::Caption)
                                .shade(Shade::Muted)
                                .show(ui);
                        }
                        ui.add_space(gap_section);
                        let shortcut = if cfg!(target_os = "macos") {
                            "Cmd+,"
                        } else {
                            "Ctrl+,"
                        };
                        let prefs_hint = if self.disable_all_ai {
                            format!(
                                "You can adjust Appearance and General settings anytime from Preferences ({shortcut})."
                            )
                        } else {
                            format!(
                                "You can adjust Appearance, Startup behavior, Local OCR, and Semantic AI anytime from Preferences ({shortcut})."
                            )
                        };
                        Text::new(prefs_hint)
                            .role(TypeRole::Caption)
                            .shade(Shade::Muted)
                            .show(ui);
                    }
                }
            });

        if shown.output.closed.is_some() || !open {
            match self.step {
                OnboardingStep::Appearance => {
                    if shown.output.picked == Some(0) {
                        self.step = if self.disable_all_ai {
                            OnboardingStep::Ready
                        } else {
                            OnboardingStep::LocalAi
                        };
                    } else {
                        outcome.close = true;
                    }
                }
                OnboardingStep::LocalAi if self.downloading => {
                    self.cancel.store(true, Ordering::Relaxed);
                }
                OnboardingStep::LocalAi => match shown.output.picked {
                    Some(0) => {
                        if has_downloads {
                            self.start_downloads(need_ocr, need_semantic);
                        } else {
                            outcome.apply_ai_prefs = Some(self.ai_settings());
                            self.step = OnboardingStep::Ready;
                        }
                    }
                    Some(1) => {
                        self.step = OnboardingStep::Appearance;
                    }
                    _ => {
                        outcome.close = true;
                    }
                },
                OnboardingStep::Ready => match shown.output.picked {
                    Some(0) => {
                        outcome.close = true;
                        outcome.finish_action = Some(OnboardingFinishAction::StartBrowsing);
                    }
                    Some(1) => {
                        outcome.close = true;
                        outcome.finish_action = Some(OnboardingFinishAction::CreateLibrary);
                    }
                    Some(2) => {
                        outcome.close = true;
                        outcome.finish_action = Some(OnboardingFinishAction::OpenLibrary);
                    }
                    Some(3) => {
                        self.step = if self.disable_all_ai {
                            OnboardingStep::Appearance
                        } else {
                            OnboardingStep::LocalAi
                        };
                    }
                    _ => {
                        outcome.close = true;
                    }
                },
            }
        }

        outcome
    }
}
