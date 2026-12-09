<#
.SYNOPSIS
  Zero-friction automated setup, install, driver remediation, and testing for `openport2`
  on Windows 10 and Windows 11 (Secure Boot & Core Isolation / HVCI compatible).

  Default behavior (no flags required!):
  1. Detects Windows 10 vs Windows 11 build and chooses the right inbox driver strategy (`usbser.sys`).
  2. Builds from source if Cargo + MSVC `link.exe` are present, OR automatically downloads
     the prebuilt static-CRT `openport2.exe` from GitHub Releases (no Visual Studio needed!).
  3. Installs `openport2.exe` to `%LOCALAPPDATA%\openport2\bin` and adds it to your user PATH.
  4. Runs `openport2 doctor --json` — if blocked/legacy Tactrix `openport.sys` (Code 39 / Code 52)
     is detected, automatically elevates and switches the cable onto Microsoft inbox `usbser.sys`
     (pass `-NoDriverSetup` to skip).
  5. Runs `openport2 selftest` (full 7-check offline suite + automatic live read-only hardware check
     whenever a cable is plugged in; pass `-Hardware` to fail if no cable is connected).
#>
[CmdletBinding()]
param(
    [switch]$SetupDriver,
    [switch]$NoDriverSetup,
    [switch]$Hardware,
    [ValidateSet("", "generic", "subaru", "ford")]
    [string]$Ecu = "",
    [switch]$InstallBuildTools,
    [switch]$FromRelease,
    [switch]$SkipInstall
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
$RepoSlug = "inoukt/openport2"

function Invoke-Checked {
    param(
        [Parameter(Mandatory)][string]$FilePath,
        [string[]]$Arguments = @()
    )
    & $FilePath @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "Command failed with exit code ${LASTEXITCODE}: $FilePath $($Arguments -join ' ')"
    }
}

function Get-WindowsOsInfo {
    $cv = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion' -ErrorAction SilentlyContinue
    $build = [int]($cv.CurrentBuildNumber)
    $dv = if ($cv.DisplayVersion) { $cv.DisplayVersion } else { $cv.ReleaseId }
    $family = if ($build -ge 22000) { "Windows 11" } elseif ($build -ge 10240) { "Windows 10" } else { "WindowsLegacy" }
    return [PSCustomObject]@{
        Family = $family
        Build  = $build
        Label  = "$family $dv (build $build)"
    }
}

function Test-MsvcLinker {
    if (Get-Command link.exe -ErrorAction SilentlyContinue) { return $true }
    $vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
    if (Test-Path $vswhere) {
        $found = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath 2>$null
        if ($found) { return $true }
    }
    return $false
}

function Download-ReleaseBinary {
    param([string]$DestExe)
    Write-Host "Fetching latest prebuilt Windows 10/11 binary from https://github.com/$RepoSlug/releases ..." -ForegroundColor Cyan
    $apiUrl = "https://api.github.com/repos/$RepoSlug/releases/latest"
    $release = Invoke-RestMethod -Uri $apiUrl -Headers @{ "User-Agent" = "openport2-setup" }
    $asset = $release.assets | Where-Object { $_.name -like "*windows*x86_64*.zip" } | Select-Object -First 1
    if (-not $asset) {
        throw "No Windows x86_64 release zip found in release $($release.tag_name)."
    }

    $tmpDir = Join-Path $env:TEMP ("openport2-dl-" + [Guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Force -Path $tmpDir | Out-Null
    try {
        $zipPath = Join-Path $tmpDir $asset.name
        Write-Host "Downloading $($asset.name) ($($release.tag_name))..." -ForegroundColor Cyan
        Invoke-WebRequest -Uri $asset.browser_download_url -OutFile $zipPath -UseBasicParsing
        Expand-Archive -Path $zipPath -DestinationPath $tmpDir -Force
        $downloadedExe = Get-ChildItem -Path $tmpDir -Filter "openport2.exe" -Recurse | Select-Object -First 1
        if (-not $downloadedExe) { throw "openport2.exe not found inside $($asset.name)" }
        New-Item -ItemType Directory -Force -Path (Split-Path -Parent $DestExe) | Out-Null
        Copy-Item -Force $downloadedExe.FullName $DestExe
        Write-Host "Downloaded prebuilt $($release.tag_name) -> $DestExe" -ForegroundColor Green
    } finally {
        Remove-Item -Recurse -Force $tmpDir -ErrorAction SilentlyContinue
    }
}

Push-Location $RepoRoot
try {
    $os = Get-WindowsOsInfo
    Write-Host "==> Detected $($os.Label)" -ForegroundColor Cyan
    $driverMode = if ($os.Family -eq "WindowsLegacy") { "winusb" } else { "usbser" }
    if ($os.Family -eq "WindowsLegacy") {
        Write-Host "    Windows older than 10 detected — will use WinUSB mode instead of inbox usbser.sys." -ForegroundColor Yellow
    } else {
        Write-Host "    $($os.Family) supports Microsoft inbox usbser.sys & winusb.sys (Secure Boot & HVCI stay ON)." -ForegroundColor DarkGray
    }

    $ExePath = Join-Path $RepoRoot "target\release\openport2.exe"
    $hasCargo = [bool](Get-Command cargo -ErrorAction SilentlyContinue)
    $hasMsvc = Test-MsvcLinker

    if (-not $FromRelease -and -not $hasMsvc -and $InstallBuildTools) {
        Write-Host "==> Installing Visual Studio 2022 C++ Build Tools via winget..." -ForegroundColor Yellow
        Invoke-Checked "winget" @(
            "install", "-e", "--id", "Microsoft.VisualStudio.2022.BuildTools",
            "--accept-package-agreements", "--accept-source-agreements",
            "--override", "--quiet --wait --norestart --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
        )
        $hasMsvc = Test-MsvcLinker
    }

    $buildFromSource = (-not $FromRelease) -and $hasCargo -and $hasMsvc
    if ($buildFromSource) {
        Write-Host "`n==> [1/4] Rust + MSVC Build Tools detected — running clippy, tests & release build..." -ForegroundColor Cyan
        Invoke-Checked "cargo" @("clippy", "--workspace", "--all-targets", "--", "-D", "warnings")
        Invoke-Checked "cargo" @("test", "--workspace")
        $env:RUSTFLAGS = "-C target-feature=+crt-static"
        Invoke-Checked "cargo" @("build", "--release", "-p", "openport2-cli")
    } else {
        Write-Host "`n==> [1/4] Using prebuilt portable static-CRT openport2.exe (no MSVC Build Tools required)..." -ForegroundColor Cyan
        Download-ReleaseBinary -DestExe $ExePath
    }

    if (-not $SkipInstall) {
        Write-Host "`n==> [2/4] Installing openport2.exe into user PATH..." -ForegroundColor Cyan
        $InstallDir = Join-Path $env:LOCALAPPDATA "openport2\bin"
        New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
        Copy-Item -Force $ExePath (Join-Path $InstallDir "openport2.exe")
        $UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
        if ($UserPath -notlike "*$InstallDir*") {
            [Environment]::SetEnvironmentVariable("Path", "$InstallDir;$UserPath", "User")
            Write-Host "Added $InstallDir to user PATH (new terminals can run `openport2` globally)." -ForegroundColor Green
        }
        $env:PATH = "$InstallDir;$env:PATH"
        Write-Host "Installed: $(Join-Path $InstallDir 'openport2.exe')" -ForegroundColor Green
    }

    Write-Host "`n==> [3/4] Running driver doctor & automatic $($os.Family) remediation if needed..." -ForegroundColor Cyan
    $docJson = (& $ExePath --json doctor | Out-String) | ConvertFrom-Json
    & $ExePath doctor

    $driverNeedsFix = $false
    $customDriverDetected = $false
    if ($docJson.ok -and $docJson.data.checks) {
        foreach ($chk in $docJson.data.checks) {
            if ($chk.name -eq "win_custom_driver") {
                $customDriverDetected = $true
            }
            if (($chk.name -eq "win_driver_policy" -or $chk.name -eq "win11_driver_policy") -and ($chk.status -eq "error")) {
                $driverNeedsFix = $true
            }
        }
    }

    if ($customDriverDetected -and (-not $SetupDriver)) {
        Write-Host "Custom/third-party OpenPort 2.0 driver detected — leaving it untouched." -ForegroundColor Yellow
        Write-Host "  (To switch to inbox usbser.sys with automatic backup, run: openport2 setup --mode usbser --apply --allow-custom-driver)" -ForegroundColor DarkGray
    } elseif ((-not $NoDriverSetup) -and ($SetupDriver -or $driverNeedsFix)) {
        Write-Host "Detected blocked legacy Tactrix driver (or -SetupDriver set) — backing up & switching to Microsoft inbox $driverMode..." -ForegroundColor Yellow
        Invoke-Checked $ExePath @("setup", "--mode", $driverMode, "--apply")
        Start-Sleep -Seconds 2
        & $ExePath doctor
    }

    Write-Host "`n==> [4/4] Running automated self-test suite..." -ForegroundColor Cyan
    if ($Hardware) {
        Invoke-Checked $ExePath @("selftest", "--offline")
        $hwArgs = @("selftest", "--hardware")
        if ($Ecu -ne "") { $hwArgs += @("--ecu", $Ecu) }
        Invoke-Checked $ExePath $hwArgs
    } else {
        # Auto mode: runs full offline suite AND automatically tests live hardware if a cable is plugged in!
        $autoArgs = @("selftest")
        if ($Ecu -ne "") { $autoArgs += @("--ecu", $Ecu) }
        Invoke-Checked $ExePath $autoArgs
    }

    Write-Host "`nAll automated $($os.Family) setup and test checks PASSED!" -ForegroundColor Green
} finally {
    Pop-Location
}
