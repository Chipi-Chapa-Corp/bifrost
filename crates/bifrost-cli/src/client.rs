use anyhow::{Context, Result, bail};
use bifrost_core::env;
use bifrost_core::protocol::{IpcRequest, IpcResponse};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

pub fn send_ipc(socket: Option<&Path>, req: &IpcRequest) -> Result<IpcResponse> {
    let path = socket
        .map(|p| p.to_path_buf())
        .unwrap_or_else(env::socket_path);
    let mut stream = UnixStream::connect(&path).with_context(|| {
        format!(
            "cannot connect to bifrostd at {} (is bifrostd running?)",
            path.display()
        )
    })?;
    stream.set_read_timeout(Some(Duration::from_secs(20)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;

    let payload = serde_json::to_string(req)?;
    stream.write_all(payload.as_bytes())?;
    stream.write_all(b"\n")?;
    stream.flush()?;

    let mut line = String::new();
    let mut reader = BufReader::new(stream);
    reader.read_line(&mut line)?;
    if line.trim().is_empty() {
        bail!("empty response from bifrostd");
    }
    let resp: IpcResponse = serde_json::from_str(&line)?;
    Ok(resp)
}
