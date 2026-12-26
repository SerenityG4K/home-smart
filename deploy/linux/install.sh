#!/usr/bin/env bash
# HomeSmart server installer: Debian / Ubuntu, RHEL / Rocky / Alma / Fedora, Arch.
#
#   sudo ./install.sh ./homesmart-server [./homesmart-cli]          asks its questions in the terminal
#   sudo ./install.sh ./homesmart-server --yes [options]           no questions (defaults + options)
#   sudo /usr/share/homesmart/install.sh --package                 after a .deb / .rpm / Arch package
#                                                                   (the package itself adds --yes)
# Options (each one answers a question; --yes takes the default for the others):
#   --access MODE      lan    : the home network, https://<this machine>:8130 (default)
#                      nginx  : the Internet too, through nginx and a Let's Encrypt certificate
#                      apache : the same with Apache
#                      proxy  : 127.0.0.1:8130 only, behind a proxy you run yourself
#   --domain NAME      public name for nginx / Apache (e.g. maison.example.com)
#   --email ADDRESS    for Let's Encrypt expiry notices (optional)
#   --agree-tos        you accept the Let's Encrypt terms (needed with --yes and nginx / apache)
#   --lan-too / --no-lan   behind nginx / Apache: also reachable directly on the home network (default yes)
#   --listen ADDR      listening address, overrides --access (e.g. 127.0.0.1:8130)
#   --with-ffmpeg      install FFmpeg (H.265 cameras, recordings export)
#   --with-fail2ban    install fail2ban and enable the HomeSmart jail
#   --open-firewall    open the needed ports in ufw / firewalld
#   --import FILE      data exported from another HomeSmart (homesmart-server export)
#   --reconfigure      existing install: ask the access questions again (default: keep the settings)
#   --lang fr|en       language of the messages (default: the system's)
#   --yes              no questions
#   --package          binaries already installed by the package manager in /usr/bin
#
# What it does: dedicated system user `homesmart` (no shell), folders /etc/homesmart (0750),
# /var/lib/homesmart (0700) and /var/log/homesmart (0750), encryption key of the data at rest
# (systemd-creds: TPM2 if present, else the machine key), hardened systemd unit, log rotation,
# fail2ban filter; with nginx / Apache: the web server, its virtual host and the certificate. The
# first configuration (accounts, two-factor authentication, Internet access) then happens in the
# web administration page, which the installer prints at the end.
set -euo pipefail

# --- Language, messages, questions -------------------------------------------------------------
FR=0
case "${LC_ALL:-${LC_MESSAGES:-${LANG:-}}}" in fr*) FR=1 ;; esac
for a in "$@"; do
    case "$a" in --lang=fr) FR=1 ;; --lang=en) FR=0 ;; esac
done
prev=""
for a in "$@"; do
    if [ "$prev" = "--lang" ]; then case "$a" in fr) FR=1 ;; en) FR=0 ;; esac; fi
    prev="$a"
done

t() { if [ "$FR" -eq 1 ]; then printf '%s' "$2"; else printf '%s' "$1"; fi; }
say() { printf '\033[1m==>\033[0m %s\n' "$*"; }
note() { printf '    %s\n' "$*"; }
warn() { printf '\033[33m%s\033[0m %s\n' "$(t "warning:" "attention :")" "$*" >&2; }
die() { printf '\033[31m%s\033[0m %s\n' "$(t "error:" "erreur :")" "$*" >&2; exit 1; }

INTERACTIVE=0
# ask VAR "question" "default": free answer (Enter keeps the default).
ask() {
    local __var="$1" __q="$2" __def="${3:-}" __ans=""
    if [ "$INTERACTIVE" -eq 1 ]; then
        if [ -n "$__def" ]; then read -r -p "$__q [$__def] " __ans || true; else read -r -p "$__q " __ans || true; fi
    fi
    printf -v "$__var" '%s' "${__ans:-$__def}"
}
# ask_yn VAR "question" y|n: yes / no, stored as 1 / 0.
ask_yn() {
    local __var="$1" __q="$2" __def="$3" __ans="" __hint
    __hint="$( [ "$__def" = y ] && t "Y/n" "O/n" || t "y/N" "o/N")"
    while :; do
        __ans=""
        if [ "$INTERACTIVE" -eq 1 ]; then read -r -p "$__q [$__hint] " __ans || true; fi
        __ans="${__ans:-$__def}"
        case "${__ans,,}" in
            y|yes|o|oui) printf -v "$__var" '1'; return ;;
            n|no|non) printf -v "$__var" '0'; return ;;
        esac
    done
}
# choose VAR "question" default_number "value|label" ...: numbered menu, stores the value.
choose() {
    local __var="$1" __q="$2" __def="$3"; shift 3
    local i=1 __ans
    if [ "$INTERACTIVE" -eq 0 ]; then printf -v "$__var" '%s' "$(printf '%s\n' "$@" | sed -n "${__def}p" | cut -d'|' -f1)"; return; fi
    echo "$__q"
    for o in "$@"; do printf '  %d) %s\n' "$i" "${o#*|}"; i=$((i + 1)); done
    while :; do
        read -r -p "$(t "Choice" "Choix") [$__def] " __ans || true
        __ans="${__ans:-$__def}"
        if [[ "$__ans" =~ ^[0-9]+$ ]] && [ "$__ans" -ge 1 ] && [ "$__ans" -le $# ]; then
            printf -v "$__var" '%s' "$(printf '%s\n' "$@" | sed -n "${__ans}p" | cut -d'|' -f1)"
            return
        fi
    done
}

[ "$(id -u)" -eq 0 ] || die "$(t "run it as root (sudo)" "lance-le en root (sudo)")"
command -v systemctl >/dev/null || die "$(t "systemd is required" "systemd est nécessaire")"

# --- Options -------------------------------------------------------------------------------------
HERE="$(cd "$(dirname "$0")" && pwd)"
SERVER_SRC="" CLI_SRC="" PACKAGE=0 YES=0 RECONFIGURE=0
ACCESS="" DOMAIN="" EMAIL="" AGREE_TOS=0 LAN_TOO="" LISTEN_OPT=""
WITH_FFMPEG="" WITH_F2B="" OPEN_FW="" IMPORT=""
while [ $# -gt 0 ]; do
    case "$1" in
        --access) ACCESS="$2"; shift ;;
        --domain) DOMAIN="$2"; shift ;;
        --email) EMAIL="$2"; shift ;;
        --agree-tos) AGREE_TOS=1 ;;
        --lan-too) LAN_TOO=1 ;;
        --no-lan) LAN_TOO=0 ;;
        --listen) LISTEN_OPT="$2"; shift ;;
        --with-ffmpeg) WITH_FFMPEG=1 ;;
        --with-fail2ban) WITH_F2B=1 ;;
        --open-firewall) OPEN_FW=1 ;;
        --import) IMPORT="$2"; shift ;;
        --reconfigure) RECONFIGURE=1 ;;
        --lang) shift ;;
        --lang=*) ;;
        --yes|-y) YES=1 ;;
        --package) PACKAGE=1 ;;
        -h|--help) sed -n '2,33p' "$0"; exit 0 ;;
        -*) die "$(t "unknown option" "option inconnue") $1" ;;
        *) if [ -z "$SERVER_SRC" ]; then SERVER_SRC="$1"; else CLI_SRC="$1"; fi ;;
    esac
    shift
done
case "$ACCESS" in ""|lan|nginx|apache|proxy) ;; *) die "--access lan|nginx|apache|proxy" ;; esac
if [ "$YES" -eq 0 ] && [ -t 0 ] && [ -t 1 ]; then INTERACTIVE=1; fi

if [ "$PACKAGE" -eq 1 ]; then
    BIN=/usr/bin/homesmart-server
    [ -x "$BIN" ] || die "$BIN $(t "missing (package mode)" "absent (mode paquet)")"
else
    [ -n "$SERVER_SRC" ] || die "$(t "usage" "utilisation") : sudo $0 ./homesmart-server [./homesmart-cli] [options]"
    [ -f "$SERVER_SRC" ] || die "$SERVER_SRC $(t "not found (build it with" "introuvable (compile-le avec") : cargo build --release --no-default-features --features server --bin homesmart-server --bin homesmart-cli)"
    BIN=/usr/local/bin/homesmart-server
fi

if [ "$PACKAGE" -eq 1 ]; then PM=package
elif command -v apt-get >/dev/null; then PM=apt
elif command -v dnf >/dev/null; then PM=dnf
elif command -v pacman >/dev/null; then PM=pacman
else PM=none
fi

# --- Questions -----------------------------------------------------------------------------------
EXISTING=0
[ -f /etc/homesmart/server.json ] && EXISTING=1
CONFIGURE_ACCESS=1
if [ "$INTERACTIVE" -eq 1 ]; then
    echo
    say "$(t "HomeSmart server installation" "Installation du serveur HomeSmart")"
    note "$(t "Enter keeps the answer in [brackets]." "Entrée garde la réponse entre [crochets].")"
    echo
fi
if [ "$EXISTING" -eq 1 ] && [ "$RECONFIGURE" -eq 0 ] && [ -z "$ACCESS" ] && [ -z "$LISTEN_OPT" ]; then
    choose MODE "$(t "HomeSmart is already installed here (its data and accounts are kept in any case):" "HomeSmart est déjà installé ici (ses données et ses comptes sont gardés dans tous les cas) :")" 1 \
        "update|$(t "Update: keep the settings (listening address, proxy, certificate)" "Mettre à jour : garder les réglages (écoute, proxy, certificat)")" \
        "reconfigure|$(t "Reconfigure the access (home network, Internet through nginx or Apache…)" "Reconfigurer l'accès (réseau local, Internet par nginx ou Apache…)")"
    [ "$MODE" = update ] && CONFIGURE_ACCESS=0
fi

LISTEN="0.0.0.0:8130" PUBLIC_URL="" PROXY=""
if [ "$CONFIGURE_ACCESS" -eq 1 ]; then
    if [ -z "$ACCESS" ]; then
        if [ -n "$LISTEN_OPT" ]; then ACCESS=custom
        else
            [ "$INTERACTIVE" -eq 1 ] && echo
            choose ACCESS "$(t "Where should HomeSmart be reachable from?" "D'où HomeSmart doit-il être joignable ?")" 1 \
                "lan|$(t "The home network only (https://<this machine>:8130)" "Le réseau de la maison seulement (https://<cette machine>:8130)")" \
                "nginx|$(t "The Internet too, through nginx with a Let's Encrypt certificate" "Internet aussi, par nginx avec un certificat Let's Encrypt")" \
                "apache|$(t "The Internet too, through Apache with a Let's Encrypt certificate" "Internet aussi, par Apache avec un certificat Let's Encrypt")" \
                "proxy|$(t "Behind a proxy I already run (127.0.0.1:8130 only)" "Derrière un proxy que j'ai déjà (127.0.0.1:8130 seulement)")"
        fi
    fi
    case "$ACCESS" in
        lan) LISTEN="0.0.0.0:8130" ;;
        proxy)
            LISTEN="127.0.0.1:8130"
            ask PUBLIC_URL "$(t "Public address of your proxy (e.g. https://maison.example.com, empty: none):" "Adresse publique de ton proxy (ex. https://maison.exemple.fr, vide : aucune) :")" "" ;;
        nginx|apache)
            PROXY="$ACCESS"
            while [ -z "$DOMAIN" ]; do
                ask DOMAIN "$(t "Public name of the house (its DNS must point to your Internet box):" "Nom public de la maison (son DNS doit pointer vers ta box Internet) :")" ""
                [ "$INTERACTIVE" -eq 1 ] || [ -n "$DOMAIN" ] || die "--domain $(t "is needed with --access" "est nécessaire avec --access") $ACCESS"
            done
            DOMAIN="${DOMAIN#https://}"; DOMAIN="${DOMAIN%%/*}"
            [[ "$DOMAIN" =~ ^[A-Za-z0-9.-]+\.[A-Za-z]{2,}$ ]] || die "$(t "not a domain name" "pas un nom de domaine") : $DOMAIN"
            PUBLIC_URL="https://$DOMAIN"
            if command -v getent >/dev/null; then
                RESOLVED="$(getent ahosts "$DOMAIN" 2>/dev/null | awk '{print $1}' | sort -u | tr '\n' ' ' || true)"
                if [ -z "$RESOLVED" ]; then
                    warn "$(t "$DOMAIN does not resolve yet: Let's Encrypt will fail until its DNS points to your box." "$DOMAIN ne se résout pas encore : Let's Encrypt échouera tant que son DNS ne pointe pas vers ta box.")"
                else
                    note "$DOMAIN → $RESOLVED"
                    note "$(t "Check it is the public address of your box, and that the box forwards ports 80 and 443 to this machine." "Vérifie que c'est l'adresse publique de ta box, et que la box redirige les ports 80 et 443 vers cette machine.")"
                fi
            fi
            ask EMAIL "$(t "E-mail for Let's Encrypt expiry notices (optional):" "E-mail pour les avis d'expiration de Let's Encrypt (facultatif) :")" "$EMAIL"
            if [ "$AGREE_TOS" -eq 0 ]; then
                [ "$INTERACTIVE" -eq 1 ] || die "$(t "with --yes, add --agree-tos once you have read the Let's Encrypt terms" "avec --yes, ajoute --agree-tos après avoir lu les conditions de Let's Encrypt") : https://letsencrypt.org/repository/"
                note "$(t "Let's Encrypt terms (Subscriber Agreement):" "Conditions de Let's Encrypt (Subscriber Agreement) :") https://letsencrypt.org/repository/"
                ask_yn AGREE_TOS "$(t "Do you accept them?" "Les acceptes-tu ?")" n
                [ "$AGREE_TOS" -eq 1 ] || die "$(t "no certificate without accepting the terms: rerun and choose another access" "pas de certificat sans accepter les conditions : relance et choisis un autre accès")"
            fi
            if [ -z "$LAN_TOO" ]; then
                ask_yn LAN_TOO "$(t "Also reachable directly on the home network (port 8130, handy when the box cannot loop back)?" "Joignable aussi directement sur le réseau de la maison (port 8130, pratique si la box ne sait pas reboucler) ?")" y
            fi
            if [ "$LAN_TOO" -eq 1 ]; then LISTEN="0.0.0.0:8130"; else LISTEN="127.0.0.1:8130"; fi ;;
        custom) LISTEN="$LISTEN_OPT" ;;
    esac
    [ -n "$LISTEN_OPT" ] && LISTEN="$LISTEN_OPT"
    # Written as is into server.json: only an address and a port, only an https:// address.
    [[ "$LISTEN" =~ ^([0-9.]+|\[[0-9A-Fa-f:.]+\]):[0-9]{1,5}$ ]] || die "$(t "listening address must be address:port (e.g. 0.0.0.0:8130 or [::]:8130)" "l'adresse d'écoute doit être adresse:port (ex. 0.0.0.0:8130 ou [::]:8130)") : $LISTEN"
    PUBLIC_URL="${PUBLIC_URL%/}"
    [ -n "$PUBLIC_URL" ] && [[ "$PUBLIC_URL" != *://* ]] && PUBLIC_URL="https://$PUBLIC_URL"
    [ -z "$PUBLIC_URL" ] || [[ "$PUBLIC_URL" =~ ^https://[A-Za-z0-9.-]+(:[0-9]{1,5})?$ ]] || die "$(t "public address must be https://name or https://name:port" "l'adresse publique doit être https://nom ou https://nom:port") : $PUBLIC_URL"
fi

if [ -z "$WITH_FFMPEG" ]; then ask_yn WITH_FFMPEG "$(t "Install FFmpeg (H.265 cameras, exporting recordings)?" "Installer FFmpeg (caméras H.265, export des enregistrements) ?")" "$([ "$INTERACTIVE" -eq 1 ] && echo y || echo n)"; fi
if [ -z "$WITH_F2B" ]; then ask_yn WITH_F2B "$(t "Install fail2ban (firewall ban of addresses that keep failing to log in)?" "Installer fail2ban (blocage par le pare-feu des adresses qui ratent leurs connexions en série) ?")" "$([ -n "$PROXY" ] && [ "$INTERACTIVE" -eq 1 ] && echo y || echo n)"; fi

FIREWALL=""
if command -v ufw >/dev/null && ufw status 2>/dev/null | grep -qiE "active|actif"; then FIREWALL=ufw
elif command -v firewall-cmd >/dev/null && firewall-cmd --state >/dev/null 2>&1; then FIREWALL=firewalld
fi
PORTS=""
if [ "$CONFIGURE_ACCESS" -eq 1 ]; then
    [ -n "$PROXY" ] && PORTS="80 443"
    [[ "$LISTEN" != 127.* && "$LISTEN" != "[::1]"* ]] && PORTS="$PORTS ${LISTEN##*:}"
    PORTS="$(echo "$PORTS" | xargs)"
fi
if [ -z "$OPEN_FW" ]; then
    OPEN_FW=0
    if [ -n "$FIREWALL" ] && [ -n "$PORTS" ]; then
        # Without questions (--yes, packages): never opened unless --open-firewall is given.
        ask_yn OPEN_FW "$(t "Open port(s) $PORTS in $FIREWALL?" "Ouvrir le(s) port(s) $PORTS dans $FIREWALL ?")" "$([ "$INTERACTIVE" -eq 1 ] && echo y || echo n)"
    fi
fi

if [ "$INTERACTIVE" -eq 1 ] && [ -z "$IMPORT" ]; then
    ask IMPORT "$(t "File exported from another HomeSmart to import (homesmart-server export; empty: none):" "Fichier exporté d'un autre HomeSmart à importer (homesmart-server export ; vide : aucun) :")" ""
fi
[ -z "$IMPORT" ] || [ -f "$IMPORT" ] || die "$IMPORT $(t "not found" "introuvable")"

# --- Summary -------------------------------------------------------------------------------------
yn() { [ "$1" = 1 ] && t "yes" "oui" || t "no" "non"; }
echo
say "$(t "Summary" "Récapitulatif")"
if [ "$CONFIGURE_ACCESS" -eq 1 ]; then
    note "$(t "Listening" "Écoute") :            $LISTEN (HTTPS)"
    [ -n "$PROXY" ] && note "$(t "Web server" "Serveur web") :        $PROXY, https://$DOMAIN ($(t "Let's Encrypt certificate" "certificat Let's Encrypt"))"
    [ -n "$PUBLIC_URL" ] && note "$(t "Public address" "Adresse publique") :   $PUBLIC_URL"
else
    note "$(t "Settings" "Réglages") :           $(t "kept" "gardés") (/etc/homesmart/server.json)"
fi
note "FFmpeg :             $(yn "$WITH_FFMPEG")"
note "fail2ban :           $(yn "$WITH_F2B")"
[ -n "$FIREWALL" ] && [ -n "$PORTS" ] && note "$(t "Firewall" "Pare-feu") ($FIREWALL) : $([ "$OPEN_FW" = 1 ] && echo "$(t "open" "ouvrir") $PORTS" || t "unchanged" "inchangé")"
[ -n "$IMPORT" ] && note "Import :             $IMPORT"
if [ "$INTERACTIVE" -eq 1 ]; then
    ask_yn GO "$(t "Install now?" "Installer maintenant ?")" y
    [ "$GO" -eq 1 ] || die "$(t "nothing changed" "rien n'a été modifié")"
fi
echo

# --- Packages ------------------------------------------------------------------------------------
# Not from a package's scripts: apt / dnf / pacman hold their lock while they run them (the
# package declares its dependencies itself).
pkgs=(ca-certificates)
[ "$WITH_FFMPEG" -eq 1 ] && pkgs+=(ffmpeg)
[ "$WITH_F2B" -eq 1 ] && pkgs+=(fail2ban)
case "$PROXY:$PM" in
    nginx:apt) pkgs+=(nginx certbot openssl) ;;
    nginx:dnf) pkgs+=(nginx certbot openssl) ;;
    nginx:pacman) pkgs+=(nginx certbot openssl) ;;
    apache:apt) pkgs+=(apache2 certbot openssl) ;;
    apache:dnf) pkgs+=(httpd mod_ssl certbot openssl) ;;
    apache:pacman) pkgs+=(apache certbot openssl) ;;
esac
case "$PM" in
    # Waits for the dpkg lock (automatic updates often hold it right after boot).
    apt) say "apt : ${pkgs[*]}"; DEBIAN_FRONTEND=noninteractive apt-get -o DPkg::Lock::Timeout=600 install -y "${pkgs[@]}" ;;
    dnf)
        if [ "$WITH_FFMPEG" -eq 1 ] && ! dnf -q list --available ffmpeg >/dev/null 2>&1; then
            warn "$(t "ffmpeg is not in the enabled repositories: enable RPM Fusion (Fedora) or EPEL + RPM Fusion (RHEL/Rocky/Alma), then rerun" "ffmpeg n'est pas dans les dépôts activés : active RPM Fusion (Fedora) ou EPEL + RPM Fusion (RHEL/Rocky/Alma), puis relance")"
            keep=(); for p in "${pkgs[@]}"; do [ "$p" = ffmpeg ] || keep+=("$p"); done; pkgs=("${keep[@]}")
        fi
        if [ -n "$PROXY" ] && ! dnf -q list certbot >/dev/null 2>&1; then
            say "EPEL (certbot)"
            dnf install -y epel-release || warn "$(t "EPEL could not be enabled: install certbot yourself" "EPEL n'a pas pu être activé : installe certbot toi-même")"
        fi
        say "dnf : ${pkgs[*]}"; dnf install -y "${pkgs[@]}" ;;
    pacman) say "pacman : ${pkgs[*]}"; pacman -S --needed --noconfirm "${pkgs[@]}" ;;
    none) warn "$(t "unknown package manager: install these yourself" "gestionnaire de paquets inconnu : installe toi-même") : ${pkgs[*]}" ;;
esac

# --- User and folders ----------------------------------------------------------------------------
NOLOGIN="$(command -v nologin || echo /usr/sbin/nologin)"
if ! id homesmart >/dev/null 2>&1; then
    say "$(t "system user homesmart" "utilisateur système homesmart")"
    useradd --system --home-dir /var/lib/homesmart --no-create-home --shell "$NOLOGIN" --user-group homesmart
fi
# USB radio sticks (Zigbee, Z-Wave) belong to the group of the serial ports: uucp on Arch, else dialout.
[ -f /etc/arch-release ] && serial_group=uucp || serial_group=dialout
if getent group "$serial_group" >/dev/null; then usermod -aG "$serial_group" homesmart; fi
install -d -m 0750 -o root -g homesmart /etc/homesmart
install -d -m 0700 -o homesmart -g homesmart /var/lib/homesmart
install -d -m 0750 -o homesmart -g homesmart /var/log/homesmart
# fail2ban refuses to start (all its jails, ssh included) while a jail's log file is missing.
# The service's folders belong to it: root reads and writes in them only with the service's rights
# (a link planted there cannot lead root to another file).
as_service() { runuser -u homesmart -- "$@"; }
as_service sh -c 'umask 027; [ -e "$1" ] || : > "$1"' _ /var/log/homesmart/connections.log
# The server's certificate, pinned by nginx / Apache: read with the service's rights, and installed
# only if it is a certificate (never a key, never anything else).
copy_service_cert() {
    local tmp
    tmp="$(mktemp)"
    if as_service cat /var/lib/homesmart/tls/cert.pem > "$tmp" 2>/dev/null \
        && grep -q '^-----BEGIN CERTIFICATE-----' "$tmp" && ! grep -q 'PRIVATE KEY' "$tmp" \
        && { ! command -v openssl >/dev/null || openssl x509 -noout -in "$tmp" 2>/dev/null; }; then
        install -m 0644 "$tmp" "$1"
    else
        warn "$(t "server certificate unreadable or not a certificate: $1 not updated" "certificat du serveur illisible ou pas un certificat : $1 pas mis à jour")"
    fi
    rm -f "$tmp"
}

if [ "$PACKAGE" -eq 0 ]; then
    say "$(t "binaries in /usr/local/bin" "programmes dans /usr/local/bin")"
    install -m 0755 "$SERVER_SRC" "$BIN"
    [ -n "$CLI_SRC" ] && install -m 0755 "$CLI_SRC" /usr/local/bin/homesmart-cli
fi

# --- Settings ------------------------------------------------------------------------------------
if [ "$CONFIGURE_ACCESS" -eq 1 ] || [ ! -f /etc/homesmart/server.json ]; then
    if [ -f /etc/homesmart/server.json ]; then
        cp -p /etc/homesmart/server.json "/etc/homesmart/server.json.$(date +%Y%m%d-%H%M%S)"
    fi
    say "$(t "settings" "réglages") /etc/homesmart/server.json ($LISTEN)"
    {
        echo "{"
        echo "  \"listen\": [\"$LISTEN\"],"
        echo "  \"tls\": { \"mode\": \"auto\" },"
        if [ -n "$PUBLIC_URL" ]; then
            echo "  \"trusted_proxies\": [\"127.0.0.1\", \"::1\"],"
            echo "  \"public_url\": \"$PUBLIC_URL\""
        else
            echo "  \"trusted_proxies\": [\"127.0.0.1\", \"::1\"]"
        fi
        echo "}"
    } > /etc/homesmart/server.json
    # Settings changed from the web page (/var/lib/homesmart/server.web.json) would override these:
    # only "first configuration done" is kept.
    WEB=/var/lib/homesmart/server.web.json
    if [ -e "$WEB" ] || [ -L "$WEB" ]; then
        if as_service grep -q '"setup_done": *true' "$WEB" 2>/dev/null; then
            printf '{\n  "setup_done": true\n}\n' | as_service sh -c 'umask 077; rm -f "$1"; cat > "$1"' _ "$WEB"
        else
            rm -f "$WEB"
        fi
    fi
fi
chown root:homesmart /etc/homesmart/server.json
chmod 0640 /etc/homesmart/server.json
LISTEN_NOW="$(tr -d '\n' < /etc/homesmart/server.json | grep -oE '"listen"[^]]*' | grep -oE '"[^"]+"' | sed -n '2p' | tr -d '"' || true)"
LISTEN_NOW="${LISTEN_NOW:-$LISTEN}"
# Listening address changed from the web page (applied over server.json by the server). That file
# belongs to the service: what it says is used only if it is a plain address:port (it ends up in
# root's sed, the fail2ban jail and the nginx / Apache configuration).
if [ -f /var/lib/homesmart/server.web.json ]; then
    WEB_LISTEN="$(as_service cat /var/lib/homesmart/server.web.json 2>/dev/null | tr -d '\n' | grep -oE '"listen"[^]]*' | grep -oE '"[^"]+"' | sed -n '2p' | tr -d '"' || true)"
    if [[ "$WEB_LISTEN" =~ ^([0-9.]+|\[[0-9A-Fa-f:.]+\]):[0-9]{1,5}$ ]]; then
        LISTEN_NOW="$WEB_LISTEN"
    elif [ -n "$WEB_LISTEN" ]; then
        warn "$(t "listening address from the web page ignored (not address:port)" "adresse d'écoute de la page ignorée (pas adresse:port)")"
    fi
fi
PORT="${LISTEN_NOW##*:}"
[[ "$PORT" =~ ^[0-9]{1,5}$ ]] && [ "$PORT" -ge 1 ] && [ "$PORT" -le 65535 ] || die "$(t "listening port unreadable" "port d'écoute illisible") : $LISTEN_NOW"
PUBLIC_NOW="$(tr -d '\n' < /etc/homesmart/server.json | grep -oE '"public_url" *: *"[^"]*"' | sed -E 's/.*"([^"]*)"$/\1/' || true)"

# --- Encryption key of the data at rest ----------------------------------------------------------
SYSTEMD_VERSION="$(systemctl --version | awk 'NR==1 {print $2}')"
if command -v systemd-creds >/dev/null && [ "${SYSTEMD_VERSION:-0}" -ge 250 ]; then
    if [ ! -f /etc/homesmart/homesmart.key.cred ]; then
        say "$(t "data key encrypted by systemd-creds" "clé des données chiffrée par systemd-creds") ($(systemd-creds has-tpm2 >/dev/null 2>&1 && echo 'TPM2 + machine key' || echo 'machine key'))"
        umask 077
        head -c 32 /dev/urandom | systemd-creds encrypt --name=homesmart.key - /etc/homesmart/homesmart.key.cred
        umask 022
    fi
    chmod 0400 /etc/homesmart/homesmart.key.cred
    CREDENTIAL="LoadCredentialEncrypted=homesmart.key:/etc/homesmart/homesmart.key.cred"
else
    warn "systemd $SYSTEMD_VERSION < 250 : $(t "no systemd-creds, the data key is a root-only file" "pas de systemd-creds, la clé des données est un fichier lisible par root seul")"
    if [ ! -f /etc/homesmart/homesmart.key ]; then
        umask 077
        head -c 32 /dev/urandom > /etc/homesmart/homesmart.key
        umask 022
    fi
    chown root:root /etc/homesmart/homesmart.key
    chmod 0400 /etc/homesmart/homesmart.key
    CREDENTIAL="LoadCredential=homesmart.key:/etc/homesmart/homesmart.key"
fi

# --- systemd unit, admin helper, logs ------------------------------------------------------------
TEMPLATES="$HERE"
[ -f "$TEMPLATES/homesmart.service" ] || TEMPLATES=/usr/share/homesmart
say "$(t "unit" "unité") /etc/systemd/system/homesmart.service"
sed -e "s|@BIN@|$BIN|g" -e "s|@CREDENTIAL@|$CREDENTIAL|g" "$TEMPLATES/homesmart.service" > /etc/systemd/system/homesmart.service
chmod 0644 /etc/systemd/system/homesmart.service
sed -e "s|@BIN@|$BIN|g" -e "s|@CREDENTIAL@|$CREDENTIAL|g" "$TEMPLATES/homesmart-admin" > /usr/local/sbin/homesmart-admin
chmod 0755 /usr/local/sbin/homesmart-admin
install -D -m 0644 "$TEMPLATES/logrotate/homesmart" /etc/logrotate.d/homesmart
# Updates from the signed releases (installed by this script only: a package updates through apt,
# dnf or pacman). The service asks by dropping /var/lib/homesmart/update.request; root does the rest.
UPDATES=0
if [ "$PACKAGE" -eq 0 ] && [ -f "$TEMPLATES/homesmart-update.service" ]; then
    UPDATES=1
    install -d -m 0755 -o root -g root /var/lib/homesmart-update
    sed -e "s|@BIN@|$BIN|g" "$TEMPLATES/homesmart-update.service" > /etc/systemd/system/homesmart-update.service
    install -m 0644 "$TEMPLATES/homesmart-update.path" /etc/systemd/system/homesmart-update.path
    chmod 0644 /etc/systemd/system/homesmart-update.service
fi
if command -v fail2ban-client >/dev/null; then
    say "fail2ban : $(t "HomeSmart filter and jail" "filtre et prison HomeSmart")"
    install -D -m 0644 "$TEMPLATES/fail2ban/filter.d/homesmart.conf" /etc/fail2ban/filter.d/homesmart.conf
    # The ban covers the server's own port (and 443 for nginx / Apache).
    install -d /etc/fail2ban/jail.d
    sed -e "s|^port .*|port     = $PORT,443|" "$TEMPLATES/fail2ban/jail.d/homesmart.local" > /etc/fail2ban/jail.d/homesmart.local
    chmod 0644 /etc/fail2ban/jail.d/homesmart.local
    systemctl enable fail2ban >/dev/null 2>&1 || true
    systemctl reload fail2ban 2>/dev/null || systemctl restart fail2ban || warn "$(t "fail2ban did not reload" "fail2ban ne s'est pas rechargé")"
fi

systemctl daemon-reload
systemctl enable homesmart.service >/dev/null
if [ "$UPDATES" -eq 1 ]; then
    systemctl enable --now homesmart-update.path >/dev/null 2>&1 || warn "$(t "homesmart-update.path did not start: updates from the web page unavailable" "homesmart-update.path n'a pas démarré : pas de mise à jour depuis la page")"
fi

# --- Import --------------------------------------------------------------------------------------
if [ -n "$IMPORT" ]; then
    say "import $IMPORT"
    systemctl stop homesmart.service 2>/dev/null || true
    /usr/local/sbin/homesmart-admin import "$IMPORT"
fi

systemctl restart homesmart.service
say "$(t "waiting for the server…" "attente du serveur…")"
for _ in $(seq 1 30); do
    [ -f /var/lib/homesmart/tls/cert.pem ] && break
    sleep 1
done
systemctl --no-pager --lines=5 status homesmart.service || true

# --- nginx / Apache and the Let's Encrypt certificate --------------------------------------------
ACME=/var/www/homesmart-acme
# Tests without a real domain (HOMESMART_INSTALL_TEST_CERT=1): local certificate instead of Let's Encrypt.
TEST_CERT="${HOMESMART_INSTALL_TEST_CERT:-0}"

selinux_proxy() {
    if command -v getenforce >/dev/null && [ "$(getenforce 2>/dev/null)" != Disabled ]; then
        setsebool -P httpd_can_network_connect 1 || warn "SELinux : setsebool httpd_can_network_connect"
    fi
}

web_reload() {
    case "$PROXY" in
        nginx) nginx -t && { systemctl enable nginx >/dev/null 2>&1 || true; systemctl reload-or-restart nginx; } ;;
        apache)
            local ctl unit
            ctl="$(command -v apache2ctl || command -v apachectl)"; unit="$WEB_UNIT"
            "$ctl" configtest && { systemctl enable "$unit" >/dev/null 2>&1 || true; systemctl reload-or-restart "$unit"; } ;;
    esac
}

nginx_conf_path() {
    if [ -d /etc/nginx/sites-available ]; then echo /etc/nginx/sites-available/homesmart.conf
    else
        install -d /etc/nginx/conf.d
        # Arch: nginx.conf does not read conf.d by default.
        if ! grep -qE 'include +(/etc/nginx/)?conf\.d/\*\.conf' /etc/nginx/nginx.conf; then
            sed -i -E '0,/^[[:space:]]*http[[:space:]]*\{/s//&\n    include \/etc\/nginx\/conf.d\/*.conf;/' /etc/nginx/nginx.conf
        fi
        echo /etc/nginx/conf.d/homesmart.conf
    fi
}

# nginx_write CERT KEY: virtual host (empty CERT: port 80 only, for the Let's Encrypt challenge).
nginx_write() {
    local cert="$1" key="$2" conf v listen443 h2=""
    conf="$(nginx_conf_path)"
    # "http2 on;" from nginx 1.25.1; before, "listen 443 ssl http2".
    v="$(nginx -v 2>&1 | grep -oE '[0-9]+\.[0-9]+\.[0-9]+' | head -1)"
    if [ "$(printf '%s\n1.25.1\n' "${v:-0.0.0}" | sort -V | head -1)" = 1.25.1 ]; then
        listen443="ssl"; h2="    http2 on;"
    else
        listen443="ssl http2"
    fi
    {
        echo "# HomeSmart : written by install.sh (rerun it to change). Docs: docs/SERVER.md"
        echo "map \$http_upgrade \$homesmart_upgrade { default upgrade; '' close; }"
        echo
        echo "server {"
        echo "    listen 80;"
        echo "    listen [::]:80;"
        echo "    server_name $DOMAIN;"
        echo "    location /.well-known/acme-challenge/ { root $ACME; }"
        echo "    location / { return 301 https://\$host\$request_uri; }"
        echo "}"
        if [ -n "$cert" ]; then
            cat <<EOF

server {
    listen 443 $listen443;
    listen [::]:443 $listen443;
$h2
    server_name $DOMAIN;
    ssl_certificate     $cert;
    ssl_certificate_key $key;
    ssl_protocols       TLSv1.2 TLSv1.3;
    client_max_body_size 16m;

    location / {
        proxy_pass https://127.0.0.1:${PORT};
        # HTTPS to the HomeSmart server too, its certificate pinned.
        proxy_ssl_verify on;
        proxy_ssl_trusted_certificate /etc/nginx/homesmart-upstream.pem;
        proxy_ssl_name homesmart;
        proxy_ssl_server_name on;
        # Real-time channel of the clients (WebSocket).
        proxy_http_version 1.1;
        proxy_set_header Upgrade \$http_upgrade;
        proxy_set_header Connection \$homesmart_upgrade;
        proxy_set_header Host \$http_host;
        proxy_set_header X-Forwarded-For \$proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto https;
        proxy_read_timeout 1h;
        proxy_buffering off;
    }
}
EOF
        fi
    } > "$conf"
    if [ -d /etc/nginx/sites-enabled ]; then
        ln -sf "$conf" /etc/nginx/sites-enabled/homesmart.conf
    fi
}

apache_conf_path() {
    if [ -d /etc/apache2/sites-available ]; then echo /etc/apache2/sites-available/homesmart.conf
    elif [ -d /etc/httpd/conf.d ]; then echo /etc/httpd/conf.d/homesmart.conf
    else
        # Arch: modules and file to add to httpd.conf.
        local main=/etc/httpd/conf/httpd.conf
        for m in ssl proxy proxy_http proxy_wstunnel headers socache_shmcb rewrite; do
            sed -i -E "s|^#(LoadModule ${m}_module )|\1|" "$main"
        done
        grep -q '^Listen 443' "$main" || echo "Listen 443" >> "$main"
        grep -q 'extra/homesmart.conf' "$main" || echo "Include conf/extra/homesmart.conf" >> "$main"
        echo /etc/httpd/conf/extra/homesmart.conf
    fi
}

apache_write() {
    local cert="$1" key="$2" conf v
    conf="$(apache_conf_path)"
    # WebSocket through ProxyPass ... upgrade=websocket: Apache 2.4.47 or later.
    v="$({ apache2ctl -v 2>/dev/null || apachectl -v 2>/dev/null || httpd -v 2>/dev/null; } | grep -oE 'Apache/[0-9.]+' | head -1 | cut -d/ -f2)"
    if [ -n "$v" ] && [ "$(printf '%s\n2.4.47\n' "$v" | sort -V | head -1)" != 2.4.47 ]; then
        warn "Apache $v < 2.4.47 : $(t "the clients' real-time channel (WebSocket) will not pass: prefer nginx" "le canal temps réel des clients (WebSocket) ne passera pas : préfère nginx")"
    fi
    {
        echo "# HomeSmart : written by install.sh (rerun it to change). Docs: docs/SERVER.md"
        cat <<EOF
<VirtualHost *:80>
    ServerName $DOMAIN
    Alias /.well-known/acme-challenge/ $ACME/.well-known/acme-challenge/
    <Directory "$ACME">
        Require all granted
    </Directory>
    RewriteEngine On
    RewriteCond %{REQUEST_URI} !^/\.well-known/acme-challenge/
    RewriteRule ^ https://%{HTTP_HOST}%{REQUEST_URI} [R=301,L]
</VirtualHost>
EOF
        if [ -n "$cert" ]; then
            cat <<EOF

<VirtualHost *:443>
    ServerName $DOMAIN
    SSLEngine on
    SSLCertificateFile    $cert
    SSLCertificateKeyFile $key

    # HTTPS to the HomeSmart server, its certificate pinned: the only one accepted. Its names are
    # not the public one, which ProxyPreserveHost makes Apache check: name check off.
    SSLProxyEngine on
    SSLProxyVerify require
    SSLProxyCACertificateFile $UPSTREAM_PEM
    SSLProxyCheckPeerName off

    ProxyPreserveHost On
    RequestHeader set X-Forwarded-Proto "https"
    ProxyPass        / https://127.0.0.1:${PORT}/ upgrade=websocket timeout=3600
    ProxyPassReverse / https://127.0.0.1:${PORT}/
</VirtualHost>
EOF
        fi
    } > "$conf"
    if command -v a2ensite >/dev/null; then
        a2enmod -q ssl proxy proxy_http proxy_wstunnel headers rewrite >/dev/null
        a2ensite -q homesmart >/dev/null
    fi
}

# Our virtual host for the web server not (or no longer) chosen: removed, so that changing the
# access really closes the old way in.
remove_proxy_conf() {
    case "$1" in
        nginx)
            local found=0
            for f in /etc/nginx/sites-enabled/homesmart.conf /etc/nginx/sites-available/homesmart.conf /etc/nginx/conf.d/homesmart.conf; do
                [ -e "$f" ] && { rm -f "$f"; found=1; }
            done
            if [ "$found" -eq 1 ]; then
                say "nginx : $(t "HomeSmart virtual host removed" "hôte virtuel HomeSmart retiré")"
                systemctl is-active --quiet nginx && { nginx -t >/dev/null 2>&1 && systemctl reload nginx || warn "nginx -t"; }
            fi ;;
        apache)
            local found=0 f
            if [ -e /etc/apache2/sites-enabled/homesmart.conf ]; then a2dissite -q homesmart >/dev/null; found=1; fi
            for f in /etc/apache2/sites-available/homesmart.conf /etc/httpd/conf.d/homesmart.conf /etc/httpd/conf/extra/homesmart.conf; do
                [ -e "$f" ] && { rm -f "$f"; found=1; }
            done
            [ -f /etc/httpd/conf/httpd.conf ] && sed -i '/^Include conf\/extra\/homesmart.conf$/d' /etc/httpd/conf/httpd.conf
            if [ "$found" -eq 1 ]; then
                say "Apache : $(t "HomeSmart virtual host removed" "hôte virtuel HomeSmart retiré")"
                for u in apache2 httpd; do systemctl is-active --quiet "$u" && systemctl reload "$u"; done
            fi ;;
    esac
    return 0
}

if [ "$CONFIGURE_ACCESS" -eq 1 ]; then
    [ "$PROXY" = nginx ] || remove_proxy_conf nginx
    [ "$PROXY" = apache ] || remove_proxy_conf apache
fi

if [ -n "$PROXY" ] && [ "$CONFIGURE_ACCESS" -eq 1 ]; then
    say "$PROXY : https://$DOMAIN → https://127.0.0.1:$PORT"
    install -d -m 0755 "$ACME" "$ACME/.well-known" "$ACME/.well-known/acme-challenge"
    selinux_proxy
    if [ "$PROXY" = nginx ]; then
        UPSTREAM_PEM=/etc/nginx/homesmart-upstream.pem
    else
        if [ -d /etc/apache2 ]; then UPSTREAM_PEM=/etc/apache2/homesmart-upstream.pem; WEB_UNIT=apache2
        else UPSTREAM_PEM=/etc/httpd/homesmart-upstream.pem; WEB_UNIT=httpd; fi
    fi
    # Certificate of the HomeSmart server, pinned by the proxy.
    copy_service_cert "$UPSTREAM_PEM"
    LE_DIR="/etc/letsencrypt/live/$DOMAIN"
    if [ "$TEST_CERT" = 1 ]; then
        LE_DIR="/etc/homesmart/test-cert"
        warn "HOMESMART_INSTALL_TEST_CERT=1 : $(t "local test certificate instead of Let's Encrypt" "certificat local d'essai à la place de Let's Encrypt")"
        install -d -m 0755 "$LE_DIR"
        [ -f "$LE_DIR/fullchain.pem" ] || openssl req -x509 -newkey rsa:2048 -nodes -days 30 -subj "/CN=$DOMAIN" -addext "subjectAltName=DNS:$DOMAIN" \
            -keyout "$LE_DIR/privkey.pem" -out "$LE_DIR/fullchain.pem" 2>/dev/null
    fi
    if [ ! -f "$LE_DIR/fullchain.pem" ]; then
        "${PROXY}_write" "" ""
        web_reload
        say "Let's Encrypt : $DOMAIN"
        reload_cmd="systemctl reload nginx"
        [ "$PROXY" = apache ] && reload_cmd="systemctl reload $WEB_UNIT"
        mail=(--register-unsafely-without-email)
        [ -n "$EMAIL" ] && mail=(--email "$EMAIL")
        if ! certbot certonly --webroot -w "$ACME" -d "$DOMAIN" --non-interactive --agree-tos "${mail[@]}" --deploy-hook "$reload_cmd"; then
            warn "$(t "no certificate yet: check that $DOMAIN points to your box and that ports 80 and 443 are forwarded to this machine, then rerun: sudo $0 --reconfigure" "pas encore de certificat : vérifie que $DOMAIN pointe vers ta box et que les ports 80 et 443 sont redirigés vers cette machine, puis relance : sudo $0 --reconfigure")"
            LE_DIR=""
        fi
    fi
    if [ -n "$LE_DIR" ]; then
        "${PROXY}_write" "$LE_DIR/fullchain.pem" "$LE_DIR/privkey.pem"
        web_reload
    fi
elif [ -n "$(ls /etc/nginx/homesmart-upstream.pem /etc/apache2/homesmart-upstream.pem /etc/httpd/homesmart-upstream.pem 2>/dev/null)" ]; then
    # Update: the proxy keeps pinning the server's certificate (copied again in case it changed).
    for pem in /etc/nginx/homesmart-upstream.pem /etc/apache2/homesmart-upstream.pem /etc/httpd/homesmart-upstream.pem; do
        [ -f "$pem" ] && copy_service_cert "$pem"
    done
fi

# --- Firewall ------------------------------------------------------------------------------------
if [ "$OPEN_FW" = 1 ] && [ -n "$PORTS" ]; then
    case "$FIREWALL" in
        ufw) for p in $PORTS; do ufw allow "$p/tcp" >/dev/null; done; say "ufw : $PORTS/tcp" ;;
        firewalld) for p in $PORTS; do firewall-cmd --permanent --add-port="$p/tcp" >/dev/null; done; firewall-cmd --reload >/dev/null; say "firewalld : $PORTS/tcp" ;;
    esac
fi

# --- What next -----------------------------------------------------------------------------------
FP="$(as_service "$BIN" --data /var/lib/homesmart --settings /etc/homesmart/server.json --logs /var/log/homesmart fingerprint 2>/dev/null || true)"
IP="$(hostname -I 2>/dev/null | awk '{print $1}' || true)"
echo
say "$(t "HomeSmart server installed and started." "Serveur HomeSmart installé et démarré.")"
if [[ "$LISTEN_NOW" != 127.* && "$LISTEN_NOW" != "[::1]"* ]]; then
    note "$(t "Administration" "Administration") :  https://${IP:-$(hostname)}:$PORT/admin   ($(t "home network" "réseau de la maison"))"
fi
[ -n "$PUBLIC_NOW" ] && note "$(t "Administration" "Administration") :  $PUBLIC_NOW/admin"
if [[ "$LISTEN_NOW" == 127.* || "$LISTEN_NOW" == "[::1]"* ]] && [ -z "$PUBLIC_NOW" ]; then
    note "$(t "Administration" "Administration") :  $(t "from this machine only" "depuis cette machine seulement") : ssh -L $PORT:127.0.0.1:$PORT <$(t "server" "serveur")>, https://127.0.0.1:$PORT/admin"
fi
note "$(t "Fingerprint" "Empreinte") :       ${FP:-$(t "unavailable yet (see: sudo homesmart-admin fingerprint)" "pas encore disponible (voir : sudo homesmart-admin fingerprint)")}"
note "                   $(t "the browser and the clients show it on the first connection: compare." "le navigateur et les clients la montrent à la première connexion : compare.")"
note "$(t "First login" "Première connexion") : admin / admin. $(t "The page then guides you: your identifier and password, two-factor authentication, Internet access." "La page te guide ensuite : identifiant et mot de passe, double authentification, accès depuis Internet.")"
note "$(t "Lost password" "Mot de passe perdu") : sudo homesmart-admin reset-admin   ($(t "also removes the two-factor authentication" "retire aussi la double authentification"))"
note "$(t "Logs" "Journaux") :            journalctl -u homesmart -f    /var/log/homesmart/connections.log"
if [ "$OPEN_FW" != 1 ] && [ -n "$PORTS" ]; then
    case "$FIREWALL" in
        ufw) note "$(t "Firewall" "Pare-feu") :        $(for p in $PORTS; do printf 'sudo ufw allow %s/tcp  ' "$p"; done)" ;;
        firewalld) note "$(t "Firewall" "Pare-feu") :        $(for p in $PORTS; do printf 'sudo firewall-cmd --permanent --add-port=%s/tcp  ' "$p"; done)sudo firewall-cmd --reload" ;;
    esac
fi
[ "$PACKAGE" -eq 1 ] && [ "$INTERACTIVE" -eq 0 ] && note "$(t "Access (home network, Internet through nginx or Apache)" "Accès (réseau de la maison, Internet par nginx ou Apache)") : sudo /usr/share/homesmart/install.sh --package --reconfigure"
true
