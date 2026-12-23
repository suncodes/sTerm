# sTerm

[English](README.en.md) · [隐私说明](PRIVACY.md) · [贡献指南](CONTRIBUTING.md) · [安全策略](SECURITY.md)

sTerm 是一个面向 Windows 的轻量级本地终端，针对 Claude Code、Codex、Antigravity、Pi 等 AI 编程 Agent 的日常工作流做了优化。它使用 Tauri 2、Rust ConPTY 和 xterm.js，不额外打包浏览器运行时。

> 项目处于早期预览阶段。请在重要会话前自行保存工作成果。

## 功能

| 能力 | 说明 |
| --- | --- |
| 本地终端 | 基于 ConPTY，支持 PowerShell 7、Windows PowerShell 和 cmd |
| 多标签与工作区 | 保存、分组、置顶工作区；从侧栏新建对应目录的会话 |
| Agent 辅助 | 识别 Claude、Codex、Antigravity、Pi 的会话状态，从工作区查看可恢复的历史会话 |
| 高效操作 | 搜索、复制粘贴、字号调整、侧栏折叠、快捷键和右键菜单 |
| 可选悬浮窗 | 在主窗口最小化后展示当前 Agent 会话状态；拖至屏幕边缘可收起为状态点条，空状态显示中性把手 |
| 可选远程访问 | 手机或浏览器扫码查看与接管已分享终端；支持局域网、Cloudflare Tunnel 和 ngrok，公网组件按需下载 |
| Agent 网页模式 | Windows 与 WSL 的 Claude、Codex 和 API Key 模式下的 Antigravity 原生终端与响应式消息页面共享会话，按各 Agent 能力支持正文、模型、审批与停止 |
| 可选飞书通知 | 在飞书群查看 Agent 实时进展及完成通知，可在对应话题续问或打开原会话 |

## 系统要求

- Windows 10 1809（Build 17763）或更高版本，x64
- WebView2 Runtime（Windows 10/11 通常已提供）
- 从源码构建时：Node.js 20+、Python 3.8+、Rust stable（MSVC 工具链）

## 安装与校验

发布版本会同时提供以下文件：

- sTerm_<version>_x64-setup.exe：推荐的一键安装包
- sTerm-portable.zip：免安装便携版
- SHA256SUMS.txt：两个发布文件的 SHA-256 校验值

请从 [GitHub Releases](https://github.com/suncodes/sTerm/releases) 下载，并在运行前校验哈希值：

~~~powershell
Get-FileHash ".\sTerm_<version>_x64-setup.exe" -Algorithm SHA256
~~~

便携版解压后必须保留同目录的 sTerm.exe、conpty.dll、OpenConsole.exe、许可证文件和 agent-integration 目录。

## 从源码运行

~~~powershell
npm ci
npm test
cargo test --manifest-path .\src-tauri\Cargo.toml
npm run tauri dev
~~~

构建 NSIS 安装包：

~~~powershell
npm run tauri build
~~~

构建便携 ZIP：

~~~powershell
.\scripts\package.ps1
~~~

安装包输出位于 src-tauri/target/release/bundle/nsis/，便携包输出位于 src-tauri/target/release/。

远程入口为「设置 → 远程访问」，支持统一默认权限与会话例外；手机通过右侧列表切换会话。已有安装版正在使用时，可运行 `npm run dev:remote` 启动隔离配置的开发版。扫码及公网配置见 [远程访问说明](docs/remote-access.md)。

开启远程访问与自动接入后，在终端中照常运行 `claude`、`codex` 或 `agy`，即可通过网页右上角「终端 / Agent」查看同一会话的两种视图。Antigravity 在 Windows 与受控入口的 WSL 中支持 API Key 独立会话，新会话获得原生 ID 后出现在 Agent 页面。分享与输入沿用远程访问默认规则和单会话例外，电脑底栏「远程已开」可查看当前标签状态并打开设置。使用与已验证能力见 [Agent 模式说明](docs/agent-mode.md)。

飞书入口为「设置 → 通知」，配置步骤见 [飞书通知与续问](docs/feishu-notifications.md)。

已保存的 SSH 连接绑定 TOTP 后，可在「设置 → SSH」勾选「自动完成 OTP 验证」，自动选择 OTP 并提交验证码。默认关闭，保存后用于新连接；遇到验证失败或未知提示时转为手动处理。使用条件与验证范围见 [SSH 验证说明](docs/ssh-validation-plan.md#otp-自动化2026-12-17)。

## 发布新版本

package.json 是唯一需要人工指定版本号的来源。不要分别修改 Cargo、Tauri 或 lock 文件；使用下列命令会同步所有派生元数据，并在最后执行一致性校验：

~~~powershell
npm run version:set -- 0.1.4
npm run version:check
~~~

完成代码和 CHANGELOG.md 后，先将它们提交，使工作区保持干净；随后一条命令即可同步版本、运行校验、创建提交与标签，并原子推送 `main` 和标签：

~~~powershell
npm run release -- 0.1.4
~~~

脚本会要求输入 `v0.1.4` 确认；非交互场景可显式附加 `-Approve`。如确认要把当前未提交改动全部纳入发布，才使用 `-IncludeWorkingTree`：

~~~powershell
npm run release -- 0.1.4 -IncludeWorkingTree -Approve
~~~

推送标签后，GitHub Actions 会校验标签与版本元数据，并构建安装包和便携包。脚本不会直接上传二进制文件。

## Agent 与 Shell 集成

Claude Code、Codex 和 Antigravity 使用原生终端状态协议。sTerm 默认不会修改 PowerShell profile、Claude/Codex/Antigravity 配置或 Pi 配置。

如需更精确地跟踪 PowerShell 当前目录，打开「设置 → 集成」并显式安装 PowerShell 集成。该操作只在 $PROFILE 中添加 sTerm 标记包围的 OSC 7 代码块；移除时也只删除该代码块，修改前保留 .bak 备份。

Pi 的状态扩展及 WSL/SSH 场景说明见 [integrations/README.md](integrations/README.md)。

## 数据与隐私

sTerm 默认不包含遥测或分析上报，也不会记录终端输入或输出到诊断日志。工作区和悬浮窗偏好保存在 %APPDATA%\io.github.suncodes.sterm；诊断日志保存在 %LOCALAPPDATA%\io.github.suncodes.sterm\logs。

完整的数据边界、显式集成操作和清理方式见 [PRIVACY.md](PRIVACY.md)。

## 已知限制

参见 [KNOWN_ISSUES.md](KNOWN_ISSUES.md)。

## 参与贡献

欢迎提交 issue 和 pull request。开始前请阅读 [CONTRIBUTING.md](CONTRIBUTING.md)，安全问题请遵循 [SECURITY.md](SECURITY.md)。

## 许可证与第三方组件

本项目自有代码使用 [Apache License 2.0](LICENSE)。随发布包分发的 ConPTY 运行时及其他第三方说明见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。
