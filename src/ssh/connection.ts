import { Channel, invoke } from "@tauri-apps/api/core";
import { b64ToU8 } from "../util";

export interface SshOptions {
  host: string;
  port: number;
  username: string;
  identityFile?: string;
}

export function formatSshAddress({ host, port }: Pick<SshOptions, "host" | "port">): string {
  const address = host.includes(":") && !host.startsWith("[") ? `[${host}]` : host;
  return `${address}:${port}`;
}

export function formatSshTarget(options: SshOptions): string {
  return `${options.username}@${formatSshAddress(options)}`;
}

export type SshPrompt =
  | { type: "hostKey"; algorithm: string; fingerprint: string; previousFingerprint?: string }
  | { type: "credentials"; title: string; instructions: string; fields: { label: string; echo: boolean }[] }
  | { type: "password"; canRemember: boolean; instructions: string }
  | { type: "choice"; instructions: string; choices: { value: string; label: string }[] }
  | { type: "otp"; instructions: string; canImport: boolean; hasTotp: boolean };

type SshEvent =
  | { type: "prompt"; request: string; prompt: SshPrompt }
  | { type: "connected" }
  | { type: "output"; data: string }
  | { type: "closed"; error: string | null }
  | { type: "progress"; message: string }
  | { type: "notice"; message: string };

export type SshRespond = (answers: string[], remember?: boolean) => Promise<void>;

export interface SshTotpCode { value: string; expiresAt: number }
export type SshTotpRequest = (source?: string) => Promise<SshTotpCode | null>;

interface Size { cols: number; rows: number }

interface ConnectionCallbacks {
  prompt: (prompt: SshPrompt, respond: SshRespond, totp?: SshTotpRequest) => void;
  output: (data: Uint8Array) => void;
  closed: (error: string | null) => void;
  notice: (message: string) => void;
  progress: (message: string) => void;
}

export class SshConnection {
  private registration: Promise<void> | undefined;
  private inputQueue = Promise.resolve();

  constructor(private readonly options: SshOptions, private readonly profileId?: string) {}

  start(id: number, generation: number, size: Size, callbacks: ConnectionCallbacks): Promise<void> {
    return new Promise((resolve, reject) => {
      let connected = false;
      const onEvent = new Channel<SshEvent>(event => {
        switch (event.type) {
          case "prompt": {
            const params = { id, generation, request: event.request };
            const respond: SshRespond = (answers, remember) => invoke("ssh_respond", { ...params, answers, remember });
            const totp: SshTotpRequest | undefined = event.prompt.type === "otp" && event.prompt.canImport
              ? source => invoke("ssh_totp_code", { ...params, source })
              : undefined;
            callbacks.prompt(event.prompt, respond, totp);
            break;
          }
          case "connected":
            connected = true;
            resolve();
            break;
          case "output":
            callbacks.output(b64ToU8(event.data));
            break;
          case "closed":
            if (connected) callbacks.closed(event.error);
            else reject(event.error ?? "SSH 登录已取消");
            break;
          case "notice":
            callbacks.notice(event.message);
            break;
          case "progress":
            callbacks.progress(event.message);
            break;
        }
      });
      this.registration = invoke<void>("ssh_connect", {
        id, generation, options: this.options, profileId: this.profileId, size, onEvent,
      }).catch(reject);
    });
  }

  write(id: number, generation: number, data: string, protocolReply = false): Promise<void> {
    const operation = this.inputQueue.then(() => invoke<void>("ssh_write", { id, generation, data, protocolReply }));
    this.inputQueue = operation.catch(() => {});
    return operation;
  }

  resize(id: number, generation: number, size: Size): Promise<void> {
    return invoke("ssh_resize", { id, generation, size });
  }

  async close(id: number, generation: number): Promise<void> {
    await this.registration;
    await invoke("ssh_close", { id, generation });
  }
}
