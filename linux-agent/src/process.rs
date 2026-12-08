use crate::Result;
use std::{
    fs,
    os::unix::{fs::MetadataExt, process::CommandExt},
    path::Path,
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};

pub fn uid() -> u32 {
    unsafe { libc::getuid() }
}

pub fn identity(pid: u32) -> Result<String> {
    let status = fs::read_to_string(format!("/proc/{pid}/stat")).map_err(|_| "进程已退出")?;
    status
        .rsplit_once(')')
        .and_then(|(_, fields)| fields.split_whitespace().nth(19))
        .map(str::to_string)
        .ok_or("无效进程身份".into())
}

pub struct Group {
    pub pid: u32,
    pub identity: String,
}

impl Group {
    pub fn wrapper(pid: u32, expected: &Path) -> Result<Self> {
        if pid <= 1
            || pid == std::process::id()
            || unsafe { libc::getpgid(pid as i32) } != pid as i32
        {
            return Err("Agent 不在独立终端进程组".into());
        }
        let directory = format!("/proc/{pid}");
        let status = fs::metadata(&directory).map_err(|_| "启动进程已退出")?;
        let executable =
            fs::read_link(format!("{directory}/exe")).map_err(|_| "无法核对启动程序")?;
        let command = fs::read(format!("{directory}/cmdline")).map_err(|_| "无法核对启动参数")?;
        if status.uid() != uid()
            || executable != expected.canonicalize().map_err(|_| "启动程序已不存在")?
            || !command
                .split(|byte| *byte == 0)
                .any(|part| part == b"--agent")
        {
            return Err("Linux 启动进程身份不匹配".into());
        }
        Ok(Self {
            pid,
            identity: identity(pid)?,
        })
    }

    pub fn owns(&self, child: u32) -> bool {
        if identity(self.pid).ok().as_ref() != Some(&self.identity) {
            return false;
        }
        let Ok(status) = fs::read_to_string(format!("/proc/{child}/status")) else {
            return false;
        };
        status
            .lines()
            .find_map(|line| line.strip_prefix("PPid:"))
            .and_then(|pid| pid.trim().parse::<u32>().ok())
            == Some(self.pid)
            && unsafe { libc::getpgid(child as i32) } == self.pid as i32
    }

    pub fn running(&self) -> bool {
        identity(self.pid).ok().as_ref() == Some(&self.identity)
            && fs::read_to_string(format!("/proc/{}/stat", self.pid)).is_ok_and(|status| {
                status.rsplit_once(')').and_then(|(_, fields)| fields.split_whitespace().next()) != Some("Z")
            })
    }

    pub fn stop(&self) {
        if identity(self.pid).ok().as_ref() != Some(&self.identity)
            || unsafe { libc::getpgid(self.pid as i32) } != self.pid as i32
        {
            return;
        }
        let members: Vec<_> = fs::read_dir("/proc")
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let pid = entry.file_name().to_str()?.parse::<u32>().ok()?;
                if unsafe { libc::getpgid(pid as i32) } != self.pid as i32 {
                    return None;
                }
                Some((pid, identity(pid).ok()?))
            })
            .collect();
        unsafe {
            libc::kill(-(self.pid as i32), libc::SIGTERM);
        }
        thread::sleep(Duration::from_millis(100));
        for (pid, started) in members {
            if identity(pid).ok().as_ref() == Some(&started)
                && unsafe { libc::getpgid(pid as i32) } == self.pid as i32
            {
                unsafe {
                    libc::kill(pid as i32, libc::SIGKILL);
                }
            }
        }
    }
}

pub struct Backend {
    pub child: Child,
    pub group: Group,
    pub port: u16,
}

impl Drop for Backend {
    fn drop(&mut self) {
        self.group.stop();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn output(mut command: Command, limit: usize) -> Result<String> {
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::process::Stdio;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    let mut child = command
        .spawn()
        .map_err(|error| format!("无法启动 Linux Agent：{error}"))?;
    let mut stdout = child.stdout.take().ok_or("程序输出不可用")?;
    let descriptor = stdout.as_raw_fd();
    if unsafe {
        libc::fcntl(
            descriptor,
            libc::F_SETFL,
            libc::fcntl(descriptor, libc::F_GETFL) | libc::O_NONBLOCK,
        )
    } < 0
    {
        let _ = child.kill();
        let _ = child.wait();
        return Err("无法读取 Agent 非阻塞输出".into());
    }
    let mut bytes = Vec::new();
    let mut buffer = [0; 1024];
    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        let status = child.try_wait().map_err(|error| error.to_string())?;
        loop {
            match stdout.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => {
                    bytes.extend_from_slice(&buffer[..count]);
                    if bytes.len() > limit {
                        break;
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error.to_string());
                }
            }
        }
        if let Some(status) = status {
            break Ok(status);
        }
        if Instant::now() >= deadline || bytes.len() > limit {
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.wait();
            break Err("读取 Agent 版本超时".to_string());
        }
        thread::sleep(Duration::from_millis(20));
    };
    if !status?.success() || bytes.len() > limit {
        return Err("无法读取 Agent 版本，请检查终端中的 CLI 与运行环境".into());
    }
    String::from_utf8(bytes).map_err(|_| "Agent 版本编码无效".into())
}

pub fn executable(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    unsafe { libc::access(path.as_ptr(), libc::X_OK) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recycled_or_unowned_processes_cannot_be_stopped() {
        let mut child = Command::new("/bin/sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        let group = Group {
            pid: child.id(),
            identity: "old-start-time".into(),
        };
        group.stop();
        assert!(child.try_wait().unwrap().is_none());
        assert!(Group::wrapper(child.id(), &std::env::current_exe().unwrap()).is_err());
        let group = Group {
            pid: child.id(),
            identity: identity(child.id()).unwrap(),
        };
        assert!(group.running());
        group.stop();
        assert!(!child.wait().unwrap().success());
        assert!(!group.running());
    }
}
