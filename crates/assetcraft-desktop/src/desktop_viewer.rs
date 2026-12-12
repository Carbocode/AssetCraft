use crate::{
    desktop_cad_gpu::{CadDrawingStats, CadGpu, CadViewParams},
    desktop_comments::{CommentChange, CommentEdit, PointComments},
    desktop_hdr_gpu::{HdrImageGpu, HdrViewParams, TonemapMode},
    desktop_player::Player,
    desktop_scene_viewer::SceneViewer,
    desktop_texture_gpu::{GpuTextureInfo, TextureChannelMode, TextureGpu, TextureViewParams},
    desktop_thumbnails::decode_preview,
    desktop_transport::{PlaybackPanel, Transport},
};
use assetcraft::{Catalog, Error, Format, PointComment};
use craft::behavior::{
    CancelReason, CanvasView, Cursor, CursorIcon, IconId, PixelSize, ZoomScheme,
    canvas::zoom,
    kurbo::{Point, Size},
};
use craft::browse::thumbs::ThumbError;
use craft::egui::{Align, Color32, ColorImage, Id, Layout, Rect, Ui, UiBuilder};
use craft::host::queue::{JobQueue, Priority, QueueOptions};
use craft::host::{Host, Wake};
use craft::i18n::Word;
use craft::image_codecs::Image;
use craft::theme::variant::{Tone, Variant};
use craft::theme::{ControlSize, TypeRole};
use craft::ui::buttons::Button;
use craft::ui::canvas::{
    Canvas, CanvasTool, HandTool, NavigationOptions, PixelRect, RasterDisplay, RasterSource,
    ToolAction, ToolContext, ToolHost, ToolKey, ToolPath, ToolPointer, ViewCommands, ViewTarget,
    tool_pass,
};
use craft::ui::contract::{Bind, Props, Show, ShowContainer};
use craft::ui::display::{Elide, Shade, Text};
use craft::ui::layout_components::Row as ControlRow;
use craft::ui::notices::{Notice, NoticeAction};
use craft::ui::primitives::textures::Revision;
use craft::ui::primitives::{Draw, IconSpec};
use craft::ui::runtime::commands::Binding;
use craft::ui::runtime::env::{Env, Label};
use craft::ui::runtime::focus::{self, FocusRequest};
use craft::ui::runtime::keys::{self, Intent};
use craft::ui::runtime::overlay::{OpenFilter, any_open};
use craft::ui::value_drag::{Slider, SliderScale};
use futures_executor::block_on;
use std::path::PathBuf;
use std::time::Duration;
use uuid::Uuid;

#[path = "desktop_font_viewer.rs"]
mod desktop_font_viewer;
use desktop_font_viewer::FontViewer;

#[path = "desktop_pdf_viewer.rs"]
mod desktop_pdf_viewer;
use desktop_pdf_viewer::PdfViewer;

#[path = "desktop_text_viewer.rs"]
mod desktop_text_viewer;
use desktop_text_viewer::TextViewer;

pub(crate) fn show_asset_loading(ui: &mut Ui, room: Rect, label: Word) {
    use craft::theme::Srgba;
    use craft::ui::display::Spinner;
    use craft::ui::runtime::env::in_room;

    if room.width() < 48.0 || room.height() < 56.0 {
        return;
    }
    let env = Env::of(ui);
    let colors = &env.tokens.color;
    let card = Rect::from_center_size(
        room.center(),
        craft::egui::vec2(room.width().min(224.0), room.height().min(84.0)),
    );
    let color = |value| Color32::from(Srgba::from(value));
    ui.painter().rect(
        card,
        crate::UiTokens::corner(env.tokens.shape.radius.panel),
        color(colors.surface.panel),
        craft::egui::Stroke::new(1.0, color(colors.line.border)),
        craft::egui::StrokeKind::Inside,
    );
    in_room(ui, card, |ui| {
        ui.vertical_centered(|ui| {
            let spinner = env.tokens.size.icon.md;
            ui.add_space(((card.height() - spinner - 27.0) * 0.5).max(0.0));
            Spinner::new().label(label).show(ui);
            Text::new(label)
                .role(TypeRole::Caption)
                .shade(Shade::Muted)
                .elide(Elide::End)
                .show(ui);
        });
    });
}

pub enum ViewerAction {
    Back,
    Previous,
    Next,
    ToggleCommentTool,
    AddTimedComment,
    EditComment(CommentEdit),
    OpenExternal,
}

struct ViewerPan {
    hand: HandTool,
    dragging: bool,
}

impl CanvasTool for ViewerPan {
    fn each_pass(&mut self, cx: &mut ToolContext<'_>) {
        self.hand.each_pass(cx);
    }

    fn press(&mut self, pointer: &ToolPointer, cx: &mut ToolContext<'_>) -> ToolAction {
        self.hand.press(pointer, cx)
    }

    fn drag(&mut self, pointer: &ToolPointer, cx: &mut ToolContext<'_>) {
        self.dragging = true;
        self.hand.drag(pointer, cx);
    }

    fn release(&mut self, pointer: &ToolPointer, cx: &mut ToolContext<'_>) {
        self.dragging = false;
        self.hand.release(pointer, cx);
    }

    fn cancel(&mut self, reason: CancelReason, cx: &mut ToolContext<'_>) {
        self.dragging = false;
        self.hand.cancel(reason, cx);
    }

    fn key(&mut self, key: &ToolKey, cx: &mut ToolContext<'_>) -> bool {
        self.hand.key(key, cx)
    }

    fn paint(&self, draw: &Draw<'_>, cx: &ToolContext<'_>) {
        self.hand.paint(draw, cx);
    }

    fn view_only(&self) -> bool {
        self.hand.view_only()
    }

    fn autoscrolls(&self) -> bool {
        self.hand.autoscrolls()
    }

    fn cursor(&self, _: &ToolContext<'_>) -> Cursor {
        Cursor::System(if self.dragging {
            CursorIcon::Grabbing
        } else {
            CursorIcon::Grab
        })
    }

    fn command_form(&self) -> ToolPath {
        self.hand.command_form()
    }
}

struct DetailFrame {
    pixels: ColorImage,
    duration: Duration,
}

impl DetailFrame {
    fn new(image: Image, delay_ms: u32) -> Self {
        let (width, height) = image.dimensions();
        Self {
            pixels: ColorImage::from_rgba_unmultiplied(
                [width as usize, height as usize],
                &image.to_rgba8(),
            ),
            duration: Duration::from_millis(u64::from(delay_ms.max(20))),
        }
    }
}

struct DetailImage {
    frames: Vec<DetailFrame>,
    index: usize,
    transport: Transport,
    timestamps: Vec<i64>,
    duration_ns: i64,
    generation: u64,
    animation_error: Option<String>,
}

impl DetailImage {
    fn current(&self) -> &DetailFrame {
        &self.frames[self.index]
    }

    fn control_animation(&mut self, ui: &mut Ui, timeline: Rect, controls: Rect) -> Id {
        let real = !craft::ui::runtime::measure::active(ui.ctx());
        if real {
            self.transport
                .advance_at_frames(ui, self.duration_ns, &self.timestamps);
        }
        let scrub = self
            .transport
            .show_timeline(ui, timeline, self.duration_ns, false);
        let buttons = self
            .transport
            .show_buttons(ui, controls, self.duration_ns, &self.timestamps);
        if real {
            if let Some(ns) = scrub.seek.or(buttons.seek) {
                self.transport.pause();
                self.transport.seek(ns.clamp(0, self.duration_ns));
                ui.ctx().request_repaint();
            } else if buttons.toggle {
                if self.transport.playing() {
                    self.transport.pause();
                } else {
                    self.transport.play(self.duration_ns);
                }
                ui.ctx().request_repaint();
            }
            self.index = self
                .timestamps
                .partition_point(|&ns| ns <= self.transport.position)
                .saturating_sub(1);
        }
        scrub.id
    }
}

impl RasterSource for DetailImage {
    fn size(&self) -> PixelSize {
        let [width, height] = self.current().pixels.size;
        PixelSize::new(width as u32, height as u32)
    }

    fn revision(&self) -> Revision {
        Revision::of(&(self.generation, self.index))
    }

    fn damage(&self, _since: Revision) -> Option<PixelRect> {
        None
    }

    fn read(&self, region: PixelRect, factor: u32, out: &mut ColorImage) {
        let pixels = &self.current().pixels;
        let [width, height] = pixels.size;
        let factor = i64::from(factor);
        let stride = out.size[0];
        if stride == 0 {
            return;
        }
        for (y, row) in out.pixels.chunks_exact_mut(stride).enumerate() {
            let y = i64::from(region.y0) + y as i64 * factor;
            if !(0..height as i64).contains(&y) || y >= i64::from(region.y1) {
                row.fill(Color32::TRANSPARENT);
                continue;
            }
            let source = &pixels.pixels[y as usize * width..][..width];
            for (x, pixel) in row.iter_mut().enumerate() {
                let x = i64::from(region.x0) + x as i64 * factor;
                *pixel = if (0..width as i64).contains(&x) && x < i64::from(region.x1) {
                    source[x as usize]
                } else {
                    Color32::TRANSPARENT
                };
            }
        }
    }
}

enum ImageState {
    Loading,
    Ready(DetailImage),
    Unavailable,
    Unsupported,
    Failed(String),
}

struct OpenAsset {
    path: PathBuf,
    format: Option<Format>,
    catalog: Option<(Uuid, PathBuf)>,
    state: ImageState,
    camera: CanvasView,
    hand: ViewerPan,
    slider_id: Option<Id>,
    transport_slider: Option<Id>,
    focus_back: bool,
    jumped: bool,
    comments: PointComments,
    comment_load_error: Option<String>,
}

enum GpuStillMode {
    Texture {
        info: GpuTextureInfo,
        params: TextureViewParams,
    },
    Hdr {
        params: HdrViewParams,
    },
    Cad {
        stats: CadDrawingStats,
        params: CadViewParams,
    },
}

pub struct Viewer {
    working_bundle: Option<tempfile::TempDir>,
    open: Option<OpenAsset>,
    generation: u64,
    scene: SceneViewer,
    player: Player,
    font: FontViewer,
    pdf: PdfViewer,
    text: TextViewer,
    texture_gpu: Option<TextureGpu>,
    hdr_gpu: Option<HdrImageGpu>,
    cad_gpu: Option<CadGpu>,
    gpu_still: Option<GpuStillMode>,
    queue: JobQueue<u64, Result<DetailImage, ThumbError>>,
    comment_queue: JobQueue<u64, Result<Vec<PointComment>, Error>>,
}

impl Viewer {
    pub fn new(host: &Host, wake: Wake) -> Self {
        Self {
            working_bundle: None,
            open: None,
            generation: 0,
            scene: SceneViewer::new(host, wake.clone()),
            player: Player::new(host, wake.clone()),
            font: FontViewer::new(host, wake.clone()),
            pdf: PdfViewer::new(host, wake.clone()),
            text: TextViewer::new(host, wake.clone()),
            texture_gpu: None,
            hdr_gpu: None,
            cad_gpu: None,
            gpu_still: None,
            queue: JobQueue::new(
                host.jobs_shared().clone(),
                wake.clone(),
                QueueOptions {
                    lanes: 1,
                    name: "Load asset viewer",
                    ..QueueOptions::default()
                },
            ),
            comment_queue: JobQueue::new(
                host.jobs_shared().clone(),
                wake,
                QueueOptions {
                    lanes: 1,
                    name: "Load image comments",
                    ..QueueOptions::default()
                },
            ),
        }
    }

    pub(super) fn set_scene_gpu(
        &mut self,
        state: Option<&eframe::egui_wgpu::RenderState>,
        ctx: &craft::egui::Context,
    ) {
        self.scene.set_graphics(
            state.and_then(|state| crate::desktop_scene_gpu::Graphics::new(state, ctx)),
        );
        self.player.set_graphics(state, ctx);
        self.texture_gpu = state.and_then(|state| TextureGpu::new(state, ctx));
        self.hdr_gpu = state.and_then(|state| HdrImageGpu::new(state, ctx));
        self.cad_gpu = state.and_then(|state| CadGpu::new(state, ctx));
    }

    pub fn asset(&self) -> Option<Uuid> {
        self.open.as_ref()?.catalog.as_ref().map(|(id, _)| *id)
    }

    pub fn path(&self) -> Option<&std::path::Path> {
        self.open.as_ref().map(|open| open.path.as_path())
    }

    pub fn open(
        &mut self,
        path: PathBuf,
        display_name: &str,
        format: Option<Format>,
        catalog: Option<(Uuid, PathBuf)>,
    ) {
        let focus_back = self.open.is_none();
        self.close();
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.open = Some(OpenAsset {
            path: path.clone(),
            format,
            catalog: catalog.clone(),
            state: if format.is_some() {
                ImageState::Loading
            } else {
                ImageState::Unsupported
            },
            camera: CanvasView::new(Rect::NOTHING, Point::ZERO, 1.0),
            hand: ViewerPan {
                hand: HandTool::new(NavigationOptions::default()),
                dragging: false,
            },
            slider_id: None,
            transport_slider: None,
            focus_back,
            jumped: true,
            comments: PointComments::default(),
            comment_load_error: None,
        });
        let Some(format) = format else {
            return;
        };
        if format.is_model() {
            self.scene.open(path, format, catalog.map(|(_, path)| path));
            return;
        }
        if format.is_video() || format.is_audio() {
            self.player.open(path, format);
            if let Some(open) = self.open.as_ref() {
                Self::load_comments(&self.comment_queue, generation, open);
            }
            return;
        }
        if format.is_font() {
            self.font.open(path, format);
            return;
        }
        if format == Format::Pdf {
            self.pdf.open(path);
            return;
        }
        if format == Format::Text {
            self.text.open(path, PathBuf::from(display_name));
            return;
        }
        if self.try_open_gpu_still(&path, format) {
            if let Some(open) = self.open.as_ref() {
                Self::load_comments(&self.comment_queue, generation, open);
            }
            return;
        }
        self.queue_cpu_still(generation, path, format);
    }

    fn queue_cpu_still(&self, generation: u64, path: PathBuf, format: Format) {
        self.queue
            .submit(generation, Priority::VISIBLE, move |cancel| {
                let preview = decode_preview(&path, format, cancel)?;
                let (animation, animation_error) = match preview.animation {
                    Ok(frames) => (frames, None),
                    Err(error) => (Vec::new(), Some(error.to_string())),
                };
                let frames = if animation.len() > 1 {
                    drop(preview.image);
                    let mut frames = Vec::with_capacity(animation.len());
                    for frame in animation {
                        if cancel.is_cancelled() {
                            return Err(ThumbError::Cancelled);
                        }
                        frames.push(DetailFrame::new(frame.image, frame.delay_ms));
                    }
                    frames
                } else {
                    vec![DetailFrame::new(preview.image, 0)]
                };
                if cancel.is_cancelled() {
                    return Err(ThumbError::Cancelled);
                }
                let mut duration_ns = 0;
                let timestamps = frames
                    .iter()
                    .map(|frame| {
                        let start = duration_ns;
                        duration_ns += frame.duration.as_nanos() as i64;
                        start
                    })
                    .collect();
                let mut transport = Transport::default();
                transport.looping = true;
                Ok(DetailImage {
                    frames,
                    index: 0,
                    transport,
                    timestamps,
                    duration_ns,
                    generation,
                    animation_error,
                })
            });
    }

    pub fn retain_working_bundle(&mut self, folder: tempfile::TempDir) {
        self.working_bundle = Some(folder);
    }

    pub fn close(&mut self) {
        self.open = None;
        self.scene.close();
        self.player.close();
        self.font.close();
        self.pdf.close();
        self.text.close();
        self.gpu_still = None;
        if let Some(gpu) = &mut self.texture_gpu {
            gpu.clear();
        }
        if let Some(gpu) = &mut self.hdr_gpu {
            gpu.clear();
        }
        if let Some(gpu) = &mut self.cad_gpu {
            gpu.clear();
        }
        self.queue.reprioritize(|_, _| None);
        self.comment_queue.reprioritize(|_, _| None);
        self.working_bundle = None;
    }

    fn try_open_gpu_still(&mut self, path: &std::path::Path, format: Format) -> bool {
        const MAX_GPU_STILL_BYTES: u64 = 128 << 20;
        let read_bounded = || -> Option<Vec<u8>> {
            let meta = std::fs::metadata(path).ok()?;
            if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_GPU_STILL_BYTES {
                return None;
            }
            std::fs::read(path).ok()
        };

        if matches!(
            format,
            Format::Dds | Format::Ktx | Format::Ktx2 | Format::Basis
        ) && let Some(gpu) = &mut self.texture_gpu
            && let Some(bytes) = read_bounded()
            && let Some(info) = gpu.load_compressed(&bytes, format)
        {
            self.gpu_still = Some(GpuStillMode::Texture {
                info,
                params: TextureViewParams::default(),
            });
            return true;
        }

        if matches!(format, Format::OpenExr | Format::Hdr)
            && let Some(gpu) = &mut self.hdr_gpu
            && let Some(bytes) = read_bounded()
        {
            let codec = match format {
                Format::OpenExr => craft::image_codecs::Format::OpenExr,
                _ => craft::image_codecs::Format::Hdr,
            };
            if let Ok(img) = craft::image_codecs::decode_as_with(
                codec,
                &bytes,
                &craft::image_codecs::DecodeOptions::default(),
            ) && gpu.upload_from_craft_image(&img)
            {
                self.gpu_still = Some(GpuStillMode::Hdr {
                    params: HdrViewParams::default(),
                });
                return true;
            }
        }

        if format.is_cad()
            && let Some(gpu) = &mut self.cad_gpu
            && let Some(bytes) = read_bounded()
        {
            let converted;
            let dxf_bytes = if format == Format::Dwg {
                let Ok((payload, _)) = craft::dwg::decode(
                    &bytes,
                    craft::dwg::Limits {
                        max_dwg_bytes: 64 << 20,
                        max_dxf_bytes: 64 << 20,
                    },
                ) else {
                    return false;
                };
                converted = payload;
                converted.as_slice()
            } else {
                bytes.as_slice()
            };
            if let Ok(drawing) = craft::dxf::paths::import(dxf_bytes)
                && let Some(stats) = gpu.upload_drawing(&drawing)
            {
                let cx = (stats.bounds_min[0] + stats.bounds_max[0]) * 0.5;
                let cy = (stats.bounds_min[1] + stats.bounds_max[1]) * 0.5;
                self.gpu_still = Some(GpuStillMode::Cad {
                    stats,
                    params: CadViewParams {
                        center: [cx, cy],
                        zoom: 0.0,
                        line_width_px: 1.25,
                        dark_background: true,
                    },
                });
                return true;
            }
        }

        false
    }

    fn load_comments(
        queue: &JobQueue<u64, Result<Vec<PointComment>, Error>>,
        generation: u64,
        open: &OpenAsset,
    ) {
        let Some((id, path)) = open.catalog.clone() else {
            return;
        };
        queue.submit(generation, Priority::VISIBLE, move |_| {
            block_on(async {
                let mut catalog = Catalog::open(&path).await?;
                let comments = catalog.point_comments(id).await?;
                catalog.close().await?;
                Ok(comments)
            })
        });
    }

    pub fn toggle_comment_tool(&mut self) {
        if let Some(open) = &mut self.open {
            open.comments.toggle_tool();
        }
    }

    pub fn start_timed_comment(&mut self) {
        if let Some(open) = &mut self.open
            && open
                .format
                .is_some_and(|format| format.is_video() || format.is_audio())
            && self.player.has_clip()
        {
            self.player.pause();
            let timestamp_ms = self.player.position_ms();
            open.comments.start_timed_draft(timestamp_ms);
        }
    }

    pub fn comments(&self) -> &[PointComment] {
        self.open.as_ref().map_or(&[], |open| open.comments.items())
    }

    pub fn seek_to_comment(&mut self, id: i64, timestamp_ms: u64) {
        if let Some(open) = &mut self.open
            && open
                .format
                .is_some_and(|format| format.is_video() || format.is_audio())
        {
            self.player.seek_ms(timestamp_ms);
            open.comments.focus_timed(id);
        }
    }

    pub fn editing_comment(&self) -> bool {
        self.open
            .as_ref()
            .is_some_and(|open| open.comments.editing())
    }

    pub fn comment_changed(
        &mut self,
        asset: Uuid,
        retry: Option<i64>,
        result: Result<CommentChange, Error>,
    ) {
        if let Some(open) = self
            .open
            .as_mut()
            .filter(|open| open.catalog.as_ref().is_some_and(|(id, _)| *id == asset))
        {
            open.comments.changed(retry, result);
        }
    }

    pub fn set_saving_comment(&mut self) {
        if let Some(open) = &mut self.open {
            open.comments.saving = true;
        }
    }

    pub fn saving_comment(&self) -> bool {
        self.open.as_ref().is_some_and(|open| open.comments.saving)
    }

    pub fn receive(&mut self) -> Option<Word> {
        let mut announcement = self.scene.receive();
        announcement = self.player.receive().or(announcement);
        announcement = self.font.receive().or(announcement);
        announcement = self.pdf.receive().or(announcement);
        announcement = self.text.receive().or(announcement);
        while let Some(finished) = self.queue.try_recv() {
            let Some(open) = self
                .open
                .as_mut()
                .filter(|_| finished.key == self.generation)
            else {
                continue;
            };
            (open.state, announcement) = match finished.result {
                Ok(image) => (ImageState::Ready(image), Some(Word::plain("Preview ready"))),
                Err(ThumbError::Missing) => (
                    ImageState::Unavailable,
                    Some(Word::plain("Original unavailable")),
                ),
                Err(ThumbError::Unsupported) => (
                    ImageState::Unsupported,
                    Some(Word::plain(
                        "Preview unavailable for this format or variant",
                    )),
                ),
                Err(ThumbError::Cancelled) => continue,
                Err(error) => (
                    ImageState::Failed(match error {
                        ThumbError::Failed(detail) => detail,
                        _ => format!("{error:?}"),
                    }),
                    Some(Word::plain("Could not open preview")),
                ),
            };
            if matches!(open.state, ImageState::Ready(_)) {
                Self::load_comments(&self.comment_queue, self.generation, open);
            }
        }
        while let Some(finished) = self.comment_queue.try_recv() {
            let Some(open) = self
                .open
                .as_mut()
                .filter(|_| finished.key == self.generation)
            else {
                continue;
            };
            announcement = Some(match finished.result {
                Ok(comments) => {
                    open.comments.loaded(comments);
                    open.comment_load_error = None;
                    Word::plain("Comments loaded")
                }
                Err(error) => {
                    open.comment_load_error = Some(error.to_string());
                    Word::plain("Could not load comments")
                }
            });
        }
        announcement
    }

    pub fn keyboard(&mut self, ui: &Ui) -> Option<ViewerAction> {
        let open = self.open.as_mut()?;
        let ctx = ui.ctx();
        if any_open(ctx, OpenFilter::Keys) {
            return None;
        }
        let rtl = Env::of(ui).direction.is_rtl();
        if keys::with_window_intents(ctx, rtl, |intents| intents.take(Intent::Cancel)) {
            if open.comments.saving {
                return None;
            }
            if open.comments.editing() {
                open.comments.cancel();
                return None;
            }
            if std::mem::take(&mut open.comments.placing) {
                return None;
            }
            if open.format == Some(Format::Pdf) && self.pdf.close_find_if_open() {
                ctx.request_repaint();
                return None;
            }
            return Some(ViewerAction::Back);
        }
        if open.format == Some(Format::Pdf) {
            self.pdf.keyboard(ui);
            return None;
        }
        let slider_focused = [open.slider_id, open.transport_slider]
            .into_iter()
            .flatten()
            .any(|id| focus::has(ctx, id));
        if slider_focused
            || open.comments.editing()
            || open.comments.saving
            || (open.format.is_some_and(Format::is_font) && self.font.control_focused(ctx))
            || (open.format == Some(Format::Text) && self.text.focused(ctx))
            || (open
                .format
                .is_some_and(|format| format.is_audio() || format.is_video())
                && self.player.control_focused(ctx))
            || (open.format.is_some_and(Format::is_model) && self.scene.projection_focused(ctx))
            || focus::focused_rec(ctx).is_some_and(|focused| focused.stop.text)
        {
            return None;
        }
        let owner = Id::unique("assetcraft-viewer-navigation");
        let mut action = None;
        for (key, direction) in [
            ("Left", ViewerAction::Previous),
            ("Right", ViewerAction::Next),
        ] {
            if let Ok(binding) = Binding::parse(key) {
                let chord = binding.trigger.chord;
                if keys::take_claimed(ctx, owner, chord) && action.is_none() {
                    action = Some(direction);
                }
                // Reserve these keys for the viewer on the next pass even when a toolbar button has focus.
                keys::capture(ctx, owner, chord);
            }
        }
        action
    }

    pub fn header(
        &mut self,
        ui: &mut Ui,
        name: &str,
        position: usize,
        count: usize,
        writable: bool,
    ) -> Option<ViewerAction> {
        let open = self.open.as_mut()?;
        let in_library = open.catalog.is_some();
        let format = open.format;
        let browsing = !open.comments.editing() && !open.comments.saving;
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let tool_label = if open.comments.placing {
                "Stop adding comments"
            } else {
                "Add point comment"
            };
            let is_media = format.is_some_and(|format| format.is_video() || format.is_audio());
            let timed_comment = in_library
                && is_media
                && crate::chrome_icon("note", "Add timed comment")
                    .enabled(
                        browsing && writable && open.comments.available() && self.player.has_clip(),
                    )
                    .show(ui)
                    .clicked();
            let comment_tool = in_library
                && format.is_some_and(|format| {
                    !format.is_model()
                        && !format.is_video()
                        && !format.is_audio()
                        && !format.is_font()
                        && !matches!(format, Format::Pdf | Format::Text)
                })
                && crate::chrome_icon("note", tool_label)
                    .selected(open.comments.placing)
                    .enabled(browsing && writable && open.comments.available())
                    .show(ui)
                    .clicked();
            let next = crate::chrome_icon("chevron_right", "Next asset")
                .enabled(browsing && position + 1 < count)
                .show(ui)
                .clicked();
            Text::new(format!("{} / {count}", position + 1))
                .role(TypeRole::Caption)
                .show(ui);
            let previous = crate::chrome_icon("chevron_left", "Previous asset")
                .enabled(browsing && position > 0)
                .show(ui)
                .clicked();
            let back = ui
                .with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let mut back =
                        Button::new(Word::plain(if in_library { "Library" } else { "Files" }))
                            .tooltip(Word::plain(if in_library {
                                "Back to library"
                            } else {
                                "Back to files"
                            }))
                            .icon(IconSpec::svg(IconId::new("arrow_left_fixed")))
                            .enabled(browsing)
                            .variant(Variant::GHOST);
                    if !craft::ui::runtime::measure::active(ui.ctx())
                        && std::mem::take(&mut open.focus_back)
                    {
                        back = back.request_focus(FocusRequest::Take);
                    }
                    let back = back.show(ui).clicked();
                    if format.is_none_or(|format| !format.is_audio()) {
                        Text::new(name.to_owned())
                            .role(TypeRole::BodyStrong)
                            .elide(Elide::Middle)
                            .show(ui);
                    }
                    back
                })
                .inner;
            if back {
                Some(ViewerAction::Back)
            } else if previous {
                Some(ViewerAction::Previous)
            } else if next {
                Some(ViewerAction::Next)
            } else if timed_comment {
                Some(ViewerAction::AddTimedComment)
            } else if comment_tool {
                Some(ViewerAction::ToggleCommentTool)
            } else {
                None
            }
        })
        .inner
    }

    pub fn body(&mut self, ui: &mut Ui, name: &str, writable: bool) -> Option<ViewerAction> {
        let open = self.open.as_mut()?;
        let format = open.format;
        if let Some(format) = format {
            if format.is_model() {
                self.scene.show(ui, name);
                return None;
            }
            if format.is_video() || format.is_audio() {
                if let Some(error) = &open.comment_load_error {
                    let notice = Notice::new(Tone::Bad, Word::plain("Could not load comments"))
                        .lines([error.clone()])
                        .action(NoticeAction::new(Word::plain("Retry loading comments")))
                        .show(ui);
                    if notice.action.is_some() {
                        open.comment_load_error = None;
                        Self::load_comments(&self.comment_queue, self.generation, open);
                    }
                }
                let (slider, edit) = self.player.show(ui, name, &mut open.comments, writable);
                open.transport_slider = slider;
                return edit.map(ViewerAction::EditComment);
            }
            if format.is_font() {
                self.font.show(ui);
                return None;
            }
            if format == Format::Pdf {
                self.pdf.show(ui);
                return None;
            }
            if format == Format::Text {
                self.text.show(ui);
                return None;
            }
        }
        if self.gpu_still.is_some() {
            if !self.show_gpu_still(ui)
                && let Some(open) = &self.open
                && let Some(fmt) = open.format
            {
                self.gpu_still = None;
                self.queue_cpu_still(self.generation, open.path.clone(), fmt);
            }
            return None;
        }
        if let Some(error) = &open.comment_load_error {
            let notice = Notice::new(Tone::Bad, Word::plain("Could not load comments"))
                .lines([error.clone()])
                .action(NoticeAction::new(Word::plain("Retry loading comments")))
                .show(ui);
            if notice.action.is_some() {
                open.comment_load_error = None;
                Self::load_comments(&self.comment_queue, self.generation, open);
            }
        } else if open.catalog.is_some()
            && matches!(open.state, ImageState::Ready(_))
            && !open.comments.available()
        {
            Text::new(Word::plain("Loading comments…")).show(ui);
        }
        if let ImageState::Ready(image) = &open.state
            && let Some(error) = &image.animation_error
        {
            Notice::new(Tone::Bad, Word::plain("Could not play animation"))
                .lines([error.clone()])
                .show(ui);
        }
        let mut room = ui.available_rect_before_wrap();
        open.transport_slider = None;
        if let ImageState::Ready(image) = &mut open.state
            && image.frames.len() > 1
            && let Some(panel) = PlaybackPanel::show(ui, name, false, None)
        {
            open.transport_slider =
                Some(image.control_animation(ui, panel.timeline, panel.controls));
            if panel.media.height() <= 10.0 {
                return None;
            }
            room = panel.media.shrink(4.0);
        }
        Self::image(open, ui, room, name, writable)
    }

    fn show_gpu_still(&mut self, ui: &mut Ui) -> bool {
        let Some(mode) = &mut self.gpu_still else {
            return false;
        };
        let room = ui.available_rect_before_wrap();
        if room.width() < 8.0 || room.height() < 8.0 {
            return true;
        }
        let bar_h = 30.0;
        let canvas_rect = Rect::from_min_max(
            room.min,
            craft::egui::pos2(room.max.x, (room.max.y - bar_h).max(room.min.y + 8.0)),
        );
        let bar_rect =
            Rect::from_min_max(craft::egui::pos2(room.min.x, canvas_rect.max.y), room.max);
        let ppp = ui.ctx().pixels_per_point().max(1.0);
        let max_edge = (canvas_rect.width().max(canvas_rect.height()) * ppp)
            .round()
            .clamp(64.0, 4096.0) as u32;

        let rendered: Option<(craft::egui::TextureId, [u32; 2])> = match mode {
            GpuStillMode::Texture { info, params } => {
                ui.scope_builder(UiBuilder::new().max_rect(bar_rect), |ui| {
                    ui.horizontal(|ui| {
                        Text::new(format!("{} (GPU)", info.format_label))
                            .role(TypeRole::Caption)
                            .show(ui);
                        if info.mip_count > 1 {
                            ui.add(
                                craft::egui::Slider::new(
                                    &mut params.mip_level,
                                    0..=info.mip_count.saturating_sub(1),
                                )
                                .text("Mip"),
                            );
                        }
                        for (label, ch) in [
                            ("RGBA", TextureChannelMode::Rgba),
                            ("RGB", TextureChannelMode::Rgb),
                            ("R", TextureChannelMode::Red),
                            ("G", TextureChannelMode::Green),
                            ("B", TextureChannelMode::Blue),
                            ("A", TextureChannelMode::Alpha),
                            ("Normal", TextureChannelMode::NormalMap),
                        ] {
                            if ui
                                .selectable_label(params.channel_mode == ch, label)
                                .clicked()
                            {
                                params.channel_mode = ch;
                            }
                        }
                        if info.is_hdr {
                            ui.add(
                                craft::egui::Slider::new(&mut params.exposure_ev, -6.0..=6.0)
                                    .text("EV"),
                            );
                        }
                    });
                });
                self.texture_gpu
                    .as_mut()
                    .and_then(|gpu| gpu.render(*params, max_edge))
            }
            GpuStillMode::Hdr { params } => {
                ui.scope_builder(UiBuilder::new().max_rect(bar_rect), |ui| {
                    ui.horizontal(|ui| {
                        Text::new("HDR (GPU)").role(TypeRole::Caption).show(ui);
                        ui.add(
                            craft::egui::Slider::new(&mut params.exposure_ev, -6.0..=6.0)
                                .text("EV"),
                        );
                        for (label, tm) in [
                            ("ACES", TonemapMode::Aces),
                            ("AgX", TonemapMode::Agx),
                            ("Reinhard", TonemapMode::Reinhard),
                            ("Linear", TonemapMode::Linear),
                        ] {
                            if ui.selectable_label(params.tonemap == tm, label).clicked() {
                                params.tonemap = tm;
                            }
                        }
                        ui.checkbox(&mut params.show_checkerboard, "Checkerboard");
                    });
                });
                self.hdr_gpu
                    .as_mut()
                    .and_then(|gpu| gpu.render(*params, max_edge))
            }
            GpuStillMode::Cad { stats, params } => {
                let resp = ui.allocate_rect(canvas_rect, craft::egui::Sense::click_and_drag());
                let vp_px = [
                    (canvas_rect.width() * ppp).round().clamp(64.0, 4096.0) as u32,
                    (canvas_rect.height() * ppp).round().clamp(64.0, 4096.0) as u32,
                ];
                let span_x = (stats.bounds_max[0] - stats.bounds_min[0]).max(1e-4);
                let span_y = (stats.bounds_max[1] - stats.bounds_min[1]).max(1e-4);
                if params.zoom <= 0.0 {
                    params.zoom =
                        ((vp_px[0] as f32 / span_x).min(vp_px[1] as f32 / span_y) * 0.9).max(1e-4);
                }
                if resp.dragged() {
                    let delta = resp.drag_delta() * ppp;
                    params.center[0] -= delta.x / params.zoom.max(1e-6);
                    params.center[1] += delta.y / params.zoom.max(1e-6);
                }
                if resp.hovered() {
                    let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                    if scroll.abs() > 0.01 {
                        params.zoom = (params.zoom * (1.0 + scroll * 0.002)).clamp(1e-5, 1e6);
                    }
                }
                ui.scope_builder(UiBuilder::new().max_rect(bar_rect), |ui| {
                    ui.horizontal(|ui| {
                        Text::new(format!("CAD (GPU · {} segs)", stats.segment_count))
                            .role(TypeRole::Caption)
                            .show(ui);
                        if ui.button("Fit").clicked() {
                            params.center = [
                                (stats.bounds_min[0] + stats.bounds_max[0]) * 0.5,
                                (stats.bounds_min[1] + stats.bounds_max[1]) * 0.5,
                            ];
                            params.zoom = 0.0;
                        }
                        ui.checkbox(&mut params.dark_background, "Dark");
                        ui.add(
                            craft::egui::Slider::new(&mut params.line_width_px, 0.5..=6.0)
                                .text("Line px"),
                        );
                    });
                });
                self.cad_gpu
                    .as_mut()
                    .and_then(|gpu| gpu.render(*params, vp_px))
            }
        };

        let Some((tex_id, [w, h])) = rendered else {
            return false;
        };
        let aspect = (w as f32) / (h.max(1) as f32);
        let fit_w = canvas_rect.width().min(canvas_rect.height() * aspect);
        let fit_h = fit_w / aspect.max(1e-4);
        let paint_rect =
            Rect::from_center_size(canvas_rect.center(), craft::egui::vec2(fit_w, fit_h));
        let uv = Rect::from_min_max(craft::egui::pos2(0.0, 0.0), craft::egui::pos2(1.0, 1.0));
        ui.painter().image(tex_id, paint_rect, uv, Color32::WHITE);
        true
    }

    fn image(
        open: &mut OpenAsset,
        ui: &mut Ui,
        room: Rect,
        name: &str,
        writable: bool,
    ) -> Option<ViewerAction> {
        let image = match &open.state {
            ImageState::Ready(image) => image,
            ImageState::Loading => {
                show_asset_loading(ui, room, Word::plain("Loading preview…"));
                return None;
            }
            state => {
                let (label, detail) = match state {
                    ImageState::Unavailable => (Word::plain("Original unavailable"), None),
                    ImageState::Unsupported => (
                        Word::plain("Preview unavailable for this format or variant"),
                        None,
                    ),
                    ImageState::Failed(error) => {
                        (Word::plain("Could not open preview"), Some(error.as_str()))
                    }
                    ImageState::Ready(_) | ImageState::Loading => return None,
                };
                let unsupported = matches!(state, ImageState::Unsupported);
                let mut external = false;
                ui.centered_and_justified(|ui| {
                    ui.vertical_centered(|ui| {
                        Text::new(label).show(ui);
                        if let Some(detail) = detail {
                            Text::new(detail.to_owned())
                                .role(TypeRole::Caption)
                                .shade(Shade::Muted)
                                .show(ui);
                        }
                        if unsupported
                            && Button::new(Word::plain("Open with default app"))
                                .show(ui)
                                .clicked()
                        {
                            external = true;
                        }
                    });
                });
                return external.then_some(ViewerAction::OpenExternal);
            }
        };
        let size = image.size();
        let document = Size::new(f64::from(size.width), f64::from(size.height));
        let mut canvas = Canvas::new(Word::plain("Asset image"))
            .view(open.camera)
            .document(document);
        let real = !craft::ui::runtime::measure::active(ui.ctx());
        if real && std::mem::take(&mut open.jumped) {
            canvas = canvas.jumped();
        }
        let mut tool_view = None;
        let shown = canvas.show_at(ui, room, |ui, body| {
            RasterDisplay::new(Label::from(name.to_owned()), image)
                .picture()
                .show_at(ui, body.rect);
            if let Some(pass) = tool_pass(&body.env) {
                tool_view = ToolHost::new().run(ui, &pass, &mut open.hand).view;
            }
        });
        let mut action = None;
        if real && let Some(space) = &shown.output.space {
            let (handled, save) = ui
                .scope_builder(
                    UiBuilder::new()
                        .id_salt("viewer-comment-pins")
                        .max_rect(room),
                    |ui| open.comments.pins(ui, &space.view, document, writable),
                )
                .inner;
            action = save.map(ViewerAction::EditComment);
            let mut at = shown.output.click_at();
            if open.comments.placing
                && !open.comments.editing()
                && let Ok(binding) = Binding::parse("Enter")
            {
                let ctx = ui.ctx();
                let canvas_id = shown.output.response.id;
                let chord = binding.trigger.chord;
                keys::claim(ctx, canvas_id, chord);
                if keys::take_claimed(ctx, canvas_id, chord) {
                    let center = space.view.to_doc(space.view.rect.center());
                    at = Some(space.view.to_screen(Point::new(
                        center.x.clamp(0.0, document.width),
                        center.y.clamp(0.0, document.height),
                    )));
                }
            }
            if !handled && let Some(at) = at {
                open.comments
                    .click_canvas(&space.view, document, at, writable);
                ui.ctx().request_repaint();
            }
        }
        if real && let Some(camera) = tool_view.or(shown.output.view) {
            if !open.camera.rect.is_positive() && camera.rect.is_positive() {
                ui.ctx().request_repaint();
            }
            open.camera = camera;
        }
        action
    }

    pub fn status(&mut self, ui: &mut Ui) {
        let Some(open) = &mut self.open else { return };
        let size = match &open.state {
            ImageState::Ready(image) => Some(image.size()),
            _ => None,
        };
        let format = open.format;
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if format == Some(Format::Text) {
                let zoom = ControlRow::new().show(ui, |ui, _| self.text.zoom_controls(ui));
                if let Some(id) = zoom.inner {
                    open.slider_id = Some(id);
                }
            } else if format == Some(Format::Pdf) {
                let compact = ui.available_width() < 240.0;
                ControlRow::new().show(ui, |ui, _| self.pdf.zoom_controls(ui, compact));
            } else if let Some(size) = size.filter(|_| open.camera.rect.is_positive()) {
                ControlRow::new().show(ui, |ui, _| open.zoom_controls(ui, size));
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let metadata = if format == Some(Format::Pdf)
                    && let Some(summary) = self.pdf.status_summary()
                {
                    summary
                } else {
                    let label = format.map_or("No preview", Format::name);
                    size.filter(|_| format.is_some_and(|f| f.codec().is_some()))
                        .map_or_else(
                            || label.to_owned(),
                            |size| format!("{label} · {} × {} px", size.width, size.height),
                        )
                };
                Text::new(metadata)
                    .role(TypeRole::Caption)
                    .shade(Shade::Muted)
                    .elide(Elide::End)
                    .show(ui);
            });
        });
    }
}

impl OpenAsset {
    fn zoom_controls(&mut self, ui: &mut Ui, size: PixelSize) {
        let target = ViewTarget::new(Size::new(f64::from(size.width), f64::from(size.height)));
        let env = Env::of(ui);
        let units = env.units();
        let scheme = env.view().get::<ZoomScheme>();
        let scale = env.scale.0;
        let before = self.camera;
        let mut command = |action: ViewCommands| {
            let _ = action.apply(&mut self.camera, &target, None, scale, &scheme);
        };
        if Button::new(Word::plain("Fit"))
            .tooltip(Word::plain("Fit image to view"))
            .variant(Variant::GHOST)
            .show(ui)
            .clicked()
        {
            command(ViewCommands::FitOnScreen);
        }
        if Button::new(Word::plain("100%"))
            .tooltip(Word::plain("Show actual pixels"))
            .variant(Variant::GHOST)
            .show(ui)
            .clicked()
        {
            command(ViewCommands::ActualPixels);
        }
        if crate::chrome_icon("minus", "Zoom out").show(ui).clicked() {
            command(ViewCommands::ZoomOut);
        }
        let device = zoom::device(&self.camera, scale);
        let mut changed = device;
        let range = scheme.min(target.document).min(device)..=scheme.max_device().max(device);
        let response = Slider::new(Bind::bound(&mut changed), range)
            .scale(SliderScale::Log)
            .short(true)
            .label(Word::plain("Image zoom"))
            .value_text(units.zoom_percent(scheme.percent(device)))
            .size(ControlSize::Md)
            .show(ui);
        self.slider_id = Some(response.response.id);
        if changed != device {
            self.camera = zoom::with_device(&self.camera, changed, target.document, scale, &scheme);
        }
        if crate::chrome_icon("plus", "Zoom in").show(ui).clicked() {
            let _ = ViewCommands::ZoomIn.apply(&mut self.camera, &target, None, scale, &scheme);
        }
        Text::new(units.zoom_percent(scheme.percent(zoom::device(&self.camera, scale))))
            .role(TypeRole::Caption)
            .show(ui);
        if self.camera != before {
            self.jumped = true;
            ui.ctx().request_repaint();
        }
    }
}

#[cfg(test)]
mod tests;
