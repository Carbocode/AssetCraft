use assetcraft::LibraryKind;
use chrono::Local;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Maximum raw PNG image payload accepted from the OS clipboard (128 MiB).
pub(crate) const MAX_CLIPBOARD_IMAGE_BYTES: usize = 128 * 1024 * 1024;
/// PNG file signature (8 bytes).
const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// Platform-appropriate shortcut display hint for `Cmd`/`Ctrl` + `key`.
pub(crate) fn shortcut_hint(key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("⌘{key}")
    } else {
        format!("Ctrl+{key}")
    }
}

/// Platform-appropriate shortcut display hint for `Shift` + `Cmd`/`Ctrl` + `key`.
pub(crate) fn shortcut_shift_hint(key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("⇧⌘{key}")
    } else {
        format!("Ctrl+Shift+{key}")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CopiedLibraryAsset {
    pub(crate) id: Uuid,
    pub(crate) display_name: String,
    pub(crate) path: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ClipboardSource {
    FileManager {
        paths: Vec<PathBuf>,
        cut: bool,
    },
    Library {
        catalog: PathBuf,
        library_kind: LibraryKind,
        assets: Vec<CopiedLibraryAsset>,
        cut_from_category: Option<Uuid>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum OsClipboardContent {
    Files { paths: Vec<PathBuf>, cut: bool },
    PngImage(Vec<u8>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ResolvedPaste {
    FileManager {
        paths: Vec<PathBuf>,
        cut: bool,
    },
    Library {
        catalog: PathBuf,
        library_kind: LibraryKind,
        assets: Vec<CopiedLibraryAsset>,
        cut_from_category: Option<Uuid>,
    },
    ExternalFiles {
        paths: Vec<PathBuf>,
        cut: bool,
    },
    ExternalPng(Vec<u8>),
}

/// Abstraction over the OS system clipboard so tests can verify precedence and
/// cross-workspace fallback deterministically without a live display server.
pub(crate) trait OsClipboardBackend {
    fn write_files(&self, paths: &[PathBuf], cut: bool) -> bool;
    fn read(&self) -> Option<OsClipboardContent>;
}

#[derive(Default)]
pub(crate) struct SystemOsClipboard;

impl OsClipboardBackend for SystemOsClipboard {
    fn write_files(&self, paths: &[PathBuf], cut: bool) -> bool {
        write_os_files(paths, cut)
    }

    fn read(&self) -> Option<OsClipboardContent> {
        read_os_clipboard()
    }
}

pub(crate) struct LibraryClipboardPayload {
    pub(crate) catalog: PathBuf,
    pub(crate) library_kind: LibraryKind,
    pub(crate) assets: Vec<CopiedLibraryAsset>,
    pub(crate) cut_from_category: Option<Uuid>,
    pub(crate) os_paths: Vec<PathBuf>,
    pub(crate) staged_managed: Option<tempfile::TempDir>,
}

/// Shared desktop clipboard state spanning both the Library and File Manager
/// workspaces, synchronized with the OS clipboard when available.
#[derive(Default)]
pub(crate) struct DesktopClipboard {
    source: Option<ClipboardSource>,
    /// The exact file paths last exported to the OS clipboard by AssetCraft.
    /// Used to distinguish our own copy (preserving richer in-app metadata)
    /// from an external copy made in Finder / Explorer / Nautilus.
    last_os_paths: Option<Vec<PathBuf>>,
    /// Temporary staging directory holding materialized Managed assets for
    /// external OS clipboard pastes. Automatically cleaned up on the next copy
    /// or when `Desktop` exits.
    staged_managed: Option<tempfile::TempDir>,
}

impl DesktopClipboard {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn source(&self) -> Option<&ClipboardSource> {
        self.source.as_ref()
    }

    pub(crate) fn clear(&mut self) {
        self.source = None;
        self.last_os_paths = None;
        self.staged_managed = None;
    }

    pub(crate) fn clear_cut_state(&mut self) {
        match &mut self.source {
            Some(ClipboardSource::FileManager { cut: true, .. }) => {
                self.clear();
            }
            Some(ClipboardSource::Library {
                cut_from_category, ..
            }) => {
                *cut_from_category = None;
            }
            _ => {}
        }
    }

    /// Records a File Manager copy or cut and mirrors the paths to the OS clipboard.
    pub(crate) fn set_file_manager(
        &mut self,
        paths: Vec<PathBuf>,
        cut: bool,
        os: &dyn OsClipboardBackend,
    ) {
        self.staged_managed = None;
        let wrote_os = !paths.is_empty() && os.write_files(&paths, cut);
        self.last_os_paths = wrote_os.then(|| paths.clone());
        self.source = Some(ClipboardSource::FileManager { paths, cut });
    }

    /// Records a Library copy or category-cut and mirrors resolved/materialized
    /// paths to the OS clipboard (non-destructively, always `cut = false` on the
    /// OS clipboard so external apps never delete catalog files).
    pub(crate) fn set_library(
        &mut self,
        payload: LibraryClipboardPayload,
        os: &dyn OsClipboardBackend,
    ) {
        self.staged_managed = payload.staged_managed;
        let wrote_os = !payload.os_paths.is_empty() && os.write_files(&payload.os_paths, false);
        self.last_os_paths = wrote_os.then_some(payload.os_paths);
        self.source = Some(ClipboardSource::Library {
            catalog: payload.catalog,
            library_kind: payload.library_kind,
            assets: payload.assets,
            cut_from_category: payload.cut_from_category,
        });
    }

    /// Resolves what should be pasted right now by checking the OS clipboard
    /// first (so external apps take precedence when newer), while preserving
    /// richer in-app metadata when the OS clipboard still holds our own copy,
    /// and falling back cleanly to the in-app clipboard when OS clipboard tools
    /// are unavailable (e.g. headless CI / Xvfb).
    pub(crate) fn resolve_paste(&self, os: &dyn OsClipboardBackend) -> Option<ResolvedPaste> {
        if let Some(os_content) = os.read() {
            match os_content {
                OsClipboardContent::Files { paths, cut } if !paths.is_empty() => {
                    if self.matches_our_os_paths(&paths)
                        && let Some(source) = &self.source
                    {
                        return Some(source_to_resolved(source));
                    }
                    return Some(ResolvedPaste::ExternalFiles { paths, cut });
                }
                OsClipboardContent::PngImage(bytes) if is_valid_png(&bytes) => {
                    return Some(ResolvedPaste::ExternalPng(bytes));
                }
                _ => {}
            }
        }
        self.source.as_ref().map(source_to_resolved)
    }

    fn matches_our_os_paths(&self, os_paths: &[PathBuf]) -> bool {
        let Some(ours) = &self.last_os_paths else {
            return false;
        };
        if ours.len() != os_paths.len() {
            return false;
        }
        ours.iter().zip(os_paths.iter()).all(|(a, b)| a == b)
    }
}

fn source_to_resolved(source: &ClipboardSource) -> ResolvedPaste {
    match source {
        ClipboardSource::FileManager { paths, cut } => ResolvedPaste::FileManager {
            paths: paths.clone(),
            cut: *cut,
        },
        ClipboardSource::Library {
            catalog,
            library_kind,
            assets,
            cut_from_category,
        } => ResolvedPaste::Library {
            catalog: catalog.clone(),
            library_kind: *library_kind,
            assets: assets.clone(),
            cut_from_category: *cut_from_category,
        },
    }
}

/// Checks that `bytes` looks like a valid, bounded PNG image.
pub(crate) fn is_valid_png(bytes: &[u8]) -> bool {
    bytes.len() >= PNG_SIGNATURE.len()
        && bytes.len() <= MAX_CLIPBOARD_IMAGE_BYTES
        && bytes.starts_with(PNG_SIGNATURE)
}

/// Atomically creates a new non-clobbering PNG file in `dir` using
/// `OpenOptions::create_new(true)` so concurrent writes can never overwrite an
/// existing file.
pub(crate) fn write_clipboard_png_unique(dir: &Path, png_bytes: &[u8]) -> io::Result<PathBuf> {
    if !is_valid_png(png_bytes) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Clipboard image is not a valid PNG or exceeds the size limit",
        ));
    }
    fs::create_dir_all(dir)?;
    let now = Local::now();
    let stem = format!("clipboard-{}", now.format("%Y%m%d-%H%M%S"));
    for suffix in 0u32..=1_000 {
        let name = if suffix == 0 {
            format!("{stem}.png")
        } else {
            format!("{stem}-{}.png", suffix + 1)
        };
        let path = dir.join(name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                if let Err(error) = file.write_all(png_bytes).and_then(|()| file.flush()) {
                    let _ = fs::remove_file(&path);
                    return Err(error);
                }
                return Ok(path);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    let fallback = dir.join(format!("{stem}-{}.png", Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&fallback)?;
    if let Err(error) = file.write_all(png_bytes).and_then(|()| file.flush()) {
        let _ = fs::remove_file(&fallback);
        return Err(error);
    }
    Ok(fallback)
}

/// Returns the dedicated folder beside a Linked catalog where pasted raw
/// clipboard images are stored before being linked into the catalog.
pub(crate) fn linked_clipboard_dir(catalog_path: &Path) -> PathBuf {
    catalog_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("Clipboard")
}

// ---------------------------------------------------------------------------
// RFC 2483 `text/uri-list` and `x-special/gnome-copied-files` codecs
// ---------------------------------------------------------------------------

#[cfg(any(target_os = "linux", test))]
pub(crate) fn encode_file_uri(path: &Path) -> Option<String> {
    let raw = path.to_str()?;
    let normalized = raw.replace('\\', "/");
    // Strip Windows verbatim prefix `//?/` if present.
    let normalized = normalized
        .strip_prefix("//?/")
        .unwrap_or(normalized.as_str());
    let mut out = String::from("file://");
    if !normalized.starts_with('/') {
        out.push('/');
    }
    for byte in normalized.bytes() {
        let unreserved =
            byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'.' | b'_' | b'~' | b':');
        if unreserved {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    Some(out)
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn decode_file_uri(uri: &str) -> Option<PathBuf> {
    let trimmed = uri.trim();
    let rest = trimmed
        .strip_prefix("file://localhost/")
        .map(|s| format!("/{s}"))
        .or_else(|| trimmed.strip_prefix("file://").map(str::to_owned))?;
    if !rest.starts_with('/') {
        return None;
    }
    let decoded_bytes = percent_decode(rest.as_bytes())?;
    let decoded = String::from_utf8(decoded_bytes).ok()?;
    // Handle Windows drive paths encoded as `/C:/path/to/file`.
    let bytes = decoded.as_bytes();
    if cfg!(windows)
        && bytes.len() >= 3
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
    {
        return Some(PathBuf::from(decoded[1..].replace('/', "\\")));
    }
    Some(PathBuf::from(decoded))
}

#[cfg(any(target_os = "linux", test))]
fn percent_decode(input: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'%' {
            if i + 2 >= input.len() {
                return None;
            }
            let hi = hex_nibble(input[i + 1])?;
            let lo = hex_nibble(input[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(input[i]);
            i += 1;
        }
    }
    Some(out)
}

#[cfg(any(target_os = "linux", test))]
fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn format_uri_list(paths: &[PathBuf]) -> String {
    let mut out = String::new();
    for path in paths {
        if let Some(uri) = encode_file_uri(path) {
            out.push_str(&uri);
            out.push_str("\r\n");
        }
    }
    out
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_uri_list(text: &str) -> Vec<PathBuf> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(decode_file_uri)
        .collect()
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn format_gnome_copied_files(paths: &[PathBuf], cut: bool) -> String {
    let mut out = String::from(if cut { "cut\n" } else { "copy\n" });
    for (idx, path) in paths.iter().enumerate() {
        if let Some(uri) = encode_file_uri(path) {
            if idx > 0 {
                out.push('\n');
            }
            out.push_str(&uri);
        }
    }
    out
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_gnome_copied_files(text: &str) -> Option<(Vec<PathBuf>, bool)> {
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let mode = lines.next()?;
    let cut = match mode {
        "cut" => true,
        "copy" => false,
        _ => return None,
    };
    let paths: Vec<PathBuf> = lines.filter_map(decode_file_uri).collect();
    (!paths.is_empty()).then_some((paths, cut))
}

// ---------------------------------------------------------------------------
// Platform OS clipboard implementations (Linux, macOS, Windows)
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
fn write_os_files(paths: &[PathBuf], cut: bool) -> bool {
    use std::process::{Command, Stdio};

    if paths.is_empty() {
        return false;
    }
    let has_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
    let has_x11 = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty());

    let (mime, payload) = if cut {
        (
            "x-special/gnome-copied-files",
            format_gnome_copied_files(paths, true),
        )
    } else {
        ("text/uri-list", format_uri_list(paths))
    };
    if payload.trim().is_empty() {
        return false;
    }

    let spawn_and_feed = |program: &str, args: &[&str]| -> bool {
        let Ok(mut child) = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            return false;
        };
        if let Some(mut stdin) = child.stdin.take()
            && stdin.write_all(payload.as_bytes()).is_err()
        {
            let _ = child.kill();
            let _ = child.wait();
            return false;
        }
        // Dropping `stdin` closes the pipe so the tool finishes reading and daemonizes/exits.
        child.wait().is_ok_and(|status| status.success())
    };

    if has_wayland && spawn_and_feed("wl-copy", &["--type", mime]) {
        return true;
    }
    if has_x11 {
        if spawn_and_feed("xclip", &["-selection", "clipboard", "-t", mime]) {
            return true;
        }
        if !cut && spawn_and_feed("xsel", &["--clipboard", "--input"]) {
            return true;
        }
    }
    false
}

#[cfg(target_os = "linux")]
fn read_os_clipboard() -> Option<OsClipboardContent> {
    use std::process::{Command, Stdio};

    let has_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
    let has_x11 = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty());

    let run = |program: &str, args: &[&str]| -> Option<Vec<u8>> {
        let output = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        output.status.success().then_some(output.stdout)
    };

    if has_wayland && let Some(types_raw) = run("wl-paste", &["--list-types"]) {
        let types = String::from_utf8_lossy(&types_raw);
        let has_type = |needle: &str| types.lines().any(|line| line.trim() == needle);
        if has_type("x-special/gnome-copied-files")
            && let Some(raw) = run(
                "wl-paste",
                &["--no-newline", "--type", "x-special/gnome-copied-files"],
            )
            && let Some((paths, cut)) = parse_gnome_copied_files(&String::from_utf8_lossy(&raw))
        {
            return Some(OsClipboardContent::Files { paths, cut });
        }
        if has_type("text/uri-list")
            && let Some(raw) = run("wl-paste", &["--no-newline", "--type", "text/uri-list"])
        {
            let paths = parse_uri_list(&String::from_utf8_lossy(&raw));
            if !paths.is_empty() {
                return Some(OsClipboardContent::Files { paths, cut: false });
            }
        }
        if has_type("image/png")
            && let Some(raw) = run("wl-paste", &["--type", "image/png"])
            && is_valid_png(&raw)
        {
            return Some(OsClipboardContent::PngImage(raw));
        }
    }

    if has_x11 {
        if let Some(targets_raw) = run("xclip", &["-selection", "clipboard", "-o", "-t", "TARGETS"])
        {
            let targets = String::from_utf8_lossy(&targets_raw);
            let has_target = |needle: &str| targets.lines().any(|line| line.trim() == needle);
            if has_target("x-special/gnome-copied-files")
                && let Some(raw) = run(
                    "xclip",
                    &[
                        "-selection",
                        "clipboard",
                        "-o",
                        "-t",
                        "x-special/gnome-copied-files",
                    ],
                )
                && let Some((paths, cut)) = parse_gnome_copied_files(&String::from_utf8_lossy(&raw))
            {
                return Some(OsClipboardContent::Files { paths, cut });
            }
            if has_target("text/uri-list")
                && let Some(raw) = run(
                    "xclip",
                    &["-selection", "clipboard", "-o", "-t", "text/uri-list"],
                )
            {
                let paths = parse_uri_list(&String::from_utf8_lossy(&raw));
                if !paths.is_empty() {
                    return Some(OsClipboardContent::Files { paths, cut: false });
                }
            }
            if has_target("image/png")
                && let Some(raw) = run(
                    "xclip",
                    &["-selection", "clipboard", "-o", "-t", "image/png"],
                )
                && is_valid_png(&raw)
            {
                return Some(OsClipboardContent::PngImage(raw));
            }
        } else if let Some(raw) = run("xsel", &["--clipboard", "--output"]) {
            let paths = parse_uri_list(&String::from_utf8_lossy(&raw));
            if !paths.is_empty() {
                return Some(OsClipboardContent::Files { paths, cut: false });
            }
        }
    }

    None
}

#[cfg(target_os = "macos")]
fn write_os_files(paths: &[PathBuf], _cut: bool) -> bool {
    use std::process::{Command, Stdio};

    if paths.is_empty() {
        return false;
    }
    // Use JXA (JavaScript for Automation) with NSPasteboard and pass paths via
    // argv so arbitrary filenames never suffer from script/shell injection.
    const SCRIPT: &str = r#"
ObjC.import('AppKit');
ObjC.import('Foundation');
function run(argv) {
    var pb = $.NSPasteboard.generalPasteboard;
    pb.clearContents;
    var urls = $.NSMutableArray.alloc.init;
    for (var i = 0; i < argv.length; i++) {
        urls.addObject($.NSURL.fileURLWithPath($(argv[i])));
    }
    return pb.writeObjects(urls) ? "ok" : "err";
}
"#;
    let mut cmd = Command::new("osascript");
    cmd.args(["-l", "JavaScript", "-e", SCRIPT]);
    for path in paths {
        cmd.arg(path);
    }
    cmd.stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|out| {
            out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == "ok"
        })
}

#[cfg(target_os = "macos")]
fn read_os_clipboard() -> Option<OsClipboardContent> {
    use std::process::{Command, Stdio};

    const FILES_SCRIPT: &str = r#"
ObjC.import('AppKit');
ObjC.import('Foundation');
function run() {
    var pb = $.NSPasteboard.generalPasteboard;
    var classes = $.NSArray.arrayWithObject($.NSURL);
    var opts = $.NSDictionary.dictionaryWithObjectForKey(
        $.NSNumber.numberWithBool(true),
        $.NSPasteboardURLReadingFileURLsOnlyKey
    );
    var urls = pb.readObjectsForClassesOptions(classes, opts);
    if (!urls || urls.count === 0) return "";
    var out = [];
    for (var i = 0; i < urls.count; i++) {
        var p = ObjC.unwrap(urls.objectAtIndex(i).path);
        if (p) out.push(p);
    }
    return out.join("\n");
}
"#;
    if let Ok(output) = Command::new("osascript")
        .args(["-l", "JavaScript", "-e", FILES_SCRIPT])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        && output.status.success()
    {
        let text = String::from_utf8_lossy(&output.stdout);
        let paths: Vec<PathBuf> = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(PathBuf::from)
            .collect();
        if !paths.is_empty() {
            return Some(OsClipboardContent::Files { paths, cut: false });
        }
    }

    const IMAGE_SCRIPT: &str = r#"
ObjC.import('AppKit');
ObjC.import('Foundation');
function run() {
    var pb = $.NSPasteboard.generalPasteboard;
    var png = pb.dataForType($.NSPasteboardTypePNG);
    if (!png || png.length === 0) {
        var tiff = pb.dataForType($.NSPasteboardTypeTIFF);
        if (tiff && tiff.length > 0) {
            var rep = $.NSBitmapImageRep.imageRepWithData(tiff);
            if (rep) {
                png = rep.representationUsingTypeProperties($.NSBitmapImageFileTypePNG, $.NSDictionary.dictionary);
            }
        }
    }
    if (!png || png.length === 0) return "";
    return ObjC.unwrap(png.base64EncodedStringWithOptions(0));
}
"#;
    if let Ok(output) = Command::new("osascript")
        .args(["-l", "JavaScript", "-e", IMAGE_SCRIPT])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        && output.status.success()
    {
        let b64 = String::from_utf8_lossy(&output.stdout);
        if let Some(bytes) = decode_base64(b64.trim())
            && is_valid_png(&bytes)
        {
            return Some(OsClipboardContent::PngImage(bytes));
        }
    }
    None
}

#[cfg(windows)]
fn write_os_files(paths: &[PathBuf], _cut: bool) -> bool {
    use std::process::{Command, Stdio};

    if paths.is_empty() {
        return false;
    }
    let payload: String = paths
        .iter()
        .filter_map(|p| p.to_str())
        .collect::<Vec<_>>()
        .join("\n");
    if payload.is_empty() {
        return false;
    }
    const SCRIPT: &str = r#"
Add-Type -AssemblyName System.Windows.Forms
$sr = [System.IO.StreamReader]::new([Console]::OpenStandardInput(), [System.Text.UTF8Encoding]::new($false))
$lines = $sr.ReadToEnd() -split "`r?`n" | Where-Object { $_.Length -gt 0 }
$col = New-Object System.Collections.Specialized.StringCollection
foreach ($l in $lines) { [void]$col.Add($l) }
if ($col.Count -gt 0) { [System.Windows.Forms.Clipboard]::SetFileDropList($col) }
"#;
    let Ok(mut child) = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-STA", "-Command", SCRIPT])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take()
        && stdin.write_all(payload.as_bytes()).is_err()
    {
        let _ = child.kill();
        let _ = child.wait();
        return false;
    }
    child.wait().is_ok_and(|status| status.success())
}

#[cfg(windows)]
fn read_os_clipboard() -> Option<OsClipboardContent> {
    use std::process::{Command, Stdio};

    const SCRIPT: &str = r#"
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
$sw = [System.IO.StreamWriter]::new([Console]::OpenStandardOutput(), [System.Text.UTF8Encoding]::new($false))
if ([System.Windows.Forms.Clipboard]::ContainsFileDropList()) {
    $sw.WriteLine("FILES")
    foreach ($f in [System.Windows.Forms.Clipboard]::GetFileDropList()) {
        $sw.WriteLine($f)
    }
} elseif ([System.Windows.Forms.Clipboard]::ContainsImage()) {
    $img = [System.Windows.Forms.Clipboard]::GetImage()
    if ($null -ne $img) {
        $ms = New-Object System.IO.MemoryStream
        $img.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
        $sw.WriteLine("PNG")
        $sw.WriteLine([Convert]::ToBase64String($ms.ToArray()))
    }
}
$sw.Flush()
"#;
    let output = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-STA", "-Command", SCRIPT])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut lines = text.lines();
    match lines.next()?.trim() {
        "FILES" => {
            let paths: Vec<PathBuf> = lines
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(PathBuf::from)
                .collect();
            (!paths.is_empty()).then_some(OsClipboardContent::Files { paths, cut: false })
        }
        "PNG" => {
            let b64: String = lines.map(str::trim).collect();
            let bytes = decode_base64(&b64)?;
            is_valid_png(&bytes).then_some(OsClipboardContent::PngImage(bytes))
        }
        _ => None,
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn write_os_files(_paths: &[PathBuf], _cut: bool) -> bool {
    false
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn read_os_clipboard() -> Option<OsClipboardContent> {
    None
}

/// Minimal pure-Rust standard Base64 decoder used for macOS/Windows PNG transport.
#[cfg(any(target_os = "macos", windows, test))]
fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if clean.is_empty() || !clean.len().is_multiple_of(4) {
        return None;
    }
    let val = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for chunk in clean.as_chunks::<4>().0 {
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3])?;
                out.push((c << 6) | d);
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const MINI_PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x00, 0x00, 0x00, 0x00, 0x3a,
        0x7e, 0x9b, 0x55, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x70,
        0x03, 0x00, 0x00, 0x48, 0x00, 0x47, 0xe6, 0xdf, 0xdc, 0x2f, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];

    struct MockOsClipboard {
        available: bool,
        content: RefCell<Option<OsClipboardContent>>,
    }

    impl MockOsClipboard {
        fn unavailable() -> Self {
            Self {
                available: false,
                content: RefCell::new(None),
            }
        }

        fn with_content(content: Option<OsClipboardContent>) -> Self {
            Self {
                available: true,
                content: RefCell::new(content),
            }
        }
    }

    impl OsClipboardBackend for MockOsClipboard {
        fn write_files(&self, paths: &[PathBuf], cut: bool) -> bool {
            if !self.available {
                return false;
            }
            *self.content.borrow_mut() = Some(OsClipboardContent::Files {
                paths: paths.to_vec(),
                cut,
            });
            true
        }

        fn read(&self) -> Option<OsClipboardContent> {
            if !self.available {
                return None;
            }
            self.content.borrow().clone()
        }
    }

    #[test]
    fn uri_list_round_trip_handles_spaces_and_special_chars() {
        let paths = vec![
            PathBuf::from("/tmp/my folder/hero image #1.png"),
            PathBuf::from("/tmp/100% pure/café.svg"),
        ];
        let encoded = format_uri_list(&paths);
        assert!(encoded.contains("file:///tmp/my%20folder/hero%20image%20%231.png\r\n"));
        assert_eq!(parse_uri_list(&encoded), paths);
    }

    #[test]
    fn gnome_copied_files_round_trip_copy_and_cut() {
        let paths = vec![PathBuf::from("/tmp/a.png"), PathBuf::from("/tmp/b 2.png")];
        let cut_str = format_gnome_copied_files(&paths, true);
        assert_eq!(
            parse_gnome_copied_files(&cut_str),
            Some((paths.clone(), true))
        );
        let copy_str = format_gnome_copied_files(&paths, false);
        assert_eq!(parse_gnome_copied_files(&copy_str), Some((paths, false)));
    }

    #[test]
    fn clipboard_prefers_external_override_and_falls_back_when_os_unavailable() {
        let mut cb = DesktopClipboard::new();
        let os = MockOsClipboard::with_content(None);
        let id = Uuid::new_v4();
        let asset_path = PathBuf::from("/tmp/asset.png");
        cb.set_library(
            LibraryClipboardPayload {
                catalog: PathBuf::from("/tmp/lib/catalog.sqlite"),
                library_kind: LibraryKind::Linked,
                assets: vec![CopiedLibraryAsset {
                    id,
                    display_name: "asset.png".to_owned(),
                    path: asset_path.clone(),
                }],
                cut_from_category: None,
                os_paths: vec![asset_path.clone()],
                staged_managed: None,
            },
            &os,
        );
        // Same OS paths -> preserves richer Library source.
        assert!(matches!(
            cb.resolve_paste(&os),
            Some(ResolvedPaste::Library { .. })
        ));

        // External app copies a PNG image -> external PNG takes precedence.
        *os.content.borrow_mut() = Some(OsClipboardContent::PngImage(MINI_PNG.to_vec()));
        assert_eq!(
            cb.resolve_paste(&os),
            Some(ResolvedPaste::ExternalPng(MINI_PNG.to_vec()))
        );

        // Headless/unavailable OS clipboard -> falls back to in-app clipboard.
        let offline = MockOsClipboard::unavailable();
        assert!(matches!(
            cb.resolve_paste(&offline),
            Some(ResolvedPaste::Library { .. })
        ));
    }

    #[test]
    fn write_clipboard_png_unique_never_clobbers_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        let first = write_clipboard_png_unique(dir.path(), MINI_PNG).unwrap();
        let second = write_clipboard_png_unique(dir.path(), MINI_PNG).unwrap();
        assert_ne!(first, second);
        assert!(first.is_file());
        assert!(second.is_file());
        assert_eq!(fs::read(&first).unwrap(), MINI_PNG);
        assert_eq!(fs::read(&second).unwrap(), MINI_PNG);
    }

    #[test]
    fn base64_decoder_round_trips_standard_vectors() {
        assert_eq!(
            decode_base64("SGVsbG8=").as_deref(),
            Some(b"Hello".as_slice())
        );
        assert_eq!(decode_base64("YWJj").as_deref(), Some(b"abc".as_slice()));
    }
}
