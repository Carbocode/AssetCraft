use crate::common::{CATALOG, Fixture};
use assetcraft::{
    Added, Appearance, AssetView, Catalog, DEFAULT_BACKGROUND_PDF_MAX_PAGES, LibraryKind,
    OcrEngine, OcrError, SmartFolderRules,
};
use codecsls::jpegls::{FrameInfo, Interleave, encode_interleaved};
use futures_executor::block_on;
use sqlx::Connection;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

fn make_solid_png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xffff_ffffu32;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                if crc & 1 != 0 {
                    crc = (crc >> 1) ^ 0xedb8_8320;
                } else {
                    crc >>= 1;
                }
            }
        }
        !crc
    }
    fn push_chunk(out: &mut Vec<u8>, kind: &[u8; 4], payload: &[u8]) {
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        let mut crc_input = Vec::with_capacity(4 + payload.len());
        crc_input.extend_from_slice(kind);
        crc_input.extend_from_slice(payload);
        out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
    }

    let mut raw = Vec::with_capacity((h as usize) * (1 + (w as usize) * 4));
    for _ in 0..h {
        raw.push(0);
        raw.extend(std::iter::repeat_n(rgba, w as usize).flatten());
    }

    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    std::io::Write::write_all(&mut encoder, &raw).unwrap();
    let compressed = encoder.finish().unwrap();

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.push(8);
    ihdr.push(6);
    ihdr.push(0);
    ihdr.push(0);
    ihdr.push(0);

    let mut out = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    push_chunk(&mut out, b"IHDR", &ihdr);
    push_chunk(&mut out, b"IDAT", &compressed);
    push_chunk(&mut out, b"IEND", &[]);
    out
}

fn make_native_text_pdf(text: &str) -> Vec<u8> {
    let content = format!("BT /F1 12 Tf 20 100 Td ({text}) Tj ET");
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] \
         /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>"
            .to_owned(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ),
    ];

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

struct MockOcrEngine {
    calls: AtomicUsize,
    /// Optional catalog/asset/text used to commit a competing OCR result while extraction runs.
    intervene: Option<(std::path::PathBuf, uuid::Uuid, String)>,
    /// Optional catalog whose OCR reset runs while extraction is active.
    reset_catalog: Option<std::path::PathBuf>,
}

impl MockOcrEngine {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            intervene: None,
            reset_catalog: None,
        }
    }

    fn with_intervention(catalog: std::path::PathBuf, asset: uuid::Uuid, text: &str) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            intervene: Some((catalog, asset, text.to_owned())),
            reset_catalog: None,
        }
    }

    fn with_reset(catalog: std::path::PathBuf) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            intervene: None,
            reset_catalog: Some(catalog),
        }
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::Relaxed)
    }

    fn commit_intervention(&self) {
        if let Some(catalog) = &self.reset_catalog {
            std::thread::scope(|scope| {
                scope
                    .spawn(|| {
                        block_on(async {
                            let mut catalog = Catalog::open(catalog).await.unwrap();
                            catalog.reset_ocr().await.unwrap();
                            catalog.close().await.unwrap();
                        });
                    })
                    .join()
                    .unwrap();
            });
            return;
        }
        let Some((catalog, asset, text)) = &self.intervene else {
            return;
        };
        // The extraction engine runs synchronously inside the caller's executor, so commit the
        // competing result on a scoped thread with its own executor.
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    block_on(async {
                        let mut db = sqlx::SqliteConnection::connect_with(
                            &sqlx::sqlite::SqliteConnectOptions::new().filename(catalog),
                        )
                        .await
                        .unwrap();
                        sqlx::query(
                            "INSERT INTO asset_text (asset_id, ocr_text) VALUES (?, ?)
                             ON CONFLICT(asset_id) DO UPDATE SET ocr_text = excluded.ocr_text",
                        )
                        .bind(asset.as_bytes().as_slice())
                        .bind(text)
                        .execute(&mut db)
                        .await
                        .unwrap();
                        sqlx::query(
                            "INSERT INTO asset_stage_state
                             (asset_id, stage, file_size, file_mtime_ms, engine, updated_at_unix_ms)
                             VALUES (?, 'ocr', 0, 0, 'intervening', 0)
                             ON CONFLICT(asset_id, stage) DO UPDATE SET
                               engine = excluded.engine",
                        )
                        .bind(asset.as_bytes().as_slice())
                        .execute(&mut db)
                        .await
                        .unwrap();
                        sqlx::query(
                            "INSERT INTO asset_stage_revision (asset_id, stage, revision)
                             VALUES (?, 'ocr', 1)
                             ON CONFLICT(asset_id, stage) DO UPDATE SET
                               revision = asset_stage_revision.revision + 1",
                        )
                        .bind(asset.as_bytes().as_slice())
                        .execute(&mut db)
                        .await
                        .unwrap();
                        db.close().await.unwrap();
                    });
                })
                .join()
                .unwrap();
        });
    }
}

impl OcrEngine for MockOcrEngine {
    fn engine_id(&self) -> &'static str {
        "mock-ocr-v1"
    }

    fn recognize_rgb8(&self, rgb: &[u8], width: u32, height: u32) -> Result<String, OcrError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.commit_intervention();
        // Deterministic output based on first pixel red channel so we can test updates.
        if rgb.first().copied().unwrap_or(0) > 200 {
            Ok(format!("Invoice Alpha {width}x{height}"))
        } else if rgb.first().copied().unwrap_or(0) > 100 {
            Ok(format!("Updated Banner {width}x{height}"))
        } else {
            Ok(String::new())
        }
    }
}

fn phase2_ocr_and_reconcile_workflow(kind: LibraryKind) {
    block_on(async move {
        let dir = Fixture::new();
        let red_png = dir.0.join("invoice_scan.png");
        let dark_png = dir.0.join("blank_bg.png");
        let svg_file = dir.0.join("vector_icon.svg");

        fs::write(&red_png, make_solid_png(16, 12, [240, 20, 20, 255])).unwrap();
        fs::write(&dark_png, make_solid_png(16, 12, [20, 20, 20, 255])).unwrap();
        fs::write(
            &svg_file,
            b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\" height=\"10\"><rect width=\"10\" height=\"10\" fill=\"#00ff00\"/></svg>",
        )
        .unwrap();

        let catalog_path = if kind == LibraryKind::Managed {
            let package = dir.0.join("Phase2.assetcraft");
            fs::create_dir(&package).unwrap();
            package.join(CATALOG)
        } else {
            dir.0.join(CATALOG)
        };
        let mut catalog =
            Catalog::create_with_kind(&catalog_path, "Phase2 Test", &Appearance::default(), kind)
                .await
                .unwrap();

        let added = catalog
            .add(&[red_png.clone(), dark_png.clone(), svg_file.clone()])
            .await
            .unwrap();
        let mut ids = Vec::new();
        let mut asset_paths = Vec::new();
        for item in added {
            match item {
                Added::Imported(asset) => {
                    ids.push(asset.id);
                    asset_paths.push(asset.path);
                }
                other => panic!("expected Imported, got {other:?}"),
            }
        }
        let red_id = ids[0];
        let dark_id = ids[1];
        let red_stored_path = asset_paths[0].clone();

        // Phase 1 indexing first.
        assert_eq!(catalog.unindexed_count().await.unwrap(), 3);
        assert_eq!(catalog.index_unindexed(10).await.unwrap(), 3);
        assert_eq!(catalog.unindexed_count().await.unwrap(), 0);

        // Only the 2 raster PNGs should be OCR-eligible (SVG is skipped by policy 4A).
        assert_eq!(catalog.ocr_pending_count().await.unwrap(), 2);

        let engine = MockOcrEngine::new();
        let processed = catalog
            .ocr_unindexed(&engine, 10, DEFAULT_BACKGROUND_PDF_MAX_PAGES)
            .await
            .unwrap();
        assert_eq!(processed, 2);
        assert_eq!(catalog.ocr_pending_count().await.unwrap(), 0);
        assert_eq!(engine.call_count(), 2);

        // Extracted OCR text is stored, engine recorded, and searchable via FTS5.
        let red_text = catalog.asset_text(red_id).await.unwrap();
        assert_eq!(red_text.ocr_text, "Invoice Alpha 16x12");
        assert_eq!(
            catalog.asset_ocr_engine(red_id).await.unwrap().as_deref(),
            Some("mock-ocr-v1")
        );
        // Dark PNG yielded empty OCR text, yet its OCR stage is marked done so it isn't re-run.
        let dark_text = catalog.asset_text(dark_id).await.unwrap();
        assert!(dark_text.ocr_text.is_empty());
        assert_eq!(
            catalog.asset_ocr_engine(dark_id).await.unwrap().as_deref(),
            Some("mock-ocr-v1")
        );

        let found = catalog.find("Alpha").await.unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, red_id);

        // `has_text` filter works both via SmartFolderRules (5F) and query syntax.
        let with_text = catalog
            .find_filtered_with_rules(
                AssetView::All,
                "",
                None,
                true,
                Some(&SmartFolderRules {
                    has_text: Some(true),
                    ..Default::default()
                }),
            )
            .await
            .unwrap();
        assert_eq!(with_text.len(), 1);
        assert_eq!(with_text[0].0.id, red_id);

        let has_text_query = catalog.find("has:text").await.unwrap();
        assert_eq!(has_text_query.len(), 1);
        assert_eq!(has_text_query[0].id, red_id);

        // Reconcile on unmodified files reports zero stale assets.
        let clean = catalog.reconcile_library().await.unwrap();
        assert_eq!(clean.checked, 3);
        assert_eq!(clean.stale_metadata, 0);
        assert_eq!(clean.stale_ocr, 0);

        // Modify the stored image on disk (different size & content) — works identically on Linked & Managed!
        fs::write(&red_stored_path, make_solid_png(24, 18, [150, 80, 20, 255])).unwrap();
        let report = catalog.reconcile_library().await.unwrap();
        assert_eq!(report.checked, 3);
        assert_eq!(report.stale_metadata, 1);
        assert_eq!(report.stale_ocr, 1);
        assert_eq!(catalog.unindexed_count().await.unwrap(), 1);
        assert_eq!(catalog.ocr_pending_count().await.unwrap(), 1);

        // Re-running both stages refreshes metadata + OCR + FTS5.
        assert_eq!(catalog.index_unindexed(10).await.unwrap(), 1);
        assert_eq!(
            catalog
                .ocr_unindexed(&engine, 10, DEFAULT_BACKGROUND_PDF_MAX_PAGES)
                .await
                .unwrap(),
            1
        );
        let refreshed_meta = catalog.asset_meta(red_id).await.unwrap().unwrap();
        assert_eq!(refreshed_meta.width, Some(24));
        assert_eq!(refreshed_meta.height, Some(18));
        let refreshed_text = catalog.asset_text(red_id).await.unwrap();
        assert_eq!(refreshed_text.ocr_text, "Updated Banner 24x18");
        assert!(catalog.find("Alpha").await.unwrap().is_empty());
        assert_eq!(catalog.find("Updated Banner").await.unwrap().len(), 1);

        // Reset OCR clears OCR text & stage markers without touching Phase 1 metadata.
        catalog.reset_ocr().await.unwrap();
        assert_eq!(catalog.ocr_pending_count().await.unwrap(), 2);
        assert_eq!(catalog.unindexed_count().await.unwrap(), 0);
        assert!(
            catalog
                .asset_text(red_id)
                .await
                .unwrap()
                .ocr_text
                .is_empty()
        );

        catalog.close().await.unwrap();
    });
}

#[test]
fn phase2_ocr_and_reconcile_linked() {
    phase2_ocr_and_reconcile_workflow(LibraryKind::Linked);
}

#[test]
fn phase2_ocr_and_reconcile_managed() {
    phase2_ocr_and_reconcile_workflow(LibraryKind::Managed);
}

#[test]
fn bounded_forced_ocr_is_resumable_and_advances_past_missing_originals() {
    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let fixture = Fixture::new();
        let catalog_path = if kind == LibraryKind::Managed {
            let pkg = fixture.0.join("ForcedOcr.assetcraft");
            fs::create_dir(&pkg).unwrap();
            pkg.join(CATALOG)
        } else {
            fixture.0.join(CATALOG)
        };
        let img1 = fixture.0.join("older_receipt.png");
        let img2 = fixture.0.join("newer_poster.png");
        fs::write(&img1, make_solid_png(16, 16, [200, 10, 10, 255])).unwrap();
        fs::write(&img2, make_solid_png(20, 12, [150, 10, 10, 255])).unwrap();

        let engine = MockOcrEngine::new();
        block_on(async {
            let mut catalog = Catalog::create_with_kind(
                &catalog_path,
                "Forced OCR Test",
                &Appearance::default(),
                kind,
            )
            .await
            .unwrap();
            let a1 = catalog.add(std::slice::from_ref(&img1)).await.unwrap();
            let id1 = match &a1[0] {
                Added::Imported(a) => a.id,
                other => panic!("unexpected {other:?}"),
            };
            let a2 = catalog.add(std::slice::from_ref(&img2)).await.unwrap();
            let id2 = match &a2[0] {
                Added::Imported(a) => a.id,
                other => panic!("unexpected {other:?}"),
            };

            // Initial OCR on both images.
            assert_eq!(
                catalog
                    .ocr_unindexed(&engine, 10, DEFAULT_BACKGROUND_PDF_MAX_PAGES)
                    .await
                    .unwrap(),
                2
            );
            assert_eq!(catalog.ocr_pending_count().await.unwrap(), 0);

            // Bounded forced OCR (`limit=1`): refreshes 1 image, reports `remaining == 1`,
            // preserves the other image's existing OCR text until replacement succeeds,
            // and a normal non-forced follow-up finishes the remaining image.
            assert_eq!(
                catalog
                    .ocr_batch(&engine, 1, DEFAULT_BACKGROUND_PDF_MAX_PAGES, true)
                    .await
                    .unwrap(),
                1
            );
            assert_eq!(catalog.ocr_pending_count().await.unwrap(), 1);
            // Both assets still have non-empty OCR text while one awaits refresh.
            assert!(!catalog.asset_text(id1).await.unwrap().ocr_text.is_empty());
            assert!(!catalog.asset_text(id2).await.unwrap().ocr_text.is_empty());

            // Normal non-forced follow-up finishes the second image!
            assert_eq!(
                catalog
                    .ocr_unindexed(&engine, 1, DEFAULT_BACKGROUND_PDF_MAX_PAGES)
                    .await
                    .unwrap(),
                1
            );
            assert_eq!(catalog.ocr_pending_count().await.unwrap(), 0);

            // Linked-only: a missing newest original must NOT block metadata indexing or OCR
            // of older readable assets.
            if kind == LibraryKind::Linked {
                let missing = fixture.0.join("vanished_newest.png");
                fs::write(&missing, make_solid_png(16, 16, [50, 50, 50, 255])).unwrap();
                let a3 = catalog.add(std::slice::from_ref(&missing)).await.unwrap();
                let _id3 = match &a3[0] {
                    Added::Imported(a) => a.id,
                    other => panic!("unexpected {other:?}"),
                };
                fs::remove_file(&missing).unwrap();
                catalog.mark_ocr_stale().await.unwrap();
                // Even with limit=1, metadata indexing & OCR skip the missing newest file and
                // process an older readable asset!
                assert_eq!(catalog.index_unindexed(1).await.unwrap(), 1);
                assert_eq!(
                    catalog
                        .ocr_unindexed(&engine, 1, DEFAULT_BACKGROUND_PDF_MAX_PAGES)
                        .await
                        .unwrap(),
                    1
                );
            }

            catalog.close().await.unwrap();
        });
    }
}

#[test]
fn bounded_forced_ocr_keeps_native_text_pdfs_resumable() {
    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let fixture = Fixture::new();
        let catalog_path = if kind == LibraryKind::Managed {
            let pkg = fixture.0.join("ForcedPdf.assetcraft");
            fs::create_dir(&pkg).unwrap();
            pkg.join(CATALOG)
        } else {
            fixture.0.join(CATALOG)
        };
        let pdf = fixture.0.join("older_native.pdf");
        let image = fixture.0.join("newer_scan.png");
        fs::write(
            &pdf,
            make_native_text_pdf("Native invoice text from the older receipt document"),
        )
        .unwrap();
        fs::write(&image, make_solid_png(16, 16, [240, 10, 10, 255])).unwrap();

        let engine = MockOcrEngine::new();
        block_on(async {
            let mut catalog = Catalog::create_with_kind(
                &catalog_path,
                "Forced PDF",
                &Appearance::default(),
                kind,
            )
            .await
            .unwrap();
            let pdf_asset = catalog.add(std::slice::from_ref(&pdf)).await.unwrap();
            let (pdf_id, pdf_stored) = match &pdf_asset[0] {
                Added::Imported(a) => (a.id, a.path.clone()),
                other => panic!("unexpected {other:?}"),
            };
            // Import the image strictly later so the bounded newest-first batch picks it.
            std::thread::sleep(std::time::Duration::from_millis(5));
            let image_asset = catalog.add(std::slice::from_ref(&image)).await.unwrap();
            let image_id = match &image_asset[0] {
                Added::Imported(a) => a.id,
                other => panic!("unexpected {other:?}"),
            };
            assert_eq!(catalog.index_unindexed(10).await.unwrap(), 2);

            let native = catalog.asset_text(pdf_id).await.unwrap().native_text;
            assert!(
                native.chars().filter(|c| !c.is_whitespace()).count()
                    >= assetcraft::PDF_NATIVE_TEXT_MIN_CHARS,
                "test PDF must carry extractable native text: {native:?}"
            );

            // Normal OCR skips the native-text PDF and only processes the raster image.
            assert_eq!(catalog.ocr_pending_count().await.unwrap(), 1);
            assert_eq!(
                catalog
                    .ocr_unindexed(&engine, 10, DEFAULT_BACKGROUND_PDF_MAX_PAGES)
                    .await
                    .unwrap(),
                1
            );
            assert_eq!(catalog.ocr_pending_count().await.unwrap(), 0);
            assert!(
                catalog
                    .asset_text(pdf_id)
                    .await
                    .unwrap()
                    .ocr_text
                    .is_empty()
            );

            // A bounded forced run refreshes only the newest image, but the PDF must stay in the
            // remaining count and be reachable by a normal follow-up.
            assert_eq!(
                catalog
                    .ocr_batch(&engine, 1, DEFAULT_BACKGROUND_PDF_MAX_PAGES, true)
                    .await
                    .unwrap(),
                1
            );
            assert!(
                catalog
                    .asset_text(pdf_id)
                    .await
                    .unwrap()
                    .ocr_text
                    .is_empty(),
                "bounded forced run must defer the native-text PDF"
            );
            assert_eq!(
                catalog.ocr_pending_count().await.unwrap(),
                1,
                "deferred native-text PDF must remain pending after a bounded forced run"
            );
            // Refresh intent lives outside engine provenance: the image keeps its real engine
            // and the never-OCR'd PDF still reports no engine.
            assert_eq!(
                catalog.asset_ocr_engine(image_id).await.unwrap().as_deref(),
                Some("mock-ocr-v1")
            );
            assert_eq!(catalog.asset_ocr_engine(pdf_id).await.unwrap(), None);

            // Modifying the pending PDF invalidates its old output but must not silently drop
            // the forced-refresh intent while a bounded run still owes work.
            std::thread::sleep(std::time::Duration::from_millis(5));
            let mut changed = fs::read(&pdf_stored).unwrap();
            let marker = changed.windows(5).position(|w| w == b"older").unwrap();
            changed[marker..marker + 5].copy_from_slice(b"newer");
            fs::write(&pdf_stored, &changed).unwrap();
            let reconciled = catalog.reconcile_library().await.unwrap();
            assert_eq!(reconciled.stale_ocr, 1);
            // Restore native text so the pending check cannot pass merely because reconcile
            // cleared it; only a preserved refresh marker keeps this PDF pending.
            catalog.index_asset(pdf_id).await.unwrap();
            let restored = catalog.asset_text(pdf_id).await.unwrap().native_text;
            assert!(
                restored.chars().filter(|c| !c.is_whitespace()).count()
                    >= assetcraft::PDF_NATIVE_TEXT_MIN_CHARS
            );
            assert_eq!(
                catalog.ocr_pending_count().await.unwrap(),
                1,
                "reconcile must preserve unfinished forced-refresh work"
            );

            // A zero page limit must not acknowledge the forced refresh without inspecting any
            // page, through either the batch or the single-asset path.
            assert!(
                catalog.ocr_unindexed(&engine, 1, 0).await.is_err(),
                "zero-page batch must not complete pending PDF OCR"
            );
            assert_eq!(catalog.ocr_pending_count().await.unwrap(), 1);
            assert!(
                catalog.ocr_asset(pdf_id, &engine, 0, false).await.is_err(),
                "zero-page single-asset OCR must not complete pending PDF OCR"
            );
            assert_eq!(catalog.ocr_pending_count().await.unwrap(), 1);

            // A normal single-asset request must honor the pending forced refresh and run
            // scanned OCR despite the PDF's native text.
            let direct = catalog
                .ocr_asset(pdf_id, &engine, DEFAULT_BACKGROUND_PDF_MAX_PAGES, false)
                .await
                .unwrap();
            assert!(!direct.is_empty());
            assert_eq!(catalog.ocr_pending_count().await.unwrap(), 0);
            let forced_text = catalog.asset_text(pdf_id).await.unwrap().ocr_text;
            assert!(
                !forced_text.is_empty(),
                "forced single-asset refresh must replace the PDF's skipped result"
            );

            // A later ordinary single-asset request must report the existing text and must not
            // replace it with an empty skip result.
            let returned = catalog
                .ocr_asset(pdf_id, &engine, DEFAULT_BACKGROUND_PDF_MAX_PAGES, false)
                .await
                .unwrap();
            assert_eq!(returned, forced_text.trim());
            assert_eq!(
                catalog.asset_text(pdf_id).await.unwrap().ocr_text,
                forced_text
            );

            // A full OCR reset must keep native-text PDFs in the pending set instead of
            // silently completing them with the ordinary native-text skip rule.
            catalog.reset_ocr().await.unwrap();
            assert!(
                catalog
                    .asset_text(pdf_id)
                    .await
                    .unwrap()
                    .ocr_text
                    .is_empty()
            );
            assert_eq!(
                catalog.ocr_pending_count().await.unwrap(),
                2,
                "reset must leave both OCR-eligible assets (image and native PDF) pending"
            );

            catalog.close().await.unwrap();
        });
    }
}

#[test]
fn ocr_reset_invalidates_in_flight_extraction() {
    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let fixture = Fixture::new();
        let image = fixture.0.join("scan.png");
        fs::write(&image, make_solid_png(16, 16, [240, 10, 10, 255])).unwrap();
        let engine = MockOcrEngine::new();
        block_on(async {
            let path = if kind == LibraryKind::Managed {
                let pkg = fixture.0.join("ResetOcr.assetcraft");
                fs::create_dir(&pkg).unwrap();
                pkg.join(CATALOG)
            } else {
                fixture.0.join(CATALOG)
            };
            let mut catalog =
                Catalog::create_with_kind(&path, "Reset OCR", &Appearance::default(), kind)
                    .await
                    .unwrap();
            let added = catalog.add(std::slice::from_ref(&image)).await.unwrap();
            let id = match &added[0] {
                Added::Imported(a) => a.id,
                other => panic!("unexpected {other:?}"),
            };
            catalog.index_unindexed(10).await.unwrap();
            catalog
                .ocr_unindexed(&engine, 1, DEFAULT_BACKGROUND_PDF_MAX_PAGES)
                .await
                .unwrap();
            assert!(!catalog.asset_text(id).await.unwrap().ocr_text.is_empty());

            // A reset commits while extraction is still running; its cleared state must win.
            let resetting = MockOcrEngine::with_reset(path.clone());
            let returned = catalog
                .ocr_asset(id, &resetting, DEFAULT_BACKGROUND_PDF_MAX_PAGES, false)
                .await
                .unwrap();
            assert_eq!(returned, "");
            assert!(catalog.asset_text(id).await.unwrap().ocr_text.is_empty());
            assert_eq!(catalog.ocr_pending_count().await.unwrap(), 1);

            // The batch path must also refuse to republish after an intervening reset.
            assert_eq!(
                catalog
                    .ocr_unindexed(&resetting, 1, DEFAULT_BACKGROUND_PDF_MAX_PAGES)
                    .await
                    .unwrap(),
                0
            );
            assert!(catalog.asset_text(id).await.unwrap().ocr_text.is_empty());
            assert_eq!(catalog.ocr_pending_count().await.unwrap(), 1);
            catalog.close().await.unwrap();
        });
    }
}

#[test]
fn ocr_does_not_overwrite_a_newer_committed_result() {
    let fixture = Fixture::new();
    let image = fixture.0.join("scan.png");
    fs::write(&image, make_solid_png(16, 16, [240, 10, 10, 255])).unwrap();
    let engine = MockOcrEngine::new();
    block_on(async {
        let path = fixture.0.join(CATALOG);
        let mut catalog = Catalog::create(&path, "Superseded OCR").await.unwrap();
        let added = catalog.add(std::slice::from_ref(&image)).await.unwrap();
        let id = match &added[0] {
            Added::Imported(a) => a.id,
            other => panic!("unexpected {other:?}"),
        };
        catalog.index_unindexed(10).await.unwrap();
        catalog
            .ocr_unindexed(&engine, 1, DEFAULT_BACKGROUND_PDF_MAX_PAGES)
            .await
            .unwrap();

        // Extraction commits a competing result through another connection while our call is
        // still running; the late write must lose.
        let intervening = MockOcrEngine::with_intervention(path.clone(), id, "newer result");
        let returned = catalog
            .ocr_asset(id, &intervening, DEFAULT_BACKGROUND_PDF_MAX_PAGES, false)
            .await
            .unwrap();
        assert_eq!(returned, "newer result");
        assert_eq!(
            catalog.asset_text(id).await.unwrap().ocr_text,
            "newer result"
        );

        // Control: no intervening commit (only our own older stage exists) must publish.
        let returned = catalog
            .ocr_asset(id, &engine, DEFAULT_BACKGROUND_PDF_MAX_PAGES, false)
            .await
            .unwrap();
        assert_eq!(returned, "Invoice Alpha 16x16");
        assert_eq!(
            catalog.asset_text(id).await.unwrap().ocr_text,
            "Invoice Alpha 16x16"
        );

        // Same conflict through the batch path, with a refresh marker making it selectable.
        catalog.mark_ocr_stale().await.unwrap();
        let intervening_batch = MockOcrEngine::with_intervention(path.clone(), id, "batch newer");
        assert_eq!(
            catalog
                .ocr_unindexed(&intervening_batch, 1, DEFAULT_BACKGROUND_PDF_MAX_PAGES)
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            catalog.asset_text(id).await.unwrap().ocr_text,
            "batch newer"
        );
        assert_eq!(catalog.ocr_pending_count().await.unwrap(), 1);
        // Control: the same pending refresh without interference completes normally.
        assert_eq!(
            catalog
                .ocr_unindexed(&engine, 1, DEFAULT_BACKGROUND_PDF_MAX_PAGES)
                .await
                .unwrap(),
            1
        );
        assert_eq!(catalog.ocr_pending_count().await.unwrap(), 0);
        catalog.close().await.unwrap();
    });
}

#[test]
fn ocr_reads_line_and_sample_interleaved_jpeg_ls() {
    block_on(async {
        for kind in [LibraryKind::Linked, LibraryKind::Managed] {
            let dir = Fixture::new();
            let package = dir.0.join("Ocr.assetcraft");
            fs::create_dir(&package).unwrap();
            let catalog_path = if kind == LibraryKind::Managed {
                package.join(CATALOG)
            } else {
                dir.0.join(CATALOG)
            };

            let line_path = dir.0.join("line-interleaved.jls");
            let sample_path = dir.0.join("sample-interleaved.jls");
            let frame = FrameInfo {
                width: 16,
                height: 12,
                bits_per_sample: 8,
                components: 3,
            };
            let pixels = [240, 20, 100].repeat(frame.width as usize * frame.height as usize);
            fs::write(
                &line_path,
                encode_interleaved(frame, Interleave::Line, &pixels).unwrap(),
            )
            .unwrap();

            let frame = FrameInfo {
                bits_per_sample: 12,
                ..frame
            };
            let pixels: Vec<_> = std::iter::repeat_n(
                [3000u16, 300, 1800],
                frame.width as usize * frame.height as usize,
            )
            .flatten()
            .flat_map(u16::to_le_bytes)
            .collect();
            fs::write(
                &sample_path,
                encode_interleaved(frame, Interleave::Sample, &pixels).unwrap(),
            )
            .unwrap();

            let mut catalog =
                Catalog::create_with_kind(&catalog_path, "OCR test", &Appearance::default(), kind)
                    .await
                    .unwrap();
            let added = catalog.add(&[line_path, sample_path]).await.unwrap();
            let [Added::Imported(line), Added::Imported(sample)] = added.as_slice() else {
                panic!("expected both JPEG-LS fixtures to be imported: {added:?}");
            };
            let engine = MockOcrEngine::new();
            let report = catalog
                .ocr_batch_report(&engine, 8, DEFAULT_BACKGROUND_PDF_MAX_PAGES, false)
                .await
                .unwrap();
            assert_eq!((report.processed, report.skipped), (2, 0));
            assert_eq!(report.first_skip, None);
            assert_eq!(catalog.ocr_pending_count().await.unwrap(), 0);
            assert_eq!(engine.call_count(), 2);
            assert_eq!(
                catalog.asset_text(line.id).await.unwrap().ocr_text,
                "Invoice Alpha 16x12"
            );
            assert_eq!(
                catalog.asset_text(sample.id).await.unwrap().ocr_text,
                "Updated Banner 16x12"
            );
            catalog.close().await.unwrap();
        }
    });
}

#[test]
fn malformed_interleaved_jpeg_ls_is_reported_without_holding_up_readable_assets() {
    block_on(async {
        for kind in [LibraryKind::Linked, LibraryKind::Managed] {
            let dir = Fixture::new();
            let package = dir.0.join("Ocr.assetcraft");
            fs::create_dir(&package).unwrap();
            let catalog_path = if kind == LibraryKind::Managed {
                package.join(CATALOG)
            } else {
                dir.0.join(CATALOG)
            };
            let readable = dir.0.join("readable.png");
            fs::write(&readable, make_solid_png(16, 12, [240, 20, 20, 255])).unwrap();
            // These streams declare line/sample interleaving but have no compressed samples.
            let mut paths = vec![readable];
            for ilv in [1, 2] {
                let path = dir.0.join(format!("interleaved-{ilv}.jls"));
                fs::write(
                    &path,
                    [
                        0xff, 0xd8, 0xff, 0xf7, 0, 17, 8, 0, 8, 0, 8, 3, 1, 0x11, 0, 2, 0x11, 0, 3,
                        0x11, 0, 0xff, 0xda, 0, 12, 3, 1, 0, 2, 0, 3, 0, 0, ilv, 0, 0xff, 0xd9,
                    ],
                )
                .unwrap();
                paths.push(path);
            }
            let mut catalog =
                Catalog::create_with_kind(&catalog_path, "OCR test", &Appearance::default(), kind)
                    .await
                    .unwrap();
            let added = catalog.add(&paths).await.unwrap();
            let [
                Added::Imported(readable),
                Added::Imported(line),
                Added::Imported(sample),
            ] = added.as_slice()
            else {
                panic!("expected all OCR fixtures to be imported: {added:?}");
            };

            let mut skip_ids = std::collections::HashSet::new();
            let engine = MockOcrEngine::new();
            let report = catalog
                .ocr_unindexed_report(&engine, 8, DEFAULT_BACKGROUND_PDF_MAX_PAGES, &mut skip_ids)
                .await
                .unwrap();
            assert_eq!(report.processed, 1);
            assert_eq!(report.skipped, 2);
            let detail = report.first_skip.unwrap();
            assert!(detail.contains("interleaved-") && detail.contains("JPEG-LS"));
            assert!(detail.contains("Could not decode OCR input"));
            assert!(skip_ids.contains(&line.id) && skip_ids.contains(&sample.id));
            assert_eq!(catalog.ocr_pending_count().await.unwrap(), 2);
            assert!(
                catalog
                    .asset_text(readable.id)
                    .await
                    .unwrap()
                    .ocr_text
                    .contains("Invoice Alpha")
            );

            let end = catalog
                .ocr_unindexed_report(&engine, 8, DEFAULT_BACKGROUND_PDF_MAX_PAGES, &mut skip_ids)
                .await
                .unwrap();
            assert_eq!((end.processed, end.skipped), (0, 0));
            let retry = catalog
                .ocr_batch_report(&engine, 8, DEFAULT_BACKGROUND_PDF_MAX_PAGES, false)
                .await
                .unwrap();
            assert_eq!((retry.processed, retry.skipped), (0, 2));
            catalog.close().await.unwrap();
        }
    });
}
