#!/bin/sh

set -eu

version=""
sha_aarch64_apple_darwin=""
sha_x86_64_apple_darwin=""
sha_x86_64_unknown_linux_musl=""
sha_aarch64_unknown_linux_musl=""
output=""
repository="${COMMANDAGENT_HOMEBREW_REPOSITORY:-Kewton/CommandAgent}"

usage() {
    cat <<'EOF'
Usage: homebrew-formula.sh --version VERSION \
    --aarch64-apple-darwin SHA256 \
    --x86_64-apple-darwin SHA256 \
    --x86_64-unknown-linux-musl SHA256 \
    --aarch64-unknown-linux-musl SHA256 \
    [--output FILE]

Generate the commandagent Homebrew formula from the release archive SHA-256
checksums. The formula is written to FILE, or to standard output when no
--output is given.

  --version VERSION                   Release version such as 0.1.19 or v0.1.19
  --aarch64-apple-darwin SHA256       SHA-256 of the macOS arm64 archive
  --x86_64-apple-darwin SHA256        SHA-256 of the macOS x86_64 archive
  --x86_64-unknown-linux-musl SHA256  SHA-256 of the Linux x86_64 archive
  --aarch64-unknown-linux-musl SHA256 SHA-256 of the Linux aarch64 archive
  --output FILE                       Write the formula to FILE
  -h, --help                          Show this help
EOF
}

fail() {
    printf 'error: %s\n' "$1" >&2
    exit 1
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --version)
            [ "$#" -ge 2 ] || fail "--version requires a value"
            version=$2
            shift 2
            ;;
        --aarch64-apple-darwin)
            [ "$#" -ge 2 ] || fail "--aarch64-apple-darwin requires a checksum"
            sha_aarch64_apple_darwin=$2
            shift 2
            ;;
        --x86_64-apple-darwin)
            [ "$#" -ge 2 ] || fail "--x86_64-apple-darwin requires a checksum"
            sha_x86_64_apple_darwin=$2
            shift 2
            ;;
        --x86_64-unknown-linux-musl)
            [ "$#" -ge 2 ] || fail "--x86_64-unknown-linux-musl requires a checksum"
            sha_x86_64_unknown_linux_musl=$2
            shift 2
            ;;
        --aarch64-unknown-linux-musl)
            [ "$#" -ge 2 ] || fail "--aarch64-unknown-linux-musl requires a checksum"
            sha_aarch64_unknown_linux_musl=$2
            shift 2
            ;;
        --output)
            [ "$#" -ge 2 ] || fail "--output requires a file"
            output=$2
            shift 2
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            usage >&2
            fail "unknown option: $1"
            ;;
    esac
done

case "$version" in
    "") fail "version must not be empty" ;;
    v*) version=${version#v} ;;
esac
case "$version" in
    ""|*[!0-9A-Za-z.+-]*) fail "invalid release version: $version" ;;
esac

validate_checksum() {
    case "$2" in
        "") fail "$1 checksum must not be empty" ;;
        *[!0-9A-Fa-f]*) fail "$1 checksum must be hexadecimal" ;;
    esac
    [ "${#2}" -eq 64 ] || fail "$1 checksum must be 64 hexadecimal characters"
}

validate_checksum aarch64-apple-darwin "$sha_aarch64_apple_darwin"
validate_checksum x86_64-apple-darwin "$sha_x86_64_apple_darwin"
validate_checksum x86_64-unknown-linux-musl "$sha_x86_64_unknown_linux_musl"
validate_checksum aarch64-unknown-linux-musl "$sha_aarch64_unknown_linux_musl"

download_root="https://github.com/$repository/releases/download/v$version"
homepage="https://github.com/$repository"

formula() {
    cat <<EOF
class Commandagent < Formula
  desc "Local-first coding agent with verified minimal-loop and structured-plan workflows"
  homepage "$homepage"
  version "$version"
  license "MIT"

  on_macos do
    on_arm do
      url "$download_root/commandagent-$version-aarch64-apple-darwin.tar.gz"
      sha256 "$sha_aarch64_apple_darwin"
    end
    on_intel do
      url "$download_root/commandagent-$version-x86_64-apple-darwin.tar.gz"
      sha256 "$sha_x86_64_apple_darwin"
    end
  end

  on_linux do
    on_arm do
      url "$download_root/commandagent-$version-aarch64-unknown-linux-musl.tar.gz"
      sha256 "$sha_aarch64_unknown_linux_musl"
    end
    on_intel do
      url "$download_root/commandagent-$version-x86_64-unknown-linux-musl.tar.gz"
      sha256 "$sha_x86_64_unknown_linux_musl"
    end
  end

  def install
    bin.install "commandagent"
  end

  test do
    assert_match "commandagent", shell_output("#{bin}/commandagent --version")
  end
end
EOF
}

if [ -n "$output" ]; then
    formula > "$output"
else
    formula
fi
