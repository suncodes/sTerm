# 已知限制

以下内容描述当前版本的边界，不代表每个环境都会复现。

## WSL 中调用 Windows 版 Agent

当 WSL 会话通过 Windows 互操作层启动 Windows 版 Claude Code 时，中间控制台可能不完整透传 Agent 状态协议。优先在 WSL 中使用 Linux 原生 Agent；若必须使用 Windows 版，请将状态显示视为尽力而为。

## SSH、tmux 与 screen

Agent 状态依赖交互式 PTY 和中间终端对控制序列的正确透传。

- SSH 执行单次远程命令时，可能需要 ssh -t。
- tmux、screen 或网关终端需要支持相应的透传能力。
- 旧版 Claude Code 或 Codex 可能不支持当前的原生状态协议；请先升级 Agent 再排查链路。

状态显示异常不会影响终端本身、工作区数据或 Agent 的正常执行。

## 平台范围

当前发布包只包含 x64 Windows 控制台运行时。ARM64 和其他操作系统尚未提供官方安装包。

## 可选远程访问

电脑需保持运行且 sTerm 开着；关闭应用后不保留终端。重连恢复当前画面及最近最多三百行回滚，不提供完整历史存档。局域网访问需要网络互通与防火墙放行；公网依赖对应服务的账号、路由与额度。具体配置和首版边界见 [远程访问说明](docs/remote-access.md)。

## Agent 模式

目前固定支持 Claude Code 2.1.322 与 Codex 0.170.0，使用本地 Mod / 实验 app-server 接口。权限切换按能力提供，附件与原生问答仍在终端处理。Codex 原生内部换 thread 暂不自动跟随；真实 API Key/自定义网关和实际手机环境仍需验收。完整范围见 [Agent 模式说明](docs/agent-mode.md)。

### PowerShell 禁止运行 Agent 初始化脚本

新建 PowerShell 7 或 Windows PowerShell 标签页时，如果无法加载 `agent-shell.ps1`，并提示「在此系统上禁止运行脚本」（`PSSecurityException`），通常是当前 PowerShell 的有效执行策略为 `Restricted`。终端仍可执行普通命令，但 sTerm 用于网页 Agent 接入的 `claude` 和 `codex` 函数未加载。

1. 在报错的标签页运行以下命令，查看当前会话的有效策略及各作用域的设置。

   ~~~powershell
   Get-ExecutionPolicy
   Get-ExecutionPolicy -List
   ~~~

2. 如果有效策略为 `Restricted`，且 `MachinePolicy`、`UserPolicy` 和 `Process` 都是 `Undefined`，在同一个标签页将当前用户的策略设为 `RemoteSigned`，无需管理员权限。`RemoteSigned` 允许本机生成的脚本运行，标记为来自互联网的脚本需要可信签名。

   ~~~powershell
   Set-ExecutionPolicy -Scope CurrentUser -ExecutionPolicy RemoteSigned
   ~~~

3. 关闭报错的标签页，新建一个同类型的 PowerShell 标签页。运行以下命令，第一个应显示 `RemoteSigned`，第二个应列出 `claude` 和 `codex` 接入函数。

   ~~~powershell
   Get-ExecutionPolicy
   Get-Command -Name claude,codex -CommandType Function
   ~~~

如果限制来自 `MachinePolicy` 或 `UserPolicy`，请联系设备管理员处理对应组策略。如果来自 `Process`，请检查 sTerm 的启动环境是否继承了 `PSExecutionPolicyPreference`，或 PowerShell 启动配置是否指定了进程级策略。处理后重启 sTerm，再检查新标签页的有效策略。 [Microsoft PowerShell 执行策略说明](https://learn.microsoft.com/zh-cn/powershell/module/microsoft.powershell.core/about/about_execution_policies)

## 反馈问题

提交 issue 时请提供 sTerm 版本、Windows 版本、所用 Shell、Agent 版本和最小复现步骤。不要提交访问令牌、私有路径、提示词内容或终端输出中的敏感信息。
