# FeatherDock Agent 总文档

本文件是项目唯一的**需求、产品约束与协作规则入口**。后续任务只使用下面三个固定文档：

| 文件 | 只记录什么 | 更新时机 |
| --- | --- | --- |
| `AGENTS.md` | 已确认需求、长期技术约束、协作规则 | 需求或约束变化时 |
| `PLAN.md` | 尚未完成的下一步计划 | 计划调整、任务完成或新增时 |
| `REVIEW.md` | 最近一次审查/验证结论及必要历史摘要 | 每次审查、构建或桌面验收后 |

- 不再新增 `HANDOFF`、`DESIGN-日期`、`IMPLEMENTATION-日期`、`REVIEW-日期` 等分散入口。
- `README.md` 面向使用者；`examples/` 只保留可运行示例和协议用法；`outputs/`、`.dsh/tmp/` 只放日志、截图等原始证据，不放新的 Agent 报告。
- 完成事项从 `PLAN.md` 移除，结果写入 `REVIEW.md`；不要在本文件堆积每次执行日志。

## 1. 产品定位与不可回退的方向

FeatherDock 是 Windows 10+ 的**超轻量原生任务栏 / Dock**，也是 Agentic 时代的系统级状态与操作层：一边承担应用、窗口和系统入口，一边让用户一眼知道哪个 Agent 在运行、哪个需要处理，并用最少操作回到对应会话或工作区。

- 核心价值是**状态提示、注意力聚合、精确跳转和轻量快捷操作**，不是在 Dock 内重复实现聊天客户端、完整审批界面、日志查看器或重型监控大盘。
- 默认保持安静和精简；详情按需展开，复杂任务回到原 Agent 宿主处理。后续功能必须减少窗口切换，而不是制造新的信息负担。
- Rust + Win32 + DirectComposition + Direct2D + D3D11；不引入 Electron、WebView 或常驻后台扫描服务。
- 静止时事件驱动，不用轮询制造动画、窗口状态或任务状态；弹层关闭后停止非必要工作。
- 保留「折纸收纳」品牌资源与「暖瓷玻璃」默认主题。配置键继续使用 `theme = "glass"` 与 `dock_style = "pill"`，其余 `theme`（`compact`、`solid`、`macos`、`macos-dark`、`contrast`）与解耦形态 `dock_style`（`hairline`、`islands`、`shelf`、`tiles`、`fluent`）不得失效。
- 原生菜单、输入框和设置窗口优先保证可读性与键盘行为，不为透明效果牺牲对比度；非 `contrast`/高对比模式下统一使用主题适配的圆角自绘菜单（`src/menu_style.rs`），设置页采用 GPU 合成左右分栏卡片窗口（`src/settings_window.rs`）。
- 程序抽屉和控制中心使用随主题与 `HostBackdrop` 能力适配的玻璃/实底卡片（通过 `src/panel_chrome.rs` 与 `PanelPalette` 统一材质、阴影和控件规格）。抽屉保持搜索与新建分类入口可见，滚动只影响应用列表。控制中心首页采用两栏 Bento 布局并在底部收纳电源/时钟/设置入口，五个内页统一左上返回、分组和选中标记，首页设备状态来自打开与操作时的系统快照。
- 从 Dock 打开程序抽屉或控制中心时，整张卡片从对应按钮上方沿应用还原的 320 毫秒 Genie 曲线展开。再次点击按钮时，卡片用 130 毫秒收回原处；收起中再次点击则从当前画面重新展开。动画中按已呈现的画面命中控件；关闭 `launch_animation` 或启用「减少动画」时直接显示或关闭。
- 抽屉打开时，所有可见图块随面板一起出现。图标可在后台分批准备，正常情况下首屏一次呈现。Shell 响应慢时优先保持抽屉可操作，并保留失败图标的占位。
- 程序抽屉按当前列宽和字体缩放完整换行显示应用名。每行仅在名称需要时加高，分类拖放与键盘滚动使用实际图块边界。
- 全屏游戏免打扰是硬约束。不得为了截图或验收强行唤出 Dock、抢占前台或修改用户的隐藏设置。
- 保留任务栏与桌面图标的异常恢复能力，以及 Shell 图标提取的助手进程隔离。
- 程序抽屉右键菜单的「放入分类」使用原位两页切换，分类页标记当前归属，可用「返回上一级」或键盘返回。沿用 Win32 菜单输入与系统高对比样式，使用同一菜单锚点并由系统约束到屏幕工作区。

## 2. 已具备能力，避免重复立项

当前工作区已经包含：

- 主条宽度预算、更多应用、窄屏自适应、弹层边界约束和单显示器选择。
- 后台桌面扫描、图标缓存、异步结果通知、固定项拖拽排序和保存失败回滚。
- 拼音/首字母搜索、别名、最近使用、运行窗口独立可达和键盘导航。
- 文件夹 Stack、DWM 窗口预览、分页控制中心、6 种 Dock 形态样式与 5 种主题配色解耦、无底框折纸矢量系统按钮（`Start`、`Drawer`、`Control`、`Overflow`、`SystemTray`）、角标动画跟随（`badge_geometry`）以及布局预览/保存/取消恢复。
- 主条「系统托盘」按钮按需在独立线程唤出 Explorer 原生「隐藏的图标」面板（任务栏完全隐藏时保持透明和自动隐藏，遵守全屏免打扰）。
- WindowsApps/快捷方式/AppUserModelID 等应用身份匹配，以及全屏边缘 1 物理像素容差。
- Agentic Dock Phase 1 的主体实现：Agent 分区、状态聚合、会话卡、双轨事件协议和生命周期保护。
- Phase 2 第一批会话提醒管理：Waiting/Done「知道了」、Track B 会话「清除」、版本级已读和持久清除标记。
- Agent 空闲历史时间窗（`agent_history_minutes` 默认 30 分钟，五档设置）与稳定状态文案（`running`/`question`/`error`/`done`/`idle`）。
- Agent 注意力与快捷操作第一批：命令面板搜索 Track B 会话、空查询跨 Agent 待办队列与「处理下一个待办」、会话右键跳转/已知/清除/目录操作，以及 Agent 右键「全部已知」「清除已完成」。
- 隐身态边缘微光（`Waiting > Error > Running`）、Track B Running 自动防休眠与控制中心切换、Control 按钮悬停滚轮调音量、中键启动新实例、DWM 预览缩略图中键关闭并原位刷新、左键点击前台单窗最小化/还原，以及会话卡 `[项目名]` 前缀。
- Spotlight 玻璃化命令面板（`HostBackdrop` 居中圆角玻璃悬浮窗、macOS Apple Blue 选中胶囊与条数徽章、保留原生 `EDIT` 确保中文 IME、异步隔离图标与分类标签、内置纯内存表达式计算器）。
- 控制中心 macOS Bento 网格重构与高频补齐（屏幕亮度滑块、SMTC 媒体播放卡片、系统浅/深色一键切换、桌面图标清洁开关、一键「勿扰」、Wi-Fi 当前 SSID 摘要、系统麦克风静音、截图/投影快捷瓷贴、电源页锁屏与关屏）及零轮询隐形系统微提示（麦克风/摄像头 `RegNotifyChangeKeyValue`、未充电低电量 `WM_POWERBROADCAST`、网络断开 `NotifyIpInterfaceChange`）。
- 通用亮/暗主题 macOS 风格圆角右键菜单（`src/menu_style.rs`，保留 `contrast`/系统高对比原生绘制）与 GPU 合成五标签系统设置窗口（`src/settings_window.rs`，含外观可视化选卡与内置布局预览/保存/取消）。
- DSH 原生生命周期适配器：独立 Host 插件直接订阅 `session/event`（含内部子 Agent 向顶层主会话聚合），真实 Running 已在本机实测；Antigravity/Codex 仍保留在待接入清单。

「全部应用」「完整 UIA provider」「每屏独立 Dock」仍属于后续或暂不扩张项，不要误写为现有能力。

## 3. Agentic Dock 需求基线

### 3.1 分区与布局

主条按以下顺序组织：

```text
[Start] [Drawer] [常规固定应用] | [普通运行窗口] ‖ [Agent 区] [Overflow?] [系统托盘] [Control]
```

- 首批 Agent 为 `antigravity`、`codex`、`dsh`；同一 Agent 的固定项和运行窗口聚合成一个槽位。
- 有启动目标的运行中 Agent 可从主条右键「固定在 Dock」。商店版 ChatGPT（`OpenAI.Codex`）固定到 Windows 注册的应用入口，升级或关闭窗口后仍可启动。
- Agent 区为空时隐藏；普通项与 Agent 固定项各自内部排序，不跨区拖拽。
- 溢出时优先保留 `Waiting`、`Error`、`Running` 等活跃 Agent，再保留普通运行项。
- Dock 左侧「唤出任务栏」按钮的右键菜单提供「打开任务管理器」，用于启动 Windows 自带的任务管理器。遵守全屏免打扰。
- 系统托盘按钮按需唤出 Explorer 的原生「隐藏的图标」面板。任务栏完全隐藏时保持透明和自动隐藏，点击只打开托盘面板。遵守全屏免打扰。
- 非标准可执行文件名必须在 `featherdock.toml` 显式声明，例如 DeepSeek Harness：

```toml
[[item]]
label = "DeepSeek Harness"
path = "C:\\Path\\To\\DeepSeek Harness.exe"
kind = "agent"
agent = "dsh"
```

### 3.2 状态与视觉

状态优先级固定为：

```text
Waiting > Error > Running > Done > Idle
```

- `Idle`：静止图标，只保留正常窗口运行指示。
- `Running`：低亮度薄荷流光；仅在主条可见且未启用减少动画时运行。
- `Waiting`：琥珀状态点，首次进入且目标不在前台时最多提醒一次。
- `Error`：柔红状态点；`Done`：未读完成点，精确查看对应会话后消除。
- 会话角标、会话卡内容与主条聚合状态必须来自同一数据模型，不猜测未接入的任务进度。

### 3.3 双轨数据源

- **Track A：仅识别窗口。** 通过 WinEvent/窗口枚举识别 Agent 窗口；明确标注「仅识别窗口」，不得伪造 Running/Waiting。
- **Track B：任务事件。** 使用 `FeatherDock.exe --agent-event` + `WM_COPYDATA`，或 `%LOCALAPPDATA%\FeatherDock\agent-sessions\*.json` 原子文件事件。
- 两种通道共用 `agent`、`session_id`、`state`、`title`、`detail`、`cwd`、`instance`、`seq`、`pid`、`hwnd`、`deep_link`、`updated_at` 字段。
- 文件写入必须同目录临时文件后原子重命名；监听从内核目录事件唤醒。
- `deep_link` 只允许 `antigravity://`、`codex://`、`dsh://`、`vscode://`、`cursor://`，事件不得触发任意 shell 命令。

完整示例见 `examples/agent-adapters/README.md`。

### 3.4 生命周期、顺序与可达性

- JSON 解析必须有总大小和嵌套深度限制；畸形输入只拒绝当前事件。
- 同实例使用单调递增 `seq`；旧事件不得覆盖新状态或重新打开已关闭会话。
- 绑定 HWND 的会话必须精确匹配焦点，不能用同 Agent 的另一个窗口消警。
- 窗口销毁、进程退出和文件重载共享 Tombstone 规则，旧 JSON 不得复活假运行状态。
- 接收和激活外部 HWND 时都校验窗口、PID/进程实例与 Agent 身份；失败时回退到可信窗口。
- 会话卡按工作区和 DPI 计算可见行数；超出可见范围的项目必须能通过滚动或「查看全部」到达。
- 指针离开 Dock 与卡片后，经短暂宽限关闭卡片；不为离开检测增加常驻轮询。

### 3.5 Phase 2 第一批：会话提醒管理

- Track B 的 `Waiting`、`Done` 会话提供「知道了」：按通道记录当前 `instance + seq + updated_at` 的已读标记，会话转为 Idle 历史行但保留标题、详情和跳转信息。同版本 IPC/文件重载不复活提醒；较新版本或新实例重新提醒。普通点击激活仍沿用原精确消警语义。
- Track B 会话提供「清除」；Track A「仅识别窗口」不提供该操作。清除命令携带卡片中的预期版本，主窗口处理前重新校验，旧点击不得清除同键新版本。
- 清除先在 `%LOCALAPPDATA%\FeatherDock\agent-dismissals\*.json` 原子保存用户清除标记，再建立 Closed Tombstone 并清理双通道；不得删除或改写生产者的 session JSON。标记写入失败时保留会话并显示错误。重启时先于首次文件合流恢复标记，真正较新的协议事件仍可重新建立会话；标记目录/文件读取或格式错误必须显式报错并中止该次启动，只有目录 NotFound 才视为空。
- 所有卡片命令处理后关闭卡片，保持单条在途命令不变量。PID 监视仅在没有其他会话使用该 PID 时释放；旧代际已排队退出不得影响同数值 PID 的新监视。

### 3.6 DSH 原生生命周期适配器

- `examples/agent-adapters/dsh-featherdock/` 是独立 DSH Host 插件，通过 `agent/created`、`agent/disposed`、`session/event` 获取权威状态，不读取窗口标题或猜测进度。
- `turn/start` 映射 Running；`approval/asked` 和 `ask_user_question` 映射 Waiting；审批/问题结果恢复 Running；`turn/end` 按 completed/error/blocked/取消映射 Done/Error/Waiting/Idle，销毁清理会话。
- 使用 `%LOCALAPPDATA%\FeatherDock\agent-sessions\` 原子 JSON 通道，事件驱动且没有轮询或子进程。每个会话保留稳定 session id、单调 seq、插件实例 instance 和真实 Host pid；卸载只清理仍属于本实例的文件。
- 标题仅使用首个真实用户文本（有来源元数据时必须 `data.source.kind = "user"`）或有意义的 Session 标题，过滤时间采样、runtime context、checkpoint、system-reminder、子 Agent/后台任务通知和通用 `dsh` 标题。首个有效标题锁定后，后续自动标题不得覆盖；启动历史投影最多 4096 条，不转发推理块、请求头、工具参数或原始模型响应。
- DSH 已接入不代表其它 Agent 已接入；Antigravity、Codex 未发送 Track B 时仍必须显示「仅识别窗口」。
- DSH 内部子 Agent 依据 `origin = "subagent"` / `delegationDepth` 和 `parentSession` 归属到存活的顶层主会话，只发布一行；聚合状态不得覆盖主会话的标题、session id 或跳转目标。多级子任务可向上聚合，孤儿/循环谱系不得冒充主会话；用户主动 fork 的独立会话不按 `parentSession` 单独合并。启动恢复不得把旧 Idle 的 `updated_at` 刷新为当前时间。

### 3.7 会话历史时间窗与状态文案

- `agent_history_minutes` 默认 `30`，设置页的「布局与快捷键…→ Agent 空闲历史」提供 30 分钟、1 小时、6 小时、24 小时、全部五档，沿用预览、取消和保存草稿路由；`0` 表示全部历史，手写配置允许最多 7 天。
- 时间窗只是摘要与弹层的显示筛选，不删除生产者文件、Registry 会话、已读标记或 Tombstone，也不新增轮询。仅过期 Track B `Idle` 被收起；Track A 窗口、`Running`、`Error`、`Waiting` 和未读 `Done` 始终保留，较新事件必须能重新显示原会话。
- 角标、会话卡、总数与操作版本来自同一份过滤后摘要，隐藏行不得继续计数或接收旧点击。会话卡右侧使用稳定状态文案 `running`、`question`、`error`、`done`、`idle` 和相对时间；`Waiting` 的展示文案为 `question`。

### 3.8 Agent 注意力、搜索与快捷操作

- 注意力投影只包含 Track B 的 `Waiting`、`Error` 与未读 `Done`，顺序固定为 `Waiting > Error > Done`，再按更新时间与稳定键确定性排序。它与完整生命周期优先级分离，`Running` 不得压过未读完成。
- 命令面板从当前过滤后摘要生成 Track B 会话快照，支持标题、Agent、状态、项目名和 `cwd` 检索；空查询优先显示待办与「处理下一个待办」，Running/Idle 只在主动搜索时出现。动作只携带稳定 `agent + session_id`，执行时重新从 Registry/Dock 解析当前版本、HWND、deep link 与启动路径，不能执行快照中的旧目标。仅实际激活成功后执行会话/聚合消警，所有跳转方式失败时保留提醒。
- 会话搜索不索引 `detail`、工具参数、模型输出或仓库内容，不把会话标题、ID、cwd 写入搜索历史；面板关闭后不继续构建快照，不新增轮询。
- Track B 会话右键提供跳转、知道了、清除；有非空 `cwd` 时提供打开目录和复制路径。Track A 只允许窗口激活，不提供任务提醒管理或虚构的 cwd 操作。打开目录使用当前事件路径并验证目录存在，复制使用原生 Unicode 剪贴板。
- Agent 右键「全部已知」只处理 Waiting/Done，「清除已完成」只处理当前 Done；Error/Running 不被批量静默消除。目标来自当前可见摘要并携带版本，批量清除逐项先持久化再修改 Registry，写失败保留该项，最后统一释放不再使用的 PID 并刷新。

## 4. 后续产品方向（已确认）

核心收束为**Windows 下超轻量原生仿 macOS 桌面美化 + 极克制的 Agent 状态与零阻力快捷操作**。全线守住事件驱动、静止零轮询、零进程注入、按需展开与全屏游戏免打扰，按以下三档分批推进：

1. **第一档：Dock 本体 macOS 质感与原生动效。**
   - **`macOS` 主题真玻璃与深浅双色**：`ThemePreset::Macos` 在 `Pill` 形态下开启 Windows 11 `HostBackdrop` 真背景模糊，新增深色 macOS 玻璃配色并在 `follow_system = true` 时自动适配系统浅/深色，保留 `glass` 默认暖瓷玻璃与其余预设兼容。
   - **可选 Squircle 统一图标底板（`uniform_icon_tiles`）**：为应用/快捷方式/文件图标提供可选的 macOS 连续圆角方砖底衬与柔和投影，解决 Windows 图标形状不一的问题。
   - **右侧独立「废纸篓 / 回收站」槽位（`trash_enabled`）**：位于 Dock 尾部控制区旁，通过 `SHQueryRecycleBinW` + Shell 通知切换空/满状态（零轮询），支持拖放文件移入回收站、左键打开回收站、右键「清空废纸篓」，并在左键启动、已有回收站 Explorer 窗口绑定（含中英文及 Win11 标签页）和 Genie 最小化/还原/反向打断上与常规应用统一动画路径。
   - **Dock 启动弹跳与 Genie 最小化 / 还原动画（`launch_animation`）**：冷启动应用时沿用 macOS 物理抛物线持续弹跳（窗口出现后平稳落回基线，不闪烁占位假卡片）；已打开的后台窗口直接瞬间激活；最小化或从最小化还原时，通过 `PrintWindow`（`PW_RENDERFULLCONTENT`）+ 屏幕 `BitBlt` 回退捕获真实窗口像素并带圆角缓存（有界 LRU 缓存），在紧贴 Dock 下方的无所有者 DirectComposition + Direct2D 透明覆盖层上，将截图投影到 56 个共享边界的梯形，形成连续的 S 型 Genie 轮廓，配合 `DwmFlush()` 与作用域内 `DWMWA_TRANSITIONS_FORCEDISABLED` / 内存态 `SPI_SETANIMATION` 静默交接消除原生窗口动画碰撞与闪烁；主条点击在使用已有窗口列表或临时重新枚举窗口时遵循相同动效，按点击时的前台全屏状态与 `reduce_motion` 决定是否播放，新点击立即取消当前过渡不阻塞交互，静止零占用。
2. **第二档：控制中心高频补齐与隐形系统微提示。**（主体代码已实现，待桌面构建与真机验收）
   - 控制中心已新增屏幕亮度滑块（打开时按需探测）、SMTC 媒体播放卡片（事件驱动、无播放自动收起）、系统浅/深色一键切换、一键「勿扰」开关（静音弹跳与边缘微光），以及零轮询的麦克风/摄像头占用（`RegNotifyChangeKeyValue`）、未充电低电量（`WM_POWERBROADCAST`）与网络断开（`NotifyIpInterfaceChange`）微状态点。
3. **第三档：核心面板 macOS 化升级与多屏补齐。**
   - **Spotlight 玻璃化改版**（主体代码已实现，待桌面构建与真机验收）：命令面板已升级为居中大圆角 `HostBackdrop` 玻璃悬浮框（保留原生 `EDIT` 确保中文 IME 稳定），每行展示应用图标与分类标签，内建零 I/O 纯内存表达式计算器。
   - **文件夹 Stack 视觉化网格弹层**：按需读取目录并异步加载缩略图，支持按最近修改时间倒序排序与条目右键「复制路径」。
   - **程序抽屉可选全屏 Launchpad 模式** + **多屏鼠标跟随唤出（`monitor = "cursor"`）**（在 `AutoHide` 模式下按需迁移唯一 Dock 窗口，不新增多屏 GPU 上下文）。

**明确不做**：动态壁纸引擎（用户已有本地动态壁纸软件）、进程注入改全局菜单栏或红绿灯标题栏、顶部灵动岛与系统 Toast 通知接管、重型窗口管理器、独立项目工作区/审批流转/聊天客户端、每屏独立 Dock、四边布局、任意脚本插件、复杂时间线/Token 大盘与全盘索引。稍后提醒、完整键盘焦点导航与可恢复设置作为低优先级备选按需评估。

### 当前验证策略

用户已在日常使用当前 Dock，**不再把全面人工真机验收、完整视觉矩阵或强制 OS 级 PID 复用设为下一阶段门槛**。每次变更仍需确定性回归与构建验证；真实 GUI、性能、兼容或生命周期结论只在实际观察后记录，不能用单测冒充实测。

## 5. 关键技术约束与模块地图

| 模块 | 责任与约束 |
| --- | --- |
| `src/main.rs` | 消息循环、窗口/DPI、弹层协调、GPU 恢复；先释放旧窗口合成目标再重建 |
| `src/agent_state.rs` | Agent 识别、状态聚合、注意力投影、JSON、顺序、焦点、生命周期与 Tombstone |
| `src/agent_popup.rs` | 会话卡布局、滚动、离开关闭、点击/右键与版本化会话命令 |
| `src/command_palette.rs` | Glass `HostBackdrop` Spotlight 玻璃面板、Apple Blue 选中胶囊、应用图标与分类标签、Agent 会话/待办快照与计算器结果；动作只提交稳定键给主窗口重解析 |
| `src/calc.rs` | 零 I/O 纯内存数学表达式计算器（Spotlight 内联计算） |
| `src/panel_chrome.rs` | 跨弹层与设置窗口共享的四级分层字号规范（`FONT_TITLE` 16 / `FONT_BODY` 13 / `FONT_CAPTION` 11.5 / `FONT_MICRO` 10）、Direct2D/DirectWrite 玻璃材质、Bento 模块卡片、胶囊滑块、开关与分隔线原语 |
| `src/menu_style.rs` | 通用亮/暗主题 macOS 圆角自绘右键菜单（Apple Blue/Red 选中胶囊、抗锯齿图标与高对比原生回退） |
| `src/control_center.rs` | Bento 分页控制中心、亮度/音量滑块、Wi-Fi/蓝牙/输入法/连接卡、桌面与外观/勿扰/防休眠/麦静音/截图/投影快捷控制、SMTC 媒体卡片与电源内页 |
| `src/sysctl.rs` | 系统音量、Wi-Fi 摘要与列表、蓝牙/输入法切换、麦克风静音、防休眠、锁屏、关屏、截图与投影触发 |
| `src/brightness.rs` | 控制中心打开时按需探测 `\\.\LCD` IOCTL 与 DDC/CI 屏幕亮度并合并写入 |
| `src/media.rs` | 事件驱动 WinRT SMTC 媒体播放状态与 WIC 封面解码（仅控制中心打开时订阅） |
| `src/system_status.rs` | 零轮询麦克风/摄像头占用（`RegNotifyChangeKeyValue`）、网络接口通知与未充电低电量状态聚合 |
| `src/config.rs` / `src/settings.rs` | 配置兼容；后台只读，迁移和维护写回走明确入口 |
| `src/preferences.rs` / `src/settings_window.rs` | GPU 合成 macOS 分栏设置窗口（通用/外观/布局/常驻应用/Agent）及预览合并与消息路由 |
| `src/dock.rs` / `src/render.rs` / `src/theme.rs` | 布局预算、命中包络、解耦形态与色板、角标跟随及溢出优先级 |
| `src/drawer.rs` / `src/drawer_input.rs` | 抽屉交互；跨嵌套消息循环使用弱生命周期身份和拥有参数的动作 |
| `src/graphics.rs` / `src/backdrop.rs` | GPU、图标批次、背景材质；图标 source/代际必须匹配 |
| `src/windows_list.rs` | WinEvent 窗口分组、激活、全屏/最大化判定 |
| `src/taskbar.rs` / `src/watchdog.rs` | 任务栏策略与异常恢复；生命周期修改需同时检查 |
| `src/native_tray.rs` | 按需在独立线程触发 Explorer 原生托盘面板；触发前复核前台与全屏状态 |
| `src/trash.rs` | 原生废纸篓状态查询、`SHChangeNotifyRegister` 零轮询监听、拖放移入回收站与清空 |
| `src/launch_anim.rs` | 无注入真实窗口截图（`PrintWindow` + `BitBlt` 回退）、LRU 快照缓存、共享 GPU Direct2D macOS Genie 最小化/还原过渡与 `DwmFlush()` 静默交接 |

额外红线：

- 菜单、分类编辑和异步扫描使用稳定 entry key；菜单打开期间合并刷新，销毁后的旧实例不得执行动作。
- 命中区域由实际绘制基线、底部距离、跳动和放大包络推导。
- 连点同一个单窗口应用时，最小化与还原从最近呈现的位置反向播放；点击其他应用时撤销旧窗口待执行的还原。图标弹起期间原槽位仍可点击。
- 不提交用户配置、缓存、个人路径、日志、构建产物或本机工具链。
- `THIRD_PARTY_NOTICES.md` 随发布说明保留。

## 6. 构建、发布与桌面执行

### 6.1 固定命令

```powershell
.\build.cmd -Verify -Stage  # 格式、严格 Clippy、测试、release；只暂存
.\build.cmd                 # 发布根目录 FeatherDock.exe
.\FeatherDock.exe --quit    # 正常退出
```

- 唯一运行/分发入口是根目录 `FeatherDock.exe`；`target/` 与 `outputs/pending/` 不是日常入口。
- 最终 EXE 必须为 Medium 完整性；保留 `build.ps1` 的设置和检查步骤。
- `-Stage` 与 `-Run` 不组合；自定义 `CARGO_TARGET_DIR` 前先核对解析后的清理范围。
- 遇到受限执行器中的 `0xc0000142`，使用 `scripts/quiet-run.py` 和可执行宿主，不反复启动 Rust 工具链。
- 不按映像名强杀 FeatherDock；主程序与 watchdog 是同一个 EXE。异常恢复才使用 `--restore-system`。

### 6.2 Agent 执行环境

- **真实桌面收尾统一在交互桌面执行。** 当前 DSH 交互会话可枚举真实窗口并投递 `WM_COPYDATA`，优先用于发布、启动、截图、UIA 和 IPC 验收。
- Antigravity 新会话从 **Dock 项目**进入，不以 `outside-of-project` 作为本项目会话；项目权限和命令模式在项目上下文维护。
- Codex 的全局 `danger-full-access` 不等于 Node/Computer-use runner 也处于交互桌面。看到 `CodexSandboxOffline` 或 `EnumWindows=0` 时，把 GUI 验收交给 DSH，不重复尝试跨桌面窗口消息。
- 全屏游戏处于前台时只记录「视觉验收待执行」，不得移动鼠标、切换焦点或改变系统设置来制造截图。

### 6.3 每次变更的基本流程

1. 先读最新用户要求、`git status --short`、本文件、`PLAN.md`、`REVIEW.md`。
2. 保留工作区已有修改；新增源码和脚本不能只靠 `git commit -am` 检查。
3. 更新需求/计划/审查三个文件中的对应项，避免代码与文档脱节。
4. 至少运行 `build.cmd -Verify -Stage`；真实 GUI、性能或兼容结论必须有对应实测证据。
5. 未经用户明确要求，不创建 Git commit 或 push。
