# Used by .github/workflows/install-smoke.yml: install the newest nightly into $Dir and check both binaries.
param([string]$Source, [string]$Dir)
$ErrorActionPreference = 'Stop'

$script = Join-Path $PSScriptRoot '..\install\install.ps1'
if ($Source -eq 'website') {
  $script = Join-Path $env:RUNNER_TEMP 'install.ps1'
  Invoke-WebRequest -UseBasicParsing https://pelagolang.github.io/install.ps1 -OutFile $script
}
& $script -Channel nightly -Dir $Dir -NoPath

$driver = & (Join-Path $Dir 'pelago.exe') --version
$compiler = & (Join-Path $Dir 'pelagoc.exe') --version
Write-Host $driver
Write-Host $compiler
if (-not ($driver -like 'pelago *')) { throw 'bad pelago version line' }
if ($compiler -ne ('pelagoc ' + $driver.Substring(7))) { throw 'pelagoc does not match pelago' }
