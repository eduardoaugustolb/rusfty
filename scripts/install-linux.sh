#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")"
source_binary=${1:-./rusfty}
data=${XDG_DATA_HOME:-"$HOME/.local/share"}
bin="$data/rusfty/rusfty"
case "$data" in
  /*) ;;
  *) printf 'XDG_DATA_HOME deve ser absoluto.\n' >&2; exit 1 ;;
esac
# Desktop Entry Exec tem sua própria sintaxe de escape.
case "$data" in
  *[!a-zA-Z0-9._/\ -]*) printf 'Caminho incompatível com o atalho.\n' >&2; exit 1 ;;
esac
test -f "$source_binary"
test -f ./rusfty.svg
mkdir -p -- "$data/rusfty" "$data/applications" "$data/icons/hicolor/scalable/apps"
tmp=$(mktemp -d -- "$data/rusfty/.install.XXXXXXXX")
trap 'rm -rf -- "$tmp"' EXIT
install -m 755 -- "$source_binary" "$tmp/rusfty"
install -m 644 -- ./rusfty.svg "$tmp/rusfty.svg"
cat > "$tmp/rusfty.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=Rusfty
Exec="$bin" %F
Icon=rusfty
Categories=AudioVideo;Audio;Player;
Terminal=false
DESKTOP
mv -fT -- "$tmp/rusfty" "$bin"
mv -fT -- "$tmp/rusfty.svg" "$data/icons/hicolor/scalable/apps/rusfty.svg"
mv -fT -- "$tmp/rusfty.desktop" "$data/applications/rusfty.desktop"
if command -v xdg-user-dir >/dev/null; then
    desktop=$(xdg-user-dir DESKTOP)
    if [[ "$desktop" != "$HOME" && -d "$desktop" && ! -e "$desktop/rusfty.desktop" && ! -L "$desktop/rusfty.desktop" ]]; then
        install -m 755 -- "$data/applications/rusfty.desktop" "$desktop/rusfty.desktop"
    fi
fi
