use crate::{
    Result, archive, fsutil, input,
    lockfile::{self, Install, Lock},
    manifest::Manifest,
    network::Network,
    require,
    resolve::{self, Copy, Plan, Release},
    spec::dir_name,
    transaction::Project,
    uid,
};
use anyhow::{Context, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};
#[derive(Default)]
pub struct Options {
    pub frozen: bool,
    pub offline: bool,
    pub cache: PathBuf,
}
// The result belongs to this command's network and cannot be supplied from a
// different GitHub endpoint or retained as a cross-command cache.
pub(crate) struct ResolvedRoot<'a> {
    network: &'a Network,
    release: Release,
}
impl<'a> ResolvedRoot<'a> {
    pub(crate) fn resolve(
        network: &'a Network,
        name: &str,
        tag: &str,
        mutable: bool,
        cache: &Path,
    ) -> Result<Self> {
        Ok(Self {
            network,
            release: resolve_release(network, name, tag, mutable, cache)?,
        })
    }
    pub(crate) fn tag(&self) -> &str {
        &self.release.identity.tag
    }
    fn matching(&self, network: &Network, name: &str, tag: &str) -> Option<&Release> {
        (std::ptr::eq(self.network, network)
            && self.release.identity.name == name
            && self.release.identity.tag == tag)
            .then_some(&self.release)
    }
}
/// The default archive cache, or none when the platform has no cache directory.
pub fn default_cache() -> PathBuf {
    cache_dir().unwrap_or_default()
}
/// Resolve `name` (`owner/repo`) at `tag` (latest when empty) from GitHub Releases, then read
/// its dependencies and editor-plugin flag from the verified archive. A `mutable` asset that
/// GitHub gave no digest is pinned by the digest computed here (trust on first use).
pub fn resolve_release(
    network: &Network,
    name: &str,
    tag: &str,
    mutable: bool,
    cache: &Path,
) -> Result<Release> {
    let mut identity = network.select_release(name, tag, mutable)?;
    let temp = tempfile::Builder::new().prefix("gdam-resolve-").tempdir()?;
    let package = temp.path().join("release-asset.zip");
    if identity.asset_digest.is_empty() {
        identity.asset_digest = network.fetch_asset(&identity, &package, cache)?;
    } else {
        network.download(&identity, &package, cache, false)?;
    }
    let root = extract_package(&package, &temp.path().join("release-asset"), &identity)?;
    identity.dependencies = archive_dependencies(&root)
        .with_context(|| format!("reading dependencies of {}@{}", identity.name, identity.tag))?;
    identity.editor_plugin = editor_plugin(&root)?;
    Ok(Release {
        identity,
        global_classes: Vec::new(),
        local: false,
    })
}
fn editor_plugin(root: &Path) -> Result<bool> {
    let text = fs::read_to_string(root.join("plugin.cfg"))?;
    Ok(text.lines().any(|l| {
        l.trim_start()
            .strip_prefix("script")
            .is_some_and(|rest| rest.trim_start().starts_with('='))
    }))
}
fn extract_package(
    package: &Path,
    destination: &Path,
    release: &lockfile::Release,
) -> Result<PathBuf> {
    let root = archive::extract(package, destination, false)?;
    ensure!(
        root.join("plugin.cfg").is_file(),
        "release asset {} is missing plugin.cfg at archive root",
        release.asset_name
    );
    Ok(root)
}
/// Dependencies a published archive declares: `gdam.toml`, or the `gdam.json` that
/// publishers ship at the archive root. Legacy `@owner/repo` keys are normalised.
pub fn archive_dependencies(root: &Path) -> Result<BTreeMap<String, String>> {
    let toml = root.join("gdam.toml");
    let json = root.join("gdam.json");
    let m = if toml.exists() {
        Manifest::parse_source(&fsutil::read_limited(&toml, fsutil::MAX_JSON)?)?
    } else if json.exists() {
        Manifest::parse(&fsutil::read_limited(&json, fsutil::MAX_JSON)?)?
    } else {
        return Ok(BTreeMap::new());
    };
    dependency_tags(m, root)
}
fn dependency_tags(m: Manifest, at: &Path) -> Result<BTreeMap<String, String>> {
    let mut deps = BTreeMap::new();
    for (name, a) in m.addons {
        ensure!(
            !a.tag.trim().is_empty(),
            "{}: dependency {name} needs an exact tag",
            at.display()
        );
        deps.insert(name, a.tag);
    }
    Ok(deps)
}
pub fn linked(addon: &crate::manifest::Addon) -> bool {
    addon
        .link
        .as_ref()
        .is_some_and(|l| l.enabled && !l.path.trim().is_empty())
}
pub fn home() -> Result<PathBuf> {
    let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(key)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("home directory is unavailable"))
}
pub fn absolute(base: &Path, value: &str) -> Result<PathBuf> {
    let value = value.trim();
    let p = if value == "~" {
        home()?
    } else if let Some(rest) = value
        .strip_prefix("~/")
        .or_else(|| value.strip_prefix("~\\"))
    {
        home()?.join(rest)
    } else {
        PathBuf::from(value)
    };
    let p = if p.is_absolute() { p } else { base.join(p) };
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            _ => out.push(c.as_os_str()),
        }
    }
    Ok(out)
}
pub fn cache_dir() -> Result<PathBuf> {
    #[cfg(windows)]
    let base = std::env::var_os("LocalAppData")
        .map(PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("LocalAppData is unavailable"))?;
    #[cfg(target_os = "macos")]
    let base = home()?.join("Library/Caches");
    #[cfg(all(unix, not(target_os = "macos")))]
    let base = match std::env::var_os("XDG_CACHE_HOME").filter(|s| !s.is_empty()) {
        Some(v) => {
            let p = PathBuf::from(v);
            ensure!(p.is_absolute(), "XDG_CACHE_HOME must be absolute");
            p
        }
        None => home()?.join(".cache"),
    };
    Ok(base.join("gdam/archives"))
}
pub fn package_dependencies(path: &Path) -> Result<BTreeMap<String, String>> {
    let p = path.join("gdam.toml");
    if !p.exists() {
        ensure!(
            !path.join("gdam.json").exists(),
            "legacy source gdam.json requires explicit conversion to gdam.toml; legacy JSON v1 must be converted manually; no automatic import"
        );
        return Ok(BTreeMap::new());
    }
    let m = Manifest::parse_source(&fsutil::read_limited(&p, fsutil::MAX_JSON)?)?;
    dependency_tags(m, &p)
}
pub fn lock_from_plan(pins: &BTreeMap<String, String>, plan: &Plan) -> Lock {
    let mut lock = Lock::new();
    lock.requirements = pins.clone();
    for c in &plan.copies {
        if c.release.local {
            continue;
        }
        let r = &c.release.identity;
        let key = lockfile::key(&r.name, &r.tag);
        let entry = lock.addons.entry(key).or_insert_with(|| {
            let mut r = r.clone();
            r.installs.clear();
            r
        });
        entry.installs.push(Install {
            path: c.path.clone(),
            required_by: c.required_by.clone(),
        });
    }
    lock
}
pub fn plan_from_lock(lock: &Lock) -> Result<Plan> {
    let mut plan = Plan::default();
    let mut paths = BTreeMap::new();
    for r in lock.addons.values() {
        for install in &r.installs {
            let nested = install.path.contains("/.gdam/");
            if !nested {
                plan.hoisted.insert(r.name.clone(), r.tag.clone());
            }
            paths.insert(install.path.clone(), (r.name.clone(), r.tag.clone()));
            plan.copies.push(Copy {
                release: Release {
                    identity: r.clone(),
                    ..Release::default()
                },
                path: install.path.clone(),
                nested,
                required_by: install.required_by.clone(),
                dependencies: BTreeMap::new(),
            });
        }
    }
    plan.copies.sort_by(|a, b| {
        a.path
            .matches('/')
            .count()
            .cmp(&b.path.matches('/').count())
            .then(a.path.cmp(&b.path))
    });
    for c in &mut plan.copies {
        for (name, tag) in &c.release.identity.dependencies {
            let path = if plan.hoisted.get(name) == Some(tag) {
                format!("addons/{}", dir_name(name)?)
            } else {
                format!("{}/.gdam/{}", c.path, dir_name(name)?)
            };
            ensure!(
                paths.get(&path) == Some(&(name.clone(), tag.clone())),
                "gdam.lock records {} depending on {name}@{tag} but installs it nowhere; delete the lock and run `gdam install`",
                c.path
            );
            c.dependencies.insert(name.clone(), path);
        }
    }
    Ok(plan)
}
pub fn prepare(
    network: &Network,
    release: &lockfile::Release,
    temp: &Path,
    cache: &Path,
    offline: bool,
) -> Result<PathBuf> {
    fs::create_dir_all(temp)?;
    let package = temp.join("release-asset.zip");
    network.download(release, &package, cache, offline)?;
    extract_package(&package, &temp.join("release-asset"), release)
}
pub fn prune(
    project: &Project,
    previous: &Lock,
    current: &Lock,
    protected: &BTreeSet<String>,
) -> Result<()> {
    let keep = current.paths().into_iter().collect::<BTreeSet<_>>();
    for p in previous.paths() {
        if !keep.contains(&p)
            && p.starts_with("addons/")
            && !protected
                .iter()
                .any(|root| p == *root || p.starts_with(&format!("{root}/")))
        {
            project.remove(&p)?;
            crate::progress!("removed {p}");
        }
    }
    Ok(())
}
pub fn install(project: &Project, network: &Network, opts: &Options, m: &Manifest) -> Result<()> {
    install_plan(project, network, opts, m, None)
}
pub(crate) fn install_with_root(
    project: &Project,
    network: &Network,
    m: &Manifest,
    root: &ResolvedRoot<'_>,
    cache: &Path,
) -> Result<()> {
    let opts = Options {
        cache: cache.to_owned(),
        ..Options::default()
    };
    install_plan(project, network, &opts, m, Some(root))
}
fn install_plan(
    project: &Project,
    network: &Network,
    opts: &Options,
    m: &Manifest,
    root: Option<&ResolvedRoot<'_>>,
) -> Result<()> {
    let frozen = opts.frozen || opts.offline;
    let mut destinations = BTreeSet::new();
    for name in m.addons.keys() {
        let dir = dir_name(name).map_err(|e| input(format!("{e:#}")))?;
        require(
            destinations.insert(dir.to_lowercase()),
            format!("addon directory collision in gdam.toml: {name}"),
        )?;
    }
    let mut links = BTreeMap::new();
    for (name, a) in &m.addons {
        if linked(a) {
            links.insert(
                name.clone(),
                absolute(&project.dir, &a.link.as_ref().unwrap().path)
                    .map_err(|e| input(format!("{e:#}")))?,
            );
        }
    }
    let mut pins = m.pins();
    let mutables = m.mutables();
    let cache = if opts.cache.as_os_str().is_empty() {
        default_cache()
    } else {
        opts.cache.clone()
    };
    let previous = if project.root.try_exists("gdam.lock")? {
        Some(Lock::read(&project.dir.join("gdam.lock"))?)
    } else {
        None
    };
    let (plan, lock, write_lock) = if let Some(old) = previous
        .as_ref()
        .filter(|old| links.is_empty() && old.matches(&pins, &mutables))
    {
        (
            plan_from_lock(old).map_err(|e| input(format!("{e:#}")))?,
            old.clone(),
            false,
        )
    } else {
        if frozen {
            return Err(input(
                if previous.as_ref().is_some_and(|l| !l.is_current()) {
                    Lock::legacy_message()
                } else if previous.is_none() {
                    "--frozen-lockfile requires gdam.lock; run `gdam install` once to create it"
                } else {
                    "gdam.lock does not answer gdam.toml; run `gdam install` without --frozen-lockfile to re-resolve"
                },
            ));
        }
        let mut latest: Vec<Release> = Vec::new();
        for (name, tag) in &mut pins {
            if tag.is_empty() {
                let r = resolve_release(network, name, "", mutables.contains(name), &cache)
                    .map_err(|e| input(format!("{e:#}")))?;
                *tag = r.identity.tag.clone();
                latest.push(r);
            }
        }
        let mut roots = pins.clone();
        for name in links.keys() {
            roots.insert(name.clone(), "linked".into());
        }
        let plan = resolve::resolve(&roots, |name, tag| {
            if let Some(path) = links.get(name) {
                return Ok(Release {
                    identity: lockfile::Release {
                        name: name.into(),
                        tag: tag.into(),
                        dependencies: package_dependencies(path)?,
                        ..lockfile::Release::default()
                    },
                    local: true,
                    ..Release::default()
                });
            }
            let known = root.and_then(|r| r.matching(network, name, tag)).or_else(|| {
                latest
                    .iter()
                    .find(|r| r.identity.name == name && r.identity.tag == tag)
            });
            let r = match known {
                Some(r) => r.clone(),
                None => resolve_release(network, name, tag, mutables.contains(name), &cache)
                    .map_err(|e| {
                        if roots.contains_key(name) || !format!("{e}").contains("immutable") {
                            e
                        } else {
                            e.context(format!(
                                "{name} is a dependency, which inherits no `mutable` opt-in; to accept it add it to gdam.toml with `gdam add {name}@{tag} --mutable`"
                            ))
                        }
                    })?,
            };
            ensure!(
                r.identity.tag == tag,
                "GitHub answered {} for tag {tag}",
                r.identity.tag
            );
            Ok(r)
        })
        .map_err(|e| input(format!("{e:#}")))?;
        let lock = lock_from_plan(&pins, &plan);
        (plan, lock, true)
    };
    lock.validate()?;
    let protected = plan
        .copies
        .iter()
        .filter(|c| c.release.local)
        .map(|c| c.path.clone())
        .collect::<BTreeSet<_>>();
    if plan.copies.is_empty() && m.package.is_empty() {
        if let Some(old) = &previous {
            prune(project, old, &lock, &protected)?;
        }
        if write_lock {
            project.write("gdam.lock", &lock.json_bytes()?, 0o644)?;
        }
        return Ok(());
    }
    project.root.create_dir_all("addons")?;
    let has_godot = project.root.try_exists("project.godot")?;
    let temp = tempfile::Builder::new().prefix("gdam-install-").tempdir()?;
    let mut prepared = BTreeMap::new();
    for (i, c) in plan.copies.iter().enumerate() {
        network.check_deadline()?;
        if c.release.local {
            continue;
        }
        let root = prepare(
            network,
            &c.release.identity,
            &temp.path().join(format!("pkg-{i}")),
            &cache,
            opts.offline,
        )
        .map_err(|e| input(format!("{e:#}")))?;
        prepared.insert(i, root);
    }
    for (i, c) in plan.copies.iter().enumerate() {
        network.check_deadline()?;
        if c.release.local {
            continue;
        }
        project.remove(&c.path)?;
        project.copy(&prepared[&i], &c.path)?;
        require(
            project
                .root
                .metadata(format!("{}/plugin.cfg", c.path))?
                .is_file(),
            format!("installed addon is missing plugin.cfg at {}", c.path),
        )?;
        if c.nested {
            uid::regenerate(project, &c.path)
                .with_context(|| format!("regenerating uids in {}", c.path))?;
        }
        // Frozen and offline installs restore addon folders only; project.godot stays untouched.
        if has_godot
            && !frozen
            && c.release.identity.editor_plugin
            && !c.nested
            && m.allows_editor_plugin(&c.release.identity.name)
        {
            let cfg = format!("res://{}/plugin.cfg", c.path);
            if project.set_plugin(&cfg, true)? {
                crate::progress!("enabled {cfg}");
            }
        }
        let r = &c.release.identity;
        if c.nested {
            crate::progress!(
                "installed {}@{} nested at {} ({} pins it)",
                r.name,
                r.tag,
                c.path,
                c.required_by.join(", ")
            );
        } else {
            crate::progress!("installed {}@{}", r.name, r.tag);
        }
    }
    for c in &plan.copies {
        if !c.release.local {
            crate::depsfile::write(
                project,
                &c.path,
                &lockfile::key(&c.release.identity.name, &c.release.identity.tag),
                &c.dependencies,
            )?;
        }
    }
    if !m.package.is_empty() {
        let path = project.dir.join(&m.package);
        require(
            path.is_dir(),
            format!(
                "gdam.toml names package directory {:?}, which does not exist",
                m.package
            ),
        )?;
        let deps = package_dependencies(&path).map_err(|e| input(format!("{e:#}")))?;
        let mut paths = BTreeMap::new();
        for (name, tag) in deps {
            let have = plan.hoisted.get(&name);
            require(
                have == Some(&tag),
                format!(
                    "{}/gdam.toml declares {name}@{tag} but the project installs {}; pin the same tag in gdam.toml",
                    m.package,
                    have.map(String::as_str).unwrap_or("no copy")
                ),
            )?;
            paths.insert(name.clone(), format!("addons/{}", dir_name(&name)?));
        }
        crate::depsfile::write(project, &m.package, &m.package, &paths)?;
    }
    if let Some(old) = &previous {
        prune(project, old, &lock, &protected)?;
    }
    if write_lock {
        project.write("gdam.lock", &lock.json_bytes()?, 0o644)?;
    }
    Ok(())
}
