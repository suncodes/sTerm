import type { SshOptions } from "./connection";

export function isSshCommand(text: string): boolean {
  return /^ssh(?:\.exe)?\s/i.test(text);
}

/** 只读取连接参数，保留带引号的 Windows 路径中的反斜杠。 */
export function parseSshCommand(command: string): SshOptions {
  const invalid = () => new Error("请输入形如 ssh -p 2222 用户名@主机 的命令，可附带 -l 或 -i 参数。");
  const input = command.trim();
  if (/[\r\n]/.test(input)) throw invalid();
  const tokenPattern = /\s*(?:"([^"\r\n]*)"|'([^'\r\n]*)'|([^\s"']+))(?=\s|$)/gy;
  const tokens: string[] = [];
  while (tokenPattern.lastIndex < input.length) {
    const token = tokenPattern.exec(input);
    if (!token) throw invalid();
    tokens.push(token[1] ?? token[2] ?? token[3]);
  }
  if (!/^ssh(?:\.exe)?$/i.test(tokens[0] ?? "")) throw invalid();

  const flags = new Map<string, string>();
  let destination: string | undefined;
  for (let index = 1; index < tokens.length; index++) {
    const token = tokens[index];
    if (token.startsWith("-")) {
      const name = token.slice(0, 2);
      if (!["-p", "-l", "-i"].includes(name) || flags.has(name)) throw invalid();
      const value = token.slice(2) || tokens[++index];
      if (!value || value.startsWith("-")) throw invalid();
      flags.set(name, value);
    } else {
      if (destination) throw invalid();
      destination = token;
    }
  }
  const target = destination?.match(/^(?:(\S+)@)?([^@\s]+)$/);
  const portText = flags.get("-p") ?? "22";
  const port = Number(portText);
  if (!target || /[;&|<>`$]/.test(target[2]) || !/^\d+$/.test(portText) || port < 1 || port > 65535) throw invalid();
  return { username: flags.get("-l") ?? target[1] ?? "", host: target[2], port, identityFile: flags.get("-i") };
}
