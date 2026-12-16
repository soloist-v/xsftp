#!/usr/bin/env bash
set -euo pipefail

bundle_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
if [[ "$(uname -s)" != Linux ]]; then
    printf 'This installer is for Linux.\n' >&2
    exit 1
fi
if [[ $# -ne 0 ]]; then
    printf 'Usage: %s\nInstalls xsftp for the current user; no sudo required.\n' "$0" >&2
    exit 1
fi
for tool in install python3; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        printf 'Missing installation tool: %s\n' "$tool" >&2
        exit 1
    fi
done
if [[ ! -x "$bundle_dir/xsftp" || ! -f "$bundle_dir/share/applications/dev.xsftp.desktop" ]]; then
    printf 'Run install.sh from an extracted Linux release or dist/linux after building.\n' >&2
    exit 1
fi

data_dir="${XDG_DATA_HOME:-$HOME/.local/share}"
bin_dir="$HOME/.local/bin"
applications="$data_dir/applications"
icon_theme="$data_dir/icons/hicolor"
mkdir -p -- "$bin_dir" "$applications"
temporary="$(mktemp "$bin_dir/.xsftp.XXXXXX")"
trap 'rm -f -- "$temporary"' EXIT
install -m755 -- "$bundle_dir/xsftp" "$temporary"
mv -f -- "$temporary" "$bin_dir/xsftp"
install -Dm644 -- "$bundle_dir/share/icons/hicolor/256x256/apps/dev.xsftp.png" "$icon_theme/256x256/apps/dev.xsftp.png"
install -Dm644 -- "$bundle_dir/LICENSES/syntax-highlighting.txt" "$data_dir/licenses/xsftp/syntax-highlighting.txt"

# Exec values have both desktop-entry string escaping and argument quoting.
# Pass paths as arguments so shell metacharacters stay literal.
python3 - "$bundle_dir/share/applications/dev.xsftp.desktop" "$bin_dir/xsftp" "$applications/dev.xsftp.desktop" <<'PY'
from pathlib import Path
import sys

template, executable, destination = sys.argv[1:]

def quote(argument):
    escaped = ''.join('\\' + c if c in '\\"`$' else c for c in argument)
    escaped = escaped.replace('%', '%%').replace('\\', '\\\\')
    escaped = escaped.replace('\n', '\\n').replace('\r', '\\r').replace('\t', '\\t')
    return '"' + escaped + '"'

command = quote(executable)
if '%' in executable or '=' in executable:
    # Launchers can reject these in argv[0]. Keep the path in a literal argument;
    # the fixed shell command only expands that argument, without evaluating it.
    command = '/bin/sh -c ' + quote('exec "$0"') + ' ' + command
entry = Path(template).read_text(encoding='utf-8')
entry = entry.replace('Exec=xsftp\n', 'Exec=' + command + '\n')
Path(destination).write_text(entry, encoding='utf-8')
PY

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$applications" || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q -f -t "$icon_theme" || true
fi
if command -v kbuildsycoca6 >/dev/null 2>&1; then
    kbuildsycoca6 >/dev/null 2>&1 || true
fi
printf 'Installed: %s/xsftp\nDesktop entry: %s/dev.xsftp.desktop\n' "$bin_dir" "$applications"
