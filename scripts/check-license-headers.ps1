<#
.SYNOPSIS
    Assert that every crates/**/*.rs file starts with the canonical
    NeoMidra GPL header (first 17 lines, holder drappula).

.DESCRIPTION
    Exits 0 when all files match, 1 and lists offenders otherwise.
    Wired into `just check` and CI.
#>
$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent $PSScriptRoot
$cratesDir = Join-Path $repoRoot 'crates'

$canonical = @(
    '// NeoMidra - Steam game setup and manifest tool'
    '// Copyright (c) 2025-2026 drappula (https://github.com/drappula)'
    '//'
    '// This file is part of NeoMidra.'
    '//'
    '// NeoMidra is free software: you can redistribute it and/or modify'
    '// it under the terms of the GNU General Public License as published by'
    '// the Free Software Foundation, either version 3 of the License, or'
    '// (at your option) any later version.'
    '//'
    '// NeoMidra is distributed in the hope that it will be useful,'
    '// but WITHOUT ANY WARRANTY; without even the implied warranty of'
    '// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the'
    '// GNU General Public License for more details.'
    '//'
    '// You should have received a copy of the GNU General Public License'
    '// along with NeoMidra.  If not, see <https://www.gnu.org/licenses/>.'
)
$canonicalText = $canonical -join "`n"

$files = @(Get-ChildItem -Path $cratesDir -Recurse -Filter '*.rs' -File)
if ($files.Count -eq 0) {
    Write-Host "No .rs files found under $cratesDir"
    exit 1
}

$failures = @()
foreach ($file in $files) {
    $lines = @(Get-Content -Path $file.FullName -Encoding UTF8 -TotalCount 17)
    $header = $lines -join "`n"
    if ($header -cne $canonicalText) {
        $relative = $file.FullName.Substring($repoRoot.Length + 1)
        $failures += $relative
    }
}

if ($failures.Count -gt 0) {
    Write-Host "License header check FAILED for $($failures.Count) file(s):"
    foreach ($failure in $failures) {
        Write-Host "  $failure"
    }
    exit 1
}

Write-Host "License headers OK ($($files.Count) files)."
exit 0
