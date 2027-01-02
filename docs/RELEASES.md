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
| `homesmart-android.apk` | the phone app, Android 7 or newer (phones with an ARM or x86_64 processor) |
| `install-server.sh` | the one-line installer (`deploy/linux/get.sh`) |
| `SHA256SUMS` | checksums, checked by `install-server.sh` |
| `manifest.json`, `manifest.json.sig` | version, size and SHA-256 of every file, and their Ed25519 signature: what the installed programs check before updating |

The Linux programs are built on Ubuntu 22.04 (glibc 2.35 at most, checked by the workflow), so the
ready-made server runs on Ubuntu 22.04, Debian 12 (and Raspberry Pi OS on it), Fedora 36, RHEL 10, Arch or
newer; `install-server.sh`, `install.sh` and the updater try it before installing it. On older systems
(RHEL 9, Debian 11…), build it from the sources.

ONNX Runtime (local AI vision and listening) is **not** in the Linux server: the server downloads
Microsoft's build the first time the AI is used. Linked into the program, the build shipped with the
`ort` crate needed a CPU with AVX2 and stopped the server at startup on any other ("illegal instruction"),
AI turned on or not. The workflow loads it for real and runs a small model, natively and on a simulated
CPU without AVX (`qemu-x86_64 -cpu Westmere`). To move to another version: `RUNTIME_X64` and
`RUNTIME_ARM64` in `src/vision/models.rs` (URL, size, SHA-256), and the `api-…` feature of `ort`.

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
the public key, also written to `release-key.pub`. Only the two signing jobs of a tagged release enter
that environment: no branch and no run started by hand can use the key.
Put that public key in `OFFICIAL_KEY` and commit it.

- `--resend` sends the stored key to GitHub again (secret deleted, another repository).
- Never create a second key while programs built with the first are installed: they would refuse
  every later release. A key change needs a release signed with the old key that carries the new
  public key first.
- A lost private key cannot be recovered: installed programs then have to be updated by hand once
  (`install-server.sh`, or the new zip), with a build that holds a new key.

## The Android key (once)

Android only installs an update signed with the same key as the app already on the phone. That key is
separate from the release key; on the maintainer's Windows PC, with a JDK (17 or newer):

```powershell
powershell -ExecutionPolicy Bypass -File mobile\android\signing-key.ps1 -Create        # once
powershell -ExecutionPolicy Bypass -File mobile\android\signing-key.ps1 -CopyPassword  # for the password manager
powershell -ExecutionPolicy Bypass -File mobile\android\signing-key.ps1 -Send          # GitHub CLI signed in
```

- `-Create` makes `homesmart-android.p12` (RSA 4096) in `Documents\HomeSmart-cle-Android`, open to your
  account only, and its random password, encrypted by Windows for your account and never printed. The
  SHA-256 of its certificate, which is public, goes to `mobile/android/signing-cert.sha256`: commit it.
- **Back up both**: the `.p12` file on another disk, the password (`-CopyPassword`) in a password
  manager. The encrypted password file is useless on another PC. If the key is lost, everyone has to
  uninstall the app before installing a version signed with a new one.
- `-Send` puts them in the secrets `HOMESMART_ANDROID_KEYSTORE` and `HOMESMART_ANDROID_PASSWORD` of the
  `release` environment, restricted to tags `v*`.

To check an APK: `apksigner verify --print-certs homesmart-android.apk` must show that same SHA-256.

There is no iPhone app in the releases: Apple requires a paid developer account
([mobile/README.md](../mobile/README.md#iphone)).

## Publishing a version

1. Set the version in `Cargo.toml` (`version = "0.3.1"`), `deploy/linux/arch/PKGBUILD` and `mobile/pubspec.yaml`
   (`version: 0.3.1+301`; the number after `+` is major × 10000 + minor × 100 + patch, the workflow
   checks it), say what is new in `docs/notes/0.3.1.md` (put at the top of the release's page), commit, push to
   `main`.
2. Tag it and push the tag:

   ```bash
   git tag v0.3.1
   git push origin v0.3.1
   ```

3. The **Release** workflow (`.github/workflows/release.yml`) checks that the tag matches
   `Cargo.toml` and `mobile/pubspec.yaml`, builds the web app (job `web`), which the servers carry (a server
   without it, or with another version, does not compile there), runs the server tests, builds the four
   archives (Linux x86_64 and ARM, Windows, Linux client) and the Android app, signs the latter (job `android-sign`:
   the certificate must be the one of `signing-cert.sha256`), writes `SHA256SUMS` and `manifest.json` (job
   `manifest`, without the key), installs
   the server for real with `install-server.sh` and these files on four new machines, Ubuntu 24.04
   on x86_64 and ARM, 22.04 and 26.04 (job `install`: service, ufw, fail2ban, update over it, time zone, a
   server that does not start, the questions answered in a terminal, nginx, Apache), signs
   the manifest (job `sign`), verifies the signature with
   the key built into the programs it just made (a release that its own programs would refuse is
   never published), then creates the GitHub release with every file and the notes.

   The chain is kept short: no third-party action (Rust comes from the `rustup` already on GitHub's
   machines, Flutter from its repository), GitHub's own actions pinned by commit, no build cache, and
   each key only reaches its signing job, which runs nothing built in the workflow: the system's
   `openssl` and Android's `apksigner` sign.

A run started by hand (Actions › Release › Run workflow) builds and checks everything without
publishing: the files are attached to the run. That is the way to try a change to the workflow. It has no
access to the keys: the manifest is not signed, and the APK carries a throwaway key (to try on a phone
without HomeSmart, then uninstall).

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
- **Phone app**: by hand, the new `homesmart-android.apk` over the old one; Android checks its signature.
- On servers and PCs, nothing is ever installed that is not newer than what runs, or that is not signed by the release
  key; `HOMESMART_UPDATE_URL` points the programs at a mirror (or a local copy, for tests) without
  changing that.
