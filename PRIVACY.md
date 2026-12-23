# 隐私说明

## 默认行为

sTerm 是本地桌面应用。默认不发起遥测、分析或账号登录请求，远程访问默认关闭。运行在终端中的命令和 Agent 可能自行访问网络；这由相应命令或 Agent 决定，不是 sTerm 的遥测行为。

诊断日志仅记录终端生命周期、尺寸和窗口诊断信息，不记录命令输入、终端输出、提示词或模型响应。

## 本地数据

| 数据 | 默认位置 | 用途 |
| --- | --- | --- |
| 工作区与悬浮窗偏好 | %APPDATA%\io.github.suncodes.sterm | 保存用户创建的工作区、文件夹和悬浮窗设置 |
| SSH 连接与可选凭证 | %APPDATA%\io.github.suncodes.sterm\ssh-connections.json | 保存连接配置。服务器密码和已导入的 TOTP 使用当前 Windows 用户的 DPAPI 加密。二维码在本机读取 |
| 诊断日志 | %LOCALAPPDATA%\io.github.suncodes.sterm\logs | 排查启动、窗口和终端生命周期问题；最多保留当前日志和一份轮转日志 |
| Pi 事件信箱 | %LOCALAPPDATA%\sTerm\events | 在应用运行期间转发 Pi 的状态事件；会话结束后自动清理 |
| WebView 本地设置 | 应用 WebView 存储 | 保存界面字号、侧栏宽度、远程默认权限与监听偏好 |
| 可选公网组件与凭证 | %LOCALAPPDATA%\io.github.suncodes.sterm\remote-tools | 按需下载的隧道客户端、文件校验值、Cloudflare 地址与当前 Windows 用户 DPAPI 加密的运行凭证 |
| 飞书机器人凭证 | %LOCALAPPDATA%\io.github.suncodes.sterm\notifications\feishu.credential | 飞书 App ID、App Secret、群 Chat ID 与授权用户 ID，使用当前 Windows 用户 DPAPI 加密；仅在启用通知时连接飞书 |
| 可选远程访问码 | %LOCALAPPDATA%\io.github.suncodes.sterm\remote-auth | 随机盐与 PBKDF2 校验信息、可恢复的 6 位访问码一起使用当前 Windows 用户 DPAPI 加密；磁盘不保存明文，仅本机设置可主动查看或复制 |
| Agent 运行资源 | 应用数据目录的 agent-runtime | 本次 Claude Mod 代码与内部连接地址；桥接令牌只通过进程环境传入，不写入代码 |
| Agent 网页草稿 | 远程浏览器标签页的 sessionStorage | 按会话保存草稿与当前选择，刷新可恢复，发送成功后清除 |
| 远程输入历史 | 远程浏览器当前访问地址的 localStorage | 保存最近 100 条远程发送的命令或提示词、来源会话名称与时间，供搜索和回填 |

退出 sTerm 后，可自行删除上述目录重置本地设置。删除前请先关闭所有 sTerm 进程。

## 显式集成操作

sTerm 默认不改写 PowerShell profile、Claude/Codex/Antigravity 配置或 Pi 配置。

- 在「设置 → 集成」安装 PowerShell 集成时，sTerm 仅向当前 $PROFILE 写入带有 sTerm 标记的 OSC 7 代码块。移除操作只删除该代码块；每次变更前保留同目录 .bak 备份。
- 在同一页面安装/更新 Agent 集成时，Claude/Codex 仅清理旧版 sTerm Hook，Pi 仅在本机已安装 Pi 时写入其 sterm-events.ts 扩展。已有配置修改前同样保留 .bak 备份。
- WSL、Linux、macOS 或 SSH 远端的可选安装器需要由用户在对应环境中手动运行，说明见 [integrations/README.md](integrations/README.md)。

## 飞书通知

在「设置 → 通知」主动启用后，sTerm 通过飞书企业自建应用的加密 WebSocket 长连接接收授权群消息，并向配置的群发送完成卡片。完成卡片包含会话标题、Agent 名称、会话编号、完成时间和可选的远程会话链接。电脑端可填写允许续问的 Open ID，或在名单留空时开启「允许群内所有用户续问」。符合授权条件的群成员在对应会话话题中 @ 机器人发送的普通文本会写入原会话。斜杠命令、感叹号命令、控制字符和未授权用户消息会被拒绝。飞书凭证和配置使用当前 Windows 用户 DPAPI 加密保存。

「推送 Agent 实时进展」默认关闭。开启后，sTerm 将接入的 Claude Code、Codex 或 Antigravity 主 Agent 本轮回答正文、运行状态和会话信息发送到目标飞书群。目标群成员可看到卡片正文。正文可能包含 Agent 在生成回答时引用的项目资料，已发送的内容按飞书群消息规则保存。 [实时进展配置](docs/feishu-notifications.md#实时进展)

通知链接优先使用已有浏览器授权。启用 6 位访问码时，未授权浏览器通过访问码登录。未启用访问码时，卡片包含一次性临时配对凭证，有效期为 5 分钟，持有者可按当前远程分享权限访问。授权用户可在原话题中发送「打开会话」获取新链接。此消息由机器人处理，临时凭证不写入诊断日志。

## 可选远程访问

在「设置 → 远程访问」开启后，sTerm 仅向已扫码配对或通过访问码登录的浏览器同步允许分享的终端画面、标题、工作目录与 Agent 状态。首次默认为自动分享会话、禁止输入，可统一修改默认权限或为会话设置例外。允许输入并接管后，浏览器输入会写入同一个本地终端。配对、输出及网页输入草稿仅保留在内存中，不新增终端输出日志或存档。

远程网页会在当前浏览器保存最近 100 条通过输入框提交的内容及来源会话名称、时间，用于历史列表与回填。记录可能包含命令参数或提示词，保存在当前访问地址的 localStorage，不额外上传或同步到其他设备；不同地址分别保存。可以在「历史命令」删除单条或清空全部，也可以通过浏览器清除该站点数据。关闭远程访问、撤销配对或关闭网页不会删除已保存的历史。浏览器存储不可用时仅在当前页面保留。

二维码中的一次性密钥五分钟内有效，成功配对后用浏览器 HttpOnly Cookie 保存十二小时的访问凭证。可选的 6 位访问码长期保存在本机，校验信息采用随机盐和 PBKDF2，连同可恢复的访问码使用 DPAPI 加密保存，仅通过 HTTPS 登录；成功登录后生成最长三十天的 HttpOnly、Secure、SameSite=Strict Cookie，访问码不写入链接或浏览器 localStorage。电脑端主动点击显示或复制时读取已保存的访问码，复制会写入系统剪贴板；状态轮询和远程 HTTP 接口不提供查看访问码功能。查看、复制不撤销设备，修改或关闭访问码会撤销全部设备授权。可以在连接页撤销全部设备；关闭远程功能或退出应用也会撤销全部浏览器授权，访问码配置继续保留。局域网使用 HTTP，请仅在可信网络使用。

显式选择公网连接时，sTerm 会从 GitHub/Cloudflare 或 ngrok 官方分发源下载组件，并由对应服务转发远程访问流量，受该服务条款与隐私政策约束。HTTPS 由公网服务终止，这不构成浏览器与电脑之间的端到端加密。运行凭证通过子进程环境传入，不写入命令行或日志。Cloudflare 自动配置所需的管理 API Token 只用于当次操作，不保存到磁盘。

sTerm 不注册系统服务、不改写系统环境变量或防火墙规则；退出时仅停止自己启动的隧道进程。独立开发版使用 `io.github.suncodes.sterm.remote-dev` 数据目录。详细操作见 [远程访问说明](docs/remote-access.md)。

## Agent 模式

从 Shell 自动接入时，sTerm 为对应原生进程加载本地 Claude Mod、创建自有认证 Codex app-server，或通过本次 Antigravity 启动设置绑定其独立 TUI 的实际会话。Antigravity 发现文件中的 CSRF 凭据仅在宿主使用。Linux 独立存档模式通过会话辅助程序读取对应原生 transcript.jsonl 的有限页面，Windows 工作区历史基于原生会话摘要数据库进行只读查询。Agent 的模型认证及原生历史由该 CLI 管理。内部服务只绑定 loopback，浏览器不获得模型 API Key 或内部桥接令牌。

Agent 网页访问遵循远程服务状态及各会话的分享权限。向同一远程服务的已登录浏览器发送允许分享会话的有限结构化历史、流式文本、工具参数/结果与审批内容。允许操作和允许查看分开校验；多个网页与原生终端均能操作同一实例。网页快照及回执保留在内存，不新增提示词/响应诊断日志。草稿保存在当前标签页 sessionStorage；关闭该标签页或清除站点数据可清理。

关闭远程访问只撤销浏览器操作，不停止原生 Agent；关闭相应终端标签或退出应用会停止本实例创建的进程，不操作其他 sTerm 或既有 daemon。更多边界见 [Agent 模式说明](docs/agent-mode.md)。

## 其他数据边界

- 不进行遥测，不上传工作区列表或诊断日志；终端内容仅在显式启用远程访问时同步给已配对或通过访问码登录的浏览器。
- 不读取或修改不属于 sTerm 集成范围的 Shell profile、Agent Hook 或配置字段。
- 不自动安装浏览器扩展、驱动或系统服务；公网 CLI 仅在用户选择连接后下载到应用数据目录。
