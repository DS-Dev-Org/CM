// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! Host 只持有本次启动的目录，异步回调通过 AppEvent 回到 UI 线程。
use anyhow::{Error, Result};
use cm_cli::runtime::{
    commands::{Catalog, Entry, Outcome},
    config::Options,
    runtime::Hub,
};
use std::{
    ffi::OsString,
    path::Path,
    sync::{Arc, Mutex, OnceLock, RwLock},
};

struct Host {
    hub: Hub,
    home: std::path::PathBuf,
    catalog: RwLock<Arc<Catalog>>,
    builtin: Vec<String>,
    args: Vec<OsString>,
}
static HOST: OnceLock<Host> = OnceLock::new();
static ARGS: OnceLock<Vec<OsString>> = OnceLock::new();
static SAFE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub(crate) fn safe_mode() -> bool {
    SAFE.load(std::sync::atomic::Ordering::Acquire)
}

pub(crate) fn hub() -> Option<&'static Hub> {
    HOST.get().map(|h| &h.hub)
}
pub fn enabled(module: &str) -> bool {
    !hub().is_some_and(|h| h.extensions().disabled.contains_key(module))
}
pub fn arguments() -> Vec<OsString> {
    HOST.get()
        .map(|h| h.args.clone())
        .or_else(|| ARGS.get().cloned())
        .unwrap_or_else(|| std::env::args_os().collect())
}

static OPTIONS: OnceLock<Options> = OnceLock::new();
pub(crate) fn options() -> &'static Options {
    OPTIONS.get_or_init(Options::default)
}

fn print(out: Outcome) -> Result<bool> {
    for (owner, item) in out.outputs {
        if let Some(prompt) = item.confirm {
            eprintln!("[{owner}] {prompt} [y/N]");
            let mut answer = String::new();
            std::io::stdin().read_line(&mut answer)?;
            if !matches!(answer.trim().to_lowercase().as_str(), "y" | "yes") {
                return Ok(false);
            }
        }
        if let Some(text) = item.text {
            println!("{text}")
        }
        if let Some(input) = item.input {
            println!("{input}")
        }
        if let Some(notice) = item.notice {
            eprintln!("[{owner}] {notice}")
        }
    }
    Ok(!out.cancelled)
}

pub async fn run_cli(
    home: &Path,
    cli: clap::Command,
    slash: Vec<&'static str>,
    dispatch: impl Future<Output = Result<()>>,
) -> Result<()> {
    let result = run_inner(home, cli, slash, dispatch).await;
    if let Some(h) = hub() {
        h.finish().await;
    }
    result
}
async fn run_inner(
    home: &Path,
    cli: clap::Command,
    slash: Vec<&'static str>,
    dispatch: impl Future<Output = Result<()>>,
) -> Result<()> {
    crate::security::bind_home(home);
    let mut args: Vec<_> = std::env::args_os().collect();
    if args.get(1).is_some_and(|a| a == "--safe-mode") {
        SAFE.store(true, std::sync::atomic::Ordering::Release);
        args.remove(1);
        let _ = ARGS.set(args);
        return dispatch.await;
    }
    let (opts, index) = cm_cli::root_options(&cli, &mut args)?;
    if !opts.overrides.is_empty() {
        let _ = ARGS.set(args.clone());
        let _ = OPTIONS.set(opts);
    }
    let raw = index.and_then(|i| args[i].to_str());
    if matches!(raw, Some("mod" | "self"))
        || (!home.join("cm").is_dir()
            && options().overrides.is_empty()
            && args
                .iter()
                .skip(1)
                .any(|arg| matches!(arg.to_str(), Some("--help" | "-h" | "--version" | "-V"))))
    {
        return dispatch.await;
    }
    let home = crate::startup(home)?;
    let hub = Hub::start_shared(&home, options()).await?;
    let builtin = cli
        .get_subcommands()
        .map(|s| s.get_name().to_owned())
        .chain(slash.iter().map(|s| format!("/{s}")))
        .collect::<Vec<_>>();
    let mut catalog = Catalog::build(&hub.extensions(), builtin.clone()).map_err(Error::msg)?;
    for sub in cli.get_subcommands() {
        for alias in sub.get_all_aliases() {
            let entry = catalog.0[sub.get_name()].clone();
            anyhow::ensure!(
                catalog.0.insert(alias.to_owned(), entry).is_none(),
                "command alias {alias} already exists"
            );
        }
    }
    crate::tools::validate(&hub.extensions()).map_err(Error::msg)?;
    crate::security::start(&hub, &std::env::current_dir()?).await?;
    for note in &hub.extensions().notices {
        eprintln!("CM: {note}")
    }
    let entry = raw
        .filter(|s| !s.starts_with('/'))
        .and_then(|s| catalog.0.get(s))
        .cloned();
    let mut input = String::new();
    if let (Some(i), Some(cmd)) = (index, &entry) {
        args[i] = cmd.target.clone().into();
        input = args[i + 1..]
            .iter()
            .map(|s| s.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ");
    }
    // 共享后台服务不会继承本进程的原生实例。托管 TUI 必须留在当前 Host。
    if home.join("current").is_file()
        && entry
            .as_ref()
            .is_none_or(|e| matches!(e.target.as_str(), "resume" | "fork"))
        && !args
            .iter()
            .skip(1)
            .take_while(|arg| *arg != "--")
            .any(|arg| arg == "--no-daemon")
    {
        args.insert(1, "--no-daemon".into());
    }
    HOST.set(Host {
        hub,
        home,
        catalog: RwLock::new(Arc::new(catalog)),
        builtin,
        args,
    })
    .map_err(|_| Error::msg("CM host already started"))?;
    let Some(entry) = entry else {
        return dispatch.await;
    };
    let hub = hub_ref();
    let out = hub
        .command(&entry, &input, false)
        .await
        .map_err(Error::msg)?;
    let builtin = out.builtin;
    if !print(out)? {
        return Ok(());
    }
    if builtin {
        dispatch.await?;
    }
    print(
        hub.command(&entry, &input, true)
            .await
            .map_err(Error::msg)?,
    )?;
    Ok(())
}

fn hub_ref() -> &'static Hub {
    &HOST.get().expect("CM catalog is available").hub
}

pub(crate) fn decorate(mut cmd: clap::Command) -> clap::Command {
    let Some(host) = HOST.get() else { return cmd };
    for (name, entry) in &host.catalog.read().unwrap().0 {
        if name.starts_with('/') || entry.attribution.is_empty() && entry.hidden.is_none() {
            continue;
        }
        let hidden = entry.hidden.is_some();
        let attr = entry.attribution.join(", ");
        if entry.builtin && *name == entry.target {
            cmd = cmd.mut_subcommand(name.clone(), |sub| {
                let about = format!(
                    "{} [{attr}]",
                    sub.get_about().map(ToString::to_string).unwrap_or_default()
                );
                sub.hide(hidden).about(about)
            });
        } else if !hidden
            && !cmd
                .get_subcommands()
                .any(|s| s.get_all_aliases().any(|a| a == name))
        {
            cmd = cmd.subcommand(
                clap::Command::new(name.clone()).about(format!("{} [{attr}]", entry.help)),
            );
        }
    }
    cmd
}

pub fn names<T>(commands: Vec<(&'static str, T)>) -> Vec<&'static str> {
    commands.into_iter().map(|p| p.0).collect()
}
// Codex 的斜杠命令要求静态名称，重复重载时复用相同的字符串。
fn intern(text: &str) -> &'static str {
    static STRINGS: OnceLock<Mutex<std::collections::BTreeSet<&'static str>>> = OnceLock::new();
    let mut strings = STRINGS.get_or_init(Default::default).lock().unwrap();
    if let Some(s) = strings.get(text) {
        return *s;
    }
    let s: &'static str = Box::leak(text.to_owned().into_boxed_str());
    strings.insert(s);
    s
}

pub async fn begin_turn() -> Option<cm_cli::runtime::runtime::Conversation> {
    let host = HOST.get()?;
    let lease = host.hub.begin_turn().await;
    match Catalog::build(&host.hub.extensions(), host.builtin.clone()) {
        Ok(catalog) => *host.catalog.write().unwrap() = Arc::new(catalog),
        Err(e) => eprintln!("CM: {e}"),
    }
    Some(lease)
}

fn slash(name: &str) -> Option<(&'static str, Entry)> {
    let catalog = HOST.get()?.catalog.read().unwrap();
    let (key, entry) = catalog.0.get_key_value(&format!("/{name}"))?;
    Some((intern(&key[1..]), entry.clone()))
}
pub fn alias_target(name: &str) -> Option<&'static str> {
    let (_, entry) = slash(name)?;
    entry.builtin.then(|| intern(&entry.target[1..]))
}

pub fn help(name: &str) -> &'static str {
    if name == "cm" {
        return "Manage settings with /cm config or reload development mods with /cm reload";
    }
    slash(name)
        .map(|(_, entry)| intern(&entry.help))
        .filter(|s| !s.is_empty())
        .unwrap_or("CM command")
}

pub fn lookup(name: &str, allowed: impl FnOnce(&str) -> bool) -> Option<&'static str> {
    if name == "cm" && HOST.get().is_some() {
        return Some("cm");
    }
    let (key, entry) = slash(name)?;
    (!entry.builtin || entry.target[1..] != *key && allowed(&entry.target[1..])).then_some(key)
}
pub fn popup<T>(
    mut items: Vec<T>,
    name: impl Fn(&T) -> &str,
    make: impl Fn(&'static str) -> T,
) -> Vec<T> {
    let Some(host) = HOST.get() else { return items };
    let catalog = host.catalog.read().unwrap().clone();
    let additions: Vec<_> = catalog
        .0
        .iter()
        .filter_map(|(key, e)| {
            let key = key.strip_prefix('/')?;
            if e.hidden.is_some() {
                return None;
            }
            lookup(key, |n| items.iter().any(|i| name(i) == n)).map(&make)
        })
        .collect();
    let ext = host.hub.extensions();
    items.retain(|i| {
        !slash(name(i)).is_some_and(|(_, e)| {
            ext.disabled.contains_key(&format!("commands.{}", e.target)) || e.renamed
        })
    });
    items.push(make("cm"));
    items.extend(additions);
    items
}

pub fn description(name: &str, default: &str) -> String {
    let Some((_, entry)) = slash(name) else {
        return default.into();
    };
    let mut attr = entry
        .attribution
        .iter()
        .filter(|s| !s.starts_with("command.replace "))
        .cloned()
        .collect::<Vec<_>>();
    if let Some(b) = hub_ref()
        .extensions()
        .at("command.replace", &entry.target)
        .next()
    {
        attr.push(format!("command.replace by {}", b.owner));
    }
    if attr.is_empty() {
        return default.into();
    }
    format!(
        "{} [{}]",
        if entry.help.is_empty() {
            default
        } else {
            &entry.help
        },
        attr.join(", ")
    )
}

pub struct Reply<W>(pub(crate) Box<dyn FnOnce(&mut W) + Send>);
impl<W> std::fmt::Debug for Reply<W> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CM command reply")
    }
}
pub fn deliver<W>(reply: Reply<W>, widget: &mut W) {
    (reply.0)(widget)
}
pub enum Ui<W> {
    Text(String),
    Input(String),
    Notice(String),
    Confirm(String, Arc<Mutex<Option<Reply<W>>>>),
}

type Render<W> = fn(&mut W, Ui<W>);
fn render<W: 'static>(w: &mut W, ui: Render<W>, mut outcome: Outcome, done: Reply<W>) {
    let questions: Vec<_> = outcome
        .outputs
        .iter_mut()
        .filter_map(|(owner, o)| o.confirm.take().map(|q| format!("[{owner}] {q}")))
        .collect();
    if !questions.is_empty() {
        let resume = Reply(Box::new(move |widget: &mut W| {
            render(widget, ui, outcome, done)
        }));
        ui(
            w,
            Ui::Confirm(questions.join("\n"), Arc::new(Mutex::new(Some(resume)))),
        );
        return;
    }
    for (owner, item) in outcome.outputs {
        if let Some(text) = item.text {
            ui(w, Ui::Text(text))
        }
        if let Some(input) = item.input {
            ui(w, Ui::Input(input))
        }
        if let Some(note) = item.notice {
            ui(w, Ui::Notice(format!("[{owner}] {note}")))
        }
    }
    if !outcome.cancelled {
        deliver(done, w)
    }
}

/// 拦截和结果处理都在工作线程上运行，实际界面与内置命令只在事件线程执行。
pub fn dispatch<W: 'static>(
    widget: &mut W,
    name: &'static str,
    args: String,
    send: impl Fn(Reply<W>) + Clone + Send + 'static,
    ui: Render<W>,
    builtin: impl FnOnce(&mut W, &str) + Send + 'static,
) {
    if name == "cm"
        && let Some(h) = hub()
    {
        let args = args.trim();
        if let Some(rest) = args
            .strip_prefix("config")
            .filter(|s| s.is_empty() || s.starts_with(char::is_whitespace))
        {
            let home = HOST.get().expect("CM host is running").home.clone();
            let rest = rest.to_owned();
            tokio::task::spawn_blocking(move || {
                let panel = cm_cli::config_panel(&home, &rest);
                send(Reply(Box::new(move |widget| match panel {
                    Ok(text) => ui(widget, Ui::Text(text)),
                    Err(e) => ui(widget, Ui::Notice(e.to_string())),
                })));
            });
            return;
        }
        let note = if args == "reload" {
            h.request_reload();
            "Development mods will reload before the next turn."
        } else {
            "Usage: /cm config [id] [field=value] or /cm reload"
        };
        ui(widget, Ui::Notice(note.into()));
        return;
    }
    let Some((_, entry)) = slash(name).filter(|(_, entry)| {
        !entry.attribution.is_empty()
            || entry.hidden.is_some()
            || hub_ref()
                .extensions()
                .bindings
                .iter()
                .any(|b| b.point == "command.replace" && b.resource() == entry.target)
            || !enabled(&format!("commands.{}", entry.target))
    }) else {
        builtin(widget, name);
        return;
    };
    tokio::spawn(async move {
        let out = match hub_ref().refresh().await {
            Ok(()) => hub_ref().command(&entry, &args, false).await,
            Err(e) => Err(e),
        };
        let tx = send.clone();
        let target = intern(&entry.target);
        let after = move |_: &mut W| {
            if hub_ref()
                .extensions()
                .at("command.after", &entry.target)
                .next()
                .is_none()
            {
                return;
            }
            tokio::spawn(async move {
                let result = hub_ref().command(&entry, &args, true).await;
                tx(Reply(Box::new(move |w| match result {
                    Ok(out) => render(w, ui, out, Reply(Box::new(|_| {}))),
                    Err(error) => ui(w, Ui::Notice(error)),
                })));
            });
        };
        send(Reply(Box::new(move |w| match out {
            Ok(out) => {
                let run = out.builtin;
                render(
                    w,
                    ui,
                    out,
                    Reply(Box::new(move |w| {
                        if run {
                            builtin(w, &target[1..])
                        }
                        after(w)
                    })),
                )
            }
            Err(error) => ui(w, Ui::Notice(error)),
        })));
    });
}
