# Builds Lifeboat on Windows and wraps it in a setup program:
#   target\Lifeboat-Setup-<version>.exe
#
# Needs Rust (https://rustup.rs) and NSIS (https://nsis.sourceforge.io), with makensis
# on PATH. Put Inter-Regular.otf, Inter-SemiBold.otf and InterDisplay-SemiBold.otf
# (https://rsms.me/inter) in dist\windows\fonts to ship Lifeboat's own font; without
# them Lifeboat uses Segoe UI.
$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..\..')

$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.*)"').Matches[0].Groups[1].Value
# Rust keeps source paths for error messages; give them neutral names so the program
# does not carry the builder's user name.
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { "$env:USERPROFILE\.cargo" }
$env:RUSTFLAGS = "$env:RUSTFLAGS --remap-path-prefix=$cargoHome=C:\cargo --remap-path-prefix=$(rustc --print sysroot)=C:\rust --remap-path-prefix=$PWD=C:\lifeboat --remap-path-prefix=$env:USERPROFILE=C:\home"
cargo build --release -p lifeboat
if ($LASTEXITCODE) { exit $LASTEXITCODE }

$stage = 'target\windows-stage'
Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
New-Item -ItemType Directory "$stage\fonts" | Out-Null
Copy-Item target\release\lifeboat.exe "$stage\Lifeboat.exe"
Get-Content LICENSE | Set-Content "$stage\LICENSE.txt"   # rewrites the lines with CRLF
Copy-Item dist\icons\lifeboat.ico $stage
if (Test-Path dist\windows\fonts) { Copy-Item dist\windows\fonts\* "$stage\fonts\" }

makensis -V2 "-DVERSION=$version" "-DSTAGE=$((Resolve-Path $stage).Path)" "-DOUT=$PWD\target\Lifeboat-Setup-$version.exe" dist\windows\lifeboat.nsi
if ($LASTEXITCODE) { exit $LASTEXITCODE }
Write-Host "built target\Lifeboat-Setup-$version.exe"
