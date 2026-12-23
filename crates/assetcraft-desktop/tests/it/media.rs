use super::CATALOG;
use super::Fixture;
use super::PNG;
use super::desktop_audio;
use super::desktop_documents;
use super::desktop_extra;
use super::desktop_models;
use super::desktop_movie_audio;
use super::desktop_scene_render;
use super::desktop_sound;
use super::desktop_subtitles;
use super::desktop_textures;
use super::desktop_video;
use assetcraft::Catalog;
use assetcraft::Format;
use craft::image_codecs::{self, ChannelLayout, EncodeOptions, Image};
use futures_executor::block_on;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use std::path::PathBuf;

fn preview_pcm_for_test(
    path: &Path,
    format: Format,
    position: i64,
    offset: i64,
) -> Result<Vec<f32>, String> {
    let cancel = craft::host::queue::Cancel::new();
    let source = desktop_sound::PcmSource::open(path, format, position, offset, None, &cancel)?;
    let mut pcm = desktop_sound::ResampledPcm::new(source, 48_000, 2);
    let mut samples = Vec::new();
    while let Some(block) = pcm.next_block(&cancel)? {
        samples.extend(block);
    }
    Ok(samples)
}

#[test]
fn extended_assets_keep_previews_after_migrating_a_version_twelve_catalog() {
    use craft::host::queue::Cancel;

    let fixture = Fixture::new();
    fixture.create();
    fixture.write("existing.png", PNG);
    fixture.ok(&["add", CATALOG, "existing.png"]);
    block_on(fixture.execute_sql("ALTER TABLE library DROP COLUMN kind; DROP TABLE managed_bundle_cleanup; DROP TABLE library_format; DROP TABLE managed_asset_file; DROP TABLE managed_content; PRAGMA user_version = 12"));
    let palette = b"GIMP Palette\nName: Earth\n25 76 125 Ocean\n83 121 51 Land\n";
    let source = b"#usda 1.0\n( upAxis = \"Y\" )\ndef Mesh \"Panel\" {\n point3f[] points = [(0, 0, 0), (2, 0, 0), (0, 2, 0)]\n int[] faceVertexCounts = [3]\n int[] faceVertexIndices = [0, 1, 2]\n}\n";
    let animation = br#"{"v":"5.7.0","w":96,"h":64,"fr":24,"ip":0,"op":48,"layers":[]}"#;
    let mut ktx = b"\xabKTX 11\xbb\r\n\x1a\n".to_vec();
    for word in [
        0x04030201u32,
        0x1401,
        1,
        0x1907,
        0x8051,
        0x1907,
        2,
        1,
        0,
        0,
        1,
        1,
        0,
        8,
    ] {
        ktx.extend(word.to_le_bytes());
    }
    ktx.extend([240, 20, 18, 22, 230, 15, 0, 0]);
    let mut wav = Vec::new();
    let samples: Vec<_> = (0..8000)
        .flat_map(|index| (if index % 8 < 4 { 16000i16 } else { -16000i16 }).to_le_bytes())
        .collect();
    wav.extend(b"RIFF");
    wav.extend((samples.len() as u32 + 36).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    for field in [16u32, 0x0001_0001, 8000, 16000, 0x0010_0002] {
        wav.extend(field.to_le_bytes());
    }
    wav.extend(b"data");
    wav.extend((samples.len() as u32).to_le_bytes());
    wav.extend(samples);
    for (name, format, content) in [
        ("palette.data", Format::Gpl, palette.as_slice()),
        ("model.usda", Format::Usd, source),
        ("clip.json", Format::Lottie, animation),
        ("texture.ktx", Format::Ktx, &ktx),
        ("recording.wav", Format::Wav, &wav),
    ] {
        fixture.write(name, content);
        fixture.ok(&["add", CATALOG, name]);
        assert!(
            fixture
                .ok(&["find", CATALOG, name])
                .contains(&format!("\t{}\tavailable\t", format.as_str()))
        );
    }
    let cancel = Cancel::new();
    let palette = desktop_extra::render(Format::Gpl, palette, Default::default(), 96, &cancel);
    assert_eq!(&palette.image.unwrap().to_rgba8()[..4], &[25, 76, 125, 255]);
    let usd = desktop_models::render(
        &fixture.0.join("model.usda"),
        Format::Usd,
        source,
        96,
        &cancel,
    );
    assert!(usd.image.is_ok(), "{:?}", usd.properties);
    let animation =
        desktop_extra::render(Format::Lottie, animation, Default::default(), 96, &cancel);
    assert!(
        animation
            .properties
            .contains(&("Duration", "2.000 s".into()))
    );
    let texture = desktop_textures::render(&ktx, Format::Ktx).unwrap();
    assert_eq!(
        texture.image.unwrap().to_rgba8(),
        [240, 20, 18, 255, 22, 230, 15, 255]
    );
    let wav = desktop_audio::render(
        fs::File::open(fixture.0.join("recording.wav")).unwrap(),
        Format::Wav,
        96,
        &cancel,
    );
    assert!(wav.properties.contains(&("Duration", "1.000 s".into())));
    let waveform = wav.image.unwrap().to_rgba8();
    let waveform_pixels = waveform.as_chunks::<4>().0;
    assert_eq!(
        waveform_pixels[0],
        [0, 0, 0, 0],
        "audio waveform thumbnail background should be transparent for theme-aware tinting"
    );
    assert!(
        waveform_pixels.contains(&[255, 255, 255, 255]),
        "audio waveform thumbnail should render a white alpha mask"
    );
    assert!(
        waveform_pixels
            .iter()
            .all(|pixel| *pixel == [0, 0, 0, 0] || *pixel == [255, 255, 255, 255]),
        "audio waveform thumbnail should contain only transparent background and white mask pixels"
    );
    let pcm_16k = desktop_audio::decode_pcm_16k_mono(
        fs::File::open(fixture.0.join("recording.wav")).unwrap(),
        Format::Wav,
        assetcraft::GEMMA4_AUDIO_MAX_SAMPLES,
    )
    .unwrap();
    assert!(
        (15_800..=16_200).contains(&pcm_16k.len()),
        "expected ~16000 samples for 1s audio, got {}",
        pcm_16k.len()
    );
    assert!(pcm_16k.iter().all(|s| s.is_finite()));
    let peak = pcm_16k.iter().fold(0.0f32, |acc, &s| acc.max(s.abs()));
    assert!(
        peak > 0.1,
        "resampled 16 kHz PCM should preserve non-silent waveform energy, got peak={peak}"
    );
    assert!(
        fixture
            .ok(&["find", CATALOG, "existing.png"])
            .contains("\tpng\tavailable\t")
    );
}

#[test]
fn new_raster_formats_are_recognized_persisted_and_reopen_after_import() {
    let fixture = Fixture::new();
    fixture.create();
    let image = Image::from_u8(16, 8, ChannelLayout::Rgb, [30, 150, 220].repeat(16 * 8)).unwrap();
    let formats = [
        (Format::WebP, "webp.png"),
        (Format::Tiff, "tiff.data"),
        (Format::Bmp, "bmp.data"),
        (Format::Gif, "gif.data"),
        (Format::Ico, "ico.data"),
        (Format::Tga, "tga.TGA"),
        (Format::Qoi, "qoi.data"),
        (Format::Dds, "dds.data"),
        (Format::Pnm, "netpbm.data"),
        (Format::Sgi, "sgi.data"),
        (Format::SunRaster, "sun-raster.data"),
        (Format::Jxl, "jpeg-xl.data"),
    ];
    let mut arguments = vec!["add", CATALOG];
    for (format, name) in formats {
        let bytes =
            image_codecs::encode(&image, format.codec().unwrap(), &EncodeOptions::default())
                .unwrap();
        fixture.write(name, &bytes);
        arguments.push(name);
    }
    fixture.ok(&arguments);
    block_on(async {
        let mut catalog = Catalog::open(&fixture.0.join(CATALOG)).await.unwrap();
        let assets = catalog.find("").await.unwrap();
        assert_eq!(assets.len(), formats.len());
        for (format, name) in formats {
            let entry = assets
                .iter()
                .find(|asset| asset.display_name == name)
                .unwrap();
            assert_eq!(entry.format, format);
            let bytes = fs::read(&entry.path).unwrap();
            assert_eq!(
                entry.sha256_at_import,
                <[u8; 32]>::from(Sha256::digest(&bytes))
            );
            assert_eq!(
                image_codecs::decode_as(format.codec().unwrap(), &bytes)
                    .unwrap()
                    .dimensions(),
                image.dimensions()
            );
        }
        catalog.close().await.unwrap();
    });
}

#[test]
fn vector_previews_render_the_document_size_and_first_pdf_page() {
    use craft::browse::thumbs::ThumbError;
    use craft::host::queue::Cancel;
    use std::io::Write;

    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="192" height="128"><rect width="192" height="128" fill="red"/></svg>"#;
    let vector = desktop_documents::render(
        Format::Svg,
        svg.to_vec(),
        Default::default(),
        desktop_documents::VIEWER_EDGE,
        &Cancel::new(),
    );
    assert!(
        vector
            .properties
            .iter()
            .any(|(label, value)| *label == "Document size" && value.contains("192"))
    );
    let vector = vector.image.unwrap();
    let (width, height) = vector.dimensions();
    assert_eq!(width * 2, height * 3);
    assert!(
        vector
            .to_rgba8()
            .as_chunks::<4>()
            .0
            .iter()
            .all(|pixel| *pixel == [255, 0, 0, 255])
    );

    let mut pdf = b"%PDF-1.4\n".to_vec();
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 192 128] /Resources << >> /Contents 5 0 R >>"
            .to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 128 192] /Resources << >> >>".to_owned(),
        "<< /Length 25 >>\nstream\n1 0 0 rg 0 0 192 128 re f\nendstream".to_owned(),
    ];
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        writeln!(pdf, "{} 0 obj\n{}\nendobj", index + 1, object).unwrap();
    }
    let xref = pdf.len();
    writeln!(pdf, "xref\n0 6\n0000000000 65535 f ").unwrap();
    for offset in offsets {
        writeln!(pdf, "{offset:010} 00000 n ").unwrap();
    }
    writeln!(
        pdf,
        "trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF"
    )
    .unwrap();
    let page = desktop_documents::render(
        Format::Pdf,
        pdf,
        Default::default(),
        desktop_documents::VIEWER_EDGE,
        &Cancel::new(),
    );
    assert!(
        page.properties
            .iter()
            .any(|(label, value)| *label == "Pages" && value == "2")
    );
    let page = page.image.unwrap();
    let (width, height) = page.dimensions();
    assert!(width > height);
    let center = (width as usize * (height / 2) as usize + (width / 2) as usize) * 4;
    assert_eq!(&page.to_rgba8()[center..center + 4], &[255, 0, 0, 255]);

    let eps = desktop_documents::render(
        Format::Eps,
        b"%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 200 100\n".to_vec(),
        Default::default(),
        desktop_documents::VIEWER_EDGE,
        &Cancel::new(),
    );
    assert!(matches!(eps.image, Err(ThumbError::Unsupported)));
    assert!(
        eps.properties
            .iter()
            .any(|(label, _)| *label == "Bounding box")
    );
}

#[test]
fn video_preview_seeks_past_large_media_and_catalogues_the_container() {
    use craft::host::queue::Cancel;
    use craft::media::isobmff::{
        self, Brand, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions,
    };
    use craft::video::prores::{ChromaFormat, Encoder, Frame, Profile};
    use std::fs::File;
    use std::io::{Cursor, Seek, SeekFrom, Write};

    let fixture = Fixture::new();
    fixture.create();
    block_on(fixture.execute_sql("ALTER TABLE library DROP COLUMN kind; DROP TABLE managed_bundle_cleanup; DROP TABLE library_format; DROP TABLE managed_asset_file; DROP TABLE managed_content; PRAGMA user_version = 10"));
    let mut frame0 = Frame::new(64, 32, ChromaFormat::Yuv422, 10, false).unwrap();
    frame0.y.fill(320);
    frame0.cb.fill(428);
    frame0.cr.fill(820);
    let packet0 = Encoder::new(Profile::Standard, 64, 32)
        .encode(&frame0)
        .unwrap();
    let mut frame1 = Frame::new(64, 32, ChromaFormat::Yuv422, 10, false).unwrap();
    frame1.y.fill(520);
    frame1.cb.fill(300);
    frame1.cr.fill(350);
    let packet1 = Encoder::new(Profile::Standard, 64, 32)
        .encode(&frame1)
        .unwrap();
    let mut frame2 = Frame::new(64, 32, ChromaFormat::Yuv422, 10, false).unwrap();
    frame2.y.fill(400);
    frame2.cb.fill(780);
    frame2.cr.fill(400);
    let packet2 = Encoder::new(Profile::Standard, 64, 32)
        .encode(&frame2)
        .unwrap();
    let mut writer =
        Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov)).unwrap();
    let track = writer
        .add_track(TrackConfig::new(
            SampleEntry::prores(isobmff::FourCc(*b"apcn"), 64, 32),
            1000,
        ))
        .unwrap();
    for packet in [&packet0, &packet1, &packet2] {
        writer
            .write_sample(
                track,
                WriteSample {
                    data: packet,
                    duration: 1000,
                    composition_offset: 0,
                    is_sync: true,
                },
            )
            .unwrap();
    }
    let small = writer.finish().unwrap().into_inner();
    let movie = isobmff::open(small.as_slice()).unwrap();
    let media_end = movie.moov_offset as usize;
    let source = fixture.0.join("large-movie.data");
    let mut file = File::create(&source).unwrap();
    file.write_all(&small[..media_end]).unwrap();
    let padding = 72 * 1024 * 1024u32;
    file.write_all(&padding.to_be_bytes()).unwrap();
    file.write_all(b"free").unwrap();
    file.seek(SeekFrom::Current(i64::from(padding) - 8))
        .unwrap();
    file.write_all(&small[media_end..]).unwrap();
    drop(file);
    assert!(fs::metadata(&source).unwrap().len() > 64 << 20);
    fixture.ok(&["add", CATALOG, "large-movie.data"]);
    assert!(
        fixture
            .ok(&["find", CATALOG, "large-movie"])
            .contains("\tmov\tavailable\t")
    );

    let preview = desktop_video::render(
        File::open(&source).unwrap(),
        Format::Mov,
        32,
        &Cancel::new(),
    );
    assert!(
        preview
            .properties
            .iter()
            .any(|(key, value)| *key == "Video codec" && value == "ProRes")
    );
    assert!(
        preview
            .properties
            .iter()
            .any(|(key, value)| *key == "Duration" && value == "0:00:03.000")
    );
    let image = preview.image.unwrap();
    assert_eq!(image.dimensions(), (32, 16));
    let pixels = image.to_rgba8();
    assert!(pixels[0] > pixels[1] && pixels[0] > pixels[2]);

    let keyframes = desktop_video::sample_keyframes(
        File::open(&source).unwrap(),
        Format::Mov,
        32,
        3,
        &Cancel::new(),
    );
    assert_eq!(keyframes.len(), 3);
    assert_eq!(keyframes[0].0, "t=0:00");
    assert_eq!(keyframes[1].0, "t=0:01");
    assert_eq!(keyframes[2].0, "t=0:02");
    for (_, kf) in &keyframes {
        assert_eq!(kf.dimensions(), (32, 16));
    }
}

#[test]
fn model_and_drawing_previews_survive_a_version_eleven_catalog_upgrade() {
    use craft::host::queue::Cancel;
    use craft::mesh::{self, Limits};

    let fixture = Fixture::new();
    fixture.create();
    fixture.write("original.png", PNG);
    fixture.ok(&["add", CATALOG, "original.png"]);
    block_on(fixture.execute_sql("ALTER TABLE library DROP COLUMN kind; DROP TABLE managed_bundle_cleanup; DROP TABLE library_format; DROP TABLE managed_asset_file; DROP TABLE managed_content; PRAGMA user_version = 11"));

    let obj = b"v 0 0 0\nv 2 0 0\nv 0 3 0\nf 1 2 3\n";
    let limits = Limits::default();
    let scene = mesh::obj::read(obj, &limits, &mut mesh::no_external).unwrap();
    let glb = mesh::gltf::write_glb(&scene, &limits).unwrap();
    let stl = mesh::stl::write_binary(&scene, "Original triangle", &limits).unwrap();
    let ply = b"ply\nformat ascii 1.0\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nend_header\n0 0 0\n1 0 0\n0 1 0\n";
    let dxf = b"0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1032\n0\nENDSEC\n0\nSECTION\n2\nENTITIES\n0\nLINE\n100\nAcDbEntity\n8\n0\n100\nAcDbLine\n10\n0\n20\n0\n11\n20\n21\n15\n0\nENDSEC\n0\nEOF\n";
    craft::dwg::worker::use_worker(
        PathBuf::from(env!("CARGO_BIN_EXE_assetcraft-desktop")),
        vec![craft::dwg::WORKER_ARG.into()],
    );
    let dwg = craft::dwg::encode_as(dxf, "AC1032").unwrap();
    for (name, format, contents, property) in [
        ("wave.obj", Format::Obj, obj.as_slice(), ("Triangles", "1")),
        ("scene.data", Format::Glb, &glb, ("Triangles", "1")),
        ("print.stl", Format::Stl, &stl, ("Triangles", "1")),
        ("points.data", Format::Ply, ply, ("Vertices", "3")),
        ("plan.data", Format::Dxf, dxf, ("Drawable paths", "1")),
        ("plan.dwg", Format::Dwg, &dwg, ("DWG version", "AC1032")),
    ] {
        fixture.write(name, contents);
        fixture.ok(&["add", CATALOG, name]);
        let listed = fixture.ok(&["find", CATALOG, name]);
        assert!(listed.contains(&format!("\t{}\tavailable\t", format.as_str())));
        let preview =
            desktop_models::render(&fixture.0.join(name), format, contents, 112, &Cancel::new());
        assert!(
            preview
                .properties
                .iter()
                .any(|(key, value)| (*key, value.as_str()) == property),
            "{name}: {:?}",
            preview.properties
        );
        let image = preview
            .image
            .unwrap_or_else(|error| panic!("{name}: {error:?}"));
        let pixels = image.to_rgba8();
        if format.is_model() {
            assert_eq!(&pixels[..4], &[0; 4], "{name}");
            assert!(
                pixels
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|pixel| pixel[3] == 255),
                "{name}"
            );
        }
        assert!(
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel != &pixels[..4]),
            "{name}"
        );
    }
    assert!(
        fixture
            .ok(&["find", CATALOG, "original.png"])
            .contains("\tpng\tavailable\t")
    );
}

#[test]
fn gltf_preview_loads_only_local_geometry_buffers() {
    use craft::host::queue::Cancel;

    let fixture = Fixture::new();
    fixture.create();
    fs::create_dir(fixture.0.join("models")).unwrap();
    let vertices: Vec<_> = [0.0f32, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 3.0, 0.0]
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .collect();
    fixture.write("models/geometry.bin", &vertices);
    fixture.write("outside.bin", &vertices);
    let gltf = r#"{"asset":{"version":"2.0"},"buffers":[{"uri":"geometry.bin","byteLength":36}],
        "bufferViews":[{"buffer":0,"byteLength":36}],
        "accessors":[{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"}],
        "meshes":[{"primitives":[{"attributes":{"POSITION":0}}]}],
        "nodes":[{"mesh":0}],"scenes":[{"nodes":[0]}],"scene":0}"#;
    let path = "models/local.gltf";
    fixture.write(path, gltf.as_bytes());
    fixture.ok(&["add", CATALOG, path]);
    assert!(
        fixture
            .ok(&["find", CATALOG, "local.gltf"])
            .contains("\tgltf\tavailable\t")
    );
    let path = fixture.0.join(path);
    let render = |text: &str| {
        desktop_models::render(&path, Format::Gltf, text.as_bytes(), 96, &Cancel::new())
    };
    assert!(render(gltf).image.is_ok());
    let blocked = render(&gltf.replace("geometry.bin", "../outside.bin"));
    assert!(blocked.image.is_err());
    assert!(blocked.properties.iter().any(|(key, _)| *key == "Preview"));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("../outside.bin", fixture.0.join("models/link.bin")).unwrap();
        assert!(
            render(&gltf.replace("geometry.bin", "link.bin"))
                .image
                .is_err()
        );
    }
}

#[test]
fn video_playback_keeps_presentation_order_after_seeking_backwards() {
    use craft::host::queue::Cancel;
    use craft::media::isobmff::{
        Brand, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions,
    };
    use craft::video::prores::{ChromaFormat, Encoder, Frame, Profile};
    use desktop_video::stream::{FrameUpdate, Quality};
    use std::io::Cursor;

    let fixture = Fixture::new();
    let width = 1600;
    let mut encoder = Encoder::new(Profile::Standard, width, 32);
    let mut frame = Frame::new(width, 32, ChromaFormat::Yuv422, 10, false).unwrap();
    frame.cb.fill(512);
    frame.cr.fill(512);
    let mut movie =
        Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov)).unwrap();
    let track = movie
        .add_track(TrackConfig::new(
            SampleEntry::prores(craft::media::isobmff::FourCc(*b"apcn"), width as u16, 32),
            1000,
        ))
        .unwrap();
    for (luminance, duration, offset) in [(200, 40, 0), (800, 80, 80), (460, 30, -80)] {
        frame.y.fill(luminance);
        movie
            .write_sample(
                track,
                WriteSample {
                    data: &encoder.encode(&frame).unwrap(),
                    duration,
                    composition_offset: offset,
                    is_sync: true,
                },
            )
            .unwrap();
    }
    fixture.write("timed.mov", &movie.finish().unwrap().into_inner());
    let cancel = Cancel::new();
    let mut stream =
        desktop_video::stream::Video::open(&fixture.0.join("timed.mov"), Format::Mov, &cancel)
            .unwrap();
    let marks = stream.timeline();
    assert_eq!(&*marks, &[0, 40_000_000, 120_000_000]);
    assert!(stream.duration() > marks[2]);
    assert!(stream.audio_tracks().is_empty());
    let ready = |update| match update {
        FrameUpdate::Ready(Some(image)) => image,
        _ => panic!("expected a newly decoded frame"),
    };
    let opening = ready(
        stream
            .frame(0, true, Quality::Still, &cancel, desktop_video::poster)
            .unwrap(),
    );
    let middle = ready(
        stream
            .frame(
                42_000_000,
                false,
                Quality::Playback(1440),
                &cancel,
                desktop_video::poster,
            )
            .unwrap(),
    );
    let last = ready(
        stream
            .frame(
                121_000_000,
                false,
                Quality::Playback(1440),
                &cancel,
                desktop_video::poster,
            )
            .unwrap(),
    );
    assert!(opening.dimensions().0 > last.dimensions().0);
    let paused = ready(
        stream
            .frame(
                121_000_000,
                false,
                Quality::Still,
                &cancel,
                desktop_video::poster,
            )
            .unwrap(),
    );
    assert_eq!(paused.dimensions(), opening.dimensions());
    assert!(opening.to_rgba8()[0] < middle.to_rgba8()[0]);
    assert!(middle.to_rgba8()[0] < last.to_rgba8()[0]);
    let returned = ready(
        stream
            .frame(
                30_000_000,
                true,
                Quality::Still,
                &cancel,
                desktop_video::poster,
            )
            .unwrap(),
    );
    assert_eq!(returned.to_rgba8(), opening.to_rgba8());
    let target = marks[1];
    let FrameUpdate::Ready(Some(display)) =
        stream.playback_picture(target, true, 321, &cancel).unwrap()
    else {
        panic!("no display frame");
    };
    assert_eq!(display.timestamp(-1), target);
    let reference = ready(
        stream
            .frame(
                target,
                true,
                Quality::Playback(321),
                &cancel,
                desktop_video::poster,
            )
            .unwrap(),
    );
    // The converter may still own this picture while the decoder advances.
    let later = stream
        .playback_picture(marks[2], false, 321, &cancel)
        .unwrap();
    assert!(matches!(later, FrameUpdate::Ready(Some(_))));
    let display = display.pixels().unwrap();
    assert_eq!(display.size[0], 321);
    assert_eq!(display.size[1], reference.dimensions().1 as usize);
    let reference_rgba = reference.to_rgba8();
    for (pixel, expected) in display.pixels.iter().zip(reference_rgba.as_chunks::<4>().0) {
        assert!(
            pixel
                .to_array()
                .iter()
                .zip(expected)
                .all(|(a, b)| a.abs_diff(*b) <= 1)
        );
    }
}

#[test]
fn eight_bit_player_texture_preserves_chroma_range_and_odd_dimensions() {
    use craft::video::frame::{ColorFamily, Plane, Samples, Subsampling, VideoFrame};

    let plane = |w, h, stride, bytes| Plane::new(w, h, stride, 8, Samples::U8(bytes)).unwrap();
    let mut frame = VideoFrame::new(
        5,
        3,
        ColorFamily::YCbCr,
        Subsampling::S420,
        vec![
            plane(
                5,
                3,
                6,
                vec![
                    5, 23, 45, 70, 90, 0, 115, 140, 155, 175, 195, 0, 210, 221, 229, 240, 253, 0,
                ],
            ),
            plane(3, 2, 4, vec![16, 55, 128, 0, 202, 234, 73, 0]),
            plane(3, 2, 4, vec![215, 15, 140, 0, 49, 189, 121, 0]),
        ],
        None,
    )
    .unwrap();
    for full_range in [false, true] {
        frame.color.full_range = full_range;
        for matrix in [1, 5, 9] {
            frame.color.matrix = matrix;
            let texture = desktop_video::player_pixels(&frame, 0, 4).unwrap();
            let reference = desktop_video::poster(&frame, 0, 4).unwrap();
            assert_eq!(texture.size, [4, 2]);
            for (pixel, expected) in texture
                .pixels
                .iter()
                .zip(reference.data().as_chunks::<4>().0)
            {
                assert!(
                    pixel
                        .to_array()
                        .iter()
                        .zip(expected)
                        .all(|(a, b)| a.abs_diff(*b) <= 1)
                );
            }
        }
    }
}

#[test]
fn cineon_preview_accepts_tight_eight_bit_rgb() {
    use craft::image_codecs::Limits;

    let mut bytes = vec![0; 1024];
    bytes[..4].copy_from_slice(&0x802a_5fd7u32.to_be_bytes());
    bytes[4..8].copy_from_slice(&1024u32.to_be_bytes());
    bytes[193] = 3;
    bytes[681] = 5;
    for channel in 0..3 {
        let at = channel * 28;
        bytes[198 + at] = 8;
        bytes[200 + at..204 + at].copy_from_slice(&2u32.to_be_bytes());
        bytes[204 + at..208 + at].copy_from_slice(&1u32.to_be_bytes());
    }
    bytes.extend([255, 0, 0, 0, 128, 64]);
    let image = desktop_documents::cineon_8bit(&bytes, Limits::default())
        .unwrap()
        .unwrap();
    assert_eq!(image.dimensions(), (2, 1));
    assert_eq!(image.to_rgba8(), [255, 0, 0, 255, 0, 128, 64, 255]);
    bytes.pop();
    assert!(desktop_documents::cineon_8bit(&bytes, Limits::default()).is_none());
}

#[test]
fn lottie_poster_renders_vector_shapes_on_the_animation_canvas() {
    use craft::host::queue::Cancel;
    use craft::image_codecs::Limits;

    let bytes = br#"{
        "v":"5.7.4","w":80,"h":40,"fr":30,"ip":0,"op":60,
        "layers":[{"ty":4,"ip":0,"op":60,"ks":{"p":{"a":1,"k":[{"t":0,"s":[40,20,0]}]}},
            "shapes":[{"ty":"el","s":{"a":0,"k":[20,20]}},
                      {"ty":"fl","c":{"a":0,"k":[0,1,0,1]}}]}]
    }"#;
    let preview =
        desktop_extra::render(Format::Lottie, bytes, Limits::default(), 80, &Cancel::new());
    let image = preview.image.unwrap();
    assert_eq!(image.dimensions(), (80, 40));
    let pixels = image.to_rgba8();
    assert_eq!(&pixels[..4], &[0, 0, 0, 0]);
    let center = (20 * 80 + 40) * 4;
    assert_eq!(&pixels[center..center + 4], &[0, 255, 0, 255]);
}

#[test]
fn lottie_parent_fill_preserves_child_group_opacity() {
    use craft::host::queue::Cancel;
    use craft::image_codecs::Limits;

    let bytes = br#"{
        "v":"5.7.4","w":80,"h":40,"fr":30,"ip":0,"op":60,
        "layers":[{"ty":4,"ip":0,"op":60,"shapes":[
            {"ty":"rc","p":{"k":[10,20]},"s":{"k":[8,8]}},
            {"ty":"gr","it":[
                {"ty":"rc","p":{"k":[30,20]},"s":{"k":[8,8]}},
                {"ty":"tr","o":{"k":0}}
            ]},
            {"ty":"gr","it":[
                {"ty":"rc","p":{"k":[50,20]},"s":{"k":[8,8]}},
                {"ty":"rc","p":{"k":[50,20]},"s":{"k":[8,8]}},
                {"ty":"tr","o":{"k":50}}
            ]},
            {"ty":"gr","it":[
                {"ty":"rc","p":{"k":[54,20]},"s":{"k":[8,8]}},
                {"ty":"tr","o":{"k":50}}
            ]},
            {"ty":"gr","it":[
                {"ty":"rc","p":{"k":[66,20]},"s":{"k":[8,8]}},
                {"ty":"gr","it":[
                    {"ty":"rc","p":{"k":[70,20]},"s":{"k":[8,8]}},
                    {"ty":"tr","o":{"k":50}}
                ]},
                {"ty":"tr","o":{"k":50}}
            ]},
            {"ty":"fl","c":{"k":[0,1,0,1]}}
        ]}]
    }"#;
    let preview =
        desktop_extra::render(Format::Lottie, bytes, Limits::default(), 80, &Cancel::new());
    let pixels = preview.image.unwrap().to_rgba8();
    assert_eq!(pixels[(20 * 80 + 10) * 4 + 3], 255);
    assert_eq!(pixels[(20 * 80 + 30) * 4 + 3], 0);
    assert_eq!(pixels[(20 * 80 + 48) * 4 + 3], 128);
    assert_eq!(pixels[(20 * 80 + 52) * 4 + 3], 192);
    assert_eq!(pixels[(20 * 80 + 56) * 4 + 3], 128);
    assert_eq!(pixels[(20 * 80 + 64) * 4 + 3], 128);
    assert_eq!(pixels[(20 * 80 + 68) * 4 + 3], 128);
    assert_eq!(pixels[(20 * 80 + 72) * 4 + 3], 64);
}

#[test]
fn epsi_unicode_whitespace_obeys_the_pixel_limit() {
    use craft::host::queue::Cancel;
    use craft::image_codecs::Limits;

    let bytes = "%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 8 2\n%%BeginPreview: 8\u{a0}2 1 2\n% ff\n% 00\n%%EndPreview\n%%EOF";
    let decode = |max_pixels| {
        desktop_documents::render(
            Format::Eps,
            bytes.as_bytes().to_vec(),
            Limits {
                max_pixels,
                ..Limits::default()
            },
            64,
            &Cancel::new(),
        )
        .image
    };
    assert!(matches!(
        decode(15),
        Err(craft::browse::thumbs::ThumbError::Failed(message)) if message.contains("pixel limit")
    ));
    assert_eq!(decode(16).unwrap().dimensions(), (8, 2));
}

#[test]
fn eps_preview_reads_image_magick_rgb_without_interpreting_postscript() {
    use craft::host::queue::Cancel;
    use craft::image_codecs::Limits;

    let bytes = b"%!PS-Adobe-3.0 EPSF-3.0\n%%Creator: (ImageMagick)\n%%BoundingBox: 0 0 2 1\nuserdict begin\nDisplayImage\n0 0\n2 1\n12\n2 1\n0\n0\nFF0000008000\n\nend\n%%EOF";
    let preview = desktop_documents::render(
        Format::Eps,
        bytes.to_vec(),
        Limits::default(),
        64,
        &Cancel::new(),
    );
    let image = preview.image.unwrap();
    assert_eq!(image.dimensions(), (2, 1));
    assert_eq!(image.to_rgba8(), [255, 0, 0, 255, 0, 128, 0, 255]);
}

#[test]
fn orbit_reprojects_geometry_and_environment_lights_the_scene() {
    use craft::host::queue::Cancel;
    use desktop_scene_render::{Environment, Orbit, Quality, Scene, Studio};

    let fixture = Fixture::new();
    fixture.write(
        "model.obj",
        b"v 0 0 0\nv 2 0 0\nv 0 3 0\nv 0 0 1\nf 1 2 3\nf 1 4 2\nf 2 4 3\nf 1 3 4\n",
    );
    let cancel = Cancel::new();
    let scene = Scene::open(&fixture.0.join("model.obj"), Format::Obj, &cancel).unwrap();
    let view = Orbit {
        grid: false,
        show_environment: false,
        ..Default::default()
    };
    let first = scene
        .render(view, None, [96; 2], Quality::Settled, &cancel)
        .unwrap()
        .to_rgba8();
    let orbit = scene
        .render(
            Orbit {
                azimuth: 135.0,
                ..view
            },
            None,
            [96; 2],
            Quality::Settled,
            &cancel,
        )
        .unwrap()
        .to_rgba8();
    assert_ne!(first, orbit);

    // With the same shorter side, widening the viewport adds room around the
    // model without changing its scale or projection in the overlapping area.
    let wide = scene
        .render(view, None, [192, 96], Quality::Settled, &cancel)
        .unwrap();
    assert_eq!(wide.dimensions(), (192, 96));
    let wide_pixels = wide.to_rgba8();
    let center_rows: Vec<_> = wide_pixels
        .as_chunks::<{ 192 * 4 }>()
        .0
        .iter()
        .flat_map(|row| row[48 * 4..144 * 4].iter().copied())
        .collect();
    assert_eq!(center_rows, first);

    let front = Orbit {
        azimuth: 0.0,
        elevation: 0.0,
        ..view
    };
    let [x, y, z] = front.projected_axes();
    assert!(x[0] > 0.0 && y[1] < 0.0 && z[2] > 0.0);
    let larger = scene
        .render(view, None, [1024; 2], Quality::Settled, &cancel)
        .unwrap();
    assert!(larger.dimensions().0 > 640);
    assert!(
        larger
            .to_rgba8()
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| *pixel != [242, 246, 250, 255])
    );

    let data: Vec<_> = (0..32 * 16)
        .flat_map(|i| {
            if i % 32 < 12 {
                [8.0f32, 0.3, 0.15]
            } else {
                [0.08, 0.3, 1.5]
            }
        })
        .collect();
    let environment = Image::from_normalized(
        32,
        16,
        ChannelLayout::Rgb,
        image_codecs::SampleType::F32,
        &data,
    )
    .unwrap();
    fixture.write(
        "environment.hdr",
        &image_codecs::encode(&environment, image_codecs::Format::Hdr, &Default::default())
            .unwrap(),
    );
    let environment = Environment::open(&fixture.0.join("environment.hdr"), &cancel).unwrap();
    let lit = scene
        .render(view, Some(&environment), [96; 2], Quality::Settled, &cancel)
        .unwrap()
        .to_rgba8();
    let rotated = scene
        .render(
            Orbit {
                environment_rotation: 90.0,
                ..view
            },
            Some(&environment),
            [96; 2],
            Quality::Settled,
            &cancel,
        )
        .unwrap()
        .to_rgba8();
    assert_ne!(lit, first);
    assert_ne!(lit, rotated);

    let dark = Orbit {
        grid: true,
        studio: Studio {
            background: [22, 24, 28],
            grid: [53, 56, 61],
            axis: [105, 110, 119],
        },
        ..view
    };
    let image = scene
        .render(dark, Some(&environment), [96; 2], Quality::Settled, &cancel)
        .unwrap()
        .to_rgba8();
    assert_eq!(&image[..4], &[22, 24, 28, 255]);
    assert!(image.as_chunks::<4>().0.contains(&[53, 56, 61, 255]));
    let panorama = scene
        .render(
            Orbit {
                show_environment: true,
                ..dark
            },
            Some(&environment),
            [96; 2],
            Quality::Settled,
            &cancel,
        )
        .unwrap()
        .to_rgba8();
    assert_ne!(&panorama[..4], &image[..4]);
}

#[test]
fn perspective_scales_geometry_by_depth() {
    use craft::host::queue::Cancel;
    use desktop_scene_render::{Orbit, Projection, Quality, Scene};

    let fixture = Fixture::new();
    fixture.write(
        "depth.obj",
        b"v -2 -1 2\nv -1 -1 2\nv -1.5 1 2\nv 1 -1 -2\nv 2 -1 -2\nv 1.5 1 -2\nf 1 2 3\nf 4 5 6\n",
    );
    let cancel = Cancel::new();
    let scene = Scene::open(&fixture.0.join("depth.obj"), Format::Obj, &cancel).unwrap();
    let orthographic = Orbit {
        projection: Projection::Orthographic,
        azimuth: 0.0,
        elevation: 0.0,
        grid: false,
        ..Orbit::default()
    };
    let perspective = Orbit {
        azimuth: orthographic.azimuth,
        elevation: orthographic.elevation,
        grid: false,
        ..Orbit::default()
    };
    const EDGE: u32 = 256;
    let projected_areas = |view| {
        let rgba = scene
            .render(view, None, [EDGE; 2], Quality::Settled, &cancel)
            .unwrap()
            .to_rgba8();
        let mut areas = [0usize; 2];
        for (i, pixel) in rgba.as_chunks::<4>().0.iter().enumerate() {
            if *pixel != [242, 246, 250, 255] {
                let x = i % EDGE as usize;
                areas[usize::from(x >= EDGE as usize / 2)] += 1;
            }
        }
        areas
    };
    let [near, far] = projected_areas(orthographic);
    assert!(far > 0 && near.abs_diff(far) <= 1, "{near} vs {far}");
    let [near, far] = projected_areas(perspective);
    assert!(far > 0 && near * 2 > far * 3, "{near} vs {far}");
    let quick = scene
        .render(perspective, None, [96; 2], Quality::Interactive, &cancel)
        .unwrap()
        .to_rgba8();
    let settled = scene
        .render(perspective, None, [96; 2], Quality::Settled, &cancel)
        .unwrap()
        .to_rgba8();
    let colors: std::collections::HashSet<_> = quick.as_chunks::<4>().0.iter().collect();
    assert!(
        settled
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| !colors.contains(pixel))
    );
}

#[test]
fn high_rate_audio_resamples_across_blocks_on_an_eight_channel_output() {
    use craft::host::queue::Cancel;

    let fixture = Fixture::new();
    let rate = 192_000u32;
    let frames = 24_000u32;
    let bytes = frames * 2;
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&[1, 0, 1, 0]);
    wav.extend_from_slice(&rate.to_le_bytes());
    wav.extend_from_slice(&(rate * 2).to_le_bytes());
    wav.extend_from_slice(&[2, 0, 16, 0]);
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&bytes.to_le_bytes());
    wav.extend_from_slice(&8192i16.to_le_bytes().repeat(frames as usize));
    fixture.write("high-rate.wav", &wav);

    let cancel = Cancel::new();
    let source = desktop_sound::PcmSource::open(
        &fixture.0.join("high-rate.wav"),
        Format::Wav,
        0,
        0,
        None,
        &cancel,
    )
    .unwrap();
    let mut pcm = desktop_sound::ResampledPcm::new(source, 48_000, 8);
    let mut rendered = 0usize;
    while let Some(block) = pcm.next_block(&cancel).unwrap() {
        let (output, remainder) = block.as_chunks::<8>();
        assert!(remainder.is_empty());
        for frame in output {
            assert_eq!(frame[0], frame[1]);
            assert!(frame[2..].iter().all(|sample| *sample == 0.0));
            if rendered > 1024 && rendered < 5900 {
                assert!((frame[0] - 0.25).abs() < 0.002);
            }
            rendered += 1;
        }
    }
    assert!(rendered.abs_diff(6000usize) <= 1);
}

#[test]
fn large_movie_keeps_its_audio_edit_and_can_seek_to_pcm() {
    use craft::host::queue::Cancel;
    use craft::media::isobmff::{
        Brand, Edit, FourCc, Mp4Writer, PcmConfig, SampleEntry, TrackConfig, WriteSample,
        WriterOptions,
    };
    use craft::video::prores::{ChromaFormat, Encoder, Frame, Profile};

    let fixture = Fixture::new();
    let path = fixture.0.join("delayed.mov");
    let mut movie = Mp4Writer::new(
        std::io::Cursor::new(Vec::new()),
        WriterOptions::new(Brand::Mov),
    )
    .unwrap();
    let video = movie
        .add_track(TrackConfig::new(
            SampleEntry::prores(FourCc(*b"apcn"), 32, 32),
            1000,
        ))
        .unwrap();
    let mut sound = TrackConfig::new(
        SampleEntry::pcm(PcmConfig {
            bits: 16,
            float: false,
            big_endian: false,
            signed: true,
            channels: 1,
            sample_rate: 8000.0,
        }),
        8000,
    );
    sound.edits = vec![
        Edit {
            segment_duration: 2000,
            media_time: -1,
            media_rate: 0x0001_0000,
        },
        Edit {
            segment_duration: 2000,
            media_time: 0,
            media_rate: 0x0001_0000,
        },
    ];
    let audio = movie.add_track(sound).unwrap();
    let frame = Frame::new(32, 32, ChromaFormat::Yuv422, 10, false).unwrap();
    let mut encoder = Encoder::new(Profile::Standard, 32, 32);
    movie
        .write_sample(
            video,
            WriteSample {
                data: &encoder.encode(&frame).unwrap(),
                duration: 4000,
                composition_offset: 0,
                is_sync: true,
            },
        )
        .unwrap();
    for sample in [8192i16, 16384i16] {
        let pcm = sample.to_le_bytes().repeat(8000);
        movie
            .write_sample(
                audio,
                WriteSample {
                    data: &pcm,
                    duration: 8000,
                    composition_offset: 0,
                    is_sync: true,
                },
            )
            .unwrap();
    }
    let mut bytes = movie.finish().unwrap().into_inner();
    let padding = 130u32 << 20;
    bytes.extend_from_slice(&padding.to_be_bytes());
    bytes.extend_from_slice(b"free");
    fixture.write("delayed.mov", &bytes);
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    file.set_len(bytes.len() as u64 + u64::from(padding) - 8)
        .unwrap();
    drop(file);

    let cancel = Cancel::new();
    let video = desktop_video::stream::Video::open(&path, Format::Mov, &cancel).unwrap();
    assert_eq!(
        video.audio_tracks().first().map(|track| track.offset_ns),
        Some(2_000_000_000)
    );
    assert_eq!(
        desktop_sound::duration(&path, Format::Mov, &cancel).unwrap(),
        2_000_000_000
    );
    let samples = preview_pcm_for_test(&path, Format::Mov, 1_500_000_000, 2_000_000_000).unwrap();
    // The movie starts with a half-second of silence. Its 8 kHz mono track is
    // rendered at 48 kHz stereo without losing the audio offset.
    assert!(samples[..48_000].iter().all(|sample| sample.abs() < 0.0001));
    assert!(
        samples[50_000..90_000]
            .iter()
            .all(|sample| (*sample - 0.25).abs() < 0.001)
    );
    assert!(
        samples[146_000..186_000]
            .iter()
            .all(|sample| (*sample - 0.5).abs() < 0.001)
    );
    let (frames, remainder) = samples.as_chunks::<2>();
    assert!(remainder.is_empty());
    assert!(frames.iter().all(|frame| frame[0] == frame[1]));
    assert!(samples.len().abs_diff(240_000) <= 16);
    let seeked = preview_pcm_for_test(&path, Format::Mov, 3_000_000_000, 2_000_000_000).unwrap();
    assert!(seeked.len().abs_diff(96_000) <= 16);
    assert!((seeked[2048] - 0.5).abs() < 0.001);
    let file = assetcraft::local_file::open_read(&path).unwrap();
    let mut audio =
        desktop_movie_audio::MovieAudio::open_track(file, Format::Mov, None, &cancel).unwrap();
    assert_eq!(audio.info(), (8000, 1, Some(16000)));
    audio.seek(8000);
    let mut values = Vec::new();
    assert!(audio.read(&mut |sample| values.push(sample)).unwrap());
    assert!(!values.is_empty());
    assert!(values.iter().all(|sample| (*sample - 0.5).abs() < 0.001));
}

#[test]
fn video_seek_resumes_after_exhausting_its_packet_budget() {
    use craft::host::queue::Cancel;
    use craft::media::isobmff::{
        Brand, FourCc, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions,
    };
    use craft::video::prores::{ChromaFormat, Encoder, Frame, Profile};
    use desktop_video::stream::{FrameUpdate, Quality, Video};

    let fixture = Fixture::new();
    let mut movie = Mp4Writer::new(
        std::io::Cursor::new(Vec::new()),
        WriterOptions::new(Brand::Mov),
    )
    .unwrap();
    let track = movie
        .add_track(TrackConfig::new(
            SampleEntry::prores(FourCc(*b"apcn"), 32, 32),
            1000,
        ))
        .unwrap();
    let mut frame = Frame::new(32, 32, ChromaFormat::Yuv422, 10, false).unwrap();
    frame.cb.fill(512);
    frame.cr.fill(512);
    let mut encoder = Encoder::new(Profile::Standard, 32, 32);
    frame.y.fill(200);
    let dark = encoder.encode(&frame).unwrap();
    frame.y.fill(460);
    let mid = encoder.encode(&frame).unwrap();
    frame.y.fill(800);
    let light = encoder.encode(&frame).unwrap();
    for i in 0..405 {
        movie
            .write_sample(
                track,
                WriteSample {
                    data: if i < 4 {
                        &dark
                    } else if i < 400 {
                        &mid
                    } else {
                        &light
                    },
                    duration: 20,
                    composition_offset: 0,
                    is_sync: i == 0,
                },
            )
            .unwrap();
    }
    fixture.write("long-gop.mov", &movie.finish().unwrap().into_inner());
    let cancel = Cancel::new();
    let mut video = Video::open(&fixture.0.join("long-gop.mov"), Format::Mov, &cancel).unwrap();
    let target = 8_000_000_000;
    let FrameUpdate::Ready(Some(opening)) = video
        .frame(0, false, Quality::Still, &cancel, desktop_video::poster)
        .unwrap()
    else {
        panic!("the first keyframe was unavailable");
    };
    let FrameUpdate::Progress(progress) = video
        .frame(
            target,
            false,
            Quality::Playback(1440),
            &cancel,
            desktop_video::poster,
        )
        .unwrap()
    else {
        panic!("playback held back decoded frames while catching up");
    };
    assert!(opening.to_rgba8()[0] < progress.to_rgba8()[0]);
    assert!(matches!(
        video
            .frame(target, true, Quality::Still, &cancel, desktop_video::poster)
            .unwrap(),
        FrameUpdate::Pending
    ));
    let FrameUpdate::Ready(Some(image)) = video
        .frame(
            target,
            false,
            Quality::Still,
            &cancel,
            desktop_video::poster,
        )
        .unwrap()
    else {
        panic!("seek did not resume at the previous decoder cursor");
    };
    assert!(image.to_rgba8()[0] > 150);
    assert!(progress.to_rgba8()[0] < image.to_rgba8()[0]);
}

fn make_multipage_test_pdf(pages: &[(u32, u32, [f32; 3], &str)]) -> Vec<u8> {
    // Object 1: Catalog
    // Object 2: Pages
    // Object 3: Font (/Helvetica)
    // For each page i:
    //   Page obj = 4 + i * 2
    //   Content stream obj = 5 + i * 2
    let mut objects = Vec::with_capacity(3 + pages.len() * 2);
    let kids: Vec<String> = (0..pages.len())
        .map(|i| format!("{} 0 R", 4 + i * 2))
        .collect();
    objects.push("<< /Type /Catalog /Pages 2 0 R >>".to_owned());
    objects.push(format!(
        "<< /Type /Pages /Kids [{}] /Count {} >>",
        kids.join(" "),
        pages.len()
    ));
    objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned());

    for (i, &(width, height, [r, g, b], text)) in pages.iter().enumerate() {
        let content_obj_num = 5 + i * 2;
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] \
             /Resources << /Font << /F1 3 0 R >> >> /Contents {content_obj_num} 0 R >>"
        ));
        let content = format!(
            "{r} {g} {b} rg 0 0 {width} {height} re f\n0 0 0 rg BT /F1 12 Tf 12 20 Td ({text}) Tj ET"
        );
        objects.push(format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ));
    }

    let mut out = String::from("%PDF-1.4\n");
    let mut offsets = Vec::with_capacity(objects.len());
    for (index, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.push_str(&format!("{} 0 obj\n{object}\nendobj\n", index + 1));
    }
    let xref_offset = out.len();
    out.push_str(&format!("xref\n0 {}\n", objects.len() + 1));
    out.push_str("0000000000 65535 f \n");
    for offset in offsets {
        out.push_str(&format!("{offset:010} 00000 n \n"));
    }
    out.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
        objects.len() + 1
    ));
    out.into_bytes()
}

#[test]
fn multipage_pdf_reader_renders_searches_rotates_and_matches_across_linked_and_managed_libraries() {
    use assetcraft::{Added, Appearance, LibraryKind};
    use craft::browse::thumbs::ThumbError;
    use craft::host::queue::Cancel;
    use desktop_documents::{
        PDF_MAX_RENDER_EDGE, PDF_MAX_RENDER_PIXELS, PDF_PAGE_CACHE_CAPACITY, PDF_ZOOM_MAX,
        PDF_ZOOM_MIN, PdfDocument, PdfPageCache, PdfRenderKey, PdfRotation, PdfZoomMode,
        bounded_pdf_render_scale, clamp_pdf_zoom, effective_pdf_zoom, pdf_zoom_step_in,
        pdf_zoom_step_out,
    };

    let pdf_bytes = make_multipage_test_pdf(&[
        (200, 120, [1.0, 0.0, 0.0], "Alpha invoice cover page"),
        (120, 200, [0.0, 1.0, 0.0], "Second page alpha summary ALPHA"),
        (160, 160, [0.0, 0.0, 1.0], "Final appendix closing notes"),
    ]);

    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let fixture = Fixture::new();
        let catalog_path = if kind == LibraryKind::Managed {
            let pkg = fixture.0.join("PdfReader.assetcraft");
            fs::create_dir(&pkg).unwrap();
            pkg.join(CATALOG)
        } else {
            fixture.0.join(CATALOG)
        };
        let source_pdf = fixture.0.join("brochure.pdf");
        fs::write(&source_pdf, &pdf_bytes).unwrap();

        let stored_path = block_on(async {
            let mut catalog = Catalog::create_with_kind(
                &catalog_path,
                "PDF Reader Test",
                &Appearance::default(),
                kind,
            )
            .await
            .unwrap();
            let outcomes = catalog
                .add(std::slice::from_ref(&source_pdf))
                .await
                .unwrap();
            let path = match &outcomes[0] {
                Added::Imported(asset) => {
                    assert_eq!(asset.format, Format::Pdf);
                    asset.path.clone()
                }
                other => panic!("expected imported PDF for {kind:?}, got {other:?}"),
            };
            catalog.close().await.unwrap();
            path
        });

        let cancel = Cancel::new();
        let doc = PdfDocument::open_path(&stored_path, &cancel).unwrap();
        assert_eq!(doc.page_count(), 3);
        assert_eq!(doc.page_size(0), Some((200.0, 120.0)));
        assert_eq!(doc.page_size(1), Some((120.0, 200.0)));
        assert_eq!(doc.page_size(2), Some((160.0, 160.0)));
        assert_eq!(doc.page_size(3), None);

        // Render page 1 (red, landscape) vs page 2 (green, portrait) vs page 3 (blue, square).
        let page1 = doc.render_page(0, 1.0, PdfRotation::Deg0, &cancel).unwrap();
        assert!(!page1.truncated);
        let (w1, h1) = page1.image.dimensions();
        assert!(w1 > h1);
        let p1_rgba = page1.image.to_rgba8();
        let p1_top_right = ((10 * w1 as usize) + (w1 as usize - 10)) * 4;
        assert_eq!(&p1_rgba[p1_top_right..p1_top_right + 4], &[255, 0, 0, 255]);

        let page2 = doc.render_page(1, 1.0, PdfRotation::Deg0, &cancel).unwrap();
        let (w2, h2) = page2.image.dimensions();
        assert!(h2 > w2);
        let p2_rgba = page2.image.to_rgba8();
        let p2_top_right = ((10 * w2 as usize) + (w2 as usize - 10)) * 4;
        assert_eq!(&p2_rgba[p2_top_right..p2_top_right + 4], &[0, 255, 0, 255]);

        let page3 = doc.render_page(2, 1.0, PdfRotation::Deg0, &cancel).unwrap();
        let (w3, h3) = page3.image.dimensions();
        assert_eq!(w3, h3);
        let p3_rgba = page3.image.to_rgba8();
        let p3_top_right = ((10 * w3 as usize) + (w3 as usize - 10)) * 4;
        assert_eq!(&p3_rgba[p3_top_right..p3_top_right + 4], &[0, 0, 255, 255]);

        // Verify 90° clockwise rotation swaps dimensions and 180°/270° work cleanly.
        let page1_rot90 = doc
            .render_page(0, 1.0, PdfRotation::Deg90, &cancel)
            .unwrap();
        assert_eq!(page1_rot90.image.dimensions(), (h1, w1));
        let page1_rot180 = doc
            .render_page(0, 1.0, PdfRotation::Deg180, &cancel)
            .unwrap();
        assert_eq!(page1_rot180.image.dimensions(), (w1, h1));
        let page1_rot270 = doc
            .render_page(0, 1.0, PdfRotation::Deg270, &cancel)
            .unwrap();
        assert_eq!(page1_rot270.image.dimensions(), (h1, w1));

        // Out-of-range page index returns an error rather than panicking.
        assert!(doc.render_page(3, 1.0, PdfRotation::Deg0, &cancel).is_err());
        assert!(doc.extract_page_text(3, &cancel).is_err());

        // Per-page text extraction (for Copy Page Text).
        let text0 = doc.extract_page_text(0, &cancel).unwrap();
        let text1 = doc.extract_page_text(1, &cancel).unwrap();
        let text2 = doc.extract_page_text(2, &cancel).unwrap();
        assert!(text0.contains("Alpha invoice cover page"), "got: {text0}");
        assert!(text1.contains("Second page alpha summary"), "got: {text1}");
        assert!(
            text2.contains("Final appendix closing notes"),
            "got: {text2}"
        );

        // Case-insensitive search across all pages:
        // "alpha" appears once on page 0 and twice on page 1.
        let matches = doc.search_text("AlPhA", &cancel).unwrap();
        assert_eq!(matches.len(), 3, "matches: {matches:?}");
        assert_eq!(matches[0].page_index, 0);
        assert_eq!(matches[1].page_index, 1);
        assert_eq!(matches[2].page_index, 1);

        let page3_matches = doc.search_text("APPENDIX", &cancel).unwrap();
        assert_eq!(page3_matches.len(), 1);
        assert_eq!(page3_matches[0].page_index, 2);

        assert!(doc.search_text("   ", &cancel).unwrap().is_empty());
        assert!(
            doc.search_text("nonexistent-term", &cancel)
                .unwrap()
                .is_empty()
        );

        // First-page thumbnail rendering still works identically.
        let thumb = desktop_documents::render(
            Format::Pdf,
            fs::read(&stored_path).unwrap(),
            Default::default(),
            256,
            &cancel,
        );
        assert!(thumb.image.is_ok());
        assert!(
            thumb
                .properties
                .iter()
                .any(|(label, value)| *label == "Pages" && value == "3")
        );
    }

    // Rotation cycle invariants
    let mut rot = PdfRotation::Deg0;
    assert_eq!(rot.degrees(), 0);
    assert!(!rot.swaps_axes());
    rot = rot.rotate_cw();
    assert_eq!(rot, PdfRotation::Deg90);
    assert_eq!(rot.degrees(), 90);
    assert!(rot.swaps_axes());
    rot = rot.rotate_cw();
    assert_eq!(rot, PdfRotation::Deg180);
    assert_eq!(rot.degrees(), 180);
    assert!(!rot.swaps_axes());
    rot = rot.rotate_cw();
    assert_eq!(rot, PdfRotation::Deg270);
    assert_eq!(rot.degrees(), 270);
    assert!(rot.swaps_axes());
    rot = rot.rotate_cw();
    assert_eq!(rot, PdfRotation::Deg0);
    assert_eq!(rot.rotate_ccw(), PdfRotation::Deg270);
    assert_eq!(PdfRotation::Deg90.rotate_ccw(), PdfRotation::Deg0);

    // Zoom clamping & step bounds (25%–400%)
    assert_eq!(clamp_pdf_zoom(0.01), PDF_ZOOM_MIN);
    assert_eq!(clamp_pdf_zoom(10.0), PDF_ZOOM_MAX);
    assert_eq!(clamp_pdf_zoom(f32::NAN), 1.0);
    assert_eq!(clamp_pdf_zoom(f32::INFINITY), 1.0);
    assert_eq!(pdf_zoom_step_out(PDF_ZOOM_MIN), PDF_ZOOM_MIN);
    assert_eq!(pdf_zoom_step_in(PDF_ZOOM_MAX), PDF_ZOOM_MAX);
    assert!(pdf_zoom_step_in(1.0) > 1.0);
    assert!(pdf_zoom_step_out(1.0) < 1.0);

    // FitWidth / FitPage respect rotation and viewport bounds
    let fit_w = effective_pdf_zoom(
        PdfZoomMode::FitWidth,
        (200.0, 400.0),
        PdfRotation::Deg0,
        (400.0, 300.0),
    );
    assert!((fit_w - 2.0).abs() < 0.01);
    let fit_p = effective_pdf_zoom(
        PdfZoomMode::FitPage,
        (200.0, 400.0),
        PdfRotation::Deg0,
        (400.0, 300.0),
    );
    assert!((fit_p - 0.75).abs() < 0.01);
    let fit_w_rot = effective_pdf_zoom(
        PdfZoomMode::FitWidth,
        (200.0, 400.0),
        PdfRotation::Deg90,
        (400.0, 300.0),
    );
    assert!((fit_w_rot - 1.0).abs() < 0.01);
    assert_eq!(
        effective_pdf_zoom(
            PdfZoomMode::Custom(1.5),
            (200.0, 400.0),
            PdfRotation::Deg0,
            (400.0, 300.0),
        ),
        1.5
    );
    assert_eq!(
        effective_pdf_zoom(
            PdfZoomMode::Custom(10.0),
            (200.0, 400.0),
            PdfRotation::Deg0,
            (400.0, 300.0),
        ),
        PDF_ZOOM_MAX
    );

    // Pixel-dimension bounds cap huge pages safely
    let (_, bw, bh) = bounded_pdf_render_scale(2000.0, 2000.0, 4.0).unwrap();
    assert!(bw <= PDF_MAX_RENDER_EDGE);
    assert!(bh <= PDF_MAX_RENDER_EDGE);
    assert!(u64::from(bw) * u64::from(bh) <= PDF_MAX_RENDER_PIXELS);
    assert!(bounded_pdf_render_scale(0.0, 100.0, 1.0).is_none());
    assert!(bounded_pdf_render_scale(100.0, f32::NAN, 1.0).is_none());

    // Bounded LRU cache eviction
    let mut cache = PdfPageCache::new(PDF_PAGE_CACHE_CAPACITY);
    for i in 0..PDF_PAGE_CACHE_CAPACITY {
        cache.insert(
            PdfRenderKey {
                page_index: i,
                scale_percent: 100,
                rotation: PdfRotation::Deg0,
            },
            i,
        );
    }
    // Touch page 0 so page 1 becomes the least recently used entry.
    let key0 = PdfRenderKey {
        page_index: 0,
        scale_percent: 100,
        rotation: PdfRotation::Deg0,
    };
    let key1 = PdfRenderKey {
        page_index: 1,
        scale_percent: 100,
        rotation: PdfRotation::Deg0,
    };
    assert_eq!(cache.get(&key0), Some(&0));
    cache.insert(
        PdfRenderKey {
            page_index: PDF_PAGE_CACHE_CAPACITY,
            scale_percent: 100,
            rotation: PdfRotation::Deg0,
        },
        PDF_PAGE_CACHE_CAPACITY,
    );
    assert_eq!(cache.get(&key0), Some(&0));
    assert_eq!(cache.get(&key1), None);
    assert!(cache.get_mut(&key0).is_some());
    assert!(cache.get_any_for_page_mut(0).is_some());
    cache.clear();
    assert_eq!(cache.get(&key0), None);

    // Corrupt, truncated, and missing PDF error handling
    let cancel = Cancel::new();
    assert!(matches!(
        PdfDocument::open_bytes(b"%PDF-1.4\ntruncated".to_vec(), &cancel),
        Err(ThumbError::Failed(_))
    ));
    assert!(matches!(
        PdfDocument::open_bytes(b"not a pdf at all".to_vec(), &cancel),
        Err(ThumbError::Failed(_))
    ));
    let missing_dir = Fixture::new();
    assert!(matches!(
        PdfDocument::open_path(&missing_dir.0.join("missing.pdf"), &cancel),
        Err(ThumbError::Missing)
    ));
}

#[test]
fn pbr_glb_renders_diffuse_normal_metallic_roughness_emissive_alpha_and_modes() {
    use craft::host::queue::Cancel;
    use craft::mesh::{self, AlphaMode, Corner, Limits, Material, Mesh, Part, TextureRef};
    use desktop_scene_render::{Orbit, Projection, Quality, Scene, Shading, Studio};

    let encode_png = |w: u32, h: u32, rgba: Vec<u8>| -> Vec<u8> {
        let img = Image::from_u8(w, h, ChannelLayout::Rgba, rgba).unwrap();
        image_codecs::encode(&img, image_codecs::Format::Png, &EncodeOptions::default()).unwrap()
    };
    let make_quad = |material: Material, images: Vec<mesh::Image>| -> Vec<u8> {
        let m = Mesh {
            name: "quad".into(),
            positions: vec![
                [-1.0, -1.0, 0.0],
                [1.0, -1.0, 0.0],
                [1.0, 1.0, 0.0],
                [-1.0, 1.0, 0.0],
            ],
            normals: vec![[0.0, 0.0, 1.0]; 4],
            uv_sets: vec![vec![[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]]],
            parts: vec![Part {
                material: Some(0),
                corners: vec![
                    Corner::all(0),
                    Corner::all(1),
                    Corner::all(2),
                    Corner::all(0),
                    Corner::all(2),
                    Corner::all(3),
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        m.validate().unwrap();
        let mut scene = mesh::Scene::from_meshes(vec![m], vec![material]);
        scene.images = images;
        mesh::gltf::write_glb(&scene, &Limits::default()).unwrap()
    };

    let fixture = Fixture::new();
    let cancel = Cancel::new();
    let front = Orbit {
        projection: Projection::Orthographic,
        azimuth: 0.0,
        elevation: 0.0,
        grid: false,
        show_environment: false,
        studio: Studio {
            background: [12, 14, 18],
            grid: [40, 44, 52],
            axis: [80, 88, 96],
        },
        ..Default::default()
    };

    // 1. Diffuse/albedo split texture (red left, green right) + shading modes + thumbnail.
    let mut split_rgba = Vec::with_capacity(8 * 8 * 4);
    for _y in 0..8 {
        for x in 0..8 {
            if x < 4 {
                split_rgba.extend_from_slice(&[235, 30, 30, 255]);
            } else {
                split_rgba.extend_from_slice(&[30, 225, 40, 255]);
            }
        }
    }
    let albedo_png = encode_png(8, 8, split_rgba);
    let textured_glb = make_quad(
        Material {
            name: "albedo".into(),
            base_color: [1.0; 4],
            metallic: 0.0,
            roughness: 0.6,
            base_color_texture: Some(TextureRef {
                image: 0,
                ..Default::default()
            }),
            ..Default::default()
        },
        vec![mesh::Image {
            name: "albedo".into(),
            mime_type: Some("image/png".into()),
            data: Some(albedo_png),
            ..Default::default()
        }],
    );
    let flat_glb = make_quad(Material::plain("flat", [0.8, 0.8, 0.8, 1.0]), Vec::new());
    fixture.write("textured.glb", &textured_glb);
    fixture.write("flat.glb", &flat_glb);

    let textured_scene =
        Scene::open(&fixture.0.join("textured.glb"), Format::Glb, &cancel).unwrap();
    let flat_scene = Scene::open(&fixture.0.join("flat.glb"), Format::Glb, &cancel).unwrap();
    let pbr_img = textured_scene
        .render(front, None, [96; 2], Quality::Interactive, &cancel)
        .unwrap()
        .to_rgba8();
    let flat_img = flat_scene
        .render(front, None, [96; 2], Quality::Interactive, &cancel)
        .unwrap()
        .to_rgba8();
    let base_img = textured_scene
        .render(
            Orbit {
                shading: Shading::BaseColor,
                ..front
            },
            None,
            [96; 2],
            Quality::Interactive,
            &cancel,
        )
        .unwrap()
        .to_rgba8();
    let normals_img = textured_scene
        .render(
            Orbit {
                shading: Shading::Normals,
                ..front
            },
            None,
            [96; 2],
            Quality::Interactive,
            &cancel,
        )
        .unwrap()
        .to_rgba8();
    let wire_img = textured_scene
        .render(
            Orbit {
                shading: Shading::Wireframe,
                ..front
            },
            None,
            [96; 2],
            Quality::Interactive,
            &cancel,
        )
        .unwrap()
        .to_rgba8();
    assert_ne!(pbr_img, flat_img);
    assert_ne!(pbr_img, base_img);
    assert_ne!(pbr_img, normals_img);
    assert_ne!(pbr_img, wire_img);
    // Left side of quad is red-dominant, right side is green-dominant.
    let left_px = &pbr_img[(48 * 96 + 34) * 4..(48 * 96 + 34) * 4 + 4];
    let right_px = &pbr_img[(48 * 96 + 62) * 4..(48 * 96 + 62) * 4 + 4];
    assert!(
        left_px[0] > left_px[1] + 40,
        "left pixel should be red: {left_px:?}"
    );
    assert!(
        right_px[1] > right_px[0] + 40,
        "right pixel should be green: {right_px:?}"
    );

    // Grid thumbnail also renders textured diffuse colors.
    let thumb = desktop_models::render(
        &fixture.0.join("textured.glb"),
        Format::Glb,
        &textured_glb,
        96,
        &cancel,
    )
    .image
    .unwrap()
    .to_rgba8();
    let has_red = thumb
        .as_chunks::<4>()
        .0
        .iter()
        .any(|p| p[3] == 255 && p[0] > p[1] + 40);
    let has_green = thumb
        .as_chunks::<4>()
        .0
        .iter()
        .any(|p| p[3] == 255 && p[1] > p[0] + 40);
    assert!(
        has_red && has_green,
        "3D thumbnail should reflect diffuse texture"
    );

    // 2. Normal map perturbation visibly alters Normals and PBR output.
    let tilted_normal_png = encode_png(4, 4, [245, 128, 160, 255].repeat(16));
    let normal_glb = make_quad(
        Material {
            name: "normal_mapped".into(),
            base_color: [0.8, 0.8, 0.8, 1.0],
            metallic: 0.0,
            roughness: 0.5,
            normal_texture: Some(TextureRef {
                image: 0,
                ..Default::default()
            }),
            ..Default::default()
        },
        vec![mesh::Image {
            name: "normal".into(),
            mime_type: Some("image/png".into()),
            data: Some(tilted_normal_png),
            ..Default::default()
        }],
    );
    fixture.write("normal.glb", &normal_glb);
    let normal_scene = Scene::open(&fixture.0.join("normal.glb"), Format::Glb, &cancel).unwrap();
    let flat_normals = flat_scene
        .render(
            Orbit {
                shading: Shading::Normals,
                ..front
            },
            None,
            [96; 2],
            Quality::Interactive,
            &cancel,
        )
        .unwrap()
        .to_rgba8();
    let mapped_normals = normal_scene
        .render(
            Orbit {
                shading: Shading::Normals,
                ..front
            },
            None,
            [96; 2],
            Quality::Interactive,
            &cancel,
        )
        .unwrap()
        .to_rgba8();
    assert_ne!(flat_normals, mapped_normals);

    // 3. Packed metallic-roughness map (green = roughness, blue = metallic).
    let smooth_metal_png = encode_png(4, 4, [0, 25, 255, 255].repeat(16));
    let rough_dielectric_png = encode_png(4, 4, [0, 240, 0, 255].repeat(16));
    let metal_glb = make_quad(
        Material {
            name: "metal".into(),
            base_color: [0.95, 0.8, 0.35, 1.0],
            metallic: 1.0,
            roughness: 1.0,
            metallic_roughness_texture: Some(TextureRef {
                image: 0,
                ..Default::default()
            }),
            ..Default::default()
        },
        vec![mesh::Image {
            name: "mr".into(),
            mime_type: Some("image/png".into()),
            data: Some(smooth_metal_png),
            ..Default::default()
        }],
    );
    let dielectric_glb = make_quad(
        Material {
            name: "dielectric".into(),
            base_color: [0.95, 0.8, 0.35, 1.0],
            metallic: 1.0,
            roughness: 1.0,
            metallic_roughness_texture: Some(TextureRef {
                image: 0,
                ..Default::default()
            }),
            ..Default::default()
        },
        vec![mesh::Image {
            name: "mr".into(),
            mime_type: Some("image/png".into()),
            data: Some(rough_dielectric_png),
            ..Default::default()
        }],
    );
    fixture.write("metal.glb", &metal_glb);
    fixture.write("dielectric.glb", &dielectric_glb);
    let metal_img = Scene::open(&fixture.0.join("metal.glb"), Format::Glb, &cancel)
        .unwrap()
        .render(front, None, [96; 2], Quality::Interactive, &cancel)
        .unwrap()
        .to_rgba8();
    let dielectric_img = Scene::open(&fixture.0.join("dielectric.glb"), Format::Glb, &cancel)
        .unwrap()
        .render(front, None, [96; 2], Quality::Interactive, &cancel)
        .unwrap()
        .to_rgba8();
    assert_ne!(metal_img, dielectric_img);

    // 4. Emissive texture glows brightly even when key light is off.
    let emissive_png = encode_png(4, 4, [0, 240, 255, 255].repeat(16));
    let emissive_glb = make_quad(
        Material {
            name: "emissive".into(),
            base_color: [0.0, 0.0, 0.0, 1.0],
            metallic: 0.0,
            roughness: 1.0,
            emissive: [1.0, 1.0, 1.0],
            emissive_texture: Some(TextureRef {
                image: 0,
                ..Default::default()
            }),
            ..Default::default()
        },
        vec![mesh::Image {
            name: "emissive".into(),
            mime_type: Some("image/png".into()),
            data: Some(emissive_png),
            ..Default::default()
        }],
    );
    fixture.write("emissive.glb", &emissive_glb);
    let em_img = Scene::open(&fixture.0.join("emissive.glb"), Format::Glb, &cancel)
        .unwrap()
        .render(
            Orbit {
                light_strength: 0.0,
                ..front
            },
            None,
            [96; 2],
            Quality::Interactive,
            &cancel,
        )
        .unwrap()
        .to_rgba8();
    let center = &em_img[(48 * 96 + 48) * 4..(48 * 96 + 48) * 4 + 4];
    assert!(
        center[1] > 150 && center[2] > 150,
        "emissive center should glow cyan: {center:?}"
    );

    // 5. Alpha MASK cutoff discards transparent half of quad.
    let mut mask_rgba = Vec::with_capacity(8 * 8 * 4);
    for _y in 0..8 {
        for x in 0..8 {
            if x < 4 {
                mask_rgba.extend_from_slice(&[240, 200, 30, 255]);
            } else {
                mask_rgba.extend_from_slice(&[240, 200, 30, 0]);
            }
        }
    }
    let mask_glb = make_quad(
        Material {
            name: "masked".into(),
            base_color: [1.0; 4],
            alpha_mode: AlphaMode::Mask(0.5),
            base_color_texture: Some(TextureRef {
                image: 0,
                ..Default::default()
            }),
            ..Default::default()
        },
        vec![mesh::Image {
            name: "mask".into(),
            mime_type: Some("image/png".into()),
            data: Some(encode_png(8, 8, mask_rgba)),
            ..Default::default()
        }],
    );
    fixture.write("mask.glb", &mask_glb);
    let mask_img = Scene::open(&fixture.0.join("mask.glb"), Format::Glb, &cancel)
        .unwrap()
        .render(front, None, [96; 2], Quality::Interactive, &cancel)
        .unwrap()
        .to_rgba8();
    let mask_left = &mask_img[(48 * 96 + 34) * 4..(48 * 96 + 34) * 4 + 4];
    let mask_right = &mask_img[(48 * 96 + 62) * 4..(48 * 96 + 62) * 4 + 4];
    assert_ne!(mask_left, &[12, 14, 18, 255], "opaque half should be drawn");
    assert_eq!(
        mask_right,
        &[12, 14, 18, 255],
        "masked half should show background"
    );

    // 6. Alpha BLEND composites translucent front quad over opaque back quad.
    let blend_mesh = Mesh {
        name: "stacked".into(),
        positions: vec![
            // Back red quad at z = -0.5
            [-1.0, -1.0, -0.5],
            [1.0, -1.0, -0.5],
            [1.0, 1.0, -0.5],
            [-1.0, 1.0, -0.5],
            // Front translucent blue quad at z = +0.5
            [-1.0, -1.0, 0.5],
            [1.0, -1.0, 0.5],
            [1.0, 1.0, 0.5],
            [-1.0, 1.0, 0.5],
        ],
        normals: vec![[0.0, 0.0, 1.0]; 8],
        parts: vec![
            Part {
                material: Some(0),
                corners: vec![
                    Corner::at(0),
                    Corner::at(1),
                    Corner::at(2),
                    Corner::at(0),
                    Corner::at(2),
                    Corner::at(3),
                ],
                ..Default::default()
            },
            Part {
                material: Some(1),
                corners: vec![
                    Corner::at(4),
                    Corner::at(5),
                    Corner::at(6),
                    Corner::at(4),
                    Corner::at(6),
                    Corner::at(7),
                ],
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    blend_mesh.validate().unwrap();
    let blend_scene = mesh::Scene::from_meshes(
        vec![blend_mesh],
        vec![
            Material {
                name: "back".into(),
                base_color: [1.0, 0.0, 0.0, 1.0],
                unlit: true,
                ..Default::default()
            },
            Material {
                name: "front".into(),
                base_color: [0.0, 0.0, 1.0, 0.5],
                alpha_mode: AlphaMode::Blend,
                unlit: true,
                ..Default::default()
            },
        ],
    );
    let blend_glb = mesh::gltf::write_glb(&blend_scene, &Limits::default()).unwrap();
    fixture.write("blend.glb", &blend_glb);
    let blend_img = Scene::open(&fixture.0.join("blend.glb"), Format::Glb, &cancel)
        .unwrap()
        .render(front, None, [96; 2], Quality::Interactive, &cancel)
        .unwrap()
        .to_rgba8();
    let blend_center = &blend_img[(48 * 96 + 48) * 4..(48 * 96 + 48) * 4 + 4];
    assert!(
        blend_center[0] > 60 && blend_center[2] > 60,
        "alpha blend should mix red back and blue front: {blend_center:?}"
    );
}

#[test]
fn pbr_obj_mtl_loads_local_maps_rejects_traversal_and_handles_corrupt_and_managed() {
    use craft::host::queue::Cancel;
    use desktop_scene_render::{Orbit, Projection, Quality, Scene, Shading, Studio};

    let fixture = Fixture::new();
    let cancel = Cancel::new();
    fs::create_dir(fixture.0.join("sub")).unwrap();

    let red_img = Image::from_u8(4, 4, ChannelLayout::Rgba, [240, 20, 20, 255].repeat(16)).unwrap();
    let red_png = image_codecs::encode(
        &red_img,
        image_codecs::Format::Png,
        &EncodeOptions::default(),
    )
    .unwrap();
    let green_img =
        Image::from_u8(4, 4, ChannelLayout::Rgba, [20, 235, 30, 255].repeat(16)).unwrap();
    let green_png = image_codecs::encode(
        &green_img,
        image_codecs::Format::Png,
        &EncodeOptions::default(),
    )
    .unwrap();
    let normal_img =
        Image::from_u8(4, 4, ChannelLayout::Rgba, [245, 128, 160, 255].repeat(16)).unwrap();
    let normal_png = image_codecs::encode(
        &normal_img,
        image_codecs::Format::Png,
        &EncodeOptions::default(),
    )
    .unwrap();
    let rough_img =
        Image::from_u8(4, 4, ChannelLayout::Rgba, [30, 30, 30, 255].repeat(16)).unwrap();
    let rough_png = image_codecs::encode(
        &rough_img,
        image_codecs::Format::Png,
        &EncodeOptions::default(),
    )
    .unwrap();

    fixture.write("outside.png", &red_png);
    fixture.write("sub/albedo.png", &green_png);
    fixture.write("sub/normal.png", &normal_png);
    fixture.write("sub/rough.png", &rough_png);
    fixture.write("sub/corrupt.png", b"not-a-valid-png-payload");

    let obj = b"mtllib mat.mtl\n\
        v -1 -1 0\nv 1 -1 0\nv 1 1 0\nv -1 1 0\n\
        vt 0 0\nvt 1 0\nvt 1 1\nvt 0 1\n\
        vn 0 0 1\n\
        usemtl card\n\
        f 1/1/1 2/2/1 3/3/1\n\
        f 1/1/1 3/3/1 4/4/1\n";
    let mtl_local = b"newmtl card\nKd 1 1 1\nPr 0.9\nPm 0.2\nmap_Kd albedo.png\nnorm normal.png\nmap_Pr rough.png\n";
    let mtl_traversal = b"newmtl card\nKd 1 1 1\nmap_Kd ../outside.png\n";
    let mtl_corrupt = b"newmtl card\nKd 1 1 1\nmap_Kd corrupt.png\n";
    let mtl_missing = b"newmtl card\nKd 1 1 1\nmap_Kd does-not-exist.png\n";

    let front = Orbit {
        projection: Projection::Orthographic,
        shading: Shading::BaseColor,
        azimuth: 0.0,
        elevation: 0.0,
        grid: false,
        show_environment: false,
        studio: Studio {
            background: [12, 14, 18],
            grid: [40, 44, 52],
            axis: [80, 88, 96],
        },
        ..Default::default()
    };

    // Valid local companion textures load and render green.
    fixture.write("sub/card.obj", obj);
    fixture.write("sub/mat.mtl", mtl_local);
    let local_img = Scene::open(&fixture.0.join("sub/card.obj"), Format::Obj, &cancel)
        .unwrap()
        .render(front, None, [96; 2], Quality::Interactive, &cancel)
        .unwrap()
        .to_rgba8();
    let local_center = &local_img[(48 * 96 + 48) * 4..(48 * 96 + 48) * 4 + 4];
    assert!(
        local_center[1] > local_center[0] + 60,
        "local OBJ/MTL albedo should render green: {local_center:?}"
    );

    // Path traversal `../outside.png` is strictly rejected (never loads red outside.png).
    fixture.write("sub/mat.mtl", mtl_traversal);
    let traversal_img = Scene::open(&fixture.0.join("sub/card.obj"), Format::Obj, &cancel)
        .unwrap()
        .render(front, None, [96; 2], Quality::Interactive, &cancel)
        .unwrap()
        .to_rgba8();
    let traversal_center = &traversal_img[(48 * 96 + 48) * 4..(48 * 96 + 48) * 4 + 4];
    assert!(
        traversal_center[0].abs_diff(traversal_center[1]) < 10,
        "blocked traversal texture must fall back to neutral Kd, not red outside.png: {traversal_center:?}"
    );

    // Corrupt and missing textures fall back gracefully without failing the scene.
    fixture.write("sub/mat.mtl", mtl_corrupt);
    let corrupt_img = Scene::open(&fixture.0.join("sub/card.obj"), Format::Obj, &cancel)
        .unwrap()
        .render(front, None, [96; 2], Quality::Interactive, &cancel)
        .unwrap()
        .to_rgba8();
    fixture.write("sub/mat.mtl", mtl_missing);
    let missing_img = Scene::open(&fixture.0.join("sub/card.obj"), Format::Obj, &cancel)
        .unwrap()
        .render(front, None, [96; 2], Quality::Interactive, &cancel)
        .unwrap()
        .to_rgba8();
    assert_eq!(corrupt_img, missing_img);
    assert_eq!(traversal_img, missing_img);

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("../outside.png", fixture.0.join("sub/escape.png")).unwrap();
        fixture.write("sub/mat.mtl", b"newmtl card\nKd 1 1 1\nmap_Kd escape.png\n");
        let symlink_img = Scene::open(&fixture.0.join("sub/card.obj"), Format::Obj, &cancel)
            .unwrap()
            .render(front, None, [96; 2], Quality::Interactive, &cancel)
            .unwrap()
            .to_rgba8();
        assert_eq!(symlink_img, missing_img);
    }

    // Managed library parity: materialized compound folder preserves external OBJ/MTL textures.
    fixture.write("sub/mat.mtl", mtl_local);
    let managed_package = fixture.0.join("ManagedPbr.assetcraft");
    fs::create_dir(&managed_package).unwrap();
    let managed_catalog = managed_package.join(CATALOG);
    let managed_img = block_on(async {
        let mut catalog = Catalog::create_with_kind(
            &managed_catalog,
            "Managed PBR",
            &assetcraft::Appearance::default(),
            assetcraft::LibraryKind::Managed,
        )
        .await
        .unwrap();
        catalog
            .add(&[fixture.0.join("sub/card.obj")])
            .await
            .unwrap();
        let assets = catalog.find("card.obj").await.unwrap();
        assert_eq!(assets.len(), 1);
        let preview_dir = fixture.0.join("managed-preview");
        let preview = catalog
            .materialize_managed_preview(assets[0].id, &preview_dir)
            .await
            .unwrap()
            .expect("compound OBJ should materialize a preview folder");
        let rendered = Scene::open(&preview, Format::Obj, &cancel)
            .unwrap()
            .render(front, None, [96; 2], Quality::Interactive, &cancel)
            .unwrap()
            .to_rgba8();
        catalog.close().await.unwrap();
        rendered
    });
    assert_eq!(managed_img, local_img);
}

#[test]
fn video_audio_track_selection_and_subtitles_work_across_linked_and_managed_libraries() {
    use craft::host::queue::Cancel;
    use craft::media::isobmff::{
        Brand, FourCc, Mp4Writer, PcmConfig, SampleEntry, TrackConfig, WriteSample, WriterOptions,
    };
    use craft::video::prores::{ChromaFormat, Encoder, Frame, Profile};

    let fixture = Fixture::new();
    let media_dir = fixture.0.join("media");
    fs::create_dir(&media_dir).unwrap();
    let video_path = media_dir.join("dialogue.mov");

    let mut movie = Mp4Writer::new(
        std::io::Cursor::new(Vec::new()),
        WriterOptions::new(Brand::Mov),
    )
    .unwrap();
    let video_track = movie
        .add_track(TrackConfig::new(
            SampleEntry::prores(FourCc(*b"apcn"), 32, 32),
            1000,
        ))
        .unwrap();

    let mut track_en = TrackConfig::new(
        SampleEntry::pcm(PcmConfig {
            bits: 16,
            float: false,
            big_endian: false,
            signed: true,
            channels: 1,
            sample_rate: 8000.0,
        }),
        8000,
    );
    track_en.language = String::from("eng");
    track_en.handler_name = Some(String::from("English Dub"));
    let audio_en = movie.add_track(track_en).unwrap();

    let mut track_ja = TrackConfig::new(
        SampleEntry::pcm(PcmConfig {
            bits: 16,
            float: false,
            big_endian: false,
            signed: true,
            channels: 1,
            sample_rate: 8000.0,
        }),
        8000,
    );
    track_ja.language = String::from("jpn");
    track_ja.handler_name = Some(String::from("Japanese Original"));
    let audio_ja = movie.add_track(track_ja).unwrap();

    let frame = Frame::new(32, 32, ChromaFormat::Yuv422, 10, false).unwrap();
    let mut encoder = Encoder::new(Profile::Standard, 32, 32);
    movie
        .write_sample(
            video_track,
            WriteSample {
                data: &encoder.encode(&frame).unwrap(),
                duration: 2000,
                composition_offset: 0,
                is_sync: true,
            },
        )
        .unwrap();
    let pcm_en = 4096i16.to_le_bytes().repeat(8000);
    movie
        .write_sample(
            audio_en,
            WriteSample {
                data: &pcm_en,
                duration: 8000,
                composition_offset: 0,
                is_sync: true,
            },
        )
        .unwrap();
    let pcm_ja = 16384i16.to_le_bytes().repeat(8000);
    movie
        .write_sample(
            audio_ja,
            WriteSample {
                data: &pcm_ja,
                duration: 8000,
                composition_offset: 0,
                is_sync: true,
            },
        )
        .unwrap();
    let mov_bytes = movie.finish().unwrap().into_inner();
    fs::write(&video_path, &mov_bytes).unwrap();

    let srt_path = media_dir.join("dialogue.srt");
    fs::write(
        &srt_path,
        "1\n00:00:00,200 --> 00:00:01,800\nHello from SRT\n",
    )
    .unwrap();
    let vtt_path = media_dir.join("dialogue.ja.vtt");
    fs::write(
        &vtt_path,
        "WEBVTT\n\n00:00:00.200 --> 00:00:01.800\nこんにちは\n",
    )
    .unwrap();

    // 1. Verify multi-track audio enumeration and switching.
    let cancel = Cancel::new();
    let video = desktop_video::stream::Video::open(&video_path, Format::Mov, &cancel).unwrap();
    let tracks = video.audio_tracks();
    assert_eq!(tracks.len(), 2, "expected two audio tracks: {tracks:?}");
    assert_eq!(video.default_audio_track(), Some(0));
    assert_eq!(tracks[0].language.as_deref(), Some("eng"));
    assert_eq!(tracks[0].title.as_deref(), Some("English Dub"));
    assert_eq!(tracks[1].language.as_deref(), Some("jpn"));
    assert_eq!(tracks[1].title.as_deref(), Some("Japanese Original"));
    assert!(tracks[0].display_label().contains("English"));
    assert!(tracks[1].display_label().contains("Japanese"));

    let pcm_for_track = |container_index: usize| {
        let source = desktop_sound::PcmSource::open(
            &video_path,
            Format::Mov,
            0,
            0,
            Some(container_index),
            &cancel,
        )
        .unwrap();
        let mut resampled = desktop_sound::ResampledPcm::new(source, 8000, 1);
        resampled.next_block(&cancel).unwrap().unwrap()
    };
    let samples_en = pcm_for_track(tracks[0].container_index);
    let samples_ja = pcm_for_track(tracks[1].container_index);
    let peak_en = samples_en.iter().fold(0.0f32, |a, &b| a.max(b.abs()));
    let peak_ja = samples_ja.iter().fold(0.0f32, |a, &b| a.max(b.abs()));
    assert!(
        (peak_en - 0.125).abs() < 0.02,
        "track 1 should decode ~0.125 amplitude, got {peak_en}"
    );
    assert!(
        (peak_ja - 0.5).abs() < 0.02,
        "track 2 should decode ~0.5 amplitude, got {peak_ja}"
    );

    // 2. Verify Linked library sidecar subtitle discovery.
    let linked_catalog = fixture.0.join("linked.sqlite");
    let linked_asset = block_on(async {
        let mut catalog = Catalog::create(&linked_catalog, "Linked Video")
            .await
            .unwrap();
        catalog
            .add(std::slice::from_ref(&video_path))
            .await
            .unwrap();
        let assets = catalog.find("dialogue.mov").await.unwrap();
        catalog.close().await.unwrap();
        assert_eq!(assets.len(), 1);
        assets.into_iter().next().unwrap()
    });
    let linked_subs =
        desktop_subtitles::discover_sidecars(&linked_asset.path, Some(&linked_asset.display_name));
    assert_eq!(linked_subs.len(), 2);
    assert_eq!(
        linked_subs[0].active_text(500_000_000).as_deref(),
        Some("Hello from SRT")
    );
    assert_eq!(
        linked_subs[1].active_text(500_000_000).as_deref(),
        Some("こんにちは")
    );

    // 3. Verify Managed library preserves subtitle sidecars and materializes them identically.
    let managed_package = fixture.0.join("ManagedVideo.assetcraft");
    fs::create_dir(&managed_package).unwrap();
    let managed_catalog = managed_package.join(CATALOG);
    let (managed_asset, managed_preview) = block_on(async {
        let mut catalog = Catalog::create_with_kind(
            &managed_catalog,
            "Managed Video",
            &assetcraft::Appearance::default(),
            assetcraft::LibraryKind::Managed,
        )
        .await
        .unwrap();
        catalog
            .add(std::slice::from_ref(&video_path))
            .await
            .unwrap();
        let assets = catalog.find("dialogue.mov").await.unwrap();
        assert_eq!(assets.len(), 1);
        let asset = assets.into_iter().next().unwrap();
        assert!(
            asset.managed_compound,
            "managed video with subtitle sidecars should be stored as a compound asset"
        );
        let preview_dir = fixture.0.join("managed-video-preview");
        let preview = catalog
            .materialize_managed_preview(asset.id, &preview_dir)
            .await
            .unwrap()
            .expect("managed video with sidecars should materialize preview folder");
        catalog.close().await.unwrap();
        (asset, preview)
    });

    // Audio track enumeration works identically on the materialized Managed video.
    let managed_video =
        desktop_video::stream::Video::open(&managed_preview, Format::Mov, &cancel).unwrap();
    assert_eq!(managed_video.audio_tracks().len(), 2);

    // Sidecar subtitles are discovered identically on the materialized Managed preview.
    let managed_subs =
        desktop_subtitles::discover_sidecars(&managed_preview, Some(&managed_asset.display_name));
    assert_eq!(managed_subs.len(), 2);
    assert_eq!(
        managed_subs[0].active_text(500_000_000).as_deref(),
        Some("Hello from SRT")
    );
    assert_eq!(
        managed_subs[1].active_text(500_000_000).as_deref(),
        Some("こんにちは")
    );
}
