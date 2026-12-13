# Install and update Theta

Download from [Theta’s GitHub Releases](https://github.com/JesseWilliamson/Theta/releases).
Older releases may only have archives. Windows and Linux builds target x86_64; macOS has separate
Apple Silicon (arm64) and Intel builds.

## Windows

Run `theta-<version>-windows-x86_64-setup.exe`. It installs for your user without admin
rights, adds a Start menu shortcut, and registers Theta in **Settings → Apps → Installed apps**.
Close Theta before running the next installer. Install into the same directory to upgrade in
place. To remove the app, choose **Uninstall** in Installed apps. The installer and uninstaller
do not touch app settings, saved connections, or database data. A portable ZIP is also available:
unzip it to a new folder and run `theta.exe`; update by replacing that folder. Remove any old
portable shortcuts after switching to setup.

Public CI builds are unsigned unless a release maintainer signs them. Windows may warn;
don’t bypass a warning for a download you cannot verify.

## macOS

Open the DMG for your Mac and drag **Theta.app** to **Applications**. Quit Theta and replace the
bundle there when updating. Move it to the Trash to uninstall. The ZIP is an alternate
distribution format. Development builds are ad-hoc signed, not notarized; Gatekeeper may
block those bundles. Prefer a notarized distribution when available. Do not blanket-disable
Gatekeeper.

## Linux

Debian/Ubuntu x86_64:

```sh
sudo apt install ./theta-<version>-linux-amd64.deb
# Same command with the newer filename to upgrade; to remove the app:
sudo apt remove theta
```

The DEB is a local file, not an APT repository. A normal system update won’t fetch a newer Theta.
Other x86_64 distributions can extract the tarball and run `./install.sh` (default prefix
`~/.local`) and update in place with the newer package’s script. Run `./install.sh uninstall`
from an extracted package with the same prefix to remove it. If AppImage is available, mark
it executable, run it, and replace the file on update. Remove old portable copies or user-local
installs if they shadow the package in your PATH. A working Vulkan driver (e.g. your
distribution’s Mesa Vulkan package), fontconfig and the system X11/Wayland libraries are
required. See [troubleshooting](USER_GUIDE.md#troubleshooting).

## Native map graphics

The vector map and Globe in alpha.13 require EGL 1.5 with desktop OpenGL 3.3. On Linux the DEB
declares the EGL loader and recommends Mesa's drivers. Windows and macOS installers do not bundle
a desktop-capable EGL implementation. On a system without one the database/editor features are
still available, but the native basemap cannot render. Keep alpha.12 available if you rely on its
older raster map on those platforms.

## Updates and verification

Open **Check for Updates…** from the command palette or **Settings → About**. It makes one
request to the public GitHub Releases API; it does not send your queries, credentials or database
details. Stable builds skip pre-releases; a preview build can check for a newer preview or
stable release. The check does not download or run an installer, and there is no background
auto-update. Open the linked official release, verify the download, then use the steps above.

Compare the SHA-256 with the filename’s entry in the release’s `SHA256SUMS`. On Windows use
`Get-FileHash .\filename.exe -Algorithm SHA256`; on macOS use `shasum -a 256 filename.dmg`;
on Linux use `sha256sum filename.deb`. The hashes detect corrupted or unintended downloads;
publisher signatures are a separate trust check. Uninstalling the app leaves the configuration
directory (shown under **Settings → About**) and saved credentials alone. Back up your settings
before deleting anything there manually.

## Release maintainer checklist

1. Run the **Release** workflow with a branch/commit and **dry_run=true**. The matrix builds
   platform artifacts without creating or publishing a release. The Windows runner checks a
   per-user install, an in-place reinstall with the same app ID and an uninstall. The Linux runner
   checks DEB metadata and extraction; the Mac runner verifies the bundle signature and disk image.
   Pull requests that change the packaging files or release workflow run those smoke checks automatically
   with unsigned artifacts, bundled DuckDB disabled and no release write permissions. The manual dry
   run builds the full release matrix, with DuckDB and the optional Linux AppImage.
2. Review installer smoke tests and the unsigned or signed status of each artifact. For a real
   in-place upgrade smoke test, install the previous release, set a harmless preference, install the
   new one, open it and confirm the preference survived; then uninstall and confirm the config
   still exists. Try Gatekeeper/SmartScreen on clean native machines.
3. For Windows Authenticode, sign the staged `theta.exe` **after** icon/version editing and **before**
   running Inno Setup. If you have a Windows SDK signing tool or a key provider configured, compile
   with `/DSigning=1` and configure Inno’s `theta` SignTool command (with its `$f` filename
   placeholder) to sign setup and the uninstaller, then verify setup and application signatures
   using `signtool verify /pa /all`. Keep keys in the signing provider; do not include keys or
   signing passwords in the repo or artifacts.
4. For macOS, install a **Developer ID Application** identity into the maintainer’s keychain and
   create a `notarytool store-credentials` profile. Run `packaging/macos/bundle.sh` on macOS with
   `THETA_MACOS_SIGN_IDENTITY` and `THETA_MACOS_NOTARY_PROFILE` set. It enables hardened runtime,
   signs, submits the DMG and app for notarization and verifies stapling. Neither credential is
   required for a dry run. Do not represent the ordinary ad-hoc-signed CI output as notarized.
5. Generate **new** SHA-256 sums after any signing or repackaging. Verify installed app version
   against the release tag, upload the tested artifacts and matching hashes, then review and publish
   the GitHub draft. Don’t mutate an already-published release to replace a broken installer;
   cut a new version instead.

Reference: [Inno Setup](https://jrsoftware.org/ishelp/),
[Windows SignTool](https://learn.microsoft.com/en-us/windows/win32/seccrypto/signtool),
[Apple notarization](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution).
