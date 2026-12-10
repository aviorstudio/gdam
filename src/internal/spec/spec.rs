use crate::Result;
use anyhow::{bail, ensure};
/// A GitHub repository, optionally with an exact release tag: `owner/repo[@tag]`.
/// The legacy `@owner/repo[@tag]` spelling is accepted everywhere and normalised.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageSpec {
    pub owner: String,
    pub repo: String,
    pub tag: String,
}
fn segment_ok(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}
impl PackageSpec {
    /// Canonical addon identity: the GitHub repository, `owner/repo`.
    pub fn name(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }
    pub fn parse(input: &str) -> Result<Self> {
        let s = input.trim();
        ensure!(!s.is_empty(), "empty spec");
        let rest = s.strip_prefix('@').unwrap_or(s);
        let parts = rest.split('@').collect::<Vec<_>>();
        ensure!(
            parts.len() <= 2,
            "invalid spec {s:?} (expected owner/repo[@tag])"
        );
        let bits = parts[0].split('/').collect::<Vec<_>>();
        if bits.len() != 2 || !segment_ok(bits[0]) || !segment_ok(bits[1]) {
            bail!("invalid repo {:?} (expected owner/repo)", parts[0]);
        }
        let tag = parts.get(1).copied().unwrap_or("");
        ensure!(
            parts.len() == 1 || !tag.is_empty(),
            "invalid spec {s:?} (tag is empty)"
        );
        Ok(Self {
            owner: bits[0].to_lowercase(),
            repo: bits[1].into(),
            tag: tag.into(),
        })
    }
}
/// Normalise an addon key (`owner/repo` or legacy `@owner/repo`) to `owner/repo`.
pub fn normalize_name(name: &str) -> Result<String> {
    let p = PackageSpec::parse(name)?;
    ensure!(
        p.tag.is_empty(),
        "invalid addon key {name:?}: tags belong in the tag field"
    );
    Ok(p.name())
}
/// The addon's install directory under `addons/`: `owner/repo` becomes `@owner_repo`.
pub fn dir_name(name: &str) -> Result<String> {
    let plain = name.trim();
    let plain = plain.strip_prefix('@').unwrap_or(plain);
    let body = plain.replace('/', "_");
    ensure!(
        body.as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
            && body
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
        "invalid addon dir name: {:?}",
        format!("@{body}")
    );
    let value = format!("@{body}");
    Ok(value)
}
/// The release asset names gdam accepts for an addon, in order of preference.
/// `@owner_repo.gdam.zip` is the flat archive (files at the archive root) that
/// publishers add beside the embedded-layout `@owner_repo.zip`.
pub fn asset_names(name: &str) -> Result<[String; 2]> {
    let dir = dir_name(name)?;
    Ok([format!("{dir}.gdam.zip"), format!("{dir}.zip")])
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn both_spellings_normalise_to_owner_repo_and_keep_the_install_path() {
        for s in ["Owner/Repo@v1", "@owner/Repo@v1"] {
            let p = PackageSpec::parse(s).unwrap();
            assert_eq!((p.name().as_str(), p.tag.as_str()), ("owner/Repo", "v1"));
        }
        assert_eq!(
            normalize_name("@aviorstudio/gd-audio").unwrap(),
            "aviorstudio/gd-audio"
        );
        assert_eq!(
            dir_name("aviorstudio/gd-audio").unwrap(),
            "@aviorstudio_gd-audio"
        );
        assert_eq!(
            dir_name("@aviorstudio/gd-audio").unwrap(),
            "@aviorstudio_gd-audio"
        );
        assert_eq!(
            asset_names("aviorstudio/gd-clerk").unwrap(),
            [
                "@aviorstudio_gd-clerk.gdam.zip",
                "@aviorstudio_gd-clerk.zip"
            ]
        );
        for bad in ["missing", "a/b/c", "a/../b", "a/b@", "@@a/b", "a/b@t@u"] {
            assert!(PackageSpec::parse(bad).is_err(), "{bad}");
        }
        assert!(normalize_name("a/b@v1").is_err());
    }
}
