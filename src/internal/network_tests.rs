use crate::{Result, github, lockfile::Release, network::Network};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};
#[derive(Clone, Debug)]
struct Request {
    target: String,
    headers: BTreeMap<String, String>,
}
struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}
fn body(value: Value) -> Reply {
    Reply {
        status: 200,
        headers: vec![("Content-Type".into(), "application/json".into())],
        body: serde_json::to_vec(&value).unwrap(),
    }
}
struct Server {
    url: String,
    seen: Arc<Mutex<Vec<Request>>>,
    done: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Server {
    fn new(handler: impl Fn(&Request) -> Reply + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let done = Arc::new(AtomicBool::new(false));
        let captured = seen.clone();
        let stop = done.clone();
        let thread = thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        stream
                            .set_read_timeout(Some(Duration::from_secs(3)))
                            .unwrap();
                        let request = read_request(&mut stream);
                        if let Ok(request) = request {
                            let response = handler(&request);
                            captured.lock().unwrap().push(request);
                            let mut headers = format!(
                                "HTTP/1.1 {} Fixture\r\nConnection: close\r\n",
                                response.status
                            );
                            if !response
                                .headers
                                .iter()
                                .any(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                            {
                                headers += &format!("Content-Length: {}\r\n", response.body.len());
                            }
                            for (k, v) in response.headers {
                                headers += &format!("{k}: {v}\r\n");
                            }
                            headers += "\r\n";
                            let _ = stream.write_all(headers.as_bytes());
                            let _ = stream.write_all(&response.body);
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5))
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            url,
            seen,
            done,
            thread: Some(thread),
        }
    }
    fn client(&self) -> Network {
        Network::with_bases(
            &self.url,
            "fixture-github-token".into(),
            Duration::from_secs(10),
        )
        .unwrap()
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
        self.thread.take().unwrap().join().unwrap();
    }
}
fn read_request(stream: &mut TcpStream) -> Result<Request> {
    let mut raw = Vec::new();
    let mut byte = [0];
    while !raw.ends_with(b"\r\n\r\n") {
        anyhow::ensure!(raw.len() < 32768, "fixture request headers exceed bounds");
        stream.read_exact(&mut byte)?;
        raw.push(byte[0]);
    }
    let text = String::from_utf8(raw)?;
    let mut lines = text.split("\r\n");
    let line = lines.next().unwrap();
    let target = line.split_whitespace().nth(1).unwrap().to_owned();
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_owned()))
        .collect::<BTreeMap<_, _>>();
    let size = headers
        .get("content-length")
        .map(|s| s.parse())
        .transpose()?
        .unwrap_or(0);
    anyhow::ensure!(size <= 4 << 20, "fixture request body exceeds bounds");
    let mut body = vec![0; size];
    stream.read_exact(&mut body)?;
    drop(body);
    Ok(Request { target, headers })
}
#[derive(Clone)]
struct Asset {
    id: i64,
    name: String,
    bytes: Vec<u8>,
    digest: bool,
}
#[derive(Clone)]
struct Rel {
    id: i64,
    tag: String,
    immutable: bool,
    prerelease: bool,
    draft: bool,
    published: String,
    assets: Vec<Asset>,
}
fn asset(id: i64, name: &str, bytes: &[u8]) -> Asset {
    Asset {
        id,
        name: name.into(),
        bytes: bytes.to_vec(),
        digest: true,
    }
}
fn rel(id: i64, tag: &str, immutable: bool, assets: Vec<Asset>) -> Rel {
    Rel {
        id,
        tag: tag.into(),
        immutable,
        prerelease: false,
        draft: false,
        published: format!("2026-10-{:02}T00:00:00Z", id.clamp(1, 28)),
        assets,
    }
}
fn sha(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}
fn rel_json(r: &Rel) -> Value {
    json!({"id":r.id,"tag_name":r.tag,"draft":r.draft,"prerelease":r.prerelease,
        "immutable":r.immutable,"published_at":r.published,
        "assets":r.assets.iter().map(|a| json!({"id":a.id,"name":a.name,"state":"uploaded",
            "size":a.bytes.len(),"digest":if a.digest {json!(sha(&a.bytes))} else {Value::Null}})).collect::<Vec<_>>()})
}
fn not_found() -> Reply {
    Reply {
        status: 404,
        headers: vec![],
        body: b"unknown fixture path".to_vec(),
    }
}
/// A fake GitHub API holding releases per `owner/repo`, newest first.
fn hub(repos: Vec<(&str, Vec<Rel>)>) -> Server {
    let repos = repos
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect::<Vec<_>>();
    Server::new(move |req| {
        let path = req.target.split('?').next().unwrap();
        let parts = path.trim_matches('/').split('/').collect::<Vec<_>>();
        if parts.len() < 4 || parts[0] != "repos" {
            return not_found();
        }
        let Some((_, list)) = repos
            .iter()
            .find(|(k, _)| *k == format!("{}/{}", parts[1], parts[2]))
        else {
            return not_found();
        };
        match (parts[3], parts.get(4).copied().unwrap_or(""), parts.get(5)) {
            ("releases", "tags", Some(tag)) => list
                .iter()
                .find(|r| r.tag == *tag)
                .map_or_else(not_found, |r| body(rel_json(r))),
            ("releases", "assets", Some(id)) => list
                .iter()
                .flat_map(|r| &r.assets)
                .find(|a| a.id.to_string() == *id)
                .map_or_else(not_found, |a| Reply {
                    status: 200,
                    headers: vec![],
                    body: a.bytes.clone(),
                }),
            _ => not_found(),
        }
        .pipe_list(parts.as_slice(), list)
    })
}
trait PipeList {
    fn pipe_list(self, parts: &[&str], list: &[Rel]) -> Reply;
}
impl PipeList for Reply {
    fn pipe_list(self, parts: &[&str], list: &[Rel]) -> Reply {
        if parts.len() == 4 && parts[3] == "releases" {
            return body(Value::Array(list.iter().map(rel_json).collect()));
        }
        if parts.len() == 5 && parts[3] == "commits" {
            return list
                .iter()
                .find(|r| r.tag == parts[4])
                .map_or_else(not_found, |r| body(json!({"sha":format!("{:040x}", r.id)})));
        }
        self
    }
}
fn addon_archive(name: &str, dependencies: Value) -> Vec<u8> {
    use std::io::Cursor;
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, content) in [
        (
            "plugin.cfg",
            format!("[plugin]\nname=\"{name}\"\nscript=\"plugin.gd\"\n"),
        ),
        ("gdam.json", json!({"addons":dependencies}).to_string()),
        (
            "src/value.gd",
            "extends RefCounted\nconst UID = \"uid://abc\"\n".into(),
        ),
        ("src/value.gd.uid", "uid://abc\n".into()),
        (
            "scene.tscn",
            "[gd_scene format=3 uid=\"uid://abc\"]\n".into(),
        ),
    ] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(content.as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}
fn empty_project(path: &std::path::Path) -> crate::transaction::Project {
    fs::create_dir(path).unwrap();
    let p = crate::transaction::Project {
        root: cap_std::fs::Dir::open_ambient_dir(path, cap_std::ambient_authority()).unwrap(),
        dir: path.into(),
    };
    p.save_manifest(&crate::manifest::Manifest::default())
        .unwrap();
    p
}
fn request_count(s: &Server) -> usize {
    s.seen.lock().unwrap().len()
}
fn release_for(bytes: &[u8]) -> Release {
    Release {
        name: "dev/addon".into(),
        tag: "v1".into(),
        github_release_id: 11,
        commit_sha: "a".repeat(40),
        asset_id: 22,
        asset_name: "@dev_addon.gdam.zip".into(),
        asset_digest: sha(bytes),
        published_at: "2026-10-01T00:00:00Z".into(),
        ..Release::default()
    }
}

#[test]
fn verified_download_rehashes_cache_and_offline_never_contacts_provider() {
    let bytes = b"independent verified archive".to_vec();
    let r = release_for(&bytes);
    let s = hub(vec![(
        "dev/addon",
        vec![rel(11, "v1", true, vec![asset(22, &r.asset_name, &bytes)])],
    )]);
    let client = s.client();
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let dest = dir.path().join("archive.zip");
    client.download(&r, &dest, &cache, false).unwrap();
    assert_eq!(fs::read(&dest).unwrap(), bytes);
    assert_eq!(
        request_count(&s),
        1,
        "one asset download, no metadata calls"
    );
    // A warm cache needs no network even when not offline: frozen installs make no API calls.
    let dest2 = dir.path().join("again.zip");
    client.download(&r, &dest2, &cache, false).unwrap();
    client
        .download(&r, &dest2.with_extension("b"), &cache, true)
        .unwrap();
    assert_eq!(request_count(&s), 1);
    let entry = cache.join(format!(
        "{}.zip",
        github::digest_hex(&r.asset_digest).unwrap()
    ));
    fs::write(entry, b"corruption").unwrap();
    assert!(
        client
            .download(&r, &dest.with_extension("c"), &cache, true)
            .is_err()
    );
    assert_eq!(request_count(&s), 1);
}
#[test]
fn digest_mismatch_truncated_and_oversized_downloads_never_publish_a_partial_archive() {
    for kind in ["mismatch", "truncated", "oversized"] {
        let bytes = b"archive".to_vec();
        let r = release_for(&bytes);
        let mut served = asset(22, &r.asset_name, &bytes);
        let inner = hub(vec![(
            "dev/addon",
            vec![rel(11, "v1", true, vec![served.clone()])],
        )]);
        drop(inner);
        if kind == "mismatch" {
            served.bytes = b"different bytes".to_vec();
        }
        let s = Server::new(move |req| {
            let mut reply = Reply {
                status: 200,
                headers: vec![],
                body: served.bytes.clone(),
            };
            match kind {
                "truncated" => reply.headers.push(("Content-Length".into(), "99".into())),
                "oversized" => reply.headers.push((
                    "Content-Length".into(),
                    (github::MAX_DOWNLOAD + 1).to_string(),
                )),
                _ => {}
            }
            assert!(req.target.ends_with("/releases/assets/22"));
            reply
        });
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("out");
        let err = s
            .client()
            .download(&r, &dest, std::path::Path::new(""), false)
            .unwrap_err();
        if kind == "mismatch" {
            assert!(format!("{err:#}").contains("digest mismatch"), "{err:#}");
        }
        assert!(!dest.exists(), "{kind}");
    }
}
#[test]
fn github_auth_is_removed_on_an_origin_change_even_on_the_same_host() {
    let received = Server::new(|_| body(json!({"sha":"a".repeat(40)})));
    let target = received.url.clone();
    let first = Server::new(move |_| Reply {
        status: 302,
        headers: vec![("Location".into(), format!("{target}/redirected"))],
        body: Vec::new(),
    });
    first.client().github_json(&["anything"]).unwrap();
    assert_eq!(
        first.seen.lock().unwrap()[0].headers["authorization"],
        "Bearer fixture-github-token"
    );
    assert!(
        !received.seen.lock().unwrap()[0]
            .headers
            .contains_key("authorization")
    );
}
#[test]
fn immutable_release_is_accepted_and_mutable_one_is_refused_without_opt_in() {
    let zip = addon_archive("dev/addon", json!({}));
    let s = hub(vec![(
        "dev/addon",
        vec![
            rel(2, "v2", true, vec![asset(2, "@dev_addon.zip", &zip)]),
            rel(1, "v1", false, vec![asset(1, "@dev_addon.zip", &zip)]),
        ],
    )]);
    let n = s.client();
    let ok = n.select_release("dev/addon", "v2", false).unwrap();
    assert_eq!((ok.tag.as_str(), ok.asset_id, ok.mutable), ("v2", 2, false));
    assert_eq!(ok.asset_digest, sha(&zip));
    assert_eq!(ok.commit_sha, format!("{:040x}", 2));
    let err = n
        .select_release("dev/addon", "v1", false)
        .unwrap_err()
        .to_string();
    assert_eq!(
        err,
        "dev/addon@v1 is not an immutable GitHub release. Enable immutable releases in the repository settings and publish a new tag, or set `mutable = true` for this addon."
    );
    let ok = n.select_release("dev/addon", "v1", true).unwrap();
    assert!(ok.mutable);
    // The exact-tag path costs one release request plus one commit request.
    let before = request_count(&s);
    n.select_release("dev/addon", "v2", false).unwrap();
    assert_eq!(request_count(&s) - before, 2);
}
#[test]
fn asset_digest_is_required_unless_the_addon_is_mutable() {
    let zip = addon_archive("dev/addon", json!({}));
    let mut a = asset(1, "@dev_addon.zip", &zip);
    a.digest = false;
    let s = hub(vec![("dev/addon", vec![rel(1, "v1", true, vec![a])])]);
    let n = s.client();
    let err = n
        .select_release("dev/addon", "v1", false)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("no digest") && err.contains("mutable = true"),
        "{err}"
    );
    assert_eq!(
        n.select_release("dev/addon", "v1", true)
            .unwrap()
            .asset_digest,
        ""
    );
}
#[test]
fn asset_rule_prefers_the_flat_gdam_zip_and_ignores_other_assets() {
    let flat = addon_archive("dev/addon", json!({}));
    let embedded = b"embedded layout".to_vec();
    let s = hub(vec![(
        "dev/addon",
        vec![
            rel(
                3,
                "v3",
                true,
                vec![
                    asset(30, "screenshot.png", b"png"),
                    asset(31, "@dev_addon.zip", &embedded),
                    asset(32, "@dev_addon.gdam.zip", &flat),
                    asset(33, "@dev_addon.zip.sha256", b"x"),
                ],
            ),
            rel(2, "v2", true, vec![asset(20, "@dev_addon.zip", &flat)]),
            rel(1, "v1", true, vec![asset(10, "addon.zip", &flat)]),
        ],
    )]);
    let n = s.client();
    assert_eq!(
        n.select_release("dev/addon", "v3", false).unwrap().asset_id,
        32
    );
    assert_eq!(
        n.select_release("dev/addon", "v2", false).unwrap().asset_id,
        20
    );
    assert!(n.select_release("dev/addon", "v1", false).is_err());
}
#[test]
fn latest_skips_cli_drafts_prereleases_and_refused_releases() {
    let zip = addon_archive("dev/addon", json!({}));
    let cli = |id, tag: &str| {
        rel(
            id,
            tag,
            true,
            vec![asset(id * 10, "gdobs_Linux_x86_64.tar.gz", b"cli")],
        )
    };
    let mut draft = rel(9, "v9", true, vec![asset(90, "@dev_addon.zip", &zip)]);
    draft.draft = true;
    let mut pre = rel(8, "v8", true, vec![asset(80, "@dev_addon.zip", &zip)]);
    pre.prerelease = true;
    let list = vec![
        cli(12, "cli-v0.0.2"),
        cli(11, "cli-v0.0.1"),
        draft,
        pre,
        rel(7, "v7", false, vec![asset(70, "@dev_addon.zip", &zip)]),
        rel(
            5,
            "gd-v0.0.5",
            true,
            vec![asset(50, "@dev_addon.zip", &zip)],
        ),
        rel(
            4,
            "gd-v0.0.4",
            true,
            vec![asset(40, "@dev_addon.zip", &zip)],
        ),
    ];
    let s = hub(vec![("dev/addon", list)]);
    let n = s.client();
    let r = n.select_release("dev/addon", "", false).unwrap();
    assert_eq!(
        r.tag, "gd-v0.0.5",
        "newest immutable addon release, not the CLI, draft, prerelease or mutable v7"
    );
    assert_eq!(
        request_count(&s),
        2,
        "one list request and one commit request"
    );
    // With the opt-in the newer mutable release wins.
    assert_eq!(n.select_release("dev/addon", "", true).unwrap().tag, "v7");
    // Nothing usable explains what was refused.
    let only_mutable = hub(vec![(
        "dev/addon",
        vec![rel(7, "v7", false, vec![asset(70, "@dev_addon.zip", &zip)])],
    )]);
    let err = only_mutable
        .client()
        .select_release("dev/addon", "", false)
        .unwrap_err()
        .to_string();
    assert!(err.contains("not an immutable GitHub release"), "{err}");
    let none = hub(vec![("dev/addon", vec![cli(1, "cli-v1")])]);
    assert!(none.client().select_release("dev/addon", "", true).is_err());
}

fn dev_project(root: &std::path::Path) -> crate::transaction::Project {
    fs::create_dir(root).unwrap();
    fs::write(
        root.join("project.godot"),
        "config_version=5\r\n[application]\r\nconfig/name=\"Fixture\"\r\n",
    )
    .unwrap();
    crate::transaction::Project {
        root: cap_std::fs::Dir::open_ambient_dir(root, cap_std::ambient_authority()).unwrap(),
        dir: root.into(),
    }
}
fn graph(immutable: bool) -> Server {
    let a = addon_archive("a", json!({"@dev/shared":{"tag":"v1"}}));
    let s1 = addon_archive("shared", json!({}));
    let s2 = addon_archive("shared v2", json!({}));
    hub(vec![
        (
            "dev/a",
            vec![rel(1, "v1", true, vec![asset(101, "@dev_a.gdam.zip", &a)])],
        ),
        (
            "dev/shared",
            vec![
                rel(
                    3,
                    "v2",
                    immutable,
                    vec![asset(103, "@dev_shared.gdam.zip", &s2)],
                ),
                rel(
                    2,
                    "v1",
                    immutable,
                    vec![asset(102, "@dev_shared.gdam.zip", &s1)],
                ),
            ],
        ),
    ])
}
#[test]
fn complete_install_resolves_nested_dependencies_regenerates_uids_and_frozen_makes_no_calls() {
    use crate::{install, manifest::Manifest};
    let s = graph(true);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    let project = dev_project(&root);
    // Legacy @owner/repo keys in the project manifest are read.
    let m = Manifest::parse_source(
        b"[addons.'@dev/a']\ntag = 'v1'\n[addons.'dev/shared']\ntag = 'v2'\n",
    )
    .unwrap();
    let cache = dir.path().join("cache");
    let opts = install::Options {
        cache: cache.clone(),
        ..Default::default()
    };
    install::install(&project, &s.client(), &opts, &m).unwrap();
    let nested = root.join("addons/@dev_a/.gdam/@dev_shared");
    assert!(nested.join("plugin.cfg").is_file());
    let uid = fs::read_to_string(nested.join("src/value.gd.uid")).unwrap();
    assert_ne!(uid, "uid://abc\n");
    assert!(
        fs::read_to_string(nested.join("src/value.gd"))
            .unwrap()
            .contains(uid.trim())
    );
    assert_eq!(
        fs::read_to_string(root.join("addons/@dev_shared/src/value.gd.uid")).unwrap(),
        "uid://abc\n"
    );
    let deps = fs::read_to_string(root.join("addons/@dev_a/.gdam/deps.gd")).unwrap();
    assert!(deps.contains("res://addons/@dev_a/.gdam/@dev_shared/src/value.gd"));
    let godot = fs::read_to_string(root.join("project.godot")).unwrap();
    assert!(godot.contains("res://addons/@dev_a/plugin.cfg"));
    let locked = fs::read(root.join("gdam.lock")).unwrap();
    let lock = crate::lockfile::Lock::load(&root.join("gdam.lock")).unwrap();
    assert_eq!(lock.version, 2);
    assert_eq!(lock.paths().len(), 3);
    assert_eq!(lock.addons["dev/a@v1"].dependencies["dev/shared"], "v1");
    assert!(lock.addons["dev/a@v1"].editor_plugin && !lock.addons["dev/a@v1"].mutable);
    assert_eq!(
        lock.addons["dev/a@v1"].installs[0].required_by,
        ["gdam.toml"]
    );
    let text = String::from_utf8(locked.clone()).unwrap();
    assert!(!text.contains("github_owner") && !text.contains("prerelease"));
    // Frozen installs, with or without --offline, make no network calls with a warm cache.
    let calls = request_count(&s);
    for offline in [true, false] {
        let frozen = install::Options {
            cache: cache.clone(),
            offline,
            frozen: true,
        };
        install::install(&project, &s.client(), &frozen, &m).unwrap();
    }
    assert_eq!(fs::read(root.join("gdam.lock")).unwrap(), locked);
    assert_eq!(request_count(&s), calls);
    // A damaged cached archive fails before replacing any installed addon.
    let frozen = install::Options {
        cache: cache.clone(),
        offline: true,
        frozen: true,
    };
    let digest = &lock.addons["dev/shared@v1"].asset_digest;
    fs::write(
        cache.join(format!("{}.zip", github::digest_hex(digest).unwrap())),
        b"corrupt",
    )
    .unwrap();
    let marker = root.join("addons/@dev_a/keep.txt");
    fs::write(&marker, b"unmodified").unwrap();
    assert!(install::install(&project, &s.client(), &frozen, &m).is_err());
    assert_eq!(fs::read(&marker).unwrap(), b"unmodified");
    assert_eq!(request_count(&s), calls);
    // Removing requirements prunes both the old shelf and nested dependency.
    install::install(&project, &s.client(), &opts, &Manifest::default()).unwrap();
    assert!(!root.join("addons/@dev_a").exists());
    assert!(!root.join("addons/@dev_shared").exists());
}
#[test]
fn transitive_dependency_inherits_no_mutable_opt_in_but_a_project_entry_grants_it() {
    use crate::{install, manifest::Manifest};
    let s = graph(false);
    let dir = tempfile::tempdir().unwrap();
    let project = dev_project(&dir.path().join("project"));
    let opts = install::Options {
        cache: dir.path().join("cache"),
        ..Default::default()
    };
    let m = Manifest::parse_source(b"[addons.'dev/a']\ntag = 'v1'\nmutable = true\n").unwrap();
    let err = format!(
        "{:#}",
        install::install(&project, &s.client(), &opts, &m).unwrap_err()
    );
    assert!(
        err.contains("dev/shared@v1 is not an immutable GitHub release"),
        "{err}"
    );
    assert!(err.contains("gdam add dev/shared@v1 --mutable"), "{err}");
    assert!(!project.dir.join("gdam.lock").exists());
    let m = Manifest::parse_source(
        b"[addons.'dev/a']\ntag = 'v1'\nmutable = true\n[addons.'dev/shared']\ntag = 'v1'\nmutable = true\n",
    )
    .unwrap();
    install::install(&project, &s.client(), &opts, &m).unwrap();
    let lock = crate::lockfile::Lock::load(&project.dir.join("gdam.lock")).unwrap();
    assert!(lock.addons["dev/shared@v1"].mutable && lock.addons["dev/a@v1"].mutable);
    // Dropping the opt-in makes the lock stale; frozen refuses instead of trusting it.
    let frozen = install::Options {
        frozen: true,
        ..opts
    };
    let m = Manifest::parse_source(
        b"[addons.'dev/a']\ntag = 'v1'\n[addons.'dev/shared']\ntag = 'v1'\n",
    )
    .unwrap();
    assert!(install::install(&project, &s.client(), &frozen, &m).is_err());
}
#[test]
fn add_records_the_release_rewrites_legacy_keys_and_mutable_unlocks_old_releases() {
    let zip = addon_archive("dev/addon", json!({}));
    let s = hub(vec![(
        "dev/addon",
        vec![rel(1, "v1", false, vec![asset(1, "@dev_addon.zip", &zip)])],
    )]);
    let network = s.client();
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let p = empty_project(&dir.path().join("p"));
    assert!(
        crate::commands::add_with_cache(&p, &network, "dev/addon@v1", false, false, &cache)
            .is_err()
    );
    assert!(!p.dir.join("addons/@dev_addon").exists());
    assert!(!p.dir.join("gdam.lock").exists());
    // The legacy spelling resolves to the same repository and rewrites an old-form manifest.
    fs::write(
        p.dir.join("gdam.toml"),
        "[addons.\"@dev/addon\"]\ntag = \"v1\"\n",
    )
    .unwrap();
    crate::commands::add_with_cache(&p, &network, "@dev/addon@v1", true, false, &cache).unwrap();
    assert!(p.dir.join("addons/@dev_addon/plugin.cfg").is_file());
    let text = fs::read_to_string(p.dir.join("gdam.toml")).unwrap();
    assert!(text.contains("[addons.\"dev/addon\"]") && text.contains("mutable = true"));
    assert!(!text.contains("@dev/"), "{text}");
    let lock = crate::lockfile::Lock::load(&p.dir.join("gdam.lock")).unwrap();
    let e = &lock.addons["dev/addon@v1"];
    assert!(e.mutable);
    assert_eq!((e.github_release_id, e.asset_id), (1, 1));
    assert_eq!(e.asset_digest, sha(&zip));
    assert_eq!(e.commit_sha, format!("{:040x}", 1));
}
#[test]
fn mutable_asset_without_a_github_digest_is_pinned_by_its_computed_digest() {
    let zip = addon_archive("dev/addon", json!({}));
    let mut a = asset(1, "@dev_addon.zip", &zip);
    a.digest = false;
    let s = hub(vec![("dev/addon", vec![rel(1, "v1", false, vec![a])])]);
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let p = empty_project(&dir.path().join("p"));
    crate::commands::add_with_cache(&p, &s.client(), "dev/addon@v1", true, false, &cache).unwrap();
    let lock = crate::lockfile::Lock::load(&p.dir.join("gdam.lock")).unwrap();
    let digest = sha(&zip);
    assert_eq!(lock.addons["dev/addon@v1"].asset_digest, digest);
    let archive = cache.join(format!("{}.zip", digest.strip_prefix("sha256:").unwrap()));
    assert_eq!(fs::read(archive).unwrap(), zip);
}
#[test]
fn format_one_locks_are_refused_when_frozen_and_upgraded_otherwise() {
    use crate::{install, manifest::Manifest};
    let s = graph(true);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    let project = dev_project(&root);
    let old = json!({"version":1,"requirements":{"@dev/a":"v1"},"addons":{"@dev/a@v1":{
        "name":"@dev/a","tag":"v1","github_owner":"dev","github_repo":"a",
        "installs":[{"path":"addons/@dev_a","required_by":["gdam.toml"]}]}}});
    fs::write(root.join("gdam.lock"), old.to_string()).unwrap();
    let m = Manifest::parse_source(
        b"[addons.'dev/a']\ntag = 'v1'\n[addons.'dev/shared']\ntag = 'v1'\n",
    )
    .unwrap();
    let opts = install::Options {
        cache: dir.path().join("cache"),
        frozen: true,
        ..Default::default()
    };
    let err = install::install(&project, &s.client(), &opts, &m)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("lock format 1") && err.contains("gdam install"),
        "{err}"
    );
    assert_eq!(request_count(&s), 0);
    install::install(
        &project,
        &s.client(),
        &install::Options {
            frozen: false,
            ..opts
        },
        &m,
    )
    .unwrap();
    assert_eq!(
        crate::lockfile::Lock::load(&root.join("gdam.lock"))
            .unwrap()
            .version,
        2
    );
}
fn plugin_hub() -> Server {
    let zip = addon_archive("dev/addon", json!({}));
    hub(vec![(
        "dev/addon",
        vec![
            rel(2, "v2", true, vec![asset(2, "@dev_addon.gdam.zip", &zip)]),
            rel(1, "v1", true, vec![asset(1, "@dev_addon.gdam.zip", &zip)]),
        ],
    )])
}
const PLUGIN: &str = "res://addons/@dev_addon/plugin.cfg";
fn godot_text(p: &crate::transaction::Project) -> String {
    fs::read_to_string(p.dir.join("project.godot")).unwrap()
}
#[test]
fn frozen_and_offline_installs_leave_project_godot_byte_identical() {
    use crate::{install, manifest::Manifest};
    let s = plugin_hub();
    let dir = tempfile::tempdir().unwrap();
    let p = dev_project(&dir.path().join("p"));
    let cache = dir.path().join("cache");
    let m = Manifest::parse_source(b"[addons.'dev/addon']\ntag = 'v1'\n").unwrap();
    let opts = install::Options {
        cache: cache.clone(),
        ..Default::default()
    };
    install::install(&p, &s.client(), &opts, &m).unwrap();
    assert!(godot_text(&p).contains(PLUGIN));
    // A project that keeps the plugin off: frozen restores the folder, never the entry.
    let off = "config_version=5\n[application]\nconfig/name=\"Kept off\"\n";
    for offline in [false, true] {
        fs::write(p.dir.join("project.godot"), off).unwrap();
        fs::remove_dir_all(p.dir.join("addons")).unwrap();
        let frozen = install::Options {
            cache: cache.clone(),
            offline,
            frozen: true,
        };
        install::install(&p, &s.client(), &frozen, &m).unwrap();
        assert!(p.dir.join("addons/@dev_addon/plugin.cfg").is_file());
        assert_eq!(
            fs::read(p.dir.join("project.godot")).unwrap(),
            off.as_bytes()
        );
    }
}
#[test]
fn editor_plugin_false_stays_disabled_on_add_install_and_update_but_default_enables() {
    use crate::{commands, install, manifest::Manifest};
    let s = plugin_hub();
    let dir = tempfile::tempdir().unwrap();
    let opts = install::Options {
        cache: dir.path().join("cache"),
        ..Default::default()
    };
    let p = dev_project(&dir.path().join("p"));
    p.save_manifest(&Manifest::default()).unwrap();
    let n = s.client();
    let before = godot_text(&p);
    commands::add_with_cache(&p, &n, "dev/addon@v1", false, true, &opts.cache).unwrap();
    assert_eq!(godot_text(&p), before);
    let text = fs::read_to_string(p.dir.join("gdam.toml")).unwrap();
    assert!(text.contains("editor_plugin = false"), "{text}");
    // install and update keep honouring the manifest, with and without a lock.
    let m = p.manifest().unwrap();
    install::install(&p, &n, &opts, &m).unwrap();
    assert_eq!(godot_text(&p), before);
    fs::remove_file(p.dir.join("gdam.lock")).unwrap();
    install::install(&p, &n, &opts, &m).unwrap();
    assert_eq!(godot_text(&p), before);
    commands::add_with_cache(&p, &n, "dev/addon@v2", false, false, &opts.cache).unwrap();
    assert_eq!(godot_text(&p), before);
    assert!(
        fs::read_to_string(p.dir.join("gdam.toml"))
            .unwrap()
            .contains("editor_plugin = false")
    );
    // Default: a fresh add enables the plugin; remove disables it again.
    let q = dev_project(&dir.path().join("q"));
    q.save_manifest(&Manifest::default()).unwrap();
    commands::add_with_cache(&q, &n, "dev/addon@v1", false, false, &opts.cache).unwrap();
    assert!(godot_text(&q).contains(PLUGIN));
    commands::remove(&q, &n, "dev/addon").unwrap();
    assert!(!godot_text(&q).contains(PLUGIN));
}
