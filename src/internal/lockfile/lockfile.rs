use crate::{
    Result, fsutil, input,
    manifest::nil_default,
    spec::{PackageSpec, dir_name},
};
use anyhow::ensure;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
/// Lock format written by this gdam. Format 1 belonged to the registry-based gdam.
pub const VERSION: u32 = 2;
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Lock {
    pub version: u32,
    #[serde(deserialize_with = "nil_default")]
    pub requirements: BTreeMap<String, String>,
    #[serde(deserialize_with = "nil_default")]
    pub addons: BTreeMap<String, Release>,
    /// Install paths of a format 1 lock, kept only so an upgrade can prune them.
    #[serde(skip)]
    pub legacy_paths: Vec<String>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Release {
    /// The GitHub repository, `owner/repo`.
    pub name: String,
    pub tag: String,
    pub github_release_id: i64,
    pub commit_sha: String,
    pub asset_id: i64,
    pub asset_name: String,
    /// `sha256:<hex>`: GitHub's digest, or the computed one for a `mutable` asset without a digest.
    pub asset_digest: String,
    pub published_at: String,
    pub editor_plugin: bool,
    /// The project accepted this addon as a non-immutable release.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub mutable: bool,
    #[serde(
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "nil_default"
    )]
    pub dependencies: BTreeMap<String, String>,
    pub installs: Vec<Install>,
}
impl Release {
    pub fn owner_repo(&self) -> Result<(String, String)> {
        let p = PackageSpec::parse(&self.name)?;
        Ok((p.owner, p.repo))
    }
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Install {
    pub path: String,
    pub required_by: Vec<String>,
}
pub fn key(name: &str, tag: &str) -> String {
    format!("{name}@{tag}")
}
pub fn valid_install_path(path: &str, name: &str) -> bool {
    let parts = path.split('/').collect::<Vec<_>>();
    parts.len() >= 2
        && parts.len().is_multiple_of(2)
        && parts[0] == "addons"
        && dir_name(name).is_ok_and(|d| parts.last() == Some(&d.as_str()))
        && parts.iter().enumerate().skip(1).all(|(i, p)| {
            if i % 2 == 1 {
                dir_name(p).is_ok_and(|n| n == *p) && p.starts_with('@') && !p.contains('\\')
            } else {
                *p == ".gdam"
            }
        })
}
const LEGACY: &str = "gdam.lock uses lock format 1 from the registry-based gdam; run `gdam install` (without --frozen-lockfile) to upgrade it";
impl Lock {
    pub fn new() -> Self {
        Self {
            version: VERSION,
            ..Self::default()
        }
    }
    pub fn is_current(&self) -> bool {
        self.version == VERSION
    }
    /// Read a lock of any format. A format 1 lock is returned empty apart from its
    /// install paths, with `version == 1`, so a non-frozen install can upgrade it.
    pub fn read(path: &Path) -> Result<Self> {
        let value: serde_json::Value = fsutil::read_json(path)?;
        match value.get("version").and_then(serde_json::Value::as_u64) {
            Some(1) => {
                let mut lock = Self {
                    version: 1,
                    ..Self::default()
                };
                for release in value
                    .get("addons")
                    .and_then(|a| a.as_object())
                    .into_iter()
                    .flat_map(|a| a.values())
                {
                    for install in release
                        .get("installs")
                        .and_then(|i| i.as_array())
                        .into_iter()
                        .flatten()
                    {
                        if let Some(p) = install.get("path").and_then(|p| p.as_str()) {
                            lock.legacy_paths.push(p.to_owned());
                        }
                    }
                }
                Ok(lock)
            }
            Some(n) if n == u64::from(VERSION) => {
                let lock: Self = serde_json::from_value(value)?;
                lock.validate()?;
                Ok(lock)
            }
            other => Err(anyhow::anyhow!(
                "gdam.lock: unsupported version {} (this gdam writes {VERSION})",
                other.map_or("missing".to_owned(), |n| n.to_string())
            )),
        }
    }
    /// Read a current lock; a format 1 lock is a user-facing error.
    pub fn load(path: &Path) -> Result<Self> {
        let lock = Self::read(path)?;
        if !lock.is_current() {
            return Err(input(LEGACY));
        }
        Ok(lock)
    }
    pub fn legacy_message() -> &'static str {
        LEGACY
    }
    pub fn validate(&self) -> Result<()> {
        let mut seen = BTreeSet::new();
        for (k, r) in &self.addons {
            let p = PackageSpec::parse(&r.name)?;
            ensure!(
                p.tag.is_empty() && p.name() == r.name,
                "gdam.lock: invalid addon name {:?}",
                r.name
            );
            ensure!(
                !r.name.is_empty() && !r.tag.is_empty() && key(&r.name, &r.tag) == *k,
                "gdam.lock: invalid release entry {k:?}"
            );
            ensure!(
                r.github_release_id > 0
                    && r.asset_id > 0
                    && !r.asset_digest.is_empty()
                    && !r.asset_name.is_empty()
                    && !r.commit_sha.is_empty(),
                "gdam.lock: entry {k:?} lacks a verified release identity"
            );
            ensure!(
                !r.installs.is_empty(),
                "gdam.lock: entry {k:?} is installed nowhere"
            );
            for i in &r.installs {
                ensure!(
                    valid_install_path(&i.path, &r.name) && seen.insert(i.path.to_lowercase()),
                    "gdam.lock: invalid or duplicate install path {:?}",
                    i.path
                );
            }
        }
        Ok(())
    }
    pub fn json_bytes(&self) -> Result<Vec<u8>> {
        let mut out = self.clone();
        out.version = VERSION;
        for r in out.addons.values_mut() {
            r.installs.sort_by(|a, b| a.path.cmp(&b.path));
            for i in &mut r.installs {
                i.required_by.sort();
            }
        }
        fsutil::json_bytes(&out)
    }
    pub fn save(&self, path: &Path) -> Result<()> {
        fsutil::atomic(path, &self.json_bytes()?, 0o644)
    }
    /// The lock still answers the manifest: same pins, and the same mutable opt-ins.
    pub fn matches(&self, pins: &BTreeMap<String, String>, mutables: &BTreeSet<String>) -> bool {
        self.is_current()
            && self.requirements == *pins
            && self
                .addons
                .values()
                .all(|r| r.mutable == mutables.contains(&r.name))
    }
    pub fn paths(&self) -> Vec<String> {
        let mut paths = self
            .addons
            .values()
            .flat_map(|r| r.installs.iter().map(|i| i.path.clone()))
            .chain(self.legacy_paths.iter().cloned())
            .collect::<Vec<_>>();
        paths.sort();
        paths
    }
}
