import type { SshTotpCode, SshTotpRequest } from "./connection";

async function readTotpQr(file: File): Promise<string> {
  if (file.size > 10 * 1024 * 1024) throw new Error("二维码图片不能超过 10 MB");
  const bitmap = await createImageBitmap(file).catch(() => { throw new Error("无法读取这张二维码图片"); });
  try {
    const scale = Math.min(1, 1600 / Math.max(bitmap.width, bitmap.height));
    const canvas = document.createElement("canvas");
    canvas.width = Math.max(1, Math.round(bitmap.width * scale));
    canvas.height = Math.max(1, Math.round(bitmap.height * scale));
    const ctx = canvas.getContext("2d");
    if (!ctx) throw new Error("无法读取二维码图片");
    ctx.fillStyle = "#fff";
    ctx.fillRect(0, 0, canvas.width, canvas.height);
    ctx.drawImage(bitmap, 0, 0, canvas.width, canvas.height);
    const { default: decode } = await import("jsqr");
    const pixels = ctx.getImageData(0, 0, canvas.width, canvas.height);
    const value = decode(pixels.data, pixels.width, pixels.height)?.data;
    if (!value) throw new Error("未识别到二维码，请试试只包含二维码的图片");
    if (!/^otpauth:\/\/totp(?:\/|\?)/i.test(value)) throw new Error("请选择绑定认证器时的 TOTP 二维码");
    return value;
  } finally {
    bitmap.close();
  }
}

function button(text: string): HTMLButtonElement {
  const element = document.createElement("button");
  element.type = "button";
  element.className = "dialog-btn";
  element.textContent = text;
  return element;
}

export function totpControls(
  input: HTMLInputElement,
  request: SshTotpRequest,
  hasTotp: boolean,
  signal: AbortSignal,
): { element: HTMLElement; start: () => void; beforeSubmit: () => boolean } {
  const element = document.createElement("div");
  element.className = "ssh-totp";
  const status = document.createElement("p");
  status.className = "dialog-desc ssh-totp-status";
  status.setAttribute("role", "status");
  const fillButton = button("填入当前 TOTP");
  fillButton.hidden = !hasTotp;

  const details = document.createElement("details");
  const summary = document.createElement("summary");
  summary.textContent = "导入 TOTP";
  const label = document.createElement("label");
  const seed = document.createElement("input");
  seed.type = "password";
  seed.className = "dialog-input";
  seed.autocomplete = "off";
  seed.spellcheck = false;
  seed.maxLength = 4096;
  label.append("已有种子或 otpauth 链接", seed);
  const actions = document.createElement("div");
  actions.className = "ssh-totp-actions";
  const file = document.createElement("input");
  file.type = "file";
  file.accept = "image/png,image/jpeg,image/webp,image/bmp";
  file.hidden = true;
  const choose = button("选择二维码图片");
  const save = button("导入并填入");
  actions.append(choose, save);
  details.append(summary, label, actions, file);
  element.append(fillButton, details, status);

  let code: SshTotpCode | undefined;
  let timer = 0;
  let pending = false;
  let userEdits = 0;
  const active = () => !signal.aborted && element.isConnected;

  function stopRefresh(): void {
    window.clearTimeout(timer);
    timer = 0;
  }

  function clearExpiredCode(): void {
    if (code && code.expiresAt <= Date.now() && input.value === code.value) {
      input.value = "";
      code = undefined;
    }
  }

  function setBusy(busy: boolean): void {
    pending = busy;
    fillButton.disabled = choose.disabled = save.disabled = busy;
  }

  async function fill(source?: string): Promise<void> {
    if (pending || !active()) return;
    const edits = userEdits;
    setBusy(true);
    stopRefresh();
    try {
      const current = await request(source);
      if (!active()) return;
      if (source !== undefined && current) {
        seed.value = "";
        details.open = false;
      }
      if (current) {
        fillButton.hidden = false;
        if (edits !== userEdits) {
          if (source !== undefined) status.textContent = "已绑定 TOTP，可以填入当前验证码。";
          return;
        }
        code = current;
        input.value = current.value;
        status.textContent = "已填入当前验证码，请确认后继续。";
        const delay = Math.max(25, current.expiresAt - Date.now() + 25);
        timer = window.setTimeout(() => {
          if (input.value === current.value) void fill();
        }, Math.min(delay, 2_147_483_647));
        if (source !== undefined) input.focus();
      } else {
        if (input.value === code?.value) input.value = "";
        code = undefined;
        fillButton.hidden = true;
        status.textContent = "可导入此账号的 TOTP，或手动输入验证码。";
      }
    } catch (reason) {
      if (!active()) return;
      clearExpiredCode();
      status.textContent = reason instanceof Error ? reason.message : String(reason);
    } finally {
      if (active()) setBusy(false);
    }
  }

  input.addEventListener("input", () => {
    userEdits++;
    code = undefined;
    stopRefresh();
    status.textContent = "";
  });
  signal.addEventListener("abort", () => {
    stopRefresh();
    seed.value = "";
    input.value = "";
    code = undefined;
  }, { once: true });
  fillButton.onclick = () => void fill();
  save.onclick = () => {
    if (seed.value.trim()) void fill(seed.value);
    else { status.textContent = "请输入种子、配置链接，或选择二维码图片。"; seed.focus(); }
  };
  seed.onkeydown = event => {
    if (event.key === "Enter" && !event.isComposing) { event.preventDefault(); save.click(); }
  };
  choose.onclick = () => file.click();
  file.onchange = async () => {
    const image = file.files?.[0];
    file.value = "";
    if (!image || pending) return;
    setBusy(true);
    stopRefresh();
    try {
      const source = await readTotpQr(image);
      if (!active()) return;
      seed.value = source;
      status.textContent = "已读取二维码，点击「导入并填入」绑定到此连接。";
      seed.focus();
    } catch (reason) {
      if (active()) status.textContent = reason instanceof Error ? reason.message : "无法读取二维码图片";
    } finally {
      if (active()) {
        setBusy(false);
        clearExpiredCode();
      }
    }
  };

  return {
    element,
    start: () => { if (hasTotp) void fill(); },
    beforeSubmit: () => {
      if (pending && (code || userEdits === 0)) return false;
      if (code && input.value === code.value && code.expiresAt <= Date.now() + 500) {
        if (code.expiresAt <= Date.now()) void fill();
        status.textContent = "验证码正在更新，请确认新验证码后继续。";
        return false;
      }
      userEdits++;
      code = undefined;
      stopRefresh();
      return true;
    },
  };
}
