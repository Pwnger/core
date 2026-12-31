#!/bin/sh
# Makes the .deb, .rpm and .AppImage of a Linux program from target/release and dist/.
# Run it after `cargo build --release --locked`, with the folder of the program if that is not the root:
#     core/tools/package.sh [crates/window]
# Needs curl, git and squashfs-tools. The packages go to target/dist.
set -eu
cd "$(git rev-parse --show-toplevel)"

NFPM=2.49.2 # newest: goreleaser/nfpm
NFPM_SUM=494554fc9105c0bcea5c5e8e6cb9b4ac155ff5b22f27501c9e9e8d8803ca1c15
LINUXDEPLOY=1-alpha-20251107-1 # newest: linuxdeploy/linuxdeploy
LINUXDEPLOY_SUM=c20cd71e3a4e3b80c3483cef793cda3f4e990aca14014d23c544ca3ce1270b4d
RUNTIME=20251108 # newest: AppImage/type2-runtime
RUNTIME_SUM=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d
# Only `lyrebird` is taken from it, the helper that `arti` starts for hidden bridges. No `tor` here.
BUNDLE=16.0.4 # newest: torbrowser
BUNDLE_SUM=a5ac5838df392c793e98170ff86b4de01d85e9ac11a6471e5c8b6b60c83fc6c7

dist=${1:-.}/dist
id=$(basename "$dist"/*.desktop .desktop)
bin=$(sed -n 's/^Exec=//p' "$dist/$id.desktop")
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
# The same commit gives the same packages.
SOURCE_DATE_EPOCH=$(git log -1 --format=%ct)
export VERSION SOURCE_DATE_EPOCH
out=$PWD/target/dist
app=$PWD/target/AppDir
tools=$PWD/target/package-tools
rm -rf "$out" "$app"
mkdir -p "$out" "$app" "$tools"

get() { # <address> <sha256> <file>
    # One cut short must not stay there as if it were whole.
    [ -f "$tools/$3" ] || { curl -fsSL --retry 3 -o "$tools/$3.part" "$1"; mv "$tools/$3.part" "$tools/$3"; }
    echo "$2  $tools/$3" | sha256sum -c --quiet || { rm "$tools/$3"; return 1; }
}
github=https://github.com
get "$github/goreleaser/nfpm/releases/download/v$NFPM/nfpm_${NFPM}_Linux_x86_64.tar.gz" "$NFPM_SUM" "nfpm-$NFPM.tgz"
get "$github/linuxdeploy/linuxdeploy/releases/download/$LINUXDEPLOY/linuxdeploy-x86_64.AppImage" "$LINUXDEPLOY_SUM" "linuxdeploy-$LINUXDEPLOY"
get "$github/AppImage/type2-runtime/releases/download/$RUNTIME/runtime-x86_64" "$RUNTIME_SUM" "runtime-$RUNTIME"
get "https://archive.torproject.org/tor-package-archive/torbrowser/$BUNDLE/tor-expert-bundle-linux-x86_64-$BUNDLE.tar.gz" "$BUNDLE_SUM" "bundle-$BUNDLE.tgz"
tar -xzf "$tools/nfpm-$NFPM.tgz" -C "$tools" nfpm
tar -xzf "$tools/bundle-$BUNDLE.tgz" -C "$tools" tor/pluggable_transports/lyrebird docs/lyrebird.txt
chmod +x "$tools/linuxdeploy-$LINUXDEPLOY"

for kind in deb rpm; do
    "$tools/nfpm" package -f "$dist/nfpm.yaml" -p "$kind" -t "$out/"
done

# The helper for hidden bridges: the other two formats take it from the distribution.
install -Dm755 "$tools/tor/pluggable_transports/lyrebird" "$app/usr/libexec/lyrebird"
install -Dm644 "$tools/docs/lyrebird.txt" "$app/usr/share/doc/lyrebird/copyright"
install -Dm644 LICENSE "$app/usr/share/doc/$bin/copyright"
set -- --executable "target/release/$bin"
window=
# Not in a pipe: a failure there would go unnoticed.
linked=$(ldd "target/release/$bin")
if echo "$linked" | grep -q libgtk-4; then
    window=yes
    libs=$(pkg-config --variable=libdir gtk4)
    set -- "$@" --library "$libs"/gdk-pixbuf-2.0/2.10.0/loaders/libpixbufloader-svg.so
    # linuxdeploy believes that every system has these; a bare Debian or Fedora does not.
    for lib in libgpg-error.so.0 libgmp.so.10 libcom_err.so.2; do set -- "$@" --library "$libs/$lib"; done
    share=$app/usr/share
    install -Dm644 core/crates/emoji/font/PwngerEmoji.ttf -t "$share/pwnger/"
    install -Dm644 core/crates/emoji/LICENSES/* -t "$share/doc/$bin/emoji/"
    mkdir -p "$share/icons/Adwaita" "$share/icons/hicolor" "$share/glib-2.0/schemas" "$share/mime" "$app/usr/lib/gio"
    # Without it an SVG that begins with an XML line is not taken for a picture.
    cp /usr/share/mime/mime.cache "$share/mime/"
    cp -r /usr/share/icons/Adwaita/symbolic /usr/share/icons/Adwaita/index.theme "$share/icons/Adwaita/"
    cp /usr/share/icons/hicolor/index.theme "$share/icons/hicolor/"
    cp /usr/share/glib-2.0/schemas/org.gtk.gtk4.*.xml "$share/glib-2.0/schemas/"
    glib-compile-schemas --strict "$share/glib-2.0/schemas"
    # Bare names: where the AppImage gets mounted is not known in advance.
    # Straight into the file: without the empty line at its end the loader is not taken, and $(…) would cut it off.
    "$libs/gdk-pixbuf-2.0/gdk-pixbuf-query-loaders" "$libs"/gdk-pixbuf-2.0/2.10.0/loaders/libpixbufloader-svg.so \
        > "$app/usr/lib/loaders.cache"
    sed -i 's|^".*/\(libpixbufloader-svg.so\)"|"\1"|' "$app/usr/lib/loaders.cache"
    grep -q '^"libpixbufloader-svg.so"' "$app/usr/lib/loaders.cache"
fi
{
    cat <<'RUN'
#!/bin/sh
here=${APPDIR:-$(dirname "$(readlink -f "$0")")}
export PATH="${PATH:-/usr/bin:/bin}:$here/usr/libexec"
RUN
    # Links and files open through the portal: a browser started by us would inherit these variables.
    [ -z "$window" ] || cat <<'RUN'
export XDG_DATA_DIRS="$here/usr/share:${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
export GDK_PIXBUF_MODULE_FILE="$here/usr/lib/loaders.cache" GIO_MODULE_DIR="$here/usr/lib/gio" GDK_DEBUG=portals
RUN
    echo "exec \"\$here/usr/bin/$bin\" \"\$@\""
} > "$tools/AppRun"
chmod +x "$tools/AppRun"
# Inside a container there is no FUSE, and strip of an old distribution spoils new libraries.
APPIMAGE_EXTRACT_AND_RUN=1 NO_STRIP=1 "$tools/linuxdeploy-$LINUXDEPLOY" --appdir "$app" "$@" \
    --desktop-file "$dist/$id.desktop" --icon-file "$dist/$id.svg" --custom-apprun "$tools/AppRun" > "$tools/log" 2>&1 ||
    { cat "$tools/log" >&2; exit 1; }
[ -z "$(find "$app" -name 'tor' -o -name 'libevent*')" ] || { echo "tor got into the package" >&2; exit 1; }
image=$out/$bin-$VERSION-x86_64.AppImage
mksquashfs "$app" "$tools/image" -noappend -root-owned -comp zstd -no-progress -exit-on-error > /dev/null
cat "$tools/runtime-$RUNTIME" "$tools/image" > "$image"
rm "$tools/image"
chmod +x "$image"
(cd "$out" && sha256sum -- * > SHA256SUMS && cat SHA256SUMS)
