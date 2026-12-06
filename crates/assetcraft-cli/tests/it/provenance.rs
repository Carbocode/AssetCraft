use assetcraft::{Added, Appearance, Catalog, LibraryKind};
use futures_executor::block_on;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use uuid::Uuid;

const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x00, 0x00, 0x00, 0x00, 0x3a, 0x7e, 0x9b,
    0x55, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x70, 0x03, 0x00, 0x00,
    0x48, 0x00, 0x47, 0xe6, 0xdf, 0xdc, 0x2f, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];

fn png_with_chunk(chunk_type: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let split = PNG.len() - 12;
    let mut out = Vec::with_capacity(PNG.len() + 12 + data.len());
    out.extend_from_slice(&PNG[..split]);
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    out.extend_from_slice(&[0u8; 4]);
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

fn make_box(box_type: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let total = (8 + payload.len()) as u32;
    let mut out = Vec::with_capacity(total as usize);
    out.extend_from_slice(&total.to_be_bytes());
    out.extend_from_slice(box_type);
    out.extend_from_slice(payload);
    out
}

fn make_c2pa_png() -> Vec<u8> {
    let mut jumd_claim = vec![0u8; 16];
    jumd_claim[0..4].copy_from_slice(b"c2cl");
    jumd_claim.push(0x03);
    jumd_claim.extend_from_slice(b"c2pa.claim\0");
    let claim_json = serde_json::to_vec(&json!({
        "claim_generator": "CliTestCamera/1.0",
        "dc:title": "CLI Test Asset"
    }))
    .unwrap();
    let mut inner = Vec::new();
    inner.extend_from_slice(&make_box(b"jumd", &jumd_claim));
    inner.extend_from_slice(&make_box(b"json", &claim_json));
    let claim_super = make_box(b"jumb", &inner);

    let mut jumd_store = vec![0u8; 16];
    jumd_store[0..4].copy_from_slice(b"c2pa");
    jumd_store.push(0x03);
    jumd_store.extend_from_slice(b"c2pa\0");
    let mut store = Vec::new();
    store.extend_from_slice(&make_box(b"jumd", &jumd_store));
    store.extend_from_slice(&claim_super);
    let jumbf = make_box(b"jumb", &store);
    png_with_chunk(b"caBX", &jumbf)
}

struct McpClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpClient {
    fn spawn(cwd: &Path, args: &[&str]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_assetcraft-cli"))
            .current_dir(cwd)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        }
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        writeln!(self.stdin, "{payload}").unwrap();
        self.stdin.flush().unwrap();
        let mut line = String::new();
        let read = self.stdout.read_line(&mut line).unwrap();
        assert!(read > 0, "MCP server closed stdout unexpectedly");
        serde_json::from_str(&line).unwrap()
    }

    fn initialize(&mut self) {
        let _ = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "assetcraft-prov-it", "version": "1.0.0" }
            }),
        );
        writeln!(
            self.stdin,
            "{}",
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized", "params": {} })
        )
        .unwrap();
        self.stdin.flush().unwrap();
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> (bool, Value) {
        let reply = self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        assert!(reply.get("error").is_none(), "JSON-RPC error: {reply}");
        let result = &reply["result"];
        let is_error = result["isError"].as_bool().unwrap_or(false);
        let text = result["content"][0]["text"].as_str().unwrap_or("");
        if is_error {
            (true, Value::String(text.to_owned()))
        } else {
            (
                false,
                serde_json::from_str(text).unwrap_or(Value::String(text.to_owned())),
            )
        }
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct TempRoot(PathBuf);

impl TempRoot {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("assetcraft-cli-prov-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        Self(dir.canonicalize().unwrap())
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn cli_and_mcp_provenance_and_license(kind: LibraryKind) {
    let root = TempRoot::new();
    let catalog_path = if kind == LibraryKind::Managed {
        let pkg = root.0.join("CliProv.assetcraft");
        fs::create_dir(&pkg).unwrap();
        pkg.join("catalog.sqlite")
    } else {
        root.0.join("catalog.sqlite")
    };

    let c2pa_file = root.0.join("c2pa_photo.png");
    fs::write(&c2pa_file, make_c2pa_png()).unwrap();
    let ai_file = root.0.join("ai_render.png");
    fs::write(
        &ai_file,
        png_with_text(
            "parameters",
            "golden hour lighthouse\nNegative prompt: artifacts\nSteps: 20, Sampler: Euler, CFG scale: 6.5, Seed: 99, Model: flux_dev",
        ),
    )
    .unwrap();

    let (c2pa_id, ai_id) = block_on(async {
        let mut catalog =
            Catalog::create_with_kind(&catalog_path, "CLI Prov Test", &Appearance::default(), kind)
                .await
                .unwrap();
        let added = catalog
            .add(&[c2pa_file.clone(), ai_file.clone()])
            .await
            .unwrap();
        let ids: Vec<Uuid> = added
            .into_iter()
            .map(|a| match a {
                Added::Imported(asset) => asset.id,
                other => panic!("expected imported, got {other:?}"),
            })
            .collect();
        catalog.index_unindexed(10).await.unwrap();
        catalog.close().await.unwrap();
        (ids[0], ids[1])
    });

    // 1. CLI `set-license`
    let set_out = Command::new(env!("CARGO_BIN_EXE_assetcraft-cli"))
        .args([
            "set-license",
            catalog_path.to_str().unwrap(),
            &c2pa_id.to_string(),
            "--license",
            "CC-BY-4.0",
            "--author",
            "Studio Nova",
            "--url",
            "https://creativecommons.org/licenses/by/4.0/",
            "--notes",
            "Attribution required",
            "--commercial",
            "true",
        ])
        .output()
        .unwrap();
    assert!(
        set_out.status.success(),
        "set-license failed: {}",
        String::from_utf8_lossy(&set_out.stderr)
    );
    let set_json: Value = serde_json::from_slice(&set_out.stdout).unwrap();
    assert_eq!(set_json["license"]["license_id"], "CC-BY-4.0");
    assert_eq!(set_json["license"]["author_credit"], "Studio Nova");
    assert_eq!(set_json["license"]["commercial_use"], true);

    // 2. CLI `provenance`
    let prov_out = Command::new(env!("CARGO_BIN_EXE_assetcraft-cli"))
        .args([
            "provenance",
            catalog_path.to_str().unwrap(),
            &c2pa_id.to_string(),
        ])
        .output()
        .unwrap();
    assert!(
        prov_out.status.success(),
        "provenance failed: {}",
        String::from_utf8_lossy(&prov_out.stderr)
    );
    let prov_json: Value = serde_json::from_slice(&prov_out.stdout).unwrap();
    assert_eq!(prov_json["provenance"]["has_c2pa"], true);
    assert_eq!(prov_json["provenance"]["c2pa_status"], "present");
    assert_eq!(
        prov_json["provenance"]["c2pa_generator"],
        "CliTestCamera/1.0"
    );
    assert_eq!(prov_json["license"]["license_id"], "CC-BY-4.0");

    // 3. CLI `--commercial clear`
    let clear_out = Command::new(env!("CARGO_BIN_EXE_assetcraft-cli"))
        .args([
            "set-license",
            catalog_path.to_str().unwrap(),
            &c2pa_id.to_string(),
            "--commercial",
            "clear",
        ])
        .output()
        .unwrap();
    assert!(clear_out.status.success());
    let clear_json: Value = serde_json::from_slice(&clear_out.stdout).unwrap();
    assert!(clear_json["license"]["commercial_use"].is_null());

    // 4. MCP read-only mode: `get_asset`, `search_assets` filters, and `set_asset_license` denied
    {
        let mut mcp = McpClient::spawn(
            &root.0,
            &["mcp", "--catalog", catalog_path.to_str().unwrap()],
        );
        mcp.initialize();

        let (err, got) = mcp.call_tool("get_asset", json!({ "asset_id": c2pa_id.to_string() }));
        assert!(!err, "get_asset failed: {got}");
        assert_eq!(got["provenance"]["has_c2pa"], true);
        assert_eq!(got["license"]["license_id"], "CC-BY-4.0");

        let (err, search_c2pa) = mcp.call_tool("search_assets", json!({ "has_c2pa": true }));
        assert!(!err, "search_assets has_c2pa failed: {search_c2pa}");
        assert_eq!(search_c2pa["total"], 1);
        assert_eq!(search_c2pa["items"][0]["id"], c2pa_id.to_string());
        assert_eq!(search_c2pa["items"][0]["provenance"]["has_c2pa"], true);
        assert_eq!(
            search_c2pa["items"][0]["license"]["license_id"],
            "CC-BY-4.0"
        );

        let (err, search_ai) = mcp.call_tool("search_assets", json!({ "is_ai_generated": true }));
        assert!(!err, "search_assets is_ai_generated failed: {search_ai}");
        assert_eq!(search_ai["total"], 1);
        assert_eq!(search_ai["items"][0]["id"], ai_id.to_string());
        assert_eq!(search_ai["items"][0]["provenance"]["ai_model"], "flux_dev");

        let (err, search_lic) = mcp.call_tool("search_assets", json!({ "license": "CC-BY-4.0" }));
        assert!(!err, "search_assets license failed: {search_lic}");
        assert_eq!(search_lic["total"], 1);
        assert_eq!(search_lic["items"][0]["id"], c2pa_id.to_string());

        // Write tool must be rejected in read-only mode
        let (err, denied) = mcp.call_tool(
            "set_asset_license",
            json!({ "asset_id": ai_id.to_string(), "license_id": "MIT" }),
        );
        assert!(
            err,
            "set_asset_license should fail in read-only mode: {denied}"
        );
    }

    // 5. MCP `--allow-write` mode: bulk `set_asset_license`
    {
        let mut mcp = McpClient::spawn(
            &root.0,
            &[
                "mcp",
                "--catalog",
                catalog_path.to_str().unwrap(),
                "--allow-write",
            ],
        );
        mcp.initialize();

        let (err, bulk) = mcp.call_tool(
            "set_asset_license",
            json!({
                "asset_ids": [c2pa_id.to_string(), ai_id.to_string()],
                "license_id": "Apache-2.0",
                "author_credit": "Bulk Studio",
                "commercial_use": true
            }),
        );
        assert!(!err, "set_asset_license bulk failed: {bulk}");
        assert_eq!(bulk["updated"].as_array().unwrap().len(), 2);

        let (err, search_apache) =
            mcp.call_tool("search_assets", json!({ "license": "Apache-2.0" }));
        assert!(!err, "search_assets Apache-2.0 failed: {search_apache}");
        assert_eq!(search_apache["total"], 2);
    }
}

#[test]
fn cli_and_mcp_provenance_and_license_linked() {
    cli_and_mcp_provenance_and_license(LibraryKind::Linked);
}

#[test]
fn cli_and_mcp_provenance_and_license_managed() {
    cli_and_mcp_provenance_and_license(LibraryKind::Managed);
}
