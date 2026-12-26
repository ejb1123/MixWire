#!/usr/bin/env bash
# Run at the repository root after cargo build --release --locked.
set -euo pipefail
[[ $(uname -m) == x86_64 ]]
id=io.github.ejb1123.MixWire
out="$PWD/target/dist"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
app=$work/AppDir
mkdir -p "$out" "$app/usr/bin" "$app/usr/share/applications" "$app/usr/share/icons/hicolor/scalable/apps"
install -m755 target/release/mixwire "$app/usr/bin/mixwire"
install -m644 packaging/*.desktop "$app/usr/share/applications/"
bash packaging/install-icons.sh "$app/usr"
# Use the platform's PipeWire client library and matching SPA plugins.
bin=$app/usr/bin/mixwire
loader=$(patchelf --print-interpreter "$bin")
patchelf --remove-rpath --set-interpreter /lib64/ld-linux-x86-64.so.2 "$bin"
cp packaging/*.{svg,desktop} "$app/"
cp packaging/icons/256.png "$app/$id.png"
ln -s "$id.png" "$app/.DirIcon"
cat >"$app/AppRun" <<'RUN'
#!/bin/sh
exec "$APPDIR/usr/bin/mixwire" "$@"
RUN
if [[ "$loader" == /nix/store/* ]]; then
    # A local NixOS build can also use its original interpreter on this host.
    sed -i "2i if [ -x '$loader' ]; then exec '$loader' --library-path '$(ldd target/release/mixwire | awk '/libpipewire|libgcc_s|libc.so/{print $3}' | xargs -n1 dirname | paste -sd:)' \"\$APPDIR/usr/bin/mixwire\" \"\$@\"; fi" "$app/AppRun"
fi
chmod +x "$app/AppRun"
image=$out/MixWire-x86_64.AppImage
curl --retry 3 -fsSL -H 'Accept: application/octet-stream' https://api.github.com/repos/AppImage/type2-runtime/releases/assets/657374641 -o "$work/runtime"
echo "617aa77314d57c8b8e4fae9c3f0b35af7b30d5529cb69e98f64f92510ed98a46  $work/runtime" | sha256sum -c -
mksquashfs "$app" "$work/fs" -noappend -comp zstd -processors 2 -quiet
cat "$work/runtime" "$work/fs" >"$image"
chmod +x "$image"
"$image" --appimage-extract-and-run --version
mkdir -p "$work/flat"
cp -r "$app/usr" "$work/flat/files"
cat >"$work/flat/metadata" <<META
[Application]
name=$id
runtime=org.freedesktop.Platform/x86_64/26.08
command=mixwire
META
flatpak build-finish --socket=wayland --socket=fallback-x11 --share=ipc --device=dri \
    --filesystem=xdg-run/pipewire-0 --talk-name=org.kde.StatusNotifierWatcher \
    "$work/flat"
if [[ ${CHECK_FLATPAK:-0} == 1 ]]; then
    flatpak build --runtime "$work/flat" /app/bin/mixwire --version
fi
flatpak build-export "$work/repo" "$work/flat" stable
flatpak build-bundle --runtime-repo=https://flathub.org/repo/flathub.flatpakrepo "$work/repo" "$out/MixWire-x86_64.flatpak" "$id" stable
(cd "$out" && sha256sum MixWire-x86_64.{AppImage,flatpak} >SHA256SUMS)
