#!/bin/sh
# Makes harxes.vsix, which `code --install-extension` takes. Needs only zip.
set -eu
cd "$(dirname "$0")"
version=$(node -p "require('./package.json').version")
out=${1:-$PWD/harxes.vsix}
work=$(mktemp -d "${TMPDIR:-/tmp}/hxp.XXXX")
trap 'rm -rf "$work"' EXIT
mkdir "$work/extension"
cp -R package.json README.md agent.js extension.js media "$work/extension/"
cp ../../LICENSE "$work/extension/LICENSE.txt" 2>/dev/null || true
cat > "$work/[Content_Types].xml" <<XML
<?xml version="1.0" encoding="utf-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="json" ContentType="application/json"/><Default Extension="js" ContentType="application/javascript"/><Default Extension="css" ContentType="text/css"/><Default Extension="svg" ContentType="image/svg+xml"/><Default Extension="md" ContentType="text/markdown"/><Default Extension="txt" ContentType="text/plain"/><Default Extension="vsixmanifest" ContentType="text/xml"/></Types>
XML
cat > "$work/extension.vsixmanifest" <<XML
<?xml version="1.0" encoding="utf-8"?>
<PackageManifest Version="2.0.0" xmlns="http://schemas.microsoft.com/developer/vsx-schema/2011">
<Metadata><Identity Language="en-US" Id="harxes" Version="$version" Publisher="harxes"/><DisplayName>Harxes</DisplayName><Description xml:space="preserve">A coding agent beside your code</Description>
<Properties><Property Id="Microsoft.VisualStudio.Code.Engine" Value="^1.93.0"/><Property Id="Microsoft.VisualStudio.Code.ExtensionKind" Value="workspace"/></Properties></Metadata>
<Installation><InstallationTarget Id="Microsoft.VisualStudio.Code"/></Installation><Dependencies/>
<Assets><Asset Type="Microsoft.VisualStudio.Code.Manifest" Path="extension/package.json" Addressable="true"/></Assets>
</PackageManifest>
XML
rm -f "$out"
(cd "$work" && zip -qr "$out" .)
echo "$out"
