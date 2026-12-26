#!/bin/sh
# Signs the built programs with your own code signing certificate, so that
# macOS knows a new build as the same app and does not ask for the keychain
# again. HARXES_SIGN_ID chooses the certificate when there are several.
set -eu
cd "$(dirname "$0")/.."
found=$(security find-identity -v -p codesigning | sed -n 's/^ *[0-9]*) \([0-9A-F]\{40\}\) .*/\1/p')
id=${HARXES_SIGN_ID:-$found}
case $id in
  '') echo "There is no code signing certificate on this Mac." >&2; exit 1 ;;
  *[!0-9A-Fa-f]*) echo "Choose one certificate with HARXES_SIGN_ID:" >&2; echo "$found" >&2; exit 1 ;;
esac
for name in harxes-cli harxes-desktop; do
  if [ -f "target/release/$name" ]; then
    codesign --force --sign "$id" --identifier "dev.harxes.$name" "target/release/$name"
    echo "signed $name"
  fi
done
