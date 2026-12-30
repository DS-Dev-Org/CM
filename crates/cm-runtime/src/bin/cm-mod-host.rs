// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

#[path = "cm-mod-host/protocol.rs"]
mod protocol;
#[path = "cm-mod-host/wire.rs"]
mod wire;
#[path = "cm-mod-host/worker.rs"]
mod worker;

use std::io::{self, IsTerminal};
use std::process::ExitCode;
use std::time::Duration;

fn run() -> protocol::Result<()> {
    let (ready, waiting) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        if matches!(
            waiting.recv_timeout(Duration::from_secs(15)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ) {
            std::process::exit(2);
        }
    });
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let (package, id, native) = protocol::handshake(&mut input)?;
    if !native {
        ready.send(())?;
        return protocol::probe(input, output, id);
    }
    let open: wire::Open = wire::read(&mut input)?.ok_or("missing plan")?;
    if open.session != id || !open.home.is_absolute() {
        return Err("invalid worker plan".into());
    }
    cm_runtime::package::bind_worker(&package.inventory)?;
    ready.send(())?;
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()?
        .block_on(worker::run(open, &mut input, &mut output))
}

fn main() -> ExitCode {
    if std::env::args_os().len() != 1
        || io::stdin().is_terminal()
        || io::stdout().is_terminal()
        || run().inspect_err(|e| eprintln!("worker failed {e}")).is_err()
    {
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
