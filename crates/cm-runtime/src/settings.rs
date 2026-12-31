// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 普通值与密钥分开原子更新。公共投影不读取钥匙串，原生初始化才解析密钥。
use crate::{
    LoadError,
    fs::{self, Directory, Pin, StagedFile, keyring},
    loader, profile,
    store::Store,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub(crate) type Fields = BTreeMap<String, Field>;

pub(crate) const MAX_TEXT: usize = 2048;

pub(crate) fn valid_text(text: &str) -> bool {
    text.len() <= MAX_TEXT && !text.chars().any(char::is_control)
}

#[derive(Clone, Debug, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct Field {
    #[serde(rename = "type")]
    kind: Kind,
    description: String,
    default: Option<Value>,
    #[serde(default)]
    secret: bool,
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
enum Kind {
    String,
    Integer,
    Boolean,
    Number,
}

impl Field {
    fn accepts(&self, v: &Value) -> bool {
        match self.kind {
            Kind::String => v.as_str().is_some_and(valid_text),
            Kind::Integer => v.is_i64(),
            Kind::Boolean => v.is_boolean(),
            Kind::Number => v.is_number(),
        }
    }
    fn parse(&self, id: &str, key: &str, raw: &str) -> Result<Value, LoadError> {
        let value = match self.kind {
            Kind::String => Value::String(raw.into()),
            _ => serde_json::from_str(raw).unwrap_or(Value::Null),
        };
        if !self.accepts(&value) {
            return Err(error(
                id,
                &format!(
                    "{key}: expected {}",
                    serde_json::to_value(self.kind).unwrap().as_str().unwrap()
                ),
            ));
        }
        Ok(value)
    }
}

pub(crate) fn validate(fields: &Fields) -> Result<(), String> {
    if fields.len() > 64 {
        return Err("settings: maximum 64 fields".into());
    }
    for (name, f) in fields {
        if !crate::state::component(name)
            || name.contains('.')
            || f.description.trim().is_empty()
            || f.description.len() > 512
            || f.description.chars().any(char::is_control)
            || f.default.as_ref().is_some_and(|v| !f.accepts(v))
            || (f.secret
                && (!matches!(f.kind, Kind::String) || f.default.as_ref().is_some_and(|v| v != "")))
        {
            return Err(format!("settings.{name}: invalid declaration or default"));
        }
    }
    Ok(())
}

fn error(id: &str, why: &str) -> LoadError {
    LoadError::input("setting", id, why)
}

#[derive(Default)]
pub(crate) struct Inputs {
    pins: Vec<Pin>,
    missing: Vec<PathBuf>,
    pub(crate) locations: BTreeMap<String, BTreeMap<String, &'static str>>,
    #[cfg(feature = "shared-host")]
    pub(crate) slots: BTreeMap<String, BTreeMap<String, String>>,
}

impl Inputs {
    pub(crate) fn revalidate(&self) -> Result<(), LoadError> {
        for pin in &self.pins {
            pin.revalidate()
                .map_err(|_| error("", "settings file changed"))?;
        }
        if self.missing.iter().any(|p| p.try_exists().unwrap_or(true)) {
            return Err(error("", "settings appeared"));
        }
        Ok(())
    }

    fn read(
        &mut self,
        home: &Path,
        id: &str,
        folder: &str,
    ) -> Result<(toml::Table, Option<fs::Identity>), LoadError> {
        let invalid = || error(id, "unsafe or invalid settings file");
        let dir = home.join(folder);
        let name = format!("{id}.toml");
        let path = dir.join(&name);
        match std::fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.missing.push(path);
                return Ok((toml::Table::new(), None));
            }
            Err(_) => return Err(invalid()),
            Ok(_) => {}
        }
        let dir = Directory::open(&dir).map_err(|_| invalid())?;
        let file = fs::private_regular(&dir.file, name.as_ref()).map_err(|_| invalid())?;
        let (bytes, pin) = fs::read_input(&path, loader::MAX_MANIFEST).map_err(|_| invalid())?;
        let identity = pin.identity();
        if fs::identity(&file).map_err(|_| invalid())? != identity {
            return Err(invalid());
        }
        let data = toml::from_str(std::str::from_utf8(&bytes).map_err(|_| invalid())?)
            .map_err(|_| invalid())?;
        self.pins.push(pin);
        Ok((data, Some(identity)))
    }

    fn protected(&mut self, id: &str, _key: &str, slot: &str) -> Result<String, LoadError> {
        #[cfg(feature = "shared-host")]
        if keyring::VIA_PARENT {
            self.slots
                .entry(id.into())
                .or_default()
                .insert(_key.into(), slot.into());
            if crate::package::in_worker() {
                // 工作进程先核对完整字段清单，收齐值并核对代次后才能创建实例。
                return Ok(String::new());
            }
        }
        keyring::lookup(slot).ok_or_else(|| error(id, "system keyring unavailable"))
    }

    pub(crate) fn resolve(
        &mut self,
        home: &Path,
        id: &str,
        fields: &Fields,
        load: bool,
    ) -> Result<Value, LoadError> {
        let (plain, _) = self.read(home, id, "config")?;
        let (secrets, _) = self.read(home, id, "secrets")?;
        let mut values = json!({});
        for (key, field) in fields {
            let mut value = field.default.clone().unwrap_or(Value::Null);
            if field.secret {
                if plain.contains_key(key) {
                    return Err(error(id, "remove sensitive fields from ordinary settings"));
                }
                if let Some(entry) = secrets.get(key) {
                    let storage = if let Some(slot) = slot(entry) {
                        if load {
                            value = Value::String(self.protected(id, key, slot)?);
                        }
                        keyring::NAME
                    } else if let Some(text) = entry.get("private").and_then(toml::Value::as_str) {
                        if load {
                            value = Value::String(text.into());
                        }
                        "private file"
                    } else {
                        return Err(error(id, "invalid protected setting"));
                    };
                    self.locations
                        .entry(id.into())
                        .or_default()
                        .insert(key.clone(), storage);
                }
                if !load {
                    value = json!("<redacted>");
                }
            } else if let Some(v) = plain.get(key) {
                value = serde_json::to_value(v).map_err(|_| error(id, "invalid setting"))?;
            }
            if !value.is_null() && !field.accepts(&value) {
                return Err(error(id, &format!("{key}: invalid stored value")));
            }
            if !value.is_null() {
                values[key] = value;
            }
        }
        Ok(values)
    }
}

fn slot(v: &toml::Value) -> Option<&str> {
    v.get("keyring")?.as_str().filter(|k| loader::digest(k))
}

fn save(home: &Path, id: &str, key: &str, field: &Field, raw: &str) -> Result<(), LoadError> {
    let value = field.parse(id, key, raw)?;
    let folder = if field.secret { "secrets" } else { "config" };
    let invalid = || error(id, "could not save private settings");
    let dir = Directory::open(home)
        .and_then(|root| root.child(folder))
        .map_err(|_| invalid())?;
    let mut inputs = Inputs::default();
    let (mut table, previous) = inputs.read(home, id, folder)?;
    let old = table.get(key).and_then(slot).map(str::to_owned);
    let mut new = None;
    let saved = if field.secret {
        let mut bytes = [0; 32];
        loader::random_bytes(&mut bytes).map_err(|_| invalid())?;
        let target = loader::hash(&bytes);
        let mut entry = toml::Table::new();
        if raw.is_empty() {
            table.remove(key);
        } else if keyring::store(&target, raw) {
            entry.insert("keyring".into(), target.clone().into());
            new = Some(target);
        } else {
            entry.insert("private".into(), raw.into());
        }
        toml::Value::Table(entry)
    } else {
        toml::Value::try_from(value).map_err(|_| invalid())?
    };
    if !field.secret || !raw.is_empty() {
        table.insert(key.into(), saved);
    }
    let publish = || {
        let data = toml::to_string(&table).map_err(|_| invalid())?;
        if data.len() as u64 > loader::MAX_MANIFEST {
            return Err(error(id, "settings exceed 64 KiB"));
        }
        let name = profile::temporary("settings");
        let mut stage =
            StagedFile::write(&dir.file, &name, data.as_bytes()).map_err(|_| invalid())?;
        inputs.revalidate()?;
        dir.check().map_err(|_| invalid())?;
        if !stage
            .publish(&format!("{id}.toml"), previous)
            .map_err(|e| {
                if e.starts_with("committed:") {
                    profile::failure("committed: setting changed but durability is uncertain")
                } else {
                    invalid()
                }
            })?
        {
            return Err(invalid());
        }
        Ok(())
    };
    if let Err(e) = publish() {
        if e.code != "committed_durability"
            && let Some(slot) = new
        {
            keyring::clear(&slot);
        }
        return Err(e);
    }
    if let Some(old) = old {
        keyring::clear(&old);
    }
    dir.sync()
        .and_then(|()| dir.check())
        .map_err(|_| error(id, "settings published but directory sync failed"))
}

impl Store<'_> {
    /// 修改单个字段或返回只含可显示值的声明式设置。
    pub fn config(
        &self,
        id: Option<&str>,
        change: Option<(&str, &str)>,
        allow_secret: bool,
    ) -> Result<Value, LoadError> {
        let home = self.0.home;
        let transaction = if change.is_some() {
            if !profile::managed(home)? {
                return Err(error("", "install the mod before changing settings"));
            }
            Some(profile::Transaction::begin(
                home,
                crate::package::managed_identity()?,
            )?)
        } else {
            None
        };
        let snapshot = profile::snapshot_for(home, false)?;
        let mut panel = json!({});
        let mut inputs = Inputs::default();
        if let Some(snapshot) = &snapshot {
            for (owner, path, sha) in snapshot.packages() {
                if id.is_some_and(|wanted| wanted != owner) {
                    continue;
                }
                let candidate = snapshot.generation.verified[&owner].candidate(&path, &sha)?;
                if candidate.manifest.id != owner || candidate.unavailable.is_some() {
                    return Err(error(&owner, "installed package changed"));
                }
                let fields = &candidate.manifest.settings;
                if let Some((key, raw)) = change {
                    let field = fields
                        .get(key)
                        .ok_or_else(|| error(&owner, "unknown setting"))?;
                    if !field.secret && allow_secret {
                        return Err(error(&owner, "--stdin requires a protected setting"));
                    }
                    if field.secret && !allow_secret {
                        return Err(error(
                            &owner,
                            "set protected fields using cm mod config with --stdin",
                        ));
                    }
                    if id.is_none() {
                        return Err(error(&owner, "specify a mod to change settings"));
                    }
                    transaction.as_ref().expect("writer").revalidate()?;
                    save(home, &owner, key, field, raw)?;
                }
                if fields.is_empty() && id.is_none() {
                    continue;
                }
                let values = inputs.resolve(home, &owner, fields, false)?;
                panel[&owner] = json!({});
                for (name, f) in fields {
                    panel[&owner][name] = json!({"type":f.kind,"description":f.description,"secret":f.secret,"value":values[name],
                        "storage":inputs.locations.get(&owner).and_then(|s|s.get(name))});
                }
            }
            snapshot.revalidate()?;
        }
        inputs.revalidate()?;
        if let Some(id) = id
            && panel.get(id).is_none()
        {
            return Err(error(id, "mod not installed"));
        }
        Ok(panel)
    }
}
