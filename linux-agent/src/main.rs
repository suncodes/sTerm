mod agent;
mod agy_native;
mod agy_transcript;
mod http;
mod process;
mod transport;

use serde_json::Value;
use std::io::{self, BufRead, Read};

const MAX_FRAME: usize = 2 * 1024 * 1024;
type Result<T> = std::result::Result<T, String>;

fn text<'a>(value: &'a Value, field: &str) -> Result<&'a str> {
    value[field].as_str().ok_or_else(|| format!("缺少 {field}"))
}

fn frame(reader: &mut impl BufRead) -> Result<Option<Value>> {
    let mut bytes = Vec::new();
    let count = reader
        .take((MAX_FRAME + 1) as u64)
        .read_until(b'\n', &mut bytes)
        .map_err(|error| error.to_string())?;
    if count == 0 {
        return Ok(None);
    }
    if count > MAX_FRAME || !bytes.ends_with(b"\n") {
        return Err("接入消息过大或不完整".into());
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| "无效接入消息".into())
}

fn run() -> Result<i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--version") {
        println!("sterm-linux-agent {}", env!("CARGO_PKG_VERSION"));
        return Ok(0);
    }
    if args.first().map(String::as_str) == Some("--agent") {
        return agent::run(args.get(1).ok_or("缺少 Agent")?, &args[2..]);
    }
    if args.first().map(String::as_str) == Some("--agy-title") {
        agent::agy_title();
        return Ok(0);
    }
    let mut input = io::stdin().lock();
    let configuration = frame(&mut input)?.ok_or("缺少初始化配置")?;
    let transport = transport::Transport::start(configuration)?;
    let result = (|| {
        while let Some(message) = frame(&mut input)? {
            if message["type"] == "shutdown" {
                break;
            }
            transport.dispatch(message)?;
        }
        Ok(0)
    })();
    transport.stop();
    result
}

fn main() {
    match run() {
        Ok(code) => std::process::exit(code),
        Err(message) => {
            eprintln!("sTerm：{}", message.chars().take(500).collect::<String>());
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frames_are_bounded_and_reject_truncated_json_lines() {
        assert!(frame(&mut &b"{\"ok\":true}\n"[..]).unwrap().unwrap()["ok"] == true);
        assert!(frame(&mut &b"{}"[..]).is_err());
        assert!(frame(&mut &vec![b'x'; MAX_FRAME + 1][..]).is_err());
        assert!(frame(&mut &b""[..]).unwrap().is_none());
    }
}
