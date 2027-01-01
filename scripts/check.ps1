#Requires -Version 5.1
param(
    [switch]$Release
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot "..")).Path

function Invoke-CargoStep {
    param(
        [string]$Label,
        [string[]]$CargoArgs
    )

    Write-Host "==> $Label"
    $prevPreference = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        & cargo @CargoArgs
        if ($LASTEXITCODE -ne 0) {
            throw "$Label failed with exit code $LASTEXITCODE"
        }
    } finally {
        $ErrorActionPreference = $prevPreference
    }
}

Push-Location -LiteralPath $RepoRoot
try {
    Invoke-CargoStep "cargo fmt --all -- --check" @("fmt", "--all", "--", "--check")
    Invoke-CargoStep "cargo clippy --workspace --all-targets -- -D warnings" @("clippy", "--workspace", "--all-targets", "--", "-D", "warnings")
    Invoke-CargoStep "cargo test --workspace" @("test", "--workspace")

    if ($Release) {
        Invoke-CargoStep "cargo build --release --target x86_64-pc-windows-msvc --package app --bin desktop_widgets" @(
            "build", "--release", "--target", "x86_64-pc-windows-msvc", "--package", "app", "--bin", "desktop_widgets"
        )
    }
} finally {
    Pop-Location
}
