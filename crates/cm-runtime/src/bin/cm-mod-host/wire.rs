// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 只传计划归属、代次和有界字节。管道读到半条记录必须结束会话。
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::io::{self, Read, Write};
use std::path::PathBuf;

const MAX_HEADER: usize = 4096;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Open {
    pub session: [u8; 16],
    pub home: PathBuf,
    pub generation: String,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Header {
    pub version: u8,
    pub session: [u8; 16],
    pub generation: String,
    pub worker: u32,
    pub turn: u64,
    pub handle: u64,
    pub op: String,
    pub owner: String,
    pub contribution: String,
    pub manifest: String,
    pub payload: String,
    pub size: u64,
}

#[derive(Deserialize, Serialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub request: Header,
    pub status: String,
    pub size: u64,
}

pub fn write(out: &mut impl Write, header: &impl Serialize) -> io::Result<()> {
    let bytes = serde_json::to_vec(header)?;
    if bytes.len() > MAX_HEADER {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    out.write_all(&(bytes.len() as u16).to_le_bytes())?;
    out.write_all(&bytes)?;
    out.flush()
}

pub fn read<T: DeserializeOwned>(input: &mut impl Read) -> io::Result<Option<T>> {
    let mut len = [0; 2];
    if input.read(&mut len[..1])? == 0 {
        return Ok(None);
    }
    input.read_exact(&mut len[1..])?;
    let len = usize::from(u16::from_le_bytes(len));
    if !(1..=MAX_HEADER).contains(&len) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut buf = [0; MAX_HEADER];
    input.read_exact(&mut buf[..len])?;
    Ok(Some(serde_json::from_slice(&buf[..len])?))
}

pub fn body(input: &mut impl Read, size: u64) -> io::Result<Vec<u8>> {
    if size > cm_abi::MAX_RESOURCE_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = vec![0; size as usize];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}
