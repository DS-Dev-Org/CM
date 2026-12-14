// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::Directory;
use super::sys::{
    Handle, Identity, Information, PrivateMetadata, information, open_at, open_directory,
    private_metadata, private_regular,
};

pub(crate) fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[derive(Clone)]
pub(crate) struct Pin<T = Content> {
    path: PathBuf,
    stamp: T,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct Content {
    sha256: String,
    limit: u64,
    information: Information,
}

impl Content {
    pub(crate) fn identity_record(&self) -> (u64, &str) {
        (self.information.size, &self.sha256)
    }
}

impl Pin {
    pub(crate) fn content(&self) -> Content {
        self.stamp.clone()
    }

    pub(crate) fn cached(path: PathBuf, stamp: &Content, limit: u64) -> Result<Self, String> {
        let (file, now) = open_bounded(&path, limit)?;
        if now != stamp.information {
            #[cfg(feature = "fault-injection")]
            super::fault::hashed(&path);
            let bytes = read_bounded(file, &now, limit)?;
            if hash(&bytes) != stamp.sha256 || now.size != stamp.information.size {
                return Err("SHA-256 mismatch".into());
            }
        }
        Ok(Self {
            path,
            stamp: Content {
                information: now,
                limit,
                sha256: stamp.sha256.clone(),
            },
        })
    }

    pub(crate) fn read_checked(&self) -> Result<Vec<u8>, String> {
        let (file, now) = open_bounded(&self.path, self.stamp.limit)?;
        if self.stamp.information != now {
            return Err("file changed before native load".into());
        }
        read_bounded(file, &now, self.stamp.limit)
    }

    pub(crate) fn modified(&self) -> (i64, i64) {
        self.stamp.information.modified
    }
    pub(crate) fn identity(&self) -> Identity {
        self.stamp.information.identity
    }

    pub(crate) fn size(&self) -> u64 {
        self.stamp.information.size
    }

    pub(crate) fn sha256(&self) -> &str {
        &self.stamp.sha256
    }

    pub(crate) fn revalidate(&self) -> Result<(), String> {
        let inspect = || {
            let (file, now) = open_bounded(&self.path, self.stamp.limit)?;
            if self.stamp.information == now {
                return Ok(());
            }
            if self.identity() != now.identity || self.size() != now.size {
                return Err("file identity or size changed".into());
            }
            let current = hash(&read_bounded(file, &now, self.stamp.limit)?);
            if self.sha256() != current {
                return Err(format!("input bytes changed to sha256={current}"));
            }
            Ok(())
        };
        inspect().map_err(|error: String| {
            format!(
                "locked input {} expected size={} sha256={}: {error}",
                self.path.display(),
                self.size(),
                self.sha256()
            )
        })
    }
}

pub(crate) struct MetadataStamp {
    metadata: PrivateMetadata,
    directory: bool,
}

impl Pin<MetadataStamp> {
    pub(crate) fn from_metadata(path: PathBuf, metadata: PrivateMetadata, directory: bool) -> Self {
        Self {
            path,
            stamp: MetadataStamp {
                metadata,
                directory,
            },
        }
    }

    pub(crate) fn revalidate_metadata(&self) -> Result<(), String> {
        let file = if self.stamp.directory {
            open_directory(&self.path)?
        } else {
            let parent = Directory::open(self.path.parent().ok_or("missing parent")?)?;
            let name = self.path.file_name().ok_or("missing file name")?;
            if self.stamp.metadata.links() > 1 {
                super::snapshot_file(&parent.file, name)?
            } else {
                private_regular(&parent.file, name)?
            }
        };
        if private_metadata(&file).map_err(|error| error.to_string())? != self.stamp.metadata {
            return Err("state input changed during operation".into());
        }
        Ok(())
    }
}

fn open_bounded(path: &Path, limit: u64) -> Result<(Handle, Information), String> {
    let parent = open_directory(path.parent().ok_or("missing input parent")?)?;
    let file = open_at(
        &parent,
        path.file_name().ok_or("missing input name")?,
        false,
    )?;
    let before = information(&file)?;
    if !before.regular || before.links != 1 || before.size > limit {
        return Err("expected a bounded regular file with one link".into());
    }
    Ok((file, before))
}

fn read_bounded(mut file: Handle, before: &Information, limit: u64) -> Result<Vec<u8>, String> {
    let bound = limit.checked_add(1).ok_or("invalid input bound")?;
    let mut bytes = Vec::new();
    (&mut file)
        .take(bound)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 != before.size || *before != information(&file)? {
        return Err("input changed while reading or exceeded its bound".into());
    }
    Ok(bytes)
}

pub(crate) fn read_input(path: &Path, limit: u64) -> Result<(Vec<u8>, Pin), String> {
    #[cfg(feature = "fault-injection")]
    super::fault::hashed(path);
    let (file, information) = open_bounded(path, limit)?;
    let bytes = read_bounded(file, &information, limit)?;
    let pin = Pin {
        path: path.into(),
        stamp: Content {
            sha256: hash(&bytes),
            limit,
            information,
        },
    };
    Ok((bytes, pin))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revalidation_compares_the_complete_file_identity() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("cm-input-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        let path = std::fs::canonicalize(path).unwrap();
        #[cfg(windows)]
        let path = PathBuf::from(path.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
        let file = path.join("value");
        std::fs::write(&file, b"same bytes").unwrap();
        let (_, pin) = read_input(&file, 10).unwrap();
        pin.revalidate().unwrap();
        let mut cached = pin.clone();
        cached.stamp.sha256 = "stored digest".into();
        cached.revalidate().unwrap();
        cached.stamp.information.modified.0 -= 1;
        assert!(cached.revalidate().is_err());
        let mut changed = pin.clone();
        changed.stamp.information.identity.0 ^= 1;
        assert!(changed.revalidate().is_err());
        #[cfg(not(windows))]
        {
            let mut changed = pin.clone();
            changed.stamp.information.identity.1 ^= 1;
            assert!(changed.revalidate().is_err());
        }
        #[cfg(windows)]
        for byte in 0..16 {
            let mut changed = pin.clone();
            changed.stamp.information.identity.1[byte] ^= 1;
            assert!(changed.revalidate().is_err());
        }
        std::fs::remove_dir_all(path).unwrap();
    }
}
