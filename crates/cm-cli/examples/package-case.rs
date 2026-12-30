// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 只供打包与迁移验收使用，运行真实管理命令，不启动 Codex。
use clap::Parser;
use cm_cli::{ManagementCommand, runtime::config};
use std::path::PathBuf;

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    command: ManagementCommand,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let home = PathBuf::from(std::env::var_os("CM_FIXTURE_HOME").ok_or("missing fixture home")?);
    cm_cli::bind_host("0.175.0", &home)?;
    #[cfg(feature = "shared-host")]
    if std::env::var_os("CM_FIXTURE_TRANSLATE").is_some() {
        use cm_cli::runtime::{ext::content::MessageId, runtime::Hub};
        return tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()?
            .block_on(async {
                let hub = Hub::start_shared(&home, &config::Options::default()).await?;
                let pid = hub.worker_pid().ok_or("missing worker")?;
                let thread = hub.thread();
                let turn = thread.turn();
                let value = turn
                    .rewrite_content(&MessageId::default(), "user", "你好世界", None)
                    .await?;
                assert_eq!(value.text, "Hello world");
                assert_eq!(hub.worker_pid(), Some(pid));
                drop(turn);
                drop(thread);
                hub.finish().await;
                assert!(hub.worker_pid().is_none());
                println!("SWITCH translated and stopped");
                Ok(())
            });
    }
    let command = Cli::parse().command;
    #[cfg(feature = "gnu-migration")]
    if let Some(source) = std::env::var_os("CM_FIXTURE_GNU_HOME") {
        let program = std::env::var_os("CM_FIXTURE_GNU_HOST").ok_or("missing source program")?;
        cm_cli::list_gnu(command, &PathBuf::from(source), &PathBuf::from(program))?;
        return Ok(());
    }
    cm_cli::run(command, &home, &config::Options::default())?;
    #[cfg(feature = "gnu-migration")]
    if let Some(value) = std::env::var_os("CM_FIXTURE_SEED") {
        cm_cli::runtime::state::write(&home, "translate", "notes", value.as_encoded_bytes())?;
    }
    Ok(())
}
