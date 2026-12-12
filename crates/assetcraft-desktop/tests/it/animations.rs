use super::{
    CATALOG, Fixture,
    desktop_animation::{Animation, AnimationSession},
};
use assetcraft::{Added, Appearance, Catalog, Format, LibraryKind};
use craft::host::queue::Cancel;
use futures_executor::block_on;
use std::{
    fs,
    time::{Duration, Instant},
};

#[test]
fn animation_streams_from_both_library_kinds() {
    let mut bytes = Vec::new();
    {
        let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
        for value in [0, 255] {
            encoder
                .encode_frame(image::Frame::new(image::RgbaImage::from_pixel(
                    2,
                    1,
                    image::Rgba([value, 0, 0, 255]),
                )))
                .unwrap();
        }
    }
    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let fixture = Fixture::new();
        let package = fixture.0.join("Animation.assetcraft");
        fs::create_dir(&package).unwrap();
        let path = fixture.0.join("motion.gif");
        fs::write(&path, &bytes).unwrap();
        let (path, format) = block_on(async {
            let mut catalog = Catalog::create_with_kind(
                &package.join(CATALOG),
                "Animation",
                &Appearance::default(),
                kind,
            )
            .await
            .unwrap();
            let result = catalog.add(&[path]).await.unwrap();
            let Added::Imported(asset) = &result[0] else {
                panic!("expected import")
            };
            catalog.close().await.unwrap();
            (asset.path.clone(), asset.format)
        });
        assert_eq!(format, Format::Gif);
        let clip = Animation::prepare(&fs::read(path).unwrap(), format, 768, &Cancel::new())
            .unwrap()
            .unwrap();
        let t = &clip.timeline;
        assert_eq!(
            (t.orientation, t.loop_count, t.display_size, t.duration_ns),
            (1, 1, (2, 1), 40_000_000)
        );
        let session = AnimationSession::start(clip, 123).unwrap();
        assert_eq!(session.timeline.timestamps_ns.len(), 2);
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some((1, pixels)) = session.poll(1, false).unwrap() {
                assert_eq!(pixels.pixels[0].r(), 255);
                break;
            }
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[test]
fn vector_and_poster_layout_animations_use_the_catalog_format() {
    let json = serde_json::to_vec(&serde_json::json!({
        "v":"5.7.0", "w":32, "h":32, "fr":24, "ip":0, "op":480,
        "layers":[{"ty":1,"sw":32,"sh":32,"sc":"#ff0000","ip":1,"op":480}]
    }))
    .unwrap();
    let package = craft::lottie::zip::try_store_with_compression(
        &[
            (
                "manifest.json".into(),
                br#"{"version":"2","animations":[{"id":"clip"}]}"#.to_vec(),
            ),
            ("a/clip.json".into(), json.clone()),
        ],
        craft::lottie::zip::Compression::Deflated,
    )
    .unwrap();
    let samples = [
        ("motion.json", json, Format::Lottie, 480, 255),
        ("motion.lottie", package, Format::DotLottie, 480, 255),
        (
            "motion.png",
            super::desktop_apng::fixture(30, true, 8),
            Format::Png,
            30,
            29,
        ),
    ];
    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let fixture = Fixture::new();
        let package = fixture.0.join("Motion.assetcraft");
        fs::create_dir(&package).unwrap();
        block_on(async {
            let mut catalog = Catalog::create_with_kind(
                &package.join(CATALOG),
                "Motion",
                &Appearance::default(),
                kind,
            )
            .await
            .unwrap();
            for (name, data, format, count, last_red) in &samples {
                let path = fixture.0.join(name);
                fs::write(&path, data).unwrap();
                let result = catalog.add(&[path]).await.unwrap();
                let Added::Imported(asset) = &result[0] else {
                    panic!("expected {name} import")
                };
                assert_eq!(asset.format, *format);
                let cancel = Cancel::new();
                let clip =
                    Animation::prepare(&fs::read(&asset.path).unwrap(), asset.format, 32, &cancel)
                        .unwrap()
                        .unwrap();
                assert_eq!(clip.timeline.timestamps_ns.len(), *count);
                let mut stream = clip.stream().unwrap();
                assert_eq!(stream.read(0, &cancel).unwrap().data()[0], 0);
                assert_eq!(
                    stream.read(count - 1, &cancel).unwrap().data()[0],
                    *last_red
                );
            }
            catalog.close().await.unwrap();
        });
    }
}
