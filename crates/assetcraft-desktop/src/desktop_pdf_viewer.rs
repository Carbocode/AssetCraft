use std::{collections::HashMap, path::PathBuf, sync::Arc};

use craft::behavior::EditPolicy;
use craft::browse::thumbs::ThumbError;
use craft::egui::{
    self, Align, Color32, ColorImage, Context, Id, Key, Layout, Modifiers, Rect, Sense,
    TextureHandle, TextureOptions, Ui, Vec2,
};
use craft::host::queue::{JobQueue, Priority, QueueOptions};
use craft::host::{Host, Wake};
use craft::i18n::Word;
use craft::theme::{
    ControlSize, Srgba, TypeRole,
    variant::{Tone, Variant},
};
use craft::ui::buttons::Button;
use craft::ui::contract::{Bind, Props, Show, Sizing};
use craft::ui::display::{Elide, Shade, Text};
use craft::ui::notices::Notice;
use craft::ui::runtime::{
    env::Env,
    focus::{self, FocusRequest},
};
use craft::ui::text::TextField;

use crate::chrome_icon;
use crate::desktop_documents::{
    PDF_PAGE_CACHE_CAPACITY, PDF_ZOOM_MAX, PDF_ZOOM_MIN, PdfDocument, PdfPageCache, PdfRenderKey,
    PdfRotation, PdfSearchMatch, PdfZoomMode, RenderedPdfPage, effective_pdf_zoom,
    pdf_zoom_step_in, pdf_zoom_step_out,
};

const MAX_CACHED_PAGE_TEXTS: usize = 16;

enum PdfJob {
    Loaded(Result<Arc<PdfDocument>, ThumbError>),
    Rendered {
        render_key: u64,
        key: PdfRenderKey,
        result: Result<Box<RenderedPdfPage>, ThumbError>,
    },
    ExtractedText {
        page_index: usize,
        result: Result<String, ThumbError>,
    },
}

struct PdfSearchJob {
    search_key: u64,
    query: String,
    result: Result<Vec<PdfSearchMatch>, ThumbError>,
}

enum PdfViewerState {
    Loading,
    Ready(Arc<PdfDocument>),
    Unavailable,
    Failed(String),
}

struct CachedPdfPage {
    color_image: ColorImage,
    texture: Option<TextureHandle>,
    truncated: bool,
}

impl CachedPdfPage {
    fn from_rendered(rendered: RenderedPdfPage) -> Self {
        let (width, height) = rendered.image.dimensions();
        let color_image = ColorImage::from_rgba_unmultiplied(
            [width as usize, height as usize],
            &rendered.image.to_rgba8(),
        );
        Self {
            color_image,
            texture: None,
            truncated: rendered.truncated,
        }
    }

    fn texture(&mut self, ctx: &Context, key: PdfRenderKey) -> &TextureHandle {
        self.texture.get_or_insert_with(|| {
            ctx.load_texture(
                format!(
                    "assetcraft-pdf-p{}-s{}-r{}",
                    key.page_index,
                    key.scale_percent,
                    key.rotation.degrees()
                ),
                self.color_image.clone(),
                TextureOptions::LINEAR,
            )
        })
    }
}

pub(super) struct PdfViewer {
    jobs: JobQueue<u64, PdfJob>,
    search_jobs: JobQueue<u64, PdfSearchJob>,
    doc_key: u64,
    render_key: u64,
    search_key: u64,
    state: PdfViewerState,
    current_page: usize,
    page_input: String,
    zoom_mode: PdfZoomMode,
    last_effective_zoom: f32,
    rotation: PdfRotation,
    cache: PdfPageCache<CachedPdfPage>,
    active_render: Option<PdfRenderKey>,
    failed_render_key: Option<PdfRenderKey>,
    render_error: Option<String>,
    find_open: bool,
    focus_find: bool,
    find_query: String,
    last_searched_query: String,
    searching: bool,
    search_matches: Vec<PdfSearchMatch>,
    current_match: usize,
    search_error: Option<String>,
    copying_page: Option<usize>,
    pending_copy_text: Option<(usize, String)>,
    page_text_cache: HashMap<usize, String>,
    controls: Vec<Id>,
    pending_announcement: Option<Word>,
}

impl PdfViewer {
    pub(super) fn new(host: &Host, wake: Wake) -> Self {
        Self {
            jobs: JobQueue::new(
                host.jobs_shared().clone(),
                wake.clone(),
                QueueOptions {
                    lanes: 1,
                    name: "Render PDF page",
                    ..QueueOptions::default()
                },
            ),
            search_jobs: JobQueue::new(
                host.jobs_shared().clone(),
                wake,
                QueueOptions {
                    lanes: 1,
                    name: "Search PDF text",
                    ..QueueOptions::default()
                },
            ),
            doc_key: 0,
            render_key: 0,
            search_key: 0,
            state: PdfViewerState::Loading,
            current_page: 0,
            page_input: "1".to_owned(),
            zoom_mode: PdfZoomMode::FitWidth,
            last_effective_zoom: 1.0,
            rotation: PdfRotation::Deg0,
            cache: PdfPageCache::new(PDF_PAGE_CACHE_CAPACITY),
            active_render: None,
            failed_render_key: None,
            render_error: None,
            find_open: false,
            focus_find: false,
            find_query: String::new(),
            last_searched_query: String::new(),
            searching: false,
            search_matches: Vec::new(),
            current_match: 0,
            search_error: None,
            copying_page: None,
            pending_copy_text: None,
            page_text_cache: HashMap::new(),
            controls: Vec::new(),
            pending_announcement: None,
        }
    }

    pub(super) fn open(&mut self, path: PathBuf) {
        self.close();
        let doc_key = self.doc_key;
        self.jobs.submit(doc_key, Priority::VISIBLE, move |cancel| {
            let result = PdfDocument::open_path(&path, cancel).map(Arc::new);
            PdfJob::Loaded(result)
        });
    }

    pub(super) fn close(&mut self) {
        self.jobs.reprioritize(|_, _| None);
        self.search_jobs.reprioritize(|_, _| None);
        self.doc_key = self.doc_key.wrapping_add(1);
        self.render_key = self.render_key.wrapping_add(1);
        self.search_key = self.search_key.wrapping_add(1);
        self.state = PdfViewerState::Loading;
        self.current_page = 0;
        self.page_input = "1".to_owned();
        self.zoom_mode = PdfZoomMode::FitWidth;
        self.last_effective_zoom = 1.0;
        self.rotation = PdfRotation::Deg0;
        self.cache.clear();
        self.active_render = None;
        self.failed_render_key = None;
        self.render_error = None;
        self.find_open = false;
        self.focus_find = false;
        self.find_query.clear();
        self.last_searched_query.clear();
        self.searching = false;
        self.search_matches.clear();
        self.current_match = 0;
        self.search_error = None;
        self.copying_page = None;
        self.pending_copy_text = None;
        self.page_text_cache.clear();
        self.controls.clear();
        self.pending_announcement = None;
    }

    pub(super) fn receive(&mut self) -> Option<Word> {
        let mut announcement = self.pending_announcement.take();
        while let Some(job) = self.jobs.try_recv() {
            if (job.key & !(1u64 << 63)) != self.doc_key {
                continue;
            }
            match job.result {
                PdfJob::Loaded(result) => match result {
                    Ok(doc) => {
                        let pages = doc.page_count();
                        self.state = PdfViewerState::Ready(doc);
                        self.current_page = 0;
                        self.page_input = if pages > 0 {
                            "1".to_owned()
                        } else {
                            "0".to_owned()
                        };
                        announcement = Some(Word::plain("PDF ready"));
                    }
                    Err(ThumbError::Missing) => {
                        self.state = PdfViewerState::Unavailable;
                        announcement = Some(Word::plain("Original unavailable"));
                    }
                    Err(ThumbError::Cancelled) => {}
                    Err(error) => {
                        let detail = match error {
                            ThumbError::Failed(detail) => detail,
                            other => format!("{other:?}"),
                        };
                        self.state = PdfViewerState::Failed(detail);
                        announcement = Some(Word::plain("Could not open PDF"));
                    }
                },
                PdfJob::Rendered {
                    render_key,
                    key,
                    result,
                } => {
                    if render_key != self.render_key {
                        continue;
                    }
                    if self.active_render == Some(key) {
                        self.active_render = None;
                    }
                    match result {
                        Ok(rendered) => {
                            self.failed_render_key = None;
                            self.render_error = None;
                            self.cache
                                .insert(key, CachedPdfPage::from_rendered(*rendered));
                        }
                        Err(ThumbError::Cancelled) => {}
                        Err(error) => {
                            self.failed_render_key = Some(key);
                            self.render_error = Some(match error {
                                ThumbError::Failed(detail) => detail,
                                ThumbError::Unsupported => {
                                    "This PDF page cannot be rendered".to_owned()
                                }
                                other => format!("{other:?}"),
                            });
                        }
                    }
                }
                PdfJob::ExtractedText { page_index, result } => {
                    if self.copying_page == Some(page_index) {
                        self.copying_page = None;
                    }
                    match result {
                        Ok(text) => {
                            if self.page_text_cache.len() >= MAX_CACHED_PAGE_TEXTS {
                                self.page_text_cache.clear();
                            }
                            self.page_text_cache.insert(page_index, text.clone());
                            self.pending_copy_text = Some((page_index, text));
                        }
                        Err(ThumbError::Cancelled) => {}
                        Err(_) => {
                            announcement = Some(Word::plain("Could not extract PDF page text"));
                        }
                    }
                }
            }
        }
        while let Some(job) = self.search_jobs.try_recv() {
            if job.key != self.doc_key {
                continue;
            }
            let finished = job.result;
            if finished.search_key != self.search_key {
                continue;
            }
            self.searching = false;
            self.last_searched_query = finished.query;
            match finished.result {
                Ok(matches) => {
                    self.search_error = None;
                    self.search_matches = matches;
                    self.current_match = 0;
                    if let Some(first) = self.search_matches.first() {
                        let page = first.page_index;
                        self.go_to_page(page);
                        announcement = Some(Word::plain("Search matches found"));
                    } else if !self.last_searched_query.trim().is_empty() {
                        announcement = Some(Word::plain("No matches in PDF"));
                    }
                }
                Err(ThumbError::Cancelled) => {}
                Err(error) => {
                    self.search_matches.clear();
                    self.current_match = 0;
                    self.search_error = Some(match error {
                        ThumbError::Failed(detail) => detail,
                        other => format!("{other:?}"),
                    });
                }
            }
        }
        announcement
    }

    pub(super) fn control_focused(&self, ctx: &Context) -> bool {
        self.controls.iter().any(|&id| focus::has(ctx, id))
    }

    pub(super) fn close_find_if_open(&mut self) -> bool {
        if self.find_open {
            self.find_open = false;
            self.focus_find = false;
            true
        } else {
            false
        }
    }

    pub(super) fn keyboard(&mut self, ui: &Ui) -> bool {
        let ctx = ui.ctx();
        let ready_pages = match &self.state {
            PdfViewerState::Ready(doc) => doc.page_count(),
            _ => return false,
        };
        if ready_pages == 0 {
            return false;
        }

        // Ctrl/Cmd+F opens and focuses the Find bar from anywhere in the PDF viewer.
        if ui.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::F)) {
            self.find_open = true;
            self.focus_find = true;
            ctx.request_repaint();
            return true;
        }

        let in_text_input = focus::focused_rec(ctx).is_some_and(|focused| focused.stop.text)
            || self.control_focused(ctx);
        if in_text_input {
            return false;
        }

        let prev = ui.input_mut(|input| {
            input.consume_key(Modifiers::NONE, Key::PageUp)
                || input.consume_key(Modifiers::NONE, Key::ArrowLeft)
        });
        if prev {
            if self.current_page > 0 {
                self.go_to_page(self.current_page - 1);
                ctx.request_repaint();
            }
            return true;
        }

        let next = ui.input_mut(|input| {
            input.consume_key(Modifiers::NONE, Key::PageDown)
                || input.consume_key(Modifiers::NONE, Key::ArrowRight)
        });
        if next {
            if self.current_page + 1 < ready_pages {
                self.go_to_page(self.current_page + 1);
                ctx.request_repaint();
            }
            return true;
        }

        false
    }

    pub(super) fn status_summary(&self) -> Option<String> {
        let PdfViewerState::Ready(doc) = &self.state else {
            return None;
        };
        let total = doc.page_count();
        if total == 0 {
            return Some("PDF · 0 pages".to_owned());
        }
        let page_num = self.current_page + 1;
        let size_part = doc
            .page_size(self.current_page)
            .map(|(w, h)| format!(" · {w:.0} × {h:.0} pt"))
            .unwrap_or_default();
        let rot_part = if self.rotation == PdfRotation::Deg0 {
            String::new()
        } else {
            format!(" · {}°", self.rotation.degrees())
        };
        Some(format!(
            "PDF · Page {page_num} / {total}{size_part}{rot_part}"
        ))
    }

    pub(super) fn zoom_controls(&mut self, ui: &mut Ui, compact: bool) {
        if !matches!(&self.state, PdfViewerState::Ready(doc) if doc.page_count() > 0) {
            return;
        }
        let before = self.zoom_mode;
        for (mode, icon, label, tooltip) in [
            (
                PdfZoomMode::FitWidth,
                "swap_horizontal",
                "Fit width",
                "Fit page width to viewport",
            ),
            (
                PdfZoomMode::FitPage,
                "scan",
                "Fit page",
                "Fit entire page to viewport",
            ),
        ] {
            let selected = self.zoom_mode == mode;
            let clicked = if compact {
                chrome_icon(icon, label)
                    .tooltip(Word::plain(tooltip))
                    .size(ControlSize::Sm)
                    .selected(selected)
                    .show(ui)
                    .clicked()
            } else {
                Button::new(Word::plain(label))
                    .tooltip(Word::plain(tooltip))
                    .size(ControlSize::Sm)
                    .variant(if selected {
                        Variant::PRIMARY
                    } else {
                        Variant::GHOST
                    })
                    .show(ui)
                    .clicked()
            };
            if clicked {
                self.zoom_mode = mode;
            }
        }
        if chrome_icon("minus", "Zoom out")
            .size(ControlSize::Sm)
            .enabled(self.last_effective_zoom > PDF_ZOOM_MIN + 0.005)
            .show(ui)
            .clicked()
        {
            self.zoom_mode = PdfZoomMode::Custom(pdf_zoom_step_out(self.last_effective_zoom));
        }
        let percent = (f64::from(self.last_effective_zoom) * 100.0).round();
        Text::new(Env::of(ui).units().zoom_percent(percent))
            .role(TypeRole::Caption)
            .show(ui);
        if chrome_icon("plus", "Zoom in")
            .size(ControlSize::Sm)
            .enabled(self.last_effective_zoom < PDF_ZOOM_MAX - 0.005)
            .show(ui)
            .clicked()
        {
            self.zoom_mode = PdfZoomMode::Custom(pdf_zoom_step_in(self.last_effective_zoom));
        }
        if self.zoom_mode != before {
            ui.ctx().request_repaint();
        }
    }

    fn go_to_page(&mut self, page_index: usize) {
        let total = match &self.state {
            PdfViewerState::Ready(doc) => doc.page_count(),
            _ => return,
        };
        if total == 0 {
            self.current_page = 0;
            self.page_input = "0".to_owned();
            return;
        }
        let clamped = page_index.min(total - 1);
        if clamped != self.current_page {
            self.current_page = clamped;
            self.render_error = None;
        }
        self.page_input = (self.current_page + 1).to_string();
    }

    fn request_render(&mut self, doc: &Arc<PdfDocument>, key: PdfRenderKey) {
        if self.active_render == Some(key) {
            return;
        }
        self.render_key = self.render_key.wrapping_add(1);
        let render_key = self.render_key;
        self.active_render = Some(key);
        let doc = Arc::clone(doc);
        let doc_key = self.doc_key;
        let scale = f32::from(key.scale_percent) / 100.0;
        self.jobs.submit(doc_key, Priority::VISIBLE, move |cancel| {
            let result = doc
                .render_page(key.page_index, scale, key.rotation, cancel)
                .map(Box::new);
            PdfJob::Rendered {
                render_key,
                key,
                result,
            }
        });
    }

    fn start_search(&mut self, doc: &Arc<PdfDocument>) {
        let query = self.find_query.clone();
        if query.trim().is_empty() {
            self.search_key = self.search_key.wrapping_add(1);
            self.searching = false;
            self.last_searched_query.clear();
            self.search_matches.clear();
            self.current_match = 0;
            self.search_error = None;
            return;
        }
        self.search_key = self.search_key.wrapping_add(1);
        let search_key = self.search_key;
        self.searching = true;
        self.search_error = None;
        let doc = Arc::clone(doc);
        let doc_key = self.doc_key;
        self.search_jobs
            .submit(doc_key, Priority::VISIBLE, move |cancel| {
                let result = doc.search_text(&query, cancel);
                PdfSearchJob {
                    search_key,
                    query,
                    result,
                }
            });
    }

    fn step_match(&mut self, forward: bool) {
        if self.search_matches.is_empty() {
            return;
        }
        let len = self.search_matches.len();
        self.current_match = if forward {
            (self.current_match + 1) % len
        } else {
            (self.current_match + len - 1) % len
        };
        let page = self.search_matches[self.current_match].page_index;
        self.go_to_page(page);
    }

    fn request_copy_page_text(&mut self, doc: &Arc<PdfDocument>, ui: &Ui) {
        let page_index = self.current_page;
        if let Some(cached) = self.page_text_cache.get(&page_index) {
            if cached.trim().is_empty() {
                self.pending_announcement = Some(Word::plain("No text on this page"));
            } else {
                ui.ctx().copy_text(cached.clone());
                self.pending_announcement = Some(Word::plain("Page text copied to clipboard"));
            }
            return;
        }
        if self.copying_page == Some(page_index) {
            return;
        }
        self.copying_page = Some(page_index);
        let doc = Arc::clone(doc);
        // Use a distinct queue key from page rendering so Copy Text never cancels
        // an in-flight page render on the same JobQueue.
        let copy_key = self.doc_key | (1u64 << 63);
        self.jobs
            .submit(copy_key, Priority::VISIBLE, move |cancel| {
                let result = doc.extract_page_text(page_index, cancel);
                PdfJob::ExtractedText { page_index, result }
            });
    }

    pub(super) fn show(&mut self, ui: &mut Ui) {
        if let Some((_page_index, text)) = self.pending_copy_text.take() {
            if text.trim().is_empty() {
                self.pending_announcement = Some(Word::plain("No text on this page"));
            } else {
                ui.ctx().copy_text(text);
                self.pending_announcement = Some(Word::plain("Page text copied to clipboard"));
            }
        }

        let doc = match &self.state {
            PdfViewerState::Ready(doc) => Arc::clone(doc),
            PdfViewerState::Loading => {
                super::show_asset_loading(
                    ui,
                    ui.available_rect_before_wrap(),
                    Word::plain("Loading PDF…"),
                );
                return;
            }
            PdfViewerState::Unavailable => {
                ui.centered_and_justified(|ui| {
                    Text::new(Word::plain("Original unavailable")).show(ui);
                });
                return;
            }
            PdfViewerState::Failed(error) => {
                let error = error.clone();
                ui.centered_and_justified(|ui| {
                    Notice::new(Tone::Bad, Word::plain("Could not open PDF"))
                        .lines([error])
                        .show(ui);
                });
                return;
            }
        };

        let total_pages = doc.page_count();
        if total_pages == 0 {
            ui.centered_and_justified(|ui| {
                Notice::new(Tone::Info, Word::plain("This PDF has no pages")).show(ui);
            });
            return;
        }

        self.controls.clear();
        let pad = f32::from(crate::panel_padding(ui));
        let gap = Env::of(ui).tokens.space.gap;

        // Top PDF toolbar
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(pad as i8, 4))
            .show(ui, |ui| {
                self.show_toolbar(ui, &doc, total_pages);
                if self.find_open {
                    ui.add_space(gap.row * 0.5);
                    self.show_find_bar(ui, &doc);
                }
            });

        if let Some(error) = &self.render_error {
            Notice::new(Tone::Bad, Word::plain("Could not render PDF page"))
                .lines([error.clone()])
                .show(ui);
        }

        // Scrollable page viewport
        self.show_page_viewport(ui, &doc);
    }

    fn show_toolbar(&mut self, ui: &mut Ui, doc: &Arc<PdfDocument>, total_pages: usize) {
        let mut jump_to: Option<usize> = None;
        let mut copy_requested = false;

        ui.horizontal_wrapped(|ui| {
            // Page navigation
            if chrome_icon("chevron_left", "Previous page (PageUp / Left)")
                .size(ControlSize::Sm)
                .enabled(self.current_page > 0)
                .show(ui)
                .clicked()
            {
                jump_to = Some(self.current_page.saturating_sub(1));
            }

            ui.scope(|ui| {
                ui.set_max_width(54.0);
                let field = TextField::new(
                    Word::plain("Page number"),
                    Bind::bound(&mut self.page_input).policy(EditPolicy::WriteThrough),
                )
                .size(ControlSize::Sm)
                .submits()
                .sizing(Sizing::FillWidth)
                .show(ui);
                self.controls.push(field.response.id);
                if field.submitted || field.response.lost_focus() {
                    if let Ok(parsed) = self.page_input.trim().parse::<usize>()
                        && parsed >= 1
                    {
                        jump_to = Some(parsed.saturating_sub(1).min(total_pages - 1));
                    } else {
                        self.page_input = (self.current_page + 1).to_string();
                    }
                }
            });

            Text::new(format!("Page {} / {total_pages}", self.current_page + 1))
                .role(TypeRole::Caption)
                .shade(Shade::Muted)
                .show(ui);

            if chrome_icon("chevron_right", "Next page (PageDown / Right)")
                .size(ControlSize::Sm)
                .enabled(self.current_page + 1 < total_pages)
                .show(ui)
                .clicked()
            {
                jump_to = Some((self.current_page + 1).min(total_pages - 1));
            }

            ui.separator();

            // Rotation controls
            if Button::new(Word::plain("↺ 90°"))
                .tooltip(Word::plain("Rotate 90° counter-clockwise"))
                .size(ControlSize::Sm)
                .variant(Variant::GHOST)
                .show(ui)
                .clicked()
            {
                self.rotation = self.rotation.rotate_ccw();
            }

            if Button::new(Word::plain("↻ 90°"))
                .tooltip(Word::plain("Rotate 90° clockwise"))
                .size(ControlSize::Sm)
                .variant(Variant::GHOST)
                .show(ui)
                .clicked()
            {
                self.rotation = self.rotation.rotate_cw();
            }

            ui.separator();

            // Copy page text & Find toggle
            if Button::new(Word::plain(if self.copying_page.is_some() {
                "Copying…"
            } else {
                "Copy text"
            }))
            .tooltip(Word::plain("Copy current page text to clipboard"))
            .size(ControlSize::Sm)
            .variant(Variant::GHOST)
            .enabled(self.copying_page.is_none())
            .show(ui)
            .clicked()
            {
                copy_requested = true;
            }

            if chrome_icon("search", "Find in PDF (Ctrl/Cmd+F)")
                .size(ControlSize::Sm)
                .selected(self.find_open)
                .show(ui)
                .clicked()
            {
                self.find_open = !self.find_open;
                if self.find_open {
                    self.focus_find = true;
                }
            }
        });

        if let Some(page) = jump_to {
            self.go_to_page(page);
            ui.ctx().request_repaint();
        }
        if copy_requested {
            self.request_copy_page_text(doc, ui);
        }
    }

    fn show_find_bar(&mut self, ui: &mut Ui, doc: &Arc<PdfDocument>) {
        let mut run_search = false;
        let mut next_match = false;
        let mut prev_match = false;
        let mut close_find = false;

        ui.horizontal_wrapped(|ui| {
            ui.scope(|ui| {
                ui.set_max_width(240.0);
                let mut field = TextField::new(
                    Word::plain("Find in PDF"),
                    Bind::bound(&mut self.find_query).policy(EditPolicy::WriteThrough),
                )
                .placeholder(Word::plain("Find in PDF…"))
                .size(ControlSize::Sm)
                .submits()
                .sizing(Sizing::FillWidth);
                if !craft::ui::runtime::measure::active(ui.ctx())
                    && std::mem::take(&mut self.focus_find)
                {
                    field = field.request_focus(FocusRequest::Take);
                }
                let shown = field.show(ui);
                self.controls.push(shown.response.id);
                if shown.submitted {
                    if self.find_query != self.last_searched_query {
                        run_search = true;
                    } else if !self.search_matches.is_empty() {
                        let shift = ui.input(|input| input.modifiers.shift);
                        if shift {
                            prev_match = true;
                        } else {
                            next_match = true;
                        }
                    }
                }
            });

            if self.find_query != self.last_searched_query && !self.searching {
                run_search = true;
            }

            let status_text = if self.searching {
                "Searching…".to_owned()
            } else if let Some(error) = &self.search_error {
                format!("Search failed: {error}")
            } else if self.find_query.trim().is_empty() {
                String::new()
            } else if self.search_matches.is_empty() {
                "No matches".to_owned()
            } else {
                let page = self.search_matches[self.current_match].page_index + 1;
                format!(
                    "{} / {} (p. {page})",
                    self.current_match + 1,
                    self.search_matches.len()
                )
            };

            if !status_text.is_empty() {
                Text::new(status_text)
                    .role(TypeRole::Caption)
                    .shade(Shade::Muted)
                    .elide(Elide::End)
                    .show(ui);
            }

            if chrome_icon("chevron_left", "Previous match")
                .size(ControlSize::Sm)
                .enabled(!self.search_matches.is_empty())
                .show(ui)
                .clicked()
            {
                prev_match = true;
            }

            if chrome_icon("chevron_right", "Next match")
                .size(ControlSize::Sm)
                .enabled(!self.search_matches.is_empty())
                .show(ui)
                .clicked()
            {
                next_match = true;
            }

            if chrome_icon("close", "Close find bar")
                .size(ControlSize::Sm)
                .show(ui)
                .clicked()
            {
                close_find = true;
            }
        });

        if close_find {
            self.find_open = false;
            self.focus_find = false;
        } else if run_search {
            self.start_search(doc);
        } else if next_match {
            self.step_match(true);
            ui.ctx().request_repaint();
        } else if prev_match {
            self.step_match(false);
            ui.ctx().request_repaint();
        }
    }

    fn show_page_viewport(&mut self, ui: &mut Ui, doc: &Arc<PdfDocument>) {
        let Some((page_w, page_h)) = doc.page_size(self.current_page) else {
            return;
        };
        let avail = ui.available_size();
        let viewport_w = (avail.x - 32.0).max(64.0);
        let viewport_h = (avail.y - 32.0).max(64.0);
        let effective_zoom = effective_pdf_zoom(
            self.zoom_mode,
            (page_w, page_h),
            self.rotation,
            (viewport_w, viewport_h),
        );
        self.last_effective_zoom = effective_zoom;

        let (rot_w, rot_h) = if self.rotation.swaps_axes() {
            (page_h, page_w)
        } else {
            (page_w, page_h)
        };
        let display_size = Vec2::new(
            (rot_w * effective_zoom).max(1.0),
            (rot_h * effective_zoom).max(1.0),
        );

        let ppp = ui.ctx().pixels_per_point();
        let ppp = if ppp.is_finite() && ppp > 0.0 {
            ppp
        } else {
            1.0
        };
        let desired_scale = effective_zoom * ppp;
        let scale_percent = (desired_scale * 100.0).round().clamp(10.0, 1600.0) as u16;
        let target_key = PdfRenderKey {
            page_index: self.current_page,
            scale_percent,
            rotation: self.rotation,
        };

        let real = !craft::ui::runtime::measure::active(ui.ctx());
        let has_exact = self.cache.get(&target_key).is_some();
        if real && !has_exact && self.failed_render_key != Some(target_key) {
            self.request_render(doc, target_key);
        }

        let env = Env::of(ui);
        let border_color = Color32::from(Srgba::from(env.tokens.color.line.border));

        egui::ScrollArea::both()
            .id_salt(("pdf-reader-scroll", self.doc_key))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let min_w = ui.available_width().max(display_size.x + 24.0);
                let min_h = ui.available_height().max(display_size.y + 24.0);
                let (canvas_rect, _) =
                    ui.allocate_exact_size(Vec2::new(min_w, min_h), Sense::hover());
                let page_rect = Rect::from_center_size(canvas_rect.center(), display_size);

                let ctx = ui.ctx().clone();
                let mut rendered_tex: Option<(egui::TextureId, bool)> = None;
                if let Some(entry) = self.cache.get_mut(&target_key) {
                    let tex = entry.texture(&ctx, target_key);
                    rendered_tex = Some((tex.id(), entry.truncated));
                } else if let Some((fallback_key, entry)) =
                    self.cache.get_any_for_page_mut(self.current_page)
                    && fallback_key.rotation == self.rotation
                {
                    let tex = entry.texture(&ctx, fallback_key);
                    rendered_tex = Some((tex.id(), entry.truncated));
                }

                if let Some((tex_id, truncated)) = rendered_tex {
                    ui.painter().image(
                        tex_id,
                        page_rect,
                        Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                    ui.painter().rect_stroke(
                        page_rect,
                        2.0,
                        egui::Stroke::new(1.0, border_color),
                        egui::StrokeKind::Outside,
                    );
                    if truncated {
                        ui.with_layout(Layout::top_down(Align::Center), |ui| {
                            Text::new(Word::plain("Some PDF content on this page was omitted"))
                                .role(TypeRole::Caption)
                                .shade(Shade::Muted)
                                .show(ui);
                        });
                    }
                } else {
                    ui.painter().rect_filled(page_rect, 2.0, Color32::WHITE);
                    ui.painter().rect_stroke(
                        page_rect,
                        2.0,
                        egui::Stroke::new(1.0, border_color),
                        egui::StrokeKind::Outside,
                    );
                    ui.painter().text(
                        page_rect.center(),
                        egui::Align2::CENTER_CENTER,
                        format!("Rendering page {}…", self.current_page + 1),
                        egui::FontId::proportional(14.0),
                        Color32::from_gray(96),
                    );
                }
            });
    }
}
