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
if (!(Get-Command cargo.exe -ErrorAction SilentlyContinue)) {
    throw 'Cargo was not found on PATH. Install Rust 1.91+ and the MSVC build tools.'
}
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
        try {
            Copy-Item -LiteralPath $source -Destination $executable -Force
        } catch [System.IO.IOException] {
            # Windows allows renaming a running EXE but blocks overwriting it.
            if (($_.Exception.HResult -band 0xffff) -ne 32) { throw }
            $backup = "$executable.$(Get-Date -Format 'yyyyMMdd-HHmmss-fff').bak"
            $staged = "$backup.new"
            [System.IO.File]::Copy($source, $staged)
            try {
                [System.IO.File]::Move($executable, $backup)
                try {
                    [System.IO.File]::Move($staged, $executable)
                } catch {
                    [System.IO.File]::Move($backup, $executable)
                    throw
                }
            } finally {
                if (Test-Path -LiteralPath $staged) { Remove-Item -LiteralPath $staged }
            }
            Write-Warning "A running process is using the old build. Restart it to update. Backup: $backup"
        }
    }
    Write-Output $executable
}
