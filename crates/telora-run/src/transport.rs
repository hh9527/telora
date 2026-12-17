//! Serving transports are deferred in the WasmGC wave; keep CLI Bind parser cleanly stubbed.
use anyhow::{Result, bail};
use std::{net::SocketAddr, path::PathBuf, str::FromStr};

#[derive(Clone, Debug)]
pub enum Bind {
    Stdio,
    LocatedStdio,
    Http(SocketAddr),
    Unix(PathBuf),
}

impl FromStr for Bind {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, String> {
        if value == "stdio+located://" {
            return Ok(Self::LocatedStdio);
        }
        if value == "stdio+jsonl://" {
            return Ok(Self::Stdio);
        }
        if let Some(addr) = value.strip_prefix("http://") {
            return addr
                .parse()
                .map(Self::Http)
                .map_err(|_| "expected http://IP:PORT".into());
        }
        if let Some(path) = value.strip_prefix("http+unix://") {
            if !cfg!(unix) {
                return Err("Unix sockets are unavailable on this platform".into());
            }
            if !path.starts_with('/') || path.contains(['?', '#']) {
                return Err("expected http+unix:///absolute/path.sock".into());
            }
            return Ok(Self::Unix(path.into()));
        }
        Err("expected stdio+jsonl://, stdio+located://, http://IP:PORT or http+unix:///absolute/path.sock".into())
    }
}

pub fn serve(
    _bind: Bind,
    _limit: usize,
    _transform: impl FnMut(&[u8]) -> Result<Vec<u8>>,
) -> Result<()> {
    bail!("http/stdio serving is deferred in WasmGC runtime; use one-shot transform via stdin")
}
