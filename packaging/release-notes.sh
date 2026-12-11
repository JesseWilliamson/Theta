#!/usr/bin/env bash
# Writes release notes to stdout: the tag annotation (if the ref is an annotated tag) followed by
# the commit log since the previous tag.
#   packaging/release-notes.sh <tag-or-ref>
set -euo pipefail
ref=${1:?usage: release-notes.sh <tag-or-ref>}

if git cat-file -e "refs/tags/$ref" 2>/dev/null && [ "$(git cat-file -t "refs/tags/$ref")" = tag ]; then
  git tag -l --format='%(contents)' "$ref" | sed '/^-----BEGIN PGP SIGNATURE-----/,$d'
  echo
fi

prev=$(git describe --tags --abbrev=0 --match 'v*' "$ref^" 2>/dev/null || true)
echo "## Changes"
echo
if [ -n "$prev" ]; then
  echo "Since $prev:"
  echo
  range="$prev..$ref"
else
  range="$ref"
fi
git log --no-merges --pretty='- %s (%h)' "$range"
echo
cat <<'NOTE'
## Installing

- **Windows x64:** run the `.exe` setup. The portable ZIP remains available.
- **macOS:** open the DMG for Apple Silicon or Intel and drag Theta to Applications.
- **Debian/Ubuntu x64:** run `sudo apt install ./theta-<version>-linux-amd64.deb`.
- **Other Linux distributions:** use the tarball installer or the AppImage if available.

Verify downloads against `SHA256SUMS`. See the
[install and update guide](https://github.com/JesseWilliamson/Theta/blob/main/docs/INSTALL.md)
for platform signing, updates and uninstall instructions.
NOTE
