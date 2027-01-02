# HomeSmart server

HomeSmart is split in two:

| Program | Runs on | Does |
|---|---|---|
| `homesmart-server` | a Linux machine that stays on (Debian / Ubuntu, RHEL / Rocky / Alma / Fedora, Arch); Windows works too | everything: Tuya / TP-Link devices, vacuums, cameras, local AI, schedules, safeguards, the log, the encrypted secrets, the accounts |
| `homesmart` | your PC (Windows / Linux) | nothing but display: it signs in to the server with an account, shows the house and sends your commands. No device, key or password is kept on it |

The server speaks **HTTPS only** (a plain HTTP connection is cut without a reply, and logged), on port
**8130** by default. It also serves a **web administration page** at `https://<server>:8130/admin`, and
the **web app** at `https://<server>:8130/app/` (`/` leads to it once the first configuration is done).

First start: account **admin / admin**. Both the client and the web page show a permanent warning
until you change it, and **admin / admin is refused from the Internet** (only accepted from your
local network) as long as it is in use. The web page then guides the **first configuration**: your
identifier and password, **two-factor authentication** (6-digit codes from a phone app; without it an
account is refused from the Internet), and the Internet access.

## External dependencies

| Need | Debian / Ubuntu | RHEL / Rocky / Alma / Fedora | Arch |
|---|---|---|---|
| systemd ≥ 250 (for `systemd-creds`; older works with a root-only key file) | built in (Debian 12, Ubuntu 24.04; 22.04 has 249) | built in (RHEL 9, Fedora) | built in |
| CA certificates | `ca-certificates` | `ca-certificates` | `ca-certificates` |
| H.265 cameras, recordings export (optional) | `ffmpeg` | `ffmpeg` (RPM Fusion; RHEL: EPEL + RPM Fusion) | `ffmpeg` |
| Firewall ban after repeated failed logins (optional) | `fail2ban` | `fail2ban` (EPEL on RHEL) | `fail2ban` |
| Internet access through a reverse proxy (optional) | `nginx` or `apache2` | `nginx` or `httpd` + `mod_ssl` | `nginx` or `apache` |
| Let's Encrypt certificate (optional) | `certbot` | `certbot` (EPEL on RHEL) | `certbot` |
| To build: Rust ([rustup](https://rustup.rs)), a C/C++ compiler | `build-essential pkg-config` | `gcc gcc-c++ make` | `base-devel` |

`install.sh` installs what your answers need: `ca-certificates` always; `ffmpeg`, `fail2ban`, and
nginx or Apache with `certbot` and `openssl` when you choose them.

**Local AI** (optional, turned on camera by camera from a client): nothing to install by hand. The first
time, the server downloads its models and ONNX Runtime, the library that runs them (11 MB, from
Microsoft's releases on github.com), each checked against its SHA-256, into `/var/lib/homesmart`. Any
64-bit processor will do, with or without AVX2; it is slower without. No Internet on the machine, or
another processor: put `libonnxruntime.so` (1.31 or newer) somewhere the service can read and set
`HOMESMART_ONNXRUNTIME=/path/libonnxruntime.so` in the service (`sudo systemctl edit homesmart`).

**Home Assistant integrations** (optional, installed from a client: Maison › « + »): nothing to
install by hand. The server downloads its own Python and Home Assistant's core from github.com and
pypi.org into `/var/lib/homesmart/homeassistant` (about 700 MB; 200 MB of memory while it runs), then
each integration's library when you add it. It runs as a child of the service, with the same
hardening: no web page of its own, no Bluetooth (`RestrictAddressFamilies`), no other hardware than the
USB radio sticks the service itself may open.
Its updates are separate from the server's: checked once a day on pypi.org, installed only when you ask
from a client (or after a server update that expects a newer version), without root. The previous version
stays on disk until the next update so you can go back to it (up to twice the space), along with an
encrypted copy of its data (`homesmart.integrations-before.json`).

## Installation procedure, in short

1. **Run the one-line installer** on the server, as root:

   ```bash
   sudo sh -c "$(curl -fsSL https://github.com/SerenityG4K/home-smart/releases/latest/download/install-server.sh)"
   ```

   It downloads the server of the latest release for this machine (x86_64 or 64-bit ARM), checks it
   against the release's `SHA256SUMS`, makes sure it runs here (C library 2.35 or newer: Ubuntu 22.04,
   Debian 12, Fedora 36, RHEL 10, Arch…), then runs its `install.sh`, which asks its questions
   (access, domain, FFmpeg, fail2ban, time zone…), checks that the server answers, and prints the
   address of the web administration page and the certificate fingerprint. Without questions: the same
   command followed by `install --yes [options]` (the options of `install.sh`, below). Written this way
   rather than `curl … | sudo sh`, which the installer of 0.3.1 and older does not survive on Ubuntu 26.04:
   it stops at the first question, or after the summary with `--yes`, before it has changed anything.
   Elsewhere (other processors, older systems), build the programs from the sources (next section) and run
   `sudo deploy/linux/install.sh target/release/homesmart-server target/release/homesmart-cli`.
2. **Open the web page** at that address. Compare the fingerprint the browser shows with the one
   printed, sign in with admin / admin and follow the **first configuration guide**: your password,
   two-factor authentication, Internet access.
3. **Connect the clients** (desktop, mobile) with the same address and account; they ask for the
   6-digit code after the password.
4. **Later**: the listening address, the port and the certificate can be changed in the page
   (**Réseau**, applied by a restart of a few seconds); changing the Internet access (direct, nginx, Apache), the
   domain, Let's Encrypt or the firewall is done by running the installer again, which offers to
   reconfigure.
5. **Updates**: from the page (**Serveur** section), automatically at night if you turn it on, or
   `sudo homesmart-admin update` (see "Updates" below).

## Build

The server is built without the desktop interface (no graphics or sound libraries needed):

```bash
cargo build --release --no-default-features --features server --bin homesmart-server --bin homesmart-cli
```

For a Raspberry Pi / ARM board: the same on the board, or cross-build for `aarch64-unknown-linux-gnu`.

## Install

### With the script (any of the three families)

```bash
sudo deploy/linux/install.sh target/release/homesmart-server target/release/homesmart-cli
```

It asks its questions in the terminal (in French when the system is, otherwise in English; Enter
keeps the proposed answer):

1. **Already installed?** Update (keep the settings) or reconfigure the access. Data and accounts are
   kept either way.
2. **Access**: the home network only (`https://<machine>:8130`); the Internet too **straight on
   port 8130**, **through nginx** or **through Apache**, with a Let's Encrypt certificate; or behind a proxy you already run
   (`127.0.0.1:8130`).
3. With direct access: the **domain name** (its DNS at Cloudflare; your box must forward TCP port 8130 to
   this machine, nothing else), your Cloudflare token, an optional e-mail, **your acceptance of the Let's
   Encrypt terms**. See [Direct access](#direct-access-one-port-no-web-server).
   With nginx / Apache: the **domain name** (it shows where its DNS points: your box must forward
   ports 80 and 443 to this machine), an optional e-mail for expiry notices, **your acceptance of the
   Let's Encrypt terms**, and whether the server stays reachable directly on the home network
   (port 8130, handy when the box cannot loop back to its own public address).
4. FFmpeg, fail2ban (proposed with Internet access), the firewall when ufw or firewalld is active (two
   questions: the web page's ports, then the ports where the **devices of the house** announce
   themselves; never opened without `--open-firewall` when there are no questions, see "Firewall"
   below), and an optional **export file to import** (e.g. from your Windows PC, see below).
5. Optionally, a **folder for the cameras' recordings**, on another disk for instance (see "Camera
   recordings" below).
6. The **time zone of the house**, only when the machine is on UTC time, as servers often are: the
   programmes would run an hour or two off (see "Time zone" below).
7. A summary, then a confirmation.

Before the first question, the script runs the server once (`--version`): on a machine where it cannot
run (missing processor instructions, C library too old), it says so and stops there, nothing changed.
If **fail2ban is already on the machine**, it asks before adding the HomeSmart rule to it, and the summary
says so; refused (or `--no-fail2ban`), the rule is not put back by later updates.

In a terminal, a **progress gauge** then stays at the bottom of the window: percentage, current step,
time spent. The full output of the commands goes to `/var/log/homesmart-install.log` meanwhile; if one of
them fails, its last lines are shown. `--plain` turns the gauge off and shows everything as it comes, as
happens by itself in a script, a pipe or a package.

"Installed and started" is printed only once the server has stayed up and answered on its port for a few
seconds. If it stops instead, the script shows its last messages, says why when systemd knows it, and
ends with an error (an update from the web page then puts the previous version back).

With nginx / Apache it installs the web server and certbot, writes the virtual host (HTTP on port 80
for the Let's Encrypt challenge and a redirection, HTTPS on 443 to `https://127.0.0.1:8130` with the
server's certificate pinned, WebSocket included), gets the certificate (`certbot certonly --webroot`,
renewed by certbot's timer, which then reloads the web server), allows the proxy under SELinux, and
sets `public_url`. Choosing another access later removes the virtual host it wrote before. Settings
made in the web page (`/var/lib/homesmart/server.web.json`: listening address, certificate, public
address, trusted proxies) are reset when you reconfigure, except "first configuration done"; an
update keeps them.

Without questions (scripts, provisioning): `--yes` plus options, e.g.

```bash
sudo deploy/linux/install.sh ./homesmart-server --yes                          # update, or home network
sudo deploy/linux/install.sh ./homesmart-server --yes --access nginx --domain maison.example.com \
     --email me@example.com --agree-tos --with-fail2ban --open-firewall
```

Options: `--access lan|direct|nginx|apache|proxy`, `--domain`, `--dns-token-file`, `--email`, `--agree-tos`, `--lan-too` /
`--no-lan`, `--listen ADDR`, `--with-ffmpeg`, `--with-fail2ban` / `--no-fail2ban`, `--open-firewall`,
`--import FILE`, `--recordings DIR`, `--timezone ZONE`, `--reconfigure`, `--lang fr|en`, `--yes`, `--plain`, `--package` (`--help` lists them).

It creates:

- the system user `homesmart` (no shell, no home);
- `/etc/homesmart` (0750, settings `server.json` and the data key);
- `/var/lib/homesmart` (0700, devices configuration, encrypted secrets, accounts, certificate, AI models);
- `/var/log/homesmart` (connection log, rotated weekly by logrotate);
- the **data key**, encrypted by `systemd-creds` (bound to the TPM2 chip when there is one, otherwise
  to the machine key, readable by root only) and handed to the service only;
- the hardened unit `homesmart.service` (no privileges, read-only system, nothing but its folders);
- `homesmart-admin` (see below);
- the fail2ban filter and jail, if fail2ban is installed and you did not refuse them.

A Zigbee or Z-Wave USB stick needs nothing more: plug it in, then Maison › « + » › Zigbee or Z-Wave in
a client.

It starts the service and prints the address of the **web administration page** and the
**certificate fingerprint**. It opens the firewall only when you say so; otherwise it prints the
command (`ufw allow 8130/tcp` or `firewall-cmd …`).

#### Firewall

Only when ufw or firewalld is active (`sudo ufw status`, `sudo firewall-cmd --state`; Fedora and RHEL
turn firewalld on by themselves, Ubuntu and Debian leave ufw off):

| Port | For | Opened by the script |
|---|---|---|
| TCP 8130 (80 and 443 with nginx / Apache) | the web page and the clients | yes, if you agree |
| UDP 6666, 6667, 7000 | Tuya devices announcing themselves; closed, they are never found | yes, if you agree, from the home network only |
| UDP 5353 (mDNS) | Matter devices, and many brands through the Home Assistant integrations | same |
| TCP 1883 | HomeSmart's own MQTT server, if you turn it on | no |

On a server already installed, run the one-line installer again: it asks the question if the devices are
not heard yet (without questions: the same command followed by `install --yes --open-firewall`). By hand,
for a home network in 192.168.x.x:

```bash
# ufw
sudo ufw allow proto udp from 192.168.0.0/16 to any port 5353,6666,6667,7000
sudo ufw allow proto tcp from 192.168.0.0/16 to any port 1883      # MQTT server only
# firewalld (one line per port)
sudo firewall-cmd --permanent --add-rich-rule='rule family="ipv4" source address="192.168.0.0/16" port port="6667" protocol="udp" accept'
sudo firewall-cmd --reload
```

Cameras, TP-Link devices and vacuums are found by a request the server broadcasts, whose answers a strict
firewall may drop: if one is missing from the list, add it by its address.

#### Time zone

The programmes (a heater at 6:30, a lamp at 22:00) follow the clock of the **server**, not the
phone's or the PC's. On a machine in UTC, give the service the time zone of the house; the clock of the
machine itself is left alone:

```bash
sudo homesmart-admin timezone                  # the one it follows now
sudo homesmart-admin timezone Europe/Paris     # restarts the service, a few seconds
sudo homesmart-admin timezone system           # back to the machine's
```

The installer does the same with its question or `--timezone Europe/Paris`
(`/etc/systemd/system/homesmart.service.d/timezone.conf`), and keeps it afterwards, as well as a `TZ` you
set yourself in another file. The desktop client warns, on its Programmes page, when the server and the PC
are not in the same time zone.

#### Camera recordings

Off by default. From a client (a camera's settings), you turn recording on camera by camera, continuously
or on events, and set the **space reserved** for all of them, in GB: the oldest video is erased when it
is full. The server always leaves 2 GB free on the disk.

They go to `/var/lib/homesmart/footage` (0700, plain `.mp4` files, not encrypted). The service can write
in its own folders only, so **another disk** has to be opened to it by the installer, not from a client:

```bash
sudo deploy/linux/install.sh ./homesmart-server --yes --recordings /mnt/videos   # → /mnt/videos/homesmart
sudo sh -c "$(curl -fsSL https://github.com/SerenityG4K/home-smart/releases/latest/download/install-server.sh)" install --yes --recordings /mnt/videos
```

- The disk must be mounted (under `/mnt`, `/srv`, `/media`…; `/home` is hidden from the service). Only the
  subfolder `homesmart` is created and given to the service; the rest of the disk is left alone.
- What was already recorded stays in the old folder: move it yourself if you want to keep it.
- If the disk is missing at startup, nothing is recorded and the clients say so. Once it is mounted
  again: `sudo systemctl restart homesmart`.
- `--recordings default` goes back to `/var/lib/homesmart/footage`; updates keep your choice
  (`/etc/systemd/system/homesmart.service.d/recordings.conf`).
- `ffmpeg` (4.4 or newer, as packaged by Ubuntu 22.04) is needed to play recordings back in the
  clients and to export them, not to record.

### With a package

```bash
# Debian / Ubuntu (cargo install cargo-deb)
cargo build --release --no-default-features --features server --bin homesmart-server --bin homesmart-cli
cargo deb --no-build && sudo apt install ./target/debian/homesmart-server_*.deb
# RHEL / Rocky / Alma / Fedora (cargo install cargo-generate-rpm)
cargo generate-rpm && sudo dnf install ./target/generate-rpm/homesmart-server-*.rpm
# Arch
cd deploy/linux/arch && makepkg -si
```

The package runs `/usr/share/homesmart/install.sh --package --yes` after installing (same steps,
binaries in `/usr/bin`, home network access; its dependencies come with the package). For the
questions (nginx / Apache, Let's Encrypt…): `sudo /usr/share/homesmart/install.sh --package
--reconfigure`. Removing it stops the service and keeps your
data. The package needs at least the C library of the machine that built it: build it on the oldest
release you install it on (or on that machine).

## First configuration (web page)

Open the address printed by the installer, e.g. `https://192.168.1.10:8130/admin` (or
`https://maison.example.com/admin` behind nginx / Apache). With the self-signed certificate the
browser warns once: compare the fingerprint it shows with the one printed by the installer
(`sudo homesmart-admin fingerprint`). Sign in with **admin / admin**: a three-step guide opens. Each
step can wait ("Later") and stays available further down the page afterwards.

1. **Identifier and password**: keep `admin` or choose another identifier, and a real password
   (10 characters at least). Until then the red banner stays.
2. **Two-factor authentication**: confirm your password, scan the QR code with an authenticator app (Aegis or 2FAS, free and
   open source; Google or Microsoft Authenticator, Bitwarden…), or type the key shown under it, then
   type the 6-digit code it displays. You then get **10 recovery codes**, shown once (download them
   as a text file and keep them away from the phone): each one replaces a code once if the phone is
   lost. From then on, every sign-in with a password asks for a code: web page, desktop client,
   mobile app. Resuming a session ("stay connected") does not. **An account without two-factor
   authentication is refused from the Internet** (it still works from the home network), and so are
   its sessions opened at home: they cannot be used from outside either. From the Internet, every
   refusal reads the same (wrong password, unknown account, admin / admin, account without two-factor
   authentication): the answer never tells whether the password was right. A right password followed
   by a wrong code is an alert in the log each time (the password is known to someone); after
   **10 wrong codes in 24 h the account is locked** for 1 h, then twice as long at each new wrong
   code (24 h at most), whatever the addresses they come from; open sessions keep working.
3. **Internet access**: what the installer set up (listening address, certificate, proxy), a
   checklist (password changed, two-factor authentication, fail2ban, proxy), and the **public
   address** and **trusted proxies**, applied at once. Changing the trusted proxies asks for your
   password (and code) again. Changing the proxy (nginx / Apache) or the domain is the installer's
   job: rerun it, it offers to reconfigure.

Lost phone and no recovery code left: `sudo homesmart-admin reset-admin` on the server puts the
administrator back to admin / admin **without** two-factor authentication, and closes its sessions.

## First connection of a client

1. On the PC, start `homesmart` (the client) and enter the server address, e.g.
   `https://192.168.1.10:8130`, identifier `admin`, password `admin`.
2. The client shows the **certificate fingerprint** of the server: compare it with the one printed by
   the installer (or `sudo homesmart-admin fingerprint`). Same: accept. The client remembers it and
   refuses any other certificate afterwards (red warning if it ever changes).
3. Change the identifier and password right away if the web page guide has not done it: **Sécurité**
   (Security) page, or the web page `https://<server>:8130/admin`. At least 10 characters. Your
   other sessions are closed.
4. Two-factor authentication on: after the password, the client asks for the 6-digit code (or a
   recovery code). It is set up in the web page only.

A client whose server runs on the same machine (`https://127.0.0.1:8130`) trusts its certificate
without asking only if it is the one stored in that server's data folder (any program can listen on
127.0.0.1), and starts `homesmart-server` itself if it is not running (Windows convenience).

## The web app and its alerts

The phone app also exists as a page of the server, `https://<server>/app/`: devices, cameras, recordings,
log, Freebox, Zigbee… with the same account. On the home screen of a phone it opens like any app
(iPhone: Share › Add to Home Screen; Android and PC: the browser's menu › Install app). It comes with the
server and is updated with it; nothing is loaded from anywhere else.

**Alerts with the app closed.** In Compte › Alertes, « Prévenir cet appareil » subscribes this device to
emergencies (critical alerts of the log: a fall, a call for help, a tampered camera, a safeguard that
cuts, a series of failed logins…), or to warnings as well. « Envoyer une alerte d'essai » checks the whole way.

What it takes:

| | |
|---|---|
| Certificate | a **recognised** one: a browser gives no notifications to a page whose certificate it does not know, even accepted by hand. In practice: a domain name and Let's Encrypt, which the installer sets up (`--access nginx` or `apache`), or a check by DNS, with [one port open](#direct-access-one-port-no-web-server) or [none](#lets-encrypt-certificate-by-hand-no-proxy) |
| iPhone, iPad | iOS 16.4 or newer, and the app **opened from the home screen** |
| Server | outgoing HTTPS (443) to the notification services; **nothing to open** |
| Phone | an Internet connection. It does not have to reach the server: at home, away, server not exposed, the alert arrives (but opening the app needs access to the server: a VPN or the reverse proxy) |

How it travels: the browser gives the server an address at its notification service (Apple, Google,
Mozilla or Microsoft) and a key made on the device. The server encrypts each alert for that device
(RFC 8291) and signs it with its own key (RFC 8292). The service sees that your server sends something to
that device, when and whether it is urgent; not what it says, and messages all have the same size.

- Up to three alerts at once are shown one by one; beyond, a single notification sums them up. When they keep
  coming (10 in 10 minutes), they are grouped by the minute (every 10 s for emergencies).
- A phone that is off receives them when it comes back: emergencies within a day, warnings within 4 hours.
- Every sending, and every failure, is in the log. A device that signs out, is revoked, or whose
  account changes password stops receiving at once (an alert already handed to Apple, Google or Mozilla may
  still arrive), and so does one where "stay signed in" was unticked, once its session expires. A device kept
  signed in goes on being warned until you remove it. 20 devices per account at most.
- Repeated attacks on the sign-in page give one alert every quarter of an hour; the others are in the log only,
  so that they never hide a fall or a break-in.
- Signing out while the server does not answer: the page says so and finishes as soon as it does. On a shared
  computer, wait for it.
- The page is compiled into the server. From the sources: `bash mobile/tool/build-web.sh` (Flutter)
  before `cargo build`; without it the server builds and works, and `/app/` says the app is not there.

## Administration

```bash
sudo systemctl status homesmart        # state
sudo journalctl -u homesmart -f        # server log (devices, cameras, connections)
sudo tail -f /var/log/homesmart/connections.log
sudo homesmart-admin fingerprint       # certificate fingerprint
sudo homesmart-admin reset-admin       # lost password: back to admin / admin, admin sessions closed,
                                       # two-factor authentication removed
                                       # (the service is stopped meanwhile, then started again)
sudo systemctl reload homesmart        # re-read the TLS certificate (renewal)
sudo homesmart-admin update check      # is there a newer release? (signature checked)
sudo homesmart-admin update            # install it (see "Updates"; previous version kept)
sudo homesmart-admin timezone          # time zone the programmes follow (see "Time zone")
```

`homesmart-admin` runs `homesmart-server` commands the way the service does (same user, folders and
data key): the encrypted files cannot be opened otherwise.

Settings, `/etc/homesmart/server.json`:

```json
{
  "listen": ["0.0.0.0:8130"],
  "tls": { "mode": "auto" },
  "trusted_proxies": ["127.0.0.1", "::1"],
  "public_url": "https://maison.example.com"
}
```

| Key | Meaning |
|---|---|
| `listen` | HTTPS listening addresses. `127.0.0.1:8130` behind a proxy on the same machine; `[::]:8130` for IPv6 |
| `tls` | `{"mode": "auto"}`: self-signed certificate created on first start (pinned by the clients). `{"mode": "files", "cert": "…/fullchain.pem", "key": "…/privkey.pem"}`: your certificate |
| `public_tls` | direct access: `{"cert": …, "key": …}`, a recognised certificate shown only to those who ask for its name (`https://maison.example.com:8130`). By the local address, the clients keep seeing the certificate of `tls` they know, renewals included. Missing or damaged, the server starts all the same and the log says so |
| `trusted_proxies` | the only addresses whose `X-Forwarded-For` is believed (real client address for the logs, the login throttling and the home network rule). On this machine or the home network only (a remote proxy: through a VPN). Nobody counts as "at home" through your box, even declared here: a visitor from the Internet may arrive with its address |
| `public_url` | your public address, with its port if it is not 443: accepted as origin of the web page |

Restart after editing: `sudo systemctl restart homesmart`.

The web page (**Réseau**) changes these settings too, without editing the file: it writes them to
`/var/lib/homesmart/server.web.json` (the service cannot write in `/etc`), which takes precedence
over `server.json`.

- `public_url` and `trusted_proxies`: applied at once. Changing the trusted proxies asks for the
  password (and the two-factor code) again: a session left open is not enough.
- `listen` (all the network, this machine only, or given addresses; the port) and `tls` (self-signed,
  or your certificate files, readable by the `homesmart` user, e.g. `/etc/homesmart/tls/`): checked
  first (free address, readable certificate), confirmed with the password (and the two-factor
  code), then applied by a restart of the server (systemd
  restarts it on exit code 75; elsewhere it relaunches itself). Behind the nginx / Apache set up by
  the installer, the port it forwards to stays served.
- If a setting made in the page cannot be used at start-up (address gone, certificate unreadable),
  the server falls back to `server.json` and says so in the log: the page stays reachable to fix it.
  "Revenir à ceux de l'installation" in the page, or rerunning the installer, removes them.
- If the certificate of `server.json` itself cannot be used (missing, damaged, or not the one of its key), the
  server starts with its self-signed certificate and warns in the log: the house's programmes and alarms do
  not depend on it.

## Updates

Every release on GitHub carries, next to the programs, `manifest.json` (version, size and SHA-256
of each file) and `manifest.json.sig`, an Ed25519 signature of that manifest made by the release
key. The public half of that key is built into the programs (`src/update.rs`).

- **Checking**: the server looks at the latest release once a day (and when you click « Vérifier
  maintenant » in the page). It verifies the signature before believing anything the manifest says;
  a newer version is written to the journal once, and shown in the **Serveur** section.
- **Installing** (server installed by the script): « Installer » in the page (your password and code
  are asked again), « Installer la nuit » to have new releases installed between 3 and 5 am, or
  `sudo homesmart-admin update`. The service itself cannot install anything (no privileges,
  read-only system): it only drops `/var/lib/homesmart/update.request`. That file starts
  `homesmart-update.service` (root, through `homesmart-update.path`), which ignores its content and:
  1. downloads the latest manifest and its signature, and checks the signature with the key built
     into the **installed** program; a release that is not newer than the running one is never
     installed (nobody can force a downgrade);
  2. downloads the server archive of that exact release and checks its size and SHA-256 against
     the manifest;
  3. runs the new `homesmart-server --version` here (a program that cannot run on this machine
     stops everything before anything is touched);
  4. keeps the current programs as `/usr/local/bin/homesmart-server.prev` (and `-cli.prev`), runs
     the new `install.sh --yes` (an update: settings, data, access and certificate kept), then
     watches the service: if it does not stay up for 15 s within a minute, the previous programs are
     put back and the service restarted;
  5. writes the result to `/var/lib/homesmart-update/status.json` (root's folder). The server shows
     it in the page and writes a failure to the journal; a success is written by the new version
     when it starts ("HomeSmart mis à jour : 0.1.0 → 0.2.0").

  Follow it with `journalctl -fu homesmart-update`.
- **Installed by a package** (.deb, .rpm, Arch): the page only tells you a new version exists;
  update with apt, dnf or pacman.
- **Windows** (the server started by the desktop client): the client updates itself and the server
  next to it, then restarts that server (needs the **Sécurité** right).
- **Without the release key** (programs built from the sources without it): nothing can be
  verified, so nothing is installed; the page says so.

How releases are made and signed: [RELEASES.md](RELEASES.md).

## Access from outside (like Home Assistant)

`install.sh` sets up direct access, nginx or Apache with Let's Encrypt for you (answer "Internet too" to the access
question). The configurations below are what it writes, for reference or for a proxy you run
yourself.

Two ways; in both cases **change admin / admin first** and **turn on two-factor authentication**
(both are required from the Internet).

- **Reverse proxy (recommended)**: nginx or Apache on port 443 with a Let's Encrypt certificate,
  forwarding to the server over HTTPS on `127.0.0.1:8130`. Only 443 is open on your router.
- **[Direct](#direct-access-one-port-no-web-server)**: forward port 8130 of your router to the server, which
  shows a Let's Encrypt certificate itself. Simplest when 80 and 443 are already used.

Even safer: a VPN (WireGuard) and no open port at all.

### nginx

The server's certificate is pinned by nginx (copy it where nginx can read it, again after a reinstall):

```bash
sudo install -m 0644 /var/lib/homesmart/tls/cert.pem /etc/nginx/homesmart-upstream.pem
sudo certbot --nginx -d maison.example.com      # Let's Encrypt, renewed automatically
```

```nginx
map $http_upgrade $connection_upgrade { default upgrade; '' close; }

server {
    listen 443 ssl;
    http2 on;
    server_name maison.example.com;
    ssl_certificate     /etc/letsencrypt/live/maison.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/maison.example.com/privkey.pem;
    ssl_protocols       TLSv1.2 TLSv1.3;
    client_max_body_size 16m;

    location / {
        proxy_pass https://127.0.0.1:8130;
        # HTTPS to the server too, with its certificate pinned.
        proxy_ssl_verify on;
        proxy_ssl_trusted_certificate /etc/nginx/homesmart-upstream.pem;
        proxy_ssl_name homesmart;
        proxy_ssl_server_name on;
        # Real-time channel of the client (WebSocket).
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $connection_upgrade;
        # $http_host keeps the port (the web page is refused if it does not match its origin).
        proxy_set_header Host $http_host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto https;
        proxy_read_timeout 1h;
        proxy_buffering off;
    }
}
```

Then in `server.json`: `"listen": ["127.0.0.1:8130"]`, `"public_url": "https://maison.example.com"`.
In the client: server address `https://maison.example.com` (the Let's Encrypt certificate is
recognised, nothing to compare).

### Apache (2.4.47+)

```bash
sudo a2enmod ssl proxy proxy_http headers     # Debian / Ubuntu (RHEL: httpd + mod_ssl, modules on by default)
sudo install -m 0644 /var/lib/homesmart/tls/cert.pem /etc/apache2/homesmart-upstream.pem
sudo certbot --apache -d maison.example.com
```

```apache
<VirtualHost *:443>
    ServerName maison.example.com
    SSLEngine on
    SSLCertificateFile    /etc/letsencrypt/live/maison.example.com/fullchain.pem
    SSLCertificateKeyFile /etc/letsencrypt/live/maison.example.com/privkey.pem

    # HTTPS to the server, its certificate pinned: it is the only one accepted. Its names are not
    # the public one, which ProxyPreserveHost makes Apache check: name check off.
    SSLProxyEngine on
    SSLProxyVerify require
    SSLProxyCACertificateFile /etc/apache2/homesmart-upstream.pem
    SSLProxyCheckPeerName off

    ProxyPreserveHost On
    RequestHeader set X-Forwarded-Proto "https"
    ProxyPass        / https://127.0.0.1:8130/ upgrade=websocket timeout=3600
    ProxyPassReverse / https://127.0.0.1:8130/
</VirtualHost>
```

Apache adds `X-Forwarded-For` by itself.

### Direct access (one port, no web server)

For a machine whose ports 80 and 443 are taken or must stay closed: HomeSmart answers the Internet itself,
on port 8130, with a recognised certificate.

```bash
sudo sh -c "$(curl -fsSL https://github.com/SerenityG4K/home-smart/releases/latest/download/install-server.sh)" install --reconfigure --access direct --domain maison.example.com
```

1. At your registrar or at Cloudflare, the name points to the public address of your box (Cloudflare: grey
   cloud, « DNS only »; its proxy does not carry port 8130).
2. In the box, forward TCP port 8130 to port 8130 of this machine. Nothing else.
3. At Cloudflare, create an API token (My Profile › API Tokens › « Edit zone DNS », this domain only) and
   paste it when the installer asks. Let's Encrypt normally visits port 80; here it reads a DNS record
   that `homesmart-dns` adds, then removes a few seconds later. The token is encrypted by systemd-creds in
   `/etc/homesmart/cloudflare.cred`, readable by root only: the HomeSmart service never sees it.
4. The address is `https://maison.example.com:8130`.

At home, `https://<machine>:8130` keeps its own certificate: clients already connected see no change, now
or at the renewals. certbot renews by itself; when fewer than 10 days are left, the log raises a warning each
day (Let's Encrypt no longer sends e-mails about it).

From the Internet, the server answers only those who ask for its name: a connection by the public IP address
gets no certificate, so the robots that try every address do not learn that there is a HomeSmart here. A VPN whose
addresses are not private ones (Tailscale) counts as the Internet too: use the name there as well.

**Check once**, from a phone on mobile data (Wi-Fi off): sign in, then look at **Connexions** in the web page.
The address shown must be the phone's, not your box's. If it is your box's, or another machine of your network,
this equipment rewrites the addresses. The box itself is always treated as the Internet; another router is not, so
everyone behind it would count as "at home": turn on two-factor authentication on every account and change
admin / admin, or do not open the port. fail2ban would also ban that single address for everyone.

**Giving it up**: rerun the installer with another access. It deletes the certificate, its key and the token. Two
things are left to you: remove the forwarding of port 8130 in the box (the login page would still answer), and
revoke the token at Cloudflare (My Profile › API Tokens).

Compared with nginx or Apache in front: no request filter or access log other than HomeSmart's own, and the
address carries `:8130`, which some guest or company networks block. The login throttling, the two-factor
rule and fail2ban apply in the same way. Only Cloudflare's DNS is handled; elsewhere, use the next section.
Keep the name for HomeSmart alone: browsers send its session cookies to any other HTTPS service of the same name,
whatever the port.

### Let's Encrypt certificate by hand (no proxy)

Let's Encrypt files are readable by root only: copy them for the service at each renewal.

```bash
sudo tee /etc/letsencrypt/renewal-hooks/deploy/homesmart.sh >/dev/null <<'EOF'
#!/bin/sh
install -d -m 0750 -o root -g homesmart /etc/homesmart/tls
install -m 0640 -o root -g homesmart "$RENEWED_LINEAGE/fullchain.pem" /etc/homesmart/tls/fullchain.pem
install -m 0640 -o root -g homesmart "$RENEWED_LINEAGE/privkey.pem" /etc/homesmart/tls/privkey.pem
systemctl reload homesmart
EOF
sudo chmod 0755 /etc/letsencrypt/renewal-hooks/deploy/homesmart.sh
```

and `"tls": {"mode": "files", "cert": "/etc/homesmart/tls/fullchain.pem", "key": "/etc/homesmart/tls/privkey.pem"}`.

**A recognised certificate with nothing open to the Internet** (for the web app's alerts, for instance):
Let's Encrypt can check the domain through its DNS records instead of a visit. Use certbot's plugin for
your registrar (`certbot certonly --dns-…`, renewed on its own), and point the name at the server's
address in the house (`192.168.1.10`). Some routers drop such answers (« DNS rebinding » protection): add
an exception for the name there.

### fail2ban

The server already slows down repeated failures (after 5 failures in 15 minutes, each try waits 2,
4, 8… seconds) and blocks an address for one hour after 20 failures. fail2ban adds a firewall ban in
front of everything (1 day after 10 failures in 10 minutes): filter
`deploy/linux/fail2ban/filter.d/homesmart.conf`, jail `deploy/linux/fail2ban/jail.d/homesmart.local`,
installed by `install.sh` when fail2ban is present. Behind a proxy, the log holds the real client
address, so fail2ban bans the right one.

## Moving from the Windows PC

The secrets are encrypted by the machine (DPAPI on Windows): they cannot be read elsewhere. Export
them in clear inside a file encrypted by a passphrase, then import on the server, which re-encrypts
them with its own key:

```powershell
# on the PC (HomeSmart closed)
homesmart-server export maison.hstransfer
```

```bash
# on the server
scp maison.hstransfer server:/tmp/
sudo chown homesmart:homesmart /tmp/maison.hstransfer && sudo chmod 0600 /tmp/maison.hstransfer
sudo systemctl stop homesmart
sudo homesmart-admin import /tmp/maison.hstransfer      # --force to replace an existing configuration
sudo shred -u /tmp/maison.hstransfer
sudo systemctl start homesmart
```

The configuration (devices, cameras, vacuums, schedules, house), their keys and passwords, the energy
history, the log, the presence history and the face gallery move. The accounts do not: the server
keeps its own (admin / admin until changed).

## Security model

- **Transport**: TLS 1.3 / 1.2 only (rustls). A connection that does not start with a TLS handshake
  is cut without a reply and logged (`PLAIN_HTTP`). No HTTP port, not even for a redirect.
- **Server identity**: self-signed certificate (ECDSA P-256) pinned by the client on first
  connection; any other certificate is refused with a red warning. A certificate from a recognised
  authority (Let's Encrypt behind a proxy) is accepted for its name.
- **Passwords**: Argon2id (19 MiB, 2 passes: OWASP settings), never stored in clear; at least 10
  characters, not the identifier nor « admin ». At most two hashes computed at once.
- **Sessions**: 256-bit random token, only its SHA-256 kept by the server; 30 days of inactivity
  ("stay connected"), 12 h otherwise and for the web page, 90 days at most; listed and revocable;
  changing the password closes every other session. The client keeps its token encrypted
  (DPAPI / Secret Service).
- **Brute force**: throttling per address and per account, one-hour block, alerts in the log,
  fail2ban filter. Same answer time for unknown accounts. A try counts as soon as it starts, so tries
  sent in parallel are throttled like successive ones; changing the credentials (current password)
  is throttled the same way. Made-up account names never wipe the throttling of a real account.
- **Default credentials**: permanent warning; refused from the Internet.
- **Home network or Internet**: a private address is not enough to count as home, because the
  Internet often arrives with one. Treated as the Internet: the machine's default gateway (a box that
  rewrites the address of the connections it forwards, Docker's gateway: never a client of the
  house), and any connection carrying proxy headers (`X-Forwarded-*`, `Forwarded`, `X-Real-IP`, `Via`…)
  without coming from a trusted proxy (its real client is unknown). The **Réseau** page and the log
  show such addresses. Behind a proxy, declare it in `trusted_proxies` (it must send
  `X-Forwarded-For`, as nginx, Apache, Caddy, Traefik and cloudflared do). A trusted proxy that does
  not say legibly who its client is (header missing, empty or unreadable; only `Forwarded` or
  `X-Real-IP`; nobody named but proxies or `127.0.0.1`) is treated as the Internet too, with an
  *unknown* address (`ip=-` in the connection log), and so is a direct connection from a trusted proxy
  on another machine. Through a proxy, a home address counts as home only if that proxy saw it itself:
  not when the address relays someone else (a second proxy or a tunnel in front of nginx or Apache,
  seen in `X-Forwarded-For`, `X-Real-IP`, `CF-Connecting-IP`…), nor when the request went through
  `127.0.0.1` on its way. Keep the proxy *adding* to the header (`$proxy_add_x_forwarded_for`), not
  replacing it: replacing hides such a chain. One case cannot be seen:
  a tunnel or relay, on the server or on another home machine, that passes connections on without
  naming the visitor (ngrok, frp or HAProxy in TCP mode, `ssh -R`, a proxy set to hide the address):
  everything then comes from `127.0.0.1` or from that machine, which are home. Do not use one, or keep
  two-factor authentication on (it is asked at every sign-in anyway).
- **Two-factor authentication**: TOTP (RFC 6238: HMAC-SHA1, 6 digits, 30 s, one step of clock
  tolerance each way), asked at every sign-in with a password; a code is never accepted twice; the
  secret is kept encrypted with the accounts; 10 single-use recovery codes, of which the server keeps
  only a SHA-256. A wrong code counts as a failed try (same throttling, `MFA_FAILED` in the log,
  fail2ban). **Accounts without it are refused from the Internet** (`MFA_REQUIRED`), sign-in and
  sessions alike, with the same answer as a wrong password. A right password followed by a wrong code
  raises an alert; 10 wrong codes in 24 h lock the account (1 h, doubled at each new wrong code,
  24 h at most), however many addresses the tries come from. Turning it on takes the password (an
  unattended open session is not enough), turning it off the password and a code; `reset-admin`
  (root on the server) removes it.
- **Critical settings** (trusted proxies, listening address, certificate): the password, and the
  code, are asked again.
- **Web page**: cookie `__Host-` prefixed, `Secure; HttpOnly; SameSite=Strict`, custom header required on every change
  (CSRF), strict Content-Security-Policy (no inline or external script), `X-Frame-Options: DENY`,
  HSTS. The real-time channel refuses pages from other sites (`Origin`).
- **Web app**: its session is a cookie of its own (`__Host-`, `Secure; HttpOnly; SameSite=Strict`) that
  the page's code cannot read and that does not open the administration page; same Content-Security-Policy,
  plus WebAssembly (the drawing engine) and its own images. Alerts are only ever sent to the notification
  services of Apple, Google, Mozilla and Microsoft, over HTTPS: a subscription naming any other address is
  refused. Their signing key and the subscriptions are encrypted with the accounts.
- **Reverse proxy**: `X-Forwarded-For` believed only from `trusted_proxies`, read from right to left
  (the last address is the one the proxy wrote, with or without a port). Reading stops at the first
  unreadable element: what stands further left may come from the client itself.
- **Secrets never leave the server**: Tuya local keys, camera and vacuum passwords, pairing secrets
  and the TP-Link password hashes are masked in everything sent to a client, and the client sends the
  mask back to mean "unchanged". The Smart Life import runs on the server. A saved camera password is
  never sent to a new address or port: whoever changes them must type it again (a HomeSmart camera
  must be paired again), and a refused change is logged.
- **Radio and network protocols** (Zigbee, Z-Wave, Matter, MQTT): the network keys are encrypted like
  the other secrets, one file per protocol (`homesmart.zwave.json`, `homesmart.matter.json`…), and
  never sent to a client; pairing codes are never logged. HomeSmart's own MQTT server (TCP 1883, off
  until you turn it on) only answers private addresses, with a generated password that only the
  settings right can display, which is logged. MQTT itself is not encrypted: keep it on the home
  network. Matter devices are checked against the public registry of the standard.
- **Home Assistant integrations**: third-party Python code, run in a separate process with the
  service's rights, only if you install the module. It talks to the server through a pipe, never a
  port. What it would save in clear (passwords, tokens) goes to the server and is encrypted with the
  other secrets (`homesmart.integrations.json`); a few integrations also write a key or a certificate
  of their own in `/var/lib/homesmart/integrations` (0700). Add only the integrations you use. Their
  forms follow the same rule as cameras: a new address or port is refused, and logged, until every
  saved secret has been typed again; when the form has no field for it, remove the integration and add
  it again. An integration may still follow a device that shows up elsewhere with the same identifier,
  as Home Assistant does.
- **At rest**: secrets, accounts, TLS private key and face gallery are encrypted (AES-256-GCM with the
  service key from `systemd-creds`; DPAPI when the server runs on Windows).
- **Permissions**: every call requires one of five rights (view, control devices, cameras, settings,
  security), checked by the server. Today the administrator has all of them; accounts with fewer
  rights come next.
- **Traceability**: every action of a client is written to the log with its account, address and
  client name; every connection, failure, logout, revocation, password change and refused attempt
  goes to `connections.log` (and journald), readable in the client and on the web page.
- **Denial of service**: 2048 connections at most at once, 512 of them kept for the home network, 64 per
  address (an IPv6 subscriber's whole /64 counts as one; trusted proxies apart), 64 KB and 10 seconds for a
  request to arrive,
  32 real-time channels waiting for their sign-in (4 per address); beyond, the connection is closed
  and `THROTTLED` is written to the connection log (fail2ban bans the address that insists). Sizes
  asked by a client are bounded (camera thumbnails up to 1920 × 1080, a month of recordings at most).
- **Service**: dedicated user, no capability, `ProtectSystem=strict`, `ProtectHome`, `PrivateTmp`,
  `NoNewPrivileges`, system calls of an ordinary service only (`SystemCallFilter=@system-service`),
  writes limited to its two folders. The only hardware it can open is USB serial ports (`ttyUSB`,
  `ttyACM`: Zigbee and Z-Wave sticks), through the `dialout` group (`uucp` on Arch). With the service key, an `accounts.json` in clear is refused at
  start-up (the server never writes it so: someone else put it there).
- **Camera passwords and FFmpeg**: for recordings, FFmpeg receives the camera password in its
  command line, which other accounts of the machine can read in `/proc`. On a server shared with
  other people, mount `/proc` with `hidepid=invisible` (`proc /proc proc defaults,hidepid=invisible 0 0`
  in `/etc/fstab`).

## Checklist before opening to the Internet

- [ ] admin / admin changed (no red banner left in the client)
- [ ] two-factor authentication on, recovery codes kept away from the phone
- [ ] reverse proxy with Let's Encrypt, the server listening on `127.0.0.1:8130`
- [ ] only 443 forwarded by the router
- [ ] fail2ban active (`sudo fail2ban-client status homesmart`)
- [ ] `sudo homesmart-admin fingerprint` matches what your clients accepted
- [ ] system updates enabled (`unattended-upgrades`, `dnf-automatic`…)
- [ ] backups of `/var/lib/homesmart` **and** of the key (`/etc/homesmart/homesmart.key.cred` is
      bound to this machine: keep an `export` file too, it is what restores on new hardware)

## What has been tested

On Ubuntu 26.04 (WSL2, systemd 259), with the desktop client on Windows connecting over the network:

- `install.sh` (first install, upgrade over it, `--with-fail2ban`), `systemd-creds` with the machine
  key (no TPM2 there), the hardened unit (`systemd-analyze security`: 3.1 "OK"; no capability,
  seccomp, user `homesmart`), data encrypted at rest (accounts, TLS key, imported secrets);
- plain HTTP cut and logged, TLS 1.1 refused, CSRF and origin checks, throttling, `homesmart-admin`
  (`fingerprint`, `reset-admin` with the service running), moving a configuration from Windows
  (`export` / `import`, wrong passphrase refused);
- fail2ban: 10 failed logins from the PC → address banned (nftables), connection refused;
- nginx 1.28 and Apache 2.4.66 in front, with the configurations above (self-signed front
  certificate instead of Let's Encrypt): web page, login, real client address in the log, default
  credentials refused for a forged Internet address, the client's real-time channel;
- the `.deb` package (install, remove keeping the data, reinstall);
- the whole test suite on Linux.

On 2026-12-14, same machine: the interactive `install.sh` (French), first install for the home
network, then reconfigured behind nginx 1.28, then behind Apache 2.4.66 listening on `127.0.0.1` only
(local test certificate instead of Let's Encrypt, `HOMESMART_INSTALL_TEST_CERT=1`): HTTP→HTTPS
redirection, ACME path served, web page and sign-in through the proxy with the public origin, the
clients' WebSocket (101), the previous web server's virtual host removed; `--yes` updates keeping the
settings, `--access lan` closing the proxy, `--yes` refused without `--agree-tos`. Two-factor
authentication: server tests, the desktop client end to end, the mobile app against a demo server.

On 2026-12-16, same machine, with a local copy of a release signed by a test key (served over
`HOMESMART_UPDATE_URL` / `HOMESMART_RELEASE_BASE` instead of GitHub): `install-server.sh` installing
0.1.0 without questions; from the page, 0.1.0 → 0.1.1 (signature, archive, new program tried,
`install.sh --yes`, service watched, page reloaded on the new version, journal entries); a signed
0.1.2 whose server does not start, through `homesmart-admin update` (previous version put back in
7 s); a 0.1.3 signed by another key (refused, nothing touched). On Windows, the desktop client
0.1.0 → 0.1.1 with the server it starts next to it (files swapped, server restarted by itself on the
new program, client relaunched and signed in again with the same certificate).

On 2026-12-27, a first install on a real house server (a Celeron without AVX2, clock in UTC, fail2ban
already there), built from the sources: the server stopped at startup because of the AI library linked into
it, and the script still announced it as started. Since then the library is loaded only when the AI is used,
and the script tries the program first, checks that it answers, asks for the time zone and says what it adds
to fail2ban. These changes were checked with stand-ins for systemd's tools; `.github/workflows/release.yml`
runs them for real (Ubuntu 22.04 and 24.04, x86-64 and ARM, plus a simulated CPU without AVX) before any
release.

On 2027-01-02, the same house server (Ubuntu 26.04), 0.1.0 → 0.3.1: `curl … | sudo sh -s -- --yes` stayed
stopped after the summary, nothing changed. Two causes add up there: `stty size`, which draws the gauge,
writes the settings of the terminal, and after a pipe sudo-rs 0.2.13 wakes up only one of the processes it
stops. The script downloaded first, then run with `--yes --plain`, updated the server with its settings kept.
Since then `get.sh` takes the terminal before it starts anything, and `install.sh` ignores that stop; both
were tried on Windows with a stand-in for sudo that has the same defect, and
`.github/workflows/installer.yml` tries every way to start the installer in a terminal, with the real sudo of
Ubuntu 22.04, 24.04 and 26.04.

The Home Assistant module has been installed and run on Windows only (2026-12-26, with a simulated
lamp), and updated there from Home Assistant 2026.11.3 to 2026.12.3 and back (2026-12-27);
`.github/workflows/integrations.yml` does the same on Linux, x86-64 and ARM, at the first push.

Zigbee, Z-Wave, Matter and MQTT have been tested on Windows only (2026-12-26): simulated sticks and
devices, and for Matter a virtual device added, driven, found again after a restart and removed over
the real protocol. The unit's access to USB serial ports has not been tried on a Linux machine.

From 0.2.0 on, the release workflow installs each release for real before publishing it, on Ubuntu 24.04
(x86-64 and ARM): the one-line installer with ufw and fail2ban active, the same again over it, then
behind nginx and Apache (test certificate), then back to the home network.

On 2026-12-27, on Windows: the web app served by a demo server, in Chrome (sign-in, devices, live camera,
sound, snapshot, recordings played and exported, reconnection after a frozen server), and an alert sent
by the server through Google's notification service, decrypted and shown by Chrome with the app closed.

Direct access, the same day: the two certificates served by name (a real handshake), the installer's
questions and steps with simulated tools, `homesmart-dns` against a fake Cloudflare. Not yet with the real
Cloudflare and Let's Encrypt.

On 2026-12-28, a security review of direct access, the web app and its alerts (Hector, an agent driven by a
language model; each finding checked in the code), then of the corrections themselves: nothing critical; what was
confirmed is fixed. The removal steps of the installer were played with simulated tools only.

Not tested yet: the web app on a real iPhone or Android phone (and Apple's and Mozilla's services), RHEL / Rocky / Fedora and Arch (`dnf` / `pacman` paths, nginx / Apache layouts
there, `.rpm`, `PKGBUILD`), a TPM2 chip, Let's Encrypt itself (needs a public domain), a real
exposure to the Internet: report what breaks.
