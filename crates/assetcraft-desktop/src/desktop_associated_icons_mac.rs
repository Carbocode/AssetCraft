use std::{
    fs::File,
    io::Read,
    path::Path,
    process::{Command, Stdio},
};

use craft::{egui::ColorImage, host::queue::Cancel};

use super::decode_png_icon;

pub(super) fn load(_path: &Path, filename: &str, cancel: &Cancel) -> Option<ColorImage> {
    let extension = Path::new(filename).extension()?;
    if cancel.is_cancelled() {
        return None;
    }
    let directory = tempfile::tempdir().ok()?;
    let icon_path = directory.path().join("icon.png");
    // Resolve the original extension through Launch Services, then render the app bundle icon.
    const SCRIPT: &str = r#"
ObjC.import('AppKit');
ObjC.import('UniformTypeIdentifiers');
function run(argv) {
  var type = $.UTType.typeWithFilenameExtension(argv[0]);
  if (!type || type.isNil()) return;
  var workspace = $.NSWorkspace.sharedWorkspace;
  var app = workspace.URLForApplicationToOpenContentType(type);
  if (!app || app.isNil()) return;

  var image = workspace.iconForFile(app.path);
  var canvas = $.NSImage.alloc.initWithSize($.NSMakeSize(96, 96));
  var bounds = $.NSMakeRect(0, 0, 96, 96);
  canvas.lockFocus;
  image.drawInRectFromRectOperationFraction(bounds, $.NSMakeRect(0, 0, 0, 0), $.NSCompositingOperationCopy, 1);
  var bitmap = $.NSBitmapImageRep.alloc.initWithFocusedViewRect(bounds);
  canvas.unlockFocus;
  if (!bitmap || bitmap.isNil()) return;
  var png = bitmap.representationUsingTypeProperties($.NSBitmapImageFileTypePNG, $.NSDictionary.dictionary);
  if (png && !png.isNil()) png.writeToFileAtomically(argv[1], false);
}
"#;
    let status = Command::new("/usr/bin/osascript")
        .args(["-l", "JavaScript", "-e", SCRIPT, "--"])
        .arg(extension)
        .arg(&icon_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()?;
    if !status.success() || cancel.is_cancelled() {
        return None;
    }
    let mut bytes = Vec::new();
    File::open(icon_path)
        .ok()?
        .take((4 << 20) + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    decode_png_icon(&bytes)
}
