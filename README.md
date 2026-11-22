# FeatherDock

<p align="center">
  <img src="assets/featherdock-256.png" width="96" height="96" alt="FeatherDock icon">
</p>

<h3 align="center">A tiny, GPU-composited, Agent-aware dock and app drawer for Windows.</h3>

<p align="center">
  <strong>Rust</strong> · <strong>DirectComposition</strong> · <strong>Direct2D</strong> · <strong>D3D11</strong> · <strong>Win32</strong> · <strong>Agentic Dock</strong>
</p>

<p align="center">
  <img alt="Windows" src="https://img.shields.io/badge/Windows-10%2B-2f80ed?style=for-the-badge&logo=windows">
  <img alt="Rust" src="https://img.shields.io/badge/Rust-2021-df6b35?style=for-the-badge&logo=rust">
  <img alt="License" src="https://img.shields.io/badge/License-MIT-35a46b?style=for-the-badge">
</p>

<p align="center">
  <img src="docs/images/dock.png" width="760" alt="FeatherDock 主条">
</p>

FeatherDock 是一个为 Windows 打造的**超轻量原生任务栏 / Dock**，也是面向多 AI Agent 工作流的 **Agentic Dock**。它用 Rust 直接写在系统原生图形栈上（DirectComposition + Direct2D + D3D11），不依赖 Electron 或 WebView，没有常驻轮询与后台扫描服务，静止时 CPU 零消耗。

除了经典 Dock 体验（图标悬停放大、运行窗口按应用归组与 DWM 实时缩略图预览、文件夹 Stack、全局命令面板 `Ctrl+Alt+Space`、程序抽屉与分页控制中心）和 6 种可与配色自由解耦的 Dock 形态样式外，FeatherDock 在右侧内建了 **AI Agent 专属工作区**：把 `Antigravity`、`Codex`、`dsh`（如 DeepSeek Harness）等 Agent 的多窗口与多任务会话聚合成一处，用克制的状态灯、等待提醒和悬停会话卡让你一眼看清哪个 Agent 正在运行、哪个在等你确认、点一下直接跳回对应会话。

## Agent 工作区（Agentic Dock）

FeatherDock 主条按三段式分区组织，把普通应用、运行窗口与 AI Agent 自然隔开：

```text
[Start] [Drawer] [常规固定应用] | [普通运行窗口] ‖ [Agent 区] [Overflow?] [Control]
```

- **同 Agent 聚合与独立分区**：首批内置支持 `antigravity`、`codex`、`dsh`（非标准可执行名可在 `featherdock.toml` 显式声明 `kind = "agent"`）。同一 Agent 的固定入口、多开窗口与后台会话聚合成单个槽位；Agent 区为空时自动隐藏，窄屏溢出时优先保留 `Waiting` / `Error` / `Running` 等活跃 Agent。
- **状态优先级与克制视觉反馈**：状态聚合优先级固定为 `Waiting > Error > Running > Done > Idle`：
  - `Waiting`：琥珀状态点与计数角标，首次进入且目标不在前台时轻弹提醒一次；若只有一个 `Waiting` 会话，点击图标直接跳转。
  - `Error`：柔红状态点，异常状态不漏报。
  - `Running`：薄荷状态点与轻流光（仅主条可见且未开启减少动画时运行，无轮询）。
  - `Done`：未读完成提示点，精确聚焦到对应会话窗口后自动消警。
- **悬停会话卡与精确可达**：悬停 Agent 图标展开会话详情卡，按优先级列出各会话标题、状态摘要与 `cwd` 工作目录（支持滚轮滚动与「查看全部」）。点击会话卡或图标时，校验 HWND / PID / 进程实例身份并聚焦目标窗口（失败时自动回退到可信窗口），或通过白名单 `deep_link`（`antigravity://`、`codex://`、`dsh://`、`vscode://`、`cursor://`）唤醒。
- **双轨接入（Track A + Track B）**：
  - **Track A（零配置窗口识别）**：自动识别支持的 Agent 窗口，并在详情卡明确标注「仅识别窗口」，绝不猜测或伪造任务进度。
  - **Track B（任务事件 / 原子会话文件）**：支持 `FeatherDock.exe --agent-event`（`WM_COPYDATA`）与 `%LOCALAPPDATA%\FeatherDock\agent-sessions\*.json`（内核目录事件监听 + 原子重命名），提供 `instance` + 单调 `seq` 顺序仲裁、PID 退出监听与 Tombstone 防复活，确保旧事件或已退出进程不会覆盖新状态。
  - 完整协议与现成 PowerShell 适配器示例见 [examples/agent-adapters/README.md](examples/agent-adapters/README.md)。

## Highlights

- **Agentic Dock 工作区**：右侧独立 Agent 分区、多会话状态聚合、Waiting 计数角标/轻提醒、悬停会话详情卡与 Track A / Track B 双轨接入
- **样式与配色解耦**：`dock_style`（悬浮胶囊、极简顶线、分段浮岛、底部托台、独立键帽、Win11 流体）与 `theme`（暖瓷玻璃、紧凑、纯色、macOS、高对比）正交组合，配合 Windows 11 `HostBackdrop` 真背景模糊
- **原生 GPU 合成**：DirectComposition + Direct2D + D3D11 + DirectWrite，静止时零重绘
- **Dock 动效**：悬停放大、微光背板与按下反馈、点击弹跳、自动隐藏滑入滑出、全屏/最大化时收起（全屏游戏免打扰）
- **程序抽屉**使用实底卡片和紧凑图标网格，支持拼音搜索、右键固定、移除与自定义分类。「新建分类」固定在底部。
- **低资源策略**：抽屉扫描结果按 TTL 和桌面签名缓存，目录事件与 WinEvent 驱动，没有常驻后台扫描器
- **窗口体验**：运行窗口按应用归组，悬停按需生成 DWM 实时缩略图预览
- **文件夹 Stack**：点击固定文件夹时按需读取目录，展示轻量打开菜单
- **命令面板**：`Ctrl+Alt+Space` 全拼/首字母搜索固定项、运行窗口、桌面程序和 Agent 会话；空查询可直接查看待处理事项
- **控制中心**：主音量滑块、音频输入输出切换、Wi-Fi 刷新与连接、蓝牙设备状态、输入法切换与电量时间
- **固定项自修复**：WindowsApps 版本目录更新或唯一 exe 变化时安全自修复路径
- **自适应布局与安全**：主条溢出“更多应用”保护、独立进程 Shell 图标提取、异常退出 watchdog 恢复任务栏与桌面图标
- **单文件发布**：`build.ps1` 产出仓库根目录唯一入口 `FeatherDock.exe`

## 截图

程序抽屉把桌面上的程序按你自己分的类列出来。可以拖动图标归类，右键能固定到 Dock、移除，或新建 / 重命名分类。`此电脑`、`回收站`、`控制面板` 这些也一并收了进来。

右键程序，选择「放入分类」可在原位打开分类列表，当前分类带勾选标记。选择「返回上一级」或按 `←`、`Esc` 回到应用菜单。

<p align="center">
  <img src="docs/images/drawer.png" width="300" alt="程序抽屉">
</p>

悬停一个正在运行的窗口，弹出它的实时缩略图：

<p align="center">
  <img src="docs/images/thumbnail.png" width="600" alt="窗口缩略图预览">
</p>

控制中心放了音量、网络 / 蓝牙 / 输入法，以及电量和时间：

<p align="center">
  <img src="docs/images/control-center.png" width="340" alt="控制中心">
</p>

## Build And Run

默认「暖瓷玻璃」使用象牙暖白底色、暖灰文字和薄荷状态提示。程序抽屉与控制中心使用实底，遮住背景内容。支持的 Windows 11 系统可为主 Dock 等玻璃界面启用 DWM HostBackdrop，按实际圆角和展开动画裁剪。系统关闭透明效果、高对比模式、远程会话或材质不可用时，玻璃界面使用更实的底色。

现有 `theme = "glass"` 配置自动使用新外观；其它四种预设仍可在设置中选择。项目需求与 Agent 协作规则见 [AGENTS.md](AGENTS.md)，下一步计划见 [PLAN.md](PLAN.md)，最新审查与验证结果见 [REVIEW.md](REVIEW.md)。

可执行文件不提交到仓库。运行构建脚本后，最终产物会收敛到仓库根目录的单个 `FeatherDock.exe`：

```powershell
.\build.cmd          # 构建 release 并生成根目录 FeatherDock.exe
.\build.cmd -Run     # 构建后立即启动
.\build.cmd -Clean   # 先 cargo clean，再从零构建
.\build.cmd -Verify  # 格式、Clippy、测试通过后再构建 release
.\build.cmd -Verify -Stage # 只将新版暂存到 outputs/pending，不替换或启动当前版本
```

规则很简单：需要分发或日常运行时，只运行根目录的 `FeatherDock.exe`。`target\` 下的 exe 只是 cargo 构建缓存。

## Usage

Dock 常用交互：

- 悬停图标会放大，点击固定项目会启动或激活它。
- 点击运行窗口项目会激活对应窗口；同一应用的多个窗口会归为一组。
- 悬停运行窗口可显示 DWM 缩略图预览。
- 点击文件夹固定项会展开 Stack 菜单；菜单打开时才读取该目录。
- 按 `Ctrl+Alt+Space` 打开命令面板，搜索固定项、运行窗口、桌面程序和 Agent 会话。空查询优先显示跨 Agent 待办与「处理下一个待办」；输入会话标题、Agent、`running` / `question` / `error` / `done`、项目名或工作目录可找到对应会话。
- 设置中的“布局与快捷键…”可修改或禁用搜索热键；全屏应用期间热键不会打开搜索。
- Agent 会话卡右侧显示 `running`、`question`、`error`、`done`、`idle` 和相对时间。默认只保留最近 30 分钟的空闲历史；活动会话、未读完成提醒和窗口行不受时间窗限制。可在“布局与快捷键… → Agent 空闲历史”选择 30 分钟、1 小时、6 小时、24 小时或全部。
- Agent 会话卡的 `待确认` / `已完成` 行可点“知道了”，保留历史但清除提醒；“清除”会移除对应任务会话并保存版本化清除标记，较新的 Agent 事件仍可重新建立该会话。
- 右键会话可跳转会话、知道了、清除；会话提供工作目录时也可打开/复制目录。右键 Agent 图标可批量“全部已知”或“清除已完成”；批量已知不会忽略异常或正在运行的任务。
- 固定项可直接拖拽排序；Shift+单击启动新实例。拖文件到固定应用上可选择用它打开、固定新项目，或使用支持的图片替换图标。
- 左侧 Start 按钮打开 Windows 开始菜单，右侧 Control 按钮打开 FeatherDock 控制中心。
- 右键最右侧 Control（滑杆）按钮可直接打开设置；也可运行 `FeatherDock.exe --settings`。
- 控制中心首页显示音量百分比和设备状态。声音、网络、蓝牙、输入法、电池与电源内页统一从左上返回，也支持 `Esc`。选择需要密码的 Wi-Fi 后可在网络页内输入并连接。
- 音频页可切换活动设备；网络页可刷新并连接 Wi-Fi；蓝牙页和输入法页提供设备/输入法状态与系统设置入口。
- Windows 右下角通知区域里的 FeatherDock 小图标右键菜单，以及设置窗口，都可切换常驻 / 自动隐藏、任务栏显示策略、Dock 样式与配色、桌面图标隐藏和抽屉按钮。

Agent 工作区：

- 悬停 Agent 图标可打开会话详情卡，查看时间窗内会话的状态、进展摘要、工作目录与运行窗口；超过首屏行数时支持滚轮滚动或通过底部入口查看全部。DSH 内部子 Agent 会聚合到主会话，不再重复占行。
- 点击 Agent 图标时，若当前只有一个 `Waiting` 会话会直接跳转；多会话或状态展开时打开/聚焦会话卡；空闲或单窗口状态直接启动或激活对应窗口；`Shift+单击` 可打开新实例。
- 可通过事件协议或原子会话文件接入实时任务状态（如 `codex-notify-adapter.ps1`、`send-agent-event.ps1`、`write-session-file.ps1`），参见 [examples/agent-adapters/README.md](examples/agent-adapters/README.md)。

程序抽屉：

- 点击 Dock 上的应用抽屉按钮打开桌面程序列表。
- 抽屉会扫描用户桌面、OneDrive 桌面和公共桌面上的程序/快捷方式，并自动加入 `此电脑`、`回收站`、`控制面板`。
- 右键程序可打开、固定到 Dock、移除该程序或放入分类。
- 拖拽程序可调整分类位置；右键空白处可新建分类、恢复已移除项目或刷新程序列表。
- 抽屉扫描结果缓存在 `%APPDATA%\FeatherDock\drawer-cache.tsv`，正常打开不会反复遍历 Shell namespace。

添加 Dock 固定项：

- 从 Explorer 拖入应用、快捷方式、文件、文件夹或图片。
- 在 Windows 右下角 FeatherDock 小图标的右键菜单中选择 `添加文件或应用...` 或 `添加文件夹...`。
- 从程序抽屉右键程序，选择 `固定到 Dock`。

## Configuration

固定项配置：

```text
%APPDATA%\FeatherDock\featherdock.toml
```

示例：

```toml
[[item]]
label = "Chrome"
app = "chrome.exe"

[[item]]
label = "Pictures"
path = "C:\\Users\\User\\Pictures"

[[item]]
label = "Photo"
path = "C:\\Images\\photo.png"

[[item]]
label = "Tool"
path = "C:\\Tools\\tool.exe"
icon = "C:\\Tools\\tool.ico"

# 非标准可执行名的 Agent 可显式归入右侧 Agent 区：
[[item]]
label = "DeepSeek Harness"
path = "C:\\Path\\To\\DeepSeek Harness.exe"
kind = "agent"
agent = "dsh"
```

Dock 行为设置：

```text
%APPDATA%\FeatherDock\settings.toml
```

支持项包括：

- `dock_mode = "always" | "autohide"`
- `taskbar_mode = "show" | "autohide" | "hidden"`
- `hide_on_fullscreen = true | false`
- `hide_on_maximized = true | false`
- `drawer_enabled = true | false`
- `hide_desktop_icons = true | false`
- `theme = "glass" | "compact" | "solid" | "macos" | "contrast"`
- `dock_style = "pill" | "hairline" | "islands" | "shelf" | "tiles" | "fluent"`
- `agent_zone_enabled = true | false`（是否启用右侧 Agent 分区与会话卡）
- `agent_shimmer = true | false`（Running Agent 图标微流光，受 `reduce_motion` 约束）
- `agent_bounce_waiting = true | false`（Agent 新进入 Waiting 且不在前台时轻跳提醒一次）
- `agent_history_minutes = 30`（空闲历史显示时间窗；推荐 `30` / `60` / `360` / `1440`，`0` 表示全部；活动与未读完成始终显示）
- `icon_size = 24..80`、`magnification = 100..220`（百分比）、`bottom_gap = 0..32`
- `opacity = 10..100`（玻璃底色不透明度）、`preview_delay_ms = 0..1500`
- `monitor = 0`（跟随主屏）或 Windows 显示器编号；断开时自动回退主屏
- `search_hotkey = 0..3`（禁用、Ctrl+Alt+Space、Alt+Space、Ctrl+Alt+Q）
- `follow_system = false`、`reduce_motion = false`、`intellihide = false`

程序抽屉自定义：

```text
%APPDATA%\FeatherDock\drawer.toml
```

`drawer.toml` 保存用户分类和被移除的抽屉项目；移除只影响抽屉显示，不删除真实快捷方式或应用。

固定项启动时会检查保存的路径。对于版本化 WindowsApps 路径或同目录下只有一个可执行文件的失效路径，FeatherDock 会尝试更新配置；无法安全判断时会保留原配置，避免误指向其它程序。

## Run / Quit Safely

正常退出请使用托盘菜单“退出 FeatherDock”，或从命令行请求主窗口优雅关闭：

```powershell
.\FeatherDock.exe --quit
```

如果曾经按进程名强制结束过 `FeatherDock.exe`，主进程和 watchdog 可能会被同时杀掉。此时可运行一次恢复命令，让 FeatherDock 根据 guard 文件恢复任务栏，并重新显示桌面图标：

```powershell
.\FeatherDock.exe --restore-system
```

不要用 `Stop-Process -Name FeatherDock` / `taskkill /IM FeatherDock.exe` 作为常规关闭方式；watchdog 是同一个 exe 的守护模式，按镜像名强杀会把守护进程一起结束。

## Build From Source

要求：

- Windows 10 或更新版本
- Rust stable toolchain
- `rust-toolchain.toml` 中固定的 Windows GNU target

`build.ps1` 会通过 `scripts\dev-env.ps1` 自动准备当前进程的开发环境：若存在同级 `Dock-build-tools\` 会优先使用，否则自动查找已安装的 `stable-x86_64-pc-windows-gnu` 工具链并加入进程 `PATH`（无需修改系统环境变量、注册表或 PowerShell 配置文件）。GNU linker 的临时文件保存在忽略的 `outputs\tool-temp\` 中，手动运行 `cargo clean` 也不会删掉该目录。
`build.cmd` 调用同一个构建脚本，并仅为子进程启用脚本运行，不更改电脑的执行策略。
发布时会将最终 `FeatherDock.exe` 的文件完整性设为 Medium（若当前目录缺少 `WRITE_OWNER` 权限导致 `icacls /setintegritylevel M` 拒绝访问，会自动校验当前进程为 Medium+ 且文件不含 `Low`/`Untrusted` 标签），避免沙箱工作目录继承的 Low 标记导致托盘注册、用户缓存写入失败。

手动使用 Cargo 时，可运行 `scripts\dev-shell.cmd` 打开已准备好的开发终端。
如果当前 PowerShell 允许本地脚本，也可直接运行：

```powershell
.\scripts\dev-env.ps1
cargo --version
rustc --version
```

如需使用放在其他位置的独立工具链，可传入 `-ToolRoot <目录>`。目录结构应与
`Dock-build-tools\` 一致。首次在其他机器编译仍需下载 `Cargo.lock` 中的依赖。

发布构建（推荐，产出唯一的 `FeatherDock.exe`）：

```powershell
.\build.cmd            # = cargo build --release + 收敛成根目录单个 exe
.\build.cmd -Clean     # 先 cargo clean，再从零构建
```

开发期的常用 cargo 命令：

```powershell
cargo build
cargo test
cargo build --release
```

> 注意：直接用 `cargo build` / `cargo run` 会在 `target\` 下生成临时 exe。需要最终运行或分发的 exe 时，请用 `build.ps1`。

本项目通过 `.cargo/gnu-linker.cmd` 定位 Rustup 自带的 GNU linker，并将
`windows` crate 固定在 `0.58`，以使用预构建 import libraries，避免依赖本机
`dlltool` 或 `as` 的状态。应用图标资源使用预生成的 `assets/featherdock.res.o` 链接进 Windows 可执行文件。

应用图标采用折纸收纳设计：`assets/featherdock-artwork.png` 保存原稿，
`assets/featherdock.svg` 提供干净的透明圆角边界，`featherdock-256.png` 用于预览。
`featherdock.ico` 包含 16、24、32、48、64、128、256 像素版本。
修改 ICO 后，需要同步更新预编译资源（普通构建仍不依赖资源编译器）：

```powershell
python scripts/build-icon-resource.py
# 若 CVTRES 不在默认 .NET Framework 目录，使用 --cvtres 指定其路径。
```

抽屉会将低分辨率 Shell 图标等比放大到统一的图标区域；提取阶段会裁去过大的透明
留白，避免 256 像素画布中只有一小块图案。普通图标的边距和宽高比保持不变。
图标缓存会实际检查目录能否写入；临时目录不可写时，依次尝试本地应用数据目录和
EXE 旁的 `outputs\`。每个实例使用独立目录，正常退出时清理；失败会写入诊断日志。

## Project Layout

| Path | Purpose |
| --- | --- |
| `src/main.rs` | Win32 window、DPI、消息循环、输入、托盘和全局状态 |
| `src/agent_state.rs` | Agent 识别、任务事件、状态聚合、顺序与生命周期 |
| `src/agent_popup.rs` | Agent 会话详情卡、滚动、点击跳转和版本化右键操作 |
| `src/dock.rs` | Dock 布局、放大曲线、自动隐藏和动画 easing |
| `src/render.rs` | Direct2D 绘制多种 Dock 形态外壳、悬停背板、状态指示、图标与矢量按钮 |
| `src/graphics.rs` | D3D11、DXGI、Direct2D、DirectComposition、图标 bitmap |
| `src/apps.rs` | 内置按钮、默认应用、运行窗口和固定项合并 |
| `src/command_palette.rs` | `Ctrl+Alt+Space` 命令面板和按需入口搜索 |
| `src/folder_stack.rs` | 文件夹固定项的按需 Stack 菜单 |
| `src/theme.rs` | Dock 形态（`DockStyle`）、配色与弹层材质（`ThemePreset`）及 Agent 状态色板 |
| `src/drawer.rs` | 程序抽屉窗口、开合动画、右键菜单、拖拽分类 |
| `src/drawer_layout.rs` | 抽屉分类布局、命中测试和 drop target 计算 |
| `src/drawer_input.rs` | 分类名称输入弹窗 |
| `src/desktop_scan.rs` | Shell 桌面枚举、系统入口、抽屉缓存和启动逻辑 |
| `src/categories.rs` | 抽屉分类、隐藏项和 `drawer.toml` 持久化 |
| `src/control_center.rs` | 分页控制中心、音频/网络/蓝牙/输入法交互和页面动画 |
| `src/sysctl.rs` | Windows 音频设备、Wi-Fi、蓝牙、输入法、电量和时间系统接口 |
| `src/settings.rs` | `settings.toml` 设置模型 |
| `src/settings_window.rs` | 原生设置窗口 |
| `src/taskbar.rs` | Windows 任务栏 show / autohide / hidden 策略 |
| `src/window_preview.rs` | DWM 窗口缩略图预览 |
| `src/windows_list.rs` | WinEvent 驱动的运行窗口分组 |
| `src/desktop_icons.rs` | Windows 桌面图标显示/隐藏 |
| `src/watchdog.rs` | 进程异常退出后的任务栏和桌面图标恢复守护 |
| `src/icons.rs` | WIC 图片缩略图、Shell 图标和 PIDL 图标提取 |
| `assets/` | 应用图标和 Windows resource 资源 |
| `examples/agent-adapters/` | Track B Agent 事件接入示例脚本与协议说明 |
| `AGENTS.md` / `PLAN.md` / `REVIEW.md` | 需求与协作规则、下一步计划、最新审查结果三个固定入口 |
| `docs/images/` | README 截图 |
| `build.ps1` | 唯一的发布构建脚本，产出根目录单个 `FeatherDock.exe` |

## Verification

Windows CI 会执行：

- `cargo fmt --all -- --check`
- `cargo check --all-targets`
- `cargo test`
- `cargo clippy --all-targets -- -D warnings`
- `cargo build --release`

本地重新发布可运行 `build.ps1 -Verify`，它会先执行格式、测试和 Clippy 检查，再构建并在仓库根目录
生成唯一的 `FeatherDock.exe`。`target\`、`.codex-target-*` 和其它 Cargo 输出都只是可删除的中间缓存，不是运行入口。

## License

MIT. See [LICENSE](LICENSE). Third-party license notices are in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
