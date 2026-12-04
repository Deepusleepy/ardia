$ErrorActionPreference = "Stop"
$repository = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$versionFile = Join-Path $repository "version.env"
$found = Select-String -LiteralPath $versionFile -Pattern '^ARDIA_VERSION=(.+)$' | Select-Object -First 1
if (-not $found) { throw "no ARDIA_VERSION in $versionFile" }
$found.Matches[0].Groups[1].Value.Trim()
