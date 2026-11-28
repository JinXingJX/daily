$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$native = Join-Path $root 'crates/daily-desktop-gpui'
$version = (Get-Content (Join-Path $root 'package.json') -Raw | ConvertFrom-Json).version
$command = Get-Command makensis.exe -ErrorAction SilentlyContinue
$maker = if ($command) { $command.Source } else {
    (Get-Item (Join-Path ${env:ProgramFiles(x86)} 'NSIS/makensis.exe')).FullName
}
$out = Join-Path $root 'release/gpui'
New-Item -ItemType Directory -Path $out -Force | Out-Null
cargo +1.98.1 build --manifest-path "$root/Cargo.toml" --locked --release --target x86_64-pc-windows-msvc -p daily-app-server --features native-plugins
if ($LASTEXITCODE -ne 0) { throw 'Could not build the Daily sidecar' }
cargo +1.98.1 build --manifest-path "$native/Cargo.toml" --locked --release --target x86_64-pc-windows-msvc
if ($LASTEXITCODE -ne 0) { throw 'Could not build the GPUI client' }
& $maker "/DROOT=$root" "/DNATIVE=$native" "/DOUTPUT=$out" "/DVERSION=$version" "$PSScriptRoot/gpui-preview.nsi"
if ($LASTEXITCODE -ne 0) { throw 'Could not build the GPUI installer' }
