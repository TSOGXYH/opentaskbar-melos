# OpenTaskbar-Melos v1.0.0

首个 **OpenTaskbar + Melos** 一体化整合便携版（Windows 10/11 x64）。

## 主要亮点
- **Melos 原生共享内存托管音乐胶囊**：完整保留 Melos 的 3D 圆柱歌词、水波纹音量轮、28 套 Focus 着色器及 15+ 播放器支持；通过无锁 Seqlock 共享内存 `Local\OpenTaskbar.MelosBridge.v1` 与 OpenTaskbar 实时同步槽位、DPI、深浅主题及自动隐藏状态，并自动暂停 OpenTaskbar 内置媒体轮询以节省资源。
- **自由独立胶囊（FreeCapsules）**：各任务栏模块默认拆分为独立悬浮胶囊，按住 `Alt + 鼠标左键` 即可沿任务栏自由拖拽定位并自动防重叠；胶囊之间的间隙支持原生 `HTTRANSPARENT` 点击穿透。
- **流畅灵动岛 & 彻底关闭**：重构为固定 HWND 包络尺寸（展开/收起/切页不再高频调用 `SetWindowPos`），视觉与命中测试居中同步；关闭灵动岛时销毁管理器并释放窗口资源，实现零开销。
- **25 语言完整本地化**：新增 10 个自由胶囊与 Melos 设置项并通过全部本地化与源策略校验。

## 下载与校验
- **`OpenTaskbar-Melos-win-x64.exe`（推荐，单文件打开即用）**：无需解压、无需安装 .NET 运行时，双击直接启动；首次运行会在后台静默将内置 Melos 运行时缓存至 `%LOCALAPPDATA%\OpenTaskbar\melos-runtime\`，后续启动直接复用。支持 `--settings` 打开设置与 `--restore` 恢复系统原生任务栏。
- `OpenTaskbar-Melos-win-x64-portable.zip`（可选便携目录版）：解压后双击 `OpenTaskBar.exe` 启动，含 `OpenTaskbar-Settings.cmd` 与 `Restore-Windows-Taskbar.cmd`（`--restore`）。
- `SHA256SUMS.txt`：单文件 EXE 与便携 ZIP 的 SHA-256 校验值。

## 许可说明
- OpenTaskbar：MIT License（`LICENSE-OpenTaskbar-MIT.txt`）
- Melos：GNU General Public License v3.0（`COPYING-Melos-GPLv3.txt`）
