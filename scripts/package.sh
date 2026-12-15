#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
cargo build --release --locked
mkdir -p dist
case "$(uname -s)" in
  Linux)
    case "$(uname -m)" in
      x86_64) arch=x86_64 ;;
      aarch64) arch=aarch64 ;;
      *) exit 1 ;;
    esac
    staging=$(mktemp -d)
    trap 'rm -rf -- "$staging"' EXIT
    mkdir -p "$staging/rusfty"
    install -m 755 target/release/rusfty scripts/install-linux.sh "$staging/rusfty/"
    install -m 644 assets/icon.svg "$staging/rusfty/rusfty.svg"
    tar -C "$staging" -cJf "dist/rusfty-linux-$arch.tar.xz" rusfty
    if [[ -n "${APPIMAGETOOL:-}" ]]; then
      app="$staging/Rusfty.AppDir"
      mkdir -p "$app"
      install -m 755 target/release/rusfty "$app/AppRun"
      install -m 644 assets/icon.svg "$app/rusfty.svg"
      cat > "$app/rusfty.desktop" <<'DESKTOP'
[Desktop Entry]
Type=Application
Name=Rusfty
Exec=rusfty
Icon=rusfty
Categories=AudioVideo;Audio;Player;
Terminal=false
DESKTOP
      ARCH="$arch" APPIMAGE_EXTRACT_AND_RUN=1 "$APPIMAGETOOL" "$app" "dist/rusfty-linux-$arch.AppImage"
      install -m 755 scripts/install-linux.sh dist/
      install -m 644 assets/icon.svg dist/rusfty.svg
    fi
    ;;
  Darwin)
    install -m 755 target/release/rusfty "dist/rusfty-macos-$(uname -m)"
    install -m 755 scripts/install-macos.sh dist/
    install -m 644 assets/rusfty.icns dist/
    ;;
  *) printf 'Plataforma indisponível para este script.\n' >&2; exit 1 ;;
esac
