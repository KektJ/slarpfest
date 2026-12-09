# Builds a slarpfest release: larp.exe (portable x86-64-v3, its window and log naming the
# version), the replacement shaders, and in dist\ the FULL zip (the whole folder), the UPDATE
# zip (bin\ only), the source at HEAD and SHA256SUMS.txt. No runtime DLLs are packed: users
# fetch them with setup-runtime.cmd (bin\get-runtime.ps1).
# Usage: scripts\package-release.ps1 -Version 1.0.0 [-SkipBuild] [-AllowDirty]
param(
    [Parameter(Mandatory)][ValidatePattern('^\d+\.\d+\.\d+([-.][0-9A-Za-z.]+)?$')][string]$Version,
    [switch]$SkipBuild,
    # Package a working tree with uncommitted changes (the source zip is still HEAD's).
    [switch]$AllowDirty
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$name = "slarpfest-v$Version"
$dist = Join-Path $repo 'dist'
$stage = Join-Path $dist $name
$targetDir = Join-Path $repo 'target-portable'

Push-Location $repo
try {
    $dirty = git status --porcelain
    if ($dirty -and -not $AllowDirty) { throw "The working tree has uncommitted changes; commit them first (or pass -AllowDirty)." }
    $commit = (git rev-parse --short HEAD).Trim()

    if (-not $SkipBuild) {
        $env:RUSTFLAGS = '-C target-cpu=x86-64-v3'
        $env:LARP_BUILD = "v$Version"
        $env:CARGO_TARGET_DIR = $targetDir
        try {
            cargo build --release -p larp
            if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }
        } finally {
            Remove-Item Env:RUSTFLAGS, Env:LARP_BUILD, Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue
        }
    }
    $exe = Join-Path $targetDir 'release\larp.exe'
    if (-not (Test-Path -LiteralPath $exe)) { throw "No build at $exe (run without -SkipBuild)" }
    # The shaders are compiled by the build into the repository's own target\ (apps/larp/build.rs).
    $shaderOut = Join-Path $repo 'target\shader-replace'
    $sources = Join-Path $repo 'shaders\replace'

    if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
    $bin = Join-Path $stage 'bin'
    New-Item -ItemType Directory -Force $bin | Out-Null

    # Root: launchers, options, documents, licences.
    foreach ($f in 'play-1080p.cmd', 'play-1440p.cmd', 'play-4k.cmd', 'play-ultrawide.cmd', 'play-series-s.cmd',
            'play-hybrid-ultra.cmd', 'play-i9-ryzen.cmd', 'setup-runtime.cmd', 'fix-nvidia-crash.cmd', 'options.ini') {
        Copy-Item -LiteralPath (Join-Path $repo "scripts\$f") -Destination $stage
    }
    foreach ($f in 'README.md', 'CREDITS.md', 'LICENSE', 'LICENSE-AGPL-3.0') {
        Copy-Item -LiteralPath (Join-Path $repo $f) -Destination $stage
    }
    # bin\: the program, its launcher and runtime fetcher.
    Copy-Item -LiteralPath $exe -Destination $bin
    Copy-Item -LiteralPath (Join-Path $repo 'scripts\launch-slarpfest.ps1') -Destination $bin
    Copy-Item -LiteralPath (Join-Path $repo 'scripts\get-runtime.ps1') -Destination $bin

    # bin\shader-replace\: each source's compiled program (and its variant folders), with the
    # .views / .interface files beside the sources. Only programs whose source is in the
    # repository now are taken, so nothing stale in target\ ships.
    $wanted = @{}
    Get-ChildItem -LiteralPath $sources -Filter '*.hlsl' | ForEach-Object { $wanted[$_.BaseName] = $true }
    $shaders = Join-Path $bin 'shader-replace'
    $count = 0
    Get-ChildItem -LiteralPath $shaderOut -Recurse -File -Filter '*.dxil' | ForEach-Object {
        if (-not $wanted.ContainsKey($_.BaseName)) { return }
        $rel = $_.DirectoryName.Substring($shaderOut.Length).TrimStart('\')
        $to = if ($rel) { Join-Path $shaders $rel } else { $shaders }
        New-Item -ItemType Directory -Force $to | Out-Null
        Copy-Item -LiteralPath $_.FullName -Destination $to
        $count++
    }
    $missing = @($wanted.Keys | Where-Object { -not (Test-Path -LiteralPath (Join-Path $shaders "$_.dxil")) })
    if ($missing) { throw "No compiled program for: $($missing -join ', ')" }
    Get-ChildItem -LiteralPath $sources -File | Where-Object { $_.Extension -in '.views', '.interface' } |
        ForEach-Object { Copy-Item -LiteralPath $_.FullName -Destination $shaders }
    Write-Host "shaders: $($wanted.Count) programs, $count compiled files (with variants)"

    # Zips and sums.
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $full = Join-Path $dist "$name-win64.zip"
    $update = Join-Path $dist "$name-win64-UPDATE.zip"
    $src = Join-Path $dist "$name-source.zip"
    foreach ($z in $full, $update, $src) { if (Test-Path -LiteralPath $z) { Remove-Item -LiteralPath $z -Force } }
    [IO.Compression.ZipFile]::CreateFromDirectory($stage, $full, [IO.Compression.CompressionLevel]::Optimal, $true)
    $updStage = Join-Path $dist "$name-update"
    if (Test-Path -LiteralPath $updStage) { Remove-Item -LiteralPath $updStage -Recurse -Force }
    New-Item -ItemType Directory -Force $updStage | Out-Null
    Copy-Item -LiteralPath $bin -Destination $updStage -Recurse
    [IO.Compression.ZipFile]::CreateFromDirectory($updStage, $update, [IO.Compression.CompressionLevel]::Optimal, $false)
    Remove-Item -LiteralPath $updStage -Recurse -Force
    git archive --format=zip --prefix="$name-source/" -o $src HEAD
    if ($LASTEXITCODE -ne 0) { throw 'git archive failed' }

    $sums = foreach ($p in (Join-Path $bin 'larp.exe'), $full, $update, $src) {
        $h = Get-FileHash -LiteralPath $p -Algorithm SHA256
        $label = if ($p -like '*larp.exe') { 'bin/larp.exe' } else { Split-Path -Leaf $p }
        "$($h.Hash.ToLowerInvariant())  $label"
    }
    $sumFile = Join-Path $dist "$name-SHA256SUMS.txt"
    [IO.File]::WriteAllLines($sumFile, [string[]]$sums)
    Write-Host "$name (source $commit$(if ($dirty) { ', working tree NOT clean' })):"
    $sums | ForEach-Object { Write-Host "  $_" }
    Write-Host "in $dist"
} finally {
    Pop-Location
}
