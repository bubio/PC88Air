#Requires -Version 7.0
# Shared setup for build-windows.ps1, test-windows.ps1 and package-windows.ps1.
# Dot-source it with the script's -Arch; it is not run on its own.
#
#   x64  build for 64-bit Windows
#   x86  build for 32-bit Windows, on 64-bit Windows, which also runs the result
#
# SDL is built from source and linked statically by Cargo (see Cargo.toml),
# which needs CMake on PATH.

param(
    [ValidateSet('x64', 'x86')] [string] $Arch = 'x64'
)

$ErrorActionPreference = 'Stop'
if (-not $IsWindows) {
    throw 'Run this on Windows (PowerShell 7 and the MSVC Build Tools).'
}
if (-not (Get-Command cmake -ErrorAction SilentlyContinue)) {
    throw 'cmake is required to build SDL. Install it with: winget install Kitware.CMake'
}

$Pc88Target = @{ x64 = 'x86_64-pc-windows-msvc'; x86 = 'i686-pc-windows-msvc' }[$Arch]
$Pc88Root = Split-Path -Parent $PSScriptRoot
$libraries = & rustc --print target-libdir --target $Pc88Target
if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $libraries)) {
    throw "The Rust target is required: rustup target add $Pc88Target"
}
# Pinned with the SHA-256 of its release binary in .github/workflows/windows.yml.
$CargoAboutVersion = '0.9.3'

# Runs a native command and stops the script when it fails.
function Invoke-Native {
    param(
        [Parameter(Mandatory)] [string] $What,
        [Parameter(Mandatory)] [scriptblock] $Command
    )
    & $Command
    if ($LASTEXITCODE -ne 0) {
        throw "$What failed (exit code $LASTEXITCODE)."
    }
}

# SDL's LICENSE.txt in the pinned sdl3-src crate, the SDL that Cargo builds.
function Get-SdlLicense {
    $metadata = (& cargo metadata --locked --format-version 1) -join "`n"
    if ($LASTEXITCODE -ne 0) {
        throw 'cargo metadata failed.'
    }
    $source = ($metadata | ConvertFrom-Json).packages | Where-Object name -eq 'sdl3-src' | Select-Object -First 1
    if (-not $source) {
        throw 'sdl3-src is not in the dependency graph.'
    }
    $license = Join-Path (Split-Path -Parent $source.manifest_path) 'SDL/LICENSE.txt'
    if (-not (Test-Path -LiteralPath $license)) {
        throw "$license was not found."
    }
    $license
}

# Cargo's target directory, the versions that pc88air.exe must carry, and the
# distribution's name and paths:
# dist/pc88air-<version>-windows-<arch>/ and dist/pc88air-<version>-windows-<arch>.zip.
function Get-Pc88Layout {
    # --no-deps reads only the workspace manifests, so it needs no network.
    $metadata = (& cargo metadata --no-deps --format-version 1) -join "`n"
    if ($LASTEXITCODE -ne 0) {
        throw 'cargo metadata failed.'
    }
    $metadata = $metadata | ConvertFrom-Json
    $version = ($metadata.packages | Where-Object name -eq 'pc88air').version
    $name = "pc88air-$version-windows-$Arch"
    $dist = Join-Path $Pc88Root 'dist'
    [pscustomobject]@{
        TargetDirectory = $metadata.target_directory
        ProductVersion = $version
        FileVersion = "$($version -replace '[-+].*').$($metadata.metadata.'build-number')"
        Name = $name
        Folder = Join-Path $dist $name
        Archive = Join-Path $dist "$name.zip"
    }
}

# The files of the distribution, relative to its folder. package-windows.ps1
# and the CI accept exactly these, so no ROM, D88 or stray file slips in.
$Pc88DistributionFiles = @(
    'pc88air.exe',
    'MANUAL.md',
    'MANUAL.ja.md',
    'LICENSE',
    'THIRD-PARTY-LICENSES.txt',
    'licenses/SDL3-LICENSE.txt',
    'licenses/SDL3-version.txt',
    'licenses/Shinonome-LICENSE.txt'
)
