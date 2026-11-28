# FeatherDock

<p align="center">
  <img src="assets/featherdock-256.png" width="96" height="96" alt="FeatherDock icon">
</p>

<h3 align="center">Windows 下的超轻量原生 macOS 桌面美化与 Agentic Dock</h3>

<p align="center">
  <strong>Rust</strong> · <strong>DirectComposition</strong> · <strong>Direct2D</strong> · <strong>D3D11</strong> · <strong>Win32</strong> · <strong>Agentic Dock</strong>
</p>

<p align="center">
  <img alt="Windows" src="https://img.shields.io/badge/Windows-10%2B-2f80ed?style=for-the-badge&logo=windows">
  <img alt="Rust" src="https://img.shields.io/badge/Rust-2021-df6b35?style=for-the-badge&logo=rust">
  <img alt="License" src="https://img.shields.io/badge/License-MIT-35a46b?style=for-the-badge">
</p>

<p align="center">
  <img src="docs/images/dock.png" width="820" alt="FeatherDock 主条（特性示意）">
</p>

FeatherDock 是为 Windows 10+ 打造的**超轻量原生 Dock**，也是面向多 AI Agent 工作流的 **Agentic Dock**。它完全基于 Rust 与系统原生图形栈（Win32 + DirectComposition + Direct2D + D3D11）构建，不引入 Electron 或 WebView，静止时零轮询、零重绘、零 CPU 占用。

除了 macOS 质感的玻璃 Dock、悬停放大、抛物线冷启动弹跳、平滑 Genie 最小化/还原动效和右侧原生废纸篓外，FeatherDock 还在右侧集成了一套克制的 **AI Agent 工作区**：将 `Antigravity`、`Codex`、`dsh` 等 Agent 的窗口与任务会话聚合在单一入口，用低噪状态灯和悬停会话卡让你一眼看清运行进度与待确认事项，一键直达对应窗口或工作区。

---

## 核心亮点

- **原生零负担图形管线**：DirectComposition + Direct2D + D3D11 + DirectWrite 全 GPU 合成；事件驱动（WinEvent / Shell 通知 / 目录事件），静止时零轮询；全屏游戏与全屏视频期间彻底隐身免打扰。
- **macOS 质感与解耦外观**：支持 `pill`、`hairline`、`islands`、`shelf`、`tiles`、`fluent` 六种形态与 `glass`（暖瓷玻璃）、`compact`、`solid`、`macos`、`macos-dark`、`contrast` 六种配色自由组合；Windows 11 下启用 `HostBackdrop` 真背景模糊，支持跟随系统深浅色与可选 Squircle 统一图标底板。
- **与 macOS 对齐的流畅动效**：冷启动应用时图标按重力抛物线持续弹跳（窗口出现后平稳落地），已打开的后台窗口零延迟直接聚焦；最小化与还原通过无注入真实窗口截图 + 56 梯形投影 Direct2D Genie S 型过渡与 `DwmFlush()` 同步交接，消除原生动画碰撞与闪烁。
- **Agentic Dock 工作区**：独立右侧 Agent 分区，状态按 `Waiting > Error > Running > Done > Idle` 聚合，支持「知道了」、持久化「清除」、空闲历史时间窗、防休眠与跨 Agent 待办队列。
- **完整日常效率套件**：实底程序抽屉（拼音/首字母检索与拖拽分类）、分页控制中心（音量/亮度/媒体播放/系统浅深色/勿扰/音频/网络/蓝牙/输入法/电源）与微状态提示点、`Ctrl+Alt+Space` 玻璃化 Spotlight 搜索与表达式计算器、文件夹 Stack、DWM 实时缩略图预览、右侧原生废纸篓与系统托盘面板唤出。
- **安全隔离与异常恢复**：Shell 图标提取在独立助手进程中执行，防止第三方扩展拖垮主程序；异常退出后由同一 EXE 的 watchdog 自动恢复系统任务栏与桌面图标。

---

## 特性展示

> 以下配图为产品特性与界面示意。

### 1. macOS 质感、Genie 动效与废纸篓

<p align="center">
  <img src="docs/images/genie-animation.png" width="760" alt="macOS Genie 最小化与还原动效（特性示意）">
</p>

- **Genie 最小化 / 还原**：捕获真实窗口并保留 Windows 11 圆角与有界 LRU 快照缓存，在无所有者透明 GPU 合成层上投影为 56 个共享边界的余弦 S 型梯形，配合 `DwmFlush()` 与作用域内原生动画抑制实现平滑收放。
- **冷启动弹跳与后台切回**：点击未启动应用时图标以物理抛物线规律弹跳，新窗口就绪后平滑落回基线；切回后台非最小化窗口直接瞬间聚焦，不弹出多余遮罩。
- **右侧原生废纸篓**：事件驱动监听回收站空/满状态，支持拖放文件移入回收站、左键打开与右键清空。

### 2. Agentic Dock 工作区

主条采用三段式分区布局，将日常应用、运行窗口、AI Agent 与系统控制自然隔离：

```text
[Start] [Drawer] [常规固定应用] | [普通运行窗口] ‖ [Agent 区] [Overflow?] [系统托盘] [Control] [Trash]
```

<p align="center">
  <img src="docs/images/agent-workspace.png" width="760" alt="Agent 工作区与悬停会话卡（特性示意）">
</p>

| 状态 | 优先级 | 视觉提示与交互 |
| --- | --- | --- |
| `Waiting` | 1（最高） | 琥珀状态点与计数角标，首次进入且不在前台时轻弹提醒；单等待会话时点击直接跳转 |
| `Error` | 2 | 柔红状态点，异常状态不遗漏、不静默批量消除 |
| `Running` | 3 | 薄荷状态点与低亮度流光（静止主条可见时运行），支持自动防系统休眠 |
| `Done` | 4 | 未读完成点，精确激活对应会话窗口或点击「知道了」后消除 |
| `Idle` | 5 | 静止图标，按 `agent_history_minutes` 时间窗收纳历史记录 |

- **双轨接入**：**Track A** 自动识别支持的应用窗口（标注「仅识别窗口」，不猜测进度）；**Track B** 支持 `FeatherDock.exe --agent-event`（`WM_COPYDATA`）与 `%LOCALAPPDATA%\FeatherDock\agent-sessions\*.json` 原子文件事件（详见 [examples/agent-adapters/README.md](examples/agent-adapters/README.md)）。
- **精确可达与低噪管理**：悬停展开会话卡（显示 `[项目名]`、`cwd` 与相对时间，支持滚轮与「查看全部」），点击/右键校验窗口与进程身份后精准跳转；支持逐条「知道了 / 清除」以及 Agent 右键「全部已知 / 清除已完成」。

### 3. 程序抽屉、控制中心与效率面板

<p align="center">
  <img src="docs/images/panels.png" width="760" alt="程序抽屉与控制中心（特性示意）">
</p>

- **程序抽屉**：随主题变化的实底卡片与紧凑图标网格，按列宽自动换行完整显示应用名；支持拼音搜索、分类拖拽归类、原位两页「放入分类」菜单，以及桌面快捷方式增量缓存。
- **控制中心**：首页展示主音量滑块、防休眠开关与设备状态，提供声音、网络（含密码输入直连）、蓝牙、输入法、电池与电源五个统一内页。
- **命令面板 & 预览**：`Ctrl+Alt+Space` 呼出命令面板搜索应用、运行窗口与 Track B 会话（空查询直接展示跨 Agent 待办队列与「处理下一个待办」）；悬停运行应用显示 DWM 实时缩略图（支持中键直接关闭窗口并原位刷新）；点击固定文件夹按需展开 Stack 菜单。

---

## 常用交互与安全退出

| 操作 | 行为 |
| --- | --- |
| **左键单击** | 启动固定项 / 激活后台窗口 / 前台单窗最小化 / 最小化窗口 Genie 还原 |
| **中键 / `Shift + 左键`** | 直接启动应用新实例；在 DWM 预览缩略图上中键直接关闭对应窗口 |
| **悬停** | 图标放大；运行窗口弹出 DWM 预览；Agent 图标弹出多会话详情卡 |
| **右键** | 窗口操作、固定/取消固定、Agent 批量「全部已知/清除已完成」、Start 按钮打开任务管理器、Control 按钮打开设置、废纸篓清空 |
| **拖拽** | 固定项同区内拖拽排序；拖文件到应用图标打开或替换图标；拖文件到废纸篓移入回收站 |
| **`Ctrl + Alt + Space`** | 打开全局命令面板（全拼/首字母搜索应用与 Agent 会话） |
| **Control 按钮滚轮** | 鼠标悬停右侧 Control 图标时滚轮直接调节系统主音量 |

正常退出或异常恢复请使用命令行参数（勿按映像名 `taskkill /IM FeatherDock.exe` 强杀，以免同时终止守护进程）：

```powershell
.\FeatherDock.exe --quit            # 优雅退出
.\FeatherDock.exe --settings        # 直接打开设置窗口
.\FeatherDock.exe --restore-system  # 异常结束后的任务栏与桌面图标恢复
```

---

## 配置说明

配置文件位于 `%APPDATA%\FeatherDock\`，也可直接通过界面设置调整并实时预览：

<details>
<summary>查看 <code>featherdock.toml</code>（固定项）与 <code>settings.toml</code>（行为设置）参考</summary>

### 固定项配置（`featherdock.toml`）

```toml
[[item]]
label = "Chrome"
app = "chrome.exe"

[[item]]
label = "Pictures"
path = "C:\\Users\\User\\Pictures"

[[item]]
label = "Tool"
path = "C:\\Tools\\tool.exe"
icon = "C:\\Tools\\tool.ico"

# 非标准可执行名的 Agent 可显式归入右侧 Agent 区
[[item]]
label = "DeepSeek Harness"
path = "C:\\Path\\To\\DeepSeek Harness.exe"
kind = "agent"
agent = "dsh"
```

### 行为与外观配置（`settings.toml`）

- **布局与模式**：`dock_mode = "always" | "autohide"`、`taskbar_mode = "show" | "autohide" | "hidden"`、`hide_on_fullscreen`、`hide_on_maximized`、`intellihide`、`monitor = 0`
- **视觉与形态**：`theme = "glass" | "compact" | "solid" | "macos" | "macos-dark" | "contrast"`、`dock_style = "pill" | "hairline" | "islands" | "shelf" | "tiles" | "fluent"`、`follow_system`、`uniform_icon_tiles`、`opacity = 10..100`
- **尺寸与动效**：`icon_size = 24..80`、`magnification = 100..220`、`bottom_gap = 0..32`、`preview_delay_ms = 0..1500`、`launch_animation = true | false`、`reduce_motion = false`
- **系统与抽屉**：`drawer_enabled`、`trash_enabled`、`hide_desktop_icons`、`search_hotkey = 0..3`（禁用 / `Ctrl+Alt+Space` / `Alt+Space` / `Ctrl+Alt+Q`）
- **Agent 工作区**：`agent_zone_enabled`、`agent_shimmer`、`agent_bounce_waiting`、`agent_history_minutes = 30`（`0` 为全部历史）、`agent_keep_awake`、`do_not_disturb`

`drawer.toml` 保存程序抽屉的自定义分类与隐藏状态，不会修改系统原有快捷方式。

</details>

---

## 从源码构建

环境要求：Windows 10+、Rust stable toolchain 与 `x86_64-pc-windows-gnu` target（由 `rust-toolchain.toml` 与 `.cargo/config.toml` 固定）。

```powershell
.\build.cmd                 # 构建 release 并生成根目录唯一的 FeatherDock.exe
.\build.cmd -Run            # 构建后立即启动
.\build.cmd -Verify         # 先执行 fmt、严格 Clippy 与全部单元测试，通过后再构建 release
.\build.cmd -Verify -Stage  # 完整验证并仅暂存到 outputs\pending\FeatherDock.exe
```

> 分发和日常运行统一使用仓库根目录产出的 `FeatherDock.exe`；`target\` 与 `outputs\` 仅为构建缓存与暂存目录，不纳入版本控制。更多项目约束、后续规划与验证记录见 [AGENTS.md](AGENTS.md)、[PLAN.md](PLAN.md) 与 [REVIEW.md](REVIEW.md)。

## License

MIT. See [LICENSE](LICENSE). Third-party notices are in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
