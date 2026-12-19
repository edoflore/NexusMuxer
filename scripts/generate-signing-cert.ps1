<#
.SYNOPSIS
    Generates a local 2-tier RSA-4096 SHA-256 Authenticode code-signing certificate
    hierarchy for NexusMuxer without requiring administrator privileges.
    Private keys are stored in the gitignored certs\ folder; public .cer files are
    exported to packaging\certs\ so users can optionally trust them locally.
#>
[CmdletBinding()]
param(
    [string]$SubjectName = "Edoardo Flore",
    [string]$OutPrivateDir = "",
    [string]$OutPublicDir = "",
    [string]$Password = "",
    [int]$ValidYears = 10,
    [switch]$Force
)

$ErrorActionPreference = "Stop"

$RootDir = if (-not [string]::IsNullOrWhiteSpace($PSScriptRoot)) {
    Split-Path -Parent $PSScriptRoot
} else {
    (Get-Location).Path
}

if ([string]::IsNullOrWhiteSpace($OutPrivateDir)) {
    $OutPrivateDir = Join-Path $RootDir "certs"
}
if ([string]::IsNullOrWhiteSpace($OutPublicDir)) {
    $OutPublicDir = Join-Path $RootDir "packaging\certs"
}

foreach ($d in @($OutPrivateDir, $OutPublicDir)) {
    if (-not (Test-Path $d)) {
        New-Item -ItemType Directory -Path $d -Force | Out-Null
    }
}

$PfxPath = Join-Path $OutPrivateDir "NexusMuxer-CodeSign.pfx"
$PwdPath = Join-Path $OutPrivateDir "cert-password.txt"
$InfoPath = Join-Path $OutPrivateDir "cert-info.txt"
$RootCerPath = Join-Path $OutPublicDir "EdoardoFlore-RootCA.cer"
$LeafCerPath = Join-Path $OutPublicDir "EdoardoFlore-CodeSign.cer"

if ((Test-Path $PfxPath) -and -not $Force) {
    Write-Host "Certificate already exists at $PfxPath (use -Force to regenerate)." -ForegroundColor Yellow
    exit 0
}

if ([string]::IsNullOrWhiteSpace($Password)) {
    $Password = "NexusMuxer-CodeSign-Local"
}

$SecurePwd = ConvertTo-SecureString -String $Password -Force -AsPlainText
$Now = Get-Date
$RootNotAfter = $Now.AddYears($ValidYears + 5)
$LeafNotAfter = $Now.AddYears($ValidYears)

$RootSubject = "CN=$SubjectName Code Signing Root CA, O=$SubjectName"
$LeafSubject = "CN=$SubjectName, O=$SubjectName"

Write-Host "==> Generating RSA-4096 Root CA: $RootSubject (CurrentUser\My, no admin required)" -ForegroundColor Cyan
$RootCert = New-SelfSignedCertificate `
    -Type Custom `
    -Subject $RootSubject `
    -FriendlyName "$SubjectName Code Signing Root CA" `
    -KeyAlgorithm RSA `
    -KeyLength 4096 `
    -HashAlgorithm SHA256 `
    -KeyUsage CertSign, CRLSign, DigitalSignature `
    -KeyExportPolicy Exportable `
    -TextExtension @("2.5.29.19={text}ca=true&pathlength=0") `
    -NotBefore $Now.AddMinutes(-5) `
    -NotAfter $RootNotAfter `
    -CertStoreLocation "Cert:\CurrentUser\My"

Write-Host "==> Generating RSA-4096 Code Signing leaf cert: $LeafSubject" -ForegroundColor Cyan
$LeafCert = New-SelfSignedCertificate `
    -Type CodeSigningCert `
    -Subject $LeafSubject `
    -FriendlyName "$SubjectName (NexusMuxer Code Signing)" `
    -Signer $RootCert `
    -KeyAlgorithm RSA `
    -KeyLength 4096 `
    -HashAlgorithm SHA256 `
    -KeyUsage DigitalSignature `
    -KeyExportPolicy Exportable `
    -TextExtension @("2.5.29.37={text}1.3.6.1.5.5.7.3.3") `
    -NotBefore $Now.AddMinutes(-5) `
    -NotAfter $LeafNotAfter `
    -CertStoreLocation "Cert:\CurrentUser\My"

Write-Host "==> Exporting private PFX bundle (gitignored): $PfxPath" -ForegroundColor Cyan
Export-PfxCertificate `
    -Cert $LeafCert `
    -FilePath $PfxPath `
    -Password $SecurePwd `
    -ChainOption BuildChain `
    -Force | Out-Null

Write-Host "==> Exporting public CER files to: $OutPublicDir" -ForegroundColor Cyan
Export-Certificate -Cert $RootCert -FilePath $RootCerPath -Type CERT -Force | Out-Null
Export-Certificate -Cert $LeafCert -FilePath $LeafCerPath -Type CERT -Force | Out-Null

Set-Content -Path $PwdPath -Value $Password -Encoding ASCII -NoNewline

$InfoLines = @(
    "NexusMuxer Authenticode Code Signing Certificate Summary",
    "========================================================",
    "Generated:       $($Now.ToString('yyyy-MM-dd HH:mm:ss'))",
    "Root CA Subject: $($RootCert.Subject)",
    "Root CA Thumb:   $($RootCert.Thumbprint)",
    "Root CA Expiry:  $($RootCert.NotAfter.ToString('yyyy-MM-dd'))",
    "Leaf Subject:    $($LeafCert.Subject)",
    "Leaf Thumbprint: $($LeafCert.Thumbprint)",
    "Leaf Expiry:     $($LeafCert.NotAfter.ToString('yyyy-MM-dd'))",
    "PFX File:        $PfxPath",
    "Public Root CER: $RootCerPath",
    "Public Leaf CER: $LeafCerPath",
    "",
    "SECURITY NOTE: Keep certs\NexusMuxer-CodeSign.pfx and certs\cert-password.txt PRIVATE.",
    "Never commit the certs\ directory to Git."
)
Set-Content -Path $InfoPath -Value $InfoLines -Encoding ASCII

Write-Host "`nCertificate generation complete!" -ForegroundColor Green
Write-Host "    Root CA Thumbprint: $($RootCert.Thumbprint)" -ForegroundColor DarkGray
Write-Host "    Leaf Thumbprint:    $($LeafCert.Thumbprint)" -ForegroundColor DarkGray
Write-Host "    Private PFX:        $PfxPath (gitignored)" -ForegroundColor DarkGray
Write-Host "    Public Root CER:    $RootCerPath" -ForegroundColor DarkGray
Write-Host "    Public Leaf CER:    $LeafCerPath" -ForegroundColor DarkGray
