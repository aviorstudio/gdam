<!-- Generated from private documentation source. Do not edit directly. Source SHA256: b7ad53a7f7418ac9e35f83b83c41d286218fd5a44d060e12ef792b09d2461344 -->

# gdam

gdam is the Godot Addon Manager.

Use it to install, link and remove Godot addons straight from GitHub Releases. gdam talks only to GitHub: there is no registry server. By default it accepts only [immutable releases](https://docs.github.com/en/code-security/supply-chain-security/understanding-your-software-supply-chain/immutable-releases).

## Install The CLI

Linux and macOS (x86_64 or arm64), using prebuilt binaries:

With curl:

```sh
curl -fsSL https://gdam.dev/install | sh
```

Or with mise:

```sh
mise use --global github:aviorstudio/gdam@latest
```

## CLI Usage

From a Godot project:

```sh
gdam init
gdam add owner/repo
gdam install
```

An addon is identified by its GitHub repository, `owner/repo`. Its files are
installed at `addons/@owner_repo` (for example `res://addons/@aviorstudio_gd-audio`).
The older `@owner/repo` spelling is still read everywhere and is rewritten to
`owner/repo` whenever a command updates `gdam.toml`.

Install an exact, case-sensitive GitHub Release tag:

```sh
gdam add owner/repo@Release-1
```

Without a tag, gdam picks the newest published, non-draft, non-prerelease
GitHub Release that carries the addon's asset and is acceptable under the
immutability rule below. Releases without that asset (for example a monorepo's
`cli-v*` releases) are skipped. Exact tags may select prereleases. Tags are
opaque: `v1.2.3` and `1.2.3` are different, and may contain Git ref characters
including `/` (tags cannot contain `@`).

Remove an addon:

```sh
gdam remove owner/repo
```

Link a local addon while developing it:

```sh
gdam link owner/repo /path/to/addon
gdam unlink owner/repo
```

Check your installed CLI version:

```sh
gdam --version
```

## Immutable releases

gdam refuses a release whose GitHub `immutable` flag is not true:

```
aviorstudio/gd-audio@v0.0.2 is not an immutable GitHub release. Enable immutable
releases in the repository settings and publish a new tag, or set `mutable = true`
for this addon.
```

To accept a mutable release anyway, opt in per addon:

```sh
gdam add owner/repo@tag --mutable
```

```toml
[addons."owner/repo"]
tag = "v1.0.0"
mutable = true
```

Dependencies inherit nothing. A dependency pulled in by another addon must itself
be immutable unless your `gdam.toml` lists it with `mutable = true`. When a
dependency is refused, the error names the exact command to run, for example
`gdam add owner/dependency@v1.0.0 --mutable`; the entry pins that tag in your
project, and the opt-in applies to every tag of that addon.

## Release assets

gdam installs the release asset named `@owner_repo.gdam.zip` when the release has
one, otherwise `@owner_repo.zip` (for `owner/repo`; matched case-insensitively).
Other assets are ignored. The archive holds the addon files at its root,
including `plugin.cfg`.

## Environment

| Variable                  | Purpose                                                                           |
| ------------------------- | --------------------------------------------------------------------------------- |
| `GITHUB_TOKEN`, `GH_TOKEN` | Optional GitHub token, sent as a bearer token to avoid rate limits (needed for private repositories) |
| `GITHUB_API_URL`          | GitHub API base url, defaults to `https://api.github.com` (set by GitHub Actions and GitHub Enterprise) |

gdam works unauthenticated when no token is set. It ships no credentials of its own.

## Project Files

`gdam init` creates a `gdam.toml` file in a Godot project. Each
dependency stores its exact Release tag in a `tag` field.
`gdam add`, `gdam remove`, and `gdam install` keep the manifest in sync with
installed addons under `res://addons/`.

Local development links are tracked separately with `gdam.link.toml`, so a project can use an unpublished local addon without changing the published dependency manifest.

Project manifests and local links use TOML. Published packages carry a generated `gdam.json`; `gdam.lock` records resolved identities, while transaction journals protect interrupted installation and recovery. These files have distinct purposes. Source configuration is never imported or rewritten as a side effect of a read.

```toml
package = "addon"

[addons."aviorstudio/gd-session"]
tag = "v0.0.1"
# mutable = true   # accept a release that is not an immutable GitHub release
```

Do not copy credentials into tracked source files.

## Editor plugins

An addon whose archive has a `script` entry in `plugin.cfg` is an editor plugin.
`gdam add`, `gdam update` and a full `gdam install` (one that resolves, not
`--frozen-lockfile` or `--offline`) enable it by adding its `plugin.cfg` to
`[editor_plugins]` in `project.godot`. To keep an addon's plugin off, set
`editor_plugin = false` on its `gdam.toml` entry, or add it with
`--no-editor-plugin`:

```sh
gdam add owner/repo@tag --no-editor-plugin
```

```toml
[addons."owner/repo"]
tag = "v1.0.0"
editor_plugin = false   # never enable this addon's editor plugin
```

gdam never enables a plugin whose entry says `false`; it does not disable one
that is already enabled, so remove the `project.godot` entry yourself in that
case. A later `gdam add` or `update` of the same addon keeps the option unless
you change `gdam.toml`. The option applies to project entries only: a plugin
addon installed purely as another addon's dependency is enabled by default, so
list it in `gdam.toml` with `editor_plugin = false` to keep it off.

`gdam install --frozen-lockfile` and `gdam install --offline` restore addon
folders only. They never modify `project.godot`, even when the lock marks an
addon as an editor plugin that the project has not enabled. `gdam remove`
always disables the addon's plugin entry (the addon is leaving the project).
`gdam.lock` is unchanged: it records the archive's `editor_plugin` fact, and the
manifest option is applied at install time, so it cannot make a lock stale.

## Dependencies

An addon can depend on other addons. Its release archive ships a `gdam.toml` (or
the older `gdam.json`) at its root naming the exact tag of each addon it needs,
for example `{ "addons": { "aviorstudio/gd-session": { "tag": "v0.0.1" } } }`
(`@owner/repo` keys are still read). `gdam install` reads these declarations from
the verified archives, works out the whole set before installing anything, and
installs every release in it. Each dependency must satisfy the immutability rule.

A Godot project has one `addons/` directory and one global class namespace,
so one copy of an addon normally serves everyone: it is installed at
`addons/<owner_addon>` (hoisted). When exact pins disagree, the project's own
pin takes that address and a consumer that pinned a different tag gets its own
copy nested inside its directory, at `addons/<consumer>/.gdam/<owner_addon>`,
with fresh script UIDs. Nothing errors on a disagreement; `gdam install`
prints where each nested copy went and which addon asked for it.

An addon reaches its dependencies only through the file gdam generates for it,
`.gdam/deps.gd`, never by a hard-coded `res://addons/...` path, because the
address differs between the hoisted and nested cases:

```gdscript
const Deps = preload("../.gdam/deps.gd")

func make_adapter():
	return Deps.GdSession_credential_adapter.new()
```

`deps.gd` holds a `PATHS` dictionary (addon name to its `res://` directory) and
one `preload` constant per dependency script, named `<Addon>_<path>` with the
owner and a leading `src/` dropped: `GdSession_credential_adapter` for
`aviorstudio/gd-session`'s `src/credential_adapter.gd`. It is rewritten on
every install and must not be committed by the consuming project or shipped in
a release asset.

Two rules make a nested second copy possible. An addon that others depend on
declares no `class_name`: Godot registers class names project-wide, so a second
copy would fail to load, and such a release is a poor dependency. And an object that crosses an addon boundary (a credential adapter
a game hands to gd-clerk, say) is matched by its methods, not by `is` against
the dependency's class, because the game and the addon may hold different
copies of that class.

In an addon's own repository, `package = "addon"` in the project's `gdam.toml`
names the addon's source directory. `gdam install` then checks the directory's
own `gdam.toml` against the project's pins (they must name the same tags) and
writes `addon/.gdam/deps.gd` there, so the addon under development reaches its
dependencies exactly as an installed copy does.

## ## The lock file

`gdam.lock` (format 2) records what the project's pins resolved to: every release
in the set (keyed `owner/repo@tag`), its GitHub release id, tag commit, asset id,
asset name and SHA-256 digest, whether it was accepted as `mutable`, its
dependencies, and every path it was installed to with the declaration that asked
for it. `gdam add`, `gdam update` and `gdam remove` resolve and rewrite it.
`gdam install` installs from the lock alone when it still answers `gdam.toml`
(same pins, same `mutable` opt-ins), making no GitHub API calls, and verifies every
download against the locked digest before extracting a byte. When `gdam.toml` has
changed it re-resolves and rewrites the lock; `gdam install --frozen-lockfile`
fails instead, which is what CI should run. Frozen installs change only addon folders, never `project.godot`. Commit the lock.

A format 1 lock (from the registry-based gdam 0.2) is refused by `--frozen-lockfile`
and upgraded by a plain `gdam install`.

Updates verify every required download before replacing installed addons. A failed operation restores the prior manifest, lock and addon tree. An interrupted operation is recovered automatically before the next modifying command, including `gdam install`. Keep the generated `.gdam-state/` directory local; it contains the operation lock and recovery backups and ignores its own files in Git. Do not remove it while an operation or recovery is in progress.

Verified downloads populate a digest-addressed archive cache.
Use `gdam install --cache-dir /path/to/cache` to fill an explicit cache
while online, then `gdam install --offline --cache-dir /path/to/cache` to restore
from it without contacting GitHub. Offline mode requires a
matching frozen lock and rechecks every archive digest; a missing, modified or
linked cache entry fails. It cannot discover newer releases or verify current
remote release metadata.

`gdam update owner/repo@<tag>` moves one pin and re-resolves; it is the same
command as `gdam add`.

## Publishing addons

Publish a GitHub Release with the asset described under Release assets, and turn
on immutable releases in the repository settings so consumers can install it
without opting in. There is no registry and no publish command.

## Download integrity and limits

For the selected release gdam reads GitHub's release and asset metadata, downloads
the asset through its asset-id endpoint and verifies the bytes against the asset
`digest` GitHub reports (`sha256:...`); the digest is pinned in the lock and later
installs refuse different bytes. An asset with no digest is accepted only for an
addon marked `mutable = true`, and is then pinned by the digest gdam computes on
first download. Truncation, size and archive-layout drift fail closed.

API requests time out after 30 seconds and response bodies are limited to 4 MiB.
Asset downloads time out after two minutes, follow at most five redirects, and are
limited to 128 MiB. Authorization is removed on cross-origin redirects. Extraction
rejects absolute paths, `..` traversal, backslashes, and symlinks; it permits at
most 10,000 entries and 512 MiB total uncompressed content. Archives must contain
`plugin.cfg` at the archive root.

## License

MIT.

## Contributor verification

`mise.toml` pins Akros and the contributor tools. `akros.toml` declares the repository checks and dependency update policy.

```sh
mise run help
mise run setup
mise run build
mise run test
```

`mise run help` works offline before setup. `mise run setup` prepares the pinned tools and locked dependencies. `mise run build` compiles the executable, packages the native archive and verifies its source and output identity. `mise run test` runs lint, deterministic native unit tests, security checks and the declared integration journeys against those verified artifacts. Run build again after changing source; tests do not install tools or build missing shipping artifacts.

Use `mise run fmt` to apply formatting, `mise run test:lint`, `mise run test:unit`, `mise run test:security` or `mise run test:integration` to select a group, and `mise run clean` to remove the declared generated outputs. The verified executable and its source checksum are written to `.artifacts/build`.

The verified executable is `.artifacts/build/gdam` (`gdam.exe` on Windows). CI retains Linux, macOS and Windows builds for both x86_64 and arm64. Published Linux binaries use musl, and Windows binaries include the C runtime. Release archives include checksums and source-workflow build provenance. Current native journeys verify transactional recovery, interrupted installs, concurrent locking, frozen resolution and offline addon installation.

## Machine results and project settings

Use `gdam --json COMMAND [arguments]` for one versioned JSON result. Successful project mutations return the resulting manifest and project root. Progress and diagnostics use stderr; invalid use exits 2 and failed operations exit 1. Help and version succeed.

`gdam.toml` and `gdam.lock` remain project-local. Installation honors the existing platform cache directory; `install --cache-dir DIR` overrides it. Machine mode changes presentation, preserving transaction recovery, file ownership, dependency resolution and frozen/offline behavior.
