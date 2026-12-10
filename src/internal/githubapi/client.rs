use crate::{Result, lockfile::Release, network::Network, spec};
use anyhow::{bail, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};
pub const MAX_DOWNLOAD: u64 = 128 << 20;
const LIST_PAGES: usize = 5;
pub fn digest_hex(value: &str) -> Result<String> {
    let (kind, hex) = value
        .trim()
        .split_once(':')
        .ok_or_else(|| anyhow::anyhow!("unsupported release asset digest (expected sha256)"))?;
    ensure!(
        kind.eq_ignore_ascii_case("sha256")
            && hex.len() == 64
            && hex.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid sha256 release asset digest"
    );
    Ok(hex.to_ascii_lowercase())
}
/// Stream `input` to `destination`, returning the sha256 hex of what was written.
/// With `want` set, nothing is published unless the bytes match it.
fn copy_verified(
    mut input: impl Read,
    destination: &Path,
    want: Option<&str>,
    length: Option<u64>,
) -> Result<String> {
    let mut out = tempfile::NamedTempFile::new_in(destination.parent().unwrap_or(Path::new(".")))?;
    let mut hash = Sha256::new();
    let mut total = 0_u64;
    let mut buffer = [0; 65536];
    loop {
        let n = input.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        ensure!(
            total <= MAX_DOWNLOAD,
            "release asset exceeds {MAX_DOWNLOAD}-byte download limit"
        );
        out.write_all(&buffer[..n])?;
        hash.update(&buffer[..n]);
    }
    ensure!(
        length.is_none_or(|n| n == total),
        "release asset truncated: received {total} bytes"
    );
    let got = format!("{:x}", hash.finalize());
    if let Some(want) = want {
        ensure!(
            got == want,
            "release asset digest mismatch: expected sha256:{want}"
        );
    }
    out.as_file().sync_all()?;
    out.persist(destination)?;
    Ok(got)
}
fn cache_path(cache: &Path, hex: &str) -> Result<PathBuf> {
    ensure!(
        !cache.as_os_str().is_empty(),
        "offline install requires an archive cache"
    );
    Ok(cache.join(format!("{hex}.zip")))
}
pub fn copy_cached(cache: &Path, destination: &Path, digest: &str) -> Result<()> {
    let hex = digest_hex(digest)?;
    let path = cache_path(cache, &hex)?;
    let m = fs::symlink_metadata(&path)?;
    ensure!(
        m.is_file() && m.len() <= MAX_DOWNLOAD,
        "verified archive unavailable in cache"
    );
    copy_verified(fs::File::open(path)?, destination, Some(&hex), None).map(drop)
}
pub fn timestamp(s: &str) -> Result<chrono::DateTime<chrono::FixedOffset>> {
    let time = chrono::DateTime::parse_from_rfc3339(s)?;
    ensure!(
        time.timestamp() != -62135596800 || time.timestamp_subsec_nanos() != 0,
        "release publication time must not be zero"
    );
    Ok(time)
}
/// Why a GitHub release cannot be used for an addon.
enum Reject {
    /// Not a usable addon release (draft, prerelease, no addon asset, ...).
    Unusable(String),
    /// Usable only if the project opts in with `mutable = true`.
    Mutable(String),
}
fn mutable_hint() -> &'static str {
    "Enable immutable releases in the repository settings and publish a new tag, or set `mutable = true` for this addon."
}
/// Build the release identity from one GitHub release object, applying the
/// asset-selection and immutability rules.
fn candidate(
    v: &Value,
    name: &str,
    mutable: bool,
    exact: bool,
) -> std::result::Result<Release, Reject> {
    let tag = v["tag_name"].as_str().unwrap_or("");
    let label = format!("{name}@{tag}");
    let unusable = |why: &str| Reject::Unusable(format!("{label} {why}"));
    if v["draft"].as_bool() != Some(false) {
        return Err(unusable("is a draft release"));
    }
    if !exact && v["prerelease"].as_bool() != Some(false) {
        return Err(unusable("is a prerelease"));
    }
    let release_id = v["id"].as_i64().unwrap_or(0);
    let published = v["published_at"].as_str().unwrap_or("");
    if release_id <= 0 || tag.is_empty() || timestamp(published).is_err() {
        return Err(unusable("is not a published release"));
    }
    let names = spec::asset_names(name).map_err(|e| Reject::Unusable(e.to_string()))?;
    let assets = v["assets"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let mut chosen = None;
    for wanted in &names {
        let matching = assets
            .iter()
            .filter(|a| {
                a["name"]
                    .as_str()
                    .is_some_and(|n| n.eq_ignore_ascii_case(wanted))
            })
            .collect::<Vec<_>>();
        if matching.len() > 1 {
            return Err(unusable(&format!("has several assets named {wanted}")));
        }
        if let Some(a) = matching.first() {
            chosen = Some(*a);
            break;
        }
    }
    let Some(asset) = chosen else {
        return Err(unusable(&format!(
            "has no {} or {} asset",
            names[0], names[1]
        )));
    };
    let asset_id = asset["id"].as_i64().unwrap_or(0);
    if asset_id <= 0 || asset["state"].as_str() != Some("uploaded") {
        return Err(unusable("has an asset that is not uploaded"));
    }
    if !mutable && v["immutable"].as_bool() != Some(true) {
        return Err(Reject::Mutable(format!(
            "{label} is not an immutable GitHub release. {}",
            mutable_hint()
        )));
    }
    let digest = match asset["digest"].as_str().filter(|s| !s.trim().is_empty()) {
        Some(d) => match digest_hex(d) {
            Ok(hex) => format!("sha256:{hex}"),
            Err(e) => return Err(unusable(&format!("has an unusable asset digest: {e}"))),
        },
        None if mutable => String::new(),
        None => {
            return Err(Reject::Mutable(format!(
                "{label}: GitHub published no digest for asset {}; set `mutable = true` for this addon to pin the downloaded bytes on first use.",
                asset["name"].as_str().unwrap_or("")
            )));
        }
    };
    Ok(Release {
        name: name.into(),
        tag: tag.into(),
        github_release_id: release_id,
        asset_id,
        asset_name: asset["name"].as_str().unwrap_or("").into(),
        asset_digest: digest,
        published_at: published.into(),
        mutable,
        ..Release::default()
    })
}
impl Network {
    /// Select the GitHub release for `name` (`owner/repo`): the exact `tag`, or the newest
    /// published, non-prerelease release that carries the addon's asset and satisfies the
    /// immutability rule. The identity has no dependencies yet (they come from the archive);
    /// `asset_digest` is empty for a `mutable` asset GitHub gave no digest for.
    pub fn select_release(&self, name: &str, tag: &str, mutable: bool) -> Result<Release> {
        let p = spec::PackageSpec::parse(name)?;
        let name = p.name();
        let mut r = if !tag.trim().is_empty() {
            let v =
                self.github_json(&["repos", &p.owner, &p.repo, "releases", "tags", tag.trim()])?;
            ensure!(
                v["tag_name"].as_str() == Some(tag.trim()),
                "GitHub returned a different release for {name}@{}",
                tag.trim()
            );
            match candidate(&v, &name, mutable, true) {
                Ok(r) => r,
                Err(Reject::Unusable(m) | Reject::Mutable(m)) => bail!("{m}"),
            }
        } else {
            self.latest_release(&p, &name, mutable)?
        };
        let commit = self.github_json(&["repos", &p.owner, &p.repo, "commits", &r.tag])?;
        let sha = commit["sha"].as_str().unwrap_or("");
        ensure!(
            [40, 64].contains(&sha.len()) && sha.bytes().all(|b| b.is_ascii_hexdigit()),
            "tag {} does not resolve to a commit",
            r.tag
        );
        r.commit_sha = sha.to_ascii_lowercase();
        Ok(r)
    }
    fn latest_release(&self, p: &spec::PackageSpec, name: &str, mutable: bool) -> Result<Release> {
        let mut refused = Vec::new();
        let mut seen = 0;
        for page in 1..=LIST_PAGES {
            let list = self.github_json_query(
                &["repos", &p.owner, &p.repo, "releases"],
                &[("per_page", "100"), ("page", &page.to_string())],
            )?;
            let list = list
                .as_array()
                .ok_or_else(|| anyhow::anyhow!("GitHub release list is not an array"))?;
            seen += list.len();
            let mut best: Option<(chrono::DateTime<chrono::FixedOffset>, i64, Release)> = None;
            for v in list {
                match candidate(v, name, mutable, false) {
                    Ok(r) => {
                        let key = (timestamp(&r.published_at)?, r.github_release_id);
                        if best.as_ref().is_none_or(|b| (b.0, b.1) < key) {
                            best = Some((key.0, key.1, r));
                        }
                    }
                    Err(Reject::Mutable(m)) => refused.push(m),
                    Err(Reject::Unusable(_)) => {}
                }
            }
            if let Some((_, _, r)) = best {
                return Ok(r);
            }
            if list.len() < 100 {
                break;
            }
        }
        if let Some(first) = refused.first() {
            bail!(
                "no release of {name} can be installed; {} release(s) with the addon asset were refused. First: {first}",
                refused.len()
            );
        }
        bail!("no published release of {name} carries its addon asset (checked {seen} releases)")
    }
    fn store_cache(&self, cache: &Path, archive: &Path, hex: &str) -> Result<()> {
        if cache.as_os_str().is_empty() {
            return Ok(());
        }
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(cache)?;
        ensure!(
            fs::symlink_metadata(cache)?.is_dir(),
            "archive cache must be a real directory"
        );
        copy_verified(
            fs::File::open(archive)?,
            &cache_path(cache, hex)?,
            Some(hex),
            None,
        )
        .map(drop)
    }
    /// Download the release asset by its immutable asset id. With a digest on `r` the bytes
    /// must match it; without one (a `mutable` asset) the computed digest is returned for the
    /// caller to pin. The verified archive is added to `cache`.
    pub fn fetch_asset(&self, r: &Release, destination: &Path, cache: &Path) -> Result<String> {
        let (owner, repo) = r.owner_repo()?;
        let want = if r.asset_digest.is_empty() {
            None
        } else {
            Some(digest_hex(&r.asset_digest)?)
        };
        let response = self.github_download(&[
            "repos",
            &owner,
            &repo,
            "releases",
            "assets",
            &r.asset_id.to_string(),
        ])?;
        let length = response.content_length();
        ensure!(
            length.is_none_or(|n| n <= MAX_DOWNLOAD),
            "release asset exceeds {MAX_DOWNLOAD}-byte download limit"
        );
        let hex = copy_verified(response, destination, want.as_deref(), length)?;
        self.store_cache(cache, destination, &hex)?;
        Ok(format!("sha256:{hex}"))
    }
    /// Fetch a locked release: from the cache when it holds the pinned digest (no network),
    /// otherwise from GitHub. `offline` never touches the network.
    pub fn download(
        &self,
        r: &Release,
        destination: &Path,
        cache: &Path,
        offline: bool,
    ) -> Result<()> {
        ensure!(
            r.github_release_id > 0
                && r.asset_id > 0
                && !r.tag.trim().is_empty()
                && !r.commit_sha.trim().is_empty()
                && !r.asset_name.trim().is_empty()
                && !r.asset_digest.trim().is_empty()
                && !r.published_at.is_empty(),
            "incomplete verified release identity"
        );
        digest_hex(&r.asset_digest)?;
        timestamp(&r.published_at)?;
        if offline {
            return copy_cached(cache, destination, &r.asset_digest);
        }
        if !cache.as_os_str().is_empty() && copy_cached(cache, destination, &r.asset_digest).is_ok()
        {
            return Ok(());
        }
        self.fetch_asset(r, destination, cache).map(drop)
    }
}
