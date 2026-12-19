<#
.SYNOPSIS
    Installs (or removes) the public Edoardo Flore code-signing certificates so
    Windows trusts NexusMuxer binaries signed with the corresponding local certificate.
    By default this installs into CurrentUser stores and requires NO administrator rights.
#>
[CmdletBinding()]
param(
    [switch]$MachineWide,
    [switch]$Uninstall
)

$ErrorActionPreference = "Stop"

$CertDir = if (-not [string]::IsNullOrWhiteSpace($PSScriptRoot)) {
    $PSScriptRoot
} else {
    (Get-Location).Path
}

$RootCer = Join-Path $CertDir "EdoardoFlore-RootCA.cer"
$LeafCer = Join-Path $CertDir "EdoardoFlore-CodeSign.cer"

if (-not (Test-Path $RootCer) -or -not (Test-Path $LeafCer)) {
    throw "Public certificate files not found in $CertDir."
}

$Scope = if ($MachineWide) { "LocalMachine" } else { "CurrentUser" }
$RootStorePath = "Cert:\$Scope\Root"
$PubStorePath = "Cert:\$Scope\TrustedPublisher"

if ($MachineWide) {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw "-MachineWide requires an elevated Administrator PowerShell window. Run without -MachineWide for standard non-admin trust."
    }
}

$RootInfo = New-Object System.Security.Cryptography.X509Certificates.X509Certificate2($RootCer)
$LeafInfo = New-Object System.Security.Cryptography.X509Certificates.X509Certificate2($LeafCer)

if ($Uninstall) {
    Write-Host "==> Removing Edoardo Flore certificates from $Scope stores" -ForegroundColor Cyan
    Get-ChildItem -Path $RootStorePath | Where-Object { $_.Thumbprint -eq $RootInfo.Thumbprint } | Remove-Item -Force
    Get-ChildItem -Path $PubStorePath | Where-Object { $_.Thumbprint -eq $LeafInfo.Thumbprint } | Remove-Item -Force
    Write-Host "Certificates removed from $Scope stores." -ForegroundColor Green
    exit 0
}

Write-Host "==> Installing Edoardo Flore Root CA into $RootStorePath" -ForegroundColor Cyan
Import-Certificate -FilePath $RootCer -CertStoreLocation $RootStorePath | Out-Null

Write-Host "==> Installing Edoardo Flore Code Signing certificate into $PubStorePath" -ForegroundColor Cyan
Import-Certificate -FilePath $LeafCer -CertStoreLocation $PubStorePath | Out-Null

Write-Host "`nDone! Windows ($Scope) now trusts NexusMuxer builds signed by Edoardo Flore." -ForegroundColor Green
Write-Host "Root CA Thumbprint: $($RootInfo.Thumbprint)" -ForegroundColor DarkGray
Write-Host "Leaf Thumbprint:    $($LeafInfo.Thumbprint)" -ForegroundColor DarkGray
