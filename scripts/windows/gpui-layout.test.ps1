$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "gpui-layout.ps1")

$failures = @()

function Check([string]$Name, $Expected, $Actual) {
  if ("$Expected" -eq "$Actual") { Write-Host "pass: $Name" } else { $script:failures += "$Name`: expected '$Expected', got '$Actual'" }
}

function Check-Throws([string]$Name, [string]$Pattern, [scriptblock]$Action) {
  try {
    & $Action
    $script:failures += "$Name`: did not throw"
  } catch {
    if ($_.Exception.Message -match $Pattern) { Write-Host "pass: $Name" } else { $script:failures += "$Name`: threw '$($_.Exception.Message)', expected /$Pattern/" }
  }
}

$scratch = Join-Path ([System.IO.Path]::GetTempPath()) ("ardia-gpui-layout-test-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $scratch | Out-Null
try {
  $good = Join-Path $scratch "good"
  New-Item -ItemType Directory -Force -Path (Join-Path $good "Resources\Extensions\ublock") | Out-Null
  foreach ($name in "Ardia.exe", "ArdiaApp.dll", "chrome.dll", "Ardia.build.json", "ardia-update-verify.exe", "windows-update.pem") {
    [System.IO.File]::WriteAllText((Join-Path $good $name), "stub")
  }
  [System.IO.File]::WriteAllText((Join-Path $good "Resources\Extensions\ublock\manifest.json"), "{}")
  [System.IO.File]::WriteAllText((Join-Path $good "Resources\Extensions\ublock.fingerprint"), "abc`n")

  Check "valid GPUI layout reports no problems" 0 (Get-GpuiLayoutProblems $good).Count

  $manifest = Join-Path $scratch "ardia-gpui-files.txt"
  Write-GpuiManifest $good $manifest
  $entries = @(Get-Content -LiteralPath $manifest | Where-Object { $_ })
  Check "manifest includes ArdiaApp.dll" $true ($entries -contains "ArdiaApp.dll")
  Check "manifest includes bundled uBlock manifest" $true ($entries -contains "Resources\Extensions\ublock\manifest.json")

  [System.IO.File]::WriteAllText((Join-Path $good "Ardia.test-build"), "")
  Check "test-build marker fails shippable layout check" 1 (Get-GpuiLayoutProblems $good).Count
  Check "test-build marker allowed with -AllowTestBuild" 0 (Get-GpuiLayoutProblems $good -AllowTestBuild).Count
  Remove-Item -LiteralPath (Join-Path $good "Ardia.test-build") -Force

  New-Item -ItemType Directory -Force -Path (Join-Path $good "ardia-ui") | Out-Null
  Check "retired ardia-ui folder fails layout check" 1 (Get-GpuiLayoutProblems $good).Count
  Remove-Item -LiteralPath (Join-Path $good "ardia-ui") -Recurse -Force

  [System.IO.File]::WriteAllText((Join-Path $good "hermes.dll"), "stub")
  Check "retired hermes.dll fails layout check" 1 (Get-GpuiLayoutProblems $good).Count
  Remove-Item -LiteralPath (Join-Path $good "hermes.dll") -Force

  New-Item -ItemType Directory -Force -Path (Join-Path $good "fr-FR") | Out-Null
  [System.IO.File]::WriteAllText((Join-Path $good "fr-FR\Microsoft.ui.xaml.dll.mui"), "stub")
  Check "retired wildcard entry fails layout check" 1 (Get-GpuiLayoutProblems $good).Count
  Remove-Item -LiteralPath (Join-Path $good "fr-FR") -Recurse -Force

  [System.IO.File]::WriteAllText((Join-Path $good "ardia-webui-migrate.exe"), "stub")
  [System.IO.File]::WriteAllText((Join-Path $good "Ardia.test-build"), "")
  Check "every problem is counted" 2 (Get-GpuiLayoutProblems $good).Count
  Remove-Item -LiteralPath (Join-Path $good "ardia-webui-migrate.exe") -Force
  Remove-Item -LiteralPath (Join-Path $good "Ardia.test-build") -Force

  Remove-Item -LiteralPath (Join-Path $good "ArdiaApp.dll") -Force
  Check "missing ArdiaApp.dll fails layout check" 1 (Get-GpuiLayoutProblems $good).Count

  $missingExe = Join-Path $scratch "no-exe"
  New-Item -ItemType Directory -Force -Path $missingExe | Out-Null
  Check-Throws "make-installer refuses folder without Ardia.exe" "no Ardia\.exe" {
    & (Join-Path $PSScriptRoot "make-installer.ps1") -Source $missingExe -Out (Join-Path $scratch "out") -Cpu x64
  }
} finally {
  Remove-Item -LiteralPath $scratch -Recurse -Force -ErrorAction SilentlyContinue
}

if ($failures.Count) {
  $failures | ForEach-Object { Write-Host "::error::$_" }
  exit 1
}
Write-Host "GPUI Windows layout checks passed."
