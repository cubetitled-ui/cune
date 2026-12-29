#!/usr/bin/env bash
# Install cune into a prefix. Default: $HOME/.local
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PREFIX="${PREFIX:-$HOME/.local}"
DO_BUILD=1

usage() {
    cat <<'EOF'
Usage: ./install.sh [options]

Options:
  --prefix DIR   Install prefix (default: $PREFIX or ~/.local)
  --no-build      Use already built release binaries
  -h, --help      Show this help

Installs:
  <prefix>/bin/cune
  <prefix>/bin/cunec
  <prefix>/lib/cune/libcune_rt.a
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --prefix)
            if [ "$#" -lt 2 ]; then
                echo "install.sh: --prefix needs a directory" >&2
                exit 2
            fi
            PREFIX="$2"
            shift 2
            ;;
        --prefix=*)
            PREFIX="${1#*=}"
            shift
            ;;
        --no-build)
            DO_BUILD=0
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "install.sh: unknown option '$1'" >&2
            usage >&2
            exit 2
            ;;
    esac
done

if [ "$DO_BUILD" -eq 1 ]; then
    "$ROOT/build.sh"
fi

BIN_DIR="$PREFIX/bin"
LIB_DIR="$PREFIX/lib/cune"
mkdir -p "$BIN_DIR" "$LIB_DIR"

install -m 0755 "$ROOT/compiler/target/release/cunec" "$BIN_DIR/cunec"
install -m 0755 "$ROOT/cune/target/release/cune" "$BIN_DIR/cune"
install -m 0644 "$ROOT/runtime/target/release/libcune_rt.a" "$LIB_DIR/libcune_rt.a"

echo "==> installed:"
echo "    $BIN_DIR/cune"
echo "    $BIN_DIR/cunec"
echo "    $LIB_DIR/libcune_rt.a"
echo "==> version:"
"$BIN_DIR/cune" --version
"$BIN_DIR/cunec" --version

case ":$PATH:" in
    *":$BIN_DIR:"*) ;;
    *)
        echo "note: $BIN_DIR is not in PATH"
        echo "      add: export PATH=\"$BIN_DIR:\$PATH\""
        ;;
esac
