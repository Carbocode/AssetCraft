use std::sync::Arc;

use craft::egui::{Context, RawInput, Ui};
use craft::ui::fonts::{I18nScripts, UiFonts};
use craft::ui::runtime::{InstallSpec, env::SystemReader, frame::request_repaint_after, motion};
use craft::ui::shell::{
    app::{AppSpec, ShellApp, native_options},
    embed,
};
use eframe::egui_wgpu::{RenderState, WgpuSetup, wgpu};

pub(super) trait FrameShellApp: ShellApp {
    fn raw_input_hook(&mut self, ctx: &Context, raw_input: &mut RawInput) {
        let _ = (ctx, raw_input);
    }

    fn ui_with_frame(&mut self, ui: &mut Ui, frame: Option<&eframe::Frame>) {
        let _ = frame;
        self.ui(ui);
    }
}

struct Driver<A>(A);

impl<A: FrameShellApp> eframe::App for Driver<A> {
    fn raw_input_hook(&mut self, ctx: &Context, raw_input: &mut RawInput) {
        self.0.raw_input_hook(ctx, raw_input);
        embed::before_input(ctx, |output| {
            self.0.output(output);
            self.0.frame_input()
        });
    }

    fn logic(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.0.logic(ctx);
        let now = motion::now();
        if let Some(due) = self.0.tick(now) {
            request_repaint_after(ctx, due.saturating_duration_since(now).as_secs_f64());
        }
        embed::logic(ctx, || self.0.close_requested());
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        embed::before_ui(ui.ctx(), frame);
        self.0.ui_with_frame(ui, Some(frame));
    }
}

// Host the Craft shell using eframe's creation context so the 3D viewport can render
// on the same graphics device as the UI and share its output texture with egui.
pub(super) fn run<A: FrameShellApp + 'static>(
    spec: AppSpec,
    make: impl FnOnce(&Context, Option<&RenderState>) -> A + 'static,
) -> eframe::Result {
    let mut options = native_options(&spec);
    if let WgpuSetup::CreateNew(ref mut setup) = options.wgpu_options.wgpu_setup {
        let prev = Arc::clone(&setup.device_descriptor);
        setup.device_descriptor = Arc::new(move |adapter| {
            let mut desc = prev(adapter);
            let compression = wgpu::Features::TEXTURE_COMPRESSION_BC
                | wgpu::Features::TEXTURE_COMPRESSION_ETC2
                | wgpu::Features::TEXTURE_COMPRESSION_ASTC
                | wgpu::Features::TEXTURE_COMPRESSION_ASTC_HDR;
            desc.required_features |= adapter.features() & compression;
            desc
        });
    }
    let app_id = spec.app_id.clone();
    eframe::run_native(
        &app_id,
        options,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            let system = SystemReader::start(move || ctx.request_repaint());
            let mut install = InstallSpec::new(spec.shell_info, spec.window_system)
                .placement(spec.placement)
                .system(system)
                .app_id(spec.app_id);
            if let Some(decision) = spec.frame {
                install = install.frame(decision);
            }
            if spec.stories {
                install = install.stories();
            }
            embed::install(&cc.egui_ctx, install, &UiFonts::new(&I18nScripts))
                .map_err(|error| format!("the runtime could not be installed: {error}"))?;
            Ok(Box::new(Driver(make(
                &cc.egui_ctx,
                cc.wgpu_render_state.as_ref(),
            ))))
        }),
    )
}
