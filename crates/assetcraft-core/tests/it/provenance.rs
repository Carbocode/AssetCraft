use crate::common::{CATALOG, Fixture, JPEG, PNG};
use assetcraft::{
    Added, Appearance, AssetCraftIpcServer, AssetLicense, AssetView, C2PA_ISOBMFF_UUID, C2paStatus,
    Catalog, Format, LibraryKind, LicenseUpdate, SmartFolderRules, asset_moniker,
    extract_provenance_from_bytes,
};
use craft::ipc::client::{Client, HelloClient};
use craft::ipc::discovery::{Discovery, RuntimeDir};
use flate2::Compression;
use flate2::write::ZlibEncoder;
use futures_executor::block_on;
use serde_json::json;
use sqlx::Connection;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Synthetic fixture builders (pure Rust, zero external files)
// ---------------------------------------------------------------------------

fn make_box(box_type: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let total = (8 + payload.len()) as u32;
    let mut out = Vec::with_capacity(total as usize);
    out.extend_from_slice(&total.to_be_bytes());
    out.extend_from_slice(box_type);
    out.extend_from_slice(payload);
    out
}

fn make_jumd_box(uuid_prefix: &[u8; 4], label: &str) -> Vec<u8> {
    let mut payload = Vec::new();
    let mut uuid = [0u8; 16];
    uuid[0..4].copy_from_slice(uuid_prefix);
    payload.extend_from_slice(&uuid);
    payload.push(0x03); // toggles: requestable + label present
    payload.extend_from_slice(label.as_bytes());
    payload.push(0);
    make_box(b"jumd", &payload)
}

fn make_synthetic_c2pa_jumbf(
    generator: &str,
    signer: &str,
    title: &str,
    ai_generated: bool,
) -> Vec<u8> {
    let mut claim = json!({
        "claim_generator": generator,
        "dc:title": title,
        "signature_info": {
            "issuer": signer
        }
    });
    if ai_generated {
        claim["actions"] = json!([{
            "action": "c2pa.created",
            "digitalSourceType": "http://cv.iptc.org/newscodes/digitalsourcetype/trainedAlgorithmicMedia"
        }]);
    } else {
        claim["actions"] = json!([{
            "action": "c2pa.edited"
        }]);
    }
    let claim_bytes = serde_json::to_vec(&claim).unwrap();
    let mut inner = Vec::new();
    inner.extend_from_slice(&make_jumd_box(b"c2cl", "c2pa.claim"));
    inner.extend_from_slice(&make_box(b"json", &claim_bytes));
    let claim_superbox = make_box(b"jumb", &inner);

    let mut store = Vec::new();
    store.extend_from_slice(&make_jumd_box(b"c2pa", "c2pa"));
    store.extend_from_slice(&claim_superbox);
    make_box(b"jumb", &store)
}

/// Insert a PNG chunk immediately before IEND (the last 12 bytes of our 1x1 PNG fixture).
fn png_with_chunk(chunk_type: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let split = PNG.len() - 12;
    let mut out = Vec::with_capacity(PNG.len() + 12 + data.len());
    out.extend_from_slice(&PNG[..split]);
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    out.extend_from_slice(&[0u8; 4]); // CRC placeholder (not validated by metadata scanner)
    out.extend_from_slice(&PNG[split..]);
    out
}

fn png_with_text(keyword: &str, value: &str) -> Vec<u8> {
    let mut data = Vec::with_capacity(keyword.len() + 1 + value.len());
    data.extend_from_slice(keyword.as_bytes());
    data.push(0);
    data.extend_from_slice(value.as_bytes());
    png_with_chunk(b"tEXt", &data)
}

fn png_with_ztxt(keyword: &str, value: &str) -> Vec<u8> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(value.as_bytes()).unwrap();
    let compressed = encoder.finish().unwrap();
    let mut data = Vec::with_capacity(keyword.len() + 2 + compressed.len());
    data.extend_from_slice(keyword.as_bytes());
    data.push(0);
    data.push(0); // zlib compression method
    data.extend_from_slice(&compressed);
    png_with_chunk(b"zTXt", &data)
}

fn jpeg_with_app11_c2pa(jumbf: &[u8]) -> Vec<u8> {
    // Split across two APP11 JP segments to exercise multi-packet reassembly.
    let split = (jumbf.len() / 2).max(8);
    let part1 = &jumbf[..split];
    let part2 = &jumbf[split..];

    let mut out = Vec::new();
    out.extend_from_slice(&JPEG[..2]); // SOI

    // Packet 1 (Z = 1)
    let mut p1 = Vec::new();
    p1.extend_from_slice(b"JP");
    p1.extend_from_slice(&1u16.to_be_bytes()); // En = 1
    p1.extend_from_slice(&1u32.to_be_bytes()); // Z = 1
    p1.extend_from_slice(part1);
    let len1 = (p1.len() + 2) as u16;
    out.extend_from_slice(&[0xFF, 0xEB]);
    out.extend_from_slice(&len1.to_be_bytes());
    out.extend_from_slice(&p1);

    // Packet 2 (Z = 2): repeats 8-byte LBox+TBox header per JPEG XT spec
    let mut p2 = Vec::new();
    p2.extend_from_slice(b"JP");
    p2.extend_from_slice(&1u16.to_be_bytes()); // En = 1
    p2.extend_from_slice(&2u32.to_be_bytes()); // Z = 2
    p2.extend_from_slice(&jumbf[..8]);
    p2.extend_from_slice(part2);
    let len2 = (p2.len() + 2) as u16;
    out.extend_from_slice(&[0xFF, 0xEB]);
    out.extend_from_slice(&len2.to_be_bytes());
    out.extend_from_slice(&p2);

    out.extend_from_slice(&JPEG[2..]);
    out
}

fn webp_with_c2pa(jumbf: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(b"WEBP");
    body.extend_from_slice(b"C2PA");
    body.extend_from_slice(&(jumbf.len() as u32).to_le_bytes());
    body.extend_from_slice(jumbf);
    if jumbf.len() % 2 == 1 {
        body.push(0);
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn isobmff_with_c2pa(jumbf: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&make_box(b"ftyp", b"avif\0\0\0\0avifmif1"));
    let mut uuid_payload = Vec::new();
    uuid_payload.extend_from_slice(&C2PA_ISOBMFF_UUID);
    uuid_payload.extend_from_slice(&[0u8; 4]); // FullBox version/flags
    uuid_payload.extend_from_slice(jumbf);
    out.extend_from_slice(&make_box(b"uuid", &uuid_payload));
    out
}

// ---------------------------------------------------------------------------
// Pure extractor unit-level tests
// ---------------------------------------------------------------------------

#[test]
fn c2pa_extraction_across_png_jpeg_webp_isobmff_and_corrupt_inputs() {
    let jumbf_photo = make_synthetic_c2pa_jumbf(
        "PhotoCraft/1.2",
        "Craft Signing CA",
        "Studio Portrait",
        false,
    );
    let jumbf_ai = make_synthetic_c2pa_jumbf("ArtCraft/2.0", "ArtCraft AI", "Neon Skyline", true);

    // PNG caBX (non-AI)
    let png_c2pa = png_with_chunk(b"caBX", &jumbf_photo);
    let p = extract_provenance_from_bytes(&png_c2pa, Format::Png);
    assert!(p.has_c2pa);
    assert_eq!(p.c2pa_status, C2paStatus::Present);
    assert!(!p.is_ai_generated);
    assert_eq!(p.c2pa_generator, "PhotoCraft/1.2");
    assert_eq!(p.c2pa_signer, "Craft Signing CA");
    assert_eq!(p.c2pa_title, "Studio Portrait");

    // PNG caBX (AI-generated trainedAlgorithmicMedia)
    let png_ai = png_with_chunk(b"caBX", &jumbf_ai);
    let p_ai = extract_provenance_from_bytes(&png_ai, Format::Png);
    assert!(p_ai.has_c2pa);
    assert_eq!(p_ai.c2pa_status, C2paStatus::AiGenerated);
    assert!(p_ai.is_ai_generated);
    assert_eq!(p_ai.c2pa_generator, "ArtCraft/2.0");

    // JPEG APP11 multi-segment JP
    let jpg = jpeg_with_app11_c2pa(&jumbf_photo);
    let p_jpg = extract_provenance_from_bytes(&jpg, Format::Jpeg);
    assert!(p_jpg.has_c2pa);
    assert_eq!(p_jpg.c2pa_status, C2paStatus::Present);
    assert_eq!(p_jpg.c2pa_generator, "PhotoCraft/1.2");

    // WebP C2PA RIFF chunk
    let webp = webp_with_c2pa(&jumbf_ai);
    let p_webp = extract_provenance_from_bytes(&webp, Format::WebP);
    assert!(p_webp.has_c2pa);
    assert_eq!(p_webp.c2pa_status, C2paStatus::AiGenerated);
    assert!(p_webp.is_ai_generated);

    // ISOBMFF / AVIF uuid box
    let avif = isobmff_with_c2pa(&jumbf_photo);
    let p_avif = extract_provenance_from_bytes(&avif, Format::Avif);
    assert!(p_avif.has_c2pa);
    assert_eq!(p_avif.c2pa_status, C2paStatus::Present);
    assert_eq!(p_avif.c2pa_generator, "PhotoCraft/1.2");

    // Truncated / corrupt C2PA container never panics and marks `Invalid`
    let truncated_jumbf = &jumbf_photo[..12];
    let bad_png = png_with_chunk(b"caBX", truncated_jumbf);
    let p_bad = extract_provenance_from_bytes(&bad_png, Format::Png);
    assert!(p_bad.has_c2pa);
    assert_eq!(p_bad.c2pa_status, C2paStatus::Invalid);

    // Completely garbage / truncated bytes never panic
    let p_empty = extract_provenance_from_bytes(&[], Format::Png);
    assert!(!p_empty.has_c2pa);
    assert_eq!(p_empty.c2pa_status, C2paStatus::None);
    let p_garbage = extract_provenance_from_bytes(
        &[0xFF, 0xD8, 0xFF, 0xEB, 0x00, 0x04, b'J', b'P'],
        Format::Jpeg,
    );
    assert!(p_garbage.has_c2pa);
    assert_eq!(p_garbage.c2pa_status, C2paStatus::Invalid);
}

#[test]
fn ai_generation_metadata_extraction_a1111_comfyui_invokeai_and_ztxt() {
    let a1111_params = "cyberpunk street market at dusk, volumetric rain\n\
        Negative prompt: blurry, lowres, watermark\n\
        Steps: 28, Sampler: DPM++ 2M Karras, CFG scale: 7.5, Seed: 424242, Size: 1024x1024, Model: sd_xl_base_1.0";
    let png_a1111 = png_with_text("parameters", a1111_params);
    let prov = extract_provenance_from_bytes(&png_a1111, Format::Png);
    assert!(prov.is_ai_generated);
    assert_eq!(prov.ai_generator, "Automatic1111");
    assert_eq!(prov.ai_model, "sd_xl_base_1.0");
    assert_eq!(
        prov.ai_prompt,
        "cyberpunk street market at dusk, volumetric rain"
    );
    assert_eq!(prov.ai_negative_prompt, "blurry, lowres, watermark");
    assert_eq!(prov.ai_seed, "424242");
    assert_eq!(prov.ai_steps, Some(28));
    assert_eq!(prov.ai_cfg_scale, Some(7.5));
    assert_eq!(prov.ai_sampler, "DPM++ 2M Karras");

    // Compressed zTXt A1111 parameters
    let png_ztxt = png_with_ztxt("parameters", a1111_params);
    let prov_z = extract_provenance_from_bytes(&png_ztxt, Format::Png);
    assert!(prov_z.is_ai_generated);
    assert_eq!(prov_z.ai_seed, "424242");
    assert_eq!(prov_z.ai_model, "sd_xl_base_1.0");

    // ComfyUI prompt JSON
    let comfy_json = json!({
        "3": {
            "class_type": "KSampler",
            "inputs": {
                "seed": 987654321,
                "steps": 20,
                "cfg": 6.0,
                "sampler_name": "euler",
                "positive": ["6", 0],
                "negative": ["7", 0]
            }
        },
        "4": {
            "class_type": "CheckpointLoaderSimple",
            "inputs": { "ckpt_name": "flux1-dev.safetensors" }
        },
        "6": {
            "class_type": "CLIPTextEncode",
            "inputs": { "text": "isometric ceramic coffee shop, sunlit" }
        },
        "7": {
            "class_type": "CLIPTextEncode",
            "inputs": { "text": "distorted text" }
        }
    });
    let png_comfy = png_with_text("prompt", &comfy_json.to_string());
    let prov_c = extract_provenance_from_bytes(&png_comfy, Format::Png);
    assert!(prov_c.is_ai_generated);
    assert_eq!(prov_c.ai_generator, "ComfyUI");
    assert_eq!(prov_c.ai_model, "flux1-dev.safetensors");
    assert_eq!(prov_c.ai_prompt, "isometric ceramic coffee shop, sunlit");
    assert_eq!(prov_c.ai_negative_prompt, "distorted text");
    assert_eq!(prov_c.ai_seed, "987654321");
    assert_eq!(prov_c.ai_steps, Some(20));
    assert_eq!(prov_c.ai_cfg_scale, Some(6.0));
    assert_eq!(prov_c.ai_sampler, "euler");

    // InvokeAI metadata JSON
    let invoke_json = json!({
        "positive_prompt": "alpine lake reflection",
        "negative_prompt": "fog",
        "seed": 777,
        "steps": 35,
        "cfg_scale": 5.5,
        "scheduler": "dpmpp_2m",
        "model": { "name": "juggernaut_xl" }
    });
    let png_invoke = png_with_text("invokeai_metadata", &invoke_json.to_string());
    let prov_i = extract_provenance_from_bytes(&png_invoke, Format::Png);
    assert!(prov_i.is_ai_generated);
    assert_eq!(prov_i.ai_generator, "InvokeAI");
    assert_eq!(prov_i.ai_model, "juggernaut_xl");
    assert_eq!(prov_i.ai_prompt, "alpine lake reflection");
    assert_eq!(prov_i.ai_seed, "777");
    assert_eq!(prov_i.ai_steps, Some(35));
}

// ---------------------------------------------------------------------------
// Catalog + Migration + FTS5 + SmartFolders + IPC on Linked AND Managed
// ---------------------------------------------------------------------------

fn make_catalog_path(fixture: &Fixture, kind: LibraryKind) -> PathBuf {
    if kind == LibraryKind::Managed {
        let pkg = fixture.0.join("ProvenanceLib.assetcraft");
        fs::create_dir(&pkg).unwrap();
        pkg.join(CATALOG)
    } else {
        fixture.0.join(CATALOG)
    }
}

fn migration_v26_to_v27_roundtrip(kind: LibraryKind) {
    let fixture = Fixture::new();
    let catalog_path = make_catalog_path(&fixture, kind);
    let plain_path = fixture.0.join("sample.png");
    fs::write(&plain_path, PNG).unwrap();

    block_on(async {
        let mut catalog = Catalog::create_with_kind(
            &catalog_path,
            "Migration v26 Test",
            &Appearance::default(),
            kind,
        )
        .await
        .unwrap();
        let added = catalog
            .add(std::slice::from_ref(&plain_path))
            .await
            .unwrap();
        let asset_id = match &added[0] {
            Added::Imported(a) => a.id,
            other => panic!("expected imported asset, got {other:?}"),
        };
        catalog.index_asset(asset_id).await.unwrap();
        catalog.close().await.unwrap();

        // Simulate a v26 database by dropping v27 tables and rolling back PRAGMA user_version.
        let opts = SqliteConnectOptions::new().filename(&catalog_path);
        let mut conn = SqliteConnection::connect_with(&opts).await.unwrap();
        sqlx::raw_sql(
            "DROP TABLE asset_provenance;
             DROP TABLE asset_license;
             PRAGMA user_version = 26;",
        )
        .execute(&mut conn)
        .await
        .unwrap();
        conn.close().await.unwrap();

        // Reopen with Catalog::open -> must cleanly migrate to v27.
        let mut migrated = Catalog::open(&catalog_path).await.unwrap();
        // Existing asset has asset_meta but lacks asset_provenance, so unindexed_count() == 1.
        assert_eq!(migrated.unindexed_count().await.unwrap(), 1);
        assert_eq!(migrated.index_unindexed(10).await.unwrap(), 1);
        assert_eq!(migrated.unindexed_count().await.unwrap(), 0);
        assert!(migrated.asset_provenance(asset_id).await.unwrap().is_some());

        let lic = migrated
            .set_asset_license(
                asset_id,
                &AssetLicense {
                    license_id: "MIT".to_owned(),
                    author_credit: "Migrated Author".to_owned(),
                    ..AssetLicense::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(lic.license_id, "MIT");
        migrated.close().await.unwrap();
    });
}

#[test]
fn migration_v26_to_v27_linked() {
    migration_v26_to_v27_roundtrip(LibraryKind::Linked);
}

#[test]
fn migration_v26_to_v27_managed() {
    migration_v26_to_v27_roundtrip(LibraryKind::Managed);
}

fn provenance_license_search_and_ipc(kind: LibraryKind) {
    let fixture = Fixture::new();
    let catalog_path = make_catalog_path(&fixture, kind);

    let jumbf_photo =
        make_synthetic_c2pa_jumbf("PhotoCraft/1.5", "Studio Cert", "Editorial Shot", false);
    let c2pa_path = fixture.0.join("editorial_c2pa.png");
    fs::write(&c2pa_path, png_with_chunk(b"caBX", &jumbf_photo)).unwrap();

    let a1111_path = fixture.0.join("concept_ai.png");
    fs::write(
        &a1111_path,
        png_with_text(
            "parameters",
            "bioluminescent coral cathedral\nNegative prompt: noise\nSteps: 25, Sampler: Euler a, CFG scale: 7, Seed: 1337, Model: dreamshaper_xl",
        ),
    )
    .unwrap();

    let plain_path = fixture.0.join("plain_texture.png");
    fs::write(&plain_path, PNG).unwrap();

    let (library_id, c2pa_asset, ai_asset, plain_asset) = block_on(async {
        let mut catalog = Catalog::create_with_kind(
            &catalog_path,
            "Provenance Full Test",
            &Appearance::default(),
            kind,
        )
        .await
        .unwrap();
        let lib_id = catalog.library().id;
        let added = catalog
            .add(&[c2pa_path.clone(), a1111_path.clone(), plain_path.clone()])
            .await
            .unwrap();
        let ids: Vec<_> = added
            .into_iter()
            .map(|item| match item {
                Added::Imported(a) => a,
                other => panic!("expected imported asset, got {other:?}"),
            })
            .collect();
        let (a_c2pa, a_ai, a_plain) = (ids[0].clone(), ids[1].clone(), ids[2].clone());

        assert_eq!(catalog.index_unindexed(10).await.unwrap(), 3);

        let prov_c2pa = catalog.asset_provenance(a_c2pa.id).await.unwrap().unwrap();
        assert!(prov_c2pa.has_c2pa);
        assert_eq!(prov_c2pa.c2pa_status, C2paStatus::Present);
        assert_eq!(prov_c2pa.c2pa_generator, "PhotoCraft/1.5");

        let prov_ai = catalog.asset_provenance(a_ai.id).await.unwrap().unwrap();
        assert!(prov_ai.is_ai_generated);
        assert_eq!(prov_ai.ai_generator, "Automatic1111");
        assert_eq!(prov_ai.ai_model, "dreamshaper_xl");

        // License CRUD + bulk update
        catalog
            .update_asset_license(
                a_c2pa.id,
                &LicenseUpdate {
                    license_id: Some("CC-BY-4.0".to_owned()),
                    author_credit: Some("Elena Vance".to_owned()),
                    license_url: Some("https://creativecommons.org/licenses/by/4.0/".to_owned()),
                    rights_notes: Some("Credit studio in footer".to_owned()),
                    commercial_use: Some(Some(true)),
                },
            )
            .await
            .unwrap();

        let bulk = catalog
            .update_assets_license(
                &[a_ai.id, a_plain.id],
                &LicenseUpdate {
                    license_id: Some("CC0-1.0".to_owned()),
                    commercial_use: Some(Some(true)),
                    ..LicenseUpdate::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(bulk.len(), 2);
        assert_eq!(
            catalog.distinct_licenses().await.unwrap(),
            vec!["CC-BY-4.0".to_owned(), "CC0-1.0".to_owned()]
        );

        // FTS5 searches across provenance (AI prompt, model, C2PA generator) and license (author, license ID)
        let fts_prompt = catalog.find("bioluminescent").await.unwrap();
        assert_eq!(fts_prompt.len(), 1);
        assert_eq!(fts_prompt[0].id, a_ai.id);

        let fts_author = catalog.find("Elena Vance").await.unwrap();
        assert_eq!(fts_author.len(), 1);
        assert_eq!(fts_author[0].id, a_c2pa.id);

        let fts_c2pa_gen = catalog.find("PhotoCraft").await.unwrap();
        assert_eq!(fts_c2pa_gen.len(), 1);
        assert_eq!(fts_c2pa_gen[0].id, a_c2pa.id);

        // Natural search query operators
        let op_c2pa = catalog.find("has:c2pa").await.unwrap();
        assert_eq!(op_c2pa.len(), 1);
        assert_eq!(op_c2pa[0].id, a_c2pa.id);

        let op_ai = catalog.find("is:ai").await.unwrap();
        assert_eq!(op_ai.len(), 1);
        assert_eq!(op_ai[0].id, a_ai.id);

        let op_lic = catalog.find("license:cc0-1.0").await.unwrap();
        assert_eq!(op_lic.len(), 2);

        // SmartFolderRules with backward-compatible serde defaults
        let legacy_rules: SmartFolderRules = serde_json::from_str(r#"{"query": "test"}"#).unwrap();
        assert_eq!(legacy_rules.has_c2pa, None);
        assert_eq!(legacy_rules.is_ai_generated, None);
        assert_eq!(legacy_rules.license, "");

        let sf = catalog
            .create_smart_folder(
                "AI CC0 Assets",
                Appearance::default(),
                &SmartFolderRules {
                    is_ai_generated: Some(true),
                    license: "CC0-1.0".to_owned(),
                    ..SmartFolderRules::default()
                },
            )
            .await
            .unwrap();
        let sf_rows = catalog
            .find_filtered(AssetView::SmartFolder(sf.id), "", None, true)
            .await
            .unwrap();
        assert_eq!(sf_rows.len(), 1);
        assert_eq!(sf_rows[0].0.id, a_ai.id);

        // reset_index clears provenance but preserves license
        catalog.reset_index().await.unwrap();
        assert!(catalog.asset_provenance(a_c2pa.id).await.unwrap().is_none());
        assert_eq!(
            catalog.asset_license(a_c2pa.id).await.unwrap().license_id,
            "CC-BY-4.0"
        );
        assert_eq!(catalog.index_unindexed(10).await.unwrap(), 3);
        assert!(catalog.asset_provenance(a_c2pa.id).await.unwrap().is_some());

        // Linked-only on-disk modification triggers provenance re-extraction via reconcile_stages
        if kind == LibraryKind::Linked {
            fs::write(
                &plain_path,
                png_with_chunk(
                    b"caBX",
                    &make_synthetic_c2pa_jumbf("ReconciledTool/3.0", "Signer", "Updated", true),
                ),
            )
            .unwrap();
            let report = catalog.reconcile_library().await.unwrap();
            assert!(report.stale_metadata >= 1);
            assert_eq!(catalog.index_unindexed(10).await.unwrap(), 1);
            let updated_prov = catalog.asset_provenance(a_plain.id).await.unwrap().unwrap();
            assert!(updated_prov.has_c2pa);
            assert_eq!(updated_prov.c2pa_status, C2paStatus::AiGenerated);
            assert_eq!(updated_prov.c2pa_generator, "ReconciledTool/3.0");
        }

        catalog.close().await.unwrap();
        (lib_id, a_c2pa, a_ai, a_plain)
    });

    // Craft Link IPC (`assetcraft.asset.describe`) exposes provenance + license on Linked & Managed
    let _ = plain_asset;
    let short_id = &Uuid::new_v4().simple().to_string()[..8];
    #[cfg(unix)]
    let rt_dir = PathBuf::from(format!("/tmp/ac-prov-{short_id}"));
    #[cfg(not(unix))]
    let rt_dir = fixture.0.join(format!("ipc-{short_id}"));
    struct DirCleanup(PathBuf);
    impl Drop for DirCleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _rt_cleanup = DirCleanup(rt_dir.clone());
    let runtime = RuntimeDir::at(rt_dir).unwrap();

    let _ipc_guard = crate::common::IPC_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let server = AssetCraftIpcServer::start(Some(runtime.clone())).unwrap();
    server.set_active_library(
        library_id,
        "Provenance Full Test".to_owned(),
        kind,
        catalog_path,
    );
    let discovered = Discovery::scan(&runtime).unwrap();
    assert_eq!(discovered.len(), 1);
    let mut client = Client::connect(&discovered[0]).unwrap();
    client
        .hello(&HelloClient {
            app: "artcraft".to_owned(),
            app_version: "0.2.0".to_owned(),
            pid: std::process::id(),
            instance: Uuid::new_v4().to_string(),
            protocol_min: 1,
            protocol_max: 1,
        })
        .unwrap();

    let c2pa_moniker = asset_moniker(library_id, &c2pa_asset).unwrap();
    let lib_reply = client.call("assetcraft.library", json!({})).unwrap();
    assert_eq!(lib_reply["open"], true);
    let base_desc = client
        .call(
            "asset.describe",
            json!({ "asset": c2pa_moniker.to_string() }),
        )
        .unwrap();
    assert_eq!(base_desc["name"], "editorial_c2pa.png");

    let ai_moniker = asset_moniker(library_id, &ai_asset).unwrap();

    // Verify full extended provenance + license payload directly on all platforms.
    let direct_c2pa = server.describe_asset_extended(&c2pa_moniker).unwrap();
    assert_eq!(direct_c2pa["name"], "editorial_c2pa.png");
    assert_eq!(direct_c2pa["provenance"]["has_c2pa"], true);
    assert_eq!(direct_c2pa["provenance"]["c2pa_status"], "present");
    assert_eq!(
        direct_c2pa["provenance"]["c2pa_generator"],
        "PhotoCraft/1.5"
    );
    assert_eq!(direct_c2pa["license"]["license_id"], "CC-BY-4.0");
    assert_eq!(direct_c2pa["license"]["author_credit"], "Elena Vance");

    let direct_ai = server.describe_asset_extended(&ai_moniker).unwrap();
    assert_eq!(direct_ai["provenance"]["is_ai_generated"], true);
    assert_eq!(direct_ai["provenance"]["ai_model"], "dreamshaper_xl");
    assert_eq!(direct_ai["license"]["license_id"], "CC0-1.0");

    // Upstream `craft-ipc` (rev 90e1437) uses `interprocess` 512-byte Windows named
    // pipes in `PIPE_NOWAIT` mode without chunking writes > 512 bytes, so replies
    // larger than 512 bytes (like extended provenance JSON) time out on Windows pipes.
    #[cfg(not(windows))]
    {
        let desc_c2pa = client
            .call(
                "assetcraft.asset.describe",
                json!({ "asset": c2pa_moniker.to_string() }),
            )
            .unwrap();
        assert_eq!(desc_c2pa["name"], "editorial_c2pa.png");
        assert_eq!(desc_c2pa["provenance"]["has_c2pa"], true);
        assert_eq!(desc_c2pa["provenance"]["c2pa_status"], "present");
        assert_eq!(desc_c2pa["provenance"]["c2pa_generator"], "PhotoCraft/1.5");
        assert_eq!(desc_c2pa["license"]["license_id"], "CC-BY-4.0");
        assert_eq!(desc_c2pa["license"]["author_credit"], "Elena Vance");

        let desc_ai = client
            .call(
                "assetcraft.asset.describe",
                json!({ "asset": ai_moniker.to_string() }),
            )
            .unwrap();
        assert_eq!(desc_ai["provenance"]["is_ai_generated"], true);
        assert_eq!(desc_ai["provenance"]["ai_model"], "dreamshaper_xl");
        assert_eq!(desc_ai["license"]["license_id"], "CC0-1.0");
    }

    drop(client);
    server.shutdown().unwrap();
}

#[test]
fn provenance_license_search_and_ipc_linked() {
    provenance_license_search_and_ipc(LibraryKind::Linked);
}

#[test]
fn provenance_license_search_and_ipc_managed() {
    provenance_license_search_and_ipc(LibraryKind::Managed);
}
