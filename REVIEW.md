# FeatherDock 审查与验证结果

本文件只保留**最新有效结论**和必要的验证边界，历史过程日志已归并清理。下次审查或发布直接更新对应小节，不再新增日期版审查文档；未完成待办统一记录在 `PLAN.md`。

## 当前构建与测试基线

- 2026-11-28，已完成**弹出层/右键菜单/设置页的 macOS Sonoma / Sequoia 美化重构与控制中心功能扩展**，并完成以下三项体验统一：
  1. **设置页对齐与防遮挡修正**（`src/settings_window.rs`）：分段按钮与选卡文字改为居中加内边距、通用页高度调至 `568.0` DIP（行高 `40.0`）使四项开关完整呈现不裁切。
  2. **全项目四级分层字号统一**（`src/panel_chrome.rs` 导出 `FONT_TITLE = 16.0`、`FONT_BODY = 13.0`、`FONT_CAPTION = 11.5`、`FONT_MICRO = 10.0`，覆盖 `settings_window.rs`、`control_center.rs`、`drawer.rs`、`command_palette.rs`、`agent_popup.rs`、`menu_style.rs`、`window_preview.rs`、`drawer_input.rs`、`render.rs`）。
  3. **回收站 / 废纸篓动画与常规应用统一**（`src/trash.rs`、`src/dock.rs`、`src/main.rs`）：支持连续抛物线冷启动弹跳、自动识别并绑定打开中的回收站 Explorer 窗口，以及前台最小化/还原/中途打断反向播放 Genie 动画。
- 完整自动化验证已全部通过（通过直接调用 `cargo +stable-x86_64-pc-windows-gnu` 完成，`build.ps1` / `dev-env.ps1` 在受限执行器下直接调 gnu-bin shim 仍会触发 `-1073741502` / `0xC0000142`）：
  - `cargo +stable-x86_64-pc-windows-gnu fmt --all -- --check`：通过（exit 0）
  - `cargo +stable-x86_64-pc-windows-gnu clippy --all-targets --locked -- -D warnings`：通过（exit 0，0 警告）
  - `cargo +stable-x86_64-pc-windows-gnu test --locked`：**349 passed; 0 failed**（0 ignored，0.33s）
  - `cargo +stable-x86_64-pc-windows-gnu build --release --locked`：通过（17.28s），已暂存为 `outputs/pending/FeatherDock.exe`（`1,585,152` 字节）；`icacls` 确认文件具备 `Mandatory Label\Medium Mandatory Level:(NW)`；未改写根目录正在运行的 `FeatherDock.exe`。
- DSH 适配器沿用此前 **11/11 项 Node 测试**的验证结果。真实交互桌面视觉效果待用户退出旧进程并从根目录发布运行新版（`.\FeatherDock.exe --quit` 后执行 `.\build.cmd -Run`）后实机确认。

## 当前已验证能力与实现结论

### macOS Sonoma / Sequoia 视觉统一升级与控制中心扩展（349 项回归与暂存构建通过，待交互桌面实机观感确认）

- **共享材质与控件原语**（`src/theme.rs`、`src/panel_chrome.rs`）：新增 `PanelPalette` 为 6 套主题（`glass`、`compact`、`solid`、`macos`、`macos-dark`、`contrast`）统一定义玻璃壳层、模块卡悬停/激活边框、Apple Blue/Red 选中态、胶囊滑块、Switch 开关及 Windows 11 `Segoe Fluent Icons` / Windows 10 `Segoe MDL2 Assets` 自动图标字体回退。
- **控制中心 Bento 布局与扩展系统控制**（`src/control_center.rs`、`src/sysctl.rs`、`src/main.rs`）：主面板重构为双栏 Bento 网格（左侧 Wi-Fi/蓝牙/输入法三合一连接卡附当前 SSID 与连接状态；右侧勿扰模式 + 系统浅/深色切换 + 桌面图标隐藏开关），保留按需显示器亮度胶囊滑块与带输出设备切换胶囊的声音卡片，新增四格快捷控制条（防休眠 / 系统麦克风静音 / 截图工具 / 屏幕投影），可选 SMTC 媒体卡与底部电池/电源-时钟-设置栏；五个内页统一升级，电源页新增「锁定屏幕」与「关闭显示器（`SC_MONITORPOWER`）」。保持全线事件驱动与关闭零占用，未启用轮询。
- **全主题 macOS 圆角右键菜单**（`src/menu_style.rs`）：将 owner-drawn 圆角选区（Apple Blue / 危险项 Apple Red，圆角半径 ~5.5 DIP）与抗锯齿图标列扩展至除 `contrast`/系统高对比外的所有主题，为未显式指定图标的菜单自动匹配图标且避免右对齐勾选重叠，同时保持 Win32 `HMENU` 快捷键、焦点与无障碍支持。
- **程序抽屉、Spotlight、Agent 弹层与窗口预览细节**（`src/drawer.rs`、`src/drawer_input.rs`、`src/command_palette.rs`、`src/agent_popup.rs`、`src/window_preview.rs`）：抽屉开启 `HostBackdrop` 真模糊（Genie 折叠/展开期间禁用模糊以防拖影，落定后切换为磨砂）并接入 `uniform_icon_tiles` 可选 Squircle 底板与圆角输入框标题栏；Spotlight 升级为 Apple Blue 选中胶囊、计数胶囊与滚动条；Agent 会话卡复用共享玻璃壳层；窗口预览关闭按钮改为 macOS 交通灯红。
- **GPU 合成 macOS 系统设置窗口**（`src/settings_window.rs`、`src/preferences.rs`）：使用独立 `WS_EX_NOREDIRECTIONBITMAP` + `Glass` 分栏无边框圆角窗口，包含交通灯关闭/最小化、磨砂侧栏与 5 个分类标签（「通用」「外观」含 6 主题预览卡片与 6 Dock 形态卡片、「布局与快捷键」含实时预览/恢复默认/取消/保存底栏、「常驻应用」「Agent 与勿扰」）；修复 `WM_MOUSELEAVE` 悬停残影、按下-抬起配对点击校验以及在开启 `follow_system` 时点选显式主题卡立即生效的细节；原有布局预览逻辑归并入设置窗口，`src/preferences.rs` 精简保留 `merge_preview` 与消息常量。

### Spotlight 玻璃化改版与内置计算器（344 项回归验证通过，待交互桌面验收）

- **居中 `HostBackdrop` 玻璃悬浮窗与中文 IME 保留**（`src/command_palette.rs`）：使用 `WS_EX_NOREDIRECTIONBITMAP` + `Glass` 合成圆角玻璃面板，动态随结果行数调整高度并按工作区边界居中定位；保留隐藏尺寸 `2px` 锚定光标位置的原生 `EDIT` 子控件并拦截 `WM_ERASEBKGND` / `WM_PAINT` 与 IME 组合状态（`WM_IME_STARTCOMPOSITION` / `WM_IME_ENDCOMPOSITION`），确保中文输入法候选框定位和输入行为稳定。
- **异步图标与分类标签**（`src/command_palette.rs`、`src/drawer_icons.rs`）：结果行展示左侧应用/文件图标（复用 `drawer_icons::cached_bmp_path` 与独立助手进程提取，零 UI 线程 Shell 调用）、Agent 状态圆点徽标或计算器图标，以及右侧圆角分类标签。
- **纯内存零 I/O 表达式计算器**（`src/calc.rs`）：支持四则运算、乘方（右结合）、取模/百分比（`200 * 15%` 与 `10 % 3`）、隐式乘法、全角中文数学符号与常见函数（`sqrt`/`abs`/`sin`/`cos`/`tan`/`ln`/`log`/`round`/`floor`/`ceil`），裸数字不触发以保留数字标题检索；结果置顶并支持回车通过 `copy_text_to_clipboard` 直接复制到剪贴板。

### 控制中心高频补齐与零轮询微状态点（344 项回归验证通过，待交互桌面验收）

- **按需屏幕亮度滑块**（`src/brightness.rs`、`src/control_center.rs`）：仅在控制中心打开期间探测 `\\.\LCD` 与 `dxva2.dll` DDC/CI 接口，通过 `Condvar` 合并拖动更新并异步写入，无支持显示器时自动隐藏，关闭即释放线程与句柄。
- **事件驱动 SMTC 媒体播放卡片**（`src/media.rs`、`src/control_center.rs`）：仅在控制中心打开期间于独立 WinRT MTA 线程订阅 `CurrentSessionChanged`、`MediaPropertiesChanged` 与 `PlaybackInfoChanged`，通过 WIC 解码圆角封面并提供上一曲/播放暂停/下一曲控制，无播放会话时自动收起。
- **系统浅/深色一键切换与一键「勿扰」**（`src/sysctl.rs`、`src/control_center.rs`、`src/main.rs`）：支持同步更新 `AppsUseLightTheme` / `SystemUsesLightTheme` 并异步广播 `ImmersiveColorSet`；主面板「勿扰」按钮与 `settings.do_not_disturb` 双向同步并即时刷新边缘微光。
- **零轮询隐形系统微提示**（`src/system_status.rs`、`src/dock.rs`、`src/render.rs`、`src/main.rs`）：使用 `RegNotifyChangeKeyValue` 监听 ConsentStore 麦克风/摄像头占用、动态加载 `iphlpapi.dll` 订阅 `NotifyIpInterfaceChange` 并通过核内路由查询判断断网、结合 `WM_POWERBROADCAST` 检测未充电低电量（`<= 20%`）；仅在异常/占用触发时于 `Control` 按钮右上角绘制带底色光晕的微状态点，并在控制中心顶部展示可点击直达对应页面/隐私设置的横幅。

### 第一档：macOS 质感、废纸篓槽位与对齐 macOS 的应用动画

- **应用连点**：旧路径在还原尚未提交时再次读取到已最小化的 HWND，可能重播还原，切换到其他窗口也可能迟到激活前一窗口。现在单窗从最近提交的画面反向播放，复用原快照与图标位置，剩余时长按距离缩短。多窗口组重复激活同一还原目标时沿用当前动画。连点图标保留弹跳进度和原槽位命中。新增三项回归覆盖两帧之间多次点击、跨窗口取消、还原交接后分派，以及弹起时点击原位置。实际桌面连点观感待验证。
- **`macOS` 真玻璃与深浅双色**（`src/theme.rs`、`src/settings.rs`、`src/render.rs`）：新增 `ThemePreset::MacosDark`（`macos-dark`），为 `ThemePreset::Macos` 与 `ThemePreset::MacosDark` 在 `Pill` 形态启用 Windows 11 `HostBackdrop` 真背景模糊与内外双发丝玻璃描边；`follow_system = true` 时在 macOS 预设下自动随系统切换浅/深色玻璃，`glass` 默认暖瓷玻璃与其余预设保持兼容。
- **可选 Squircle 统一图标底板**（`src/settings.rs`、`src/preferences.rs`、`src/render.rs`）：新增 `uniform_icon_tiles` 设置（默认 `false`），开启后为应用/快捷方式/文件位图提供统一圆角方砖底衬与柔和投影。
- **右侧原生废纸篓槽位**（`src/trash.rs`、`src/apps.rs`、`src/dock.rs`、`src/render.rs`、`src/main.rs`）：新增 `ItemRole::Trash` 与 `trash_enabled`（默认 `true`），使用 `SHQueryRecycleBinW` + `SHChangeNotifyRegister` 零轮询监听空/满状态并在矢量图标上区分空篓/满篓；支持左键打开废纸篓、右键「打开 / 清空废纸篓」以及拖放文件移入回收站（`FO_DELETE | FOF_ALLOWUNDO`）。
- **macOS 对齐的冷启动弹跳、瞬间切回与真实窗口 Genie 最小化 / 还原**（`src/dock.rs`、`src/launch_anim.rs`、`src/windows_list.rs`、`src/main.rs`、`src/settings.rs`、`src/preferences.rs`）：
  - **问题根因与参考**：旧版在冷启动时先向屏幕中心弹出占位磨砂假卡片（`ColdLaunchBloom`）又在真实窗口出现时弹出第二张卡片（`ColdLaunchSettle`），且后台窗口激活延迟 118ms 并伴随 `HWND_TOPMOST` Z 序跳变，最小化/还原则与 Windows 原生 DWM 动画直接碰撞闪烁。本次参考 Windhawk `macos-minimize-animation`（`ramensoftware/windhawk-mods` / `Potassiumuncher/MacOS-Animation-for-windows`）与 `SekiroKenjii/macos-genie`、`zzag/kwin-effects-yet-another-magic-lamp` 等开源实现，采用零进程注入的纯原生 Direct2D 方案重构。
  - **冷启动弹跳与后台切回**：`Dock::frame()` 改用物理抛物线弹跳 `parabolic_bounce`（`4p(1-p)`），冷启动应用时 Dock 图标连续弹跳（含落底停顿 `0.14s`，上限 6 跳 / 6s）并在匹配窗口出现后完成当前空中跳跃平稳落回基线，不再闪烁假卡片；已打开的后台可见窗口改为零延迟直接激活，消除多余遮罩与 Z 序抖动。
  - **真实窗口捕获与无闪烁 Genie 过渡**：点击前置单窗最小化或从最小化还原时先收起悬停预览，通过 `PrintWindow`（`PW_RENDERFULLCONTENT`）+ 屏幕 `BitBlt` 回退捕获真实窗口并按非最大化状态裁切抗锯齿圆角，存入 6 项有界 LRU `SnapshotCache`；在无所有者（`HWND::default()`）且紧贴 Dock 下方的共享 GPU DirectComposition + Direct2D 透明覆盖层上将窗口快照投影到 56 个共享边界的梯形，构成 S 型 Genie 动画（缓存未命中时回退渲染圆角主题窗口卡）。使用 `DwmFlush()` 同步首帧/末帧与短暂 `SETTLE_DURATION`（64ms）交接掩蔽，并在 `ShowWindow` 交接窗口期使用作用域内 RAII `DWMWA_TRANSITIONS_FORCEDISABLED` 与无广播/无写盘内存态 `SPI_SETANIMATION` 抑制原生系统动画碰撞；`force_foreground` 仅在 `SetForegroundWindow` 失败时才走置顶回落，`restore_behind_overlay` 不再把窗口提到覆盖层上方。
- **回归证据**：327 项测试全部通过，覆盖 `parabolic_bounce` 抛物线对称峰值、多跳冷启动弹跳与匹配后平稳落地、`reconcile` 期间弹跳保持与 `reduce_motion` 取消、Genie 首尾边界精确收敛、S 型漏斗单调收窄、`strip_projection` 退化宽度有限性与梯形四角精确投影、上方图标回落、Genie/Settle 不透明度曲线、`PrintWindow` 阴影边框裁切与全黑检测、GDI 零 Alpha 修正与圆角抗锯齿以及 `rcNormalPosition` 工作区与 7px 边框缩进。实际桌面视觉与无闪烁观感待在交互桌面切换最新版复测确认。
- **侧边锯齿**：旧版按每条水平带的中点计算一个宽度，窗口收窄时侧边形成台阶；新版通过 `genie_edges` 与 `strip_projection` 将截图投影到 56 个共享边界梯形。使用 Direct2D WARP 离屏绘制，窗口为 1000 × 700 像素，变形进度 45%，不透明度 50%。同一段 350 条扫描线中，旧版侧边相邻行最大横移 17 像素，新版不超过 2 像素，内部接缝行数为 0，横纵渐变采样通过检查。
- **间歇性直接显示**：固定项和运行项在点击时临时重新枚举到窗口，旧路径直接调用原生切换。两个入口现复用常规动画分派，并在点击时读取当前前台全屏状态。冷启动播放图标弹跳，未最小化的后台窗口直接切回，最小化或还原使用 Genie。新增测试检查重新枚举后的调用路径和全屏判断入口。用户遇到的那一次点击尚无交互桌面记录。

### ChatGPT 固定与启动

- 本机开始菜单将 ChatGPT 注册为 `OpenAI.Codex_2p2nqsd0c76g0!App`，快捷方式另带 `com.openai.codex` 标识。旧版 Dock 识别出 Codex Agent 后，进入缺少固定命令的右键菜单。新菜单可保存固定项，商店版使用注册入口启动。图标助手实测从该入口取得 32 × 32 像素的图标。
- 回归覆盖原生菜单的固定与移除命令、配置保存与重读、关闭窗口后保留固定项、再次识别多个窗口、Agent 区开关，以及新旧程序文件名的启动映射。

### 程序抽屉应用名称

- 原有图块高 69 DIP，图标下方只剩 23 DIP，换行后的第二行会被绘制边界裁掉。现在使用绘制时的 DirectWrite 字体与列宽度量完整名称，每行按最高的图块展开。短名称单独成行时仍为 69 DIP。重开复用上次的名称高度，列宽或 DPI 改变时重新度量。
- 在隔离桌面使用实际抽屉布局与 Direct2D 绘制，对五个名称在 100%、125%、150%、200% 缩放下的输出与放宽下边界的参考图逐像素比较。旧版的 16 组多行名称均被裁切，新版 20 组均与参考图一致。100% 下 Epic Games Launcher、英雄联盟 WeGame版、Visual Studio Code 各占两行，另一个四行长名也完整显示。原始记录位于 `outputs/drawer-label-ab-20261123/pixels.log`，对照图为同目录的 `comparison-150.png`。
- 回归测试覆盖不同列宽与六档字体缩放、中英文混排、无空格长名，以及长短行混排后的拖放位置、行间隙、分类间隙和末尾插入。

### 程序抽屉首屏图标呈现

- 上一版的图标解码每批结束就会刷新抽屉；GPU 已缓存时也有逐行入场的延迟。当前实现让图块与面板共用同一变换，可见图标准备齐后在一次绘制中显示。打开期间的扫描刷新保留已显示的位图，鼠标悬停和开场动画也遵守同一显示时机。
- 若个别图标来自慢速 Shell 扩展，从第一张新位图就绪起等待 240 ms 后可先显示已有结果，剩余可见项结束时统一补齐。无来源或提取失败的项目保留占位，缓存命中的图标重开时直接使用。
- 隔离 Windows 桌面用相同的 120 个应用、25 个可见图标逐帧记录成功的 Direct2D Present。6 次清空 GPU 缓存、保留磁盘 BMP 的打开中，旧版每次分 5 帧替换图标，新版每次在同一帧替换 25 个；真图与占位混排帧数中位数 11 → 0。首个真图出现的中位数 47 → 158 ms，同时整个首屏完成时间 176 → 158 ms。另 5 次 GPU 热缓存打开，整个首屏完成时间 96 → 18 ms。数字度量应用提交时刻，实际 Shell 提取和显示器呈现延迟另计。原始记录位于 `outputs/drawer-presentation-ab-20261123/{baseline,candidate}.log`。

### 前一轮程序抽屉打开性能基线

- 抽屉优先提取和解码可见图标，每批最多 6 个可见项。刷新复用 GPU 位图，关闭中暂停派发，快速重开后继续加载。开场动画跳过完全不可见的图块，动画结束后抽屉只在内容或交互变化时重绘。
- 后台扫描比较桌面条目、固定项配置和解析后的启动目标。重复快照跳过抽屉和主条重建，显式刷新、程序增删或快捷方式改指向仍会通知界面。
- 在隔离 Windows 桌面使用实际抽屉入口和共享 GPU，对 `ba91fbf` 和优化后的加载路径各测 11 轮。固定 120 个项目，磁盘已有 BMP，6 轮清空 GPU 图标缓存。打开调用返回中位数由 18.2 ms 降至 7.9 ms，首个可见图标就绪由 566 ms 降至 57 ms，整个首屏由 658 ms 降至 179 ms。其余 5 轮 GPU 热缓存的打开调用中位数为 6.8 ms → 9.1 ms。
- 计时覆盖窗口调用与可见图标的 GPU 就绪时间。完全无磁盘缓存时的 Shell 提取耗时及显示器呈现延迟未单独测量。原始对比记录位于 `outputs/drawer-latency-lab-20261123/{baseline,candidate}.log`。

### 程序抽屉与控制中心卡片

- 修复控制中心再次点击时立即消失。原按钮处理与失焦处理都直接销毁 HWND，现与抽屉共用 130 毫秒 Genie 收起曲线，并在最后一帧释放窗口。隐藏原生窗口回归覆盖按钮关闭、切焦与同一次鼠标抬起、内页改高后收起、半途反向展开、末帧释放及禁用动画时直接关闭。
- 程序抽屉和控制中心共用应用还原的 320 毫秒 Genie 曲线与抗锯齿梯形绘制。两者在自己的透明窗口内投影完整卡片，按按钮的横向位置展开。开场复用卡片位图，在内容改变时重绘，结束时释放。D2D WARP 像素回读验证了透明首帧、逐步展开、动画中内容刷新和原尺寸末帧。命中回归覆盖抽屉的滚动区、分类底栏、控制中心的声音设备按钮和音量滑块。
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
