#![allow(unused_imports)]

use assetcraft::{AssetView, Catalog, Format};
use craft::image_codecs::{self, ChannelLayout, EncodeOptions, Image};
use futures_executor::block_on;
use sha2::{Digest, Sha256};
use sqlx::Connection;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
use std::ffi::{OsStr, OsString};
use std::fs;
#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};
use uuid::Uuid;

const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x00, 0x00, 0x00, 0x00, 0x3a, 0x7e, 0x9b,
    0x55, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x70, 0x03, 0x00, 0x00,
    0x48, 0x00, 0x47, 0xe6, 0xdf, 0xdc, 0x2f, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];

const CATALOG: &str = "catalog.sqlite";

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("assetcraft-test-{}", Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }

    fn create(&self) -> String {
        block_on(async {
            let catalog = Catalog::create(&self.0.join(CATALOG), "Fixture library")
                .await
                .unwrap();
            let id = catalog.library().id;
            catalog.close().await.unwrap();
            format!(
                "created	{id}
"
            )
        })
    }

    fn ok(&self, args: &[&str]) -> String {
        match args {
            ["add", catalog, files @ ..] => block_on(async {
                let mut catalog = Catalog::open(&self.0.join(catalog)).await.unwrap();
                let paths: Vec<PathBuf> = files.iter().map(|p| self.0.join(p)).collect();
                let outcomes = catalog.add(&paths).await.unwrap();
                catalog.close().await.unwrap();
                let mut out = String::new();
                for outcome in outcomes {
                    match outcome {
                        assetcraft::Added::Imported(asset) => {
                            out.push_str(&format!(
                                "imported	{}	{}
",
                                asset.id,
                                asset.format.as_str()
                            ));
                        }
                        assetcraft::Added::Existing(asset) => {
                            out.push_str(&format!(
                                "existing	{}	{}
",
                                asset.id,
                                asset.format.as_str()
                            ));
                        }
                        assetcraft::Added::Rejected { path, error } => {
                            out.push_str(&format!(
                                "rejected	{}	{error}
",
                                path.display()
                            ));
                        }
                    }
                }
                out
            }),
            ["find", catalog, query] => block_on(async {
                let mut catalog = Catalog::open(&self.0.join(catalog)).await.unwrap();
                let assets = catalog.find(query).await.unwrap();
                catalog.close().await.unwrap();
                let mut out = String::new();
                for asset in assets {
                    let availability = if asset.path.is_file() {
                        "available"
                    } else {
                        "unavailable"
                    };
                    out.push_str(&format!(
                        "{}	{}	{}	{:?}	{:?}
",
                        asset.id,
                        asset.format.as_str(),
                        availability,
                        asset.display_name,
                        asset.path
                    ));
                }
                out
            }),
            other => panic!("unsupported desktop test fixture command: {other:?}"),
        }
    }

    fn write(&self, path: impl AsRef<Path>, bytes: &[u8]) {
        fs::write(self.0.join(path), bytes).unwrap();
    }

    async fn execute_sql(&self, sql: &'static str) {
        let options = SqliteConnectOptions::new().filename(self.0.join(CATALOG));
        let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
        sqlx::raw_sql(sql).execute(&mut connection).await.unwrap();
        connection.close().await.unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[path = "../../src/desktop_audio.rs"]
mod desktop_audio;

#[path = "../../src/desktop_documents.rs"]
mod desktop_documents;

#[path = "../../src/desktop_extra.rs"]
mod desktop_extra;

#[path = "../../src/desktop_textures.rs"]
mod desktop_textures;

#[path = "../../src/desktop_models.rs"]
mod desktop_models;

#[path = "../../src/desktop_video.rs"]
mod desktop_video;

#[path = "../../src/desktop_sound.rs"]
#[expect(
    dead_code,
    reason = "Integration tests exercise decoding without opening the default audio device"
)]
mod desktop_sound;

fn preview_pcm_for_test(
    path: &Path,
    format: Format,
    position: i64,
    offset: i64,
) -> Result<Vec<f32>, String> {
    let cancel = craft::host::queue::Cancel::new();
    let source = desktop_sound::PcmSource::open(path, format, position, offset, &cancel)?;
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
    assert!(
        waveform
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| pixel != &waveform[..4])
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
    let mut frame = Frame::new(64, 32, ChromaFormat::Yuv422, 10, false).unwrap();
    frame.y.fill(320);
    frame.cb.fill(428);
    frame.cr.fill(820);
    let packet = Encoder::new(Profile::Standard, 64, 32)
        .encode(&frame)
        .unwrap();
    let mut writer =
        Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mov)).unwrap();
    let track = writer
        .add_track(TrackConfig::new(
            SampleEntry::prores(isobmff::FourCc(*b"apcn"), 64, 32),
            1000,
        ))
        .unwrap();
    writer
        .write_sample(
            track,
            WriteSample {
                data: &packet,
                duration: 1000,
                composition_offset: 0,
                is_sync: true,
            },
        )
        .unwrap();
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

    let preview =
        desktop_video::render(File::open(source).unwrap(), Format::Mov, 32, &Cancel::new());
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
            .any(|(key, value)| *key == "Duration" && value == "0:00:01.000")
    );
    let image = preview.image.unwrap();
    assert_eq!(image.dimensions(), (32, 16));
    let pixels = image.to_rgba8();
    assert!(pixels[0] > pixels[1] && pixels[0] > pixels[2]);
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
    for (luminance, duration) in [(200, 40), (460, 80), (800, 30)] {
        frame.y.fill(luminance);
        movie
            .write_sample(
                track,
                WriteSample {
                    data: &encoder.encode(&frame).unwrap(),
                    duration,
                    composition_offset: 0,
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
    assert_eq!(stream.audio_offset(), None);
    let ready = |update| match update {
        FrameUpdate::Ready(Some(image)) => image,
        _ => panic!("expected a newly decoded frame"),
    };
    let opening = ready(stream.frame(0, true, Quality::Still, &cancel).unwrap());
    let middle = ready(
        stream
            .frame(42_000_000, false, Quality::Playback, &cancel)
            .unwrap(),
    );
    let last = ready(
        stream
            .frame(121_000_000, false, Quality::Playback, &cancel)
            .unwrap(),
    );
    assert!(opening.dimensions().0 > last.dimensions().0);
    let paused = ready(
        stream
            .frame(121_000_000, false, Quality::Still, &cancel)
            .unwrap(),
    );
    assert_eq!(paused.dimensions(), opening.dimensions());
    assert!(opening.to_rgba8()[0] < middle.to_rgba8()[0]);
    assert!(middle.to_rgba8()[0] < last.to_rgba8()[0]);
    let returned = ready(
        stream
            .frame(30_000_000, true, Quality::Still, &cancel)
            .unwrap(),
    );
    assert_eq!(returned.to_rgba8(), opening.to_rgba8());
}

#[path = "../../src/desktop_scene_render.rs"]
mod desktop_scene_render;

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
        .render(view, None, 96, Quality::Settled, &cancel)
        .unwrap()
        .to_rgba8();
    let orbit = scene
        .render(
            Orbit {
                azimuth: 135.0,
                ..view
            },
            None,
            96,
            Quality::Settled,
            &cancel,
        )
        .unwrap()
        .to_rgba8();
    assert_ne!(first, orbit);
    let larger = scene
        .render(view, None, 1024, Quality::Settled, &cancel)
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
        .render(view, Some(&environment), 96, Quality::Settled, &cancel)
        .unwrap()
        .to_rgba8();
    let rotated = scene
        .render(
            Orbit {
                environment_rotation: 90.0,
                ..view
            },
            Some(&environment),
            96,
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
        .render(dark, Some(&environment), 96, Quality::Settled, &cancel)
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
            96,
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
            .render(view, None, EDGE, Quality::Settled, &cancel)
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
        .render(perspective, None, 96, Quality::Interactive, &cancel)
        .unwrap()
        .to_rgba8();
    let settled = scene
        .render(perspective, None, 96, Quality::Settled, &cancel)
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

#[path = "../../src/desktop_movie_audio.rs"]
mod desktop_movie_audio;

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
    assert_eq!(video.audio_offset(), Some(2_000_000_000));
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
    let mut audio = desktop_movie_audio::MovieAudio::open(file, Format::Mov, &cancel).unwrap();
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
    frame.y.fill(800);
    let light = encoder.encode(&frame).unwrap();
    for i in 0..405 {
        movie
            .write_sample(
                track,
                WriteSample {
                    data: if i < 400 { &dark } else { &light },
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
    assert!(matches!(
        video.frame(target, true, Quality::Still, &cancel).unwrap(),
        FrameUpdate::Pending
    ));
    let FrameUpdate::Ready(Some(image)) =
        video.frame(target, false, Quality::Still, &cancel).unwrap()
    else {
        panic!("seek did not resume at the previous decoder cursor");
    };
    assert!(image.to_rgba8()[0] > 150);
}

#[cfg(target_os = "linux")]
#[path = "../../src/desktop_command.rs"]
mod desktop_command;
#[cfg(any(target_os = "linux", windows))]
#[path = "../../src/desktop_trash.rs"]
#[cfg_attr(
    windows,
    expect(
        dead_code,
        reason = "The native fixture leaves unrelated Recycle Bin items in place"
    )
)]
mod desktop_trash;

#[cfg(target_os = "linux")]
#[test]
fn desktop_trash_gio_round_trip() {
    const SANDBOX_BINARY: &str = "/assetcraft-trash-tests";
    let executable = std::env::current_exe().unwrap();
    if executable == Path::new(SANDBOX_BINARY) {
        exercise_isolated_gio_trash();
        println!("Isolated GIO Trash checks completed");
        return;
    }

    let sandbox = || {
        let mut command = Command::new("bwrap");
        command.args([
            "--unshare-all",
            "--die-with-parent",
            "--clearenv",
            "--setenv",
            "PATH",
            "/usr/bin",
            "--setenv",
            "HOME",
            "/tmp/assetcraft-home",
            "--setenv",
            "XDG_DATA_HOME",
            "/tmp/assetcraft-home/data",
            "--setenv",
            "XDG_RUNTIME_DIR",
            "/run",
            "--ro-bind",
            "/usr",
            "/usr",
            "--symlink",
            "usr/bin",
            "/bin",
            "--symlink",
            "usr/lib",
            "/lib",
            "--symlink",
            "usr/lib64",
            "/lib64",
            "--ro-bind",
            "/etc/passwd",
            "/etc/passwd",
            "--ro-bind",
            "/etc/group",
            "/etc/group",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--tmpfs",
            "/tmp",
            "--tmpfs",
            "/run",
            "--tmpfs",
            "/assetcraft-volume",
            "--tmpfs",
            "/assetcraft-inaccessible",
        ]);
        command
    };

    let probe = sandbox()
        .args([
            "/usr/bin/dbus-run-session",
            "--",
            "/usr/bin/gio",
            "info",
            "trash:///",
        ])
        .output();
    match probe {
        Ok(probe) if probe.status.success() => {}
        Ok(probe) => {
            eprintln!(
                "Skipping the native GIO test because its isolated backend is unavailable: {}",
                String::from_utf8_lossy(&probe.stderr)
            );
            return;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("Skipping the native GIO test because Bubblewrap is unavailable");
            return;
        }
        Err(error) => panic!("Could not start the GIO test sandbox: {error}"),
    }

    let output = sandbox()
        .arg("--ro-bind")
        .arg(executable)
        .arg(SANDBOX_BINARY)
        .args([
            "/usr/bin/dbus-run-session",
            "--",
            SANDBOX_BINARY,
            "--exact",
            "desktop_trash_gio_round_trip",
            "--nocapture",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "Isolated GIO Trash test failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("Isolated GIO Trash checks completed")
    );
}

#[cfg(target_os = "linux")]
fn exercise_isolated_gio_trash() {
    use std::os::unix::fs::PermissionsExt;

    let home = Path::new("/tmp/assetcraft-home");
    assert_eq!(std::env::var_os("HOME").as_deref(), Some(home.as_os_str()));
    assert_eq!(
        std::env::var_os("XDG_DATA_HOME").as_deref(),
        Some(home.join("data").as_os_str())
    );
    fs::create_dir(home).unwrap();
    fs::set_permissions(
        "/assetcraft-inaccessible",
        fs::Permissions::from_mode(0o000),
    )
    .unwrap();

    let name = OsString::from_vec(b"fixture with tab\tnewline\nbackslash\\and byte\xff".to_vec());
    let first_folder = home.join("first");
    let second_folder = home.join("second");
    fs::create_dir(&first_folder).unwrap();
    fs::create_dir(&second_folder).unwrap();
    let first = first_folder.join(&name);
    let second = second_folder.join(&name);
    fs::write(&first, b"first item").unwrap();
    fs::write(&second, b"second item").unwrap();
    assert!(!home.join("data/Trash").exists());
    for path in [&first, &second] {
        desktop_command::command_output(Command::new("gio").arg("trash").arg(path)).unwrap();
    }

    let listing = desktop_trash::read().unwrap();
    assert!(listing.warnings.is_empty());
    assert_eq!(listing.entries.len(), 2);
    assert!(
        listing
            .entries
            .iter()
            .all(|entry| entry.name == name.to_string_lossy())
    );
    let item = listing
        .entries
        .iter()
        .find_map(|entry| {
            entry
                .restore
                .as_ref()
                .filter(|item| item.destination == first)
        })
        .unwrap();

    fs::write(&first, b"keep existing").unwrap();
    assert_eq!(
        desktop_trash::restore(item).unwrap_err().kind(),
        std::io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(&first).unwrap(), b"keep existing");
    assert_eq!(desktop_trash::read().unwrap().entries.len(), 2);
    fs::remove_file(&first).unwrap();
    std::os::unix::fs::symlink(first_folder.join("missing"), &first).unwrap();
    assert_eq!(
        desktop_trash::restore(item).unwrap_err().kind(),
        std::io::ErrorKind::AlreadyExists
    );
    assert!(fs::symlink_metadata(&first).unwrap().is_symlink());
    fs::remove_file(&first).unwrap();
    fs::remove_dir(&first_folder).unwrap();

    desktop_trash::restore(item).unwrap();
    assert_eq!(fs::read(&first).unwrap(), b"first item");
    assert_eq!(
        desktop_trash::restore(item).unwrap_err().kind(),
        std::io::ErrorKind::Other
    );
    let remaining = desktop_trash::read().unwrap();
    assert_eq!(remaining.entries.len(), 1);
    assert_eq!(
        remaining.entries[0].restore.as_ref().unwrap().destination,
        second
    );

    let restored = home.join("restored-copy");
    fs::rename(&first, &restored).unwrap();
    fs::write(&first, b"replacement").unwrap();
    desktop_command::command_output(Command::new("gio").arg("trash").arg(&first)).unwrap();
    let error = desktop_trash::restore(item).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("item or its original location changed")
    );
    assert!(!first.exists());
    assert_eq!(desktop_trash::read().unwrap().entries.len(), 2);

    desktop_trash::empty().unwrap();
    assert!(desktop_trash::read().unwrap().entries.is_empty());
    assert_eq!(fs::read(restored).unwrap(), b"first item");
    assert!(!second.exists());

    let uid = fs::metadata(home).unwrap();
    use std::os::unix::fs::MetadataExt;
    let volume = Path::new("/assetcraft-volume");
    let root = volume.join(format!(".Trash-{}", uid.uid()));
    fs::create_dir_all(root.join("files")).unwrap();
    fs::create_dir(root.join("info")).unwrap();
    fs::write(root.join("files/stored"), b"volume fixture").unwrap();
    fs::write(
        root.join("info/stored.trashinfo"),
        b"[Trash Info]\nPath=folder/restored%20item\nDeletionDate=2026-01-01T00:00:00\n",
    )
    .unwrap();
    let listing = desktop_trash::read().unwrap();
    let item = listing.entries[0].restore.as_ref().unwrap();
    let destination = volume.join("folder/restored item");
    assert_eq!(item.destination, destination);
    desktop_trash::restore(item).unwrap();
    assert_eq!(fs::read(destination).unwrap(), b"volume fixture");
    assert!(!root.join("info/stored.trashinfo").exists());
    assert!(desktop_trash::read().unwrap().entries.is_empty());

    let target = home.join("link-target");
    let link = home.join("restore-link");
    fs::write(&target, b"target").unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();
    desktop_command::command_output(Command::new("gio").arg("trash").arg(&link)).unwrap();
    let listing = desktop_trash::read().unwrap();
    let item = listing.entries[0].restore.as_ref().unwrap();
    assert_eq!(item.destination, link);
    fs::remove_file(&target).unwrap();
    desktop_trash::restore(item).unwrap();
    assert_eq!(fs::read_link(link).unwrap(), target);
    assert!(desktop_trash::read().unwrap().entries.is_empty());
    let native_dir = home.join("native");
    let native_path = native_dir.join(OsString::from_vec(b"native-\xff".to_vec()));
    fs::create_dir(&native_dir).unwrap();
    fs::write(&native_path, b"native bytes").unwrap();
    desktop_trash::trash(&native_path).unwrap();
    assert!(!native_path.exists());
    let listing = desktop_trash::read().unwrap();
    let item = listing.entries[0].restore.as_ref().unwrap();
    assert_eq!(item.destination, native_path);
    desktop_trash::restore(item).unwrap();
    assert_eq!(fs::read(&native_path).unwrap(), b"native bytes");
    desktop_trash::trash(&native_dir).unwrap();
    desktop_trash::empty().unwrap();
    assert!(!native_dir.exists());
    assert!(desktop_trash::read().unwrap().entries.is_empty());

    let volume_file = volume.join("folder/native");
    fs::write(&volume_file, b"volume bytes").unwrap();
    desktop_trash::trash(&volume_file).unwrap();
    let listing = desktop_trash::read().unwrap();
    let item = listing.entries[0].restore.as_ref().unwrap();
    assert_eq!(item.destination, volume_file);
    desktop_trash::restore(item).unwrap();
    assert_eq!(fs::read(volume_file).unwrap(), b"volume bytes");
}

#[cfg(target_os = "linux")]
#[path = "../../src/desktop_file_transfer_linux.rs"]
mod desktop_file_transfer_linux;

#[cfg(target_os = "linux")]
#[test]
fn desktop_copy_and_move_preserve_files_links_metadata_and_existing_destinations() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::time::UNIX_EPOCH;

    let fixture = tempfile::tempdir().unwrap();
    let source = fixture.path().join("original");
    let destination = fixture.path().join("copy");
    let raw_name = OsString::from_vec(b"raw-\xFF".to_vec());
    fs::create_dir_all(source.join("nested")).unwrap();
    let file = source.join("nested").join(&raw_name);
    fs::write(&file, b"content").unwrap();
    fs::hard_link(&file, source.join("hard")).unwrap();
    symlink("missing", source.join("dangling")).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
    let timestamp = UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    fs::File::open(&file)
        .unwrap()
        .set_modified(timestamp)
        .unwrap();
    rustix::fs::lsetxattr(
        &file,
        "user.assetcraft",
        b"fixture",
        rustix::fs::XattrFlags::empty(),
    )
    .unwrap();

    desktop_file_transfer_linux::copy(&source, &destination, &|_| Ok(())).unwrap();
    let copied = destination.join("nested").join(raw_name);
    assert_eq!(fs::read(&copied).unwrap(), b"content");
    assert_eq!(
        fs::metadata(&copied).unwrap().ino(),
        fs::metadata(destination.join("hard")).unwrap().ino()
    );
    assert_eq!(
        fs::metadata(&copied).unwrap().permissions().mode() & 0o777,
        0o640
    );
    assert_eq!(
        fs::metadata(&copied).unwrap().modified().unwrap(),
        timestamp
    );
    let mut attribute = [0; 7];
    rustix::fs::lgetxattr(&copied, "user.assetcraft", &mut attribute[..]).unwrap();
    assert_eq!(&attribute, b"fixture");
    assert_eq!(
        fs::read_link(destination.join("dangling")).unwrap(),
        Path::new("missing")
    );

    let conflict = fixture.path().join("conflict");
    symlink("absent", &conflict).unwrap();
    for transfer in [
        desktop_file_transfer_linux::copy,
        desktop_file_transfer_linux::move_item,
    ] {
        assert_eq!(
            transfer(&source, &conflict, &|_| Ok(()))
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert!(source.is_dir());
        assert_eq!(fs::read_link(&conflict).unwrap(), Path::new("absent"));
    }

    let alias = fixture.path().join("alias");
    symlink(source.join("nested"), &alias).unwrap();
    let invalid = alias.join("inside");
    assert_eq!(
        desktop_file_transfer_linux::copy(&source, &invalid, &|_| Ok(()))
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::InvalidInput
    );
    assert!(!invalid.exists());
    assert_eq!(fs::read_dir(source.join("nested")).unwrap().count(), 1);
    let moved = fixture.path().join("moved");
    desktop_file_transfer_linux::move_item(&destination, &moved, &|_| Ok(())).unwrap();
    assert!(!destination.exists());
    assert!(moved.is_dir());
}

#[cfg(target_os = "linux")]
#[test]
fn desktop_cross_filesystem_move_keeps_the_original_on_failure() {
    use std::os::unix::fs::MetadataExt;

    let fixture = tempfile::tempdir().unwrap();
    let Ok(other_device) = tempfile::tempdir_in("/dev/shm") else {
        eprintln!("Cross-filesystem fixture requires a writable /dev/shm");
        return;
    };
    if fs::metadata(fixture.path()).unwrap().dev()
        == fs::metadata(other_device.path()).unwrap().dev()
    {
        eprintln!("Cross-filesystem fixture requires two distinct filesystems");
        return;
    }
    let source = fixture.path().join("source");
    let destination = other_device.path().join("destination");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("file"), b"original").unwrap();

    fs::write(&destination, b"existing").unwrap();
    assert_eq!(
        desktop_file_transfer_linux::move_item(&source, &destination, &|_| Ok(()))
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(source.join("file")).unwrap(), b"original");
    assert_eq!(fs::read(&destination).unwrap(), b"existing");
    fs::remove_file(&destination).unwrap();

    let fifo = source.join("fifo");
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &fifo,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::RUSR,
        0,
    )
    .unwrap();
    assert_eq!(
        desktop_file_transfer_linux::move_item(&source, &destination, &|_| Ok(()))
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::Unsupported
    );
    assert!(fifo.symlink_metadata().is_ok());
    assert_eq!(fs::read(source.join("file")).unwrap(), b"original");
    assert!(!destination.exists());
    assert_eq!(fs::read_dir(fixture.path()).unwrap().count(), 1);
    assert_eq!(fs::read_dir(other_device.path()).unwrap().count(), 0);

    fs::remove_file(fifo).unwrap();
    let cancel_after_copying = |bytes| {
        if bytes == 0 {
            Ok(())
        } else {
            Err(std::io::ErrorKind::Interrupted.into())
        }
    };
    assert_eq!(
        desktop_file_transfer_linux::move_item(&source, &destination, &cancel_after_copying)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::Interrupted
    );
    assert_eq!(fs::read(source.join("file")).unwrap(), b"original");
    assert!(!destination.exists());
    assert_eq!(fs::read_dir(fixture.path()).unwrap().count(), 1);
    assert_eq!(fs::read_dir(other_device.path()).unwrap().count(), 0);
    let cancel_after_reusing_original_path = |bytes| {
        if bytes == 0 {
            return Ok(());
        }
        fs::create_dir(&source)?;
        fs::write(source.join("new"), b"replacement")?;
        Err(std::io::ErrorKind::Interrupted.into())
    };
    let error = desktop_file_transfer_linux::move_item(
        &source,
        &destination,
        &cancel_after_reusing_original_path,
    )
    .unwrap_err();
    let recovery = fs::read_dir(fixture.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path != &source)
        .unwrap();
    assert!(error.to_string().contains(&recovery.display().to_string()));
    assert_eq!(fs::read(recovery.join("source/file")).unwrap(), b"original");
    assert_eq!(fs::read(source.join("new")).unwrap(), b"replacement");
    assert!(!destination.exists());
    fs::remove_dir_all(&source).unwrap();
    fs::rename(recovery.join("source"), &source).unwrap();
    fs::remove_dir(recovery).unwrap();

    desktop_file_transfer_linux::move_item(&source, &destination, &|_| Ok(())).unwrap();
    assert!(!source.exists());
    assert_eq!(fs::read(destination.join("file")).unwrap(), b"original");
    assert_eq!(fs::read_dir(fixture.path()).unwrap().count(), 0);
    assert_eq!(fs::read_dir(other_device.path()).unwrap().count(), 1);
}

#[path = "../../src/desktop_directory_watch.rs"]
mod desktop_directory_watch;

#[test]
fn desktop_directory_watch_reports_external_changes() {
    let fixture = tempfile::tempdir().unwrap();
    let mut watch = desktop_directory_watch::DirectoryWatch::default();
    let (wake, updates) = std::sync::mpsc::channel();
    watch.set_path(Some(fixture.path()), move || {
        let _ = wake.send(());
    });
    assert!(watch.take_changed());
    watch.mark_changed();
    assert!(watch.take_changed());
    fs::write(fixture.path().join("created elsewhere"), b"new").unwrap();
    updates.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(watch.take_changed());
}

#[cfg(windows)]
#[path = "../../src/desktop_trash_windows.rs"]
mod desktop_trash_windows;

#[cfg(windows)]
#[test]
#[ignore = "requires an interactive Windows Recycle Bin and a writable local volume"]
fn windows_recycle_bin_restores_folders_and_duplicate_names_without_overwriting() {
    // Every selected item originates in this unique fixture. Never empty the real Recycle Bin.
    let folder = tempfile::tempdir().unwrap();
    let first = folder.path().join("first");
    let second = folder.path().join("second");
    fs::create_dir(&first).unwrap();
    fs::create_dir(&second).unwrap();
    let first_item = first.join("same-name");
    let second_item = second.join("same-name");
    fs::create_dir(&first_item).unwrap();
    fs::write(first_item.join("nested"), b"folder data").unwrap();
    fs::write(&second_item, b"file data").unwrap();
    let copy = second.join("copy");
    desktop_trash_windows::copy(&second_item, &copy, &|_| Ok(())).unwrap();
    let moved = first.join("moved");
    desktop_trash_windows::move_item(&copy, &moved, &|_| Ok(())).unwrap();
    assert_eq!(fs::read(moved).unwrap(), b"file data");
    for path in [&first_item, &second_item] {
        desktop_trash_windows::trash(path).unwrap();
    }
    let listing = desktop_trash::read().unwrap();
    let items = listing
        .entries
        .iter()
        .filter_map(|entry| entry.restore.as_ref())
        .filter(|item| item.destination == first_item || item.destination == second_item)
        .collect::<Vec<_>>();
    assert_eq!(items.len(), 2);
    for item in items {
        fs::write(&item.destination, b"keep").unwrap();
        assert_eq!(
            desktop_trash::restore(item).unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&item.destination).unwrap(), b"keep");
        fs::remove_file(&item.destination).unwrap();
        desktop_trash::restore(item).unwrap();
    }
    assert_eq!(fs::read(first_item.join("nested")).unwrap(), b"folder data");
    assert_eq!(fs::read(second_item).unwrap(), b"file data");
}
