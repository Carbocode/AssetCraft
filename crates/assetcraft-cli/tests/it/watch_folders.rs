use assetcraft::{Appearance, Catalog, LibraryKind};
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

const JPEG: &[u8] = &[
    0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00, 0x00, 0x01,
    0x00, 0x01, 0x00, 0x00, 0xff, 0xdb, 0x00, 0x43, 0x00, 0x08, 0x06, 0x06, 0x07, 0x06, 0x05, 0x08,
    0x07, 0x07, 0x07, 0x09, 0x09, 0x08, 0x0a, 0x0c, 0x14, 0x0d, 0x0c, 0x0b, 0x0b, 0x0c, 0x19, 0x12,
    0x13, 0x0f, 0x14, 0x1d, 0x1a, 0x1f, 0x1e, 0x1d, 0x1a, 0x1c, 0x1c, 0x20, 0x24, 0x2e, 0x27, 0x20,
    0x22, 0x2c, 0x23, 0x1c, 0x1c, 0x28, 0x37, 0x29, 0x2c, 0x30, 0x31, 0x34, 0x34, 0x34, 0x1f, 0x27,
    0x39, 0x3d, 0x38, 0x32, 0x3c, 0x2e, 0x33, 0x34, 0x32, 0xff, 0xc0, 0x00, 0x0b, 0x08, 0x00, 0x01,
    0x00, 0x01, 0x01, 0x01, 0x11, 0x00, 0xff, 0xc4, 0x00, 0x14, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x06, 0xff, 0xc4, 0x00, 0x14,
    0x10, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0xff, 0xda, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3f, 0x00, 0x0a, 0xff, 0xd9,
];

struct WatchFixture(PathBuf);

impl WatchFixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("assetcraft-watch-cli-{}", Uuid::new_v4()));
        fs::create_dir_all(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }

    fn run(&self, args: &[&str]) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_assetcraft-cli"))
            .current_dir(&self.0)
            .args(args)
            .output()
            .unwrap()
    }
}

impl Drop for WatchFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct McpSession {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpSession {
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
        let mut session = Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        };
        let _ = session.request(
            "initialize",
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "watch-test", "version": "1.0" }
            }),
        );
        session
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
        let n = self.stdout.read_line(&mut line).unwrap();
        assert!(n > 0, "MCP server closed stdout unexpectedly");
        serde_json::from_str(&line).unwrap()
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> (bool, String) {
        let resp = self.request(
            "tools/call",
            json!({
                "name": name,
                "arguments": arguments,
            }),
        );
        let is_error = resp["result"]["isError"].as_bool().unwrap_or(false);
        let text = resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        (is_error, text)
    }
}

impl Drop for McpSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn cli_watch_commands_work_for_linked_and_managed_libraries() {
    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let fixture = WatchFixture::new();
        let catalog_path = match kind {
            LibraryKind::Linked => fixture.0.join("linked.sqlite"),
            LibraryKind::Managed => {
                let pkg = fixture.0.join("Managed.assetcraft");
                fs::create_dir_all(&pkg).unwrap();
                pkg.join("catalog.sqlite")
            }
        };
        let category_id = block_on(async {
            let mut cat =
                Catalog::create_with_kind(&catalog_path, "CLI Watch", &Appearance::default(), kind)
                    .await
                    .unwrap();
            let cid = cat.create_category(None, "Drops").await.unwrap();
            cat.close().await.unwrap();
            cid
        });

        let watch_dir = fixture.0.join("dropzone");
        let sub_dir = watch_dir.join("nested");
        fs::create_dir_all(&sub_dir).unwrap();
        fs::write(watch_dir.join("a.png"), PNG).unwrap();
        fs::write(sub_dir.join("b.jpg"), JPEG).unwrap();

        let cat_arg = catalog_path.to_str().unwrap();
        let dir_arg = watch_dir.to_str().unwrap();
        let cid_arg = category_id.to_string();

        let added = fixture.run(&[
            "watch-add",
            cat_arg,
            dir_arg,
            "--category",
            &cid_arg,
            "--recursive",
        ]);
        assert!(
            added.status.success(),
            "{}",
            String::from_utf8_lossy(&added.stderr)
        );
        let added_out = String::from_utf8(added.stdout).unwrap();
        let watch_id = added_out.trim().split('\t').nth(1).unwrap().to_owned();

        let listed = fixture.run(&["watch-list", cat_arg]);
        assert!(listed.status.success());
        let listed_out = String::from_utf8(listed.stdout).unwrap();
        assert!(listed_out.contains(&watch_id));
        assert!(listed_out.contains(&cid_arg));

        let scanned = fixture.run(&["watch-scan", cat_arg]);
        assert!(
            scanned.status.success(),
            "{}",
            String::from_utf8_lossy(&scanned.stderr)
        );
        let scanned_out = String::from_utf8(scanned.stdout).unwrap();
        assert!(scanned_out.contains("imported=2"), "{scanned_out}");
        assert!(scanned_out.contains("indexed=2"), "{scanned_out}");

        // Second scan is idempotent
        let rescan = fixture.run(&["watch-scan", cat_arg]);
        assert!(rescan.status.success());
        let rescan_out = String::from_utf8(rescan.stdout).unwrap();
        assert!(rescan_out.contains("imported=0"), "{rescan_out}");
        assert!(rescan_out.contains("skipped=2"), "{rescan_out}");

        let removed = fixture.run(&["watch-remove", cat_arg, &watch_id]);
        assert!(removed.status.success());
        let listed_after = fixture.run(&["watch-list", cat_arg]);
        assert!(
            String::from_utf8(listed_after.stdout)
                .unwrap()
                .trim()
                .is_empty()
        );
    }
}

#[test]
fn mcp_watch_tools_enforce_read_only_and_automation_read_root_containment() {
    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let fixture = WatchFixture::new();
        let allowed_root = fixture.0.join("allowed");
        let outside_root = fixture.0.join("outside");
        let allowed_watch = allowed_root.join("inbox");
        fs::create_dir_all(&allowed_watch).unwrap();
        fs::create_dir_all(&outside_root).unwrap();
        fs::write(allowed_watch.join("shot.png"), PNG).unwrap();
        fs::write(outside_root.join("secret.png"), JPEG).unwrap();

        let catalog_path = match kind {
            LibraryKind::Linked => fixture.0.join("mcp.sqlite"),
            LibraryKind::Managed => {
                let pkg = fixture.0.join("McpManaged.assetcraft");
                fs::create_dir_all(&pkg).unwrap();
                pkg.join("catalog.sqlite")
            }
        };
        block_on(async {
            let cat =
                Catalog::create_with_kind(&catalog_path, "MCP Watch", &Appearance::default(), kind)
                    .await
                    .unwrap();
            cat.close().await.unwrap();
        });

        let cat_str = catalog_path.to_str().unwrap();
        let allowed_str = allowed_root.to_str().unwrap();
        let allowed_watch_str = allowed_watch.to_str().unwrap();
        let outside_str = outside_root.to_str().unwrap();

        // 1. Read-only MCP exposes list_watch_folders and rejects add_watch_folder
        let mut ro = McpSession::spawn(&fixture.0, &["mcp", "--catalog", cat_str]);
        let (err, text) = ro.call_tool("list_watch_folders", json!({}));
        assert!(!err, "{text}");
        let parsed: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed["watch_folders"].as_array().unwrap().len(), 0);
        let (err, text) = ro.call_tool(
            "add_watch_folder",
            json!({ "folder_path": allowed_watch_str }),
        );
        assert!(err, "read-only mode must reject add_watch_folder: {text}");
        drop(ro);

        // 2. Write-enabled MCP with --automation-read-root enforces containment (including symlinks)
        let mut rw = McpSession::spawn(
            &fixture.0,
            &[
                "mcp",
                "--catalog",
                cat_str,
                "--allow-write",
                "--automation-read-root",
                allowed_str,
            ],
        );

        // Reject directory outside --automation-read-root
        let (err, text) = rw.call_tool("add_watch_folder", json!({ "folder_path": outside_str }));
        assert!(err, "outside root must be rejected: {text}");
        assert!(text.contains("Access denied"), "{text}");

        // Reject symlink inside allowed_root pointing outside allowed_root
        #[cfg(unix)]
        {
            let escape_link = allowed_root.join("escape-link");
            std::os::unix::fs::symlink(&outside_root, &escape_link).unwrap();
            let (err, text) = rw.call_tool(
                "add_watch_folder",
                json!({ "folder_path": escape_link.to_str().unwrap() }),
            );
            assert!(err, "escaping symlink must be rejected: {text}");
            assert!(text.contains("Access denied"), "{text}");
        }

        // Accept directory inside --automation-read-root
        let (err, text) = rw.call_tool(
            "add_watch_folder",
            json!({ "folder_path": allowed_watch_str, "recursive": true }),
        );
        assert!(!err, "{text}");
        let added: Value = serde_json::from_str(&text).unwrap();
        let watch_id = added["watch_folder"]["id"].as_str().unwrap().to_owned();

        // Scan imports shot.png
        let (err, text) = rw.call_tool("scan_watch_folders", json!({}));
        assert!(!err, "{text}");
        let scan: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(scan["scans"][0]["imported"], 1);
        assert_eq!(scan["scans"][0]["indexed"], 1);

        // Remove watch folder
        let (err, text) = rw.call_tool("remove_watch_folder", json!({ "watch_id": watch_id }));
        assert!(!err, "{text}");
        let removed: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(removed["removed"], true);
    }
}
