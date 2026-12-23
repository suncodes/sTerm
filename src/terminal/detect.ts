import type { AgentName } from "../types";

/**
 * 输入行追踪器：从 xterm.onData 的原始按键流中重建"当前输入行"。
 * 用户按 Enter 时返回完整行，供命令检测使用。
 *
 * 局限（设计如此，属可接受的启发式）：
 * - ↑/↓ 历史回调、方向键等控制序列出现时，行内容变得不可信 → 清空并放弃当前 chunk
 * - 粘贴（bracketed paste 起始 ESC 序列）会触发同样的放弃逻辑，
 *   但粘贴内容本身是纯文本 chunk，其中若含 \r 仍会被逐行捕获
 */
export class LineTracker {
  private buf = "";

  feed(chunk: string): string | null {
    let completed: string | null = null;
    for (const ch of chunk) {
      const code = ch.codePointAt(0) ?? 0;
      if (ch === "\r" || ch === "\n") {
        if (completed === null) completed = this.buf;
        this.buf = "";
        continue;
      }
      if (ch === "\u007f") {
        // Backspace/Del：删掉一个字符
        this.buf = this.buf.slice(0, -1);
        continue;
      }
      if (code < 32) {
        // 其他控制字符（Ctrl+C、方向键转义序列开头等）：行不可信，放弃本 chunk 剩余部分
        this.buf = "";
        return completed;
      }
      this.buf += ch;
    }
    return completed;
  }

  reset(): void {
    this.buf = "";
  }
}

const AGY_SUBCOMMANDS = new Set([
  "acp", "agent", "agents", "agentview", "changelog", "conversations", "help", "install",
  "login", "logout", "mcp", "mic-serve", "models", "plugin", "plugins", "remote-control",
  "server", "update", "usage",
]);
const AGY_VALUE_OPTIONS = new Set([
  "add-dir", "agent", "conversation", "effort", "hub-port", "input-format", "json-schema",
  "log-file", "mode", "model", "output-format", "print-timeout", "project",
  "prompt-interactive", "i", "r", "resume", "settings",
]);
const AGY_NON_INTERACTIVE_OPTIONS = new Set(["help", "h", "version", "v", "p", "print", "prompt", "hub"]);

/** 仅用于输入行预判；原生 OSC 事件确认实际运行状态。 */
function interactiveAgy(args: string): boolean {
  const tokens = args.match(/(?:[^\s"']+|"[^"]*"|'[^']*')+/g) ?? [];
  for (let i = 0; i < tokens.length; i++) {
    const arg = tokens[i].replace(/^["']|["']$/g, "");
    if (!arg.startsWith("-")) {
      if (AGY_SUBCOMMANDS.has(arg)) return false;
      continue;
    }
    const option = arg.split("=", 1)[0].replace(/^-{1,2}/, "");
    if (AGY_NON_INTERACTIVE_OPTIONS.has(option)) return false;
    if (AGY_VALUE_OPTIONS.has(option) && !arg.includes("=")) i++;
  }
  return true;
}

/**
 * 从一行 shell 命令中提取 Agent 调用。
 * 支持：路径前缀（D:\x\claude、./claude）、.exe 后缀、
 *       复合命令（cd foo && claude、claude; echo done）、引号包裹。
 * 排除：--help / -h / --version 这类非交互调用。
 */
export function extractAgent(line: string): AgentName | null {
  const segments = line.match(/(?:[^"';&|]+|"[^"]*"|'[^']*')+/g) ?? [];
  for (const seg of segments) {
    const trimmed = seg.trim();
    if (!trimmed) continue;
    const command = trimmed.match(/^("[^"]*"|'[^']*'|\S+)/)?.[0];
    if (!command) continue;
    const first = command.replace(/^["']|["']$/g, "");

    const base = first.replace(/^.*[\\/]/, "").toLowerCase().replace(/\.exe$/, "");
    if (base === "agy") {
      if (interactiveAgy(trimmed.slice(command.length))) return "agy";
      continue;
    }
    if (/(^|\s)(--help|-h|--version)(\s|$)/.test(trimmed)) continue;
    if (base === "claude") return "claude";
    if (base === "codex") return "codex";
    if (base === "pi") return "pi";
  }
  return null;
}
