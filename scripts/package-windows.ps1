#Requires -Version 7.0
<#
.SYNOPSIS
Puts the folder from build-windows.ps1 and the bundled games into a ZIP and
checks it.

.DESCRIPTION
Writes dist/pc88air-<version>-windows-<arch>.zip from
dist/pc88air-<version>-windows-<arch>/. Nothing is rebuilt: the ZIP holds
the files that build-windows.ps1 made and checked, and the games in
scripts/games.txt, inside a folder of the same name. The game ZIPs are
downloaded once, kept in target/games and checked against their SHA-256.

.EXAMPLE
./scripts/build-windows.ps1
./scripts/package-windows.ps1

.EXAMPLE
./scripts/build-windows.ps1 -Arch x86
./scripts/package-windows.ps1 -Arch x86
#>
[CmdletBinding()]
param(
    [ValidateSet('x64', 'x86')] [string] $Arch = 'x64'
)

. (Join-Path $PSScriptRoot 'common-windows.ps1') -Arch $Arch

Push-Location -LiteralPath $Pc88Root
try {
    $layout = Get-Pc88Layout
    if (-not (Test-Path -LiteralPath (Join-Path $layout.Folder 'pc88air.exe'))) {
        throw "$($layout.Folder) was not found. Run ./scripts/build-windows.ps1 -Arch $Arch first."
    }
    # Exactly the distribution's files: no ROM, D88 or anything else slips in.
    $present = Get-ChildItem -LiteralPath $layout.Folder -Recurse -File |
        ForEach-Object { [IO.Path]::GetRelativePath($layout.Folder, $_.FullName) -replace '\\', '/' }
    $missing = $Pc88DistributionFiles | Where-Object { $_ -notin $present }
    $unexpected = $present | Where-Object { $_ -notin $Pc88DistributionFiles }
    if ($missing -or $unexpected) {
        throw "The distribution folder has missing ($($missing -join ', ')) or unexpected ($($unexpected -join ', ')) files."
    }

    $cache = Join-Path $layout.TargetDirectory 'games'
    New-Item -ItemType Directory -Path $cache -Force | Out-Null
    $games = foreach ($line in Get-Content -LiteralPath (Join-Path $PSScriptRoot 'games.txt')) {
        if ($line -match '^\s*(#|$)') { continue }
        $game, $expected, $url = $line -split '\s+'
        $file = Join-Path $cache "$expected.zip"
        if (-not (Test-Path -LiteralPath $file)) {
            $part = "$file.part"
            Invoke-WebRequest -Uri $url -OutFile $part -MaximumRetryCount 3 -RetryIntervalSec 2
            $actual = (Get-FileHash -Algorithm SHA256 -LiteralPath $part).Hash
            if ($actual -ne $expected) {
                throw "$url has the SHA-256 $actual, not the one in scripts/games.txt."
            }
            Move-Item -LiteralPath $part -Destination $file
        }
        [pscustomobject]@{ Name = $game; File = $file }
    }

    $temporary = Join-Path (Split-Path -Parent $layout.Archive) ".stage.$([Guid]::NewGuid()).zip"
    try {
        $zip = [IO.Compression.ZipFile]::Open($temporary, [IO.Compression.ZipArchiveMode]::Create)
        try {
            foreach ($name in $Pc88DistributionFiles) {
                [IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
                    $zip, (Join-Path $layout.Folder $name), "$($layout.Name)/$name",
                    [IO.Compression.CompressionLevel]::Optimal
                ) | Out-Null
            }
            foreach ($game in $games) {
                $source = [IO.Compression.ZipFile]::OpenRead($game.File)
                try {
                    # Names ending in / are folders.
                    $files = $source.Entries | Where-Object Name
                    if (-not ($files.Name -like '*.d88')) {
                        throw "$($game.Name) has no D88."
                    }
                    foreach ($entry in $files) {
                        $copy = $zip.CreateEntry(
                            "$($layout.Name)/games/$($game.Name)/$($entry.FullName)",
                            [IO.Compression.CompressionLevel]::Optimal)
                        $copy.LastWriteTime = $entry.LastWriteTime
                        $from = $entry.Open()
                        $to = $copy.Open()
                        try { $from.CopyTo($to) } finally { $to.Dispose(); $from.Dispose() }
                    }
                } finally {
                    $source.Dispose()
                }
            }
        } finally {
            $zip.Dispose()
        }
        [IO.File]::Move($temporary, $layout.Archive, $true)
    } finally {
        if (Test-Path -LiteralPath $temporary) {
            Remove-Item -LiteralPath $temporary
        }
    }
    Get-Item -LiteralPath $layout.Archive
} finally {
    Pop-Location
}
