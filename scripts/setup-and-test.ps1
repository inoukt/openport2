<#
.SYNOPSIS
  One-command automated setup, build, install, and test for `openport2` on Windows 11.
  Works with Secure Boot and Core Isolation (HVCI) ENABLED — never installs custom `.sys` drivers.

.PARAMETER SetupDriver
  Removes blocked legacy Tactrix `openport.inf` (Code 39) so Windows 11 binds Microsoft inbox `usbser.sys`
  automatically (requests Administrator elevation only if needed).

.PARAMETER Hardware
  Runs live read-only hardware verification (`openport2 selftest --hardware`) after offline tests.

.PARAMETER Ecu
  Optional read-only live ECU probe (`generic`, `subaru`, or `ford`) when `-Hardware` is set.

.PARAMETER SkipInstall
  Skip copying `openport2.exe` into `%LOCALAPPDATA%\openport2\bin` and adding to user PATH.
#>
[CmdletBinding()]
param(
    [switch]$SetupDriver,
    [switch]$Hardware,
    [ValidateSet("", "generic", "subaru", "ford")]
    [string]$Ecu = "",
    [switch]$SkipInstall
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $RepoRoot

try {
    Write-Host "==> [1/5] Checking Rust toolchain..." -ForegroundColor Cyan
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        Write-Host "Rust (cargo) not found. Attempting automated install via winget..." -ForegroundColor Yellow
        if (Get-Command winget -ErrorAction SilentlyContinue) {
            winget install -e --id Rustlang.Rustup --accept-package-agreements --accept-source-agreements
            $env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
        } else {
            throw "Rust/cargo is required. Install from https://rustup.rs and re-run this script."
        }
    }
    rustc --version
    cargo --version

    Write-Host "`n==> [2/5] Running clippy and full workspace test suite..." -ForegroundColor Cyan
    cargo clippy --workspace --all-targets -- -D warnings
    cargo test --workspace

    Write-Host "`n==> [3/5] Building portable static-CRT Windows 11 release binary..." -ForegroundColor Cyan
    $env:RUSTFLAGS = "-C target-feature=+crt-static"
    cargo build --release -p openport2-cli
    $ExePath = Join-Path $RepoRoot "target\release\openport2.exe"

    if (-not $SkipInstall) {
        $InstallDir = Join-Path $env:LOCALAPPDATA "openport2\bin"
        New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
        Copy-Item -Force $ExePath (Join-Path $InstallDir "openport2.exe")
        $UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
        if ($UserPath -notlike "*$InstallDir*") {
            [Environment]::SetEnvironmentVariable("Path", "$InstallDir;$UserPath", "User")
            Write-Host "Added $InstallDir to user PATH (open a new terminal to use `openport2` globally)." -ForegroundColor Green
        }
        $env:PATH = "$InstallDir;$env:PATH"
        Write-Host "Installed: $(Join-Path $InstallDir 'openport2.exe')" -ForegroundColor Green
    }

    Write-Host "`n==> [4/5] Running Windows 11 driver doctor & optional automated setup..." -ForegroundColor Cyan
    & $ExePath doctor
    if ($SetupDriver) {
        $isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
        if ($isAdmin) {
            & $ExePath setup --mode usbser --apply
        } else {
            Write-Host "Requesting Administrator elevation for Windows 11 inbox usbser.sys driver setup..." -ForegroundColor Yellow
            Start-Process -FilePath $ExePath -ArgumentList "setup --mode usbser --apply" -Verb RunAs -Wait
        }
        & $ExePath doctor
    }

    Write-Host "`n==> [5/5] Running automated end-to-end self-test..." -ForegroundColor Cyan
    & $ExePath selftest --offline
    if ($Hardware) {
        $hwArgs = @("selftest", "--hardware")
        if ($Ecu -ne "") {
            $hwArgs += @("--ecu", $Ecu)
        }
        & $ExePath @hwArgs
    }

    Write-Host "`nAll automated setup and test checks PASSED!" -ForegroundColor Green
} finally {
    Pop-Location
}
