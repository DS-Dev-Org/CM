// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 会话级故障记录。已停用的实例既不能分派，也不能被下一次刷新重新注册。
mod breadcrumb;
mod sys;
use crate::plan::Extensions;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    sync::{Arc, RwLock},
};

thread_local! {static CALLBACK:RefCell<String>=const{RefCell::new(String::new())};}

#[derive(Clone)]
enum Disabled {
    Panic(String),
    Other(String),
}

impl Disabled {
    fn message(&self) -> &str {
        match self {
            Self::Panic(text) | Self::Other(text) => text,
        }
    }
}

#[derive(Default)]
pub(crate) struct Session {
    journal: std::sync::OnceLock<Result<breadcrumb::Journal, String>>,
    disabled: RwLock<BTreeMap<String, Disabled>>,
}
impl Session {
    pub fn prepare(
        &self,
        home: &std::path::Path,
        owners: &[String],
    ) -> Result<(), crate::LoadError> {
        let error = |e: String| crate::LoadError::input("crash_record", "", &e);
        self.journal
            .get_or_init(|| {
                breadcrumb::Journal::open(home, |dir, fault| {
                    if !fault.can_disable() {
                        eprintln!("CM: Unattributed worker crash. No mod automatically disabled.");
                        return Ok(());
                    }
                    let name = marker(&fault.owner);
                    #[cfg(feature = "mod-host-prototype")]
                    let stale = if crate::package::in_worker() {
                        read(home, &fault.owner)?
                            .filter(|(old, _)| !old.can_disable())
                            .map(|(_, identity)| identity)
                    } else {
                        None
                    };
                    #[cfg(not(feature = "mod-host-prototype"))]
                    let stale = None;
                    if stale.is_some()
                        || !dir
                            .path
                            .join(&name)
                            .try_exists()
                            .map_err(|e| e.to_string())?
                    {
                        let bytes = crate::profile::canonical(&fault);
                        let temp = crate::profile::temporary("crash");
                        let mut staged = crate::fs::StagedFile::write(&dir.file, &temp, &bytes)?;
                        if !staged.publish(&name, stale)? {
                            return Err("crash marker already present".into());
                        }
                        dir.sync()?;
                    }
                    Ok(())
                })
            })
            .as_ref()
            .map_err(|e| error(e.clone()))?;
        for id in owners {
            if self.disabled(id) {
                continue;
            }
            if let Some(message) = disabled_reason(home, id)? {
                self.record(id, Disabled::Other(message));
            }
        }
        Ok(())
    }
    pub fn clean(&self) {
        if let Some(Ok(journal)) = self.journal.get() {
            journal.clean()
        }
    }
    pub fn disabled(&self, id: &str) -> bool {
        self.disabled.read().unwrap().contains_key(id)
    }
    #[cfg(feature = "mod-host-prototype")]
    pub(crate) fn block_startup(&self, id: &str, cause: &str) {
        self.record(id, Disabled::Other(format!("{id} disabled: {cause}")));
    }
    fn record(&self, id: &str, reason: Disabled) {
        let mut disabled = self.disabled.write().unwrap();
        disabled.entry(id.to_owned()).or_insert_with(|| {
            eprintln!("CM: {}", reason.message());
            reason
        });
    }
    pub(crate) fn panic_at(&self, id: &str, point: &str) {
        let text = format!("{id} disabled: panic in {point}");
        self.record(id, Disabled::Panic(text));
    }
    #[cfg(feature = "shared-host")]
    pub(crate) fn worker_rejected(
        &self,
        home: &std::path::Path,
        id: &str,
    ) -> Result<(), crate::LoadError> {
        if let Some(message) = disabled_reason(home, id)? {
            self.record(id, Disabled::Other(message));
        } else {
            self.block_startup(id, "worker registration failed");
        }
        Ok(())
    }
    #[cfg(feature = "shared-host")]
    pub(crate) fn retain_panics(&self, previous: &Self) {
        let old = previous.disabled.read().unwrap();
        let mut disabled = self.disabled.write().unwrap();
        for (id, reason) in old.iter() {
            if matches!(reason, Disabled::Panic(_)) {
                disabled.entry(id.clone()).or_insert_with(|| reason.clone());
            }
        }
    }
    pub fn status(&self) -> Vec<String> {
        self.disabled
            .read()
            .unwrap()
            .values()
            .map(|reason| reason.message().to_owned())
            .collect()
    }
    pub fn filter(&self, ext: &Arc<Extensions>) -> Arc<Extensions> {
        let disabled = self.disabled.read().unwrap();
        if disabled.is_empty() {
            return ext.clone();
        }
        let mut ext = (**ext).clone();
        ext.bindings.retain(|b| !disabled.contains_key(&b.owner));
        ext.disabled.retain(|_, owners| {
            owners.retain(|o| !disabled.contains_key(o));
            !owners.is_empty()
        });
        Arc::new(ext)
    }
}
pub(crate) struct Context {
    pub session: Arc<Session>,
    pub id: String,
    pub generation: String,
    pub range: (usize, usize),
}
impl Context {
    pub fn register(&mut self, address: usize) {
        self.range = sys::code_range(address).unwrap_or_default();
    }
    pub fn call<T>(&self, name: &str, body: impl FnOnce() -> T) -> T {
        let previous = CALLBACK.replace(name.to_owned());
        let journal = self
            .session
            .journal
            .get()
            .and_then(|r| r.as_ref().ok())
            .expect("prepared journal");
        let value = journal.call(&self.id, &self.generation, name, self.range, body);
        CALLBACK.replace(previous);
        value
    }
    pub fn panic(&self) {
        let name = CALLBACK.with_borrow(Clone::clone);
        self.session.panic_at(&self.id, &name);
    }
}

impl breadcrumb::Incident {
    fn can_disable(&self) -> bool {
        // 共享进程中回调的所属者未必是故障指令的所属者。旧记录也须复核。
        #[cfg(feature = "mod-host-prototype")]
        if crate::package::in_worker() {
            let (start, end) = self.code_range;
            return self.in_module
                && self.instruction != 0
                && (start..end).contains(&self.instruction);
        }
        true
    }
}

fn marker(id: &str) -> String {
    format!("disabled-{}.json", crate::loader::hash(id.as_bytes()))
}

fn read(
    home: &std::path::Path,
    id: &str,
) -> Result<Option<(breadcrumb::Incident, crate::fs::Identity)>, String> {
    if !crate::loader::identifier(id) {
        return Err("invalid mod ID".into());
    }
    let path = home.join("crash").join(marker(id));
    if !path.try_exists().map_err(|e| e.to_string())? {
        return Ok(None);
    }
    let dir = crate::fs::Directory::open(&home.join("crash"))?;
    let (bytes, pin) = crate::fs::read_input(&path, 4096)?;
    let incident: breadcrumb::Incident =
        serde_json::from_slice(&bytes).map_err(|_| "invalid crash marker")?;
    if incident.owner != id
        || !crate::loader::digest(&incident.generation)
        || incident.code == 0
        || incident.callback.chars().any(char::is_control)
        || crate::profile::canonical(&incident) != bytes
    {
        return Err("invalid crash marker binding".into());
    }
    dir.check()?;
    pin.revalidate()?;
    Ok(Some((incident, pin.identity())))
}

pub(crate) fn disabled_reason(
    home: &std::path::Path,
    id: &str,
) -> Result<Option<String>, crate::LoadError> {
    Ok(read(home, id)
        .map_err(|e| crate::LoadError::input("crash_record", id, &e))?
        .filter(|(incident, _)| incident.can_disable())
        .map(|(incident, _)| {
            format!(
                "{id} disabled after crash in {}. Run cm mod enable {id} to restore.",
                incident.callback
            )
        }))
}

pub(crate) fn enable(home: &std::path::Path, id: &str) -> Result<bool, crate::LoadError> {
    let error = |e: String| crate::LoadError::input("crash_record", id, &e);
    let Some((_, identity)) = read(home, id).map_err(error)? else {
        return Ok(false);
    };
    let dir = crate::fs::Directory::open(&home.join("crash")).map_err(error)?;
    dir.remove_entry(std::ffi::OsStr::new(&marker(id)), identity, false, false)
        .map_err(error)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disablement_is_durable_until_explicit_recovery() {
        let temp = cm_test_support::TempHome::new().unwrap();
        let root = temp.path().join("cm");
        crate::runtime::create_home(&root).unwrap();
        let dir = crate::fs::Directory::open(&root)
            .unwrap()
            .child("crash")
            .unwrap();
        let incident = breadcrumb::Incident {
            owner: "test".into(),
            callback: "tool.wrap".into(),
            generation: "1".repeat(64),
            instruction: 17,
            address: 0,
            code: 1,
            in_module: true,
            code_range: (1, 32),
        };
        dir.create_file(&marker("test"), &crate::profile::canonical(&incident))
            .unwrap();
        for _ in 0..2 {
            let session = Session::default();
            session.prepare(&root, &["test".into()]).unwrap();
            assert!(session.disabled("test"));
            assert!(!session.disabled("other"));
            assert!(session.status()[0].contains("cm mod enable test"));
        }
        assert!(enable(&root, "../bad").is_err());
        assert!(enable(&root, "test").unwrap());
        let session = Session::default();
        session.prepare(&root, &["test".into()]).unwrap();
        assert!(!session.disabled("test"));
    }
}
