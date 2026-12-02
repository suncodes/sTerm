import { invoke } from "@tauri-apps/api/core";
import { showConfirmDialog } from "../ui/dialog";
import { showToast } from "../ui/toast";
import { formatSshAddress, formatSshTarget, type SshOptions } from "./connection";
import { bindSshConnectionForm } from "./forms";

export interface SshProfile {
  id: string;
  name: string;
  options: SshOptions;
}

export interface SshProfileMenu {
  connect: () => void;
  edit: () => void;
  remove: () => void;
  forgetPassword: () => void;
  forgetTotp: () => void;
}

export class SshProfiles {
  private readonly group = document.getElementById("ssh-sidebar")!;
  private readonly list = document.getElementById("ssh-profiles")!;
  private readonly toggle = document.querySelector<HTMLButtonElement>("#ssh-group-toggle")!;
  private readonly add = document.querySelector<HTMLButtonElement>("#btn-add-ssh")!;
  private readonly form: ReturnType<typeof bindSshConnectionForm>;
  private profiles: SshProfile[] = [];
  private loadError = "";
  private readonly loading: Promise<void>;

  constructor(
    private readonly connect: (options: SshOptions, name?: string, profileId?: string) => void,
    private readonly showMenu: (event: MouseEvent, row: HTMLElement, actions: SshProfileMenu) => void,
  ) {
    this.loading = this.load();
    this.form = bindSshConnectionForm(connect, async (options, name, id) => {
      await this.loading;
      this.profiles = await invoke<SshProfile[]>("ssh_profile_save", { options, name, id });
      this.loadError = "";
      this.setExpanded(true);
      this.render();
      return this.profiles.find(profile => profile.id === id) ?? this.profiles[this.profiles.length - 1];
    });
    document.querySelector<HTMLButtonElement>("#btn-ssh-connect")!.onclick = () => this.form.open("quick");
    this.add.onclick = () => this.form.open("add");
    this.toggle.onclick = () => this.setExpanded(this.list.hidden);
    this.setExpanded(localStorage.getItem("sterm-ssh-collapsed") !== "true");
  }

  private setExpanded(expanded: boolean): void {
    this.group.classList.toggle("collapsed", !expanded);
    this.toggle.setAttribute("aria-expanded", String(expanded));
    this.list.hidden = !expanded;
    localStorage.setItem("sterm-ssh-collapsed", String(!expanded));
  }

  private async load(): Promise<void> {
    try {
      this.profiles = await invoke<SshProfile[]>("ssh_profile_list");
    } catch (error) {
      this.loadError = String(error);
    }
    this.render();
  }

  private render(): void {
    const focused = (document.activeElement as HTMLElement | null)?.dataset.sshProfileId;
    this.list.replaceChildren();
    if (this.loadError || this.profiles.length === 0) {
      const message = document.createElement("p");
      message.className = "ssh-group-message";
      message.textContent = this.loadError ? "读取 SSH 连接失败" : "暂无已保存的连接";
      if (this.loadError) message.title = this.loadError;
      this.list.append(message);
      return;
    }

    for (const profile of this.profiles) {
      const target = formatSshTarget(profile.options);
      const row = document.createElement("div");
      row.className = "ws-item ssh-profile";
      row.dataset.sshProfileId = profile.id;
      row.tabIndex = 0;
      row.title = target;
      row.setAttribute("aria-label", profile.name ? `${profile.name}，${target}` : target);

      const name = document.createElement("div");
      name.className = "ws-name";
      name.textContent = profile.name || target;
      row.append(name);
      if (profile.name) {
        const address = document.createElement("div");
        address.className = "ws-path";
        address.textContent = formatSshAddress(profile.options);
        row.append(address);
      }

      const connect = () => this.connect(profile.options, profile.name, profile.id);
      const actions = {
        connect,
        edit: () => this.form.open("edit", profile),
        remove: () => void this.remove(profile),
        forgetPassword: () => void this.forgetCredential(profile, row, "password"),
        forgetTotp: () => void this.forgetCredential(profile, row, "totp"),
      };
      row.ondblclick = connect;
      row.onkeydown = event => {
        if (event.key === "Enter" && !event.repeat && !event.isComposing) {
          event.preventDefault();
          connect();
        } else if (event.key === "ContextMenu" || (event.shiftKey && event.key === "F10")) {
          event.preventDefault();
          row.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true }));
        }
      };
      row.oncontextmenu = event => this.showMenu(event, row, actions);
      this.list.append(row);
      if (focused === profile.id) row.focus();
    }
  }

  private async forgetCredential(profile: SshProfile, row: HTMLElement, credential: "password" | "totp"): Promise<void> {
    const name = profile.name || formatSshTarget(profile.options);
    const isPassword = credential === "password";
    const label = isPassword ? "服务器密码" : "TOTP";
    const confirm = await showConfirmDialog({
      title: isPassword ? "清除已保存的密码" : "清除已保存的 TOTP",
      message: `确定清除「${name}」保存的 ${label} 吗？`,
      confirmText: isPassword ? "清除密码" : "清除 TOTP",
      danger: true,
    });
    row.focus();
    if (!confirm) return;
    try {
      const removed = await invoke<boolean>(`ssh_profile_forget_${credential}`, { id: profile.id });
      showToast(removed ? `已清除 ${label}` : `这条连接尚未保存 ${label}`);
    } catch (error) {
      showToast(`清除${label}失败：${error}`);
    }
  }

  private async remove(profile: SshProfile): Promise<void> {
    const name = profile.name || formatSshTarget(profile.options);
    if (!await showConfirmDialog({
      title: "移除 SSH 连接",
      message: `确定从侧栏移除「${name}」吗？`,
      confirmText: "移除",
      danger: true,
    })) {
      this.list.querySelector<HTMLElement>(`[data-ssh-profile-id="${CSS.escape(profile.id)}"]`)?.focus();
      return;
    }
    try {
      this.profiles = await invoke<SshProfile[]>("ssh_profile_remove", { id: profile.id });
      this.loadError = "";
      this.render();
      this.add.focus();
    } catch (error) {
      showToast(`移除 SSH 连接失败：${error}`);
    }
  }
}
