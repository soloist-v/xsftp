<p align="center">
  <img src="crates/xsftp-app/assets/icon.png" alt="" width="88" height="88">
</p>

<h1 align="center">xsftp</h1>

<p align="center"><strong>English</strong> · <a href="README.zh-CN.md">简体中文</a></p>

<p align="center">A native desktop file transfer client for Linux and Windows.</p>
<p align="center">Browse local and remote files side by side, queue transfers, and open a local or SSH terminal in the current directory.</p>

![Dark dual-pane workspace with a local project, a remote SFTP directory, and three completed uploads](docs/screenshots/workspace.png)

## Features

- **Saved connections** support SFTP, FTP, and explicit FTPS. SFTP supports password and SSH private key authentication.
- **Dual-pane browsing** keeps each tab's directory independent. Windows, file browser tabs, and saved connections persist across restarts.
- **Transfer queue** handles uploads, downloads, and transfers between remote sessions. See progress, speed, and estimated time remaining, and pause, resume, or retry tasks.
- **Built-in tools** include a local and remote text editor with line numbers, theme-aware syntax highlighting, and a separate window for each file. Select multiple files and choose **Edit text** to open them together; reopening a file focuses its existing editor. Local and SSH terminals and a monitor for CPU, memory, disk, and network usage on remote Linux hosts are also included. Local terminals use your shell on Unix and PowerShell with ConPTY on Windows.

## Screenshots

**SSH terminal** · Open a shell in the remote directory next to your local files.

![Local file browser on the left and an SSH terminal listing the uploaded files on the right](docs/screenshots/terminal.png)

**Session manager** · Search saved connections and open a file browser or SSH terminal from the list.

![Session manager in the light theme showing local, SFTP, and FTP sessions](docs/screenshots/sessions.png)

The screenshots use a temporary Linux compatibility build, sample files, and a loopback SFTP server.

## Getting started

1. Open **Sessions (会话) → New session (新建会话)** in the toolbar. Enter the protocol, host, and authentication details.
2. Choose **Open files (打开文件)** to open the connection in the active pane. Use the other pane for a local directory or a second remote session.
3. Copy files from the source pane and paste them into the destination directory. The **Transfers (传输)** panel shows task status and progress.

The app stores sessions, themes, saved workspaces, and transfer history in its data directory. Set `XSFTP_DATA` to use a separate directory.

The interface supports **简体中文, English, 日本語, 한국어, Français, and Español**. Choose a language in **Settings → Language**, save, and restart xsftp to apply it. The default follows your system language, with English as the fallback. File names, custom session/theme names, and terminal output keep their original content.

## Building from source

Install a recent stable Rust toolchain and run the build commands from the xsftp repository root. Cargo uses the included `Cargo.lock` and fetches the desktop frontend and vendored `fontique` from the pinned zgui fork. [zgui fork](https://github.com/soloist-v/zgui)

### Linux

Install a C compiler, `pkg-config`, Python 3, `tar`, and the development packages for Fontconfig, xkbcommon, Wayland, and SQLite.

```bash
cargo xtask build --target linux
./dist/linux/install.sh
~/.local/bin/xsftp
```

On x86-64, the release archive is `dist/linux/xsftp-linux-x86_64-unknown-linux-gnu.tar.gz`. The default target is Linux, so you can also run `cargo xtask build` or `distrobox enter fedora-dev -- cargo xtask build`.

Run `./install.sh` from an extracted release to install it for your user. The installer places the binary in `~/.local/bin`, registers the application menu entry and taskbar icon, and respects `XDG_DATA_HOME` for desktop resources. Run it again after updating. Python 3 is required by the installer.

The native frontend requires system graphics drivers and runtime libraries. It prefers Wayland when available. To launch on X11 or XWayland, use `env -u WAYLAND_DISPLAY -u WAYLAND_SOCKET ZGUI_PLATFORM=winit ./dist/linux/xsftp`.

### Windows

Cross-compile from a Linux environment with `cargo-xwin`, Clang, and the LLVM tools installed.

```bash
cargo xtask build --target windows
```

The executable is written to `dist/windows/xsftp.exe`.

With both sets of build dependencies installed, run `cargo xtask build --target all` to build both releases and populate `dist/linux/` and `dist/windows/`.

## Project layout

| Directory | Purpose |
| --- | --- |
| [`crates/xsftp-app`](crates/xsftp-app) | Native desktop frontend built with zgui |
| [`crates/xsftp-core`](crates/xsftp-core) | Sessions, filesystem operations, task scheduling, and SQLite storage |
| [`crates/xsftp-sftp`](crates/xsftp-sftp) | SFTP client and adaptive transfer scheduler |
| [`crates/dioxus-terminal`](crates/dioxus-terminal) | Terminal state, rendering, and keyboard input |

To run the legacy Dioxus frontend, use `cargo run -p xsftp --no-default-features --features legacy`. When running both frontends at the same time, give each its own `XSFTP_DATA` directory.

## License

The workspace Cargo manifest declares the MIT license. Third-party notices cover [syntax highlighting](LICENSES/syntax-highlighting.txt) and [libxdo in the legacy frontend](LICENSES/libxdo.txt).
