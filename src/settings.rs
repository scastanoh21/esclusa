//! Local control plane. These requests are never part of MCP's Query enum.
use crate::{
    adaptive::Config,
    learning::Setting,
    prevention::Mode,
    protocol::{Reply, Request, Response},
};
use serde::{Deserialize, Serialize};
use std::{io, os::unix::net::UnixStream, time::Duration};

#[derive(Default, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Values {
    pub policy: Config,
    pub learning: Setting,
    pub prevention: Mode,
}
#[derive(Default, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub host: String,
    pub revision: String,
    pub margin_bytes: u64,
    pub active: usize,
    pub draining: bool,
    pub values: Values,
}
#[derive(Debug, Serialize, Deserialize)]
pub enum Command {
    Get,
    Apply {
        host: String,
        revision: String,
        values: Values,
        policy: PolicyWrite,
    },
    Reload {
        host: String,
        revision: String,
    },
}
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum PolicyWrite {
    IfChanged,
    Persist,
    Reset,
}

impl Snapshot {
    pub(crate) fn apply(&self, values: Values, policy: PolicyWrite) -> Command {
        Command::Apply {
            host: self.host.clone(),
            revision: self.revision.clone(),
            values,
            policy,
        }
    }
    pub(crate) fn decode(response: Response, expected: Option<&str>) -> io::Result<Self> {
        if expected.is_some_and(|h| h != response.host) {
            return Err(io::Error::other("daemon host changed"));
        }
        match response.result {
            Reply::Read(v) => {
                let s: Self = serde_json::from_value(v)?;
                if s.host.is_empty() || s.host != response.host || s.revision.is_empty() {
                    return Err(io::Error::other("invalid settings identity"));
                }
                s.values.policy.validate()?;
                Ok(s)
            }
            Reply::Error(e) => Err(io::Error::other(e)),
            _ => Err(io::Error::other("unsupported settings response")),
        }
    }
}

pub(crate) fn request(cmd: Command) -> io::Result<Snapshot> {
    let mut socket = UnixStream::connect(crate::runtime::existing_directory()?.join("socket"))?;
    let limit = Some(Duration::from_secs(3));
    socket.set_read_timeout(limit)?;
    socket.set_write_timeout(limit)?;
    crate::ipc::authenticate(&socket)?;
    let req = Request::Settings(cmd);
    crate::ipc::send(&mut socket, &req)?;
    let response = crate::ipc::receive(&mut socket).map_err(|_| {
        io::Error::other(
            "Settings unavailable or reply lost. Check the daemon version and re-read live policy.",
        )
    })?;
    let expected = match &req {
        Request::Settings(Command::Apply { host, .. } | Command::Reload { host, .. }) => {
            Some(host.as_str())
        }
        _ => None,
    };
    Snapshot::decode(response, expected)
}
