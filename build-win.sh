#!/usr/bin/env bash
set -euo pipefail

cd -- "$(dirname -- "${BASH_SOURCE[0]}")"

for tool in cargo rustc clang llvm-lib llvm-rc; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        printf 'Missing build tool: %s. Run this script in the configured development container.\n' "$tool" >&2
        exit 1
    fi
done

export XWIN_CACHE_DIR="${XWIN_CACHE_DIR:-$PWD/target/windows-build-tools}"
mkdir -p -- "$XWIN_CACHE_DIR"

# cargo-xwin cannot replace a dangling symlink left by another environment.
for tool in clang-cl lld-link llvm-ar llvm-lib; do
    cached_tool="$XWIN_CACHE_DIR/$tool"
    if [[ -L "$cached_tool" && ! -e "$cached_tool" ]]; then
        printf 'Removing stale build tool link: %s\n' "$cached_tool"
        rm -- "$cached_tool"
    fi
done

# C code compiled by build scripts (aws-lc, ring, sqlite) picks /MT or /MD from
# the crt-static flag in .cargo/config.toml, but cargo does not rebuild it when
# that flag changes. Rebuild it once so no object still links the dynamic CRT.
crt_marker="$XWIN_CACHE_DIR/static-crt.done"
if [[ ! -e "$crt_marker" ]]; then
    cargo clean --release --target x86_64-pc-windows-msvc -p aws-lc-sys -p ring -p libsqlite3-sys
    : > "$crt_marker"
fi

exec cargo xwin build --release --target x86_64-pc-windows-msvc -p xsftp --locked "$@"
