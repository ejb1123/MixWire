#!/usr/bin/env bash
set -euo pipefail
v=${TAG#v}
[[ $v =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
out=$PWD/target/dist
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$out" "$work/mixwire-bin"
root=$work/root
install -Dm755 target/release/mixwire "$root/usr/bin/mixwire"
install -Dm644 packaging/*.desktop -t "$root/usr/share/applications"
install -Dm644 LICENSE "$root/usr/share/licenses/mixwire/LICENSE"
bash packaging/install-icons.sh "$root/usr"
"$root/usr/bin/mixwire" --version | grep -F "$v"
archive=mixwire-$v-linux-x86_64.tar.gz
tar --owner=0 --group=0 -C "$root" -czf "$out/$archive" usr
hash=$(sha256sum "$out/$archive" | cut -d' ' -f1)
sed -e "s/@VERSION@/$v/g" -e "s/@SHA256@/$hash/g" packaging/PKGBUILD > "$work/mixwire-bin/PKGBUILD"
tar -czf "$out/mixwire-bin-aur.tar.gz" -C "$work" mixwire-bin
mkdir "$root/DEBIAN"
cat >"$root/DEBIAN/control" <<DEB
Package: mixwire
Version: $v-1
Architecture: amd64
Maintainer: MixWire <ejb1123@users.noreply.github.com>
Section: sound
Priority: optional
Homepage: https://github.com/ejb1123/MixWire
Depends: libc6 (>= 2.39), libgcc-s1, libpipewire-0.3-0t64 | libpipewire-0.3-0, pipewire, wireplumber, libxkbcommon0, libwayland-client0, libx11-6, libxcursor1, libxi6, libxrandr2, libfontconfig1, libvulkan1
Description: Desktop audio mixer and microphone processor for PipeWire
DEB
deb="$out/mixwire_${v}-1_amd64.deb"
dpkg-deb --build --root-owner-group "$root" "$deb"
dpkg-deb --info "$deb"
dpkg-deb -x "$deb" "$work/test"
"$work/test/usr/bin/mixwire" --version
cat >"$work/mixwire.spec" <<SPEC
Name: mixwire
Version: $v
Release: 1
Summary: Desktop audio mixer and microphone processor for PipeWire
License: MIT
URL: https://github.com/ejb1123/MixWire
Requires: pipewire, pipewire-libs, wireplumber, libxkbcommon, libwayland-client, libX11, libXcursor, libXi, libXrandr, fontconfig, vulkan-loader
%global debug_package %{nil}
%description
Mix audio, route applications and process microphones with PipeWire.
%install
mkdir -p %{buildroot}
cp -a "$root/usr" %{buildroot}/
%files
/usr/bin/mixwire
/usr/share/applications/*.desktop
/usr/share/icons/hicolor/*/apps/io.github.ejb1123.MixWire.*
%license /usr/share/licenses/mixwire/LICENSE
SPEC
rpmbuild --define "_topdir $work/rpmbuild" -bb "$work/mixwire.spec"
cp "$work"/rpmbuild/RPMS/x86_64/*.rpm "$out/"
rpm -qpl "$out"/*.rpm | grep -Fx /usr/bin/mixwire
