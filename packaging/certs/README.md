# NexusMuxer Code Signing Certificates

This directory holds the **public** X.509 certificates (`.cer`, no private keys) used to verify **NexusMuxer** builds signed locally by **Edoardo Flore**:

- `EdoardoFlore-RootCA.cer` — Local RSA-4096 Root Certificate Authority (`CN=Edoardo Flore Code Signing Root CA, O=Edoardo Flore`).
- `EdoardoFlore-CodeSign.cer` — RSA-4096 Authenticode Code Signing certificate (`CN=Edoardo Flore, O=Edoardo Flore`).
- `Trust-EdoardoFlore-Cert.ps1` — Helper script to trust or remove these certificates.

> **Important Security Note:** Private keys (`certs/NexusMuxer-CodeSign.pfx` and `certs/cert-password.txt`) are strictly gitignored and must **never** be committed or distributed.

## Trusting Locally Signed Builds

To trust these certificates for your current Windows user (**no Administrator privileges required**):

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\Trust-EdoardoFlore-Cert.ps1
```

To trust them for all users on the PC (requires an Administrator PowerShell):

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\Trust-EdoardoFlore-Cert.ps1 -MachineWide
```

To remove the certificates later:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\Trust-EdoardoFlore-Cert.ps1 -Uninstall
```

Note: Self-signed certificates are only trusted on Windows PCs where `Trust-EdoardoFlore-Cert.ps1` has been run. On a clean third-party PC without importing the root certificate, OS security prompts may still show an unknown-publisher warning even if the Authenticode signature itself is intact.
