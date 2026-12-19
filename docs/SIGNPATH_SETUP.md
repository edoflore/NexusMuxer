# SignPath Foundation Setup Guide (NexusMuxer)

This guide covers the one-time setup required to activate free, publicly trusted **SignPath Foundation** Authenticode code signing for official **NexusMuxer** releases built by GitHub Actions (`.github/workflows/release.yml`).

> **Note:** SignPath Foundation verifies that binaries are compiled straight from a public GitHub repository on GitHub-hosted runners (`windows-latest`). You never need to manage or store a private signing key locally.

---

## 1. Publish the Repository on GitHub

1. **Icon check before public push** (see `.agents/rules/branding-legal.md`): make sure the app icon you publish is 100% original artwork.
2. Push this repository publicly to GitHub under your account.
3. Verify that **Multi-Factor Authentication (MFA)** is enabled on your GitHub account.
4. Confirm these files are committed on `main`:
   - `README.md` (includes the mandatory SignPath Foundation attribution)
   - `CODE_SIGNING_POLICY.md`
   - `LICENSE-MIT` and `LICENSE-APACHE`
   - `.github/workflows/ci.yml` and `.github/workflows/release.yml`
   - `packaging/signpath/artifact-configuration-binaries.xml`
   - `packaging/signpath/artifact-configuration-installer.xml`
5. Double-check that private local files are **not** tracked by Git:
   - `certs/` (`*.pfx`, `*.key`, `cert-password.txt`)
   - `tools/`, `target/`, `dist/`

---

## 2. Apply to SignPath Foundation

1. Submit an open-source signing application at <https://signpath.org/apply>.
2. Provide:
   - Repository URL (`https://github.com/edoflore/nexusmuxer`)
   - Code Signing Policy URL (`https://github.com/edoflore/nexusmuxer/blob/main/CODE_SIGNING_POLICY.md`)
   - License (`MIT OR Apache-2.0`)
   - Build system: **GitHub Actions (GitHub-hosted `windows-latest` runners)**
3. Enable **MFA** on your SignPath account when invited.

---

## 3. Configure SignPath Organization & Project

Once SignPath Foundation approves your organization:

1. **Install the SignPath GitHub App** on your GitHub repository and verify GitHub.com is connected as a **Trusted Build System** in SignPath.
2. **Create a Project** with slug:
   - `nexusmuxer`
3. **Create two Artifact Configurations** inside the `nexusmuxer` project:
   - Slug: `binaries-zip`
     - Paste the contents of [`packaging/signpath/artifact-configuration-binaries.xml`](../packaging/signpath/artifact-configuration-binaries.xml).
     - Signs `NexusMuxer-v*.exe` and `bin/nexusmuxer.exe` inside the uploaded ZIP artifact.
   - Slug: `installer-zip`
     - Paste the contents of [`packaging/signpath/artifact-configuration-installer.xml`](../packaging/signpath/artifact-configuration-installer.xml).
     - Signs `NexusMuxer-v*-Setup.exe` inside the uploaded ZIP artifact.
4. **Configure Signing Policies:**
   - `release-signing` — linked to the production **SignPath Foundation** certificate, requiring manual approval by **Edoardo Flore** before signing.
   - `test-signing` — linked to the SignPath test certificate (used to dry-run the workflow without issuing production signatures).
5. **Create an API Token** for GitHub Actions (Settings -> API Tokens -> assign submitter permission on `nexusmuxer`).

---

## 4. Configure GitHub Repository Secrets & Variables

In your GitHub repository, open **Settings -> Secrets and variables -> Actions**:

| Kind | Name | Value |
| :--- | :--- | :--- |
| **Secret** | `SIGNPATH_API_TOKEN` | API token copied from SignPath |
| **Variable** | `SIGNPATH_ORGANIZATION_ID` | Organization GUID shown in SignPath Settings |
| **Variable** *(optional)* | `SIGNPATH_PROJECT_SLUG` | Default: `nexusmuxer` |
| **Variable** *(optional)* | `SIGNPATH_BINARIES_CONFIG_SLUG` | Default: `binaries-zip` |
| **Variable** *(optional)* | `SIGNPATH_INSTALLER_CONFIG_SLUG` | Default: `installer-zip` |

---

## 5. Run a Test Signing & Publish v1.0.0

### Dry-Run (`test-signing`)
1. Open **Actions -> Release & SignPath Code Signing -> Run workflow**.
2. Keep `signing_policy = test-signing` and `publish_release = false`.
3. Confirm both signing stages succeed and download the `signed-release-v1.0.0` artifact to verify.

### Official Release (`release-signing`)
```powershell
git tag v1.0.0
git push origin v1.0.0
```
1. GitHub Actions builds the unsigned binaries on `windows-latest` and submits the **binaries** signing request to SignPath.
2. Approve the request in the SignPath dashboard (you will receive a notification).
3. GitHub Actions resumes, packages the signed binaries into `NexusMuxer-v1.0.0-Portable-x64.zip` and `NexusMuxer-v1.0.0-Setup.exe`, and submits the **installer** signing request.
4. Approve the installer signing request in SignPath.
5. GitHub Actions verifies the Authenticode signatures, recomputes `SHA256SUMS.txt`, and creates a **Draft GitHub Release** with:
   - `NexusMuxer-v1.0.0.exe`
   - `NexusMuxer-v1.0.0-Portable-x64.zip`
   - `NexusMuxer-v1.0.0-Setup.exe`
   - `SHA256SUMS.txt`
   - `THIRD_PARTY_NOTICES.md`
6. Review the draft release notes and click **Publish release**.
