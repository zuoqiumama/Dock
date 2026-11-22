# FeatherDock 审查与验证结果

本文件只保留**最新有效结论**和必要的验证边界，历史过程日志已归并清理。下次审查或发布直接更新对应小节，不再新增日期版审查文档；未完成待办统一记录在 `PLAN.md`。

## 当前构建与测试基线

- 根目录 `FeatherDock.exe` 为上一版，大小 **1,404,928 bytes**，SHA-256 `AF1E99C145C5A473CA82333AC3361E018843EA212BC3C61B8C45B6172010E62C`。
- 本批暂存产物 `outputs/pending/FeatherDock.exe` 大小 **1,405,440 bytes (1372 KiB)**，SHA-256 `A56FF485BFDC6CB644EE2F8B61EB4FA7C1C8E64192CD72236F7B9C61D70E829E`，与 release 编译产物一致，包含任务管理器菜单。
- `build.cmd -Verify -Stage` 通过格式检查、严格 Clippy、**300/300 项 Rust 测试**、release 编译与 Medium 完整性检查。DSH 适配器在工作区临时目录下通过 **11/11 项 Node 测试**。

## 当前已验证能力与实现结论

### 程序抽屉与控制中心卡片（本批）

- 抽屉和控制中心使用随主题变化的 Direct2D 实底，静置时遮住背景内容。程序抽屉调整标题、搜索和图标网格，分类按钮固定在底栏。命名窗口使用原生 EDIT，保存时才提交新分类和可选的归类动作。
- 控制中心首页显示音量百分比、防休眠模式和设备状态。声音、网络、蓝牙、输入法、电池与电源五页统一返回、列表与设置入口。Wi-Fi 密码输入与连接按钮同排，输入期间绑定当前列表快照。首页读取接口状态时无需启动 Wi-Fi 扫描。
- 控制中心时钟的文字绘制区域在悬浮底色内左右各留 8 DIP。DirectWrite 回归校验了 75% 至 250% 的五档缩放中双位日期与时间的完整宽度，以及悬浮底色边缘的点击命中。
- 自动化回归覆盖紧凑内页、最多设备行和密码布局的尺寸上限、缩放后的工作区边距、控件命中、返回路由及分类输入窗尺寸。视觉效果和真实系统交互仍待交互桌面验收。

### 程序抽屉分类菜单

- 程序右键菜单采用紧凑图标列和圆角悬停。选择「放入分类」后在同一锚点显示分类页，当前分类标记勾选，移除操作在底部单独成组。分类页支持鼠标返回和 `←` / `Esc` 返回。自绘使用主题配色，系统高对比下由 Win32 绘制。
- 回归测试覆盖分类命令并非级联子项、当前分类标记和键盘路由。两页都通过同一 Drawer 生命周期身份检查，刷新维持到菜单关闭后再处理。实际桌面菜单外框和交互待验收。

### 任务管理器菜单

- 左侧 Start 按钮的右键菜单新增「打开任务管理器」。打开菜单和执行该命令前检查前台全屏状态。Win32 路径探针已确认本机系统目录包含 `Taskmgr.exe`，实际右键点选待交互桌面验收。

### 1. Agent 注意力、搜索与快捷操作

- **跨 Agent 待办与搜索**（`src/agent_state.rs`、`src/command_palette.rs`、`src/main.rs`）：命令面板使用当前过滤后摘要中的 Track B 会话，支持标题、Agent、中英文状态、项目名和完整 `cwd` 检索。空查询形成 `Waiting > Error > 未读 Done` 队列并提供「处理下一个待办」；Running/Idle 只在主动搜索时出现。结果行显示 Agent、状态和项目名。
- **执行与生命周期边界**：搜索动作只保存 `agent_id + session_id`，主窗口执行时重新解析当前 Registry/Dock 会话、版本、HWND、deep link 与启动路径；`NextAttention` 也在执行时重新选择。复用精确消警、白名单链接和可信窗口回退；仅实际激活成功后消警，全部跳转方式失败时保留 Done/Waiting 提醒。不写会话搜索历史，不扫描项目。面板打开期间状态/筛选变化会更新快照，关闭时不构建无用快照。
- **会话与批量菜单**（`src/agent_popup.rs`、`src/main.rs`）：Track B 会话右键支持跳转、知道了、清除及 cwd 打开/复制；Track A 只提供窗口激活。Agent 右键新增「全部已知」（仅 Waiting/Done）和「清除已完成」（仅当前 Done），保留原窗口/固定项操作。批量目标在菜单打开时按可见摘要冻结并携带版本；菜单期间新到或版本变化的项跳过，执行时复核当前资格。清除逐项持久化后修改 Registry，写失败保留该项，统一释放 PID 并刷新。通用 Agent 激活不批量消警；主条与 overflow 中的人工声明 Agent 使用同一可信身份和回退边界。
- **回归证据**：覆盖注意力排序（含 ASCII/数字标题）、搜索字段、空查询过滤、Track A 排除、稳定动作身份、菜单能力、批量目标、带版本 Activate 路由、通用 Agent 激活不消警、overflow 身份回退和消息 ID 唯一性；完整 281 项测试通过。未把单元测试写成新的桌面视觉或宿主端到端实测结论。

### 2. Agent 历史时间窗、状态文案与会话提醒管理

- **空闲历史时间窗**（`src/settings.rs`、`src/preferences.rs`、`src/agent_state.rs`）：`agent_history_minutes` 默认 `30`，支持 `0`（全部历史）及 30 分钟、1 小时、6 小时、24 小时五档设置与预览/保存/取消路由。仅过期 Track B `Idle` 在摘要与弹层中被收起；Track A 窗口、`Running`、`Error`、`Waiting` 与未读 `Done` 始终保留，且过滤不删除磁盘文件、已读标记或 Tombstone。
- **状态文案与动作路由**（`src/agent_popup.rs`）：会话卡右侧显示稳定文案 `running`、`question`、`error`、`done`、`idle` 与相对时间。Track B 的 `Waiting` / `Done` 支持「知道了」（按通道记录 `instance + seq + updated_at` 已读标记），Track B 会话支持「清除」（先原子写入 `%LOCALAPPDATA%\FeatherDock\agent-dismissals\*.json`，再建立 Closed Tombstone 清理双通道；Track A 不提供清除）。
- **单测与回归覆盖**：设置解析/序列化/草稿回滚、时间窗边界、较新事件重开、持久清除标记目录/文件读写及损坏/共享冲突显式报错、旧点击预期版本校验、1x/1.5x/2x DPI 与滚动命中均有确定性回归覆盖。

### 3. DSH 原生生命周期适配器

- **插件实现**（`examples/agent-adapters/dsh-featherdock/`）：独立 DSH Host 插件，直接订阅 `agent/created`、`agent/disposed` 与 `session/event`，通过 `%LOCALAPPDATA%\FeatherDock\agent-sessions\` 原子 JSON 通道发布状态，无轮询、无子进程、无额外 npm 依赖。
- **主会话聚合与标题锁定**：依据 `origin = "subagent"` / `delegationDepth` 和 `parentSession` 将内部子 Agent 聚合到存活的顶层主会话一行（用户 fork 独立保留，孤儿与循环谱系不发布）；首个真实用户标题锁定后不被子 Agent 报告或后台通知覆盖；启动历史投影最多 4096 条，保留旧 Idle 的真实 `updated_at`。
- **实测范围**：DSH 插件已在本机 profile 启用并观察到真实对话的 `Running` 状态与工具进展更新；本批没有改变插件状态映射，也没有新增自然 Waiting/Done/Closed 的实测声明。Antigravity、Codex 尚未接入真实生命周期 Hook，未发送 Track B 时仍显示「仅识别窗口」。

### 4. Agent 双轨协议、版本仲裁与生命周期保护

- **版本仲裁与 Tombstone**：`file` 与 `WM_COPYDATA` 双通道独立保存版本戳，Closed 前置门与 `DeadLifecycle` 防止旧事件、同秒同 PID 旧实例或空/失败文件快照复活已关闭会话。
- **watcher 与 PID 监视**：`SessionDirWatcher` 消费目录通知遇到读取失败时执行可中断的 100ms 单次重试（不常驻轮询），首次 arm 成功后主动加载并发布 READY；PID 监视使用单调代际，仅在无其他会话使用该 PID 时释放，拥有确定性矩阵与真实子进程退出消息链路测试。
- **输入与跳转安全**：JSON 解析具备总大小与深度限制；`deep_link` 限定白名单 scheme（`antigravity://`、`codex://`、`dsh://`、`vscode://`、`cursor://`）；HWND 接收与激活校验窗口、PID/进程实例与 Agent 身份。

### 5. Dock 形态解耦、系统按钮、角标动画与系统托盘

- **形态与配色解耦**（`src/theme.rs`、`src/render.rs`、`src/settings_window.rs`）：支持 6 种 `DockStyle`（`pill`、`hairline`、`islands`、`shelf`、`tiles`、`fluent`）与 5 种 `ThemePreset`（`glass`、`compact`、`solid`、`macos`、`contrast`）正交组合，悬停背板仅保留于 `tiles` 键帽样式；系统按钮（`Start`、`Drawer`、`Control`、`Overflow`、`SystemTray`）采用无底框折纸风格矢量绘制，具备单测覆盖。
- **角标动画跟随**（`src/render.rs` `badge_geometry`）：窗口数角标与 Agent 状态角标复用图标运动参数（悬停放大、点击弹跳、按压与进出场），具备几何单元测试。
- **原生系统托盘面板**（`src/native_tray.rs`、`src/apps.rs`）：主条「系统托盘」按钮在独立线程校验壳进程与全屏状态后按需唤出 Explorer 原生隐藏图标面板；在 Windows 11 Build 26120 已通过原生 UIA `InvokePattern` 探针验证面板展开且保持隐藏任务栏透明度为 0。

## 验证边界与当前策略

- **OS 级数值 PID 复用**：当前只有确定性排队/代际矩阵与真实子进程退出测试，尚未在可控复用驱动中完成系统级同数值 PID 复用实测；不再作为日常开发门槛。
- **watcher 退出与稳态时序**：立即 rearm 与 `CancelIoEx` 取消 drain 为静态路径确认，同步文件读取与 OS 取消完成仍为退出时延边界。
- **桌面证据**：用户已在日常使用并认可当前 Dock，全面人工真机验收与完整视觉矩阵不再作为下一阶段门槛。本批证据覆盖自动化回归与暂存构建，实际桌面验收项目见 `PLAN.md`。
