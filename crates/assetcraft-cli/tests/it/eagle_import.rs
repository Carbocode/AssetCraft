use assetcraft::{Appearance, Catalog, LibraryKind};
use craft::zip::{Compression, Writer};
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

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("assetcraft-cli-eagle-{}", Uuid::new_v4()));
        fs::create_dir_all(&p).unwrap();
        Self(p.canonicalize().unwrap())
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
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
        let parsed: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(parsed["id"], id);
        parsed
    }

    fn initialize(&mut self) {
        let _ = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "assetcraft-eagle-it", "version": "1.0.0" }
            }),
        );
        let note = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
            "params": {}
        });
        writeln!(self.stdin, "{note}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> (bool, Value) {
        let reply = self.request(
            "tools/call",
            json!({
                "name": name,
                "arguments": arguments,
            }),
        );
        assert!(
            reply.get("error").is_none(),
            "unexpected JSON-RPC error: {reply}"
        );
        let result = &reply["result"];
        let is_error = result["isError"].as_bool().unwrap_or(false);
        let text = result["content"][0]["text"].as_str().unwrap_or("");
        if is_error {
            (true, Value::String(text.to_owned()))
        } else {
            let parsed: Value =
                serde_json::from_str(text).unwrap_or(Value::String(text.to_owned()));
            (false, parsed)
        }
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn create_catalog_for_kind(dir: &Path, kind: LibraryKind) -> PathBuf {
    let path = match kind {
        LibraryKind::Linked => dir.join("linked.sqlite"),
        LibraryKind::Managed => {
            let pkg = dir.join("managed.assetcraft");
            fs::create_dir_all(&pkg).unwrap();
            pkg.join("catalog.sqlite")
        }
    };
    let catalog = block_on(Catalog::create_with_kind(
        &path,
        "CLI Eagle Test",
        &Appearance::default(),
        kind,
    ))
    .unwrap();
    block_on(catalog.close()).unwrap();
    path
}

fn create_sample_eagle_library(parent: &Path) -> PathBuf {
    let lib = parent.join("Sample.library");
    let info1 = lib.join("images").join("E1.info");
    let info2 = lib.join("images").join("E2.info");
    fs::create_dir_all(&info1).unwrap();
    fs::create_dir_all(&info2).unwrap();

    fs::write(
        lib.join("metadata.json"),
        r#"{
            "applicationVersion": "4.0.0",
            "folders": [{ "id": "F1", "name": "Sprites", "children": [] }],
            "smartFolders": [{
                "name": "Rated Sprites",
                "conditions": [{
                    "match": "AND",
                    "rules": [{ "property": "rating", "method": "greaterThanOrEqual", "value": 4 }]
                }]
            }]
        }"#,
    )
    .unwrap();
    fs::write(
        info1.join("metadata.json"),
        r#"{"id":"E1","name":"hero","ext":"png","tags":["pixel"],"folders":["F1"],"star":5,"annotation":"Hero sprite"}"#,
    )
    .unwrap();
    fs::write(info1.join("hero.png"), PNG).unwrap();

    fs::write(
        info2.join("metadata.json"),
        r#"{"id":"E2","name":"old","ext":"png","isDeleted":true}"#,
    )
    .unwrap();
    fs::write(info2.join("old.png"), PNG).unwrap();
    lib
}

fn create_sample_eaglepack(path: &Path) {
    let mut writer = Writer::new();
    writer
        .add(
            "pack.json",
            br#"{"applicationVersion":"3.0.0","images":[{"id":"P1","name":"tile","ext":"png","tags":["pack"],"star":4}]}"#,
            Compression::Deflated,
        )
        .unwrap();
    writer
        .add("images/P1.info/tile.png", PNG, Compression::Stored)
        .unwrap();
    fs::write(path, writer.finish().unwrap()).unwrap();
}

#[test]
fn cli_import_eagle_library_and_pack_for_linked_and_managed() {
    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let tmp = TempDir::new();
        let catalog_path = create_catalog_for_kind(&tmp.0, kind);
        let eagle_lib = create_sample_eagle_library(&tmp.0);
        let eagle_pack = tmp.0.join("sample.eaglepack");
        create_sample_eaglepack(&eagle_pack);

        // Import .library via CLI with --skip-trashed --no-smart-folders
        let out = Command::new(env!("CARGO_BIN_EXE_assetcraft-cli"))
            .args([
                "import-eagle",
                catalog_path.to_str().unwrap(),
                eagle_lib.to_str().unwrap(),
                "--skip-trashed",
                "--no-smart-folders",
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert!(
            stdout.contains("imported_eagle\timported\t1\t") && stdout.contains("trashed\t0\t"),
            "unexpected stdout: {stdout}"
        );

        // Import .eaglepack via CLI
        let extract_dir = tmp.0.join("extracted");
        let mut args = vec![
            "import-eagle".to_owned(),
            catalog_path.to_str().unwrap().to_owned(),
            eagle_pack.to_str().unwrap().to_owned(),
        ];
        if kind == LibraryKind::Linked {
            args.push("--extract-dir".to_owned());
            args.push(extract_dir.to_str().unwrap().to_owned());
        }
        let out2 = Command::new(env!("CARGO_BIN_EXE_assetcraft-cli"))
            .args(&args)
            .output()
            .unwrap();
        assert!(
            out2.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&out2.stderr)
        );
        let stdout2 = String::from_utf8(out2.stdout).unwrap();
        assert!(
            stdout2.contains("imported_eagle\timported\t1\t"),
            "unexpected stdout2: {stdout2}"
        );
    }
}

#[test]
fn mcp_import_eagle_enforces_allow_write_and_root_containment_for_linked_and_managed() {
    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let tmp = TempDir::new();
        let allowed_read = tmp.0.join("read_root");
        let outside_read = tmp.0.join("outside_read");
        let allowed_write = tmp.0.join("write_root");
        let outside_write = tmp.0.join("outside_write");
        fs::create_dir_all(&allowed_read).unwrap();
        fs::create_dir_all(&outside_read).unwrap();
        fs::create_dir_all(&allowed_write).unwrap();
        fs::create_dir_all(&outside_write).unwrap();

        let catalog_path = create_catalog_for_kind(&allowed_write, kind);
        let allowed_lib = create_sample_eagle_library(&allowed_read);
        let outside_lib = create_sample_eagle_library(&outside_read);
        let allowed_pack = allowed_read.join("ok.eaglepack");
        create_sample_eaglepack(&allowed_pack);

        // 1. Read-only MCP server must NOT expose or allow `import_eagle`.
        {
            let mut ro = McpClient::spawn(
                &tmp.0,
                &[
                    "mcp",
                    "--catalog",
                    catalog_path.to_str().unwrap(),
                    "--automation-read-root",
                    allowed_read.to_str().unwrap(),
                ],
            );
            ro.initialize();
            let list = ro.request("tools/list", json!({}));
            let names: Vec<&str> = list["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|t| t["name"].as_str())
                .collect();
            assert!(!names.contains(&"import_eagle"));

            let (is_err, payload) = ro.call_tool(
                "import_eagle",
                json!({ "source": allowed_lib.to_str().unwrap() }),
            );
            assert!(is_err);
            let msg = payload.as_str().unwrap_or("");
            assert!(
                msg.contains("read-only") || msg.contains("unknown tool"),
                "expected read-only or unknown-tool refusal, got: {payload}"
            );
        }

        // 2. Writable MCP server enforces read-root on `source` and write-root on `extract_dir`.
        {
            let mut rw = McpClient::spawn(
                &tmp.0,
                &[
                    "mcp",
                    "--catalog",
                    catalog_path.to_str().unwrap(),
                    "--allow-write",
                    "--automation-read-root",
                    allowed_read.to_str().unwrap(),
                    "--automation-write-root",
                    allowed_write.to_str().unwrap(),
                ],
            );
            rw.initialize();

            // Source outside --automation-read-root is denied.
            let (is_err, err_val) = rw.call_tool(
                "import_eagle",
                json!({ "source": outside_lib.to_str().unwrap() }),
            );
            assert!(is_err);
            assert!(
                err_val
                    .as_str()
                    .unwrap_or("")
                    .contains("--automation-read-root"),
                "expected read-root denial, got: {err_val}"
            );

            // extract_dir outside --automation-write-root is denied.
            let (is_err, err_val) = rw.call_tool(
                "import_eagle",
                json!({
                    "source": allowed_pack.to_str().unwrap(),
                    "extract_dir": outside_write.join("nope").to_str().unwrap(),
                }),
            );
            assert!(is_err);
            assert!(
                err_val
                    .as_str()
                    .unwrap_or("")
                    .contains("--automation-write-root"),
                "expected write-root denial, got: {err_val}"
            );

            // Valid .library inside --automation-read-root succeeds.
            let (is_err, res) = rw.call_tool(
                "import_eagle",
                json!({ "source": allowed_lib.to_str().unwrap() }),
            );
            assert!(!is_err, "unexpected error: {res}");
            assert_eq!(res["imported"], 2);
            assert_eq!(res["trashed"], 1);
            assert_eq!(res["categories_created"], 1);
            assert_eq!(res["smart_folders_created"], 1);

            // Valid .eaglepack inside --automation-read-root (+ extract_dir in write-root for Linked) succeeds.
            let pack_args = if kind == LibraryKind::Linked {
                json!({
                    "source": allowed_pack.to_str().unwrap(),
                    "extract_dir": allowed_write.join("unpacked_pack").to_str().unwrap(),
                })
            } else {
                json!({
                    "source": allowed_pack.to_str().unwrap(),
                })
            };
            let (is_err, res2) = rw.call_tool("import_eagle", pack_args);
            assert!(!is_err, "unexpected pack error: {res2}");
            assert_eq!(res2["imported"], 1);
        }
    }
}
