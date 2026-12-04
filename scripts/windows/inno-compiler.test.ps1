$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "inno-compiler.ps1")

$failures = @()

function Check([string]$Name, $Expected, $Actual) {
  if ("$Expected" -eq "$Actual") { Write-Host "pass: $Name" } else { $script:failures += "$Name`: expected '$Expected', got '$Actual'" }
}

function New-StubCompiler([string]$folder, [bool]$acceptsX64Compatible) {
  New-Item -ItemType Directory -Force -Path $folder | Out-Null
  $code = if ($acceptsX64Compatible) { 0 } else { 1 }
  if ($IsWindows) {
    $path = Join-Path $folder "ISCC.cmd"
    $body = "@echo off`r`nfindstr /C:`"ArchitecturesAllowed=x64compatible`" `"%~2`" >nul || exit /b 2`r`nfindstr /C:`"Output=no`" `"%~2`" >nul || exit /b 2`r`nexit /b $code`r`n"
    [System.IO.File]::WriteAllText($path, $body)
  } else {
    $path = Join-Path $folder "ISCC.exe"
    $body = "#!/bin/sh`ngrep -q 'ArchitecturesAllowed=x64compatible' `"`$2`" || exit 2`ngrep -q 'Output=no' `"`$2`" || exit 2`nexit $code`n"
    [System.IO.File]::WriteAllText($path, $body)
    & chmod +x $path
  }
  return $path
}

$scratch = Join-Path ([System.IO.Path]::GetTempPath()) ("ardia-inno-test-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $scratch | Out-Null
try {
  $old = New-StubCompiler (Join-Path $scratch "old") $false
  $new = New-StubCompiler (Join-Path $scratch "new") $true
  $versionless = Join-Path $scratch "versionless\ISCC.exe"
  New-Item -ItemType Directory -Force -Path (Split-Path -Parent $versionless) | Out-Null
  [System.IO.File]::WriteAllText($versionless, "no version resource")

  Check "a compiler that refuses x64compatible fails the probe" $false (Test-InnoCompiler $old $scratch)
  Check "a compiler that accepts x64compatible passes the probe" $true (Test-InnoCompiler $new $scratch)
  Check "the probe leaves no script behind" 0 @(Get-ChildItem -LiteralPath $scratch -Filter "compiler-probe-*").Count

  $accepted = @{ $new = $true }
  $supports = { param($candidate) [bool]$accepted[$candidate] }
  Check "a compiler with no version resource is judged by what it compiles, not skipped" $versionless (Find-InnoCompiler @($versionless) { param($candidate) $true })
  Check "the first compiler that accepts x64compatible is chosen" $new (Find-InnoCompiler @((Join-Path $scratch "missing\ISCC.exe"), $old, $new) $supports)
  Check "no compiler is chosen when none accepts x64compatible" "" (Find-InnoCompiler @($old) $supports)
} finally {
  Remove-Item -LiteralPath $scratch -Recurse -Force -ErrorAction SilentlyContinue
}

if ($failures.Count) {
  $failures | ForEach-Object { Write-Host "::error::$_" }
  exit 1
}
Write-Host "Inno Setup compiler checks passed."
