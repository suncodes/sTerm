import { invoke } from "@tauri-apps/api/core";

interface SshSettings { autoOtp: boolean }

export function renderSshSettings(): { page: HTMLElement; dispose: () => void } {
  const page = document.createElement("div");
  const heading = document.createElement("div");
  heading.className = "settings-section";
  heading.textContent = "登录自动化";
  const row = document.createElement("label");
  row.className = "settings-row settings-toggle-row";
  const copy = document.createElement("div");
  const title = document.createElement("div");
  title.className = "settings-label";
  title.textContent = "自动完成 OTP 验证";
  const description = document.createElement("div");
  description.className = "settings-toggle-desc";
  description.textContent = "对已绑定 TOTP 的连接，自动选择 OTP 并提交验证码";
  copy.append(title, description);
  const input = document.createElement("input");
  input.type = "checkbox";
  input.className = "settings-switch";
  input.setAttribute("role", "switch");
  input.setAttribute("aria-label", title.textContent);
  input.disabled = true;
  row.append(copy, input);
  const hint = document.createElement("p");
  hint.className = "settings-hint";
  hint.textContent = "默认关闭，保存后用于新连接。请先保存 SSH 连接并绑定 TOTP。遇到失败或无法识别的验证步骤时转为手动处理；主机指纹确认、短信验证码和私钥口令仍需手动完成。";
  const error = document.createElement("p");
  error.className = "settings-error";
  error.setAttribute("role", "status");
  page.append(heading, row, hint, error);
  let disposed = false;
  let current = false;
  void invoke<SshSettings>("ssh_settings_get").then(settings => {
    if (disposed) return;
    current = settings.autoOtp;
    input.checked = current;
    input.disabled = false;
  }).catch(reason => {
    if (!disposed) error.textContent = `读取 SSH 设置失败：${String(reason)}`;
  });
  input.onchange = () => {
    const enabled = input.checked;
    input.disabled = true;
    error.textContent = "";
    void invoke<SshSettings>("ssh_settings_set_auto_otp", { enabled }).then(settings => {
      if (!disposed) current = settings.autoOtp;
    }).catch(reason => {
      if (!disposed) error.textContent = `保存 SSH 设置失败：${String(reason)}`;
    }).finally(() => {
      if (disposed) return;
      input.checked = current;
      input.disabled = false;
    });
  };
  return { page, dispose: () => { disposed = true; } };
}
