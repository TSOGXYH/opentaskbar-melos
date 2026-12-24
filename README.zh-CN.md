# OpenTaskbar-Melos

结合 **[OpenTaskbar](https://github.com/alztrk/opentaskbar)**（Rust + DirectComposition + GPUI 高性能悬浮任务栏）与 **[Melos](https://github.com/Yourkaikai/Melos)**（.NET 10 WPF + HLSL 质感音乐播放器）的一体化 Windows 10/11 桌面定制整合版。

> **核心升级**：
> 1. **Melos 原生共享内存托管**：保留 Melos 完整特性（3D 圆柱歌词、水波纹音量轮、28 套 Focus 着色器、15+ 播放器适配），并自动暂停 OpenTaskbar 内置重复媒体/歌词/封面轮询，极致省资源、零跨进程 `SetParent` 卡顿。
> 2. **自由独立胶囊布局（FreeCapsules）**：任务栏各模块默认拆分为独立悬浮胶囊（开始按钮、应用栏、Melos 音乐、系统组件、托盘/回收站），**按住 `Alt + 鼠标左键` 即可沿任务栏轨道自由拖拽任意胶囊位置**；胶囊之间的空白区域原生穿透点击（`HTTRANSPARENT`）。
> 3. **原生流畅灵动岛 & 零开销彻底关闭**：重构为固定 HWND 包络尺寸（展开/收起/切页动画不再逐帧调用 `SetWindowPos`），按显示器刷新率 VSync 顺滑驱动；关闭灵动岛开关后立即销毁窗口管理器并停止相关后台监控，做到真正零开销。

---

## 快速下载与使用（Windows 10/11 x64）

### 方式一：单文件独立版（强烈推荐，下载打开即用）
1. 前往本仓库 [Releases 页面](https://github.com/TSOGXYH/opentaskbar-melos/releases) 下载：
   - **`OpenTaskbar-Melos-win-x64.exe`**（内置完整 Melos 音乐播放器与运行时）
   - `SHA256SUMS.txt`（可选校验完整性）
2. 将单个 `.exe` 放到任意位置，**双击直接运行**：
   - 无需解压、无需安装 .NET 运行时；
   - 默认自动启用 **自由独立胶囊（FreeCapsules）** 布局；
   - 首次运行会在后台静默将内置 Melos 运行时释放并缓存至 `%LOCALAPPDATA%\OpenTaskbar\melos-runtime\`（任务栏界面秒出无卡顿），之后每次启动直接复用缓存；
   - 右键任务栏或托盘图标即可打开设置或退出（退出会自动关闭托管的 Melos 并恢复原 Windows 任务栏）；
   - 也支持命令行参数：`OpenTaskbar-Melos-win-x64.exe --settings`（打开设置）与 `OpenTaskbar-Melos-win-x64.exe --restore`（恢复系统原生任务栏）。

### 方式二：便携目录版（可选备选）
- 下载 `OpenTaskbar-Melos-win-x64-portable.zip` 解压到任意目录后运行 `OpenTaskBar.exe`，内置辅助脚本：
  - `OpenTaskbar-Settings.cmd`：打开设置界面（`--settings`）。
  - `Restore-Windows-Taskbar.cmd`：一键恢复系统原生 Windows 任务栏（`--restore`）。

---

## 核心功能与操作说明

### 1. 自由独立胶囊（FreeCapsules）
- 设置路径：**设置 → 任务栏 → 自由胶囊与 Melos 音乐栏**（或在 **主题 / 显示器** 页面选择外壳风格「自由独立胶囊」）。
- **拖拽自由定位**：按住 **`Alt` + 鼠标左键** 拖动任意胶囊（包括 Melos 音乐胶囊）沿任务栏方向自由移动，松开自动保存位置与锚点，并实时防重叠避让。
- **可调参数**：
  - 「将每个组件拆分为独立胶囊」开关
  - 「胶囊间距」（`2–64 DIP`）
  - 「重置胶囊位置」按钮
- **空白点击穿透**：胶囊之间透明间隙返回 `HTTRANSPARENT`，完全不遮挡桌面和底部窗口点击。

### 2. Melos 音乐播放器托管模式
- 通过 1024 字节无锁 Seqlock 共享内存表 `Local\OpenTaskbar.MelosBridge.v1` 与 `OpenTaskbar.MelosSlotChanged` / `OpenTaskbar.MelosDesiredExtent` 窗口消息双向同步位置、DPI、深浅色主题、动画开关及自动隐藏状态。
- 当托管模式开启时，OpenTaskbar 会暂停内置 `"media"` 模块的 SMTC / 歌词 / 封面与音频轮询，避免双倍 CPU/内存开销。
- 当 OpenTaskbar 不可用或未运行时，Melos 可无缝回退吸附至系统原任务栏 `Shell_TrayWnd`。
- 设置路径：**设置 → 任务栏 → 自由胶囊与 Melos 音乐栏** 可控制：
  - 「使用 Melos 音乐播放器」开关
  - 「随 OpenTaskbar 自动启动 Melos」开关
  - 「Melos 胶囊宽度」（`140–520 DIP`）

### 3. 灵动岛重构（固定包络 + 彻底关闭）
- **零 `SetWindowPos` 抖动**：启动即分配固定大小 HWND 包络，所有展开、收起、切页动画均通过 DirectComposition 变换在固定窗口内居中完成，彻底消除高频缩放卡顿。
- **精确点击穿透**：非胶囊区域通过 `WM_NCHITTEST` 返回 `HTTRANSPARENT`，绝不吞噬下方窗口鼠标事件。
- **彻底关闭零开销**：关闭 `dynamic_island_enable` 后，启动时不创建管理器、运行期实时关闭时立即调用 `destroy_all()` 释放 HWND 并停止对应监听。

---

## 仓库结构

```text
opentaskbar-melos/
├── crates/                              # OpenTaskbar Rust 工作空间（核心、UI、设置、主程序）
│   ├── opentaskbar-core/src/settings/
│   │   └── capsule_layout.rs            # 自由胶囊轨道求解器与 Melos 配置持久化
│   ├── opentaskbar-app/src/dock/
│   │   ├── melos_bridge.rs              # Win32 共享内存发布端与 Melos 进程生命周期托管
│   │   ├── dynamic_island/              # 固定 HWND 包络灵动岛与彻底关闭生命周期
│   │   └── ...                          # FreeCapsules 渲染、拖拽、穿透命中测试
│   └── opentaskbar-settings/            # GPUI 设置面板（自由胶囊 / Melos 控制项）
├── melos/                               # Melos (.NET 10 WPF) 源码及共享内存宿主适配
│   └── src/AFMediaBar/Classes/Services/Taskbar/
│       └── OpenTaskbarHostBridge.cs     # 安全托管版 Seqlock 共享内存读取器
└── .github/workflows/ci-and-release.yml # Windows x64 一体化构建、测试与发布流水线
```

---

## 从源码构建（Windows x64）

```powershell
# 1. 构建并校验 OpenTaskbar（Rust 1.100）
cargo fmt --all -- --check
cargo xtask gate locale
cargo xtask gate source
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo build --locked --release --bin OpenTaskBar

# 2. 构建并发布 Melos（.NET 10 SDK）
Set-Location .\melos
pwsh -NoProfile -File .\tools\verify-architecture.ps1
dotnet restore .\src\AFMediaBar.slnx -r win-x64
dotnet build .\src\AFMediaBar.slnx -c Release --no-restore -p:ContinuousIntegrationBuild=true -p:BuildInParallel=false
dotnet test .\tests\AFMediaBar.Layout.Tests\AFMediaBar.Layout.Tests.csproj -c Release --no-build --no-restore
dotnet publish .\src\AFMediaBar\AFMediaBar.csproj -c Release -r win-x64 --self-contained true --no-restore -p:ContinuousIntegrationBuild=true -p:BuildInParallel=false -o .\artifacts\publish
pwsh -NoProfile -File .\installer\verify-native-runtime.ps1 -PublishDir .\artifacts\publish
```

---

## 致谢与开源许可

本项目整合自以下优秀开源项目，并分别保留各自原始许可证文件：
- **OpenTaskbar**（`alztrk/opentaskbar`）：[MIT License](LICENSE)
- **Melos**（`Yourkaikai/Melos`）：[GNU General Public License v3.0](melos/COPYING)（另附原始 [LICENSE](melos/LICENSE)）
