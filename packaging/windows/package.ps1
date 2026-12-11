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
    magick "$repo/assets/icon.png" -define 'icon:auto-resize=256,128,64,48,32,16' "$work/assetcraft.ico"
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
