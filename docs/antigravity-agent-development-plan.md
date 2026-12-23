# sTerm Antigravity CLI Agent 接入开发计划

日期为 2026-12-23，当前基线为 sTerm v0.3.8、Antigravity CLI（`agy`）1.6.2。基础兼容、Windows API Key 独立会话和 WSL 独立存档模式已经实现，并通过实际 CLI 与隔离 sTerm 的集成回归。共享服务器及高级原生设置按原生接口和认证环境继续验证。

## 1. 当前验证结果与目标

- [x] 本机 sTerm 已更新到 v0.3.8。重新启动会话后，当前 PATH 能解析 `agy.exe`，直接执行 `agy --version` 返回 `1.6.2`，退出码为 0。
- [x] 已核对本机 CLI 帮助。`agy acp` 提供 stdio JSON-RPC 服务，`agy server` 和 `agy --server` 提供共享本地服务器，`--settings` 支持仅当前启动生效的设置覆盖。
- [x] 已核对官方文档。共享本地服务器自 1.6.0 起支持多个原生终端共同访问实时会话，退出或分离终端后可以继续后台工作。[Agent View](https://antigravity.google/docs/cli/agent-view/#shared-local-cli-server)
- [x] 在 1.6.2 可执行文件中核对 OSC 7501 和本地语言服务器的协议描述，并通过隔离的 API Key 模式 TUI 实测主要状态与 HTTP/Connect JSON 请求。

目标是让用户在 sTerm 中照常运行原生 `agy`，自动识别 Antigravity、显示 Agent 状态，并将同一个原生会话接入现有网页 Agent 模式和飞书。建议内部 Agent 标识统一为 `agy`，显示名称为 Antigravity。基础终端接入支持普通原生运行，结构化接入遵循现有自动接入、分享及控制权限规则。

## 2. 接入路线与复用范围

用户当前使用 API Key 模式，原生共享服务器要求已登录的 Google 账户。隔离联调已确认 `agy --no-server` 为每个 TUI 创建独立的 loopback HTTP 后端，支持认证后的原生会话读取、Connect JSON 事件订阅和同会话消息发送。Windows 完整模式优先绑定这个独立后端。共享服务器和 ACP 的实时附加能力继续按相应环境验证，私有协议按运行时能力及版本处理。

```mermaid
flowchart LR
    T[原生 agy TUI] <--> S[Antigravity 独立后端]
    S <--> A[Antigravity 协议适配器]
    A <--> H[现有 AgentHub]
    H <--> W[网页 Agent]
    H --> F[飞书实时进展]
    T --> O[原生 OSC 状态识别]
    O --> U[终端标签、工作区与悬浮窗]
```

| 模块 | 复用方式 | 主要增量 |
| --- | --- | --- |
| 原生终端、远程终端 | 复用 PTY、输入输出、共享和控制机制 | 识别 `agy` 及原生参数 |
| 基础 Agent 状态 | 复用 `AgentOscChannel`、`AgentState`、`AgentTurn` | AGY 应用身份、原生事件与提交行为 |
| Windows 托管生命周期 | 复用 Shell 启动桥、Job Object、v0.3.8 一次性进程等待通知 | 共享服务器与 TUI 生命周期的区分 |
| 结构化运行时 | 复用 `AgentHub`、`Event`、`Action`、`Capabilities`、游标和回执 | Antigravity 协议客户端及事件映射 |
| 页面及飞书 | 复用消息时间线、审批问答、模型权限面板、通知进展 | Antigravity 标识、能力及原生语义映射 |
| 历史与工作区 | 复用查询、分页、工作区存储 | 原生会话查询、历史来源以及导入扫描 |
| WSL | 复用原生辅助程序、凭据绑定和管道转发 | Linux `agy` 解析、启动和服务器通信 |

现有 Windows 托管与启动入口见 [shell.rs](../src-tauri/src/agent_runtime/shell.rs) 和 [tunnel_process.rs](../src-tauri/src/tunnel_process.rs)。Agent 模式的公共协议和收尾机制见 [protocol.rs](../src-tauri/src/agent_runtime/protocol.rs) 和 [hub.rs](../src-tauri/src/agent_runtime/hub.rs)。

## 3. P0 原生协议与同会话可行性验证（最高优先级）

- 已实测 `AGY_CLI_OSC7501=on` 下的 `app=antigravity`、`blocked`（auth/question）、`idle`、`working`、`done`、`error` 及 Base64 `msg/title` 字段。Windows ConPTY 默认查询在当前探针中未启用状态上报，正常退出和连续 Ctrl+C 返回 Shell 均未收到原生 `clear`。sTerm 在子进程环境设置原生状态默认值，并通过 Shell `OSC 133;A` 提示符标记清理。
- 已实测 API Key 及未登录模式的 `agy server run` 返回需要已保存的 CLI 登录凭据。Windows 独立模式在 `~/.gemini/antigravity-cli/daemon/cli_<httpPort>.json` 上报 `pid`、`httpPort`、`httpsPort`、`lsVersion`、`csrfToken` 等字段，实际 HTTP 监听于 `127.0.0.1`，归属于该 TUI PID。Linux 默认独立模式的差异见 P4。
- `--settings` 中的临时 `title` 回调已实际获得 `conversation_id`、`session_id`、`agent_state`、`cwd`、`transcript_path`、模型和 reasoning effort。新对话在首条消息之前可能没有 `conversation_id`。
- 独立后端的 `exa.language_server_pb.LanguageServerService` 使用 HTTP JSON unary 及带 5 字节帧头的 `application/connect+json` 服务端流。已调用 `GetAllCascadeTrajectories`、`GetConversationMetadata`、`GetCascadeTrajectory`、`GetCascadeTrajectorySteps`、`GetAvailableModels` 和 `StreamAgentStateUpdates`。用现有会话的配置调用 `SendUserCascadeMessage` 后，本地模拟模型与同一原生 TUI 均实际收到对应消息。
- ACP 1.6.2 的 `initialize`、`session/list`、`session/new`、`session/prompt`、更新、`session/close`、`session/load`、`session/resume` 已通过隔离 API Key 模式测试，能加载原生 CLI 的已保存对话。实时附加共享服务器仍需已登录环境。

- [x] 采集主会话的实际 OSC 7501 能力查询、状态、应用标识与退出行为。后台 `id` 和迟到清除事件通过状态机测试覆盖，实际 Realtime Agent View 子任务需继续验证。[进度协议说明](https://antigravity.google/docs/cli/statusline/)
- [x] 核对独立后端的发现文件、进程 PID、loopback 地址、版本和 CSRF 认证。服务凭据留在宿主，网页沿用现有登录与分享权限。
- [x] 通过 `--settings` 的本轮 `title` 回调精确绑定实际 `conversationId`，并验证 `/clear` 会创建新的原生 ID。首条消息之前 ID 可能为空，已有会话恢复时使用实际 ID。
- [x] 在两个相同工作目录的隔离 AGY TUI 中验证独立会话，并从真实 sTerm 网页 API 提交消息、批准一次和拒绝权限、回答问题和停止回合。连续 Ctrl+C 退出其中一个会话后，另一个仍可用，同一 Shell 可以再次启动。
- [x] 在 API Key 独立模式验证官方 ACP 的 `initialize`、会话创建、列表、加载、恢复、提示及流式更新。
- [ ] 验证 ACP 的其余交互，以及是否能实时连接共享服务器中的同一个 TUI 会话。[ACP 接入](https://antigravity.google/docs/ide/extensions/acp/)
- [x] 验证 API Key 独立运行模式和未登录时共享服务器的拒绝行为。
- [ ] 验证已登录用户的共享服务器、ADC、自定义后端及 Agent View 的兼容边界。当前用户仅使用 API Key 模式，共享服务器需要另外的已登录测试环境。

已核对的独立后端原生方法及适用范围如下。

| 能力 | 原生方法与验证结果 |
| --- | --- |
| 会话列表和身份 | `GetAllCascadeTrajectories`、`GetConversationMetadata` 已实际调用，创建会话由原生 TUI 完成 |
| 历史与实时更新 | `GetCascadeTrajectory`、`GetCascadeTrajectorySteps`、`StreamAgentStateUpdates`、`RequestAgentStatePageUpdate` 已验证 |
| 双向消息 | `SendUserCascadeMessage` 已验证可向同一 TUI 发送；产品发送正文沿用原生 PTY 输入，以保留发送时实际模型、权限及用户配置 |
| 停止当前回合 | `CancelCascadeInvocation` 已验证，限定当前原生会话 |
| 原生审批和交互 | `HandleCascadeUserInteraction` 已验证一次性批准、拒绝和选择题回答，选择题取消的映射已通过相关测试 |
| 模型与权限 | `GetAvailableModels`、`GetCascadeModelConfigData` 可读，`ListAvailableModels`、`GetUserSettings` 未实现（HTTP 501），`GetPermissionSettings` 在 API Key 模式返回 HTTP 400 及不支持托管远程 Agent。当前显示 title 回报的模型及推理级别，高级设置在原生终端操作 |

Linux 独立模式的备选正文来源已采用经过身份核对的 `transcript.jsonl`。官方 `title` 和状态脚本提供 `conversation_id`、`transcript_path`、`agent_state` 等字段。实际验证了 title 随状态和已写入的存档变化回调，普通 title 与生命周期 Hook 的子进程环境均未获得 `ANTIGRAVITY_LS_ADDRESS` 和 `ANTIGRAVITY_CSRF_TOKEN`。观察与控制能力根据原生数据验证结果启用。[状态脚本](https://antigravity.google/docs/cli/title/) · [生命周期 Hooks](https://antigravity.google/docs/hooks/)

**验收条件**为原生状态格式已确认，完整 Agent 模式具备可复现的同会话双向控制证据。如果共享 RPC 尚无法可靠调用，基础终端兼容可独立推进，结构化正文和控制按照已验证能力分阶段启用。

## 4. P1 基础 Agent 兼容（可独立交付）

- [x] 扩展 `AgentName`、命令检测和应用标识映射，支持普通 `agy`、已支持的恢复参数以及明确的可执行文件路径。区分 `--help`、`--version`、`-p`、登录、服务器管理、ACP 等工具和非交互调用。
- [x] 复用 OSC 7501 解析及状态机，转换空闲、工作、等待操作、完成、错误和清除事件。后台 `id`、其他 Agent 的清除及终端间隔离已通过单元测试。
- [x] 增加终端状态点、Antigravity 名称、悬浮窗、工作区徽标及设置状态。已实测关闭远程访问后，新启动的 AGY 仍按原生 CLI 运行并报告实际 OSC 状态。悬浮窗的 Rust 序列化和前端会话过滤已通过测试。
- [x] 独立 TUI 实测整段 bracketed paste 会误提交首段，改为复用 Codex 的逐行粘贴与 Alt+Enter 换行，AGY 无需额外提交延时。已验证包含空行的原始正文、连续 Ctrl+C 返回 Shell 后重新启动，以及回合完成通知去重的相关测试。

涉及 [命令检测](../src/terminal/detect.ts)、[OSC 状态](../src/terminal/agentevents.ts)、[AgentState](../src/terminal/agentstate.ts)、[AgentTurn](../src-tauri/src/agent_turn.rs)、[悬浮窗](../src/overlay/main.ts)、[工作区侧栏](../src/workspaces/sidebar.ts) 及 [飞书通知](../src-tauri/src/feishu/mod.rs)。

**验收条件**为普通原生 AGY 可以继续使用，标签、悬浮窗和工作区准确跟随实际会话状态，完成通知按回合只发送一次，同一终端退出后可再次启动。

## 5. P2 Windows 结构化 Agent 适配

- [x] 在 PowerShell/CMD 启动包装、版本能力检查及参数分发中增加 AGY。PowerShell 从当前 Shell 查找 `agy.exe`，支持恢复、继续、初始提示、模型、推理级别和内联 JSON 设置等已验证参数。独立设置文件、自定义 title、共享服务器、远程模式及未知参数继续由原生 CLI 处理。已实测 PowerShell 7 和 CMD 中直接运行 `agy`、提交任务及原生退出。
- [x] 建立 [antigravity.rs](../src-tauri/src/agent_runtime/antigravity.rs) 与 [antigravity_mapping.rs](../src-tauri/src/agent_runtime/antigravity_mapping.rs)，按 TUI PID、发现文件及原生 ID 绑定 API Key 独立后端。复用 AgentHub 的认证、命令回执、分享与会话身份校验。
- [x] 转换 Ready、State、Items、Upsert、Turn、Interaction 及 Metadata，呈现文本、思考、工具进展、会话标题和错误。订阅初始最近 60 步、预留后续 120 步，在轨迹达到订阅上界时更新原生分页。真实后台子任务映射仍待验证。
- [x] 对接 SendText、StopTurn、一次性权限决定以及原生选择题回答、取消。多行正文采用原生逐行粘贴；通过原生 RPC 取消或回答当前请求，提交前重新校验请求身份。当前模型来自 title 回调。
- [ ] 按原生能力补充远程模型切换、执行模式、长期权限、队列、异步问答及其他高级交互。用户自定义答复和未映射的审批类型继续使用原始终端。
- [x] 增加 Antigravity 历史来源，复用签名分页游标与内容上限，按原生步号查询指定范围。已实测 `agy -r <id>` 恢复及 `/clear` 新 ID 的切换，原会话操作随身份变化失效。其他会话切换命令仍需扩展实测。
- [x] 版本检查、发现文件失败及状态流断开的处理已实现，1.6.2 为实际验证版本。连接异常时按有限次数重连，继续保留原生 TUI；共享服务器及认证模式差异仍走原生回退。

涉及 [启动包装](../integrations/agent-shell.ps1)、[启动桥](../src-tauri/src/agent_runtime/shell.rs)、[启动准备](../src-tauri/src/agent_runtime/launcher.rs)、[版本兼容](../src-tauri/src/agent_runtime/compatibility.rs)、[运行时入口](../src-tauri/src/agent_runtime/mod.rs)、[历史来源](../src-tauri/src/agent_runtime/history.rs) 和 [网页公共入口](../src-tauri/src/agent_runtime/web.rs)。

### 生命周期与共享服务器边界

AGY 共享服务器在交互终端退出或 `/detach` 后可以继续执行后台任务。首版建议跟随原生分离语义，TUI 退出时回收该终端的 sTerm 运行实例绑定，允许同一 Shell 再次启动。原生后台会话保持由 AGY 管理，恢复会话时重新绑定。网页显式结束 Agent 时，核对当前原生会话并执行对应的取消、结束及终端收尾操作。

- [x] 独立模式复用 v0.3.8 的进程句柄、Job Object 和一次性退出通知，实际连续 Ctrl+C 后能结束对应运行实例并在同一 Shell 再次启动。另一个 AGY 运行实例保持可用。
- [ ] 明确共享服务器的进程归属与会话归属。已有用户服务器或 Remote Control daemon 的状态由 AGY 管理，终端级清理限定到本次绑定的会话和 TUI。共享服务器停止、重启和后台任务继续执行采用原生语义。
- [x] 确认共享模式只适用于官方支持的本地已登录交互会话。API Key 模式使用经过联调的独立后端；显式共享服务器及暂未验证的模式保留原生调用。
- [ ] 普通单会话 TUI 完成后再评估 `agy agentview` 的多会话选择、聚焦切换及分离后继续在 sTerm 列表追踪的设计。

**验收条件**为网页与原生 TUI 针对同一个原生会话进行双向交互，终端退出和共享服务器的生命周期独立，其他 AGY、Claude、Codex 会话不受影响。

## 6. P3 网页、飞书及历史工作区

- [x] 完成 Antigravity 网页名称、会话时间线、历史分页、当前模型展示、审批和选择题。控制能力按已验证的操作启用。
- [x] 复用飞书原生完成通知、续问及 AgentHub 回合进展。真实飞书联调复现并修复了快速首轮漏发及后续回合原生执行 ID 晚到的问题。当前根据真实原生步骤身份与时间建立进展回合，终端完成时核对已调度的进展任务，必要时发送普通完成通知，避免重复投递。
- [x] 通过 Windows 自带 SQLite 以只读方式查询 `conversation_summaries.db` 的 CLI 根会话摘要，复用工作区目录关联、排序和导入；历史恢复使用 `agy -r <id>`。数据库与 WAL 未变化时复用已有元数据索引。
- [x] AGY 纳入现有网页认证、分享、控制权限、会话身份和操作回执，原始终端与网页 Agent 沿用同一套终端分享机制。

涉及 [Agent 公共类型](../src/agent/types.ts)、[Agent 页面](../src/agent/client.ts)、[时间线](../src/agent/timeline-view.ts)、[原生存档扫描](../src-tauri/src/agents.rs) 和 [飞书进展](../src-tauri/src/feishu/progress.rs)。

## 7. P4 WSL 兼容与集成验证

2026-12-23 复查本机 `Ubuntu-24.04`，Linux 原生 `agy --version` 返回 1.6.2。使用 Windows D 盘工作区的 DrvFS 挂载以及经授权的 D 盘 Ubuntu 原生 ext4 隔离目录进行了实际测试。两种文件系统上的独立 TUI 均启动 HTTP 后端并完成模拟模型任务，ext4 中 daemon 目录权限为 700，仍未生成发现文件。只读核对 Linux 1.6.2 二进制的 `writesHubDiscoveryFile`、`isComputerUseHost` 和 `LanguageServerConfig.EnableComputerRemoteHost` 等条件，确认普通独立模式的发现行为与 Windows 存在差异。

- [x] 扩展 `linux-agent` 的原生命令发现和 Agent 类型校验，使用实际 WSL Shell 的 PATH、环境和 Linux 版 `agy`，复用现有管道请求及按运行实例回收的本地端口转发逻辑。Windows 与 Linux 共用发现文件格式、启动设置兼容及版本判断。
- [x] Linux 普通独立模式通过原生 title 与 OSC 获得会话身份和状态，读取对应持有进程的 `brain/<conversationId>/.system_generated/logs/transcript.jsonl`，通过公共 AgentHub 复用正文、工具、模型、历史、分享与飞书。有发现文件时能够使用现有认证 RPC 客户端，具体后端仍需实际环境验收。
- [x] 在 WSL x64 1.6.2 实测同会话多行发送、历史分页、原生审批与选择题、等待状态、Esc 停止、隔离、连续 Ctrl+C、`/clear`、`agy -r`、网页结束 Agent、标签关闭、同一 Shell 再启动、缺少 CLI 及远程关闭后的原生运行。存档模式的审批及问答通过原始终端完成，网页遵循真实能力开关。
- [x] 飞书模拟回归在 WSL 存档模式通过，覆盖快速首轮、后续回合、同话题、卡片发送失败兜底与普通原生完成通知。Linux x64、ARM64 静态辅助程序均构建并校验清单，x64 单元测试与原生管道测试通过。
- [ ] 验收具备已认证发现文件的 Linux RPC 模式及 ARM64 实机。用户当前 API Key 独立环境已完成存档模式验收。
- [ ] SSH 终端验证原生 OSC 状态的透传，沿用现有 SSH 原始终端分享能力。结构化 SSH 正文接入沿用项目当前支持边界。

涉及 [Linux Agent 入口](../linux-agent/src/agent.rs)、[辅助程序传输](../linux-agent/src/transport.rs)、[宿主 Linux 适配](../src-tauri/src/agent_runtime/linux.rs)、[Linux 存档读取](../linux-agent/src/agy_transcript.rs) 及 [存档映射](../src-tauri/src/agent_runtime/antigravity_transcript.rs)。

## 8. 验收矩阵与性能要求

| 场景 | 验收结果 |
| --- | --- |
| 安装、PATH 刷新、工具命令 | 已实测正常 `agy`、`agy -r` 和 `--version`，工具命令和非交互参数通过分类测试 |
| 原生状态 | 已实测主要状态，相关状态机、悬浮窗及完成通知去重通过自动化测试 |
| 同会话双向交互 | Windows 实测实时正文、多行发送、批准一次、拒绝、选择题和停止，WSL 存档模式实测正文、发送、审批等待、原生交互和停止 |
| 多终端与会话切换 | 已实测相同目录不同会话隔离、历史恢复、`/clear` 后旧命令失效，其他原生切换命令待验收 |
| 退出与后台任务 | 已实测连续 Ctrl+C、`/exit`、同一 Shell 再启动和另一会话继续运行，共享服务器及分离待验收 |
| 权限及认证 | 网页只读拒绝通过实际 API 测试，共用权限、设备撤销和会话代际通过自动化测试 |
| 重连及历史 | 原生快照、历史分页及工作区摘要导入已实测，异常状态流重连仍需进一步实机覆盖 |
| 飞书与 WSL | Windows 飞书原生完成通知、实时进展及同话题投递通过真实接口验证，WSL 原生 AGY 实机及飞书模拟回归通过 |

性能验收沿用事件驱动设计。原生状态使用 OSC 和 Shell 提示符标记，实际会话身份由本轮 title 回调提供。进程退出使用 Windows 单次等待通知或 Linux pidfd 一次性等待。RPC 模式使用一个持续的实时订阅，Linux 存档模式随 title 的状态及存档修订变化，从文件末尾按块读取有限的最新页面。命令消费使用 AgentHub 通知，历史查询按需分页，Windows 工作区摘要使用数据库/WAL 缓存，网页连接复用现有快照。

已新增隔离集成入口 `pwsh -NoProfile -File scripts/test-agent-mode.ps1 -AntigravityOnly`。回归通过实际 AGY 1.6.2、API Key 模拟模型、本地 sTerm Shell、网页认证和命令回执，涵盖上述 Windows 实测项目。测试使用工作区内的独立配置及本地 HTTP 模拟服务，无需真实账户登录或真实模型额度。

最终回归记录如下。

| 验证入口 | 结果 |
| --- | --- |
| `npm run build` | TypeScript 与 Vite 构建通过 |
| `npm test` | 85 项 JavaScript 测试、5 项 Python 测试通过 |
| `cargo test --locked --offline --manifest-path src-tauri/Cargo.toml --profile agent-test --lib` | 176 项通过，1 项进程生命周期辅助用例按原有配置忽略 |
| `-AntigravityOnly` | 实际 AGY 1.6.2、PowerShell 7、CMD、网页 API、工作区历史、退出和远程关闭后的原生状态均通过 |
| `-AntigravityFeishuOnly` | Windows 实际 AGY 与模拟飞书的首轮、后续进展、失败兜底及普通完成通知通过，真实投递见下文 |
| `-AccessOnly` | 原有接入开关及 Codex、Claude 生命周期回归通过 |
| `-SessionsOnly` | 使用 Google Chrome、两个 Claude 和两个 Codex 原生会话，原生新建、清空、恢复、分支、网页草稿及输入隔离验证通过 |
| `-AntigravityWslOnly` | 实际 Linux AGY 1.6.2，网页双向操作、存档分页、生命周期及原生回退通过 |
| `-AntigravityWslOnly -AntigravityFeishuOnly` | WSL 原生 AGY 与模拟飞书的首轮、后续进展、同话题、失败兜底及普通完成通知通过 |
| `npm run wsl-agent:build` / `wsl-agent:check` | x64、ARM64 静态辅助程序构建及清单校验通过，x64 的 4 项 Rust 单元测试通过 |
| `scripts/test-linux-agent-transport.py` | 实际 WSL 的管道认证、环境隔离、原生程序发现、转发和进程资源回收通过 |
| WSL 原有 Agent 隔离回归 | 复用 `scripts/test-linux-agent-mode.py` 的实际 Claude、Codex、Google Chrome 与飞书模拟场景，验证流式正文、刷新、完成通知、Codex 网页结束后同标签重新启动及转发重建，另一 Claude 会话保持可用 |

### 2026-12-23 飞书真实投递补充验收

使用实际 AGY CLI、隔离 sTerm 及本地 Gemini 模拟模型，新增 `-AntigravityFeishuOnly` 回归，验证快速首轮、后续回合、同一话题回复、卡片创建失败后的完成兜底以及关闭结构化接入后的原生完成通知。已使用当前配置的飞书机器人通过仅转发测试请求的本机服务向真实目标群发出两张进展卡和一张普通完成卡。创建卡片、投递、正文更新、完成状态更新及关闭流式模式均获得 HTTP 200、业务码 0 的响应。测试中的原生 Agent 会话和模型数据全部隔离，测试转发进程已退出。

测试按阶段扩展现有 Rust 生命周期、协议状态机、前端 Agent 事件和隔离集成测试。真实 AGY 联调使用授权的测试环境，临时数据放在工作区 `.tmp/` 内。Linux 发现文件及 WSL 飞书补充试验使用经授权的 D 盘 ext4 独立目录，网页自动化使用 Google Chrome。每阶段都回归 Codex、Claude 的相关入口与行为，验证工作区和会话记录的兼容性。

## 9. 交付顺序

1. P0 验证原生状态与同会话接口，为完整模式确认协议路线。
2. P1 独立交付基础状态、终端识别、工作区、悬浮窗及飞书完成通知。
3. P2 完成 Windows 下同一原生 AGY 会话的结构化与双向操作。
4. P3 补齐网页能力、历史及飞书进展。
5. P4 完成 WSL 兼容和整体验收，再按项目发布流程准备版本。

当前 P0 至 P4 已完成 Windows API Key 独立会话与 WSL x64 独立存档模式的主要开发交付与实机验收。共享服务器、Agent View、具备认证发现文件的 Linux 后端、SSH 实机及高级原生设置需要对应的接口和测试环境继续验收。
