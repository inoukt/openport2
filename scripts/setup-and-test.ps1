<#
.SYNOPSIS
  One-command automated setup, install, and test for `openport2` on Windows 11.
  Works with Secure Boot and Core Isolation (HVCI) ENABLED — never installs custom `.sys` drivers.

  Smart build behavior:
  - If Visual Studio C++ Build Tools (`link.exe`) are installed, builds & tests from source with Cargo.
  - If `link.exe` is NOT installed, automatically downloads the prebuilt portable `openport2.exe`
    from GitHub Releases (zero Visual Studio / C++ Build Tools required!) unless `-InstallBuildTools` is passed.

.PARAMETER SetupDriver
  Removes blocked legacy Tactrix `openport.inf` (Code 39) so Windows 11 binds Microsoft inbox `usbser.sys`
  automatically (requests Administrator elevation only if needed).

.PARAMETER Hardware
  Runs live read-only hardware verification (`openport2 selftest --hardware`) after offline tests.

.PARAMETER Ecu
  Optional read-only live ECU probe (`generic`, `subaru`, or `ford`) when `-Hardware` is set.

.PARAMETER InstallBuildTools
  Automatically install Visual Studio C++ Build Tools via `winget` if `link.exe` is missing, then build from source.

.PARAMETER FromRelease
  Force downloading the prebuilt static-CRT `openport2.exe` from GitHub Releases even if Cargo/MSVC is installed.

.PARAMETER SkipInstall
  Skip copying `openport2.exe` into `%LOCALAPPDATA%\openport2\bin` and adding to user PATH.
#>
[CmdletBinding()]
param(
    [switch]$SetupDriver,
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

function Test-MsvcLinker {
    if (Get-Command link.exe -ErrorAction SilentlyContinue) {
        return $true
    }
    $vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
    if (Test-Path $vswhere) {
        $found = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath 2>$null
        if ($found) {
            return $true
        }
    }
    return $false
}

function Download-ReleaseBinary {
    param([string]$DestExe)
    Write-Host "Fetching latest prebuilt Windows 11 binary from https://github.com/$RepoSlug/releases ..." -ForegroundColor Cyan
    $apiUrl = "https://api.github.com/repos/$RepoSlug/releases/latest"
    $release = Invoke-RestMethod -Uri $apiUrl -Headers @{ "User-Agent" = "openport2-setup" }
    $asset = $release.assets | Where-Object { $_.name -like "*windows*x86_64*.zip" } | Select-Object -First 1
    if (-not $asset) {
        throw "No Windows x86_64 release zip found in release $($release.tag_name). Re-run with -InstallBuildTools to build from source."
    }

    $tmpDir = Join-Path $env:TEMP ("openport2-dl-" + [Guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Force -Path $tmpDir | Out-Null
    try {
        $zipPath = Join-Path $tmpDir $asset.name
        Write-Host "Downloading $($asset.name) ($($release.tag_name))..." -ForegroundColor Cyan
        Invoke-WebRequest -Uri $asset.browser_download_url -OutFile $zipPath -UseBasicParsing
        Expand-Archive -Path $zipPath -DestinationPath $tmpDir -Force
        $downloadedExe = Get-ChildItem -Path $tmpDir -Filter "openport2.exe" -Recurse | Select-Object -First 1
        if (-not $downloadedExe) {
            throw "openport2.exe not found inside $($asset.name)"
        }
        $destDir = Split-Path -Parent $DestExe
        New-Item -ItemType Directory -Force -Path $destDir | Out-Null
        Copy-Item -Force $downloadedExe.FullName $DestExe
        Write-Host "Downloaded prebuilt $($release.tag_name) -> $DestExe" -ForegroundColor Green
    } finally {
        Remove-Item -Recurse -Force $tmpDir -ErrorAction SilentlyContinue
    }
}

Push-Location $RepoRoot
try {
    $ExePath = Join-Path $RepoRoot "target\release\openport2.exe"
    $hasCargo = [bool](Get-Command cargo -ErrorAction SilentlyContinue)
    $hasMsvc = Test-MsvcLinker

    if (-not $FromRelease -and -not $hasMsvc -and $InstallBuildTools) {
        Write-Host "==> Installing Visual Studio 2022 C++ Build Tools via winget..." -ForegroundColor Yellow
        if (-not (Get-Command winget -ErrorAction SilentlyContinue)) {
            throw "winget not found. Install 'Build Tools for Visual Studio' (Desktop development with C++) manually."
        }
        Invoke-Checked "winget" @(
            "install", "-e", "--id", "Microsoft.VisualStudio.2022.BuildTools",
            "--accept-package-agreements", "--accept-source-agreements",
            "--override", "--quiet --wait --norestart --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
        )
        $hasMsvc = Test-MsvcLinker
    }

    $buildFromSource = (-not $FromRelease) -and $hasCargo -and $hasMsvc

    if ($buildFromSource) {
        Write-Host "==> [1/5] Rust + MSVC Build Tools detected — building & testing from source..." -ForegroundColor Cyan
        rustc --version
        cargo --version

        Write-Host "`n==> [2/5] Running clippy and full workspace test suite..." -ForegroundColor Cyan
        Invoke-Checked "cargo" @("clippy", "--workspace", "--all-targets", "--", "-D", "warnings")
        Invoke-Checked "cargo" @("test", "--workspace")

        Write-Host "`n==> [3/5] Building portable static-CRT Windows 11 release binary..." -ForegroundColor Cyan
        $env:RUSTFLAGS = "-C target-feature=+crt-static"
        Invoke-Checked "cargo" @("build", "--release", "-p", "openport2-cli")
    } else {
        Write-Host "==> [1/3] MSVC linker (`link.exe`) not found (or -FromRelease set)." -ForegroundColor Yellow
        Write-Host "    Skipping local C++ compilation and using prebuilt portable static-CRT openport2.exe!" -ForegroundColor Yellow
        Write-Host "    (Pass -InstallBuildTools if you ever want to compile locally from source.)" -ForegroundColor DarkGray
        Download-ReleaseBinary -DestExe $ExePath
    }

    if (-not (Test-Path $ExePath)) {
        throw "Expected binary not found at $ExePath"
    }

    if (-not $SkipInstall) {
        $InstallDir = Join-Path $env:LOCALAPPDATA "openport2\bin"
        New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
        Copy-Item -Force $ExePath (Join-Path $InstallDir "openport2.exe")
        $UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
        if ($UserPath -notlike "*$InstallDir*") {
            [Environment]::SetEnvironmentVariable("Path", "$InstallDir;$UserPath", "User")
            Write-Host "Added $InstallDir to user PATH (open a new terminal to run `openport2` globally)." -ForegroundColor Green
        }
        $env:PATH = "$InstallDir;$env:PATH"
        Write-Host "Installed: $(Join-Path $InstallDir 'openport2.exe')" -ForegroundColor Green
    }

    Write-Host "`n==> Running Windows 11 driver doctor & optional automated setup..." -ForegroundColor Cyan
    Invoke-Checked $ExePath @("doctor")
    if ($SetupDriver) {
        $isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
        if ($isAdmin) {
            Invoke-Checked $ExePath @("setup", "--mode", "usbser", "--apply")
        } else {
            Write-Host "Requesting Administrator elevation for Windows 11 inbox usbser.sys driver setup..." -ForegroundColor Yellow
            $proc = Start-Process -FilePath $ExePath -ArgumentList "setup --mode usbser --apply" -Verb RunAs -Wait -PassThru
            if ($proc.ExitCode -ne 0) {
                throw "Elevated driver setup exited with code $($proc.ExitCode)"
            }
        }
        Invoke-Checked $ExePath @("doctor")
    }

    Write-Host "`n==> Running automated end-to-end self-test..." -ForegroundColor Cyan
    Invoke-Checked $ExePath @("selftest", "--offline")
    if ($Hardware) {
        $hwArgs = @("selftest", "--hardware")
        if ($Ecu -ne "") {
            $hwArgs += @("--ecu", $Ecu)
        }
        Invoke-Checked $ExePath $hwArgs
    }

    Write-Host "`nAll automated setup and test checks PASSED!" -ForegroundColor Green
} finally {
    Pop-Location
}
