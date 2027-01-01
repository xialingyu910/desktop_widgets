#Requires -Version 5.1
param(
    [string]$OutDir = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$Target = "x86_64-pc-windows-msvc"
$BinaryName = "desktop_widgets.exe"
$RepoRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot "..\..\..")).Path

if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $ResolvedOutDir = Join-Path $RepoRoot "dist\release"
} else {
    $ResolvedOutDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutDir)
}

if ((Test-Path Env:CARGO_TARGET_DIR) -and -not [string]::IsNullOrWhiteSpace($env:CARGO_TARGET_DIR)) {
    $TargetDir = $env:CARGO_TARGET_DIR
    if (-not [System.IO.Path]::IsPathRooted($TargetDir)) {
        $TargetDir = Join-Path $RepoRoot $TargetDir
    }
} else {
    $TargetDir = Join-Path $RepoRoot "target"
}

Push-Location -LiteralPath $RepoRoot
$PrevErrorActionPreference = $ErrorActionPreference
try {
    $ErrorActionPreference = "Continue"
    & cargo build --release --target $Target --package app --bin desktop_widgets
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build failed with exit code $LASTEXITCODE"
    }
} finally {
    $ErrorActionPreference = $PrevErrorActionPreference
    Pop-Location
}

$BuiltExe = Join-Path $TargetDir "$Target\release\$BinaryName"
if (-not (Test-Path -LiteralPath $BuiltExe)) {
    throw "Expected release binary not found at $BuiltExe"
}

New-Item -ItemType Directory -Path $ResolvedOutDir -Force | Out-Null
$DestExe = Join-Path $ResolvedOutDir $BinaryName
Copy-Item -LiteralPath $BuiltExe -Destination $DestExe -Force

$Sha256 = [System.Security.Cryptography.SHA256]::Create()
$Stream = [System.IO.File]::OpenRead($DestExe)
try {
    $HashBytes = $Sha256.ComputeHash($Stream)
    $Hash = ([System.BitConverter]::ToString($HashBytes) -replace "-", "").ToLowerInvariant()
} finally {
    $Stream.Dispose()
    $Sha256.Dispose()
}
$ShaSumsPath = Join-Path $ResolvedOutDir "SHA256SUMS.txt"
$Utf8NoBom = New-Object System.Text.UTF8Encoding($false)
[System.IO.File]::WriteAllText($ShaSumsPath, "$Hash  $BinaryName`n", $Utf8NoBom)

$SizeBytes = (Get-Item -LiteralPath $DestExe).Length
Write-Host "Release artifact: $DestExe ($SizeBytes bytes)"
Write-Host "SHA256SUMS:       $ShaSumsPath"
Write-Host "SHA256:           $Hash  $BinaryName"
