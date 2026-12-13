#!/bin/sh
set -eu

REPO="Dijkie85/agyr"
INSTALL_DIR="${AGYR_INSTALL_DIR:-$HOME/.local/bin}"
VERSION="${AGYR_VERSION:-}"

need_cmd() {
    if ! command -v "$1" >/dev/null 2>&1; then
        echo "Error: required command '$1' not found in PATH." >&2
        exit 1
    fi
}

need_cmd curl
need_cmd tar
need_cmd uname

OS="$(uname -s)"
ARCH="$(uname -m)"

case "$OS" in
    Linux)
        case "$ARCH" in
            x86_64|amd64) TARGET="x86_64-unknown-linux-gnu" ;;
            aarch64|arm64) TARGET="aarch64-unknown-linux-gnu" ;;
            *)
                echo "Error: unsupported Linux architecture: $ARCH" >&2
                exit 1
                ;;
        esac
        ;;
    Darwin)
        case "$ARCH" in
            arm64|aarch64) TARGET="aarch64-apple-darwin" ;;
            x86_64) TARGET="x86_64-apple-darwin" ;;
            *)
                echo "Error: unsupported macOS architecture: $ARCH" >&2
                exit 1
                ;;
        esac
        ;;
    *)
        echo "Error: unsupported operating system: $OS (agyr supports Linux and macOS)." >&2
        exit 1
        ;;
esac

if [ -z "$VERSION" ]; then
    VERSION="$(curl -fsSL --proto '=https' --tlsv1.2 \
        --connect-timeout 10 --max-time 30 \
        -H "Accept: application/vnd.github+json" \
        -H "User-Agent: agyr-installer" \
        "https://api.github.com/repos/${REPO}/releases/latest" \
        | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' \
        | head -n 1)"
    if [ -z "$VERSION" ]; then
        echo "Error: failed to determine the latest release tag from GitHub." >&2
        exit 1
    fi
fi

ASSET="agyr-${VERSION}-${TARGET}.tar.gz"
BASE_URL="https://github.com/${REPO}/releases/download/${VERSION}"

TMP_DIR="$(mktemp -d)"
cleanup() {
    rm -rf "$TMP_DIR"
}
trap cleanup EXIT INT TERM

echo "Downloading ${ASSET}..."
curl -fsSL --proto '=https' --tlsv1.2 --connect-timeout 10 --max-time 60 \
    -H "User-Agent: agyr-installer" \
    "${BASE_URL}/${ASSET}" -o "${TMP_DIR}/${ASSET}"
curl -fsSL --proto '=https' --tlsv1.2 --connect-timeout 10 --max-time 30 \
    -H "User-Agent: agyr-installer" \
    "${BASE_URL}/checksums.txt" -o "${TMP_DIR}/checksums.txt"

EXPECTED_SHA="$(awk -v asset="$ASSET" '
    $0 !~ /^[[:space:]]*#/ && NF >= 2 {
        name = $2
        sub(/^\*/, "", name)
        sub(/^\.\//, "", name)
        if (name == asset) {
            print tolower($1)
            exit
        }
    }
' "${TMP_DIR}/checksums.txt")"

if [ -z "$EXPECTED_SHA" ]; then
    echo "Error: checksums.txt does not contain an entry for ${ASSET}." >&2
    exit 1
fi

if command -v sha256sum >/dev/null 2>&1; then
    ACTUAL_SHA="$(sha256sum "${TMP_DIR}/${ASSET}" | awk '{print tolower($1)}')"
elif command -v shasum >/dev/null 2>&1; then
    ACTUAL_SHA="$(shasum -a 256 "${TMP_DIR}/${ASSET}" | awk '{print tolower($1)}')"
else
    echo "Error: neither sha256sum nor shasum found to verify download integrity." >&2
    exit 1
fi

if [ "$ACTUAL_SHA" != "$EXPECTED_SHA" ]; then
    echo "Error: SHA-256 checksum mismatch for ${ASSET}." >&2
    echo "  expected: ${EXPECTED_SHA}" >&2
    echo "  actual:   ${ACTUAL_SHA}" >&2
    exit 1
fi

echo "Verified SHA-256 checksum."
tar -xzf "${TMP_DIR}/${ASSET}" -C "$TMP_DIR" agyr
chmod 0755 "${TMP_DIR}/agyr"

if ! "${TMP_DIR}/agyr" --version >/dev/null 2>&1; then
    echo "Error: the prebuilt binary cannot execute on this system (for example, musl or an older glibc)." >&2
    echo "Build from source instead: cargo install --git https://github.com/${REPO}" >&2
    exit 1
fi

mkdir -p "$INSTALL_DIR"
TMP_BIN="${INSTALL_DIR}/.agyr.install.$$"
cp "${TMP_DIR}/agyr" "$TMP_BIN"
chmod 0755 "$TMP_BIN"
mv -f "$TMP_BIN" "${INSTALL_DIR}/agyr"

echo "Installed agyr ${VERSION} to ${INSTALL_DIR}/agyr"

case ":${PATH}:" in
    *":${INSTALL_DIR}:"*) ;;
    *)
        echo ""
        echo "Note: ${INSTALL_DIR} is not in your PATH. Add it to your shell profile:"
        echo "  export PATH=\"${INSTALL_DIR}:\$PATH\""
        ;;
esac
