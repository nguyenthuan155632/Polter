# Fetches the official libopus release that build.rs compiles on Windows, checks it against
# the SHA-256 that Xiph publishes and against the value pinned in build.rs, and leaves it at
# third_party/opus-1.6.1.tar.gz. Run once before the first Windows build:
#   powershell -ExecutionPolicy Bypass -File crates/win-media/scripts/fetch-opus.ps1
$ErrorActionPreference = 'Stop'
$version = '1.6.1'
$pinned = '6ffcb593207be92584df15b32466ed64bbec99109f007c82205f0194572411a1'
$name = "opus-$version.tar.gz"
$base = 'https://downloads.xiph.org/releases/opus'
$dir = Join-Path (Split-Path -Parent $PSScriptRoot) 'third_party'
$dest = Join-Path $dir $name
$part = "$dest.part"

$sums = (Invoke-WebRequest -UseBasicParsing "$base/SHA256SUMS.txt").Content
$line = ($sums -split "`n") | Where-Object { $_ -match "\s$([regex]::Escape($name))\s*$" } | Select-Object -First 1
if (-not $line) { throw "SHA256SUMS.txt does not list $name" }
$published = ($line -split '\s+')[0].ToLower()
if ($published -ne $pinned) { throw "Xiph publishes $published for $name, build.rs pins $pinned" }

Invoke-WebRequest -UseBasicParsing "$base/$name" -OutFile $part
$actual = (Get-FileHash -Algorithm SHA256 $part).Hash.ToLower()
if ($actual -ne $pinned) { Remove-Item $part; throw "$name has SHA-256 $actual, expected $pinned" }
Move-Item -Force $part $dest
Write-Output "verified $dest"
