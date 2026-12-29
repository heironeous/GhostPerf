<#
.SYNOPSIS
    Builds the GhostPerf Cargo workspace (single unified GhostPerf.exe binary).

.PARAMETER Debug
    Build in debug mode instead of release.

.PARAMETER Test
    Run the workspace test suite after building.

.PARAMETER Package
    After a release build, also produce dist\GhostPerf-portable-<version>.zip
    (GhostPerf.exe plus a `data` folder — see crates/agent_config/src/lib.rs's
    portable-mode detection) and, if NSIS is installed (`makensis` on PATH or
    in its default install folder), dist\GhostPerf-Setup-<version>.exe
    (installer\ghostperf.nsi).
    Implies a release build; incompatible with -Debug.

.PARAMETER CertPath
    Optional path to a PKCS#12 (.pfx) code-signing certificate. When provided
    (or when -CertThumbprint / env:SIGNTOOL_CERT_SHA1 is set), signs
    GhostPerf.exe and the NSIS installer with signtool.exe (SHA-256 + RFC 3161
    timestamp) before packaging.

.PARAMETER CertPassword
    Optional password for -CertPath (falls back to env:SIGNTOOL_CERT_PASSWORD).

.PARAMETER CertThumbprint
    Optional SHA-1 thumbprint of a code-signing certificate in the Windows
    certificate store (falls back to env:SIGNTOOL_CERT_SHA1).

.PARAMETER TimestampUrl
    RFC 3161 timestamp server URL (default: http://timestamp.digicert.com,
    overridable via env:SIGNTOOL_TIMESTAMP_URL).
#>
param(
    [switch]$Debug,
    [switch]$Test,
    [switch]$Package,
    [string]$CertPath = $env:SIGNTOOL_CERT_PFX,
    [string]$CertPassword = $env:SIGNTOOL_CERT_PASSWORD,
    [string]$CertThumbprint = $env:SIGNTOOL_CERT_SHA1,
    [string]$TimestampUrl = $(if ($env:SIGNTOOL_TIMESTAMP_URL) { $env:SIGNTOOL_TIMESTAMP_URL } else { "http://timestamp.digicert.com" })
)

$ErrorActionPreference = "Stop"

function Find-SignTool {
    $cmd = Get-Command signtool -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Path }
    $kits = "${env:ProgramFiles(x86)}\Windows Kits\10\bin"
    if (Test-Path $kits) {
        return Get-ChildItem -Path $kits -Recurse -Filter "signtool.exe" -ErrorAction SilentlyContinue |
            Where-Object { $_.FullName -match "\\x64\\signtool\.exe$" } |
            Sort-Object FullName -Descending |
            Select-Object -First 1 -ExpandProperty FullName
    }
    return $null
}

function Invoke-CodeSign {
    param([string[]]$Files)
    if (-not $CertPath -and -not $CertThumbprint) { return }
    $signtool = Find-SignTool
    if (-not $signtool) {
        throw "Code signing requested but signtool.exe was not found on PATH or in Windows Kits."
    }
    $args = @("sign", "/fd", "SHA256", "/tr", $TimestampUrl, "/td", "SHA256")
    if ($CertPath) {
        $args += @("/f", $CertPath)
        if ($CertPassword) { $args += @("/p", $CertPassword) }
    } else {
        $args += @("/sha1", $CertThumbprint)
    }
    Write-Host "Signing $($Files.Count) file(s) with signtool..." -ForegroundColor Cyan
    & $signtool @args @Files
    if ($LASTEXITCODE -ne 0) { throw "signtool failed with exit code $LASTEXITCODE" }
}

$repoRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
Push-Location $repoRoot

try {
    if ($Package -and $Debug) {
        throw "-Package produces a release build; don't combine it with -Debug."
    }

    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        throw "cargo not found on PATH. Install the Rust toolchain from https://rustup.rs first."
    }

    # Wrap in @() so a single-element result stays an array; otherwise splatting a
    # bare string passes it to cargo character by character.
    $profileArgs = @(if (-not $Debug) { "--release" })
    $profileName = if ($Debug) { "debug" } else { "release" }

    Write-Host "Building workspace ($profileName)..." -ForegroundColor Cyan
    & cargo build --workspace @profileArgs
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE" }

    if ($Test) {
        Write-Host "Running tests..." -ForegroundColor Cyan
        & cargo test --workspace @profileArgs
        if ($LASTEXITCODE -ne 0) { throw "cargo test failed with exit code $LASTEXITCODE" }
    }

    $outDir = Join-Path $repoRoot "target\$profileName"
    $exePath = Join-Path $outDir "GhostPerf.exe"
    Write-Host ""
    Write-Host "Build succeeded. Binary in $outDir" -ForegroundColor Green
    if (Test-Path $exePath) {
        Write-Host "  $exePath"
    }

    if ($Package) {
        $distDir = Join-Path $repoRoot "dist"
        New-Item -ItemType Directory -Force -Path $distDir | Out-Null

        # Workspace.package.version in Cargo.toml, e.g. `version = "1.0.0"`
        # under `[workspace.package]`. All workspace crates inherit it
        # (`version.workspace = true`), so there's one number for the product.
        $versionLine = Select-String -Path (Join-Path $repoRoot "Cargo.toml") -Pattern '^\s*version\s*=\s*"([^"]+)"' | Select-Object -First 1
        $version = if ($versionLine) { $versionLine.Matches[0].Groups[1].Value } else { "0.0.0" }

        Write-Host ""
        Write-Host "Packaging v$version..." -ForegroundColor Cyan

        # Sign GhostPerf.exe before packaging so both the portable zip and the
        # NSIS installer contain a signed binary.
        if ($CertPath -or $CertThumbprint) {
            Invoke-CodeSign -Files @($exePath)
        } else {
            Write-Host "  (no signing certificate configured; binary will be unsigned)" -ForegroundColor DarkGray
        }

        # Portable zip: GhostPerf.exe plus a `data` folder, which is the marker
        # crates/agent_config/src/lib.rs's data_dir() checks for — its presence
        # next to the exe is what makes this copy portable with no separate flag
        # or rebuild.
        $portableStage = Join-Path $distDir "portable-stage"
        if (Test-Path $portableStage) { Remove-Item -Recurse -Force $portableStage }
        New-Item -ItemType Directory -Force -Path (Join-Path $portableStage "data") | Out-Null
        # A placeholder file, not a truly empty folder: Compress-Archive
        # doesn't reliably zip empty directories, and the `data` folder is the
        # portable-mode marker data_dir() looks for — losing it on extraction
        # would silently fall back to installed mode (%APPDATA%) instead.
        Set-Content -Path (Join-Path $portableStage "data\README.txt") `
            -Value "GhostPerf stores its config, database, and logs in this folder when it's present (portable mode). Delete this whole 'data' folder to use %APPDATA% instead."
        Copy-Item $exePath (Join-Path $portableStage "GhostPerf.exe")
        $portableZip = Join-Path $distDir "GhostPerf-portable-$version.zip"
        if (Test-Path $portableZip) { Remove-Item $portableZip }
        Compress-Archive -Path (Join-Path $portableStage "*") -DestinationPath $portableZip
        Remove-Item -Recurse -Force $portableStage
        Write-Host "  $portableZip" -ForegroundColor Green

        # Installer: skipped (with a warning, not a failure — it's an optional
        # extra, not a build requirement) if NSIS isn't installed.
        # NSIS's own installer (and `winget install NSIS.NSIS`) doesn't add
        # itself to PATH, so also check its default install folders.
        $makensis = (Get-Command makensis -ErrorAction SilentlyContinue).Path
        if (-not $makensis) {
            $makensis = @("${env:ProgramFiles(x86)}\NSIS\makensis.exe", "$env:ProgramFiles\NSIS\makensis.exe") |
                Where-Object { Test-Path $_ } | Select-Object -First 1
        }
        if ($makensis) {
            $nsiPath = Join-Path $repoRoot "installer\ghostperf.nsi"
            # The .nsi is UTF-8; without this makensis reads it in the ANSI
            # code page and mangles any non-ASCII string.
            & $makensis /INPUTCHARSET UTF8 "/DPRODUCT_VERSION=$version" $nsiPath
            if ($LASTEXITCODE -ne 0) { throw "makensis failed with exit code $LASTEXITCODE" }
            $installerExe = Join-Path $distDir "GhostPerf-Setup-$version.exe"
            if ($CertPath -or $CertThumbprint) {
                Invoke-CodeSign -Files @($installerExe)
            }
            Write-Host "  $installerExe" -ForegroundColor Green
        }
        else {
            Write-Warning "makensis not found on PATH or in the default NSIS install folder; skipping the installer. Install NSIS (https://nsis.sourceforge.io/) to produce dist\GhostPerf-Setup-$version.exe too."
        }
    }
}
finally {
    Pop-Location
}
