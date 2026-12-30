// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 仅供隔离基准的同步私有管道。单条消息最多 16 KiB。
use std::io::{self, BufRead, Read, Write};

pub fn receive(reader: &mut impl BufRead) -> Option<String> {
    let mut line = String::new();
    let n = reader.take(16385).read_line(&mut line).unwrap();
    if n == 0 {
        return None;
    }
    assert!(n <= 16384 && line.pop() == Some('\n'));
    Some(line)
}

pub fn respond(value: &str) {
    assert!(!value.contains('\n') && value.len() < 16384);
    let mut out = io::stdout().lock();
    writeln!(out, "{value}").unwrap();
    out.flush().unwrap();
}

pub fn serve(mut submit: impl FnMut(&str) -> String) {
    let mut input = io::stdin().lock();
    respond("ready");
    while let Some(message) = receive(&mut input) {
        if message == ":ping" {
            respond("pong");
        } else {
            respond(&submit(&message));
        }
    }
}
