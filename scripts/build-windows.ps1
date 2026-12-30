#Requires -Version 7.0
<#
.SYNOPSIS
Builds pc88air.exe for Windows as it is distributed, and checks it.

.DESCRIPTION
Writes dist/pc88air-<version>-windows-<arch>/: pc88air.exe, the manual and the
licenses. This folder is what package-windows.ps1 puts in the ZIP.

SDL 3.4.22 is built from the pinned sdl3-src crate and linked statically, as
is the C runtime, so pc88air.exe needs no DLL beside it. The executable is
optimized with a profile (PGO) from a ROM-less training load. Requires CMake
and cargo-about (see docs/building.md). With -Offline the crates must
already be cached. -Arch x86 builds for 32-bit Windows.

.EXAMPLE
./scripts/build-windows.ps1

.EXAMPLE
./scripts/build-windows.ps1 -Arch x86
#>
[CmdletBinding()]
param(
    [ValidateSet('x64', 'x86')] [string] $Arch = 'x64',
    [switch] $Offline
)

. (Join-Path $PSScriptRoot 'common-windows.ps1') -Arch $Arch
$buildOptions = @('--locked')
if ($Offline) {
    $buildOptions += '--offline'
}
# Rust flags for the shipped build, with any extra flags appended.
function Get-RuntimeConfig([string[]] $Extra = @()) {
    $flags = @('-C', 'target-feature=+crt-static') + $Extra | ForEach-Object { '"' + $_ + '"' }
    "target.$Pc88Target.rustflags=[$($flags -join ',')]"
}

Push-Location -LiteralPath $Pc88Root
try {
    $layout = Get-Pc88Layout
    $about = (& cargo about --version 2>$null) -join ''
    if ($LASTEXITCODE -ne 0 -or $about -ne "cargo-about $CargoAboutVersion") {
        throw "cargo-about $CargoAboutVersion is required (found: $about). Install it with: cargo install cargo-about --version $CargoAboutVersion --locked --features cli"
    }
    $sdlLicense = Get-SdlLicense

    # Profile-guided optimization: an instrumented build of the ROM-less
    # training load (crates/pc88-app/examples/pgo_train.rs) records which
    # branches the emulation takes, and the shipped build is optimized with
    # that profile. Guest output is unchanged; only the machine code differs.
    # llvm-profdata comes with the host's toolchain, not with the target.
    $sysroot = (& rustc --print sysroot) -join ''
    $hostTarget = (& rustc -vV) -match '^host: ' -replace '^host: '
    $profdata = Join-Path $sysroot "lib/rustlib/$hostTarget/bin/llvm-profdata.exe"
    if (-not (Test-Path -LiteralPath $profdata)) {
        throw 'llvm-profdata was not found. Install it with: rustup component add llvm-tools'
    }
    $pgo = Join-Path $layout.TargetDirectory "pgo/$Pc88Target"
    $raw = Join-Path $pgo 'raw'
    if (Test-Path -LiteralPath $raw) {
        Remove-Item -LiteralPath $raw -Recurse
    }
    $merged = Join-Path $pgo 'pc88air.profdata'
    $generate = Get-RuntimeConfig @('-C', "profile-generate=$($raw -replace '\\', '/')")
    Invoke-Native 'The instrumented build of the PGO training load' {
        cargo build @buildOptions --config $generate --release --target $Pc88Target `
            --target-dir (Join-Path $pgo 'build') -p pc88-app --example pgo_train
    }
    Invoke-Native 'The PGO training load' { & (Join-Path $pgo "build/$Pc88Target/release/examples/pgo_train.exe") }
    Invoke-Native 'Merging the PGO profile' { & $profdata merge -o $merged $raw }
    $runtimeConfig = Get-RuntimeConfig @('-C', "profile-use=$($merged -replace '\\', '/')")
    Invoke-Native 'The Windows Release build (check the MSVC toolchain and CMake)' {
        cargo build @buildOptions --config $runtimeConfig --release --target $Pc88Target -p pc88air
    }
    $exe = Join-Path $layout.TargetDirectory "$Pc88Target/release/pc88air.exe"

    # SDL and the C runtime must be linked statically: the distribution ships
    # no DLL.
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio/Installer/vswhere.exe'
    $vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    $vc = Get-ChildItem (Join-Path $vs 'VC/Tools/MSVC') -Directory |
        Sort-Object { [version]$_.Name } -Descending | Select-Object -First 1
    $dumpbin = Join-Path $vc.FullName 'bin/Hostx64/x64/dumpbin.exe'
    $dependents = & $dumpbin /dependents $exe
    if ($LASTEXITCODE -ne 0) {
        throw 'dumpbin could not read pc88air.exe.'
    }
    if ($dependents -match 'VCRUNTIME\d+.*\.dll') {
        throw 'pc88air.exe requires the MSVC runtime; it must be linked statically.'
    }
    if ($dependents -match 'SDL3\.dll') {
        throw 'pc88air.exe requires SDL3.dll; SDL must be linked statically.'
    }

    $info = (Get-Item -LiteralPath $exe).VersionInfo
    if ($info.ProductVersion -ne $layout.ProductVersion -or $info.FileVersion -ne $layout.FileVersion) {
        throw "pc88air.exe has product version '$($info.ProductVersion)' and file version '$($info.FileVersion)', not '$($layout.ProductVersion)' and '$($layout.FileVersion)'."
    }

    # Assemble in a fresh folder and move it into place only when complete.
    $dist = Split-Path -Parent $layout.Folder
    New-Item -ItemType Directory -Path $dist -Force | Out-Null
    foreach ($old in $layout.Folder, $layout.Archive) {
        if (Test-Path -LiteralPath $old) {
            Remove-Item -LiteralPath $old -Recurse -Force
        }
    }
    $stage = Join-Path $dist ".stage.$([Guid]::NewGuid())"
    New-Item -ItemType Directory -Path (Join-Path $stage 'licenses') -Force | Out-Null
    try {
        Copy-Item -LiteralPath $exe -Destination (Join-Path $stage 'pc88air.exe')
        Copy-Item -LiteralPath $sdlLicense -Destination (Join-Path $stage 'licenses/SDL3-LICENSE.txt')
        Copy-Item -LiteralPath 'docs/manual.md' -Destination (Join-Path $stage 'MANUAL.md')
        Copy-Item -LiteralPath 'docs/manual.ja.md' -Destination (Join-Path $stage 'MANUAL.ja.md')
        Copy-Item -LiteralPath 'LICENSE' -Destination $stage
        Copy-Item -LiteralPath 'crates/pc88-machine/assets/Shinonome-LICENSE.txt' -Destination (Join-Path $stage 'licenses')
        # cargo-about lists the crates linked for this target and fails on a
        # license that about.toml does not accept. The text depends on its version.
        Invoke-Native 'cargo-about (check about.toml)' {
            cargo about generate @buildOptions --fail --manifest-path apps/pc88air/Cargo.toml `
                --target $Pc88Target --output-file (Join-Path $stage 'THIRD-PARTY-LICENSES.txt') about.hbs
        }

        # SDL must initialize video; the line it prints names its version.
        $env:SDL_VIDEO_DRIVER = 'dummy'
        try {
            $smoke = (& (Join-Path $stage 'pc88air.exe') --sdl-smoke-test 2>&1) -join "`n"
            if ($LASTEXITCODE -ne 0) {
                throw "The SDL smoke test failed: $smoke"
            }
        } finally {
            Remove-Item Env:SDL_VIDEO_DRIVER
        }
        if ($smoke -notmatch 'PC88Air: SDL (\d+\.\d+\.\d+) \(static\)') {
            throw "Unexpected SDL smoke test output: $smoke"
        }
        Set-Content -LiteralPath (Join-Path $stage 'licenses/SDL3-version.txt') -Value "SDL $($Matches[1])" -Encoding ascii
        foreach ($file in $Pc88DistributionFiles) {
            if (-not (Test-Path -LiteralPath (Join-Path $stage $file) -PathType Leaf)) {
                throw "The distribution lacks $file."
            }
        }

        Move-Item -LiteralPath $stage -Destination $layout.Folder
    } finally {
        if (Test-Path -LiteralPath $stage) {
            Remove-Item -LiteralPath $stage -Recurse -Force
        }
    }
    Get-Item -LiteralPath (Join-Path $layout.Folder 'pc88air.exe')
} finally {
    Pop-Location
}
