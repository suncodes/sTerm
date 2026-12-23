# Agent 模式

更新于 2026-12-23。当前 Windows 验证版本为 Claude Code 2.1.322、Codex CLI 0.170.0、Antigravity CLI 1.6.2。Pi 沿用终端模式。页面与入口按 [已确认原型](agent-mode-prototype.md) 调整。

Claude、Codex 和 Antigravity 的正文与网页双向交互支持 Windows 与 WSL。Antigravity 已验证 API Key 独立会话，Windows 支持原生 RPC 交互，Linux 依据后端发现能力使用原生 RPC 或存档接入。SSH 提供原始终端分享和已有原生状态识别。

## 使用

1. 开启「设置 → 远程访问」，保留「设置 → 集成 → 自动接入终端中的 Claude / Codex / Antigravity」开启，然后在 sTerm 的 PowerShell 7、Windows PowerShell 或 CMD 中照常输入 `claude`、`codex` 或 `agy`。仅需在群内查看正文时，也可以通过飞书实时进展启用本地接入。 [飞书实时进展](feishu-notifications.md#实时进展)
2. 到「设置 → 远程访问 → 会话权限」设置默认分享、默认允许输入及单个会话例外。沿用原有首次默认：远程服务关闭，默认分享开启，默认输入关闭。Agent 可操作时两端同时输入，无需接管。
3. 开启远程访问，通过现有二维码、访问码或配对链接连接。网页切换「终端 / Agent」；同一标签可同时出现在两种模式中，启动 Agent 保留终端分享。手机通过右侧列表切会话，宽屏通过 Tab 或列表切换。
4. 网页显示实际消息、工具、思考摘要和实时输出。模型、权限、审批、停止都有按钮或选择面板，按当前 Agent 的实际能力显示。
5. 「停止生成」只中断当前回合。「更多 → 结束 Agent 会话」需要确认，仅结束对应托管 Agent，保留其 Shell、网页历史和其他会话。「不分享」仅撤销网页访问，电脑继续使用。

每次启动 Agent 时，Shell 检查自动接入开关，以及远程访问或飞书实时进展是否可用。关闭自动接入，或者两种用途都关闭时，之后启动的 Agent 使用原生 CLI。开关调整后，已运行的托管会话可以继续使用。后开启远程时，已有原生会话可分享终端，结构化模式需要退出 Agent 后通过 resume 重新启动。基础原生状态识别和悬浮窗不依赖结构化接入。关闭终端标签或退出 sTerm 会结束该标签内的 Agent。

终端上方不再显示占用高度的接入提示条。底部固定状态栏仅在远程开启时显示「远程已开」，悬停查看当前标签的接入、分享和操作权限，点击打开远程访问设置。切换标签使用缓存立即更新，后台分享同步不阻塞显示；标识显隐不改变终端尺寸。

不会为接入写入用户 Shell profile、修改全局 PATH、修改 CLI 的用户配置，或接管在别处已经运行的进程。仍使用 CLI 自己的 API Key / 模型网关配置，无需官方云端远程功能。

新建 PowerShell 标签页时，若 `agent-shell.ps1` 无法加载并提示「在此系统上禁止运行脚本」，请先检查当前会话的执行策略。 [PowerShell 脚本执行策略排查](../KNOWN_ISSUES.md#powershell-禁止运行-agent-初始化脚本)

## CLI 版本兼容规则

Windows 与 WSL 共用最低版本判断，按语义版本比较；高于下限的版本不因未列入测试记录而被拒绝。低于下限或版本无法识别时提示原因，自动接入保留原生 CLI。

| Agent | 最低版本 | 接入必需能力与依据 |
| --- | --- | --- |
| Claude Code | 2.1.287 | [官方更新记录](https://github.com/anthropics/claude-code/blob/v2.1.287/CHANGELOG.md)首次加入 Claude Mods；[该版类型声明](https://github.com/anthropics/claude-code/blob/v2.1.287/mods/types/claude-code.d.ts)提供会话身份、历史、流式事件、HTTP 与时钟接口 |
| Codex CLI | 0.145.0 | `--remote`、令牌认证以及 `thread/items/list` 的 `ThreadItemEntry` 返回格式；[0.145.0 发布记录](https://github.com/openai/codex/releases/tag/rust-v0.145.0)、[该版历史协议](https://github.com/openai/codex/blob/rust-v0.145.0/codex-rs/app-server-protocol/src/protocol/v2/thread.rs) |
| Antigravity CLI | 1.6.2 | 原生会话 ID 回调、本地 HTTP 状态流或 Linux 原生 transcript 存档，1.6.2 已通过 API Key 模式隔离联调 |

Codex 的令牌摘要认证在 0.121.0 加入，`thread/items/list` 在 0.143.0 加入，但 0.143.0 / 0.144.0 的历史条目格式尚未包含当前适配器使用的回合身份封装；带该封装的分页历史在 0.145.0 提供，因此下限取 0.145.0，而非本机测试版本。

下限表示所需接口已经引入或实际验证可用，启动、协议握手与会话绑定仍检查实际结果。当前实测版本为 Windows Claude 2.1.322 / Codex 0.170.0 / Antigravity 1.6.2、Linux Claude 2.1.322 / Codex 0.173.0 / Antigravity 1.6.2。交互结果以原生接口确认为准。

## 启动兼容范围

### 新环境要求

| 环境 | 当前接入要求 | 新环境常见失败点 |
| --- | --- | --- |
| Windows | PowerShell 7、Windows PowerShell 或 CMD，sTerm 可定位相应的 Claude、Codex 或 Antigravity exe，CLI 模型配置与本机 loopback 通信可用 | 安装或 PATH 调整后旧 sTerm 进程仍继承旧环境、Shell 只有函数或别名但找不到原生 exe、PowerShell 执行策略或组织策略禁止包装脚本 |
| WSL | x64 或 ARM64 发行版，具备 bash；完整 sTerm 安装包中的原生辅助程序可执行；Linux 原生 CLI 及自身依赖可用；用户运行时目录可写且可执行，Linux loopback 通信可用 | 精简环境缺少 bash、资源文件缺失或损坏、目录禁止执行、用户终端本身无法找到 CLI / Node、自定义启动参数或嵌套 Shell 绕过包装 |

Windows 接入从 sTerm 进程的环境查找 Claude 和 Codex。PowerShell 中的 Antigravity 包装使用当前 Shell 解析出的 `agy.exe`，CMD 使用现有原生程序发现流程。WSL 已改为随包提供的静态 Rust 辅助程序，无需安装 Python、Rust、GCC、nvm 或 conda；Agent 自身的依赖仍需满足。交互 bash 加载 `.bashrc` 后，启动包装从该终端解析 CLI，CLI 版本检查和 Codex 后端启动均使用该终端的 PATH、配置目录与环境。终端环境保留在 WSL 内，宿主只接收临时上下文标识；不会把整个环境发送到 Windows、网页或飞书。Windows npm 的 `.cmd` 伴随启动器会被排除，避免误接 Windows CLI。

同一 WSL 标签退出 Agent 后再次启动时重建本次后端，避免沿用旧 Node / 配置目录。辅助程序通过发行版架构选择资源并校验 SHA-256，在用户运行时目录创建本会话的启动包装，结束时清理。此改动解决 sTerm 自身的 Python 与辅助进程 PATH 差异，不代替 CLI 安装、登录或模型配置检查。

已验证的 Linux 环境为 Ubuntu 24.04 x86_64，ARM64 产物已静态编译但尚未实机验收；Python 仅供测试脚本使用。最低 CLI 版本只代表所需接口已经引入，新版本仍可能改变协议或行为。接入需启用自动接入，以及远程访问或飞书实时进展；网页另需分享权限。环境不满足时显示失败原因并使用原生终端。

### WSL Linux 正文

本轮 Linux 正文使用原生辅助程序，CLI 最低版本遵循上述规则；不满足接入条件时继续原生 CLI，并提示未接入原因。先前 Python 辅助程序的验证版本与结果保留在历史测试记录中。

- 更新应用后新建 PowerShell 或 CMD 标签，输入 `wsl`，或 `wsl -d Ubuntu-24.04 --cd /work/project`。进入受控 bash 后照常输入 `claude`、`codex` 或 `agy`。应用不修改 Linux 的 Shell profile 或全局 PATH。旧版 WSL 的目录差异由 Linux Shell 内切换目录处理。
- 开启自动接入，并启用远程访问或飞书实时进展后，通过上述包装启动 / 恢复的会话可以提供正文。网页查看还需允许分享，飞书另按通知设置判断。
- WSL 默认输入关闭。在会话权限中允许输入后，网页可发送、停止，Claude 和 Codex 还支持原生审批和回答问题。模型等设置按各 Agent 已验证的能力显示，Antigravity 独立存档模式的审批和选择题通过原始终端处理。
- WSL 的「更多 → 结束 Agent 会话」仅在启动进程身份确认后启用，结束目标 Agent 与本终端自有后端，保留 bash、网页历史和其他会话。停止生成只中断当前回合。
- 审批可以长时间等待；终端先处理、停止回合或切换会话会使旧回答失效。网页刷新恢复待办，断线结果未知时不自动重发，不默认批准；首次登录、目录信任和未提供结构化接口的提示仍在原生终端处理。
- 会话最近历史来自所在环境的原生接口，支持原生新建、清空和恢复后的身份切换。Antigravity 支持原生存档的有界历史分页。Linux Claude 提供有限的最近历史。
- 辅助资源在 Linux 用户的 `~/.local/share/sterm/runtime/<随机标识>` 内，正常退出时清理本次资源。Codex 后端由对应终端的辅助进程持有，不连接 Windows app-server，也不接管已有 daemon。
- `wsl.exe` 完整路径、直接调用 Linux 可执行文件绕过函数、外部 `ssh.exe`、嵌套 SSH 和 tmux / screen 的自动接入不在首期保证范围。已有未接入进程需退出后通过包装恢复。

SSH 当前使用服务器原生 Shell，不再投放 Agent 辅助进程、请求额外 exec 通道或注入 Agent 包装；原始终端仍可按分享权限接管。重新构建后需重连 SSH 才使用该行为。先前 SSH 正文的受控实验保留为历史记录，实际结果及未执行项见 [测试记录](wsl-ssh-agent/06-测试记录.md)。

### Windows 原生 CLI

- Claude 普通交互、常用参数及原生 --resume 通过本次 --plugin-dir 加载桥接。
- Codex 普通启动、单个初始 prompt、resume 会话 ID、-m / --model、-s / --sandbox、-a / --ask-for-approval、-C / --cd、--no-alt-screen 可接入。
- Codex 新会话由原生 TUI 创建，sTerm 不再为了持久化空会话写入固定名称。首轮正文、审批与问答经当前 TUI 的认证代理同步，首次原生持久化后再接入独立历史订阅；网页与终端仍操作同一个 thread。原生自动标题与用户 `/rename` 正常同步，未命名时网页暂显示 `codex · 目录名`，该显示不写回 Codex。
- 先前已被命名为 `sTerm Agent` 的历史会话保持原值；原始标题无法从该固定值可靠还原，可在原生终端用 `/rename` 手动调整，本次不批量改写历史数据。
- 接入后的 Codex TUI 显式携带 -C 与本次解析后的绝对工作目录，原生 /resume 默认按该目录筛选。用户指定的相对目录先按当前 Shell 目录解析；历史列表与选择器由原生 CLI 提供，保留主动查看全部历史的入口。
- 已接入的 Codex 在 TUI 内使用 /new、/resume 或普通 /fork 时，网页跟随该终端成功附加的原生会话；列表查询和历史预览不会切换网页。每个终端通过独立认证的本机代理连接共用 app-server，不能按目录或其他会话的活动推测归属。已由另一终端托管的会话会提示切换到已有终端。
- Claude 的 /clear、/resume、/branch 通过 classic.SessionStart 和当前原生 session ID 同步；不等待下一次模型回合。切换时旧输入、审批、流式片段和迟到工具结果失效。
- Codex `resume` 选择器、`--last`、`--all` 等已支持的恢复参数继续由原生 TUI 处理，确认实际会话身份后绑定网页。配置覆盖、profile、自定义 `--remote` 等未接入参数仍使用原生 CLI。
- 版本不兼容或接入失败时提示原因，继续原生 CLI；帮助、版本、非交互命令保留原有行为。某些未支持参数会提示「未接入网页 Agent 模式」。
- 首次信任、登录、权限确认等原生对话框仍在电脑终端处理；不用网页假装已经接入。

### Antigravity API Key 独立模式

- 安装 Antigravity CLI 1.6.2 或更新版本，按原生 CLI 的方式配置 API Key，确认新建的 sTerm 终端可以运行 `agy --version`。启用自动接入后，直接运行 `agy` 即可启动独立交互会话。
- sTerm 使用本次启动的 `--no-server` 和临时 title 回调绑定原生会话。新的空白会话可能要在电脑终端发送第一条消息后才获得原生 ID，此后即可在网页查看并操作同一会话。
- 支持 `agy -r <会话ID>` 恢复历史。Windows 原生存档可以从工作区列表选择恢复。原生 `/clear` 会切换到新的会话 ID，已有网页操作随会话身份切换失效。
- Windows 网页可阅读实时正文、思考、工具和有界分页历史，显示当前原生模型。允许输入后，可在就绪状态发送多行文本、停止当前回合、批准一次或拒绝权限请求，并回答或取消受支持的选择题。模型切换、执行权限模式、长期授权和其他高级交互在原生终端操作。
- WSL 中 AGY 1.6.2 的普通独立模式不会生成后端发现文件。此时 sTerm 通过原生 title 回调和 transcript.jsonl 读取已写入的消息、工具结果、模型及回合状态，使用原生终端输入发送消息和 Esc 停止。审批与选择题在原始终端完成，网页和飞书会显示等待状态。已验证 Linux x64 的历史分页、恢复与终端生命周期。
- 连续 Ctrl+C 或 `/exit` 退出后保留 Shell，可在同一标签再次运行 `agy`。显式共享服务器、Agent View、自定义 title、外部 `--settings` 文件和其他未支持的启动参数继续使用原生 CLI。

## 能力

| 能力 | Claude Code | Codex | Antigravity（Windows 独立会话） |
| --- | --- | --- | --- |
| 同一实例的原生终端与网页双向操作 | 支持 | 同一 app-server / thread | 同一 TUI 后端及 conversationId |
| 文本、实时输出、历史和工具 | 有限快照 | 有限快照 | 原生状态流与有界历史分页 |
| 空闲时切模型 | CLI 提供的选项 | model/list，等待原生设置通知 | 显示当前模型，原生终端切换 |
| 当前回合停止 | 绑定 turnId | 绑定 turnId | 当前原生会话的取消请求 |
| 批准一次 / 拒绝 | 原生和网页任一侧处理 | 原生和网页任一侧处理 | 支持已映射的单次权限请求 |
| 权限操作 | 进入 Plan；计划确认单独处理 | 原生权限目录、Read Only / Default / Full Access、可用 Auto-review 与自定义 profile | 执行模式及长期授权在原生终端操作 |
| 运行中追加 | 原生安排，无完整队列编辑接口 | turn/start 追加及原生队列增删改序/执行 | 空闲时可发送 |
| 刷新 / 断线补齐 | 快照与游标恢复 | 快照与游标，重连同 thread | 快照、有界分页和有限次数原生重连 |
| 结束 Agent | 托管进程退出，Shell 保留 | 托管 TUI 退出，Shell 保留 | 托管 TUI 退出，Shell 保留 |
| 交互问题 | AskUserQuestion 多题、多选、自由回答和预览 | 阻塞问题与协议提供的结构化异步问题 | 支持原生选择题和取消 |
| MCP 表单与 URL | 类型化交互，复杂界面回电脑端 | 类型化交互，外部专用验证回电脑端 | 原生终端操作 |
| API 重试 / 失败 / 中断 | 显示原生公开信息；guard 可能隐藏 HTTP 细节 | willRetry 与实际终态分开展示 | 显示已映射的错误及回合状态 |
| 安全阻断 | 按原生结果显示 | 独立说明卡；具备实时材料时明确确认继续，缺少材料时切换共享会话 | 专用交互在原生终端处理 |
| 子 Agent 与并发 | 独立任务状态、来源和内容 | 父子 thread 状态与内容，首次订阅可能延迟 | 暂待验证 |
| 图片、附件 | 暂不支持 | 暂不支持 | 暂不支持 |

「Agent 执行权限」与「网页分享权限」分开：Agent 使用只读执行策略时，网页仍可提交要求。模型和权限变更携带设置修订号，冲突会被拒绝并显示原因。

Claude 追加提示只表示原生接受，不保证已经执行；Codex 的队列面板读取真实原生队列。停止当前回合不承诺清空原生输入队列。审批回执以原生请求结果为准，并发时不保证是哪一侧的决定胜出；请以工具结果为准。

## 页面行为

- 灰色主题、连接栏、4 px 控件圆角、手机单会话栏与右侧列表、宽屏 Tab。终端和 Agent 页右上角均显示相同的「终端 / Agent」切换控件，以高亮与 aria-current 标记当前页面，共用导航样式与窄屏断点。
- 消息独立排版、Markdown 安全渲染、工具结果折叠；只展示协议提供的思考摘要。
- 问题、审批、权限、计划和 MCP 表单显示在输入框上方的卡片，阻塞和异步问题均默认展开，可手动收起或主动放大；不自动弹出遮罩，答案草稿不因轮询丢失。异步问题允许 Codex 继续工作，无统一网页答题时限，不因后续执行或正常回合结束自动收起。
- 发送按钮固定 72 × 44 px；多行输入、中文及 Ctrl/Cmd + Enter 发送。
- 网页只读或断线时收起输入区；每会话草稿分别保存，刷新和重连恢复，结果不明的输入不自动重发。
- Agent 页面显示尺寸不会改变电脑 PTY；终端模式保留接管、归还和尺寸同步规则。接管终端期间仍可提交结构化 Agent 操作，两种模式遵守同一标签的分享与输入权限。
- Agent 退出后，终端模式回到原 Shell 并保留分享；Agent 历史在当前 sTerm 运行期间保留，关闭标签或同标签启动新 Agent 后由新实例替换。

## 本地通信与数据

sTerm 复用一个对外网页入口、配对 Cookie、访问码、Origin 校验及隧道。内部有一个 Shell 启动桥、一个共用 Claude Mod 和 Antigravity 身份回调的桥，以及一个供多个 Codex thread 使用的认证 loopback app-server。Antigravity 使用其原生 TUI 自有的 loopback HTTP 后端。浏览器不直接访问这些端口。

Windows 启动包装生成在应用数据目录 agent-runtime/shell，通过当前 Shell 的函数或局部 PATH 加载。凭据绑定当前 sTerm 实例、终端标签和代际；退出后失效。WSL 的 `wsl` 包装通过独立进程管道加载 Linux 会话包装。SSH 不加载 Agent 包装。直接输入完整 exe 路径或外部 SSH 不经过这些入口。

Claude Mod 位于 agent-runtime/claude/<runtimeId>，本次启动通过 --plugin-dir 加载；桥接令牌通过独立子进程环境传入。Codex 后端使用认证令牌，命令行仅传摘要；每个 TUI 使用独立 runtime 令牌接入本机代理，代理持有上游令牌。模型 API Key 不发给网页。

Antigravity 通过本次启动的 title 回调和 TUI PID 绑定实际原生会话。提供发现文件的后端使用 `~/.gemini/antigravity-cli/daemon/cli_<port>.json` 中的发现信息及 CSRF 凭据，并建立单个状态流订阅。Linux 独立存档模式在所在环境按原生 title 回调读取有限的 transcript.jsonl 页面，通过现有管道传递正文。Windows 工作区历史从 `conversation_summaries.db` 只读查询，Windows 和 WSL 的进程退出均使用一次性等待通知。

接入时核对原生进程路径及父进程，只托管当前 Shell 创建的 Agent。网页结束 Agent 不按进程名称批量终止，不结束已有安装版或其他终端会话。

快照 protocolVersion=1，使用 seq、runtimeId、原生 sessionId/threadId 和终端 generation。Codex 按原生游标读取最近最多 800 条记录，Claude 按原生消息顺序恢复最近最多 500 条及桥接大小上限，Antigravity 初始订阅最近 60 个原生步骤。宿主快照另受 2 MiB、单条 64 KiB 等限制。超限保留最近内容，网页可在原生历史分页接口可用时向前加载。历史读取失败明确提示并保留已有内容。

会话切换期间拒绝网页写入，成功后强制刷新快照并恢复当前会话的历史、权限和状态。切换失败或原生结果不明时，网页保持暂停并提示在终端重新选择；不会把输入发送到之前的会话。草稿按 runtimeId 与原生 sessionId 隔离，保存在当前浏览器标签页的 sessionStorage；恢复旧会话时取回对应草稿。Claude 桥接换绑同时校验上一会话 ID，拒绝迟到快照把网页改回旧会话。

网页命令以 commandId 去重；结果不明时查询回执、不重发输入。取消分享、降权、撤销设备和替换会话后，未分发的操作会被拒绝。

## 隔离验证

使用独立 sTerm-Agent-Dev.exe、不同应用标识、项目 .tmp/ 内的应用数据、CLI 配置、WebView 和 Google Chrome profile。安装版 D:/software/install/sTerm/sTerm.exe 继续运行。

本地 Anthropic / Responses SSE 模拟模型用于可重复验证；CLI、ConPTY、工具执行、审批与网页是实际链路。已检查两 Claude、两 Codex 的自动接入、独立路由、双端输入与审批、模型请求、Codex sandbox、网页停止、断线恢复、草稿恢复、只读拒绝、设备撤销、结束 Agent 保留 Shell 与其他会话、响应式页面不改变 PTY。

2026-11-27 续接验证修复了两项退出问题：生成中“结束 Agent 会话”的确认框不再被状态轮询关闭；Codex TUI 退出或标签关闭后，会取消对应后台活跃回合并释放订阅。已结束会话的网页历史继续保留，但不再作为活跃 Agent 运行。

本轮补齐交互类型、原生权限目录、Codex 队列、重试与终态、子 Agent 内容，详细实现与限制见 [交互清单](agent-interactions.md) 和 [开发计划](agent-interactions-development-plan.md)。新增回归包含 Claude 超过 10 秒的真实等待、选择题按完整题干回答、原生取消、双端竞争及子任务独立归属。

前端和 Rust 检查：

~~~powershell
npm run build
npm test
cargo test --manifest-path "src-tauri/Cargo.toml" --lib -- --test-threads=1
~~~

完整独立联调使用 PowerShell 7、上述已安装 CLI、Google Chrome 和已有 Python websocket-client：

~~~powershell
pwsh -NoProfile -File "scripts/test-agent-mode.ps1" -ChromePath "C:/path/to/Google/Chrome/Application/chrome.exe"
~~~

脚本创建项目 .tmp/ 下的独立配置与模拟服务，构建临时调试版，验证后退出进程并尝试清理。调试时可加 -KeepArtifacts。不会读取真实 API Key、更新已安装 sTerm 或升级 CLI。

使用 -SessionsOnly 专门验证真实 TUI 内部切换：Codex /new 与 /resume 选择器、Claude /clear 与 /resume，检查历史恢复、草稿隔离、Chrome 输入在当前终端出现，以及同目录另一会话不串线。

Antigravity 独立联调使用以下入口，覆盖实际 AGY CLI、ConPTY、网页 HTTP API 和本地 Gemini 模拟服务。测试配置、模型请求与会话历史存放在项目内的隔离目录。

~~~powershell
pwsh -NoProfile -File "scripts/test-agent-mode.ps1" -AntigravityOnly
pwsh -NoProfile -File "scripts/test-agent-mode.ps1" -AntigravityFeishuOnly
pwsh -NoProfile -File "scripts/test-agent-mode.ps1" -AntigravityWslOnly -WslDistribution "Ubuntu-24.04"
~~~

已验证 API Key 模式下的原生状态、同会话多行输入、权限审批、选择题、停止、历史分页、同目录会话隔离、Ctrl+C 退出、恢复及 `/clear`。Windows 飞书进展与普通完成通知通过真实投递验证，WSL 独立存档模式通过实际 CLI 联调。Google 登录态共享服务器、Agent View 尚待对应环境验收。详细记录见 [Antigravity 开发计划](antigravity-agent-development-plan.md)。

## 尚需验收

真实 API Key / 自定义网关、实际手机软键盘、公网连接及发行安装包尚未验收。Codex --remote 与 thread/settings/update 为实验接口，升级 CLI 版本后需重新验证。Claude 当前权限从原生提交事件更新；ExitPlanMode 作为独立计划确认，其他权限模式仍回原生终端。Claude guard 隐藏的重试细节及 Codex 无通知的内部重试不能逐次显示。
