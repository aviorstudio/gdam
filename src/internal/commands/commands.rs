use crate::{
    Result, input,
    install::{self, Options, absolute, linked},
    manifest::{Addon, Link, Manifest},
    network::Network,
    require,
    spec::{PackageSpec, dir_name},
    transaction::Project,
};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};
fn package(s: &str) -> Result<PackageSpec> {
    PackageSpec::parse(s).map_err(|e| input(format!("{e:#}")))
}
fn collision(m: &Manifest, name: &str) -> Result<String> {
    let dir = dir_name(name).map_err(|e| input(format!("{e:#}")))?;
    for other in m.addons.keys() {
        if other != name {
            require(
                dir_name(other)
                    .map_err(|e| input(format!("{e:#}")))?
                    .to_lowercase()
                    != dir.to_lowercase(),
                format!("path addons/{dir} is already managed by {other}"),
            )?;
        }
    }
    Ok(dir)
}
pub fn add(
    p: &Project,
    network: &Network,
    s: &str,
    mutable: bool,
    no_editor_plugin: bool,
) -> Result<()> {
    add_with_cache(
        p,
        network,
        s,
        mutable,
        no_editor_plugin,
        &install::default_cache(),
    )
}
pub(crate) fn add_with_cache(
    p: &Project,
    network: &Network,
    s: &str,
    mutable: bool,
    no_editor_plugin: bool,
    cache: &Path,
) -> Result<()> {
    let pkg = package(s)?;
    let name = pkg.name();
    let mut m = p.manifest()?;
    let old = m.addons.get(&name).cloned().unwrap_or_default();
    let mutable = mutable || old.mutable;
    let editor_plugin = if no_editor_plugin {
        Some(false)
    } else {
        old.editor_plugin
    };
    let r = install::ResolvedRoot::resolve(network, &name, &pkg.tag, mutable, cache)
        .map_err(|e| input(format!("{e:#}")))?;
    if linked(&old) {
        let mut old = old;
        old.tag = r.tag().into();
        old.mutable = mutable;
        old.editor_plugin = editor_plugin;
        m.addons.insert(name.clone(), old.clone());
        p.save_manifest(&m)?;
        crate::progress!("updated {name}@{} (linked)", old.tag);
        return Ok(());
    }
    collision(&m, &name)?;
    m.addons.insert(
        name,
        Addon {
            tag: r.tag().into(),
            mutable,
            editor_plugin,
            link: old.link,
        },
    );
    install::install_with_root(p, network, &m, &r, cache)?;
    p.save_manifest(&m)
}
pub fn remove(p: &Project, network: &Network, s: &str) -> Result<()> {
    let pkg = package(s)?;
    require(
        pkg.tag.is_empty(),
        "remove does not take a tag (use owner/repo)",
    )?;
    let name = pkg.name();
    let mut m = p.manifest()?;
    require(
        m.addons.contains_key(&name),
        format!("addon not found in gdam.toml: {name}"),
    )?;
    let dir = dir_name(&name).map_err(|e| input(format!("{e:#}")))?;
    let cfg = format!("res://addons/{dir}/plugin.cfg");
    if p.set_plugin(&cfg, false)? {
        crate::progress!("disabled {cfg}");
    }
    p.remove(&format!("addons/{dir}"))?;
    m.addons.remove(&name);
    p.save_manifest(&m)?;
    crate::progress!("removed {name}");
    install::install(p, network, &Options::default(), &m)
}
fn resolved(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}
fn aliases(p: &Project, m: &Manifest, name: &str, dir: &str, target: &Path) -> Result<()> {
    let target = resolved(target);
    let mut old = BTreeSet::new();
    if let Some(base) = target.file_name().and_then(|s| s.to_str()) {
        let legacy = format!("@{}", base.trim().trim_start_matches('@').replace(' ', "_"));
        if let Ok(v) = dir_name(&legacy) {
            old.insert(v);
        }
    }
    for (other, a) in &m.addons {
        if other != name
            && linked(a)
            && resolved(&absolute(&p.dir, &a.link.as_ref().unwrap().path)?) == target
            && let Ok(v) = dir_name(other)
        {
            old.insert(v);
        }
    }
    if p.dir.join("addons").is_dir() {
        for entry in fs::read_dir(p.dir.join("addons"))? {
            let e = entry?;
            if resolved(&e.path()) == target {
                old.insert(
                    e.file_name()
                        .into_string()
                        .map_err(|_| input("addon filename is not UTF-8"))?,
                );
            }
        }
    }
    for other in old {
        if other != dir {
            p.set_plugin(&format!("res://addons/{other}/plugin.cfg"), false)?;
            p.replace_autoload_dir(&other, dir)?;
        }
    }
    Ok(())
}
pub fn link(p: &Project, network: &Network, s: &str, path: Option<&str>) -> Result<()> {
    let pkg = package(s)?;
    require(
        pkg.tag.is_empty(),
        "link does not take a tag (use owner/repo)",
    )?;
    let name = pkg.name();
    let mut m = p.manifest()?;
    let existing = m.addons.get(&name).cloned();
    let editor = existing.as_ref().is_some_and(|a| {
        a.allows_editor_plugin()
            && install::resolve_release(
                network,
                &name,
                &a.tag,
                a.mutable,
                &install::default_cache(),
            )
            .is_ok_and(|r| r.identity.editor_plugin)
    });
    let mut addon = existing.unwrap_or_default();
    let supplied = path.filter(|s| !s.trim().is_empty());
    let stored = addon.link.as_ref().map(|l| l.path.as_str()).unwrap_or("");
    let chosen = supplied.unwrap_or(stored);
    require(
        !chosen.trim().is_empty(),
        format!("missing local path (run `gdam link {name} <local_path>` )"),
    )?;
    let cwd = std::env::current_dir()?;
    let target = absolute(if supplied.is_some() { &cwd } else { &p.dir }, chosen)?;
    require(
        target.is_dir(),
        format!("local path is not a directory: {}", target.display()),
    )?;
    require(
        target.join("plugin.cfg").is_file(),
        format!(
            "plugin.cfg not found at {} (pass the addon directory that contains plugin.cfg)",
            target.join("plugin.cfg").display()
        ),
    )?;
    let dir = collision(&m, &name)?;
    let dst = format!("addons/{dir}");
    require(
        resolved(&target) != resolved(&p.dir.join(&dst)),
        "local link target is the managed addon destination",
    )?;
    p.root.create_dir_all("addons")?;
    p.remove(&dst)?;
    p.link(&target, &dst)?;
    let path = if supplied.is_some() {
        let home = install::home().ok();
        match home.as_deref().and_then(|h| target.strip_prefix(h).ok()) {
            Some(rest) if rest.as_os_str().is_empty() => "~".into(),
            Some(rest) => format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
            None => target.to_string_lossy().into_owned(),
        }
    } else {
        chosen.into()
    };
    addon.link = Some(Link {
        enabled: true,
        path: path.clone(),
    });
    m.addons.insert(name.clone(), addon);
    p.save_manifest(&m)?;
    if editor && p.root.try_exists("project.godot")? {
        aliases(p, &m, &name, &dir, &target)?;
        let cfg = format!("res://addons/{dir}/plugin.cfg");
        if p.set_plugin(&cfg, true)? {
            crate::progress!("enabled {cfg}");
        }
    }
    crate::progress!("linked {name} -> {path}");
    Ok(())
}
pub fn unlink(p: &Project, network: &Network, s: &str) -> Result<()> {
    let pkg = package(s)?;
    require(
        pkg.tag.is_empty(),
        "unlink does not take a tag (use owner/repo)",
    )?;
    let name = pkg.name();
    let mut m = p.manifest()?;
    let mut a = m
        .addons
        .get(&name)
        .cloned()
        .ok_or_else(|| input(format!("addon not found in gdam.toml: {name}")))?;
    require(linked(&a), format!("addon is not linked: {name}"))?;
    let target = absolute(&p.dir, &a.link.as_ref().unwrap().path)?;
    a.link.as_mut().unwrap().enabled = false;
    let plugin_ok = a.allows_editor_plugin();
    let dir = dir_name(&name).map_err(|e| input(format!("{e:#}")))?;
    if p.root.try_exists("project.godot")? {
        aliases(p, &m, &name, &dir, &target)?;
    }
    let cfg = format!("res://addons/{dir}/plugin.cfg");
    if p.set_plugin(&cfg, false)? {
        crate::progress!("disabled {cfg}");
    }
    let dst = format!("addons/{dir}");
    if a.tag.trim().is_empty() {
        p.remove(&dst)?;
        m.addons.insert(name.clone(), a);
        p.save_manifest(&m)?;
        crate::progress!("unlinked {name}");
        return Ok(());
    }
    let cache = install::default_cache();
    let r = install::resolve_release(network, &name, &a.tag, a.mutable, &cache)
        .map_err(|e| input(format!("{e:#}")))?;
    let tmp = tempfile::Builder::new().prefix("gdam-unlink-").tempdir()?;
    let root = install::prepare(network, &r.identity, tmp.path(), &cache, false)
        .map_err(|e| input(format!("{e:#}")))?;
    p.root.create_dir_all("addons")?;
    p.remove(&dst)?;
    p.copy(&root, &dst)?;
    m.addons.insert(name.clone(), a);
    p.save_manifest(&m)?;
    if r.identity.editor_plugin && plugin_ok && p.set_plugin(&cfg, true)? {
        crate::progress!("enabled {cfg}");
    }
    crate::progress!("unlinked {name}");
    Ok(())
}
pub fn unlink_all(p: &Project, network: &Network) -> Result<()> {
    let m = p.manifest()?;
    for (name, a) in m.addons {
        if linked(&a) {
            unlink(p, network, &name)?;
        }
    }
    Ok(())
}
