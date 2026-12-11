#!/usr/bin/env bash
# HomeSmart server installer: Debian / Ubuntu, RHEL / Rocky / Alma / Fedora, Arch.
#
#   sudo ./install.sh ./homesmart-server [./homesmart-cli] [options]
#   sudo /usr/share/homesmart/install.sh --package [options]   (called by the .deb / .rpm / Arch package)
#
# Options:
#   --listen ADDR      listening address (default 0.0.0.0:8130; 127.0.0.1:8130 behind nginx/Apache)
#   --with-ffmpeg      install FFmpeg (H.265 cameras, recordings export)
#   --with-fail2ban    install fail2ban and enable the HomeSmart jail
#   --package          binaries already installed by the package manager in /usr/bin
#
# What it does: dedicated system user `homesmart` (no shell), folders /etc/homesmart (0750),
# /var/lib/homesmart (0700) and /var/log/homesmart (0750), encryption key of the data at rest
# (systemd-creds: TPM2 if present, else the machine key), hardened systemd unit, log rotation,
# fail2ban filter. It never opens the firewall by itself: it prints the command to do so.
set -euo pipefail

say() { printf '\033[1m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[33mwarning:\033[0m %s\n' "$*" >&2; }
die() { printf '\033[31merror:\033[0m %s\n' "$*" >&2; exit 1; }

[ "$(id -u)" -eq 0 ] || die "run it as root (sudo)"
command -v systemctl >/dev/null || die "systemd is required"

HERE="$(cd "$(dirname "$0")" && pwd)"
SERVER_SRC="" CLI_SRC="" LISTEN="0.0.0.0:8130" LISTEN_SET=0 WITH_FFMPEG=0 WITH_F2B=0 PACKAGE=0
while [ $# -gt 0 ]; do
    case "$1" in
        --listen) LISTEN="$2"; LISTEN_SET=1; shift ;;
        --with-ffmpeg) WITH_FFMPEG=1 ;;
        --with-fail2ban) WITH_F2B=1 ;;
        --package) PACKAGE=1 ;;
        -h|--help) sed -n '2,20p' "$0"; exit 0 ;;
        -*) die "unknown option $1" ;;
        *) if [ -z "$SERVER_SRC" ]; then SERVER_SRC="$1"; else CLI_SRC="$1"; fi ;;
    esac
    shift
done

if [ "$PACKAGE" -eq 1 ]; then
    BIN=/usr/bin/homesmart-server
    [ -x "$BIN" ] || die "$BIN missing (package mode)"
else
    [ -n "$SERVER_SRC" ] || die "usage: sudo $0 ./homesmart-server [./homesmart-cli] [options]"
    [ -f "$SERVER_SRC" ] || die "$SERVER_SRC not found (build it with: cargo build --release --no-default-features --features server --bin homesmart-server --bin homesmart-cli)"
    BIN=/usr/local/bin/homesmart-server
fi

# --- Packages -------------------------------------------------------------------------------
# Not from a package's scripts: apt / dnf / pacman hold their lock while they run them (the
# package declares its dependencies itself).
if [ "$PACKAGE" -eq 1 ]; then PM=package
elif command -v apt-get >/dev/null; then PM=apt
elif command -v dnf >/dev/null; then PM=dnf
elif command -v pacman >/dev/null; then PM=pacman
else PM=none; warn "unknown package manager: install ca-certificates (and ffmpeg, fail2ban) yourself"
fi
pkgs=(ca-certificates)
[ "$WITH_FFMPEG" -eq 1 ] && pkgs+=(ffmpeg)
[ "$WITH_F2B" -eq 1 ] && pkgs+=(fail2ban)
case "$PM" in
    apt) say "apt: ${pkgs[*]}"; DEBIAN_FRONTEND=noninteractive apt-get install -y "${pkgs[@]}" ;;
    dnf)
        if [ "$WITH_FFMPEG" -eq 1 ] && ! dnf -q list --available ffmpeg >/dev/null 2>&1; then
            warn "ffmpeg is not in the enabled repositories: enable RPM Fusion (Fedora) or EPEL + RPM Fusion (RHEL/Rocky/Alma), then rerun with --with-ffmpeg"
            keep=(); for p in "${pkgs[@]}"; do [ "$p" = ffmpeg ] || keep+=("$p"); done; pkgs=("${keep[@]}")
        fi
        say "dnf: ${pkgs[*]}"; dnf install -y "${pkgs[@]}" ;;
    pacman) say "pacman: ${pkgs[*]}"; pacman -S --needed --noconfirm "${pkgs[@]}" ;;
esac

# --- User and folders -------------------------------------------------------------------------
NOLOGIN="$(command -v nologin || echo /usr/sbin/nologin)"
if ! id homesmart >/dev/null 2>&1; then
    say "system user homesmart"
    useradd --system --home-dir /var/lib/homesmart --no-create-home --shell "$NOLOGIN" --user-group homesmart
fi
install -d -m 0750 -o root -g homesmart /etc/homesmart
install -d -m 0700 -o homesmart -g homesmart /var/lib/homesmart
install -d -m 0750 -o homesmart -g homesmart /var/log/homesmart
# fail2ban refuses to start (all its jails, ssh included) while a jail's log file is missing.
[ -e /var/log/homesmart/connections.log ] || install -m 0640 -o homesmart -g homesmart /dev/null /var/log/homesmart/connections.log

if [ "$PACKAGE" -eq 0 ]; then
    say "binaries in /usr/local/bin"
    install -m 0755 "$SERVER_SRC" "$BIN"
    [ -n "$CLI_SRC" ] && install -m 0755 "$CLI_SRC" /usr/local/bin/homesmart-cli
fi

# --- Settings ---------------------------------------------------------------------------------
if [ ! -f /etc/homesmart/server.json ]; then
    say "settings /etc/homesmart/server.json (listening on $LISTEN, self-signed certificate)"
    cat > /etc/homesmart/server.json <<EOF
{
  "listen": ["$LISTEN"],
  "tls": { "mode": "auto" },
  "trusted_proxies": ["127.0.0.1", "::1"]
}
EOF
fi
chown root:homesmart /etc/homesmart/server.json
chmod 0640 /etc/homesmart/server.json
# The settings file decides (an existing one is kept as it is): first listening address.
LISTEN_NOW="$(tr -d '\n' < /etc/homesmart/server.json | grep -oE '"listen"[^]]*' | grep -oE '"[^"]+"' | sed -n '2p' | tr -d '"' || true)"
LISTEN_NOW="${LISTEN_NOW:-$LISTEN}"
if [ "$LISTEN_SET" -eq 1 ] && [ "$LISTEN_NOW" != "$LISTEN" ]; then
    warn "existing /etc/homesmart/server.json kept (listening on $LISTEN_NOW, not $LISTEN): edit it to change"
fi
PORT="${LISTEN_NOW##*:}"

# --- Encryption key of the data at rest -------------------------------------------------------
SYSTEMD_VERSION="$(systemctl --version | awk 'NR==1 {print $2}')"
if command -v systemd-creds >/dev/null && [ "${SYSTEMD_VERSION:-0}" -ge 250 ]; then
    if [ ! -f /etc/homesmart/homesmart.key.cred ]; then
        say "data key encrypted by systemd-creds ($(systemd-creds has-tpm2 >/dev/null 2>&1 && echo 'TPM2 + machine key' || echo 'machine key'))"
        umask 077
        head -c 32 /dev/urandom | systemd-creds encrypt --name=homesmart.key - /etc/homesmart/homesmart.key.cred
    fi
    chmod 0400 /etc/homesmart/homesmart.key.cred
    CREDENTIAL="LoadCredentialEncrypted=homesmart.key:/etc/homesmart/homesmart.key.cred"
else
    warn "systemd $SYSTEMD_VERSION < 250: no systemd-creds, the data key is a root-only file"
    if [ ! -f /etc/homesmart/homesmart.key ]; then
        umask 077
        head -c 32 /dev/urandom > /etc/homesmart/homesmart.key
    fi
    chown root:root /etc/homesmart/homesmart.key
    chmod 0400 /etc/homesmart/homesmart.key
    CREDENTIAL="LoadCredential=homesmart.key:/etc/homesmart/homesmart.key"
fi

# --- systemd unit, admin helper, logs ----------------------------------------------------------
TEMPLATES="$HERE"
[ -f "$TEMPLATES/homesmart.service" ] || TEMPLATES=/usr/share/homesmart
say "unit /etc/systemd/system/homesmart.service"
sed -e "s|@BIN@|$BIN|g" -e "s|@CREDENTIAL@|$CREDENTIAL|g" "$TEMPLATES/homesmart.service" > /etc/systemd/system/homesmart.service
chmod 0644 /etc/systemd/system/homesmart.service
sed -e "s|@BIN@|$BIN|g" -e "s|@CREDENTIAL@|$CREDENTIAL|g" "$TEMPLATES/homesmart-admin" > /usr/local/sbin/homesmart-admin
chmod 0755 /usr/local/sbin/homesmart-admin
install -D -m 0644 "$TEMPLATES/logrotate/homesmart" /etc/logrotate.d/homesmart
if command -v fail2ban-client >/dev/null; then
    say "fail2ban: HomeSmart filter and jail"
    install -D -m 0644 "$TEMPLATES/fail2ban/filter.d/homesmart.conf" /etc/fail2ban/filter.d/homesmart.conf
    # The ban covers the server's own port (and 443 for nginx / Apache).
    install -d /etc/fail2ban/jail.d
    sed -e "s|^port .*|port     = $PORT,443|" "$TEMPLATES/fail2ban/jail.d/homesmart.local" > /etc/fail2ban/jail.d/homesmart.local
    chmod 0644 /etc/fail2ban/jail.d/homesmart.local
    systemctl reload fail2ban 2>/dev/null || systemctl restart fail2ban || warn "fail2ban did not reload"
fi

systemctl daemon-reload
systemctl enable homesmart.service >/dev/null
systemctl restart homesmart.service
say "waiting for the server…"
for _ in $(seq 1 30); do
    [ -f /var/lib/homesmart/tls/cert.pem ] && break
    sleep 1
done
systemctl --no-pager --lines=5 status homesmart.service || true

FP="$("$BIN" --data /var/lib/homesmart --settings /etc/homesmart/server.json --logs /var/log/homesmart fingerprint 2>/dev/null || true)"
echo
say "HomeSmart server installed and started."
echo "    Address:      https://$(hostname -f 2>/dev/null || hostname):$PORT  (web administration: /admin)"
echo "    Fingerprint:  ${FP:-unavailable yet (see: sudo homesmart-admin fingerprint)}"
echo "                  compare it with the one the client shows on its first connection."
echo "    Accounts:     admin / admin at first: CHANGE IT right away (client: Security page)."
echo "                  Lost it? sudo homesmart-admin reset-admin"
echo "    Logs:         journalctl -u homesmart -f    and    /var/log/homesmart/connections.log"
if [[ "$LISTEN_NOW" != 127.* && "$LISTEN_NOW" != "[::1]"* ]]; then
    if command -v ufw >/dev/null; then echo "    Firewall:     sudo ufw allow $PORT/tcp"
    elif command -v firewall-cmd >/dev/null; then echo "    Firewall:     sudo firewall-cmd --permanent --add-port=$PORT/tcp && sudo firewall-cmd --reload"
    fi
fi
echo "    Reverse proxy, Let's Encrypt, Internet access: docs/SERVER.md"
