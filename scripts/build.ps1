# The panel and command-line client are independent, self-contained executables.
[CmdletBinding()]
param([switch]$Offline)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$project = Split-Path -Parent $PSScriptRoot
$target = Join-Path $project 'target'
$bin = Join-Path $project 'bin'
$manifest = Join-Path $project 'Cargo.toml'
$options = @('build', '--release', '--locked', '--workspace', '--bins',
             '--manifest-path', $manifest, '--target-dir', $target)
if ($Offline) { $options += '--offline' }
& cargo @options
if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }

$null = New-Item -ItemType Directory -Path $bin -Force
$executables = [ordered]@{
    'codesearch-panel.exe' = 'CodeSearchPanel.exe'
    'codesearch.exe' = 'codesearch.exe'
}
foreach ($entry in $executables.GetEnumerator()) {
    $executable = Join-Path $bin $entry.Value
    $source = Join-Path (Join-Path $target 'release') $entry.Key
    if (!(Test-Path -LiteralPath $executable) -or
        (Get-FileHash -LiteralPath $source).Hash -ne (Get-FileHash -LiteralPath $executable).Hash) {
        Copy-Item -LiteralPath $source -Destination $executable -Force
    }
    Write-Output $executable
}
