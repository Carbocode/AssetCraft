use assetcraft::{Appearance, Catalog, LibraryKind};
use futures_executor::block_on;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

fn minimal_wav_bytes() -> Vec<u8> {
    let mut wav = Vec::with_capacity(48);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(40u32).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&(16u32).to_le_bytes());
    wav.extend_from_slice(&(1u16).to_le_bytes());
    wav.extend_from_slice(&(1u16).to_le_bytes());
    wav.extend_from_slice(&(8000u32).to_le_bytes());
    wav.extend_from_slice(&(16000u32).to_le_bytes());
    wav.extend_from_slice(&(2u16).to_le_bytes());
    wav.extend_from_slice(&(16u16).to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(4u32).to_le_bytes());
    wav.extend_from_slice(&[0u8; 4]);
    wav
}

fn setup_library(dir: &Path, kind: LibraryKind) -> (PathBuf, String) {
    let catalog_path = match kind {
        LibraryKind::Linked => dir.join("linked.sqlite"),
        LibraryKind::Managed => {
            let pkg = dir.join("Managed.assetcraft");
            fs::create_dir_all(&pkg).unwrap();
            pkg.join("catalog.sqlite")
        }
    };
    let wav = dir.join("clip.wav");
    fs::write(&wav, minimal_wav_bytes()).unwrap();
    let asset_id = block_on(async {
        let mut catalog =
            Catalog::create_with_kind(&catalog_path, "Media", &Appearance::default(), kind)
                .await
                .unwrap();
        catalog.add(&[wav]).await.unwrap();
        let id = catalog.find("").await.unwrap()[0].id.to_string();
        catalog.close().await.unwrap();
        id
    });
    (catalog_path, asset_id)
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
        let init = session.request(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "1.0" }
            }),
        );
        assert!(init["error"].is_null(), "MCP initialize failed: {init}");
        let notif =
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized", "params": {} });
        writeln!(session.stdin, "{notif}").unwrap();
        session.stdin.flush().unwrap();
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

    fn call_tool(&mut self, name: &str, arguments: Value) -> (bool, Value) {
        let resp = self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        let is_error = resp["result"]["isError"].as_bool().unwrap_or(false);
        let text = resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default();
        let parsed = serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_owned()));
        (is_error, parsed)
    }
}

impl Drop for McpSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn cli_timed_comments_work_for_linked_and_managed_libraries() {
    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let dir = tempfile::tempdir().unwrap();
        let (catalog_path, asset_id) = setup_library(dir.path(), kind);
        let catalog_arg = catalog_path.to_str().unwrap();

        // Add timed comment without explicit x/y
        let out = Command::new(env!("CARGO_BIN_EXE_assetcraft-cli"))
            .args([
                "comment-add",
                catalog_arg,
                &asset_id,
                "--at",
                "14.5",
                "Tighten cut",
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "comment-add --at failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert!(stdout.contains("00:14"), "expected 00:14 in {stdout:?}");

        // Add earlier timed comment with explicit x/y + --at
        let out = Command::new(env!("CARGO_BIN_EXE_assetcraft-cli"))
            .args([
                "comment-add",
                catalog_arg,
                &asset_id,
                "0.3",
                "0.4",
                "Intro cue",
                "--at",
                "2.0",
            ])
            .output()
            .unwrap();
        assert!(out.status.success());

        // Add untimed point comment
        let out = Command::new(env!("CARGO_BIN_EXE_assetcraft-cli"))
            .args([
                "comment-add",
                catalog_arg,
                &asset_id,
                "0.1",
                "0.2",
                "General",
            ])
            .output()
            .unwrap();
        assert!(out.status.success());

        // Reject negative --at
        let bad = Command::new(env!("CARGO_BIN_EXE_assetcraft-cli"))
            .args([
                "comment-add",
                catalog_arg,
                &asset_id,
                "--at",
                "-1.5",
                "Negative",
            ])
            .output()
            .unwrap();
        assert!(!bad.status.success());

        // Verify ordering and formatted timestamps in `comments` output
        let listed = Command::new(env!("CARGO_BIN_EXE_assetcraft-cli"))
            .args(["comments", catalog_arg, &asset_id])
            .output()
            .unwrap();
        assert!(listed.status.success());
        let text = String::from_utf8(listed.stdout).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3, "unexpected comments output: {text:?}");
        assert!(lines[0].contains("\t00:02\t\"Intro cue\""));
        assert!(lines[1].contains("\t00:14\t\"Tighten cut\""));
        assert!(lines[2].ends_with("\t\"General\""));
    }
}

#[test]
fn mcp_timed_comments_round_trip_linked_and_managed() {
    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let dir = tempfile::tempdir().unwrap();
        let (catalog_path, asset_id) = setup_library(dir.path(), kind);
        let catalog_arg = catalog_path.to_str().unwrap();

        let mut mcp = McpSession::spawn(
            dir.path(),
            &["mcp", "--catalog", catalog_arg, "--allow-write"],
        );

        // Add timed comment without x/y (defaults to [0.5, 0.5])
        let (err, added) = mcp.call_tool(
            "add_point_comment",
            json!({
                "asset_id": asset_id,
                "timestamp_ms": 14500,
                "body": "Punch in vocal"
            }),
        );
        assert!(!err, "add_point_comment failed: {added}");
        assert_eq!(added["timestamp_ms"], 14500);
        assert_eq!(added["timestamp"], "00:14");
        let comment_id = added["id"].as_i64().unwrap();

        // Reject negative timestamp_ms
        let (err, _) = mcp.call_tool(
            "add_point_comment",
            json!({
                "asset_id": asset_id,
                "timestamp_ms": -5,
                "body": "Invalid"
            }),
        );
        assert!(err, "expected negative timestamp_ms to be rejected");

        // Edit preserves timestamp_ms
        let (err, edited) = mcp.call_tool(
            "edit_point_comment",
            json!({
                "asset_id": asset_id,
                "comment_id": comment_id,
                "body": "Punch in vocal take 2"
            }),
        );
        assert!(!err, "edit_point_comment failed: {edited}");
        assert_eq!(edited["timestamp_ms"], 14500);
        assert_eq!(edited["timestamp"], "00:14");

        // get_asset returns timestamp_ms and formatted timestamp
        let (err, asset) = mcp.call_tool("get_asset", json!({ "asset_id": asset_id }));
        assert!(!err, "get_asset failed: {asset}");
        let comments = asset["comments"].as_array().unwrap();
        assert_eq!(comments.len(), 1);
        assert_eq!(comments[0]["id"], comment_id);
        assert_eq!(comments[0]["timestamp_ms"], 14500);
        assert_eq!(comments[0]["timestamp"], "00:14");
        assert_eq!(comments[0]["body"], "Punch in vocal take 2");
    }
}
