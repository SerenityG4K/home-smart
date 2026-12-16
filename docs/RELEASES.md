# Releases

How a version of HomeSmart is built, signed and published, and how the installed programs update
themselves from it. For installing a server, see [SERVER.md](SERVER.md); for the desktop client,
the README.

## What a release holds

| File | For |
|---|---|
| `homesmart-server-linux-x86_64.tar.gz`, `homesmart-server-linux-aarch64.tar.gz` | the server, its CLI, `install.sh` and its templates (systemd units, `homesmart-admin`, logrotate, fail2ban), `SERVER.md` |
| `homesmart-windows-x86_64.zip` | the desktop client, the local server and the CLI for Windows, with `DirectML.dll` |
| `homesmart-client-linux-x86_64.tar.gz` | the desktop client for Linux |
| `install-server.sh` | the one-line installer (`deploy/linux/get.sh`) |
| `SHA256SUMS` | checksums, checked by `install-server.sh` |
| `manifest.json`, `manifest.json.sig` | version, size and SHA-256 of every file, and their Ed25519 signature: what the installed programs check before updating |

The server is built on Ubuntu 24.04: ONNX Runtime (local AI vision), linked into it as shipped by
its authors, needs a recent C and C++ library (glibc 2.39, GLIBCXX 3.4.31, checked by the workflow). So the
ready-made server runs on Ubuntu 24.04, Debian 13 (and Raspberry Pi OS on it), Fedora 40, RHEL 10, Arch or newer;
`install-server.sh` and the updater try it before installing it. On older systems (Debian 12,
RHEL 9…), build it from the sources. The desktop client for Linux, which does not run the AI, is
built on Ubuntu 22.04.

## The release key (once)

The installed programs only accept a manifest signed by the release key; its public half is built
into them (`OFFICIAL_KEY` in `src/update.rs`). On the maintainer's PC, with the GitHub CLI signed in:

```bash
homesmart-cli release keygen
```

It creates the Ed25519 key, stores the private key **encrypted on this PC** (next to the
configuration: `release-key.json`, DPAPI on Windows, Secret Service on Linux; keep a backup of that
file with the same account), creates the GitHub environment `release` restricted to tags `v*`, puts
the key in its secret `HOMESMART_RELEASE_KEY` through `gh secret set` (never printed), and prints
the public key, also written to `release-key.pub`. Only the job that signs a tagged release enters
that environment: no branch and no run started by hand can use the key.
Put that public key in `OFFICIAL_KEY` and commit it.

- `--resend` sends the stored key to GitHub again (secret deleted, another repository).
- Never create a second key while programs built with the first are installed: they would refuse
  every later release. A key change needs a release signed with the old key that carries the new
  public key first.
- A lost private key cannot be recovered: installed programs then have to be updated by hand once
  (`install-server.sh`, or the new zip), with a build that holds a new key.

## Publishing a version

1. Set the version in `Cargo.toml` (`version = "0.2.0"`), commit, push to `main`.
2. Tag it and push the tag:

   ```bash
   git tag v0.2.0
   git push origin v0.2.0
   ```

3. The **Release** workflow (`.github/workflows/release.yml`) checks that the tag matches
   `Cargo.toml`, runs the server tests, builds the four archives (Linux x86_64 and ARM, Windows,
   Linux client), writes `SHA256SUMS` and `manifest.json` (job `manifest`, without the key), signs
   the manifest (job `sign`, the only one in the `release` environment), verifies the signature with
   the key built into the programs it just made (a release that its own programs would refuse is
   never published), then creates the GitHub release with every file and the notes.

   The chain is kept short: no third-party action (Rust comes from the `rustup` already on GitHub's
   machines), GitHub's own actions pinned by commit, no build cache, and the key only reaches the
   signing job, which runs nothing built in the workflow: the system's `openssl` signs.

A run started by hand (Actions › Release › Run workflow) builds and checks everything without
publishing: the files are attached to the run. That is the way to try a change to the workflow.

To check a release by hand:

```bash
homesmart-cli release verify            # the latest release online, with the key of this program
homesmart-cli release verify ./dist     # a folder with manifest.json, its signature and the files
```

## How the programs update

- **Server** (installed by the script): checked daily; installed from the web page, at night if
  turned on, or with `sudo homesmart-admin update`, by the root service `homesmart-update`, which
  keeps the previous version and puts it back if the new one does not stay up. Details:
  [SERVER.md, "Updates"](SERVER.md#updates).
- **Desktop client**: checked 20 s after start, then daily; a banner offers the new version. The
  client downloads its archive, checks it against the signed manifest, replaces its files (the old
  ones are kept as `.old` until the next start; if one replacement fails, everything is put back),
  restarts the server of this PC when it comes from the same folder (with the **Sécurité** right),
  then starts again. Both steps are written to the server's journal.
- Nothing is ever installed that is not newer than what runs, or that is not signed by the release
  key; `HOMESMART_UPDATE_URL` points the programs at a mirror (or a local copy, for tests) without
  changing that.
