#!/usr/bin/env bash
set -euo pipefail

cd -- "$(dirname -- "${BASH_SOURCE[0]}")"

for tool in cargo rustc cc python3 tar pkg-config; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        printf 'Missing build tool: %s. Run this script in the configured development container.\n' "$tool" >&2
        exit 1
    fi
done

if [[ "$(uname -s)" != Linux || -n "${CARGO_BUILD_TARGET:-}" ]]; then
    printf 'This script builds a native Linux release; unset CARGO_BUILD_TARGET.\n' >&2
    exit 1
fi
if ! pkg-config --exists xkbcommon fontconfig sqlite3; then
    printf 'Install the xkbcommon, Fontconfig and SQLite development packages.\n' >&2
    exit 1
fi

cargo build --release -p xsftp --locked "$@"
target_dir="$(cargo metadata --no-deps --format-version 1 --locked | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
release_dir="$target_dir/release"
host_target="$(rustc -vV | sed -n 's/^host: //p')"
archive="$target_dir/xsftp-linux-$host_target.tar.gz"
staging_dir="$(mktemp -d "$target_dir/.xsftp-package.XXXXXX")"
trap 'rm -rf -- "$staging_dir"' EXIT
install -m755 packaging/linux/install.sh "$staging_dir/install.sh"
install -Dm644 packaging/linux/dev.xsftp.desktop "$staging_dir/share/applications/dev.xsftp.desktop"
install -Dm644 crates/xsftp-app/assets/icon.png "$staging_dir/share/icons/hicolor/256x256/apps/dev.xsftp.png"
tar -czf "$staging_dir/xsftp.tar.gz" -C "$release_dir" xsftp -C "$PWD" LICENSES/syntax-highlighting.txt -C "$staging_dir" install.sh share
mv -f -- "$staging_dir/xsftp.tar.gz" "$archive"
printf 'Linux release: %s/xsftp\nArchive: %s\n' "$release_dir" "$archive"
