#Requires -Version 7.0
<#
.SYNOPSIS
Checks formatting, runs every test and lints the workspace on Windows x64.

.DESCRIPTION
The first run builds SDL from source (debug profile), which takes a while.
The screenshot test runs with SDL's dummy drivers. With -Offline the crates
must already be cached.

.EXAMPLE
./scripts/test-windows.ps1
#>
[CmdletBinding()]
param(
    [switch] $Offline
)

. (Join-Path $PSScriptRoot 'common-windows.ps1')
$options = @('--locked')
if ($Offline) {
    $options += '--offline'
}

Push-Location -LiteralPath $Pc88Root
try {
    $layout = Get-Pc88Layout
    $debug = Join-Path $layout.TargetDirectory 'debug'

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
