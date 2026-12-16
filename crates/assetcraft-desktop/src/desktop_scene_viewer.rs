use std::{path::PathBuf, sync::Arc, time::Duration};

use assetcraft::{Asset, Catalog, Format};
use craft::browse::thumbs::ThumbError;
use craft::egui::{
    self, Color32, ColorImage, Context, Id, Rect, Sense, TextureHandle, TextureOptions, Ui, Vec2,
};
use craft::host::queue::{JobQueue, Priority, QueueOptions};
use craft::host::{Host, Wake};
use craft::i18n::Word;
use craft::image_codecs::Image;
use craft::theme::variant::Tone;
use craft::theme::{ControlSize, Srgba, ensure_contrast, over};
use craft::ui::choice::Checkbox;
use craft::ui::contract::{Bind, Props, Show, ShowContainer, Trigger};
use craft::ui::display::Text;
use craft::ui::menu::{Menu, MenuItem};
use craft::ui::notices::Notice;
use craft::ui::runtime::access::{Politeness, announce};
use craft::ui::runtime::env::Env;
use craft::ui::runtime::focus;
use craft::ui::value_drag::Slider;

use crate::{
    chrome_icon,
    desktop_scene_gpu::{GpuEnvironment, GpuScene, Graphics, Viewport},
    desktop_scene_render::{Environment, Orbit, Projection, Quality, Scene, Shading, Studio},
    desktop_viewer::show_asset_loading,
};

enum Update {
    Model {
        scene: Result<Arc<Scene>, ThumbError>,
        gpu: Option<GpuScene>,
        sources: Vec<Asset>,
    },
    Environment {
        environment: Result<Arc<Environment>, ThumbError>,
        gpu: Option<GpuEnvironment>,
        path: PathBuf,
    },
    Frame(Result<Box<Image>, ThumbError>),
}

pub struct SceneViewer {
    jobs: JobQueue<u64, Update>,
    key: u64,
    scene: Option<Arc<Scene>>,
    gpu_scene: Option<GpuScene>,
    gpu_environment: Option<GpuEnvironment>,
    viewport: Option<Viewport>,
    model_job: Option<u64>,
    environments: Vec<Asset>,
    in_library: bool,
    environment: Option<Arc<Environment>>,
    environment_path: Option<PathBuf>,
    environment_job: Option<u64>,
    frame_job: Option<u64>,
    texture: Option<TextureHandle>,
    pixels: Option<ColorImage>,
    view: Orbit,
    projection_control: Option<Id>,
    shading_control: Option<Id>,
    dirty: bool,
    ready: bool,
    resolution: [u32; 2],
    quality: Quality,
    settle_until: f64,
    error: Option<String>,
    frame_error: Option<String>,
}

impl SceneViewer {
    pub fn new(host: &Host, wake: Wake) -> Self {
        Self {
            jobs: JobQueue::new(
                host.jobs_shared().clone(),
                wake,
                QueueOptions {
                    lanes: 1,
                    name: "Render 3D scene",
                    ..Default::default()
                },
            ),
            key: 0,
            scene: None,
            gpu_scene: None,
            gpu_environment: None,
            viewport: None,
            model_job: None,
            environments: Vec::new(),
            in_library: false,
            environment: None,
            environment_path: None,
            environment_job: None,
            frame_job: None,
            texture: None,
            pixels: None,
            view: Orbit::default(),
            projection_control: None,
            shading_control: None,
            dirty: false,
            ready: false,
            resolution: [0; 2],
            quality: Quality::Interactive,
            settle_until: 0.0,
            error: None,
            frame_error: None,
        }
    }

    pub(super) fn set_graphics(&mut self, graphics: Option<Arc<Graphics>>) {
        self.viewport = graphics.map(Viewport::new);
    }

    fn job_key(&mut self) -> u64 {
        self.key = self.key.wrapping_add(1);
        self.key
    }

    pub fn open(&mut self, path: PathBuf, format: Format, catalog: Option<PathBuf>) {
        self.close();
        self.in_library = catalog.is_some();
        let key = self.job_key();
        self.model_job = Some(key);
        let graphics = self
            .viewport
            .as_ref()
            .map(|viewport| viewport.graphics.clone());
        self.jobs.submit(key, Priority::VISIBLE, move |cancel| {
            let scene = Scene::open(&path, format, cancel).map(Arc::new);
            let sources = if scene.is_ok()
                && !cancel.is_cancelled()
                && let Some(catalog) = catalog
            {
                futures_executor::block_on(async {
                    let mut catalog = Catalog::open(&catalog).await?;
                    let mut sources = catalog
                        .find_by_formats(&[Format::Hdr, Format::OpenExr])
                        .await?;
                    let _ = catalog.close().await;
                    sources.retain(|asset| !cancel.is_cancelled() && asset.path.is_file());
                    Ok::<_, assetcraft::Error>(sources)
                })
                .unwrap_or_default()
            } else {
                Vec::new()
            };
            let gpu = scene
                .as_ref()
                .ok()
                .and_then(|scene| GpuScene::prepare(graphics.as_deref()?, scene, cancel));
            Update::Model {
                scene,
                gpu,
                sources,
            }
        });
    }

    pub fn close(&mut self) {
        self.jobs.reprioritize(|_, _| None);
        self.model_job = None;
        self.scene = None;
        self.gpu_scene = None;
        self.gpu_environment = None;
        if let Some(viewport) = &mut self.viewport {
            viewport.clear();
        }
        self.environments.clear();
        self.environment = None;
        self.environment_path = None;
        self.environment_job = None;
        self.frame_job = None;
        self.texture = None;
        self.pixels = None;
        self.view = Orbit {
            projection: self.view.projection,
            shading: self.view.shading,
            ..Orbit::default()
        };
        self.projection_control = None;
        self.shading_control = None;
        self.dirty = false;
        self.ready = false;
        self.resolution = [0; 2];
        self.quality = Quality::Interactive;
        self.settle_until = 0.0;
        self.error = None;
        self.frame_error = None;
    }

    pub fn projection_focused(&self, ctx: &Context) -> bool {
        self.projection_control
            .is_some_and(|id| focus::has(ctx, id))
            || self.shading_control.is_some_and(|id| focus::has(ctx, id))
    }

    pub fn receive(&mut self) -> Option<Word> {
        let mut announcement = None;
        while let Some(job) = self.jobs.try_recv() {
            match job.result {
                Update::Model {
                    scene,
                    gpu,
                    sources,
                } if self.model_job == Some(job.key) => {
                    self.gpu_scene = gpu;
                    self.model_job = None;
                    self.environments = sources;
                    match scene {
                        Ok(scene) => {
                            self.scene = Some(scene);
                            self.dirty = true;
                        }
                        Err(error) => {
                            self.error = Some(error_text(error));
                            announcement = Some(Word::plain("Could not open 3D preview"));
                        }
                    }
                }
                Update::Environment {
                    environment,
                    gpu,
                    path,
                } if self.environment_job == Some(job.key) => {
                    self.environment_job = None;
                    match environment {
                        Ok(environment) => {
                            self.environment = Some(environment);
                            self.gpu_environment = gpu;
                            self.environment_path = Some(path);
                            self.error = None;
                            self.dirty = true;
                            announcement = Some(Word::plain("Environment loaded"));
                        }
                        Err(error) => {
                            self.error = Some(error_text(error));
                            announcement = Some(Word::plain("Could not open environment"));
                        }
                    }
                }
                Update::Frame(result) if self.frame_job == Some(job.key) => {
                    self.frame_job = None;
                    match result {
                        Ok(image) => {
                            self.frame_error = None;
                            let (w, h) = image.dimensions();
                            self.pixels = Some(ColorImage::from_rgba_unmultiplied(
                                [w as usize, h as usize],
                                &image.to_rgba8(),
                            ));
                            if !std::mem::replace(&mut self.ready, true) {
                                announcement = Some(Word::plain("3D preview ready"));
                            }
                        }
                        Err(error) => self.frame_error = Some(error_text(error)),
                    }
                }
                _ => {}
            }
        }
        announcement
    }

    fn pick_environment(&mut self, path: Option<PathBuf>) {
        if let Some(key) = self.environment_job.take() {
            self.jobs
                .reprioritize(|job, priority| (*job != key).then_some(priority));
        }
        self.error = None;
        if let Some(path) = path {
            let key = self.job_key();
            self.environment_job = Some(key);
            let graphics = self
                .viewport
                .as_ref()
                .map(|viewport| viewport.graphics.clone());
            self.jobs.submit(key, Priority::VISIBLE, move |cancel| {
                let environment = Environment::open(&path, cancel).map(Arc::new);
                let gpu = environment.as_ref().ok().and_then(|environment| {
                    GpuEnvironment::prepare(graphics.as_deref()?, environment, cancel)
                });
                Update::Environment {
                    environment,
                    gpu,
                    path,
                }
            });
        } else {
            self.environment = None;
            self.gpu_environment = None;
            self.environment_path = None;
            self.pixels = None;
            if let Some(key) = self.frame_job.take() {
                self.jobs
                    .reprioritize(|job, priority| (*job != key).then_some(priority));
            }
            self.dirty = true;
        }
    }

    pub fn show(&mut self, ui: &mut Ui, name: &str) {
        if self.model_job.is_some() {
            show_asset_loading(
                ui,
                ui.available_rect_before_wrap(),
                Word::plain("Loading 3D model…"),
            );
            return;
        }
        self.notice(ui);
        if self.scene.is_none() {
            return;
        }
        let measured = craft::ui::runtime::measure::active(ui.ctx()) || ui.is_sizing_pass();
        let original = self.view;
        let room = ui.available_rect_before_wrap();
        if !room.is_positive() {
            return;
        }
        let short = room.width().min(room.height()).max(1.0);
        let response = ui.allocate_rect(
            room,
            if measured {
                Sense::hover()
            } else {
                Sense::drag()
            },
        );
        if measured {
            return;
        }
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Image, true, format!("3D preview: {name}"))
        });
        self.view.studio = studio_palette(ui);
        if let Some(pixels) = self.pixels.take() {
            if let Some(texture) = &mut self.texture {
                texture.set(pixels, TextureOptions::LINEAR);
            } else {
                self.texture = Some(ui.ctx().load_texture(
                    "asset-3d",
                    pixels,
                    TextureOptions::LINEAR,
                ));
            }
        }
        let painter = ui.painter_at(room);
        let [red, green, blue] = self.view.studio.background;
        painter.rect_filled(room, 0.0, Color32::from_rgb(red, green, blue));
        let pixel_size = room.size() * ui.ctx().pixels_per_point();
        let texture = self.accelerated_texture(pixel_size, self.dirty || self.view != original);
        if let Some(id) = texture {
            if !std::mem::replace(&mut self.ready, true) {
                announce(ui.ctx(), "3D preview ready", Politeness::Polite);
            }
            painter.image(
                id,
                room,
                Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        } else if let Some(texture) = &self.texture {
            let pixels = texture.size_vec2();
            let scale = (room.width() / pixels.x).min(room.height() / pixels.y);
            painter.image(
                texture.id(),
                Rect::from_center_size(room.center(), pixels * scale),
                Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        } else if self.frame_error.is_none() {
            show_asset_loading(ui, room, Word::plain("Rendering 3D preview…"));
        }
        let navigation = self.navigation(ui, room);
        let (now, scroll) = ui.input(|input| (input.time, input.smooth_scroll_delta.y));
        let over_navigation = ui
            .input(|input| input.pointer.hover_pos())
            .is_some_and(|pointer| navigation.is_some_and(|rect| rect.contains(pointer)));
        let dragging = response.dragged() && !over_navigation;
        if dragging {
            let delta = response.drag_delta();
            if response.dragged_by(egui::PointerButton::Secondary)
                || response.dragged_by(egui::PointerButton::Middle)
                || ui.input(|input| input.modifiers.shift)
            {
                for (offset, delta) in self.view.offset.iter_mut().zip([delta.x, delta.y]) {
                    *offset = (*offset + f64::from(delta / short)).clamp(-2.0, 2.0);
                }
            } else if response.dragged_by(egui::PointerButton::Primary) {
                self.view.azimuth = wrap(self.view.azimuth - f64::from(delta.x) * 0.55);
                self.view.elevation =
                    (self.view.elevation + f64::from(delta.y) * 0.55).clamp(-89.0, 89.0);
            }
        }
        if response.hovered() && !over_navigation && scroll != 0.0 {
            self.view.zoom = (self.view.zoom * f64::from(scroll * 0.006).exp()).clamp(0.2, 8.0);
            self.settle_until = now + 0.12;
        }
        if self.view != original {
            self.settle_until = now + 0.12;
        }
        if texture.is_some() {
            self.dirty = self.view != original;
            if self.dirty {
                ui.ctx().request_repaint();
            }
            return;
        }
        let settling = self.settle_until > now;
        if settling {
            ui.ctx()
                .request_repaint_after(Duration::from_secs_f64(self.settle_until - now));
        }
        let quality = if self.texture.is_none() || dragging || settling {
            Quality::Interactive
        } else {
            Quality::Settled
        };
        let resolution = viewport_resolution(pixel_size, quality);
        if (self.view.projection != original.projection
            || self.view.shading != original.shading
            || self.view.studio != original.studio
            || (quality == Quality::Interactive && self.quality == Quality::Settled))
            && let Some(key) = self.frame_job.take()
        {
            self.jobs
                .reprioritize(|job, priority| (*job != key).then_some(priority));
        }
        if resolution != self.resolution || quality != self.quality || self.view != original {
            self.dirty = true;
            self.resolution = resolution;
            self.quality = quality;
        }
        if self.dirty
            && self.frame_job.is_none()
            && let Some(scene) = self.scene.clone()
        {
            let key = self.job_key();
            self.frame_job = Some(key);
            self.dirty = false;
            let view = self.view;
            let environment = self.environment.clone();
            self.jobs.submit(key, Priority::VISIBLE, move |cancel| {
                Update::Frame(
                    scene
                        .render(view, environment.as_deref(), resolution, quality, cancel)
                        .map(Box::new),
                )
            });
        }
    }

    fn accelerated_texture(&mut self, size: Vec2, dirty: bool) -> Option<egui::TextureId> {
        if self.environment.is_some() && self.gpu_environment.is_none() {
            if let Some(viewport) = &mut self.viewport {
                viewport.clear();
            }
            return None;
        }
        let viewport = self.viewport.as_mut()?;
        let scene = self.gpu_scene.as_ref()?;
        let Some(texture) =
            viewport.render(scene, self.gpu_environment.as_ref(), self.view, size, dirty)
        else {
            viewport.clear();
            self.gpu_scene = None;
            self.dirty = true;
            return None;
        };
        if let Some(key) = self.frame_job.take() {
            self.jobs
                .reprioritize(|job, priority| (*job != key).then_some(priority));
        }
        self.texture = None;
        self.frame_error = None;
        self.resolution = [0; 2];
        Some(texture)
    }

    fn notice(&self, ui: &mut Ui) {
        if let Some(error) = self.error.as_ref().or(self.frame_error.as_ref()) {
            Notice::new(Tone::Bad, Word::plain("3D preview"))
                .lines([error.clone()])
                .show(ui);
        }
    }

    fn navigation(&mut self, ui: &mut Ui, room: Rect) -> Option<Rect> {
        let env = Env::of(ui);
        let pad = env.tokens.space.pad.regular;
        let gap = env.tokens.space.gap.tight;
        let diameter = (env.tokens.size.control.md * 2.0).max(64.0);
        if room.width() < diameter + pad * 2.0 || room.height() < diameter {
            return None;
        }
        let rail = Rect::from_min_max(
            egui::pos2(room.right() - diameter - pad, room.top() + pad),
            egui::pos2(room.right() - pad, room.bottom() - pad),
        );
        let colors = &env.tokens.color;
        let color = |value| Color32::from(Srgba::from(value));
        let toolbar_pad = gap.round() as i8;
        let toolbar_width = env.tokens.size.control.sm + 2.0 * (f32::from(toolbar_pad) + 1.0);
        let shadow = egui::epaint::Shadow {
            offset: [0, 3],
            blur: 10,
            spread: 0,
            color: Color32::from_black_alpha(30),
        };
        let shown = ui.scope_builder(
            egui::UiBuilder::new()
                .id_salt("scene-navigation")
                .max_rect(rail),
            |ui| {
                ui.shrink_clip_rect(rail);
                ui.set_max_width(rail.width());
                egui::ScrollArea::vertical()
                    .id_salt("scene-navigation-scroll")
                    .max_height(rail.height())
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            self.axes(ui, diameter);
                            ui.add_space(gap);
                            ui.allocate_ui_with_layout(
                                egui::vec2(toolbar_width, 0.0),
                                egui::Layout::top_down(egui::Align::Center),
                                |ui| {
                                    let panel_radius = crate::UiTokens::corner(
                                        Env::of(ui).tokens.shape.radius.panel,
                                    );
                                    egui::Frame::new()
                                        .fill(color(colors.surface.panel))
                                        .stroke(egui::Stroke::new(1.0, color(colors.line.border)))
                                        .inner_margin(egui::Margin::same(toolbar_pad))
                                        .corner_radius(panel_radius)
                                        .shadow(shadow)
                                        .show(ui, |ui| {
                                            ui.spacing_mut().item_spacing.y = gap * 0.5;
                                            self.toolbar(ui);
                                        });
                                },
                            );
                        });
                    })
                    .inner_rect
            },
        );
        Some(shown.inner)
    }

    fn axes(&mut self, ui: &mut Ui, diameter: f32) {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(diameter), Sense::hover());
        let center = rect.center();
        let env = Env::of(ui);
        let colors = &env.tokens.color;
        let color = |value| Color32::from(Srgba::from(value));
        let painter = ui.painter_at(rect);
        let surface = color(colors.surface.panel);
        let edge = color(colors.line.border);
        painter.circle_filled(center, diameter * 0.48, surface.gamma_multiply(0.9));
        painter.circle_stroke(
            center,
            diameter * 0.48,
            egui::Stroke::new(1.0, edge.gamma_multiply(0.7)),
        );

        let axis_colors = [colors.data.red, colors.data.green, colors.data.blue]
            .map(|value| color(value).lerp_to_gamma(surface, 0.16));
        let projections = self.view.projected_axes();
        let mut ends = [0, 1, 2, 3, 4, 5].map(|index| {
            let axis = index / 2;
            let positive = index % 2 == 0;
            let sign = if positive { 1.0 } else { -1.0 };
            let [x, y, depth] = projections[axis];
            let tip = center + egui::vec2(x as f32, y as f32) * (sign * diameter * 0.32);
            (axis, positive, depth * f64::from(sign), tip)
        });
        ends.sort_by(|a, b| a.2.total_cmp(&b.2));
        let tip_radius = diameter * 0.128;
        for (axis, positive, _, tip) in ends {
            let stroke = if positive {
                egui::Stroke::new(1.6, axis_colors[axis])
            } else {
                egui::Stroke::new(1.0, axis_colors[axis].gamma_multiply(0.46))
            };
            painter.line_segment([center, tip], stroke);
        }
        painter.circle_filled(center, 2.0, color(colors.text.muted));

        for (axis, positive, depth, tip) in ends {
            let label = [
                ["X axis (negative)", "X axis (positive)"],
                ["Y axis (negative)", "Y axis (positive)"],
                ["Z axis (negative)", "Z axis (positive)"],
            ][axis][usize::from(positive)];
            let hit = Rect::from_center_size(tip, Vec2::splat(tip_radius * 2.2));
            let response = ui.interact(
                hit,
                ui.make_persistent_id(("scene-axis", axis, positive)),
                Sense::click(),
            );
            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
            let response = response
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(label);
            let axis_color = axis_colors[axis];
            let radius = if positive {
                tip_radius
            } else {
                tip_radius * 0.58
            };
            if positive {
                painter.circle_filled(tip, radius, axis_color);
                painter.text(
                    tip,
                    egui::Align2::CENTER_CENTER,
                    ["X", "Y", "Z"][axis],
                    egui::FontId::proportional(env.tokens.size.icon.glyph_sm),
                    color(ensure_contrast(colors.text.normal, axis_color.into(), 4.5)),
                );
            } else {
                painter.circle_filled(tip, radius, surface);
                painter.circle_stroke(tip, radius, egui::Stroke::new(1.3, axis_color));
            }
            if response.hovered() || response.has_focus() {
                painter.circle_stroke(
                    tip,
                    radius + 1.5,
                    egui::Stroke::new(1.5, color(colors.text.normal)),
                );
            }
            if response.clicked() {
                let toward = positive ^ (depth > 0.999);
                let [azimuth, elevation] = match (axis, toward) {
                    (0, true) => [90.0, 0.0],
                    (0, false) => [-90.0, 0.0],
                    (1, true) => [0.0, 89.0],
                    (1, false) => [0.0, -89.0],
                    (2, true) => [0.0, 0.0],
                    _ => [180.0, 0.0],
                };
                self.view.azimuth = azimuth;
                self.view.elevation = elevation;
            }
        }
    }

    fn toolbar(&mut self, ui: &mut Ui) {
        if chrome_icon("scan", "Fit model")
            .size(ControlSize::Sm)
            .show(ui)
            .clicked()
        {
            let home = Orbit::default();
            self.view.azimuth = home.azimuth;
            self.view.elevation = home.elevation;
            self.view.zoom = home.zoom;
            self.view.offset = home.offset;
        }

        let projection = chrome_icon("perspective_crop", "Projection")
            .size(ControlSize::Sm)
            .show(ui);
        self.projection_control = Some(projection.response.id);
        Menu::new(Word::plain("Projection"))
            .opened_by(&projection, Trigger::Click)
            .show(ui, |ui, _| {
                for (value, label) in [
                    (Projection::Orthographic, "Orthographic"),
                    (Projection::Perspective, "Perspective"),
                ] {
                    if MenuItem::new(Word::plain(label))
                        .check(self.view.projection == value)
                        .show(ui)
                        .ran
                    {
                        self.view.projection = value;
                    }
                }
            });
        let shading = chrome_icon("contrast", "Shading")
            .size(ControlSize::Sm)
            .show(ui);
        self.shading_control = Some(shading.response.id);
        Menu::new(Word::plain("Shading"))
            .opened_by(&shading, Trigger::Click)
            .show(ui, |ui, _| {
                for (value, label) in [
                    (Shading::Pbr, "PBR"),
                    (Shading::BaseColor, "Base Color"),
                    (Shading::Normals, "Normals"),
                    (Shading::Wireframe, "Wireframe"),
                ] {
                    if MenuItem::new(Word::plain(label))
                        .check(self.view.shading == value)
                        .show(ui)
                        .ran
                    {
                        self.view.shading = value;
                    }
                }
            });
        if chrome_icon("grid", "Grid")
            .size(ControlSize::Sm)
            .selected(self.view.grid)
            .show(ui)
            .clicked()
        {
            self.view.grid = !self.view.grid;
        }
        let env = Env::of(ui);
        let (divider, _) = ui.allocate_exact_size(
            egui::vec2(env.tokens.size.icon.sm, env.tokens.space.gap.tight),
            Sense::hover(),
        );
        ui.painter().hline(
            divider.x_range(),
            divider.center().y,
            egui::Stroke::new(
                1.0,
                Color32::from(Srgba::from(env.tokens.color.line.divider)),
            ),
        );
        let camera = chrome_icon("move", "Camera").size(ControlSize::Sm).show(ui);
        Menu::new(Word::plain("Camera"))
            .opened_by(&camera, Trigger::Click)
            .show(ui, |ui, _| {
                slider(ui, "Camera azimuth", &mut self.view.azimuth, -180.0..=180.0);
                slider(
                    ui,
                    "Camera elevation",
                    &mut self.view.elevation,
                    -89.0..=89.0,
                );
                slider(ui, "Zoom", &mut self.view.zoom, 0.2..=8.0);
                slider(ui, "Horizontal pan", &mut self.view.offset[0], -2.0..=2.0);
                slider(ui, "Vertical pan", &mut self.view.offset[1], -2.0..=2.0);
            });
        let light = chrome_icon("sun", "Lighting")
            .size(ControlSize::Sm)
            .show(ui);
        let _ = Menu::new(Word::plain("Lighting"))
            .opened_by(&light, Trigger::Click)
            .show(ui, |ui, _| {
                slider(
                    ui,
                    "Light azimuth",
                    &mut self.view.light_azimuth,
                    -180.0..=180.0,
                );
                slider(
                    ui,
                    "Light elevation",
                    &mut self.view.light_elevation,
                    -90.0..=90.0,
                );
                slider(
                    ui,
                    "Light intensity",
                    &mut self.view.light_strength,
                    0.0..=4.0,
                );
                if self.environment.is_some() {
                    slider(
                        ui,
                        "Environment rotation",
                        &mut self.view.environment_rotation,
                        -180.0..=180.0,
                    );
                    slider(
                        ui,
                        "Environment exposure",
                        &mut self.view.exposure,
                        -6.0..=6.0,
                    );
                    checkbox(ui, "Show environment", &mut self.view.show_environment);
                }
            });
        let opener = chrome_icon("image", "Environment")
            .size(ControlSize::Sm)
            .show(ui);
        let mut choice = None;
        let _ = Menu::new(Word::plain("Environment"))
            .id_salt("scene-environment-menu")
            .opened_by(&opener, Trigger::Click)
            .show(ui, |ui, _| {
                if MenuItem::new(Word::plain("Studio lighting"))
                    .check(self.environment.is_none())
                    .show(ui)
                    .ran
                {
                    choice = Some(None);
                }
                if self.environments.is_empty() {
                    Text::new(Word::plain(if self.in_library {
                        "Import an HDR or EXR panorama into this library to use it here."
                    } else {
                        "Open the model from a library containing an HDR or EXR panorama."
                    }))
                    .show(ui);
                }
                for entry in &self.environments {
                    if MenuItem::new(entry.display_name.clone())
                        .id_salt(entry.id)
                        .check(self.environment_path.as_ref() == Some(&entry.path))
                        .show(ui)
                        .ran
                    {
                        choice = Some(Some(entry.path.clone()));
                    }
                }
            });
        if let Some(path) = choice {
            self.pick_environment(path);
        }
    }
}

fn studio_palette(ui: &Ui) -> Studio {
    let env = Env::of(ui);
    let color = &env.tokens.color;
    let canvas = color.surface.canvas;
    let rgb = |value| {
        let [r, g, b, _] = over(value, canvas).0;
        [r, g, b]
    };
    let grid = if over(color.surface.canvas_pattern, canvas) == canvas {
        color.line.divider
    } else {
        color.surface.canvas_pattern
    };
    Studio {
        background: rgb(canvas),
        grid: rgb(grid),
        axis: rgb(color.text.muted),
    }
}

fn viewport_resolution(physical: Vec2, quality: Quality) -> [u32; 2] {
    let long = physical.x.max(physical.y).max(1.0);
    let target = match quality {
        Quality::Interactive => (long * 0.55).ceil().clamp(192.0, 480.0),
        Quality::Settled => long.ceil().clamp(240.0, 2048.0),
    };
    [physical.x, physical.y].map(|side| (side / long * target).ceil().max(1.0) as u32)
}

fn checkbox(ui: &mut Ui, label: &'static str, value: &mut bool) {
    Checkbox::new(Bind::bound(value))
        .label(Word::plain(label))
        .show(ui);
}

fn slider(ui: &mut Ui, label: &'static str, value: &mut f64, range: std::ops::RangeInclusive<f64>) {
    Slider::new(Bind::bound(value), range)
        .label(Word::plain(label))
        .show(ui);
}

fn wrap(angle: f64) -> f64 {
    (angle + 180.0).rem_euclid(360.0) - 180.0
}

fn error_text(error: ThumbError) -> String {
    match error {
        ThumbError::Failed(error) => error,
        ThumbError::Missing => String::from("Original unavailable"),
        _ => String::from("Preview unavailable for this format or variant"),
    }
}
