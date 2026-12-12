param(
    [Parameter(Mandatory)] [string] $Archive,
    [Parameter(Mandatory)] [string] $Output,
    [Parameter(Mandatory)] [string] $Version
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$architecture = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture
switch ($architecture) {
    X64 {
        $wixArchitecture = 'x64'
        $archiveArchitecture = 'x86_64'
    }
    Arm64 {
        $wixArchitecture = 'arm64'
        $archiveArchitecture = 'aarch64'
    }
    default { throw "Unsupported package architecture: $architecture" }
}
$repo = (Resolve-Path "$PSScriptRoot/../..").Path
$work = (New-Item -ItemType Directory -Path (Join-Path ([System.IO.Path]::GetTempPath()) ([guid]::NewGuid()))).FullName
try {
    $outputPath = (New-Item -ItemType Directory -Force -Path $Output).FullName
    Expand-Archive -Path $Archive -DestinationPath "$work/staging"
    $magickCmd = Get-Command magick -ErrorAction SilentlyContinue
    if ($magickCmd) {
        $magickDir = Split-Path -Parent $magickCmd.Source
        $codersDir = Join-Path $magickDir 'modules\coders'
        if ((Test-Path -LiteralPath $codersDir) -and -not $env:MAGICK_CODER_MODULE_PATH) {
            $env:MAGICK_CODER_MODULE_PATH = $codersDir
        }
        if (-not $env:MAGICK_CONFIGURE_PATH) {
            $env:MAGICK_CONFIGURE_PATH = $magickDir
        }
    }
    $icoBuilt = $false
    if ($magickCmd) {
        try {
            & $magickCmd.Source "$repo/assets/icon.png" -define 'icon:auto-resize=256,128,64,48,32,16' "$work/assetcraft.ico"
            $icoBuilt = Test-Path -LiteralPath "$work/assetcraft.ico"
        } catch {
            Write-Warning "ImageMagick failed to build ICO ($($_.Exception.Message)); falling back to embedded PNG ICO"
        }
    }
    if (-not $icoBuilt) {
        # Vista+ ICO container with an embedded 256x256 PNG payload (accepted by WiX 5).
        $pngBytes = [System.IO.File]::ReadAllBytes("$repo/assets/icon.png")
        $icoStream = [System.IO.MemoryStream]::new()
        $writer = [System.IO.BinaryWriter]::new($icoStream)
        $writer.Write([uint16]0) # Reserved
        $writer.Write([uint16]1) # Type: ICO
        $writer.Write([uint16]1) # Image count
        $writer.Write([byte]0)   # Width (0 = 256)
        $writer.Write([byte]0)   # Height (0 = 256)
        $writer.Write([byte]0)   # Color palette
        $writer.Write([byte]0)   # Reserved
        $writer.Write([uint16]1) # Color planes
        $writer.Write([uint16]32) # Bits per pixel
        $writer.Write([uint32]$pngBytes.Length)
        $writer.Write([uint32]22) # Offset of PNG data (6 + 16)
        $writer.Write($pngBytes)
        $writer.Flush()
        [System.IO.File]::WriteAllBytes("$work/assetcraft.ico", $icoStream.ToArray())
        $writer.Dispose()
        $icoStream.Dispose()
    }
    dotnet tool install wix --version 5.0.2 --tool-path "$work/tools"
    $wix = "$work/tools/wix.exe"
    $installer = "$outputPath/assetcraft-windows-$archiveArchitecture.msi"
    function Build-Installer($PackageVersion, $Destination) {
        $buildArguments = @(
            'build', "$PSScriptRoot/assetcraft.wxs", '-arch', $wixArchitecture,
            '-d', "Version=$PackageVersion", '-d', "Staging=$work/staging",
            '-d', "IconPath=$work/assetcraft.ico", '-out', $Destination
        )
        & $wix @buildArguments
    }

    Build-Installer $Version $installer
    Build-Installer '0.0.0' "$work/previous.msi"

    function Invoke-Installer($Action, $Package, $Log) {
        $packagePath = (Get-Item -LiteralPath $Package).FullName
        $logPath = [System.IO.Path]::GetFullPath($Log)
        $startInfo = [System.Diagnostics.ProcessStartInfo]::new(
            (Join-Path ([Environment]::SystemDirectory) 'msiexec.exe'))
        foreach ($argument in @($Action, $packagePath, '/quiet', '/norestart', '/l*v', $logPath)) {
            $startInfo.ArgumentList.Add($argument)
        }

        Write-Host "Windows Installer $Action $packagePath"
        $process = [System.Diagnostics.Process]::Start($startInfo)
        try {
            $process.WaitForExit()
            if ($process.ExitCode -ne 0) {
                if (Test-Path -LiteralPath $logPath) { Get-Content -LiteralPath $logPath -Tail 100 }
                throw "Windows Installer $Action failed for $packagePath with exit code $($process.ExitCode)"
            }
        } finally {
            $process.Dispose()
        }
    }

    $installed = Join-Path $env:LOCALAPPDATA 'Programs/AssetCraft'
    $shortcut = Join-Path ([Environment]::GetFolderPath('Programs')) 'AssetCraft.lnk'
    Invoke-Installer '/i' "$work/previous.msi" "$work/install.log"
    & "$installed/assetcraft-cli.exe" --help
    Invoke-Installer '/i' $installer "$work/upgrade.log"
    & "$installed/assetcraft-cli.exe" --help
    if (!(Test-Path $shortcut) -or !(Test-Path "$installed/assetcraft-desktop.exe")) {
        throw 'Missing desktop executable or Start menu shortcut.'
    }
    Invoke-Installer '/x' $installer "$work/uninstall.log"
    if ((Test-Path "$installed/assetcraft-desktop.exe") -or (Test-Path "$installed/assetcraft-cli.exe") -or (Test-Path $shortcut)) {
        throw 'Windows Installer left application files or shortcuts behind.'
    }
    $symbols = [System.IO.Path]::ChangeExtension($installer, 'wixpdb')
    if (Test-Path $symbols) { Remove-Item $symbols }
} finally {
    Remove-Item -Recurse -Force $work
}
