import { invoke } from "@tauri-apps/api/core";
import { isSshCommand, parseSshCommand } from "./parse";
import type { SshOptions, SshPrompt, SshRespond, SshTotpRequest } from "./connection";
import type { SshProfile } from "./profiles";
import { totpControls } from "./totp";

function field(label: string, input: HTMLInputElement | HTMLSelectElement): HTMLLabelElement {
  const row = document.createElement("label");
  row.append(label, input);
  return row;
}

type FormMode = "quick" | "add" | "edit";

export function bindSshConnectionForm(
  connect: (options: SshOptions, name?: string, profileId?: string) => void,
  save: (options: SshOptions, name: string, id?: string) => Promise<SshProfile>,
): { open: (mode: FormMode, profile?: SshProfile) => void } {
  const dialog = document.querySelector<HTMLDialogElement>("#ssh-connect-dialog")!;
  const form = dialog.querySelector<HTMLFormElement>("form")!;
  const input = (name: string) => form.elements.namedItem(name) as HTMLInputElement;
  const host = input("host");
  const port = input("port");
  const user = input("username");
  const identity = input("identityFile");
  const saveToggle = input("save");
  const profileName = input("name");
  const submit = form.querySelector<HTMLButtonElement>("[data-submit]")!;
  const cancel = form.querySelector<HTMLButtonElement>("[data-cancel]")!;
  const title = document.getElementById("ssh-connect-title")!;
  const error = form.querySelector<HTMLElement>(".ssh-error")!;
  let mode: FormMode = "quick";
  let editing: SshProfile | undefined;

  const updateNameField = () => {
    profileName.parentElement!.hidden = mode === "quick" && !saveToggle.checked;
  };
  saveToggle.onchange = updateNameField;
  cancel.onclick = () => dialog.close();
  dialog.oncancel = event => { if (submit.disabled) event.preventDefault(); };
  form.oninput = () => { error.textContent = ""; };

  const fillTarget = (options?: SshOptions) => {
    host.value = options?.host ?? "";
    port.value = String(options?.port ?? 22);
    user.value = options?.username ?? "";
    identity.value = options?.identityFile ?? "";
  };
  const fillCommand = (text: string) => {
    try {
      fillTarget(parseSshCommand(text));
      error.textContent = "";
      return true;
    } catch (reason) {
      error.textContent = reason instanceof Error ? reason.message : String(reason);
      return false;
    }
  };
  host.onpaste = event => {
    const text = event.clipboardData?.getData("text/plain").trim() ?? "";
    if (!isSshCommand(text)) return;
    event.preventDefault();
    if (fillCommand(text) && !user.value) user.focus();
  };

  form.onsubmit = async event => {
    event.preventDefault();
    if (submit.disabled) return;
    if (isSshCommand(host.value.trim()) && !fillCommand(host.value)) return;
    host.value = host.value.trim();
    user.value = user.value.trim();
    if (!form.reportValidity()) return;

    const options: SshOptions = {
      host: host.value,
      username: user.value,
      port: port.valueAsNumber,
      identityFile: identity.value.trim() || undefined,
    };
    const shouldSave = mode !== "quick" || saveToggle.checked;
    const name = shouldSave ? profileName.value.trim() : "";
    submit.disabled = cancel.disabled = true;
    error.textContent = "";
    try {
      const profile = shouldSave ? await save(options, name, editing?.id) : undefined;
      const target = profile?.options ?? await invoke<SshOptions>("ssh_validate_options", { options });
      dialog.close();
      if (mode === "quick") connect(target, name, profile?.id);
    } catch (reason) {
      error.textContent = String(reason);
    } finally {
      submit.disabled = cancel.disabled = false;
    }
  };

  return {
    open(nextMode, profile) {
      if (dialog.open) return;
      mode = nextMode;
      editing = profile;
      const quick = mode === "quick";
      title.textContent = quick ? "SSH 快速连接" : mode === "add" ? "添加 SSH 连接" : "编辑 SSH 连接";
      submit.textContent = quick ? "连接" : "保存";
      saveToggle.parentElement!.hidden = !quick;
      saveToggle.checked = false;
      profileName.value = profile?.name ?? "";
      updateNameField();
      fillTarget(profile?.options);
      error.textContent = "";
      dialog.showModal();
      (mode === "edit" ? profileName : host).focus();
    },
  };
}

export function renderSshPrompt(
  container: HTMLElement,
  target: string,
  prompt: SshPrompt,
  respond: SshRespond,
  cancel: () => void,
  signal: AbortSignal,
  totp?: SshTotpRequest,
): void {
  const form = document.createElement("form");
  form.className = "dialog-card ssh-form";
  form.autocomplete = "off";
  form.setAttribute("aria-label", "SSH 登录");
  const title = document.createElement("div");
  title.className = "dialog-title";
  const targetEl = document.createElement("div");
  targetEl.className = "dialog-desc ssh-target";
  targetEl.textContent = target;
  form.append(title, targetEl);

  const inputs: (HTMLInputElement | HTMLSelectElement)[] = [];
  let otp: ReturnType<typeof totpControls> | undefined;
  let remember: HTMLInputElement | undefined;
  let confirmText = "继续";
  if (prompt.type === "hostKey") {
    title.textContent = prompt.previousFingerprint ? "SSH 主机指纹已变化" : "确认 SSH 主机指纹";
    const description = document.createElement("div");
    description.className = "dialog-desc";
    description.textContent = prompt.previousFingerprint
      ? "请与服务器管理员核对新指纹后再更新信任。"
      : "请与服务器管理员提供的指纹核对。";
    const fingerprint = document.createElement("code");
    fingerprint.className = "ssh-fingerprint";
    fingerprint.textContent = prompt.previousFingerprint
      ? `已信任 ${prompt.previousFingerprint}\n收到 ${prompt.fingerprint}\n${prompt.algorithm}`
      : `${prompt.algorithm}\n${prompt.fingerprint}`;
    form.append(description, fingerprint);
    confirmText = prompt.previousFingerprint ? "更新信任并继续" : "信任并继续";
  } else {
    const titles = { password: "SSH 密码认证", choice: "选择二次验证方式", otp: "输入 OTP 验证码" };
    title.textContent = prompt.type === "credentials" ? prompt.title || "SSH 认证" : titles[prompt.type];
    if (prompt.instructions) {
      const instructions = document.createElement("div");
      instructions.className = "dialog-desc ssh-instructions";
      instructions.textContent = prompt.instructions;
      form.append(instructions);
    }
    if (prompt.type === "choice") {
      const select = document.createElement("select");
      select.className = "dialog-input ssh-choice";
      select.setAttribute("aria-label", "验证方式");
      select.required = true;
      const placeholder = new Option("请选择", "", true, true);
      placeholder.disabled = true;
      select.append(placeholder);
      for (const { value, label } of prompt.choices) select.add(new Option(label, value));
      form.append(field("验证方式", select));
      inputs.push(select);
    } else {
      const fields = prompt.type === "credentials" ? prompt.fields : [{
        label: prompt.type === "password" ? "服务器密码" : "OTP 验证码", echo: false,
      }];
      for (const item of fields) {
        const input = document.createElement("input");
        input.className = "dialog-input";
        input.type = item.echo ? "text" : "password";
        input.autocomplete = "off";
        input.spellcheck = false;
        if (prompt.type === "otp") {
          input.inputMode = "numeric";
          input.required = true;
          if (totp) otp = totpControls(input, totp, prompt.hasTotp, signal);
        }
        form.append(field(item.label || "应答", input));
        inputs.push(input);
      }
    }
    if (otp) form.append(otp.element);
    if (prompt.type === "password" && prompt.canRemember) {
      remember = document.createElement("input");
      remember.type = "checkbox";
      const label = document.createElement("label");
      label.className = "ssh-save-toggle";
      label.append(remember, "记住服务器密码");
      form.append(label);
    }
  }

  const error = document.createElement("p");
  error.className = "ssh-error";
  error.setAttribute("role", "alert");
  const buttons = document.createElement("div");
  buttons.className = "dialog-buttons";
  const cancelBtn = document.createElement("button");
  cancelBtn.className = "dialog-btn";
  cancelBtn.type = "button";
  cancelBtn.textContent = "取消";
  cancelBtn.onclick = cancel;
  const confirm = document.createElement("button");
  confirm.className = "dialog-btn " + (prompt.type === "hostKey" && prompt.previousFingerprint ? "danger" : "accent");
  confirm.type = "submit";
  confirm.textContent = confirmText;
  buttons.append(cancelBtn, confirm);
  form.append(error, buttons);
  form.onsubmit = event => {
    event.preventDefault();
    if (signal.aborted || confirm.disabled || (otp && !otp.beforeSubmit())) return;
    confirm.disabled = true;
    const answers = inputs.map(input => {
      const answer = input.value;
      input.value = "";
      return answer;
    });
    void respond(answers, remember?.checked).then(() => {
      if (container.contains(form)) renderSshProgress(container, "正在认证…", cancel);
    }).catch(reason => {
      if (!container.contains(form)) return;
      error.textContent = String(reason);
      confirm.disabled = false;
      inputs[0]?.focus();
    });
  };
  container.replaceChildren(form);
  otp?.start();
  if (container.getBoundingClientRect().width) (inputs[0] ?? cancelBtn).focus();
}

export function renderSshProgress(container: HTMLElement, status: string, cancel: () => void): void {
  const card = document.createElement("div");
  card.className = "dialog-card ssh-form";
  const message = document.createElement("p");
  message.className = "dialog-title";
  message.setAttribute("role", "status");
  message.textContent = status;
  const buttons = document.createElement("div");
  buttons.className = "dialog-buttons";
  const button = document.createElement("button");
  button.type = "button";
  button.className = "dialog-btn";
  button.textContent = "取消";
  button.onclick = cancel;
  buttons.append(button);
  card.append(message, buttons);
  container.replaceChildren(card);
  if (container.getBoundingClientRect().width) button.focus();
}
