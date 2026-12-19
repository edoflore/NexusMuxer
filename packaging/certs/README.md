# NexusMuxer Code Signing Certificates

NexusMuxer uses two distinct code-signing setups depending on the environment:

## 1. Production Public Releases (Recommended — SignPath Foundation)

Official public releases distributed on GitHub are signed via **[SignPath Foundation](https://signpath.org/)** on GitHub-hosted runners (`.github/workflows/release.yml`). This provides a **publicly trusted Authenticode certificate** with zero manual certificate import required on end-user Windows PCs.

- Policy: [`CODE_SIGNING_POLICY.md`](../../CODE_SIGNING_POLICY.md)
- Maintainer setup guide: [`docs/SIGNPATH_SETUP.md`](../../docs/SIGNPATH_SETUP.md)
- SignPath XML configs: [`packaging/signpath/`](../signpath/)

## 2. Local Development & Private Testing (`Edoardo Flore` Self-Signed Cert)

This directory also holds the **public** X.509 certificates (`.cer`, no private keys) for verifying locally built/signed developer binaries:

- `EdoardoFlore-RootCA.cer` — Local RSA-4096 Root Certificate Authority (`CN=Edoardo Flore Code Signing Root CA, O=Edoardo Flore`).
- `EdoardoFlore-CodeSign.cer` — RSA-4096 Authenticode Code Signing certificate (`CN=Edoardo Flore, O=Edoardo Flore`).
- `Trust-EdoardoFlore-Cert.ps1` — Helper script to trust or remove these certificates.

> **Important Security Note:** Private keys (`certs/NexusMuxer-CodeSign.pfx` and `certs/cert-password.txt`) are strictly gitignored and must **never** be committed or distributed.

To trust locally signed developer builds for your current Windows user (no Administrator privileges required):

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\Trust-EdoardoFlore-Cert.ps1
```

To trust them for all users on the PC (Administrator PowerShell):

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\Trust-EdoardoFlore-Cert.ps1 -MachineWide
```

To remove the local certificates later:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\Trust-EdoardoFlore-Cert.ps1 -Uninstall
```

Note: Self-signed certificates are **only** intended for local testing and private machines where you run `Trust-EdoardoFlore-Cert.ps1`. Use SignPath Foundation (Section 1) for public distribution.
