# Code Signing Policy

Free code signing provided by [SignPath.io](https://signpath.io/), certificate by [SignPath Foundation](https://signpath.org/).

This document describes the code signing practices, scope, and security controls for official public releases of **NexusMuxer (NexMux)**.

---

## 1. Purpose of Code Signing

Authenticode code signing ensures the authenticity and integrity of official **NexusMuxer** binaries:

- Users and Windows security features can verify that official executables originate from this public repository.
- Releases cannot be silently modified or corrupted in transit.
- Official builds can be installed on standard Windows x64 systems (including non-admin per-user installations) with verifiable publisher identity.

---

## 2. Scope of Signing

The following first-party release artifacts built from this repository are signed with the **SignPath Foundation** certificate:

- **Desktop GUI executable:** `NexusMuxer-v<version>.exe`
- **Backend daemon & CLI executable:** `bin/nexusmuxer.exe` (and hardlink alias `bin/nexmux.exe` created at install time)
- **Windows installer:** `NexusMuxer-v<version>-Setup.exe` (bundling the signed first-party executables)
- **Portable archive contents:** `NexusMuxer-v<version>.exe` and `bin/nexusmuxer.exe` inside `NexusMuxer-v<version>-Portable-x64.zip`

Third-party command-line tools located inside the isolated `tools/` directory (`FFmpeg`, `MKVToolNix`, `GPAC/MP4Box`, `dovi_tool`, `hdr10plus_tool`, `tsMuxeR`, `MediaInfo CLI`, `NVEncC64`, `QSVEncC64`, `VCEEncC64`, `SubtitleEdit/SeConv`) and `vc_redist.x64.exe` are distributed **unmodified**, verified by SHA-256 checksums in `scripts/tools-lock.json`, and are **not** re-signed with the NexusMuxer certificate.

Unofficial builds, forks, pull-request previews, and local developer compilations are **not** signed with the production SignPath Foundation certificate.

---

## 3. Trusted Build Pipeline & Key Security

- **CI/CD Environment:** All official signed releases are built exclusively on ephemeral, GitHub-hosted `windows-latest` runners using `.github/workflows/release.yml`. Self-hosted runners are never used for release signing.
- **Zero Local Key Access:** Private signing keys are stored and managed exclusively inside SignPath's Hardware Security Modules (HSMs). No maintainer, committer, or CI runner ever holds the private key.
- **Source Traceability:** SignPath validates that every signing request originates from an unmodified GitHub Actions workflow run tied to a specific commit/tag in this public repository.

---

## 4. Team Roles & Responsibilities

| Role | Member | Responsibility |
| :--- | :--- | :--- |
| **Committers & Reviewers** | Edoardo Flore (`@edoflore`) | Develops source code, reviews incoming pull requests, and enforces repository hygiene before merging to `main`. |
| **Approvers** | Edoardo Flore (`@edoflore`) | Manually reviews release tags, changelogs, and CI build artifacts before approving each SignPath release-signing request. |

All members holding commit, review, administrative, or signing-approval privileges are required to enforce **Multi-Factor Authentication (MFA)** on both **GitHub** and **SignPath**.

---

## 5. Privacy & Offline Operation

**NexusMuxer** is an offline-first Windows desktop media utility. It contains **no telemetry, analytics, crash reporting, advertising, or background network communication**. All media inspection, remuxing, demuxing, HDR/Dolby Vision processing, and GPU transcoding occur exclusively on the user's local machine.

---

## 6. How to Verify a Signed Release

1. Right-click `NexusMuxer-v<version>-Setup.exe` or `NexusMuxer-v<version>.exe` and open **Properties**.
2. Select the **Digital Signatures** tab.
3. Confirm that **SignPath Foundation** appears in the signature list and that **Details** reports *"This digital signature is OK."*

Or verify via PowerShell:

```powershell
Get-AuthenticodeSignature .\NexusMuxer-v1.0.0-Setup.exe | Format-List Status, SignerCertificate, TimeStamperCertificate
```
