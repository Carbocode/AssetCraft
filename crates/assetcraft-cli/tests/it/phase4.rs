use assetcraft::{Appearance, Catalog, LibraryKind, MetadataEdit, SmartFolderRules};
use futures_executor::block_on;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use uuid::Uuid;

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

    fn spawn_with_env(cwd: &Path, args: &[&str], envs: &[(&str, &str)]) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_assetcraft-cli"));
        cmd.current_dir(cwd)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().unwrap();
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

    fn notify(&mut self, method: &str, params: Value) {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        writeln!(self.stdin, "{payload}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn initialize(&mut self) -> Value {
        let init = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "assetcraft-it", "version": "1.0.0" }
            }),
        );
        self.notify("notifications/initialized", json!({}));
        init
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> (bool, Value) {
        let result = self.call_tool_content(name, arguments);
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

    fn call_tool_content(&mut self, name: &str, arguments: Value) -> Value {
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
        reply["result"].clone()
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn text_preview_reads_linked_and_managed_assets_within_read_roots() {
    let files = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let root = files.path().canonicalize().unwrap();
    let path = root.join("notes.md");
    let body = "# Città\n\nUna nota.\n";
    fs::write(&path, body).unwrap();
    let blend_path = root.join("scene.blend");
    let mut blend = b"BLENDER-v402TEST".to_vec();
    blend.extend_from_slice(&12_u32.to_le_bytes());
    blend.extend_from_slice(&[0; 16]);
    blend.extend_from_slice(&[1, 0, 0, 0, 1, 0, 0, 0, 255, 0, 0, 255]);
    fs::write(&blend_path, blend).unwrap();
    let external = outside.path().join("external.txt");
    fs::write(&external, "Outside the authorized directory").unwrap();
    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let package = root.join("Preview.assetcraft");
        let catalog_path = if kind == LibraryKind::Managed {
            fs::create_dir(&package).unwrap();
            package.join("catalog.sqlite")
        } else {
            root.join("linked.sqlite")
        };
        let (asset, blend) = block_on(async {
            let mut catalog = Catalog::create_with_kind(
                &catalog_path,
                "Text previews",
                &Appearance::default(),
                kind,
            )
            .await
            .unwrap();
            let added = catalog
                .add(&[path.clone(), blend_path.clone()])
                .await
                .unwrap();
            let [
                assetcraft::Added::Imported(asset),
                assetcraft::Added::Imported(blend),
            ] = added.as_slice()
            else {
                panic!("expected text and Blender imports for {kind:?}");
            };
            catalog.close().await.unwrap();
            (asset.clone(), blend.clone())
        });
        let args = json!({"asset_id": asset.id.to_string()});
        let blend_args = json!({"asset_id": blend.id.to_string()});
        let catalog = catalog_path.to_str().unwrap();
        let mut mcp = McpClient::spawn(&root, &["mcp", "--catalog", catalog]);
        mcp.initialize();
        let (error, denied) = mcp.call_tool("read_text_preview", args.clone());
        assert!(
            error && denied.to_string().contains("--automation-read-root"),
            "{denied}"
        );
        let (error, denied) = mcp.call_tool("read_blender_preview", blend_args.clone());
        assert!(
            error && denied.to_string().contains("--automation-read-root"),
            "{denied}"
        );
        drop(mcp);

        let mut mcp = McpClient::spawn(
            &root,
            &[
                "mcp",
                "--catalog",
                catalog,
                "--automation-read-root",
                root.to_str().unwrap(),
            ],
        );
        mcp.initialize();
        let (error, preview) = mcp.call_tool("read_text_preview", args.clone());
        assert!(!error, "{kind:?}: {preview}");
        assert_eq!(preview["text"], body);
        assert_eq!(preview["truncated"], false);
        let preview = mcp.call_tool_content("read_blender_preview", blend_args.clone());
        assert_eq!(
            preview["content"][0]["type"], "image",
            "{kind:?}: {preview}"
        );
        assert_eq!(preview["content"][0]["mimeType"], "image/png");
        assert!(
            preview["content"][0]["data"]
                .as_str()
                .unwrap()
                .starts_with("iVBORw0KGgo")
        );

        #[cfg(unix)]
        {
            let saved = asset.path.with_extension("saved");
            fs::rename(&asset.path, &saved).unwrap();
            std::os::unix::fs::symlink(&external, &asset.path).unwrap();
            let (error, denied) = mcp.call_tool("read_text_preview", args);
            assert!(
                error && denied.to_string().contains("--automation-read-root"),
                "{denied}"
            );
            fs::remove_file(&asset.path).unwrap();
            fs::rename(saved, &asset.path).unwrap();
            let saved = blend.path.with_extension("saved");
            fs::rename(&blend.path, &saved).unwrap();
            std::os::unix::fs::symlink(&external, &blend.path).unwrap();
            let (error, denied) = mcp.call_tool("read_blender_preview", blend_args);
            assert!(
                error && denied.to_string().contains("--automation-read-root"),
                "{denied}"
            );
            fs::remove_file(&blend.path).unwrap();
            fs::rename(saved, &blend.path).unwrap();
        }
    }
}

fn setup_library(dir: &Path, kind: LibraryKind) -> (PathBuf, Uuid, Uuid) {
    let catalog_path = if kind == LibraryKind::Managed {
        let pkg = dir.join("ManagedLib.assetcraft");
        fs::create_dir_all(&pkg).unwrap();
        pkg.join("catalog.sqlite")
    } else {
        dir.join("linked.sqlite")
    };

    let svg1 = dir.join("sunburst_poster.svg");
    fs::write(
        &svg1,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="80">
            <rect width="120" height="80" fill="#ff6600"/>
            <circle cx="60" cy="40" r="24" fill="#113355"/>
            <text x="10" y="20">Festival Creativo</text>
        </svg>"##,
    )
    .unwrap();
    let svg2 = dir.join("sunburst_copy.svg");
    fs::write(&svg2, fs::read(&svg1).unwrap()).unwrap();

    block_on(async {
        let mut catalog = Catalog::create_with_kind(
            &catalog_path,
            "Phase 4 Library",
            &Appearance::default(),
            kind,
        )
        .await
        .unwrap();
        let added = catalog.add(&[svg1, svg2]).await.unwrap();
        let id1 = match &added[0] {
            assetcraft::Added::Imported(a) => a.id,
            other => panic!("unexpected: {other:?}"),
        };
        let id2 = match &added[1] {
            assetcraft::Added::Imported(a) => a.id,
            other => panic!("unexpected: {other:?}"),
        };
        catalog.index_unindexed(10).await.unwrap();
        catalog.create_tag("poster").await.unwrap();
        catalog
            .edit_metadata(
                &[id1],
                &MetadataEdit::Tags {
                    add: vec!["poster".to_owned()],
                    remove: Vec::new(),
                },
            )
            .await
            .unwrap();
        catalog
            .create_smart_folder(
                "Orange Posters",
                Appearance::default(),
                &SmartFolderRules {
                    include_tags: vec!["poster".to_owned()],
                    ..SmartFolderRules::default()
                },
            )
            .await
            .unwrap();
        catalog.close().await.unwrap();
        (catalog_path, id1, id2)
    })
}

fn run_cli_palette_and_mcp_suite(kind: LibraryKind) {
    let root = std::env::temp_dir().join(format!("assetcraft-phase4-{}", Uuid::new_v4()));
    let outside =
        std::env::temp_dir().join(format!("assetcraft-phase4-outside-{}", Uuid::new_v4()));
    let empty_models =
        std::env::temp_dir().join(format!("assetcraft-phase4-nomodels-{}", Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(&empty_models).unwrap();
    let root = root.canonicalize().unwrap();
    let outside = outside.canonicalize().unwrap();
    let empty_models = empty_models.canonicalize().unwrap();

    let (catalog_path, id1, id2) = setup_library(&root, kind);
    let (outside_catalog, _out_id1, _) = setup_library(&outside, LibraryKind::Linked);
    let catalog_str = catalog_path.to_str().unwrap();
    let id1_str = id1.to_string();
    let id2_str = id2.to_string();

    // 1. CLI `colors` export formats + atomic `--output`.
    for (fmt, expected_snippet) in [
        ("table", "#ff6600"),
        ("gpl", "GIMP Palette"),
        ("css", "--palette-1:"),
        ("tailwind", "@theme {"),
        ("json", "\"version\": 1"),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_assetcraft-cli"))
            .args(["colors", catalog_str, &id1_str, "--format", fmt])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "colors --format {fmt} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(
            text.contains(expected_snippet),
            "colors --format {fmt} output missing `{expected_snippet}`: {text}"
        );
    }

    let exported_gpl = root.join("palette.gpl");
    let export_out = Command::new(env!("CARGO_BIN_EXE_assetcraft-cli"))
        .args([
            "colors",
            catalog_str,
            &id1_str,
            "--format",
            "gpl",
            "--output",
            exported_gpl.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(export_out.status.success());
    let file_text = fs::read_to_string(&exported_gpl).unwrap();
    assert!(file_text.starts_with("GIMP Palette\n"));

    // Unknown asset UUID must exit with non-zero status instead of exporting an empty palette.
    let missing_out = Command::new(env!("CARGO_BIN_EXE_assetcraft-cli"))
        .args(["colors", catalog_str, &Uuid::new_v4().to_string()])
        .output()
        .unwrap();
    assert!(
        !missing_out.status.success(),
        "colors with unknown asset UUID must fail"
    );

    // 2. MCP Server — Read-Only Mode (default) + security checks.
    {
        let empty_dir_str = empty_models.to_str().unwrap();
        let mut mcp = McpClient::spawn_with_env(
            &root,
            &["mcp", "--catalog", catalog_str],
            &[
                ("ASSETCRAFT_SEMANTIC_MODEL_DIR", empty_dir_str),
                ("ASSETCRAFT_OCR_MODEL_DIR", empty_dir_str),
                ("CRAFT_AI_DIR", empty_dir_str),
            ],
        );
        let init = mcp.initialize();
        assert_eq!(init["result"]["serverInfo"]["name"], "assetcraft");

        let list = mcp.request("tools/list", json!({}));
        let names: Vec<&str> = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        for expected_ro in [
            "library_info",
            "list_categories",
            "list_tags",
            "list_smart_folders",
            "search_assets",
            "find_similar",
            "get_asset",
            "export_palette",
            "find_duplicates",
            "suggest_tags",
        ] {
            assert!(
                names.contains(&expected_ro),
                "missing read-only tool `{expected_ro}`"
            );
        }
        assert!(!names.contains(&"set_asset_tags"));
        assert!(!names.contains(&"import_assets"));
        assert!(!names.contains(&"create_category"));
        assert!(!names.contains(&"move_category"));

        let (err, info) = mcp.call_tool("library_info", json!({}));
        assert!(!err, "library_info failed: {info}");
        assert_eq!(info["name"], "Phase 4 Library");
        assert_eq!(
            info["kind"],
            if kind == LibraryKind::Managed {
                "managed"
            } else {
                "linked"
            }
        );
        assert_eq!(info["asset_count"], 2);

        let (err, cats) = mcp.call_tool("list_categories", json!({}));
        assert!(!err, "list_categories failed: {cats}");
        assert!(cats["categories"].as_array().unwrap().is_empty());

        // Hybrid search gracefully falls back to keyword when semantic models are absent.
        let (err, search) = mcp.call_tool(
            "search_assets",
            json!({
                "query": "Festival",
                "mode": "hybrid",
                "color_hex": "#ff6600",
                "has_text": true
            }),
        );
        assert!(!err, "search_assets failed: {search}");
        assert_eq!(search["total"], 2);
        assert_eq!(search["mode_used"], "keyword");
        assert!(search["note"].as_str().is_some());

        let (err, sf_search) =
            mcp.call_tool("search_assets", json!({ "smart_folder": "Orange Posters" }));
        assert!(!err, "smart_folder search failed: {sf_search}");
        assert_eq!(sf_search["total"], 1);
        assert_eq!(sf_search["items"][0]["id"], id1_str);

        let (err, detail) = mcp.call_tool("get_asset", json!({ "asset_id": id1_str }));
        assert!(!err, "get_asset failed: {detail}");
        assert_eq!(detail["display_name"], "sunburst_poster.svg");
        assert!(
            detail["native_text"]
                .as_str()
                .unwrap()
                .contains("Festival Creativo")
        );
        assert_eq!(detail["colors"].as_array().unwrap().len(), 2);

        let (err, pal) = mcp.call_tool(
            "export_palette",
            json!({ "asset_id": id1_str, "format": "tailwind" }),
        );
        assert!(!err, "export_palette failed: {pal}");
        assert_eq!(pal["color_count"], 2);
        assert!(pal["content"].as_str().unwrap().contains("@theme {"));

        let (err, tags) = mcp.call_tool("list_tags", json!({}));
        assert!(!err, "list_tags failed: {tags}");
        assert_eq!(tags["tags"].as_array().unwrap()[0]["name"], "poster");

        let (err, sfs) = mcp.call_tool("list_smart_folders", json!({}));
        assert!(!err, "list_smart_folders failed: {sfs}");
        assert_eq!(sfs["smart_folders"].as_array().unwrap().len(), 1);

        let (err, dups) = mcp.call_tool("find_duplicates", json!({}));
        assert!(!err, "find_duplicates failed: {dups}");
        assert!(!dups["groups"].as_array().unwrap().is_empty());

        // suggest_tags cleanly reports missing semantic models (no silent downloads).
        let (err, suggest_err) = mcp.call_tool("suggest_tags", json!({ "asset_id": id1_str }));
        assert!(err);
        assert!(suggest_err.as_str().unwrap().contains("not installed"));

        // Path containment: outside catalog denied.
        let (err, denied) = mcp.call_tool(
            "library_info",
            json!({ "catalog": outside_catalog.to_str().unwrap() }),
        );
        assert!(
            err,
            "expected access denied for outside catalog, got {denied}"
        );
        assert!(denied.as_str().unwrap().contains("Access denied"));

        // Path containment: find_similar with external image_path outside read_roots denied.
        let outside_img = outside.join("sunburst_poster.svg");
        let (err, img_denied) = mcp.call_tool(
            "find_similar",
            json!({ "image_path": outside_img.to_str().unwrap() }),
        );
        assert!(
            err,
            "expected access denied for outside image_path, got {img_denied}"
        );
        assert!(img_denied.as_str().unwrap().contains("Access denied"));

        // Exact `--catalog` pin: a sibling catalog in the same directory MUST be denied!
        let sibling_catalog = catalog_path.parent().unwrap().join("sibling.sqlite");
        block_on(async {
            let sibling = Catalog::create_with_kind(
                &sibling_catalog,
                "Sibling Library",
                &Appearance::default(),
                LibraryKind::Linked,
            )
            .await
            .unwrap();
            sibling.close().await.unwrap();
        });
        let (err, sib_denied) = mcp.call_tool(
            "library_info",
            json!({ "catalog": sibling_catalog.to_str().unwrap() }),
        );
        assert!(
            err,
            "expected sibling catalog denied when pinned with --catalog, got {sib_denied}"
        );
        assert!(sib_denied.as_str().unwrap().contains("Access denied"));

        // Write tools rejected in read-only mode.
        let (err, _) = mcp.call_tool(
            "set_asset_tags",
            json!({ "asset_id": id1_str, "add_tags": ["blocked"] }),
        );
        assert!(err);
    }

    // 2b. Package directory resolution (`--catalog <pkg.assetcraft>`) for Managed libraries
    //     and symlink escape rejection when `root` IS authorized via `--automation-read-root`.
    {
        if kind == LibraryKind::Managed {
            let pkg_dir = catalog_path.parent().unwrap();
            let mut mcp_pkg =
                McpClient::spawn(&root, &["mcp", "--catalog", pkg_dir.to_str().unwrap()]);
            mcp_pkg.initialize();
            let (err, info) = mcp_pkg.call_tool("library_info", json!({}));
            assert!(!err, "package dir --catalog failed: {info}");
            assert_eq!(info["kind"], "managed");
        }

        #[cfg(unix)]
        {
            // Verify `--catalog` pins the live file identity (CWE-367): swapping the catalog file
            // at the pinned pathname after startup MUST be rejected on subsequent MCP tool calls.
            let swap_dir = root.join("pin_swap");
            fs::create_dir_all(&swap_dir).unwrap();
            let (pinned_cat, _, _) = setup_library(&swap_dir, LibraryKind::Linked);
            let mut mcp_pin =
                McpClient::spawn(&root, &["mcp", "--catalog", pinned_cat.to_str().unwrap()]);
            mcp_pin.initialize();
            let (err, ok_info) = mcp_pin.call_tool("library_info", json!({}));
            assert!(
                !err,
                "initial pinned library_info should succeed: {ok_info}"
            );
            let backup = swap_dir.join("orig_moved.sqlite");
            fs::rename(&pinned_cat, &backup).unwrap();
            fs::copy(&outside_catalog, &pinned_cat).unwrap();
            let (err, swap_denied) = mcp_pin.call_tool("library_info", json!({}));
            assert!(
                err,
                "swapping pinned --catalog file after startup must be denied, got {swap_denied}"
            );
            assert!(swap_denied.as_str().unwrap().contains("Access denied"));

            let mut mcp_root = McpClient::spawn(
                &root,
                &["mcp", "--automation-read-root", root.to_str().unwrap()],
            );
            mcp_root.initialize();
            let escape_link = root.join("escape_catalog.sqlite");
            let _ = fs::remove_file(&escape_link);
            std::os::unix::fs::symlink(&outside_catalog, &escape_link).unwrap();
            let (err, sym_denied) = mcp_root.call_tool(
                "library_info",
                json!({ "catalog": escape_link.to_str().unwrap() }),
            );
            assert!(
                err,
                "expected symlink escape inside authorized root to be denied, got {sym_denied}"
            );
            assert!(sym_denied.as_str().unwrap().contains("Access denied"));
            let _ = fs::remove_file(&escape_link);
        }
    }

    // 3. MCP Server — Opt-in Write Mode (`--allow-write`): full coverage + write-root containment.
    {
        let mut mcp = McpClient::spawn(
            &root,
            &[
                "mcp",
                "--allow-write",
                "--automation-read-root",
                root.to_str().unwrap(),
                "--automation-read-root",
                outside.to_str().unwrap(),
                "--automation-write-root",
                root.to_str().unwrap(),
            ],
        );
        mcp.initialize();

        // Bulk set_asset_tags across id1 & id2.
        let (err, tagged) = mcp.call_tool(
            "set_asset_tags",
            json!({
                "catalog": catalog_str,
                "asset_ids": [id1_str, id2_str],
                "add_tags": ["featured", "warm"]
            }),
        );
        assert!(!err, "bulk set_asset_tags failed: {tagged}");
        assert_eq!(tagged["updated"].as_array().unwrap().len(), 2);

        // Update tag color, parent, aliases.
        let (err, updated_tag) = mcp.call_tool(
            "update_tag",
            json!({
                "catalog": catalog_str,
                "name": "warm",
                "color": "#ff6600",
                "parent": "featured",
                "aliases": ["sunset"]
            }),
        );
        assert!(!err, "update_tag failed: {updated_tag}");
        assert_eq!(updated_tag["tag"]["color"], "#ff6600");
        assert_eq!(updated_tag["tag"]["parent"], "featured");

        // Create category + nested subcategory + assign assets + list_categories.
        let (err, cat) = mcp.call_tool(
            "create_category",
            json!({
                "catalog": catalog_str,
                "name": "Campaigns",
                "icon": "palette",
                "color": "#ff6600"
            }),
        );
        assert!(!err, "create_category failed: {cat}");
        let cat_id = cat["id"].as_str().unwrap().to_owned();

        let (err, assigned) = mcp.call_tool(
            "set_asset_categories",
            json!({
                "catalog": catalog_str,
                "asset_ids": [id1_str, id2_str],
                "category_id": cat_id,
                "linked": true
            }),
        );
        assert!(!err, "set_asset_categories failed: {assigned}");

        let (err, cats) = mcp.call_tool("list_categories", json!({ "catalog": catalog_str }));
        assert!(!err, "list_categories failed: {cats}");
        assert_eq!(cats["categories"][0]["name"], "Campaigns");
        assert_eq!(cats["categories"][0]["asset_count"], 2);

        // Create a second root category and move Campaigns under it via MCP `move_category`.
        let (err, parent_cat) = mcp.call_tool(
            "create_category",
            json!({
                "catalog": catalog_str,
                "name": "Projects"
            }),
        );
        assert!(!err, "create_category Projects failed: {parent_cat}");
        let parent_cat_id = parent_cat["id"].as_str().unwrap().to_owned();

        let (err, moved) = mcp.call_tool(
            "move_category",
            json!({
                "catalog": catalog_str,
                "category_id": cat_id,
                "parent_id": parent_cat_id,
                "position": 0
            }),
        );
        assert!(!err, "move_category failed: {moved}");
        assert_eq!(moved["parent_id"], parent_cat_id);
        assert_eq!(moved["sort_order"], 0);

        // Recursive count: Projects should now report asset_count == 2 from its child Campaigns.
        let (err, cats_after) = mcp.call_tool("list_categories", json!({ "catalog": catalog_str }));
        assert!(!err, "list_categories after move failed: {cats_after}");
        let projects = cats_after["categories"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == parent_cat_id)
            .unwrap();
        assert_eq!(projects["asset_count"], 2);

        // Reject cycles via MCP `move_category`.
        let (err, cycle_err) = mcp.call_tool(
            "move_category",
            json!({
                "catalog": catalog_str,
                "category_id": parent_cat_id,
                "parent_id": cat_id
            }),
        );
        assert!(err, "expected cycle rejection, got: {cycle_err}");

        // Create, update, delete Smart Folder.
        let (err, sf) = mcp.call_tool(
            "create_smart_folder",
            json!({
                "catalog": catalog_str,
                "name": "Top Rated",
                "rules": { "min_rating": 5 }
            }),
        );
        assert!(!err, "create_smart_folder failed: {sf}");
        let sf_id = sf["id"].as_str().unwrap().to_owned();

        let (err, _) = mcp.call_tool(
            "update_smart_folder",
            json!({
                "catalog": catalog_str,
                "smart_folder_id": sf_id,
                "name": "Five Stars",
                "rules": { "min_rating": 5, "favorite_only": true }
            }),
        );
        assert!(!err);

        let (err, _) = mcp.call_tool(
            "delete_smart_folder",
            json!({ "catalog": catalog_str, "smart_folder_id": sf_id }),
        );
        assert!(!err);

        // Bulk metadata + FTS5 verification.
        let (err, meta) = mcp.call_tool(
            "set_asset_metadata",
            json!({
                "catalog": catalog_str,
                "asset_id": id1_str,
                "notes": "Approved hero keyart for autumn launch",
                "rating": 5,
                "favorite": true,
                "source_url": "https://example.org/hero"
            }),
        );
        assert!(!err, "set_asset_metadata failed: {meta}");
        assert_eq!(meta["rating"], 5);
        assert_eq!(meta["favorite"], true);

        let (err, found) = mcp.call_tool(
            "search_assets",
            json!({
                "catalog": catalog_str,
                "query": "autumn launch",
                "category_id": cat_id,
                "min_rating": 5,
                "favorite_only": true
            }),
        );
        assert!(!err, "search after metadata update failed: {found}");
        assert_eq!(found["total"], 1);
        assert_eq!(found["items"][0]["id"], id1_str);

        // Point comments CRUD (add, edit, move, delete).
        let (err, c_add) = mcp.call_tool(
            "add_point_comment",
            json!({
                "catalog": catalog_str,
                "asset_id": id1_str,
                "x": 0.25,
                "y": 0.5,
                "body": "Check contrast here"
            }),
        );
        assert!(!err, "add_point_comment failed: {c_add}");
        let cid = c_add["id"].as_i64().unwrap();

        let (err, c_edit) = mcp.call_tool(
            "edit_point_comment",
            json!({
                "catalog": catalog_str,
                "asset_id": id1_str,
                "comment_id": cid,
                "body": "Contrast verified"
            }),
        );
        assert!(!err, "edit_point_comment failed: {c_edit}");
        assert_eq!(c_edit["body"], "Contrast verified");

        let (err, c_move) = mcp.call_tool(
            "move_point_comment",
            json!({
                "catalog": catalog_str,
                "asset_id": id1_str,
                "comment_id": cid,
                "x": 0.75,
                "y": 0.25
            }),
        );
        assert!(!err, "move_point_comment failed: {c_move}");
        assert_eq!(c_move["point"], json!([0.75, 0.25]));

        let (err, _) = mcp.call_tool(
            "delete_point_comment",
            json!({
                "catalog": catalog_str,
                "asset_id": id1_str,
                "comment_id": cid
            }),
        );
        assert!(!err);

        // Reversible trash & restore.
        let (err, _) = mcp.call_tool(
            "set_asset_trashed",
            json!({
                "catalog": catalog_str,
                "asset_id": id2_str,
                "trashed": true
            }),
        );
        assert!(!err);
        let (err, info_trashed) = mcp.call_tool("library_info", json!({ "catalog": catalog_str }));
        assert!(!err);
        assert_eq!(info_trashed["trashed_count"], 1);

        let (err, _) = mcp.call_tool(
            "set_asset_trashed",
            json!({
                "catalog": catalog_str,
                "asset_id": id2_str,
                "trashed": false
            }),
        );
        assert!(!err);

        // Import new asset from authorized read_root + index_library.
        let fresh_svg = root.join("imported_via_mcp.svg");
        fs::write(
            &fresh_svg,
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64">
                <rect width="64" height="64" fill="#22aa44"/>
                <text x="5" y="20">Nuovo Asset MCP</text>
            </svg>"##,
        )
        .unwrap();
        let (err, imp) = mcp.call_tool(
            "import_assets",
            json!({
                "catalog": catalog_str,
                "paths": [fresh_svg.to_str().unwrap()],
                "category_id": cat_id
            }),
        );
        assert!(!err, "import_assets failed: {imp}");
        assert_eq!(imp["imported"].as_array().unwrap().len(), 1);

        let (err, idx_res) = mcp.call_tool("index_library", json!({ "catalog": catalog_str }));
        assert!(!err, "index_library failed: {idx_res}");
        assert_eq!(idx_res["indexed"], 1);
        assert_eq!(idx_res["remaining"], 0);

        // Write mode also exposes `merge_duplicates` and `embed_library`.
        let (err, merged) = mcp.call_tool(
            "merge_duplicates",
            json!({
                "catalog": catalog_str,
                "keep_asset_id": id1_str,
                "duplicate_asset_ids": [id2_str],
                "trash_duplicates": false
            }),
        );
        assert!(!err, "merge_duplicates failed: {merged}");
        assert_eq!(merged["keep_asset_id"], id1_str);
        assert_eq!(merged["merged_count"], 1);
        assert_eq!(merged["trashed_duplicates"], false);

        // `embed_library` reports missing semantic models cleanly when none are installed.
        let empty_dir_str = empty_models.to_str().unwrap();
        let mut mcp_nomodels = McpClient::spawn_with_env(
            &root,
            &[
                "mcp",
                "--allow-write",
                "--automation-read-root",
                root.to_str().unwrap(),
                "--automation-write-root",
                root.to_str().unwrap(),
            ],
            &[
                ("ASSETCRAFT_SEMANTIC_MODEL_DIR", empty_dir_str),
                ("ASSETCRAFT_OCR_MODEL_DIR", empty_dir_str),
                ("CRAFT_AI_DIR", empty_dir_str),
            ],
        );
        mcp_nomodels.initialize();
        let (err, embed_err) = mcp_nomodels.call_tool(
            "embed_library",
            json!({ "catalog": catalog_str, "limit": 5 }),
        );
        assert!(err, "embed_library without models should report error");
        assert!(embed_err.as_str().unwrap().contains("not installed"));

        // Write containment: reading outside_catalog is allowed, writing to it is DENIED.
        let (err, _) = mcp.call_tool(
            "library_info",
            json!({ "catalog": outside_catalog.to_str().unwrap() }),
        );
        assert!(!err);

        let (err, denied_write) = mcp.call_tool(
            "set_asset_metadata",
            json!({
                "catalog": outside_catalog.to_str().unwrap(),
                "asset_id": id1_str,
                "rating": 1
            }),
        );
        assert!(err, "expected write denied outside write root");
        assert!(denied_write.as_str().unwrap().contains("Write denied"));
    }

    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&outside);
    let _ = fs::remove_dir_all(&empty_models);
}

#[test]
fn phase4_palette_export_and_mcp_work_on_linked_libraries() {
    run_cli_palette_and_mcp_suite(LibraryKind::Linked);
}

#[test]
fn phase4_palette_export_and_mcp_work_on_managed_libraries() {
    run_cli_palette_and_mcp_suite(LibraryKind::Managed);
}
