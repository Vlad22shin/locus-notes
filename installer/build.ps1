param(
    [string]$MakeNsis = "makensis.exe"
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$target = "x86_64-pc-windows-msvc"

Push-Location $root
try {
    cargo build --locked --release --target $target
    if ($LASTEXITCODE -ne 0) { throw "Cargo build failed ($LASTEXITCODE)." }

    $dist = Join-Path $root "dist"
    New-Item -ItemType Directory -Force $dist | Out-Null
    $binary = Join-Path $root "target/$target/release/locus-notes.exe"
    $setup = Join-Path $dist "LocusNotes-Setup-1.0.0-x64.exe"
    & $MakeNsis "/DAPP_EXE=$binary" "/DSETUP_OUT=$setup" (Join-Path $PSScriptRoot "LocusNotes.nsi")
    if ($LASTEXITCODE -ne 0) { throw "Installer build failed ($LASTEXITCODE)." }
}
finally {
    Pop-Location
}
