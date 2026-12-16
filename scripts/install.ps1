# Pasang leguscode di Windows lewat npm.
#
#   irm https://raw.githubusercontent.com/rajadosa666/Leguscode/main/scripts/install.ps1 | iex
#
# Skrip ini tidak mengunduh biner sendiri: paket npm sudah membawa legus.exe
# dengan static CRT, jadi tidak perlu VCRUNTIME140 dan jalan di Windows 10/11.

$ErrorActionPreference = "Stop"

if (-not (Get-Command node -ErrorAction SilentlyContinue)) {
    Write-Error "Node.js 18+ diperlukan. Pasang dari https://nodejs.org lalu ulangi."
    exit 1
}

$version = (node --version).TrimStart("v").Split(".")[0]
if ([int]$version -lt 18) {
    Write-Error "Node.js $((node --version)) terlalu lama; butuh 18 atau lebih baru."
    exit 1
}

Write-Host "Memasang leguscode..."
npm install -g leguscode
if ($LASTEXITCODE -ne 0) {
    Write-Error "npm install gagal (kode $LASTEXITCODE)."
    exit 1
}

Write-Host "Memeriksa..."
legus --version
Write-Host "Selesai. Jalankan 'legus' untuk membuka TUI."
