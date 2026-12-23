use crate::{Result, MAX_FRAME};
use serde_json::Value;
use std::{
    io::{BufReader, Read, Write},
    net::TcpStream,
    time::Duration,
};

pub struct Message {
    pub first: String,
    pub token: String,
    pub body: Value,
}

pub fn read(stream: &mut TcpStream) -> Result<Message> {
    let mut reader = BufReader::new(stream);
    let mut header = Vec::new();
    while !header.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        reader
            .read_exact(&mut byte)
            .map_err(|error| error.to_string())?;
        header.push(byte[0]);
        if header.len() > 16384 {
            return Err("接入 HTTP 头过大".into());
        }
    }
    let header = std::str::from_utf8(&header).map_err(|_| "无效 HTTP 头")?;
    let mut lines = header.split("\r\n");
    let first = lines.next().unwrap_or_default().to_string();
    let mut length = 0;
    let mut token = String::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            match name.to_ascii_lowercase().as_str() {
                "content-length" => {
                    length = value
                        .trim()
                        .parse::<usize>()
                        .map_err(|_| "无效 HTTP 长度")?
                }
                "authorization" => {
                    token = value
                        .trim()
                        .strip_prefix("Bearer ")
                        .unwrap_or_default()
                        .to_string()
                }
                "origin" | "transfer-encoding" => return Err("不支持的接入 HTTP 请求".into()),
                _ => {}
            }
        }
    }
    if length > MAX_FRAME {
        return Err("接入 HTTP 内容过大".into());
    }
    let mut bytes = vec![0; length];
    reader
        .read_exact(&mut bytes)
        .map_err(|error| error.to_string())?;
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).map_err(|_| "无效 HTTP JSON")?
    };
    Ok(Message { first, token, body })
}

pub fn respond(stream: &mut TcpStream, status: u16, body: Value) -> Result<()> {
    let bytes = serde_json::to_vec(&body).map_err(|error| error.to_string())?;
    if bytes.len() > MAX_FRAME {
        return Err("接入 HTTP 响应过大".into());
    }
    write!(stream, "HTTP/1.1 {status} Result\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",bytes.len()).map_err(|error|error.to_string())?;
    stream.write_all(&bytes).map_err(|error| error.to_string())
}

pub fn call(address: &str, token: &str, route: &str, body: Value) -> Result<Value> {
    call_with_timeout(address, token, route, body, Duration::from_secs(50))
}

pub fn call_with_timeout(address: &str, token: &str, route: &str, body: Value, timeout: Duration) -> Result<Value> {
    let port = address
        .strip_prefix("http://127.0.0.1:")
        .and_then(|port| port.parse::<u16>().ok())
        .ok_or("无效的本机桥接地址")?;
    if token.contains(['\r', '\n']) {
        return Err("无效的会话凭据".into());
    }
    let mut stream =
        TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), timeout.min(Duration::from_secs(3)))
            .map_err(|error| error.to_string())?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|error| error.to_string())?;
    stream
        .set_write_timeout(Some(timeout.min(Duration::from_secs(5))))
        .map_err(|error| error.to_string())?;
    let bytes = serde_json::to_vec(&body).map_err(|error| error.to_string())?;
    if bytes.len() > MAX_FRAME {
        return Err("接入请求过大".into());
    }
    write!(stream,"POST {route} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",bytes.len()).map_err(|error|error.to_string())?;
    stream
        .write_all(&bytes)
        .map_err(|error| error.to_string())?;
    let response = read(&mut stream)?;
    let status = response
        .first
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or("无效 HTTP 响应")?;
    if status >= 400 {
        return Err(response.body["message"]
            .as_str()
            .unwrap_or("Agent 接入失败")
            .to_string());
    }
    Ok(response.body)
}
