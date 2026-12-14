// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use super::*;
use std::sync::Arc;

type Peers = BTreeMap<String, Vec<PathBuf>>;

#[derive(Default)]
pub(super) struct Files {
    // 只有正在复制已验证快照、或正在读取快照时才设置。活动树永远要求单链接。
    pub(super) reading: bool,
    pub(super) matches: Arc<Peers>,
}

pub(super) fn read(store: &Store, id: &str) -> Result<Checkpoint> {
    if !loader::digest(id) {
        return Err(failure("state_checkpoint", "invalid checkpoint name"));
    }
    let dir = open_child(&store.checkpoints, id)?;
    let (bytes, pin) = read_marker(&dir, "checkpoint.json", MAX_CHECKPOINT)?;
    let cp: Checkpoint = serde_json::from_slice(&bytes)
        .map_err(|_| failure("state_checkpoint", "bad checkpoint manifest"))?;
    if cp.schema_version != 1
        || cp.domain != "cm.state-checkpoint.v1"
        || cp.home_id != store.home_id
        || loader::hash(&bytes) != id
        || profile::canonical(&cp) != bytes
        || cp.entries.len() > MAX_TOTAL_ENTRIES
        || !loader::digest(&cp.generation)
        || cp
            .owners
            .iter()
            .any(|(id, o)| !component(id) || !o.validate())
    {
        return Err(failure("state_checkpoint", "invalid checkpoint binding"));
    }
    pin.revalidate_metadata()
        .map_err(|e| failure("input_drift", &e))?;
    Ok(cp)
}

pub(super) fn peers(
    store: &Store,
    expected: &BTreeMap<String, Record>,
    except: Option<&str>,
) -> Result<Arc<Peers>> {
    let mut map = Peers::new();
    for name in names(&store.checkpoints)? {
        if !loader::digest(&name) || Some(name.as_str()) == except {
            continue;
        }
        let Ok(cp) = read(store, &name) else { continue };
        let parent = store.checkpoints.path.join(name).join("data");
        for (path, record) in cp.entries {
            if !record.directory && expected.get(&path) == Some(&record) {
                map.entry(path).or_default().push(parent.clone());
            }
        }
    }
    Ok(Arc::new(map))
}

impl Files {
    fn candidates<'a>(
        &'a self,
        relative: &'a str,
    ) -> impl Iterator<Item = (Directory, crate::fs::Identity)> + 'a {
        self.matches
            .get(relative)
            .into_iter()
            .flatten()
            .filter_map(move |root| {
                let mut dir = Directory::open(root).ok()?;
                let (parent, name) = relative.rsplit_once('/')?;
                for part in parent.split('/') {
                    if part.is_empty() || matches!(part, "." | "..") {
                        return None;
                    }
                    dir = open_child(&dir, part).ok()?;
                }
                let file = crate::fs::snapshot_file(&dir.file, OsStr::new(name)).ok()?;
                Some((dir, crate::fs::identity(&file).ok()?))
            })
    }

    pub(super) fn open(&self, src: &Directory, name: &str, relative: &str) -> Result<File> {
        if !self.reading {
            return regular(src, name);
        }
        src.check().map_err(|e| failure("input_drift", &e))?;
        let file = crate::fs::snapshot_file(&src.file, OsStr::new(name))
            .map_err(|e| failure("state_ownership", &e))?;
        let metadata = file_metadata(&file)?;
        if metadata.links() > 1 {
            let own = (metadata.dev(), metadata.ino());
            let aliases = self
                .candidates(relative)
                .filter(|(_, id)| *id == own)
                .count() as u64;
            if aliases + 1 != metadata.links() {
                return Err(failure(
                    "state_ownership",
                    "unaccounted checkpoint hard link",
                ));
            }
        }
        Ok(file)
    }

    pub(super) fn output(
        &self,
        src: &File,
        target: &Directory,
        name: &str,
        relative: &str,
        size: u64,
    ) -> Result<Option<File>> {
        let create = || {
            target
                .create_output(name)
                .map_err(|e| failure("state_ownership", &e))
        };
        let dst = create()?;
        fault(3)?;
        #[cfg(test)]
        let try_clone = FAULT.get() != 4;
        #[cfg(not(test))]
        let try_clone = true;
        if try_clone && crate::fs::reflink(src, &dst, size) {
            crate::fs::copy_metadata(&dst, src).map_err(|e| profile::failure(&e))?;
            return Ok(None);
        }
        // 恢复时绝不能把活动文件链接回 checkpoint。
        if !self.reading
            && let Some((other, id)) = self.candidates(relative).next()
        {
            let original = crate::fs::identity(&dst).map_err(|e| profile::failure(&e))?;
            drop(dst);
            target
                .remove_entry(OsStr::new(name), original, false, false)
                .map_err(|e| profile::failure(&e))?;
            if crate::fs::link_snapshot(&other, target, name, id)
                .map_err(|e| profile::failure(&e))?
            {
                return Ok(None);
            }
            return create().map(Some);
        }
        dst.set_len(0).map_err(io)?;
        Ok(Some(dst))
    }
}

pub(super) fn capture(
    root: &Directory,
    owners: &BTreeMap<String, Owner>,
    matches: Arc<Peers>,
) -> Result<Capture> {
    capture_with(
        root,
        owners,
        Files {
            reading: true,
            matches,
        },
    )
}

/// 删除快照时只删除目录项，不改动其他快照引用的文件内容或权限。
pub(super) fn discard(parent: &Directory, name: &str, expected: crate::fs::Identity) -> Result<()> {
    let dir = open_child(parent, name)?;
    if crate::fs::identity(&dir.file).map_err(|e| profile::failure(&e))? != expected {
        return Err(failure("input_drift", "checkpoint directory changed"));
    }
    for entry in names(&dir)? {
        let key = OsStr::new(&entry);
        if let Ok(child) = open_child(&dir, &entry) {
            let id = crate::fs::identity(&child.file).map_err(|e| profile::failure(&e))?;
            drop(child);
            discard(&dir, &entry, id)?;
        } else {
            let file =
                crate::fs::snapshot_file(&dir.file, key).map_err(|e| profile::failure(&e))?;
            let id = crate::fs::identity(&file).map_err(|e| profile::failure(&e))?;
            drop(file);
            dir.remove_entry(key, id, false, true)
                .map_err(|e| profile::failure(&e))?;
        }
    }
    drop(dir);
    parent
        .remove_entry(OsStr::new(name), expected, true, false)
        .map_err(|e| profile::failure(&e))
}
