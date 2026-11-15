#!/usr/bin/env bash
set -euo pipefail

cd -- "$(dirname -- "${BASH_SOURCE[0]}")"

if [[ ! -f ../zgui/crates/zgui/Cargo.toml || ! -f ../zgui/vendor/fontique/Cargo.toml ]]; then
    printf 'The native build needs the zgui checkout at ../zgui.\n' >&2
    exit 1
fi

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
tar -czf "$archive" -C "$release_dir" xsftp -C "$PWD" LICENSES/syntax-highlighting.txt
printf 'Linux release: %s/xsftp\nArchive: %s\n' "$release_dir" "$archive"
