use assetcraft::{Added, Catalog, LibraryKind};
use futures_executor::block_on;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tempfile::TempDir;

const PNG_1X1: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x00, 0x00, 0x00, 0x00, 0x3a, 0x7e, 0x9b,
    0x55, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x70, 0x03, 0x00, 0x00,
    0x48, 0x00, 0x47, 0xe6, 0xdf, 0xdc, 0x2f, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];

fn cli_bin() -> &'static str {
    env!("CARGO_BIN_EXE_assetcraft-cli")
}

fn install_starter_kit(ext_root: &Path) {
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("examples/extensions/starter-kit");
    let dest = ext_root.join("starter-kit");
    fs::create_dir_all(&dest).expect("mkdir");
    fs::copy(src.join("manifest.json"), dest.join("manifest.json")).expect("copy manifest");
    fs::copy(src.join("extension.py"), dest.join("extension.py")).expect("copy script");
}

#[test]
fn cli_extension_lifecycle_and_mcp_tools() {
    let tmp = TempDir::new().expect("tempdir");
    let ext_root = tmp.path().join("extensions");
    install_starter_kit(&ext_root);

    let managed_pkg = tmp.path().join("managed.assetcraft");
    fs::create_dir_all(&managed_pkg).expect("mkdir managed pkg");
    let catalog_path = managed_pkg.join("catalog.sqlite");
    let asset_id = block_on(async {
        let mut catalog = Catalog::create_with_kind(
            &catalog_path,
            "Ext CLI",
            &assetcraft::Appearance::default(),
            LibraryKind::Managed,
        )
        .await
        .expect("create catalog");
        let img = tmp.path().join("hero.png");
        fs::write(&img, PNG_1X1).expect("write png");
        let added = catalog.add(std::slice::from_ref(&img)).await.expect("add");
        let id = match &added[0] {
            Added::Imported(a) => a.id,
            other => panic!("expected Imported, got {other:?}"),
        };
        catalog.close().await.expect("close");
        id
    });

    // 1. CLI ext-list shows extension as disabled.
    let out = Command::new(cli_bin())
        .arg("ext-list")
        .env("ASSETCRAFT_EXTENSIONS_DIR", &ext_root)
        .output()
        .expect("run ext-list");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("com.assetcraft.starter-kit"));
    assert!(stdout.contains("\tdisabled\t"));

    // 2. CLI ext-enable enables it.
    let out = Command::new(cli_bin())
        .args(["ext-enable", "com.assetcraft.starter-kit"])
        .env("ASSETCRAFT_EXTENSIONS_DIR", &ext_root)
        .output()
        .expect("run ext-enable");
    assert!(out.status.success());

    // 3. CLI ext-run executes create_svg_card on Managed catalog.
    let out = Command::new(cli_bin())
        .args([
            "ext-run",
            &catalog_path.to_string_lossy(),
            "com.assetcraft.starter-kit:create_svg_card",
            "--asset",
            &asset_id.to_string(),
        ])
        .env("ASSETCRAFT_EXTENSIONS_DIR", &ext_root)
        .output()
        .expect("run ext-run");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("imported=1"));

    // 4. CLI ext-search and ext-import work end to end.
    let out = Command::new(cli_bin())
        .args([
            "ext-search",
            "com.assetcraft.starter-kit:starter_svgs",
            "badge",
        ])
        .env("ASSETCRAFT_EXTENSIONS_DIR", &ext_root)
        .output()
        .expect("run ext-search");
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("color-badge"));

    let out = Command::new(cli_bin())
        .args([
            "ext-import",
            &catalog_path.to_string_lossy(),
            "com.assetcraft.starter-kit:starter_svgs",
            "color-badge",
            "--variant",
            "light",
        ])
        .env("ASSETCRAFT_EXTENSIONS_DIR", &ext_root)
        .output()
        .expect("run ext-import");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("imported=1"));

    // 5. MCP list_extensions (read-only) + run_extension_action (--allow-write).
    let mut child = Command::new(cli_bin())
        .args([
            "mcp",
            "--catalog",
            &catalog_path.to_string_lossy(),
            "--allow-write",
        ])
        .env("ASSETCRAFT_EXTENSIONS_DIR", &ext_root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mcp");

    let mut stdin = child.stdin.take().expect("stdin");
    let mut reader = BufReader::new(child.stdout.take().expect("stdout"));

    let mut rpc = |id: u64, method: &str, params: Value| -> Value {
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        writeln!(stdin, "{req}").expect("write rpc");
        stdin.flush().expect("flush rpc");
        let mut line = String::new();
        reader.read_line(&mut line).expect("read rpc");
        serde_json::from_str(&line).expect("parse rpc")
    };

    let init = rpc(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": { "name": "test", "version": "0.1.0" }
        }),
    );
    assert!(init.get("result").is_some());

    let listed = rpc(
        2,
        "tools/call",
        json!({
            "name": "list_extensions",
            "arguments": {}
        }),
    );
    let listed_text = listed["result"]["content"][0]["text"]
        .as_str()
        .expect("list_extensions text");
    let listed_json: Value = serde_json::from_str(listed_text).expect("parse list_extensions");
    assert_eq!(listed_json["extension_api_version"], "1.0.0");
    assert_eq!(
        listed_json["extensions"][0]["id"],
        "com.assetcraft.starter-kit"
    );
    assert_eq!(listed_json["extensions"][0]["enabled"], true);

    let ran = rpc(
        3,
        "tools/call",
        json!({
            "name": "run_extension_action",
            "arguments": {
                "extension_id": "com.assetcraft.starter-kit",
                "action_id": "auto_tag_format",
                "asset_id": asset_id.to_string()
            }
        }),
    );
    let ran_text = ran["result"]["content"][0]["text"]
        .as_str()
        .expect("run_extension_action text");
    let ran_json: Value = serde_json::from_str(ran_text).expect("parse run_extension_action");
    assert_eq!(ran_json["updated_asset_ids"][0], asset_id.to_string());

    drop(stdin);
    let _ = child.wait();
}
