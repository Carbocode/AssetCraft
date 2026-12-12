use std::{
    env,
    os::windows::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
};

use craft::{egui::ColorImage, host::queue::Cancel};

use super::decode_png_icon;

pub(super) fn load(_path: &Path, filename: &str, cancel: &Cancel) -> Option<ColorImage> {
    let extension = Path::new(filename).extension()?;
    let app = crate::desktop_trash_windows::associated_executable(extension).ok()?;
    if !app.is_absolute()
        || app.file_name()?.eq_ignore_ascii_case("OpenWith.exe")
        || cancel.is_cancelled()
    {
        return None;
    }
    // System.Drawing reads the selected executable's icon resource without launching it.
    const SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
$icon = [System.Drawing.Icon]::ExtractAssociatedIcon($env:ASSETCRAFT_ICON_EXE)
if ($null -eq $icon) { return }
$bitmap = $icon.ToBitmap()
$buffer = [System.IO.MemoryStream]::new()
try {
  $bitmap.Save($buffer, [System.Drawing.Imaging.ImageFormat]::Png)
  if ($buffer.Length -le 4194304) {
    $bytes = $buffer.ToArray()
    [Console]::OpenStandardOutput().Write($bytes, 0, $bytes.Length)
  }
} finally {
  $buffer.Dispose()
  $bitmap.Dispose()
  $icon.Dispose()
}
"#;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let system_root = env::var_os("SystemRoot")?;
    let shell = Path::new(&system_root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    if !shell.is_absolute() {
        return None;
    }
    let output = Command::new(shell)
        .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
        .env("ASSETCRAFT_ICON_EXE", app)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() || cancel.is_cancelled() {
        return None;
    }
    decode_png_icon(&output.stdout)
}
