# Copyright (C) 2026 The soramux Authors
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Windows PowerShell installer for `soramux.exe` + `soramuxd.exe` with SHA-256 verification (ADR 0021).

$ErrorActionPreference = "Stop"

$Repo = if ($env:SORAMUX_GITHUB_REPO) { $env:SORAMUX_GITHUB_REPO } else { "keiko233/soramux" }
$Version = if ($env:SORAMUX_VERSION) { $env:SORAMUX_VERSION } else { "latest" }
$InstallDir = if ($env:SORAMUX_INSTALL_DIR) { $env:SORAMUX_INSTALL_DIR } else { Join-Path $HOME ".soramux\bin" }
$Target = "x86_64-pc-windows-msvc"

if ($Version -eq "latest") {
  $Release = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/latest"
  $Tag = $Release.tag_name
} else {
  $Tag = $Version
}

$Archive = "soramux-$Tag-$Target.zip"
$BaseUrl = "https://github.com/$Repo/releases/download/$Tag"
$TempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("soramux-install-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $TempDir | Out-Null

try {
  $ArchivePath = Join-Path $TempDir $Archive
  $SumsPath = Join-Path $TempDir "SHA256SUMS"
  Invoke-WebRequest -Uri "$BaseUrl/$Archive" -OutFile $ArchivePath
  Invoke-WebRequest -Uri "$BaseUrl/SHA256SUMS" -OutFile $SumsPath

  $SumsLine = Get-Content $SumsPath | Where-Object { $_ -match "\s$([regex]::Escape($Archive))$" } | Select-Object -First 1
  if (-not $SumsLine) {
    throw "Missing SHA-256 entry for $Archive in SHA256SUMS"
  }
  $Expected = ($SumsLine -split "\s+")[0].ToLowerInvariant()
  $Actual = (Get-FileHash -Path $ArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()
  if ($Actual -ne $Expected) {
    throw "SHA-256 verification failed: expected $Expected, got $Actual"
  }

  Expand-Archive -Path $ArchivePath -DestinationPath $TempDir -Force
  New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
  Copy-Item (Join-Path $TempDir "soramux-$Tag-$Target\soramux.exe") (Join-Path $InstallDir "soramux.exe") -Force
  Copy-Item (Join-Path $TempDir "soramux-$Tag-$Target\soramuxd.exe") (Join-Path $InstallDir "soramuxd.exe") -Force
  Write-Host "Installed soramux and soramuxd ($Tag) to $InstallDir"
} finally {
  Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $TempDir
}
