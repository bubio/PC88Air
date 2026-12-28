#Requires -Version 7.0
<#
.SYNOPSIS
Checks formatting, runs every test and lints the workspace on Windows.

.DESCRIPTION
The first run builds SDL from source (debug profile), which takes a while.
The screenshot test runs with SDL's dummy drivers. With -Offline the crates
must already be cached. -Arch x86 builds and runs everything for 32-bit
Windows.

.EXAMPLE
./scripts/test-windows.ps1

.EXAMPLE
./scripts/test-windows.ps1 -Arch x86
#>
[CmdletBinding()]
param(
    [ValidateSet('x64', 'x86')] [string] $Arch = 'x64',
    [switch] $Offline
)

. (Join-Path $PSScriptRoot 'common-windows.ps1') -Arch $Arch
$options = @('--locked', '--target', $Pc88Target)
if ($Offline) {
    $options += '--offline'
}

Push-Location -LiteralPath $Pc88Root
try {
    $layout = Get-Pc88Layout
    $debug = Join-Path $layout.TargetDirectory "$Pc88Target/debug"

    Invoke-Native 'cargo fmt' { cargo fmt --all --check }
    Invoke-Native 'The debug build' { cargo build @options --workspace }
    Invoke-Native 'The tests' { cargo test @options --workspace }
    $env:SDL_VIDEO_DRIVER = 'dummy'
    $env:SDL_AUDIO_DRIVER = 'dummy'
    try {
        Invoke-Native 'The screenshot test' { cargo test @options -p pc88air --test screenshot '--' --ignored }
        Invoke-Native 'The SDL smoke test' { & (Join-Path $debug 'pc88air.exe') --sdl-smoke-test }
    } finally {
        Remove-Item Env:SDL_VIDEO_DRIVER, Env:SDL_AUDIO_DRIVER
    }
    Invoke-Native 'clippy' { cargo clippy @options --workspace --all-targets '--' -D warnings }
} finally {
    Pop-Location
}
