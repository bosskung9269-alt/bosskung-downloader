# Builds the BossKung Downloader installer: dist\BossKung-Downloader-Setup.exe
# Needs: Rust (stable-msvc), Visual Studio Build Tools (C++), tauri-cli (cargo install tauri-cli), ffmpeg on PATH.
param([switch]$Dev)   # -Dev: run the app in development mode instead of building the installer

$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
$bin = Join-Path $root 'src-tauri\bin'
New-Item -ItemType Directory -Force $bin | Out-Null

# yt-dlp.exe: official release from github.com/yt-dlp/yt-dlp
$ytdlp = Join-Path $bin 'yt-dlp.exe'
if (-not (Test-Path $ytdlp)) {
    Write-Host 'Downloading yt-dlp.exe (official GitHub release)...'
    Invoke-WebRequest 'https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe' -OutFile $ytdlp
}

# deno.exe: JavaScript runtime yt-dlp needs for YouTube; official release from github.com/denoland/deno
$deno = Join-Path $bin 'deno.exe'
if (-not (Test-Path $deno)) {
    Write-Host 'Downloading deno.exe (official GitHub release)...'
    $base = 'https://github.com/denoland/deno/releases/latest/download/deno-x86_64-pc-windows-msvc.zip'
    $tmp = Join-Path ([IO.Path]::GetTempPath()) 'bk-deno'
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
    New-Item -ItemType Directory $tmp | Out-Null
    Invoke-WebRequest $base -OutFile "$tmp\deno.zip"
    $sumText = [Text.Encoding]::UTF8.GetString((Invoke-WebRequest "$base.sha256sum" -UseBasicParsing).Content)
    $expected = ([regex]::Match($sumText, '[0-9A-Fa-f]{64}')).Value
    if ((Get-FileHash "$tmp\deno.zip" -Algorithm SHA256).Hash -ne $expected) { throw 'deno.zip checksum mismatch' }
    Expand-Archive "$tmp\deno.zip" $tmp
    Copy-Item "$tmp\deno.exe" $deno
    Remove-Item -Recurse -Force $tmp
}

# fpcalc.exe: Chromaprint audio fingerprints ("which song is this?"); official release from github.com/acoustid/chromaprint
# (no checksum file there: the SHA-256 comes from GitHub's release API "digest")
$fpcalc = Join-Path $bin 'fpcalc.exe'
if (-not (Test-Path $fpcalc)) {
    Write-Host 'Downloading fpcalc.exe (official Chromaprint GitHub release)...'
    $rel = Invoke-RestMethod 'https://api.github.com/repos/acoustid/chromaprint/releases/latest' -Headers @{ 'User-Agent' = 'bosskung-build' }
    $asset = $rel.assets | Where-Object { $_.name -like 'chromaprint-fpcalc-*-windows-x86_64.zip' } | Select-Object -First 1
    if (-not $asset) { throw 'no Windows fpcalc in the latest Chromaprint release' }
    $tmp = Join-Path ([IO.Path]::GetTempPath()) 'bk-fpcalc'
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
    New-Item -ItemType Directory $tmp | Out-Null
    Invoke-WebRequest $asset.browser_download_url -OutFile "$tmp\fpcalc.zip"
    $expected = ([regex]::Match([string]$asset.digest, '[0-9A-Fa-f]{64}')).Value
    if (-not $expected -or (Get-FileHash "$tmp\fpcalc.zip" -Algorithm SHA256).Hash -ne $expected) { throw 'fpcalc.zip checksum mismatch' }
    Expand-Archive "$tmp\fpcalc.zip" $tmp
    Copy-Item (Get-ChildItem $tmp -Recurse -Filter fpcalc.exe | Select-Object -First 1).FullName $fpcalc
    Remove-Item -Recurse -Force $tmp
}

# ffmpeg.exe / ffprobe.exe: copied from the ffmpeg on PATH
foreach ($name in 'ffmpeg', 'ffprobe') {
    $dest = Join-Path $bin "$name.exe"
    if (-not (Test-Path $dest)) {
        $src = (Get-Command $name -ErrorAction SilentlyContinue).Source
        if (-not $src) { throw "$name not found on PATH - install ffmpeg or copy $name.exe into $bin" }
        Copy-Item $src $dest
        Write-Host "Copied $src"
    }
}

# cargo writes progress to stderr; in Windows PowerShell that must not count as an error - exit codes are checked instead
$ErrorActionPreference = 'Continue'
function Invoke-Step($dir, [scriptblock]$cmd, $what) {
    Push-Location (Join-Path $root $dir)
    try {
        & $cmd
        if ($LASTEXITCODE -ne 0) { throw "$what failed" }
    } finally {
        Pop-Location
    }
}

if (-not (Test-Path (Join-Path $root 'src-tauri\icons\icon.ico'))) {
    Invoke-Step 'src-tauri' { cargo tauri icon ..\assets\icon.svg } 'icon generation'
}
if ($Dev) {
    Invoke-Step 'src-tauri' { cargo tauri dev } 'dev run'
    return
}

# 1. the app itself, 2. the custom installer, 3. the packer that joins them
Invoke-Step 'src-tauri' { cargo tauri build --no-bundle } 'app build'
Invoke-Step 'installer' { cargo tauri build --no-bundle } 'installer build'
Invoke-Step 'packer' { cargo build --release } 'packer build'

# files the installer puts on the user's computer
$stage = Join-Path $root 'dist\stage'
Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force (Join-Path $stage 'bin') | Out-Null
Copy-Item (Join-Path $root 'src-tauri\target\release\bosskung-downloader.exe') $stage
Copy-Item (Join-Path $bin '*.exe') (Join-Path $stage 'bin')
Copy-Item (Join-Path $root 'THIRD-PARTY-NOTICES.txt') $stage

$out = Join-Path $root 'dist\BossKung-Downloader-Setup.exe'
$files = @('bosskung-downloader.exe', 'THIRD-PARTY-NOTICES.txt') +(Get-ChildItem (Join-Path $stage 'bin') -File | ForEach-Object { "bin\$($_.Name)" })
& (Join-Path $root 'packer\target\release\bk-packer.exe') (Join-Path $root 'installer\target\release\bosskung-setup.exe') $out $stage @files
if ($LASTEXITCODE -ne 0) { throw 'packing failed' }
Remove-Item -Recurse -Force $stage

Write-Host "`nInstaller ready: $out ($([math]::Round((Get-Item $out).Length / 1MB, 1)) MB)"
