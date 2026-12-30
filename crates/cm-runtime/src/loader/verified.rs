// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 只复用安装时校验的清单和依赖。执行前再从同一文件身份复制动态库和资源。
use super::*;
use crate::{LoadError, fs::Content};

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Verified {
    manifest: String,
    native: Vec<String>,
    files: BTreeMap<String, Content>,
    tree: BTreeSet<String>,
}

impl Verified {
    pub(crate) fn capture(candidate: &Candidate) -> Result<Self, LoadError> {
        let invalid = |why: &str| LoadError::input("package_input", &candidate.manifest.id, why);
        let native = candidate.verify().map_err(|e| invalid(&e))?.to_vec();
        let manifest = std::str::from_utf8(&candidate.files["mod.toml"])
            .map_err(|_| invalid("invalid manifest UTF-8"))?
            .to_owned();
        // stored_candidate 先钉住清单，再按路径顺序钉住所有文件（含清单）。
        let files = candidate
            .files
            .keys()
            .cloned()
            .zip(candidate.pins.iter().skip(1).map(InputPin::content))
            .collect();
        Ok(Self {
            manifest,
            native,
            files,
            tree: candidate
                .tree
                .clone()
                .ok_or_else(|| invalid("missing stored tree"))?,
        })
    }

    pub(crate) fn candidate(&self, path: &Path, expected: &str) -> Result<Candidate, LoadError> {
        let manifest = crate::manifest::parse(self.manifest.as_bytes())?;
        self.candidate_for(path, expected, manifest)
    }

    #[cfg(feature = "mod-host-prototype")]
    pub(crate) fn migration_manifest(
        &self,
        path: &Path,
        expected: &str,
        target: &str,
        pins: &mut Vec<InputPin>,
    ) -> Result<(Manifest, BTreeSet<String>), LoadError> {
        let manifest = crate::manifest::parse_for(self.manifest.as_bytes(), target)?;
        let candidate = self.candidate_for(path, expected, manifest)?;
        let tree = candidate
            .tree
            .ok_or_else(|| LoadError::input("input_drift", "", "stored files changed"))?;
        pins.extend(candidate.pins);
        Ok((candidate.manifest, tree))
    }

    fn candidate_for(
        &self,
        path: &Path,
        expected: &str,
        manifest: Manifest,
    ) -> Result<Candidate, LoadError> {
        let invalid = |why: &str| LoadError::input("input_drift", &manifest.id, why);
        let identities: BTreeMap<_, _> = self
            .files
            .iter()
            .map(|(name, stamp)| (name.as_str(), stamp.identity_record()))
            .collect();
        let manifest_sha256 = hash(self.manifest.as_bytes());
        if self.files.len() > MAX_ENTRIES
            || identities.get("mod.toml")
                != Some(&(self.manifest.len() as u64, manifest_sha256.as_str()))
            || hash(&serde_json::to_vec(&identities).expect("content identities serialize"))
                != expected
            || self
                .tree
                .iter()
                .filter(|p| !p.ends_with('/'))
                .ne(self.files.keys())
        {
            return Err(invalid("invalid generation verification record"));
        }
        let mut pins = Vec::new();
        let mut unavailable = None;
        if directory_entries(path).as_ref() != Ok(&self.tree) {
            unavailable = Some("stored file inventory changed".into());
        } else {
            for (name, stamp) in &self.files {
                let file = payload_path(path, name).map_err(|e| invalid(&e))?;
                match InputPin::cached(file, stamp, attachment_limit(&manifest, name)) {
                    Ok(pin) => pins.push(pin),
                    Err(e) => {
                        unavailable = Some(format!("{name}: {e}"));
                        break;
                    }
                }
            }
        }
        let tree = unavailable.is_none().then(|| self.tree.clone());
        Ok(Candidate {
            path: path.into(),
            manifest,
            manifest_sha256,
            content_sha256: expected.into(),
            native: std::sync::OnceLock::from(Ok(self.native.clone())),
            pins,
            tree,
            files: BTreeMap::new(),
            unavailable,
        })
    }
}

impl Candidate {
    pub(crate) fn materialize(&mut self) -> Result<(), String> {
        if let Some(reason) = &self.unavailable {
            return Err(reason.clone());
        }
        if self.files.is_empty() {
            let tree = self.tree.as_ref().ok_or("missing cached inventory")?;
            for (name, pin) in tree.iter().filter(|p| !p.ends_with('/')).zip(&self.pins) {
                if name != "mod.toml" {
                    self.files.insert(name.clone(), pin.read_checked()?);
                }
            }
        }
        Ok(())
    }
}
