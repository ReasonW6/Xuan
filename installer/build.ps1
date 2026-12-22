# Builds Xuan and its installer: dist\xuan-<version>-setup.exe
param([string]$MakeNsis = 'makensis')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$version = (Select-String "$root\Cargo.toml" -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
cargo build --release --manifest-path "$root\Cargo.toml"
if ($LASTEXITCODE) { throw 'cargo build failed' }
New-Item -ItemType Directory -Force "$root\dist" | Out-Null
$output = "$root\dist\xuan-$version-setup.exe"
& $MakeNsis /V2 /INPUTCHARSET UTF8 "/DVERSION=$version" "/DOUTPUT=$output" "$PSScriptRoot\xuan.nsi"
if ($LASTEXITCODE) { throw 'makensis failed' }
Get-Item $output
