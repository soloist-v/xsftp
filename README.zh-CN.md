<p align="center">
  <img src="crates/xsftp-app/assets/icon.png" alt="" width="88" height="88">
</p>

<h1 align="center">xsftp</h1>

<p align="center"><a href="README.md">English</a> · <strong>简体中文</strong></p>

<p align="center">面向 Linux 和 Windows 的原生桌面文件传输客户端。</p>
<p align="center">在双栏工作区管理本地与远程文件，排队传输，在当前目录打开本地或 SSH 终端。</p>

![深色双栏工作区，左侧为本地项目，右侧为 SFTP 目录，底部为三条上传记录](docs/screenshots/workspace.png)

## 功能

- **连接与浏览**：支持 SFTP、FTP 和显式 FTPS。SFTP 支持密码和 SSH 私钥认证，常用连接可保存为会话。
- **双栏工作区**：每栏可打开多个标签页，独立浏览目录。窗口、文件标签页和会话可在重启后恢复。
- **传输队列**：支持本地与远程之间的上传和下载，以及远程会话之间的传输。可查看速度、进度和预计剩余时间，并暂停、继续或重试任务。
- **内置工具**：直接编辑本地或远程文本文件，支持行号和随主题切换的语法高亮，每个文件独立一个编辑器窗口。多选文件后点击「编辑文本」可同时打开；重复打开同一文件会切回已有编辑器。从本地目录打开终端，或从 SFTP 目录打开 SSH 终端。本地终端在 Unix 上使用用户的 shell，在 Windows 上使用 PowerShell 和 ConPTY。还可查看远端 Linux 的 CPU、内存、磁盘和网络状态。

## 界面截图

**SSH 终端** · 在远程目录中打开终端，与本地文件列表并排使用。

![左侧浏览本地文件，右侧的 SSH 终端列出刚上传的示例文件](docs/screenshots/terminal.png)

**会话管理** · 搜索已保存的连接，直接打开文件浏览器或 SSH 终端。

![浅色主题下的会话管理窗口，列出本地、SFTP 和 FTP 会话](docs/screenshots/sessions.png)

截图取自 Linux 上的临时兼容构建，使用演示文件和本地回环 SFTP 服务。

## 开始使用

1. 点击顶部的 **会话 → 新建会话**，填写协议、服务器地址和认证信息。
2. 在会话列表点击 **打开文件**，将连接打开到当前分栏。另一栏可以保留本地目录，也可以打开另一个远程会话。
3. 从来源分栏选中文件并复制，在目标目录粘贴。底部的 **传输** 面板会显示任务状态和进度。

会话、主题、已保存的工作区和传输记录会保存在数据目录中。可用 `XSFTP_DATA` 指定独立的数据目录。

界面支持 **简体中文、English、日本語、한국어、Français 和 Español**。在 **设置 → 语言** 中选择并保存，重启 xsftp 后生效。默认跟随系统语言，未匹配时使用英语。文件名、自定义会话和主题名称以及终端输出保留原文。

## 源码构建

安装较新的稳定版 Rust 工具链，在 xsftp 仓库根目录运行构建命令。Cargo 使用仓库中的 `Cargo.lock`，从固定提交的 zgui fork 获取桌面界面依赖和其中的 `fontique`。 [zgui fork](https://github.com/soloist-v/zgui)

### Linux

需要 C 编译器、`pkg-config`、Python 3、`tar`，以及 Fontconfig、xkbcommon、Wayland 和 SQLite 的开发包。

```bash
cargo xtask build --target linux
./dist/linux/install.sh
~/.local/bin/xsftp
```

以 x86-64 为例，发布压缩包为 `dist/linux/xsftp-linux-x86_64-unknown-linux-gnu.tar.gz`。默认目标为 Linux，也可以运行 `cargo xtask build`，或用 `distrobox enter fedora-dev -- cargo xtask build` 在开发容器中构建。

下载发布包后，在解压目录中运行 `./install.sh` 即可为当前用户安装。安装脚本将程序放入 `~/.local/bin`，注册应用菜单和任务栏图标，桌面资源遵循 `XDG_DATA_HOME`。更新后重新运行安装脚本即可，安装脚本需要 Python 3。

运行原生版需要系统图形驱动以及相应的系统库。有可用的 Wayland 连接时优先使用 Wayland。需要在 X11 或 XWayland 上运行时，可用 `env -u WAYLAND_DISPLAY -u WAYLAND_SOCKET ZGUI_PLATFORM=winit ./dist/linux/xsftp`。

### Windows

在已配置 `cargo-xwin`、Clang 和 LLVM 工具的 Linux 环境下交叉编译。

```bash
cargo xtask build --target windows
```

产物为 `dist/windows/xsftp.exe`。

安装两套构建依赖后，运行 `cargo xtask build --target all` 可构建两个平台的版本，产物分别放入 `dist/linux/` 和 `dist/windows/`。

## 项目结构

| 目录 | 职责 |
| --- | --- |
| [`crates/xsftp-app`](crates/xsftp-app) | zgui 原生桌面界面 |
| [`crates/xsftp-core`](crates/xsftp-core) | 会话、文件系统、任务调度和 SQLite 存储 |
| [`crates/xsftp-sftp`](crates/xsftp-sftp) | SFTP 客户端与自适应传输调度 |
| [`crates/dioxus-terminal`](crates/dioxus-terminal) | 终端状态、渲染和键盘输入处理 |

仍可使用 `cargo run -p xsftp --no-default-features --features legacy` 构建并运行旧版 Dioxus 界面。两个前端同时运行时，请用 `XSFTP_DATA` 为各自指定数据目录。

## 许可证

工作区的 Cargo 清单声明使用 MIT。第三方许可说明见 [语法高亮](LICENSES/syntax-highlighting.txt)和 [旧版前端的 libxdo](LICENSES/libxdo.txt)。
