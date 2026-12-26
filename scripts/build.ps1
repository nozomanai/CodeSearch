# Build a stable executable path for MCP clients, independent of cargo clean.
[CmdletBinding()]
param([switch]$Offline)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$project = Split-Path -Parent $PSScriptRoot
$target = Join-Path $project 'target'
$bin = Join-Path $project 'bin'
$manifest = Join-Path $project 'Cargo.toml'
$options = @('build', '--release', '--locked', '--bin', 'codesearch',
             '--manifest-path', $manifest, '--target-dir', $target)
if ($Offline) { $options += '--offline' }
& cargo @options
if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }

$null = New-Item -ItemType Directory -Path $bin -Force
$executable = Join-Path $bin 'codesearch.exe'
Copy-Item -LiteralPath (Join-Path $target 'release\codesearch.exe') -Destination $executable -Force
Write-Output $executable
