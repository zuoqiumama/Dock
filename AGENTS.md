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
- 保留「折纸收纳」品牌资源与「暖瓷玻璃」默认主题。配置键继续使用 `theme = "glass"` 与 `dock_style = "pill"`，其余 `theme`（`compact`、`solid`、`macos`、`contrast`）与解耦形态 `dock_style`（`hairline`、`islands`、`shelf`、`tiles`、`fluent`）不得失效。
- 原生菜单、输入框和设置窗口优先保证可读性与键盘行为，不为透明效果牺牲对比度。
- 程序抽屉和控制中心使用随主题变化的实底卡片。抽屉保持搜索与新建分类入口可见，滚动只影响应用列表。控制中心五个内页统一左上返回、分组和选中标记，首页设备状态来自打开与操作时的系统快照。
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
- DSH 原生生命周期适配器：独立 Host 插件直接订阅 `session/event`（含内部子 Agent 向顶层主会话聚合），真实 Running 已在本机实测；Antigravity/Codex 仍保留在待接入清单。

「全部应用」「视觉文件夹面板」「完整 UIA provider」「每屏独立 Dock」「媒体控制」仍属于后续增量，不要误写为现有能力。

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

核心收束为**超轻量原生任务栏 = 极克制的状态展示 + 零阻力快捷操作**。后续按以下两批推进，每次只取一小批，全线守住事件驱动、静止零轮询与按需展开：

1. **第一批：Agent 状态可见与高频快捷操作。**
   - **隐身态边缘微光**：当 Dock 因 `AutoHide` 或 `hide_on_maximized` 收起时，底部细条按 `Waiting > Error > Running` 优先级呈现静止柔和语义微光（全空闲隐形、不新增动画轮询）；全屏游戏期间严格完全隐藏。
   - **Agent 运行时自动防休眠**：仅对 Track B 真实 `Running` 会话在状态变更时调用 `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)`（仅阻止系统睡眠断任务，允许正常息屏；Track A「仅识别窗口」绝不触发），全部结束后及程序退出时自动释放；控制中心提供开关（支持跟随 Agent 运行与手动保持唤醒）。
   - **零负担微交互与会话卡打磨**：Control 按钮悬停滚轮直接调节系统主音量（按需初始化 Core Audio，短空闲释放）；Dock 图标中键启动新实例；DWM 窗口预览缩略图中键直接关闭窗口并原位刷新；左键点击当前前台单窗口最小化、再点还原；会话卡副标题在有 `cwd` 时固定带 `[项目名]` 前缀，且「知道了 / 清除」改为安全原位刷新不关卡片（仅跳转动作关闭卡片）。
2. **第二批：系统隐形微状态与轻量任务栏补齐。**
   - **隐形系统微提示与一键勿扰**：平时完全隐形，仅在发生时于 Control 按钮角落亮起极小状态点并在控制中心展示详情——麦克风/摄像头占用（`RegNotifyChangeKeyValue` 监听系统隐私注册表键）、未充电低电量（`WM_POWERBROADCAST`）、网络断开（`NotifyIpInterfaceChange`），全程零轮询；控制中心提供一键「勿扰」开关，静音 Agent 弹跳与边缘微光。
   - **文件夹 Stack 轻增强与多屏跟随唤出**：文件夹 Stack 支持按最近修改时间倒序排序与条目右键「复制路径」（仍按需读取、零常驻开销）；`monitor = "cursor"` 支持 `AutoHide` 模式下在鼠标所在屏底边按需迁移并唤出唯一 Dock 窗口，不新增多屏 GPU 上下文。

**明确暂不扩张**：独立项目工作区视图、材料/产物与集中审批流转、多套工作场景预设、重型命令台（前缀指令/计算器等 Launcher 化扩张）、每屏独立 Dock、四边布局、任意脚本插件、动态壁纸引擎、通用消息数/托盘镜像、完整聊天、复杂时间线/Token 大盘、自动跨 Agent 转发上下文和全盘索引。稍后提醒、键盘焦点导航、可恢复设置与视觉文件夹面板作为低优先级备选，仅在日常使用确有刚需时按单项评估。

### 当前验证策略

用户已在日常使用当前 Dock，**不再把全面人工真机验收、完整视觉矩阵或强制 OS 级 PID 复用设为下一阶段门槛**。每次变更仍需确定性回归与构建验证；真实 GUI、性能、兼容或生命周期结论只在实际观察后记录，不能用单测冒充实测。

## 5. 关键技术约束与模块地图

| 模块 | 责任与约束 |
| --- | --- |
| `src/main.rs` | 消息循环、窗口/DPI、弹层协调、GPU 恢复；先释放旧窗口合成目标再重建 |
| `src/agent_state.rs` | Agent 识别、状态聚合、注意力投影、JSON、顺序、焦点、生命周期与 Tombstone |
| `src/agent_popup.rs` | 会话卡布局、滚动、离开关闭、点击/右键与版本化会话命令 |
| `src/command_palette.rs` | 普通搜索与 Agent 会话/待办快照；动作只提交稳定键给主窗口重解析 |
| `src/config.rs` / `src/settings.rs` | 配置兼容；后台只读，迁移和维护写回走明确入口 |
| `src/preferences.rs` / `src/settings_window.rs` | 布局/外观设置窗口及历史时间窗草稿的预览、取消与保存路由 |
| `src/dock.rs` / `src/render.rs` / `src/theme.rs` | 布局预算、命中包络、解耦形态与色板、角标跟随及溢出优先级 |
| `src/drawer.rs` / `src/drawer_input.rs` | 抽屉交互；跨嵌套消息循环使用弱生命周期身份和拥有参数的动作 |
| `src/graphics.rs` / `src/backdrop.rs` | GPU、图标批次、背景材质；图标 source/代际必须匹配 |
| `src/windows_list.rs` | WinEvent 窗口分组、激活、全屏/最大化判定 |
| `src/taskbar.rs` / `src/watchdog.rs` | 任务栏策略与异常恢复；生命周期修改需同时检查 |
| `src/native_tray.rs` | 按需在独立线程触发 Explorer 原生托盘面板；触发前复核前台与全屏状态 |

额外红线：

- 菜单、分类编辑和异步扫描使用稳定 entry key；菜单打开期间合并刷新，销毁后的旧实例不得执行动作。
- 命中区域由实际绘制基线、底部距离、跳动和放大包络推导。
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
