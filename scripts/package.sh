#!/usr/bin/env bash
# Puts the release build into packages, in target/packages.
#   scripts/package.sh [target triple]
# Needs cargo-about, and on Linux also nfpm. Windows uses Git's bash.
set -euo pipefail
root=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)
target=${1:-$(rustc -vV | sed -n 's/^host: //p')}
version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)
arch=${target%%-*}
built="$root/target/$target/release"
out="$root/target/packages"
stage="$out/stage-$target"
mkdir -p "$out"
# An empty folder each time, so that nothing old gets into a package.
rm -rf "${stage:?}"
mkdir -p "$stage"

cargo build --release --locked --manifest-path "$root/Cargo.toml" --target "$target" \
    -p mustercode-cli -p mustercode-window

documents() {
    mkdir -p "$1"
    cp "$root/LICENSE" "$root/NOTICE" "$1/"
    cargo about generate --workspace --locked --target "$target" \
        --manifest-path "$root/Cargo.toml" -c "$root/about.toml" "$root/about.hbs" \
        -o "$1/THIRD-PARTY.txt"
    # They come with a package that does not name their licence.
    { printf '\n%s\nIcons\n\n' "$(printf '=%.0s' {1..80})"; cat "$root/packaging/LICENSE-LUCIDE"; } \
        >>"$1/THIRD-PARTY.txt"
}

case $target in
*-linux-*)
    install -Dm755 -t "$stage/bin" "$built/mustercode" "$built/mustercode-window"
    install -Dm644 -t "$stage/share/applications" "$root/packaging/linux/mustercode.desktop"
    icons="$stage/share/icons/hicolor"
    install -Dm644 "$root/packaging/icon.svg" "$icons/scalable/apps/mustercode.svg"
    install -Dm644 "$root/packaging/linux/icon-256.png" "$icons/256x256/apps/mustercode.png"
    documents "$stage/share/doc/mustercode"
    name="mustercode-$version-linux-$arch"
    tar -C "$stage" --transform "s,^\.,$name," --owner=0 --group=0 -czf "$out/$name.tar.gz" .
    case $arch in x86_64) package_arch=amd64 ;; aarch64) package_arch=arm64 ;; *) package_arch=$arch ;; esac
    for kind in deb rpm archlinux; do
        env -C "$stage" VERSION=$version ARCH=$package_arch \
            nfpm package --config "$root/packaging/linux/nfpm.yaml" --packager "$kind" --target "$out"
    done
    ;;
*-apple-*)
    app="$stage/Mustercode.app/Contents"
    mkdir -p "$app/MacOS" "$app/Resources" "$stage/icon.iconset"
    cp "$built/mustercode" "$built/mustercode-window" "$app/MacOS/"
    sed "s/VERSION/$version/" "$root/packaging/macos/Info.plist" >"$app/Info.plist"
    for size in 16 32 128 256 512; do
        icon="$stage/icon.iconset/icon_${size}x${size}"
        sips -z $size $size "$root/packaging/icon.png" --out "$icon.png" >/dev/null
        sips -z $((size * 2)) $((size * 2)) "$root/packaging/icon.png" --out "$icon@2x.png" >/dev/null
    done
    iconutil -c icns "$stage/icon.iconset" -o "$app/Resources/mustercode.icns"
    rm -r "$stage/icon.iconset"
    documents "$app/Resources"
    # Without an Apple account this only says that the files belong together.
    codesign --force --deep --sign "${SIGNING_IDENTITY:--}" "$stage/Mustercode.app"
    ln -s /Applications "$stage/Applications"
    hdiutil create -quiet -ov -volname Mustercode -srcfolder "$stage" -format UDZO \
        "$out/mustercode-$version-macos-$arch.dmg"
    ;;
*-windows-*)
    cp "$built/mustercode.exe" "$built/mustercode-window.exe" "$stage/"
    documents "$stage"
    # MSYS would turn arguments that begin with "/" into paths.
    MSYS2_ARG_CONV_EXCL='*' "${ISCC:-/c/Program Files (x86)/Inno Setup 6/ISCC.exe}" /Qp "/DVersion=$version" \
        "/DStage=$(cygpath -w "$stage")" "/O$(cygpath -w "$out")" \
        "$(cygpath -w "$root/packaging/windows/mustercode.iss")"
    ;;
*)
    echo "no packages for $target yet" >&2
    exit 1
    ;;
esac
ls -l "$out"
