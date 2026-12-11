$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
Push-Location $repoRoot
try {
    $env:PATH = "$env:USERPROFILE\scoop\shims;$env:USERPROFILE\scoop\apps\mingw\current\bin;$env:USERPROFILE\scoop\apps\rust-gnu\current\bin;$env:PATH"
    $env:DOTNET_ROLL_FORWARD = "Major"

    Write-Host "[1/3] Building OpalCam release binary..."
    cargo build --release
    if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed" }

    if (-not (Test-Path "dist")) { New-Item -ItemType Directory -Path "dist" -Force | Out-Null }

    Write-Host "[2/3] Building MSI installer with WiX Toolset..."
    wix eula accept wix7 2>$null
    $uiExt = Join-Path $repoRoot "installer\.wixext\wixext7\WixToolset.UI.wixext.dll"
    if (-not (Test-Path $uiExt)) { throw "Missing $uiExt" }
    wix build installer\OpalCam.wxs -arch x64 -ext $uiExt -o dist\OpalCam-1.0.8-x64.msi
    if ($LASTEXITCODE -ne 0) { throw "wix build failed" }

    Write-Host "[3/3] Copying MSI to project root..."
    Copy-Item "dist\OpalCam-1.0.8-x64.msi" "OpalCam-1.0.8-x64.msi" -Force
    Copy-Item "dist\OpalCam-1.0.8-x64.msi" "OpalCam-1.0.7-x64.msi" -Force
    Copy-Item "dist\OpalCam-1.0.8-x64.msi" "OpalCam-1.0.6-x64.msi" -Force
    Copy-Item "dist\OpalCam-1.0.8-x64.msi" "OpalCam-1.0.5-x64.msi" -Force
    Copy-Item "dist\OpalCam-1.0.8-x64.msi" "OpalCam-1.0.4-x64.msi" -Force
    Copy-Item "dist\OpalCam-1.0.8-x64.msi" "OpalCam-1.0.3-x64.msi" -Force
    Copy-Item "dist\OpalCam-1.0.8-x64.msi" "OpalCam-1.0.2-x64.msi" -Force
    Copy-Item "dist\OpalCam-1.0.8-x64.msi" "OpalCam-1.0.1-x64.msi" -Force
    Copy-Item "dist\OpalCam-1.0.8-x64.msi" "OpalCam-1.0.0-x64.msi" -Force
    Get-Item "OpalCam-1.0.8-x64.msi" | Select-Object FullName, Length, LastWriteTime
}
finally {
    Pop-Location
}
