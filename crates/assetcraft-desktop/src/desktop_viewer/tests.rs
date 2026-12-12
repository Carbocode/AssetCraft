use super::*;
use assetcraft::{Added, Appearance, LibraryKind};
use craft::egui::{
    CentralPanel, Event, FullOutput, Modifiers, PointerButton, Pos2, RawInput, vec2,
};
use craft::image_codecs::{self, ChannelLayout, EncodeOptions, web::GifFrame};
use craft::ui::{runtime::InstallSpec, shell::embed};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

const COLORS: [[u8; 3]; 2] = [[255, 0, 0], [0, 0, 255]];

fn animated_gif() -> Vec<u8> {
    let frames = COLORS.map(|color| GifFrame {
        indices: vec![0; 4],
        palette: vec![color, [0; 3]],
        transparent: None,
        delay_cs: 10,
    });
    image_codecs::web::encode_gif_animated(2, 2, &frames, true).unwrap()
}

fn animated_webp() -> Vec<u8> {
    fn chunk(bytes: &mut Vec<u8>, name: &[u8; 4], data: &[u8]) {
        bytes.extend(name);
        bytes.extend((data.len() as u32).to_le_bytes());
        bytes.extend(data);
        if !data.len().is_multiple_of(2) {
            bytes.push(0);
        }
    }

    let mut webp = b"RIFF\0\0\0\0WEBP".to_vec();
    // Animation flag and a 2×2 canvas, then the background and loop count.
    chunk(&mut webp, b"VP8X", &[2, 0, 0, 0, 1, 0, 0, 1, 0, 0]);
    chunk(&mut webp, b"ANIM", &[0; 6]);
    for color in COLORS {
        let image = Image::from_u8(2, 2, ChannelLayout::Rgb, color.repeat(4)).unwrap();
        let still = image_codecs::encode(
            &image,
            image_codecs::Format::WebP,
            &EncodeOptions::default(),
        )
        .unwrap();
        // Full-canvas frame at the origin with a 100 ms delay and no blending.
        let mut frame = vec![0, 0, 0, 0, 0, 0, 1, 0, 0, 1, 0, 0, 100, 0, 0, 2];
        frame.extend(&still[12..]);
        chunk(&mut webp, b"ANMF", &frame);
    }
    let size = (webp.len() - 8) as u32;
    webp[4..8].copy_from_slice(&size.to_le_bytes());
    webp
}

fn animated_png() -> Vec<u8> {
    use std::io::Write;

    let payloads = COLORS.map(|[r, g, b]| {
        let scanline = [0, r, g, b, 255, r, g, b, 255];
        let mut output = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        output.write_all(&scanline.repeat(2)).unwrap();
        output.finish().unwrap()
    });
    let frames = payloads
        .each_ref()
        .map(|data| craft::image_codecs::apng::Frame {
            width: 2,
            height: 2,
            x: 0,
            y: 0,
            delay_num: 1,
            delay_den: 10,
            over: false,
            data,
        });
    craft::image_codecs::apng::encode(2, 2, 0, &frames, 4096).unwrap()
}

fn import_preview(kind: LibraryKind, source: &Path) -> (PathBuf, (Uuid, PathBuf)) {
    let folder = source.with_extension(format!(
        "{}-{kind:?}.assetcraft",
        source.extension().unwrap().to_string_lossy()
    ));
    std::fs::create_dir(&folder).unwrap();
    let path = folder.join("catalog.sqlite");
    block_on(async {
        let mut catalog =
            Catalog::create_with_kind(&path, "Preview fixtures", &Appearance::default(), kind)
                .await
                .unwrap();
        let added = catalog.add(&[source.to_owned()]).await.unwrap();
        let [Added::Imported(asset)] = added.as_slice() else {
            panic!("expected fixture import for {kind:?}");
        };
        catalog.close().await.unwrap();
        (asset.path.clone(), (asset.id, path))
    })
}

fn render(ctx: &craft::egui::Context, viewer: &mut Viewer, events: Vec<Event>) -> FullOutput {
    let mut output = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(860.0, 600.0))),
            events,
            ..Default::default()
        },
        |ui| {
            CentralPanel::default().show(ui, |ui| {
                viewer.body(ui, "Animation", false);
            });
        },
    );
    output.textures_delta.clear();
    output
}

fn control(output: &FullOutput, label: &str) -> Pos2 {
    let bounds = output
        .platform_output
        .accesskit_update
        .as_ref()
        .unwrap()
        .nodes
        .iter()
        .find_map(|(_, node)| {
            (node.label() == Some(label))
                .then(|| node.bounds())
                .flatten()
        })
        .unwrap_or_else(|| panic!("missing preview control {label}"));
    Pos2::new(
        ((bounds.x0 + bounds.x1) / 2.0) as f32,
        ((bounds.y0 + bounds.y1) / 2.0) as f32,
    )
}

#[test]
fn animated_previews_step_inside_the_player_panel() {
    let files = tempfile::tempdir().unwrap();
    let ctx = craft::egui::Context::default();
    let spec = InstallSpec::new(
        Default::default(),
        Arc::new(craft::window::system::NoWindows),
    );
    let fonts = craft::ui::fonts::UiFonts::new(&craft::ui::fonts::I18nScripts);
    embed::install(&ctx, spec, &fonts).unwrap();
    ctx.enable_accesskit();
    let mut desktop = crate::Desktop::new(&ctx);
    let viewer = &mut desktop.viewer;

    for (name, bytes) in [
        ("animation.gif", animated_gif()),
        ("animation.webp", animated_webp()),
        ("animation.png", animated_png()),
    ] {
        let source = files.path().join(name);
        std::fs::write(&source, &bytes).unwrap();
        let format = Format::detect(&source, &bytes);
        let linked = import_preview(LibraryKind::Linked, &source);
        let managed = import_preview(LibraryKind::Managed, &source);

        for (path, catalog) in [
            (source, None),
            (linked.0, Some(linked.1)),
            (managed.0, Some(managed.1)),
        ] {
            viewer.open(path, name, format, catalog);
            let deadline = Instant::now() + Duration::from_secs(5);
            while matches!(viewer.open.as_ref().unwrap().state, ImageState::Loading) {
                assert!(Instant::now() < deadline, "preview timed out for {name}");
                viewer.receive();
                std::thread::sleep(Duration::from_millis(1));
            }
            let ImageState::Ready(image) = &viewer.open.as_ref().unwrap().state else {
                panic!("could not decode {name}");
            };
            let first_pixel = image.current().pixels.pixels[0];
            let output = render(&ctx, viewer, vec![]);
            let step = control(&output, "Next frame");
            let timeline = control(&output, "Playback position");
            let canvas = viewer.open.as_ref().unwrap().camera.rect;
            assert!(canvas.is_positive());
            assert!(timeline.y > canvas.bottom());
            assert!(control(&output, "Play").y > timeline.y);
            assert!(control(&output, "Loop").y > timeline.y);
            assert!(step.y > timeline.y);
            assert!(
                output.shapes.iter().any(|shape| {
                    let craft::egui::Shape::Rect(panel) = &shape.shape else {
                        return false;
                    };
                    panel.stroke.width > 0.0
                        && panel.rect.contains_rect(canvas)
                        && panel.rect.contains(timeline)
                        && panel.rect.contains(step)
                }),
                "the animation and controls must share a bordered panel for {name}"
            );

            let event = |pressed| Event::PointerButton {
                pos: step,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            render(&ctx, viewer, vec![Event::PointerMoved(step), event(true)]);
            render(&ctx, viewer, vec![event(false)]);
            let ImageState::Ready(image) = &viewer.open.as_ref().unwrap().state else {
                panic!("could not decode {name}");
            };
            assert_ne!(image.current().pixels.pixels[0], first_pixel, "{name}");
        }
    }
}

#[test]
fn text_preview_copies_original_for_files_and_both_library_kinds() {
    use craft::egui::accesskit::Role;
    use craft::egui::{Key, OutputCommand};

    let files = tempfile::tempdir().unwrap();
    let ctx = craft::egui::Context::default();
    let spec = InstallSpec::new(
        Default::default(),
        Arc::new(craft::window::system::NoWindows),
    );
    let fonts = craft::ui::fonts::UiFonts::new(&craft::ui::fonts::I18nScripts);
    embed::install(&ctx, spec, &fonts).unwrap();
    ctx.enable_accesskit();
    let mut desktop = crate::Desktop::new(&ctx);
    let viewer = &mut desktop.viewer;

    for (name, text, label, role) in [
        ("notes.md", "# Città\n\nUna nota.\n", "Città", Role::Heading),
        (
            "notes.csv",
            "Title,City\n\"One, two\",Rome\n",
            "City",
            Role::ColumnHeader,
        ),
        (
            "notes.tsv",
            "Title\tCity\nOne\tRome\n",
            "City",
            Role::ColumnHeader,
        ),
    ] {
        let path = files.path().join(name);
        std::fs::write(&path, text).unwrap();
        let linked = import_preview(LibraryKind::Linked, &path);
        let managed = import_preview(LibraryKind::Managed, &path);
        for (path, catalog) in [
            (path, None),
            (linked.0, Some(linked.1)),
            (managed.0, Some(managed.1)),
        ] {
            viewer.open(path, name, Some(Format::Text), catalog);
            let deadline = Instant::now() + Duration::from_secs(5);
            while viewer.receive().is_none() {
                assert!(
                    Instant::now() < deadline,
                    "text preview timed out for {name}"
                );
                std::thread::sleep(Duration::from_millis(1));
            }
            let output = render(&ctx, viewer, vec![]);
            assert!(
                output
                    .platform_output
                    .accesskit_update
                    .as_ref()
                    .unwrap()
                    .nodes
                    .iter()
                    .any(|(_, node)| node.role() == role && node.label() == Some(label)),
                "the default preview must render {name}"
            );
            let click = |pos, pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            let source = control(&output, "Source");
            render(
                &ctx,
                viewer,
                vec![Event::PointerMoved(source), click(source, true)],
            );
            let output = render(&ctx, viewer, vec![click(source, false)]);
            let tree = output.platform_output.accesskit_update.as_ref().unwrap();
            assert!(
                tree.nodes
                    .iter()
                    .any(|(_, node)| node.label() == Some("Text preview") && node.is_read_only())
            );
            let editor = control(&output, "Text preview");
            render(
                &ctx,
                viewer,
                vec![Event::PointerMoved(editor), click(editor, true)],
            );
            render(&ctx, viewer, vec![click(editor, false)]);
            let output = render(
                &ctx,
                viewer,
                vec![
                    Event::Key {
                        key: Key::A,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: Modifiers::COMMAND,
                    },
                    Event::Copy,
                ],
            );
            assert!(
                output
                    .platform_output
                    .commands
                    .contains(&OutputCommand::CopyText(text.into())),
                "Source must copy the original {name}"
            );
        }
    }
}
