# Apple Silicon releases

## Before the rename

Hold the first public tag until the product name is final. Edit [tauri.conf.json](../src-tauri/tauri.conf.json) for the visible `productName`, bundle `identifier` and `plugins.updater.endpoints`. The panel, tray, Rust branding and package names use this configuration. Change the feed URL if the repository moves. The workflow checks it against the publishing repository. Update README links and screenshots at the same time.

Keep the updater public key stable. Changing the bundle ID also changes the Keychain service and app data directory. Plan migration for existing development installs before switching IDs. Leave storage tags, protocol names and environment variables stable. Tauri warns about identifiers ending in `.app`, so choose a different suffix at rename time.

## Repository secrets

Configure these in GitHub Actions using protected stdin or the GitHub settings UI. Never put values in the workflow, command arguments, CI logs or source control.

| Secret | Source |
| --- | --- |
| `APPLE_CERTIFICATE` | Base64 of a password-protected PKCS#12 export of the Developer ID Application certificate **and private key** for team XLR6H6DKHH |
| `APPLE_CERTIFICATE_PASSWORD` | Export password |
| `APPLE_SIGNING_IDENTITY` | Full Developer ID Application identity as listed by `security find-identity -v -p codesigning` |
| `APPLE_API_KEY` | Raw multiline App Store Connect team key for notarization |
| `APPLE_API_KEY_ID`, `APPLE_API_ISSUER` | Matching key ID and issuer UUID |
| `TAURI_SIGNING_PRIVATE_KEY`, `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | Encrypted Tauri signing key matching the public key in the app, and its password |

Tauri expects the **ID** in its `APPLE_API_KEY` environment variable. The workflow remaps the repository secret names and supplies the key via `APPLE_API_KEY_PATH`. Only the standalone Bun helper needs the JIT entitlement in [Entitlements.plist](../src-tauri/Entitlements.plist). It is signed before Tauri seals the bundle. Both executables use the hardened runtime.

## Cut a release

1. Match the version in `tauri.conf.json`, `Cargo.toml`, the Cargo lockfile and the desktop `package.json`. Merge after CI passes.
2. Run **macOS release** manually on main to sign and notarize without publishing. Verify that the app passes Gatekeeper, both tickets validate, and the archive passes the updater signature and version check.
3. Push a signed `vX.Y.Z` tag at that commit. The job stages the disk image, updater archive and signature in a draft, uses GitHub-generated notes for both the release and `latest.json`, and publishes them together. Manual runs on an existing release tag also publish. If publication fails, inspect any draft before retrying. Never replace a published version.
4. Verify the public feed from the previous installed version on an Apple Silicon Mac. Check the notes, download, relaunch and resulting version.

Local `bun run build:desktop` and PR CI use [tauri.local.json](../src-tauri/tauri.local.json) to omit signed updater archives. They need no release credentials.
