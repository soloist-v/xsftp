# xsftp

xsftp 的默认桌面前端使用 zgui。文件浏览器和传输队列使用虚拟列表，标签页保留各自的目录和终端状态。文本编辑器和服务器监控使用可调整大小的原生窗口。编辑器根据文件名识别常见编程语言和配置格式，语法颜色随主题切换。会话、主题、已保存的工作区和传输记录继续使用原来的数据库；也可以通过 `XSFTP_DATA` 指定数据目录。

源码构建要求 `zgui` 和 `xsftp` 放在同一父目录，Cargo 会直接使用本地 `../zgui`，包括该工作区的 `vendor/fontique`。当前 zgui 工作区基于 `80baa3c7`，包含编辑器文字着色接口。编译 Linux 版还需要 C 编译器、`pkg-config`、Fontconfig、xkbcommon 和 SQLite 的开发包。

语法定义和解析库的许可见 [LICENSES/syntax-highlighting.txt](LICENSES/syntax-highlighting.txt)。

## Linux

在配置好的 `fedora-dev` 容器中构建，产物可以直接在 host 运行：

```bash
distrobox enter fedora-dev -- ./build-linux.sh
./target/release/xsftp
```

分发包是 `target/xsftp-linux-x86_64-unknown-linux-gnu.tar.gz`。原生版无需 GTK、WebKitGTK 或 `libxdo`；目标系统仍需提供 Fontconfig、xkbcommon、SQLite，以及 zgui 所需的图形驱动。Linux 下有 Wayland 连接时优先使用 Wayland，必要时可用 `ZGUI_PLATFORM=x11` 启动。

## Windows

```bash
distrobox enter fedora-dev -- ./build-win.sh
```

输出为 `target/x86_64-pc-windows-msvc/release/xsftp.exe`，带有程序图标。

## 旧版前端

需要与旧界面对照时，可以使用 `cargo run -p xsftp --no-default-features --features legacy`。这个构建仍使用原有的 Dioxus 桌面依赖。请勿让两个前端同时使用同一个数据目录。
