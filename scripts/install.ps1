<#
.SYNOPSIS
  One-line zero-clone installer & automated test for Windows 10 and Windows 11.
  Run in PowerShell:
    irm https://raw.githubusercontent.com/inoukt/openport2/main/scripts/install.ps1 | iex
#>
$ErrorActionPreference = "Stop"
$RepoSlug = "inoukt/openport2"

$cv = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion' -ErrorAction SilentlyContinue
$build = [int]($cv.CurrentBuildNumber)
$osName = if ($build -ge 22000) { "Windows 11" } elseif ($build -ge 10240) { "Windows 10" } else { "Windows (build $build)" }
$driverMode = if ($build -lt 10240) { "winusb" } else { "usbser" }
Write-Host "==> [openport2] Automated installer for $osName (build $build)" -ForegroundColor Cyan

$apiUrl = "https://api.github.com/repos/$RepoSlug/releases/latest"
$release = Invoke-RestMethod -Uri $apiUrl -Headers @{ "User-Agent" = "openport2-install" }
$asset = $release.assets | Where-Object { $_.name -like "*windows*x86_64*.zip" } | Select-Object -First 1
if (-not $asset) { throw "No Windows x86_64 archive found in release $($release.tag_name)." }

$InstallDir = Join-Path $env:LOCALAPPDATA "openport2\bin"
New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
$tmpDir = Join-Path $env:TEMP ("openport2-inst-" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $tmpDir | Out-Null

try {
    $zipPath = Join-Path $tmpDir $asset.name
    Write-Host "==> Downloading $($asset.name) ($($release.tag_name))..." -ForegroundColor Cyan
    Invoke-WebRequest -Uri $asset.browser_download_url -OutFile $zipPath -UseBasicParsing
    Expand-Archive -Path $zipPath -DestinationPath $tmpDir -Force

    $exe = Get-ChildItem -Path $tmpDir -Filter "openport2.exe" -Recurse | Select-Object -First 1
    if (-not $exe) { throw "openport2.exe missing from archive" }
    $DestExe = Join-Path $InstallDir "openport2.exe"
    Copy-Item -Force $exe.FullName $DestExe

    # Copy starter TOML profiles into ~/.config/openport2/addons
    $addonsSrc = Join-Path $tmpDir "addons"
    if (Test-Path $addonsSrc) {
        $addonsDst = Join-Path $env:USERPROFILE ".config\openport2\addons"
        New-Item -ItemType Directory -Force -Path $addonsDst | Out-Null
        Copy-Item -Force "$addonsSrc\*.toml" $addonsDst -ErrorAction SilentlyContinue
    }
} finally {
    Remove-Item -Recurse -Force $tmpDir -ErrorAction SilentlyContinue
}

$UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
if ($UserPath -notlike "*$InstallDir*") {
    [Environment]::SetEnvironmentVariable("Path", "$InstallDir;$UserPath", "User")
}
$env:PATH = "$InstallDir;$env:PATH"
Write-Host "==> Installed $DestExe (added to user PATH)" -ForegroundColor Green

Write-Host "`n==> Checking $osName OpenPort 2.0 driver status..." -ForegroundColor Cyan
$doc = (& $DestExe --json doctor | Out-String) | ConvertFrom-Json
& $DestExe doctor

$needsFix = $false
$customDetected = $false
if ($doc.ok -and $doc.data.checks) {
    foreach ($c in $doc.data.checks) {
        if ($c.name -eq "win_custom_driver") { $customDetected = $true }
        if (($c.name -eq "win_driver_policy" -or $c.name -eq "win11_driver_policy") -and ($c.status -eq "error")) {
            $needsFix = $true
        }
    }
}
if ($customDetected) {
    Write-Host "`n==> Custom/third-party OpenPort 2.0 driver detected — leaving it untouched." -ForegroundColor Yellow
    Write-Host "    (To switch with full automatic backup, run: openport2 setup --mode usbser --apply --allow-custom-driver)" -ForegroundColor DarkGray
} elseif ($needsFix) {
    Write-Host "`n==> Blocked legacy Tactrix driver detected — backing up & switching to Microsoft inbox $driverMode..." -ForegroundColor Yellow
    & $DestExe setup --mode $driverMode --apply
    Start-Sleep -Seconds 2
    & $DestExe doctor
}

Write-Host "`n==> Running automated self-test (offline + live cable if plugged in)..." -ForegroundColor Cyan
& $DestExe selftest
if ($LASTEXITCODE -ne 0) { throw "Selftest failed with exit code $LASTEXITCODE" }

Write-Host "`n[openport2] Ready! Open a new terminal and run: openport2 --help" -ForegroundColor Green
