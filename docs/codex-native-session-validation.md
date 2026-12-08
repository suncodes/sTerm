# Codex 原生会话与标题验证

日期：2026-12-08。基线：`c1ba76d`。当前状态：受控环境验证完成。

## 实现结果

Windows 与 WSL 的新 Codex 会话均由原生 TUI 创建，移除 `launcher.rs`、`linux.rs` 和会话切换中的 `thread/name/set`。网页未命名时的目录标题仅保存在 sTerm 运行状态，不写回 Codex；原生自动标题、`/rename` 与恢复后的名称正常同步。已有固定标题不批量修改。

主会话事件取自当前认证 TUI 代理，独立客户端用于命令与历史。审批 / 问答回复保留原始请求连接；连接代际防止旧事件、旧退出或旧回复污染替换后的会话。首次持久化后建立历史订阅，历史快照不能覆盖当前回合已接收的实时正文。

## 验证环境

- Windows 10；Windows Codex 0.170.0，Ubuntu 24.04 x86_64 Codex 0.173.0；Claude 2.1.322 同时作为混合会话回归。
- 使用真实 CLI、原生 TUI、隔离 sTerm 与 Google Chrome，本地模拟 Responses / Anthropic 模型及飞书接口；不连接用户模型网关，不使用用户配置或已有会话。
- CLI 版本下限不变，未在本轮安装、升级或降级 CLI。WSL 原生辅助程序源码未改动，不增加运行时依赖。

## 已执行检查

| 检查 | 实际结果 |
| --- | --- |
| Rust `agent_runtime::` 相关测试 | 50 项通过，包括主事件不重复、审批回复原路返回、旧代理退出 / 事件拒绝、同 thread 回连重新绑定、历史补齐保留首轮正文 |
| Rust 完整库测试 | 145 项通过、1 项原有独立进程辅助用例忽略；连接代际收尾调整后又执行上述 50 项相关回归 |
| `npm test` | 79 项 JavaScript、5 项 Python 通过 |
| `npm run build` | 版本 0.3.4、TypeScript / Vite 通过 |
| `cargo check --release --manifest-path "src-tauri/Cargo.toml"` | 最终源码通过，无编译警告；两个架构原生辅助资源的 `npm run wsl-agent:check` 同样通过 |
| `pwsh -NoProfile -File "scripts/test-agent-mode.ps1"` | 最终完整通过。新增：未命名空会话启动 / 历史连接重连、原生自动标题、`/new` 后首轮网页审批 / 问答 / 流式停止；既有模型、权限、队列、双网页竞争、重连、手机布局、结束保留 Shell 和 PowerShell / CMD 入口均通过 |
| `pwsh -NoProfile -File "scripts/test-agent-mode.ps1" -SessionsOnly` | 通过；`/new`、`/resume`、原生分支、直接 `codex resume` 选择器、混合 Claude 会话及独立输入路由 |
| `pwsh -NoProfile -File "scripts/test-agent-mode.ps1" -AccessOnly` | 通过；自动接入开关、remote 关闭、现有原生进程不被替换、相对 `-C`、不同项目恢复目录筛选 |
| `python -B "scripts/test-linux-agent-mode.py"` | 最终完整通过，退出码 0。包括空会话无强制持久化、`/new` 后首轮网页审批、原生重命名同步、正文 / 飞书、历史、双向能力和资源回收 |

## 发现与处理

- TUI 创建前会处理原生目录信任提示，测试顺序已调整为先完成提示再等待真实 sessionId；产品不绕过信任确认。
- 独立历史订阅可能在首段正文出现后返回暂未包含该条目的快照；补齐逻辑保留活动回合条目，并增加不依赖“快照期间恰好又来增量”的回归用例。
- 取消固定名称后原生会产生自动标题请求；本地模拟模型按该请求的 JSON schema 返回标题，避免误识别为正文长等待或工具调用。
- Windows 的 Tauri debug 构建共用输出资源，独立应用仍运行时另一个验证构建曾报文件占用 `os error 32`。停止相应测试实例后顺序运行，未因此修改产品构建脚本或用户安装版。
- 最低版本不代表每个可选接口在全部发行版上完成验收；更多版本、ARM64、实际模型网关及飞书群继续列为未执行现场项。

## 工程约束与清理

复用既有 Hub、Codex 事件映射、前端交互及权限校验；移除提前创建会话的重复参数路径，不另建网页模式或持久化系统。诊断不新增正文或凭据日志。源码、测试和文档保持 UTF-8。

任务缓存限定 `.tmp/codex-native-title-20261208/`；创建前用文件系统卷标识确认不同于 C 盘。受控集成脚本将模型、CLI 配置、应用数据和 Chrome profile 放在各自工作区 `.tmp/` 中，失败时同样执行资源回收。Windows / WSL 最终集成目录均自行清理，最新 WSL 测试目录 `.tmp/linux-agent-mode-6be49a27e2884a299b5eb28ecf8d57ed/` 已确认不存在、无关联测试进程；工作区早先遗留目录不在本轮清理范围。

本轮任务根目录最终为空、没有关联进程；删除 `.tmp/codex-native-title-20261208/` 的请求被自动审批拒绝，原因 `blocked by policy`，因此保留该空目录，没有改用其他工具绕过拒绝。已向用户说明。

用户于验证完成后明确授权提交并推送 main，保持版本与现有 tag 不变；未替换安装版，也未重新打包发布。
