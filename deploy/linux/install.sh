#!/usr/bin/env bash
# HomeSmart server installer: Debian / Ubuntu, RHEL / Rocky / Alma / Fedora, Arch.
#
#   sudo ./install.sh ./homesmart-server [./homesmart-cli]          asks its questions in the terminal
#   sudo ./install.sh ./homesmart-server --yes [options]           no questions (defaults + options)
#   sudo /usr/share/homesmart/install.sh --package                 after a .deb / .rpm / Arch package
#                                                                   (the package itself adds --yes)
# Options (each one answers a question; --yes takes the default for the others):
#   --access MODE      lan    : the home network, https://<this machine>:8130 (default)
#                      direct : the Internet too, straight on port 8130, no web server: a single port to
#                               forward; Let's Encrypt checks the domain by its DNS (Cloudflare)
#                      nginx  : the Internet too, through nginx and a Let's Encrypt certificate
#                      apache : the same with Apache
#                      proxy  : 127.0.0.1:8130 only, behind a proxy you run yourself
#   --domain NAME      public name for direct / nginx / Apache (e.g. maison.example.com)
#   --dns-token-file F Cloudflare API token for direct (Zone / DNS / Edit on the domain's zone); without
#                      it, asked in the terminal; stored encrypted
#   --email ADDRESS    for Let's Encrypt expiry notices (optional)
#   --agree-tos        you accept the Let's Encrypt terms (needed with --yes and direct / nginx / apache)
#   --lan-too / --no-lan   behind nginx / Apache: also reachable directly on the home network (default yes)
#   --listen ADDR      listening address, overrides --access (e.g. 127.0.0.1:8130)
#   --with-ffmpeg      install FFmpeg (H.265 cameras, recordings export)
#   --with-fail2ban    install fail2ban and enable the HomeSmart jail
#   --no-fail2ban      no HomeSmart jail, even if fail2ban is already here (default then: add it)
#   --open-firewall    open the needed ports in ufw / firewalld: the web page's, and, from the home
#                      network only, those where the devices announce themselves
#   --import FILE      data exported from another HomeSmart (homesmart-server export)
#   --recordings DIR   keep the cameras' recordings in DIR/homesmart, e.g. on another disk
#                      ("default": back to /var/lib/homesmart/footage); their size is set in the app
#   --timezone ZONE    time zone of the house, e.g. Europe/Paris: the programmes follow it
#                      ("system": the one of this machine)
#   --reconfigure      existing install: ask the access questions again (default: keep the settings)
#   --lang fr|en       language of the messages (default: the system's)
#   --yes              no questions
#   --plain            no progress gauge: the full output of every command, as it comes
#   --package          binaries already installed by the package manager in /usr/bin
#
# What it does: dedicated system user `homesmart` (no shell), folders /etc/homesmart (0750),
# /var/lib/homesmart (0700) and /var/log/homesmart (0750), encryption key of the data at rest
# (systemd-creds: TPM2 if present, else the machine key), hardened systemd unit, log rotation,
# fail2ban filter; with nginx / Apache: the web server, its virtual host and the certificate. The
# first configuration (accounts, two-factor authentication, Internet access) then happens in the
# web administration page, which the installer prints at the end.
set -euo pipefail
# A command that touches the settings of the terminal from the background must not stop the installation:
# on Ubuntu 26.04, `stty size` (the width of the gauge) is enough, and nothing would wake it up.
trap '' TTOU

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
# While the gauge is on (below), the terminal is on 8 and 9: outputs 1 and 2 go to the log.
OUT=1 ERR=2 GAUGE=0
say() { gauge_clear; printf '\033[1m==>\033[0m %s\n' "$*" >&"$OUT"; gauge_log "==> $*"; gauge_draw; }
note() { gauge_clear; printf '    %s\n' "$*" >&"$OUT"; gauge_draw; }
warn() { gauge_clear; printf '\033[33m%s\033[0m %s\n' "$(t "warning:" "attention :")" "$*" >&"$ERR"; gauge_log "warning: $*"; gauge_draw; }
die() { gauge_clear; printf '\033[31m%s\033[0m %s\n' "$(t "error:" "erreur :")" "$*" >&"$ERR"; gauge_log "error: $*"; GAUGE=0; exit 1; }

# --- Progress gauge ------------------------------------------------------------------------------
# One line kept at the bottom of the terminal: percentage, step, time spent. The output of the
# commands goes to $INSTALL_LOG meanwhile, and its end is shown if one of them fails. Only in a
# terminal: a package's script, a pipe or a log keep the plain output.
INSTALL_LOG=/var/log/homesmart-install.log
G_TOTAL=1 G_DONE=0 G_WEIGHT=0 G_LABEL="" G_KIND="" G_FULL='#' G_EMPTY='-' G_PROG="" G_PID=""
gauge_log() { if [ "$GAUGE" -eq 1 ]; then printf '%s\n' "$*"; fi; }
gauge_clear() { if [ "$GAUGE" -eq 1 ]; then printf '\r\033[K' >&8; fi; }
# gauge_draw [PERCENT OF THE CURRENT STEP] [SPINNER CHARACTER]
gauge_draw() {
    [ "$GAUGE" -eq 1 ] || return 0
    local pct cols width full empty label room
    pct=$(((G_DONE * 100 + G_WEIGHT * ${1:-0}) / G_TOTAL))
    if [ "$pct" -gt 100 ]; then pct=100; fi
    cols="$(stty size <&8 2>/dev/null | cut -d' ' -f2 || true)"
    [[ "$cols" =~ ^[1-9][0-9]*$ ]] || cols=80
    width=$((cols / 3)); if [ "$width" -gt 30 ]; then width=30; fi
    printf -v full '%*s' $((pct * width / 100)) ''
    printf -v empty '%*s' $((width - pct * width / 100)) ''
    room=$((cols - width - 19)); if [ "$room" -lt 0 ]; then room=0; fi
    label="${G_LABEL:0:room}"
    printf '\r\033[K\033[36m%s\033[2m%s\033[0m %3d %% %s %s \033[2m%d:%02d\033[0m' \
        "${full// /$G_FULL}" "${empty// /$G_EMPTY}" "$pct" "${2:- }" "$label" $((SECONDS / 60)) $((SECONDS % 60)) >&8
}
# What the running command says of its own progress (0-100, nothing if it does not say).
gauge_inner() {
    case "$G_KIND" in
        # apt: "dlstatus:3:41.2:…" while downloading, then "pmstatus:package:63.5:…".
        apt) LC_ALL=C awk -F: '/^(dl|pm)status:/ { for (i = 3; i <= NF; i++) if ($i ~ /^[0-9]+([.,][0-9]+)?$/) { n = $i + 0; p = $1 == "dlstatus" ? n * 0.4 : 40 + n * 0.6; break } } END { if (p != "") printf "%d", p }' "$G_PROG" ;;
        # dnf: "(3/12): package" or "[ 3/12] package", then the same count while installing.
        dnf) LC_ALL=C awk 'match($0, /[0-9]+\/[0-9]+/) { split(substr($0, RSTART, RLENGTH), c, "/"); if (c[2] > 0 && c[1] <= c[2]) { n = c[1] / c[2]; n = /Installing|Upgrading|Running|Verifying|Cleanup|Removing/ ? 40 + n * 60 : n * 40; if (n > p) p = n } } END { if (p != "") printf "%d", p }' "$G_PROG" ;;
        # pacman: "Packages (12) …", then one line per package.
        pacman) LC_ALL=C awk '/^Packages \(/ { split($2, c, /[()]/); total = c[2] } / downloading\.\.\./ { d++ } /^(installing|upgrading|reinstalling) / { i++ } END { if (total > 0) { p = i ? 40 + 60 * i / total : 40 * d / total; printf "%d", (p > 100 ? 100 : p) } }' "$G_PROG" ;;
    esac 2>/dev/null || true
}
# busy COMMAND…: runs it in the foreground (Ctrl+C reaches it) while the gauge moves.
busy() {
    if [ "$GAUGE" -eq 0 ]; then "$@"; return; fi
    local rc=0 parent=$$
    (
        trap - EXIT
        marks='|/-\' i=0 best=0
        while kill -0 "$parent" 2>/dev/null; do
            now="$(gauge_inner)"
            if [[ "$now" =~ ^[0-9]+$ ]] && [ "$now" -gt "$best" ]; then best="$now"; fi
            gauge_draw "$best" "${marks:i++%4:1}"
            sleep 0.3
        done
    ) &
    G_PID=$!
    "$@" || rc=$?
    gauge_still
    return "$rc"
}
gauge_still() {
    if [ -n "$G_PID" ]; then kill "$G_PID" 2>/dev/null || true; wait "$G_PID" 2>/dev/null || true; G_PID=""; fi
}
# step WEIGHT "label": the previous step is done, this one begins.
step() {
    G_DONE=$((G_DONE + G_WEIGHT)); G_WEIGHT="$1"; G_LABEL="$2"; G_KIND=""
    gauge_draw
}
# gauge_start TOTAL: sum of the weights of the steps to come.
gauge_start() {
    [ "$PLAIN" -eq 0 ] && [ -t 1 ] && [ "${TERM:-dumb}" != dumb ] || return 0
    # During a package's installation, the terminal is the package manager's.
    if [ "$PACKAGE" -eq 1 ] && [ "$INTERACTIVE" -eq 0 ]; then return 0; fi
    case "${LC_ALL:-${LC_CTYPE:-${LANG:-}}}" in *[Uu][Tt][Ff]8* | *[Uu][Tt][Ff]-8*) G_FULL='█' G_EMPTY='░' ;; esac
    G_TOTAL="$1"
    rm -f "$INSTALL_LOG"
    install -m 0600 /dev/null "$INSTALL_LOG"
    G_PROG="$(mktemp)"
    exec 8>&1 9>&2 >>"$INSTALL_LOG" 2>&1
    OUT=8 ERR=9 GAUGE=1 SECONDS=0
    trap gauge_exit EXIT
}
gauge_stop() {
    [ "$GAUGE" -eq 1 ] || return 0
    G_DONE="$G_TOTAL" G_WEIGHT=0 G_LABEL="$(t "done" "terminé")"
    gauge_draw
    printf '\n' >&8
    exec 1>&8 2>&9 8>&- 9>&-
    OUT=1 ERR=2 GAUGE=0
}
# A command failed (set -e) or Ctrl+C: what it said, and where the rest is.
gauge_exit() {
    local rc=$?
    gauge_still
    if [ -n "$G_PROG" ]; then rm -f "$G_PROG"; fi
    if [ "$GAUGE" -eq 1 ] && [ "$rc" -ne 0 ]; then
        gauge_clear
        {
            printf '\033[31m%s\033[0m %s\n' "$(t "error:" "erreur :")" "$(t "stopped during" "arrêt pendant") : $G_LABEL"
            tail -n 15 "$INSTALL_LOG" | sed 's/^/    /'
            printf '    %s %s\n' "$(t "Everything the commands said:" "Tout ce que les commandes ont dit :")" "$INSTALL_LOG"
        } >&9
    fi
}

INTERACTIVE=0
# ask VAR "question" "default": free answer (Enter keeps the default).
ask() {
    local __var="$1" __q="$2" __def="${3:-}" __ans=""
    if [ "$INTERACTIVE" -eq 1 ]; then
        if [ -n "$__def" ]; then read -r -p "$__q [$__def] " __ans || true; else read -r -p "$__q " __ans || true; fi
    fi
    printf -v "$__var" '%s' "${__ans:-$__def}"
}
# ask_secret VAR "question": what is typed does not show.
ask_secret() {
    local __ans=""
    read -r -s -p "$2 " __ans || true
    echo
    printf -v "$1" '%s' "$__ans"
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
ACCESS="" DOMAIN="" EMAIL="" AGREE_TOS=0 LAN_TOO="" LISTEN_OPT="" DNS_TOKEN="" DNS_TOKEN_FILE=""
WITH_FFMPEG="" WITH_F2B="" OPEN_FW="" IMPORT="" RECORDINGS="" ZONE="" PLAIN=0
while [ $# -gt 0 ]; do
    case "$1" in
        --access) ACCESS="$2"; shift ;;
        --domain) DOMAIN="$2"; shift ;;
        --email) EMAIL="$2"; shift ;;
        --dns-token-file) DNS_TOKEN="$(cat -- "$2")" || die "$2"; DNS_TOKEN_FILE="$2"; shift ;;
        --agree-tos) AGREE_TOS=1 ;;
        --lan-too) LAN_TOO=1 ;;
        --no-lan) LAN_TOO=0 ;;
        --listen) LISTEN_OPT="$2"; shift ;;
        --with-ffmpeg) WITH_FFMPEG=1 ;;
        --with-fail2ban) WITH_F2B=1 ;;
        --no-fail2ban) WITH_F2B=0 ;;
        --open-firewall) OPEN_FW=1 ;;
        --import) IMPORT="$2"; shift ;;
        --recordings) RECORDINGS="$2"; shift ;;
        --timezone) ZONE="$2"; shift ;;
        --plain) PLAIN=1 ;;
        --reconfigure) RECONFIGURE=1 ;;
        --lang) shift ;;
        --lang=*) ;;
        --yes|-y) YES=1 ;;
        --package) PACKAGE=1 ;;
        -h|--help) sed -n '2,43p' "$0"; exit 0 ;;
        -*) die "$(t "unknown option" "option inconnue") $1" ;;
        *) if [ -z "$SERVER_SRC" ]; then SERVER_SRC="$1"; else CLI_SRC="$1"; fi ;;
    esac
    shift
done
case "$ACCESS" in ""|lan|direct|nginx|apache|proxy) ;; *) die "--access lan|direct|nginx|apache|proxy" ;; esac
if [ "$YES" -eq 0 ] && [ -t 0 ] && [ -t 1 ]; then INTERACTIVE=1; fi

if [ "$PACKAGE" -eq 1 ]; then
    BIN=/usr/bin/homesmart-server
    [ -x "$BIN" ] || die "$BIN $(t "missing (package mode)" "absent (mode paquet)")"
else
    [ -n "$SERVER_SRC" ] || die "$(t "usage" "utilisation") : sudo $0 ./homesmart-server [./homesmart-cli] [options]"
    [ -f "$SERVER_SRC" ] || die "$SERVER_SRC $(t "not found (build it with" "introuvable (compile-le avec") : cargo build --release --no-default-features --features server --bin homesmart-server --bin homesmart-cli)"
    BIN=/usr/local/bin/homesmart-server
fi

# Does the program run on this machine? Better known before the first question than after the last.
try_program() {
    local rc=0
    (exec "$1" --version) >/dev/null 2>&1 || rc=$?
    case "$rc" in
        0) return 0 ;;
        132) t "this processor lacks instructions this program was built with (illegal instruction)" "ce processeur n'a pas des instructions avec lesquelles ce programme a été compilé (instruction illégale)" ;;
        126) t "it was built for another kind of processor ($(uname -m) here)" "il est fait pour un autre type de processeur ($(uname -m) ici)" ;;
        *) (exec "$1" --version) 2>&1 | tail -n 2 || true ;;
    esac
    return 1
}
TRY="$BIN"
if [ "$PACKAGE" -eq 0 ]; then
    # A copy, where it will be installed: the folder it comes from may be mounted noexec.
    install -d /usr/local/bin
    TRY="$(mktemp /usr/local/bin/.homesmart-try.XXXXXX)"
    install -m 0755 "$SERVER_SRC" "$TRY"
fi
RUNS=1
why="$(try_program "$TRY" 2>/dev/null)" || RUNS=0
[ "$PACKAGE" -eq 1 ] || rm -f "$TRY"
[ "$RUNS" -eq 1 ] || die "${SERVER_SRC:-$BIN} $(t "does not run on this machine" "ne tourne pas sur cette machine") : $why. $(t "Nothing changed. Building it here usually fixes it: docs/SERVER.md, \"Build\"." "Rien n'a été modifié. Le compiler ici règle souvent le problème : docs/SERVER.md, « Build ».")"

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
        "reconfigure|$(t "Reconfigure the access (home network, Internet directly, through nginx or Apache…)" "Reconfigurer l'accès (réseau local, Internet en direct, par nginx ou Apache…)")"
    [ "$MODE" = update ] && CONFIGURE_ACCESS=0
fi

# Who already answers on the web's ports: "caddy (80), caddy (443)".
web_ports_held() {
    { ss -ltnpH 2>/dev/null || true; } | sed -nE 's/^[^ ]+ +[0-9]+ +[0-9]+ +[^ ]*:(80|443) .*users:\(\("([^"]+)".*/\2 (\1)/p' | sort -u | paste -sd, - | sed 's/,/, /g'
}

LISTEN="0.0.0.0:8130" PUBLIC_URL="" PROXY="" DIRECT=0
TEST_CERT="${HOMESMART_INSTALL_TEST_CERT:-0}"
if [ "$CONFIGURE_ACCESS" -eq 1 ]; then
    if [ -z "$ACCESS" ]; then
        if [ -n "$LISTEN_OPT" ]; then ACCESS=custom
        else
            [ "$INTERACTIVE" -eq 1 ] && echo
            choose ACCESS "$(t "Where should HomeSmart be reachable from?" "D'où HomeSmart doit-il être joignable ?")" 1 \
                "lan|$(t "The home network only (https://<this machine>:8130)" "Le réseau de la maison seulement (https://<cette machine>:8130)")" \
                "direct|$(t "The Internet too, straight on port 8130 (one port to forward, domain at Cloudflare)" "Internet aussi, en direct sur le port 8130 (un seul port à rediriger, domaine chez Cloudflare)")" \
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
        direct|nginx|apache)
            NEEDED="$(t "ports 80 and 443" "les ports 80 et 443")"
            if [ "$ACCESS" = direct ]; then DIRECT=1 NEEDED="$(t "port 8130 (TCP)" "le port 8130 (TCP)")"; else PROXY="$ACCESS"; fi
            # Before anything changes: the chosen web server could not start next to another one.
            if [ -n "$PROXY" ]; then
                HELD="$(web_ports_held | tr , '\n' | grep -vE "^ *$([ "$PROXY" = nginx ] && echo nginx || echo '(apache2|httpd)') " | xargs || true)"
                [ -z "$HELD" ] || die "$(t "$PROXY could not start, this port is already used by" "$PROXY ne pourrait pas démarrer, ce port est déjà pris par") : $HELD. $(t "Stop that program, or choose another access: through that web server, straight on port 8130 (direct), or behind your own proxy (proxy)." "Arrête ce programme, ou choisis un autre accès : par ce serveur web, en direct sur le port 8130 (direct), ou derrière ton propre proxy (proxy).")"
            fi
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
                    note "$(t "Check it is the public address of your box, and that the box forwards $NEEDED to this machine." "Vérifie que c'est l'adresse publique de ta box, et que la box redirige $NEEDED vers cette machine.")"
                fi
            fi
            ask EMAIL "$(t "E-mail for Let's Encrypt expiry notices (optional):" "E-mail pour les avis d'expiration de Let's Encrypt (facultatif) :")" "$EMAIL"
            if [ "$AGREE_TOS" -eq 0 ]; then
                [ "$INTERACTIVE" -eq 1 ] || die "$(t "with --yes, add --agree-tos once you have read the Let's Encrypt terms" "avec --yes, ajoute --agree-tos après avoir lu les conditions de Let's Encrypt") : https://letsencrypt.org/repository/"
                note "$(t "Let's Encrypt terms (Subscriber Agreement):" "Conditions de Let's Encrypt (Subscriber Agreement) :") https://letsencrypt.org/repository/"
                ask_yn AGREE_TOS "$(t "Do you accept them?" "Les acceptes-tu ?")" n
                [ "$AGREE_TOS" -eq 1 ] || die "$(t "no certificate without accepting the terms: rerun and choose another access" "pas de certificat sans accepter les conditions : relance et choisis un autre accès")"
            fi
            if [ "$DIRECT" -eq 1 ]; then
                if [ -z "$DNS_TOKEN" ] && [ "$TEST_CERT" != 1 ]; then
                    HAVE_TOKEN=0
                    if [ -e /etc/homesmart/cloudflare.cred ] || [ -e /etc/homesmart/cloudflare.token ]; then HAVE_TOKEN=1; fi
                    [ "$INTERACTIVE" -eq 1 ] || [ "$HAVE_TOKEN" -eq 1 ] || die "--dns-token-file $(t "is needed with --access" "est nécessaire avec --access") direct"
                    note "$(t "Let's Encrypt will check $DOMAIN by a DNS record, added then removed at Cloudflare. Create a token there:" "Let's Encrypt vérifiera $DOMAIN par un enregistrement DNS, ajouté puis retiré chez Cloudflare. Crée un jeton là-bas :")"
                    note "https://dash.cloudflare.com/profile/api-tokens › $(t "Create Token › \"Edit zone DNS\" › this domain only." "Create Token › « Edit zone DNS » › ce domaine seulement.")"
                    while [ "$INTERACTIVE" -eq 1 ] && [ -z "$DNS_TOKEN" ]; do
                        ask_secret DNS_TOKEN "$(t "Cloudflare token (nothing shows while you paste it)" "Jeton Cloudflare (rien ne s'affiche pendant que tu le colles)")$([ "$HAVE_TOKEN" -eq 1 ] && t ", empty: keep the stored one" ", vide : garder celui déjà enregistré") :"
                        [ "$HAVE_TOKEN" -eq 0 ] || break
                    done
                fi
                LAN_TOO=1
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
    if [ "$DIRECT" -eq 1 ]; then
        [[ "$LISTEN" != 127.* && "$LISTEN" != "[::1]"* ]] || die "$(t "direct access needs an address the box can reach" "l'accès direct demande une adresse que la box peut joindre") : $LISTEN"
        [ "${LISTEN##*:}" = 443 ] || PUBLIC_URL="$PUBLIC_URL:${LISTEN##*:}"
    fi
    [ -z "$PUBLIC_URL" ] || [[ "$PUBLIC_URL" =~ ^https://[A-Za-z0-9.-]+(:[0-9]{1,5})?$ ]] || die "$(t "public address must be https://name or https://name:port" "l'adresse publique doit être https://nom ou https://nom:port") : $PUBLIC_URL"
fi

if [ -z "$WITH_FFMPEG" ]; then ask_yn WITH_FFMPEG "$(t "Install FFmpeg (H.265 cameras, exporting recordings)?" "Installer FFmpeg (caméras H.265, export des enregistrements) ?")" "$([ "$INTERACTIVE" -eq 1 ] && echo y || echo n)"; fi
F2B_HERE=0
command -v fail2ban-client >/dev/null && F2B_HERE=1
if [ -z "$WITH_F2B" ] && [ "$F2B_HERE" -eq 1 ]; then
    # Already asked: its jail is there. An install without it said no once: not put back by an update.
    if [ -f /etc/fail2ban/jail.d/homesmart.local ]; then WITH_F2B=1
    else ask_yn WITH_F2B "$(t "fail2ban is already here: add a HomeSmart rule to it (bans the addresses that keep failing to log in)?" "fail2ban est déjà là : lui ajouter une règle HomeSmart (bannit les adresses qui ratent leurs connexions en série) ?")" "$([ "$EXISTING" -eq 1 ] && echo n || echo y)"; fi
fi
if [ -z "$WITH_F2B" ]; then ask_yn WITH_F2B "$(t "Install fail2ban (firewall ban of addresses that keep failing to log in)?" "Installer fail2ban (blocage par le pare-feu des adresses qui ratent leurs connexions en série) ?")" "$([ -n "$PROXY$DOMAIN" ] && [ "$INTERACTIVE" -eq 1 ] && echo y || echo n)"; fi

FIREWALL=""
# In English whatever the system's language; "Status: inactive" is not "active".
if command -v ufw >/dev/null && LC_ALL=C ufw status 2>/dev/null | grep -i '^Status: active' >/dev/null; then FIREWALL=ufw
elif command -v firewall-cmd >/dev/null && firewall-cmd --state >/dev/null 2>&1; then FIREWALL=firewalld
fi
PORTS="" OPEN_FW_OPT="$OPEN_FW" DEVICES_UNHEARD=0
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

# Devices that announce themselves by UDP: Tuya (6666, 6667, 7000), Matter and others (5353, mDNS).
# Unheard behind a closed firewall, they are never found. Home network addresses only.
DEVICE_PORTS="5353 6666 6667 7000"
HOME_V4="10.0.0.0/8 172.16.0.0/12 192.168.0.0/16"
HOME_V6="fe80::/10 fc00::/7"
devices_heard() {
    case "$FIREWALL" in
        ufw) ufw status 2>/dev/null | grep 6667 >/dev/null ;;
        firewalld) firewall-cmd --query-port=6667/udp >/dev/null 2>&1 || firewall-cmd --list-rich-rules 2>/dev/null | grep 6667 >/dev/null ;;
    esac
}
OPEN_DEVICES=0
if [ -n "$FIREWALL" ] && ! devices_heard; then
    if [ "$OPEN_FW_OPT" = 1 ]; then OPEN_DEVICES=1
    else ask_yn OPEN_DEVICES "$(t "Let $FIREWALL hear the devices of the house (UDP $DEVICE_PORTS, from the home network only)? Without it, Tuya and Matter devices are not found." "Laisser $FIREWALL entendre les appareils de la maison (UDP $DEVICE_PORTS, depuis le réseau de la maison seulement) ? Sans ça, les appareils Tuya et Matter ne sont pas trouvés.")" "$([ "$INTERACTIVE" -eq 1 ] && echo y || echo n)"
    fi
    [ "$OPEN_DEVICES" = 1 ] || DEVICES_UNHEARD=1
fi

if [ "$INTERACTIVE" -eq 1 ] && [ -z "$IMPORT" ]; then
    ask IMPORT "$(t "File exported from another HomeSmart to import (homesmart-server export; empty: none):" "Fichier exporté d'un autre HomeSmart à importer (homesmart-server export ; vide : aucun) :")" ""
fi
[ -z "$IMPORT" ] || [ -f "$IMPORT" ] || die "$IMPORT $(t "not found" "introuvable")"

# Recordings of the cameras: the service writes in its own folders only, so another one has to be
# opened to it here. Always a subfolder, "homesmart", so as not to touch what the disk already holds;
# absent (disk unplugged), nothing is recorded rather than filling the system's disk.
REC_DROPIN=/etc/systemd/system/homesmart.service.d/recordings.conf
REC_NOW="$(sed -n 's|^Environment=HOMESMART_FOOTAGE=\(.*\)/homesmart$|\1|p' "$REC_DROPIN" 2>/dev/null || true)"
# Why a folder cannot hold the recordings (nothing: it can).
recordings_refused() {
    if ! [[ "$1" =~ ^(/[A-Za-z0-9._@+-]+)+$ ]] || [[ "$1/" == */../* || "$1/" == */./* ]]; then
        t "a full path is needed, without spaces or accents (e.g. /mnt/videos)" "il faut un chemin complet, sans espace ni accent (ex. /mnt/videos)"; return
    fi
    case "$1/" in
        /home/* | /root/* | /run/* | /tmp/* | /var/tmp/* | /dev/* | /proc/* | /sys/* | /boot/* | /etc/* | /usr/* | /bin/* | /sbin/* | /lib/* | /lib64/*)
            t "the service has no access there: use a disk mounted under /mnt or /srv" "le service n'y a pas accès : prends un disque monté sous /mnt ou /srv"; return ;;
    esac
    [ -d "$1" ] || t "this folder does not exist (is the disk mounted?)" "ce dossier n'existe pas (le disque est-il monté ?)"
}
if [ "$INTERACTIVE" -eq 1 ] && [ -z "$RECORDINGS" ] && [ "$CONFIGURE_ACCESS" -eq 1 ]; then
    while :; do
        ask RECORDINGS "$(t "Folder for the cameras' recordings, on another disk for instance (Enter: with the server's data):" "Dossier des enregistrements des caméras, par exemple sur un autre disque (Entrée : avec les données du serveur) :")" "$REC_NOW"
        [ -n "$RECORDINGS" ] && [ "$RECORDINGS" != default ] || break
        RECORDINGS="${RECORDINGS%/}"
        why="$(recordings_refused "$RECORDINGS")"
        [ -n "$why" ] || break
        warn "$RECORDINGS : $why"
    done
fi
if [ -n "$RECORDINGS" ] && [ "$RECORDINGS" != default ]; then
    RECORDINGS="${RECORDINGS%/}"
    why="$(recordings_refused "$RECORDINGS")"
    [ -z "$why" ] || die "$RECORDINGS : $why"
fi

# Time zone: the programmes (a heater, a lamp) follow the clock of the service. Rented and headless
# machines are often in UTC, which would shift them by an hour or two without a word.
ZONES=/usr/share/zoneinfo
TZ_DROPIN=/etc/systemd/system/homesmart.service.d/timezone.conf
system_zone() {
    local z
    z="$(timedatectl show -p Timezone --value 2>/dev/null || true)"
    [ -n "$z" ] || z="$(readlink -f /etc/localtime 2>/dev/null | sed -n 's|.*/zoneinfo/||p')"
    printf '%s' "${z:-UTC}"
}
# The one the service already has, whoever set it (this script or a hand-written drop-in).
service_zone() { systemctl show homesmart.service -p Environment --value 2>/dev/null | tr ' ' '\n' | sed -n 's/^TZ=//p' | tail -n 1 || true; }
is_utc() { case "$1" in UTC | Etc/* | UCT | Zulu | Universal | GMT) return 0 ;; esac; return 1; }
zone_exists() { [[ "$1" =~ ^[A-Za-z0-9_+-]+(/[A-Za-z0-9_+-]+)*$ ]] && { [ ! -d "$ZONES" ] || [ -f "$ZONES/$1" ]; }; }
# First zone of the country of the system's language (fr_FR → Europe/Paris): a proposal, no more.
zone_of_language() {
    local country="${LC_ALL:-${LC_TIME:-${LANG:-}}}"
    country="${country%%.*}"; country="${country#*_}"
    [[ "$country" =~ ^[A-Z]{2}$ ]] || return 0
    awk -v c="$country" '$1 == c { print $3; exit }' "$ZONES/zone.tab" 2>/dev/null || true
}
SYSTEM_ZONE="$(system_zone)"
ZONE_NOW="$(service_zone)"
ZONE_KNOWN=1 ZONE_CHOSEN=0
FOLLOW_SYSTEM=0
if [ "$ZONE" = system ]; then
    ZONE="$SYSTEM_ZONE"
    FOLLOW_SYSTEM=1
elif [ -n "$ZONE" ]; then
    zone_exists "$ZONE" || die "$(t "unknown time zone (e.g. Europe/Paris; list: timedatectl list-timezones)" "fuseau horaire inconnu (ex. Europe/Paris ; liste : timedatectl list-timezones)") : $ZONE"
    ZONE_CHOSEN=1
else
    ZONE="${ZONE_NOW:-$SYSTEM_ZONE}"
    if [ -z "$ZONE_NOW" ] && is_utc "$SYSTEM_ZONE"; then
        ZONE_KNOWN=0
        if [ "$INTERACTIVE" -eq 1 ]; then
            guess="$(zone_of_language)"
            while :; do
                ask ZONE "$(t "This machine is on $SYSTEM_ZONE time. Time zone of the house, which the programmes follow (e.g. Europe/Paris):" "Cette machine est à l'heure $SYSTEM_ZONE. Fuseau horaire de la maison, que suivent les programmes (ex. Europe/Paris) :")" "${guess:-$SYSTEM_ZONE}"
                zone_exists "$ZONE" && break
                warn "$ZONE : $(t "unknown (list: timedatectl list-timezones)" "inconnu (liste : timedatectl list-timezones)")"
            done
            ZONE_KNOWN=1 ZONE_CHOSEN=1
        fi
    fi
fi

# --- Summary -------------------------------------------------------------------------------------
yn() { [ "$1" = 1 ] && t "yes" "oui" || t "no" "non"; }
echo
say "$(t "Summary" "Récapitulatif")"
if [ "$CONFIGURE_ACCESS" -eq 1 ]; then
    note "$(t "Listening" "Écoute") :            $LISTEN (HTTPS)"
    [ -n "$PROXY" ] && note "$(t "Web server" "Serveur web") :        $PROXY, https://$DOMAIN ($(t "Let's Encrypt certificate" "certificat Let's Encrypt"))"
    [ -n "$PUBLIC_URL" ] && note "$(t "Public address" "Adresse publique") :   $PUBLIC_URL$([ "$DIRECT" -eq 0 ] || t " (direct, Let's Encrypt certificate checked by DNS)" " (en direct, certificat Let's Encrypt vérifié par DNS)")"
else
    note "$(t "Settings" "Réglages") :           $(t "kept" "gardés") (/etc/homesmart/server.json)"
fi
note "FFmpeg :             $(yn "$WITH_FFMPEG")"
if [ "$F2B_HERE" -eq 1 ]; then
    note "fail2ban :           $(t "already here" "déjà là"), $([ "$WITH_F2B" = 1 ] && t "HomeSmart rule: bans the addresses that keep failing to log in" "règle HomeSmart : bannit les adresses qui ratent leurs connexions en série" || t "no HomeSmart rule" "sans règle HomeSmart")"
else
    note "fail2ban :           $(yn "$WITH_F2B")"
fi
note "$(t "Time zone" "Fuseau horaire") :     $ZONE$([ "$ZONE_KNOWN" -eq 1 ] || t " (is it the house's? see --timezone)" " (est-ce celui de la maison ? voir --timezone)")"
[ -n "$FIREWALL" ] && [ -n "$PORTS" ] && note "$(t "Firewall" "Pare-feu") ($FIREWALL) : $([ "$OPEN_FW" = 1 ] && echo "$(t "open" "ouvrir") $PORTS" || t "unchanged" "inchangé")"
[ "$OPEN_DEVICES" = 1 ] && note "$(t "Devices heard" "Appareils entendus") : UDP $DEVICE_PORTS ($(t "home network only" "réseau de la maison seulement"))"
[ -n "$IMPORT" ] && note "Import :             $IMPORT"
case "$RECORDINGS" in
    "") [ -n "$REC_NOW" ] && note "$(t "Recordings" "Enregistrements") :    $REC_NOW/homesmart ($(t "kept" "gardé"))" ;;
    default) note "$(t "Recordings" "Enregistrements") :    /var/lib/homesmart/footage" ;;
    *) note "$(t "Recordings" "Enregistrements") :    $RECORDINGS/homesmart" ;;
esac
if [ "$INTERACTIVE" -eq 1 ]; then
    ask_yn GO "$(t "Install now?" "Installer maintenant ?")" y
    [ "$GO" -eq 1 ] || die "$(t "nothing changed" "rien n'a été modifié")"
fi
echo

# --- Packages ------------------------------------------------------------------------------------
# Not from a package's scripts: apt / dnf / pacman hold their lock while they run them (the
# package declares its dependencies itself).
# Under the gauge, the count of packages is read in the command's own output, kept in English for that.
counted() {
    if [ "$GAUGE" -eq 0 ]; then "$@"; return; fi
    LC_ALL=C "$@" > >(tee -a "$G_PROG") 2>&1
}
pkgs=(ca-certificates)
[ "$WITH_FFMPEG" -eq 1 ] && pkgs+=(ffmpeg)
[ "$WITH_F2B" -eq 1 ] && [ "$F2B_HERE" -eq 0 ] && pkgs+=(fail2ban)
[ -d "$ZONES" ] || pkgs+=(tzdata)
case "$PROXY:$PM" in
    nginx:apt) pkgs+=(nginx certbot openssl) ;;
    nginx:dnf) pkgs+=(nginx certbot openssl) ;;
    nginx:pacman) pkgs+=(nginx certbot openssl) ;;
    apache:apt) pkgs+=(apache2 certbot openssl) ;;
    apache:dnf) pkgs+=(httpd mod_ssl certbot openssl) ;;
    apache:pacman) pkgs+=(apache certbot openssl) ;;
esac
# certbot is itself in Python: homesmart-dns needs nothing more.
if [ "$DIRECT" -eq 1 ]; then
    command -v certbot >/dev/null || pkgs+=(certbot)
    command -v openssl >/dev/null || pkgs+=(openssl)
    if ! command -v python3 >/dev/null; then if [ "$PM" = pacman ]; then pkgs+=(python); else pkgs+=(python3); fi; fi
fi
# Weight of each step, roughly the seconds it takes: packages count most when there are any to install.
W_PKG=6
[ "$PM" = package ] && W_PKG=1
[ "${#pkgs[@]}" -gt 1 ] && [ "$PM" != package ] && W_PKG=60
W_PROXY=0
[ -n "$PROXY" ] && [ "$CONFIGURE_ACCESS" -eq 1 ] && W_PROXY=20
[ "$DIRECT" -eq 1 ] && W_PROXY=35
W_IMPORT=0
[ -n "$IMPORT" ] && W_IMPORT=5
gauge_start $((W_PKG + 4 + 6 + W_IMPORT + 8 + W_PROXY + 3))

step "$W_PKG" "$(t "packages" "paquets") : ${pkgs[*]}"
G_KIND="$PM"
case "$PM" in
    # Waits for the dpkg lock (automatic updates often hold it right after boot). Configuration files
    # changed by the administrator are kept: under the gauge, dpkg could not ask.
    apt)
        say "apt : ${pkgs[*]}"
        apt_opts=(-o DPkg::Lock::Timeout=600 -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold)
        if [ "$GAUGE" -eq 1 ]; then
            exec 7>>"$G_PROG"
            apt_opts+=(-o APT::Status-Fd=7)
        fi
        export DEBIAN_FRONTEND=noninteractive
        busy apt-get "${apt_opts[@]}" install -y "${pkgs[@]}"
        if [ "$GAUGE" -eq 1 ]; then exec 7>&-; fi ;;
    dnf)
        if [ "$WITH_FFMPEG" -eq 1 ] && ! dnf -q list --available ffmpeg >/dev/null 2>&1; then
            warn "$(t "ffmpeg is not in the enabled repositories: enable RPM Fusion (Fedora) or EPEL + RPM Fusion (RHEL/Rocky/Alma), then rerun" "ffmpeg n'est pas dans les dépôts activés : active RPM Fusion (Fedora) ou EPEL + RPM Fusion (RHEL/Rocky/Alma), puis relance")"
            keep=(); for p in "${pkgs[@]}"; do [ "$p" = ffmpeg ] || keep+=("$p"); done; pkgs=("${keep[@]}")
        fi
        if [ -n "$PROXY$DOMAIN" ] && ! dnf -q list certbot >/dev/null 2>&1; then
            say "EPEL (certbot)"
            busy dnf install -y epel-release || warn "$(t "EPEL could not be enabled: install certbot yourself" "EPEL n'a pas pu être activé : installe certbot toi-même")"
        fi
        say "dnf : ${pkgs[*]}"; busy counted dnf install -y "${pkgs[@]}" ;;
    pacman) say "pacman : ${pkgs[*]}"; busy counted pacman -S --needed --noconfirm "${pkgs[@]}" ;;
    none) warn "$(t "unknown package manager: install these yourself" "gestionnaire de paquets inconnu : installe toi-même") : ${pkgs[*]}" ;;
esac

# --- User and folders ----------------------------------------------------------------------------
step 4 "$(t "account, folders, programs" "compte, dossiers, programmes")"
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
step 6 "$(t "settings, data key, service" "réglages, clé des données, service")"
if [ "$CONFIGURE_ACCESS" -eq 1 ] || [ ! -f /etc/homesmart/server.json ]; then
    if [ -f /etc/homesmart/server.json ]; then
        cp -p /etc/homesmart/server.json "/etc/homesmart/server.json.$(date +%Y%m%d-%H%M%S)"
    fi
    say "$(t "settings" "réglages") /etc/homesmart/server.json ($LISTEN)"
    {
        echo "{"
        echo "  \"listen\": [\"$LISTEN\"],"
        echo "  \"tls\": { \"mode\": \"auto\" },"
        # Direct access: the recognised certificate for those who ask for the public name; at home, by the
        # local address, the clients keep the one they know.
        [ "$DIRECT" -eq 0 ] || echo "  \"public_tls\": { \"cert\": \"/etc/homesmart/tls-public/fullchain.pem\", \"key\": \"/etc/homesmart/tls-public/privkey.pem\" },"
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

# --- Access given up ------------------------------------------------------------------------------
# Before the service starts again: if it does not, this script stops there, and what was given up must
# not stay reachable from the Internet.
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
                close_old_way nginx
            fi ;;
        apache)
            local found=0 f
            # The link too: left alone, it would stop Apache from reading its configuration.
            if [ -e /etc/apache2/sites-enabled/homesmart.conf ]; then a2dissite -q homesmart >/dev/null || true; rm -f /etc/apache2/sites-enabled/homesmart.conf; found=1; fi
            for f in /etc/apache2/sites-available/homesmart.conf /etc/httpd/conf.d/homesmart.conf /etc/httpd/conf/extra/homesmart.conf; do
                [ -e "$f" ] && { rm -f "$f"; found=1; }
            done
            [ -f /etc/httpd/conf/httpd.conf ] && sed -i '/^Include conf\/extra\/homesmart.conf$/d' /etc/httpd/conf/httpd.conf
            if [ "$found" -eq 1 ]; then
                say "Apache : $(t "HomeSmart virtual host removed" "hôte virtuel HomeSmart retiré")"
                for u in apache2 httpd; do close_old_way "$u"; done
            fi ;;
    esac
    return 0
}
# The web server closes the old way in when it reads its configuration again. If it refuses (a mistake in
# another site), HomeSmart is still served from the Internet: said, and tried again by every run.
RELOAD_NEEDED=/etc/homesmart/reload-needed
close_old_way() {
    rm -f "$RELOAD_NEEDED.$1"
    systemctl is-active --quiet "$1" || return 0
    if { [ "$1" != nginx ] || nginx -t >/dev/null 2>&1; } && systemctl reload "$1"; then return 0; fi
    : > "$RELOAD_NEEDED.$1"
    warn "$(t "$1 did not read its configuration again: HomeSmart still answers through it. Fix its configuration, then: sudo systemctl reload $1" "$1 n'a pas relu sa configuration : HomeSmart répond encore à travers lui. Corrige sa configuration, puis : sudo systemctl reload $1")"
}

if [ "$CONFIGURE_ACCESS" -eq 1 ]; then
    [ "$PROXY" = nginx ] || remove_proxy_conf nginx
    [ "$PROXY" = apache ] || remove_proxy_conf apache
fi
for u in nginx apache2 httpd; do [ ! -e "$RELOAD_NEEDED.$u" ] || close_old_way "$u"; done
# Read in the settings: a removal that failed is tried again by any later run.
DIRECT_SET=0
if grep -q '"public_tls"' /etc/homesmart/server.json; then DIRECT_SET=1; fi
if [ "$DIRECT_SET" -eq 0 ] && [ -e /usr/local/sbin/homesmart-dns ]; then
    if /usr/local/sbin/homesmart-dns remove 2>&"$ERR"; then say "$(t "direct access removed (certificate, Cloudflare token)" "accès direct retiré (certificat, jeton Cloudflare)")"; fi
    warn "$(t "two things only you can do: remove the forwarding of port 8130 in your Internet box (otherwise the login page still answers from the Internet), and revoke the token at https://dash.cloudflare.com/profile/api-tokens" "deux choses que toi seul peux faire : supprimer la redirection du port 8130 dans ta box (sinon la page de connexion répond encore depuis Internet), et révoquer le jeton sur https://dash.cloudflare.com/profile/api-tokens")"
fi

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
if [ "$DIRECT_SET" -eq 1 ]; then
    install -m 0755 "$TEMPLATES/homesmart-dns" /usr/local/sbin/homesmart-dns
fi
install -D -m 0644 "$TEMPLATES/logrotate/homesmart" /etc/logrotate.d/homesmart
if [ "$RECORDINGS" = default ]; then
    if [ -f "$REC_DROPIN" ]; then
        rm -f "$REC_DROPIN"
        say "$(t "recordings: back to /var/lib/homesmart/footage (the old ones stay in $REC_NOW/homesmart)" "enregistrements : retour dans /var/lib/homesmart/footage (les anciens restent dans $REC_NOW/homesmart)")"
    fi
elif [ -n "$RECORDINGS" ]; then
    say "$(t "recordings" "enregistrements") : $RECORDINGS/homesmart"
    install -d -m 0700 -o homesmart -g homesmart "$RECORDINGS/homesmart"
    install -d -m 0755 "$(dirname "$REC_DROPIN")"
    printf '# Written by install.sh --recordings\n[Service]\nEnvironment=HOMESMART_FOOTAGE=%s/homesmart\nReadWritePaths=-%s/homesmart\n' "$RECORDINGS" "$RECORDINGS" > "$REC_DROPIN"
    chmod 0644 "$REC_DROPIN"
    as_service test -w "$RECORDINGS/homesmart" || warn "$(t "the account homesmart cannot reach $RECORDINGS/homesmart: check the rights of the folders above it" "le compte homesmart n'atteint pas $RECORDINGS/homesmart : vérifie les droits des dossiers au-dessus")"
fi
# The time zone, for the service only: the clock of the machine is left alone.
if [ "$FOLLOW_SYSTEM" -eq 1 ]; then
    rm -f "$TZ_DROPIN"
elif [ "$ZONE_CHOSEN" -eq 1 ] && [ "$ZONE" != "$ZONE_NOW" ]; then
    say "$(t "time zone" "fuseau horaire") : $ZONE"
    install -d -m 0755 "$(dirname "$TZ_DROPIN")"
    printf '# Written by install.sh --timezone\n[Service]\nEnvironment=TZ=%s\n' "$ZONE" > "$TZ_DROPIN"
    chmod 0644 "$TZ_DROPIN"
fi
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
if [ "$WITH_F2B" -eq 0 ] && [ -f /etc/fail2ban/jail.d/homesmart.local ]; then
    say "fail2ban : $(t "HomeSmart rule removed" "règle HomeSmart retirée")"
    rm -f /etc/fail2ban/jail.d/homesmart.local /etc/fail2ban/filter.d/homesmart.conf
    systemctl reload fail2ban 2>/dev/null || true
elif [ "$WITH_F2B" -eq 1 ] && command -v fail2ban-client >/dev/null; then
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
ZONE_SET="$(service_zone)"
[ "${ZONE_SET:-$SYSTEM_ZONE}" = "$ZONE" ] || warn "$(t "the service keeps the time zone $ZONE_SET, set by another file: systemctl cat homesmart" "le service garde le fuseau $ZONE_SET, réglé par un autre fichier : systemctl cat homesmart")"
systemctl enable homesmart.service >/dev/null
if [ "$UPDATES" -eq 1 ]; then
    systemctl enable --now homesmart-update.path >/dev/null 2>&1 || warn "$(t "homesmart-update.path did not start: updates from the web page unavailable" "homesmart-update.path n'a pas démarré : pas de mise à jour depuis la page")"
fi

# --- Import --------------------------------------------------------------------------------------
if [ -n "$IMPORT" ]; then
    step "$W_IMPORT" "import"
    say "import $IMPORT"
    systemctl stop homesmart.service 2>/dev/null || true
    # It asks for the passphrase in the terminal.
    gauge_clear
    /usr/local/sbin/homesmart-admin import "$IMPORT" >&"$OUT" 2>&"$ERR"
fi

step 8 "$(t "starting the server" "démarrage du serveur")"
# "Started" is said only of a server that stays up and answers on its port, three seconds in a row:
# systemd calls a service that crashes and restarts in a loop "active" at the wrong moment.
unit_says() { systemctl show homesmart.service -p "$1" --value 2>/dev/null || true; }
port_answers() {
    local host="${LISTEN_NOW%:*}"
    host="${host#[}"; host="${host%]}"
    case "$host" in 0.0.0.0) host=127.0.0.1 ;; ::) host=::1 ;; esac
    (exec 3<>"/dev/tcp/$host/$PORT") 2>/dev/null
}
# 0: it answers; 1: it crashed or stopped; 2: it runs, but nothing on its port after a minute.
wait_server() {
    local good=0 before
    before="$(unit_says NRestarts)"
    for _ in $(seq 1 "${HOMESMART_START_TIMEOUT:-60}"); do
        # Waiting for its next try, after a crash: systemd still knows how the last one ended.
        case "$(unit_says ActiveState):$(unit_says SubState)" in failed:* | inactive:* | *:*auto-restart*) return 1 ;; esac
        [ "$(unit_says NRestarts)" = "$before" ] || return 1
        if [ "$(unit_says ActiveState)" = active ] && port_answers; then good=$((good + 1)); else good=0; fi
        [ "$good" -lt 3 ] || return 0
        sleep 1
    done
    return 2
}
# What systemd remembers of the end of the program, in plain words.
why_stopped() {
    local code status
    code="$(unit_says ExecMainCode)" status="$(unit_says ExecMainStatus)"
    # Already started again, those two are the new one's: the journal has the crash
    # ("Main process exited, code=dumped, status=4/ILL").
    if [ "${code:-0}" = 0 ]; then
        code="$(journalctl -u homesmart.service -n 50 --no-pager -o cat 2>/dev/null | sed -n 's/.*code=\([a-z]*\), status=\([0-9]*\).*/\1 \2/p' | tail -n 1 || true)"
        status="${code#* }"
        case "$code" in killed* | dumped*) code=2 ;; *) code=1 ;; esac
    fi
    case "$code:$status" in
        [23]:4) t "it was built with instructions this processor lacks (illegal instruction)" "il a été compilé avec des instructions que ce processeur n'a pas (instruction illégale)" ;;
        [23]:9) t "it was killed, by the system when memory runs out most of the time" "il a été tué, le plus souvent par le système à court de mémoire" ;;
        [23]:*) t "it crashed (signal $status)" "il a planté (signal $status)" ;;
        *) t "it stopped with code ${status:-?}" "il s'est arrêté avec le code ${status:-?}" ;;
    esac
}
systemctl restart homesmart.service || true
say "$(t "waiting for the server…" "attente du serveur…")"
UP=0
busy wait_server || UP=$?
if [ "$UP" -eq 1 ]; then
    why="$(why_stopped)"
    last="$(journalctl -u homesmart.service -n 12 --no-pager -o cat 2>/dev/null || true)"
    # Seen from a package manager, a failure here would leave the package half-installed.
    if [ "$PACKAGE" -eq 1 ] && [ "$INTERACTIVE" -eq 0 ]; then
        warn "$(t "HomeSmart is installed but does not start" "HomeSmart est installé mais ne démarre pas") : $why. journalctl -u homesmart -e"
        exit 0
    fi
    printf '%s\n' "$last" | while IFS= read -r line; do note "$line"; done
    die "$(t "HomeSmart is installed but does not start" "HomeSmart est installé mais ne démarre pas") : $why. $(t "Everything it said:" "Tout ce qu'il a dit :") journalctl -u homesmart -e. $(t "Once fixed, run this script again: what you answered is kept." "Une fois réglé, relance ce script : ce que tu as répondu est gardé.")"
fi
systemctl --no-pager --lines=5 status homesmart.service || true
if [ "$UP" -eq 2 ]; then
    warn "$(t "the service runs but does not answer on port $PORT yet: journalctl -u homesmart -e" "le service tourne mais ne répond pas encore sur le port $PORT : journalctl -u homesmart -e")"
fi

# --- nginx / Apache and the Let's Encrypt certificate --------------------------------------------
ACME=/var/www/homesmart-acme
# Tests without a real domain (HOMESMART_INSTALL_TEST_CERT=1): local certificate instead of Let's Encrypt.
# test_cert FOLDER
test_cert() {
    warn "HOMESMART_INSTALL_TEST_CERT=1 : $(t "local test certificate instead of Let's Encrypt" "certificat local d'essai à la place de Let's Encrypt")"
    install -d -m 0755 "$1"
    [ -f "$1/fullchain.pem" ] || openssl req -x509 -newkey rsa:2048 -nodes -days 30 -subj "/CN=$DOMAIN" -addext "subjectAltName=DNS:$DOMAIN" \
        -keyout "$1/privkey.pem" -out "$1/fullchain.pem" 2>/dev/null
}
# certbot renews by a timer, that Debian and Ubuntu start by themselves, Fedora, RHEL and Arch do not.
renew_on_its_own() {
    local u
    for u in certbot.timer certbot-renew.timer snap.certbot.renew.timer; do
        if systemctl cat "$u" >/dev/null 2>&1; then systemctl enable --now "$u" >/dev/null 2>&1 && return 0; fi
    done
    warn "$(t "no certbot timer on this machine: run \"certbot renew\" every day (cron)" "pas de minuterie certbot sur cette machine : lance « certbot renew » chaque jour (cron)")"
}

selinux_proxy() {
    if command -v getenforce >/dev/null && [ "$(getenforce 2>/dev/null)" != Disabled ]; then
        setsebool -P httpd_can_network_connect 1 || warn "SELinux : setsebool httpd_can_network_connect"
    fi
}

web_reload() {
    local unit=nginx check=(nginx -t) held
    if [ "$PROXY" = apache ]; then unit="$WEB_UNIT"; check=("$(command -v apache2ctl || command -v apachectl)" configtest); fi
    "${check[@]}" || die "$(t "HomeSmart runs, but $unit refuses its configuration (just above): fix it, then rerun with --reconfigure" "HomeSmart tourne, mais $unit refuse sa configuration (juste au-dessus) : corrige-la, puis relance avec --reconfigure")"
    systemctl enable "$unit" >/dev/null 2>&1 || true
    systemctl reload-or-restart "$unit" && return 0
    journalctl -u "$unit" -n 8 --no-pager -o cat 2>/dev/null | while IFS= read -r line; do note "$line"; done || true
    held="$(web_ports_held)"
    die "$(t "HomeSmart runs, but $unit does not start" "HomeSmart tourne, mais $unit ne démarre pas")${held:+ : $(t "ports already used by" "ports déjà pris par") $held}. $(t "Then rerun with --reconfigure." "Relance ensuite avec --reconfigure.")"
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

if [ "$DIRECT" -eq 1 ]; then
    step "$W_PROXY" "$(t "certificate" "certificat") $DOMAIN"
    DNS=/usr/local/sbin/homesmart-dns
    if [ "$TEST_CERT" = 1 ]; then
        test_cert /etc/homesmart/test-cert
        RENEWED_LINEAGE=/etc/homesmart/test-cert "$DNS" deploy
    elif ! command -v certbot >/dev/null || ! command -v python3 >/dev/null; then
        warn "$(t "install certbot (and python3), then rerun with --reconfigure: no certificate for $DOMAIN until then" "installe certbot (et python3), puis relance avec --reconfigure : pas de certificat pour $DOMAIN d'ici là")"
    else
        say "Let's Encrypt : $DOMAIN ($(t "DNS check, about a minute" "vérification par DNS, environ une minute"))"
        [ -z "$DNS_TOKEN" ] || printf '%s' "$DNS_TOKEN" | "$DNS" store || die "$(t "Cloudflare token not stored" "jeton Cloudflare pas enregistré")"
        DNS_TOKEN=""
        if [ -n "$DNS_TOKEN_FILE" ]; then
            [ -z "$(find -L "$DNS_TOKEN_FILE" -perm /044 2>/dev/null)" ] || warn "$DNS_TOKEN_FILE : $(t "other users of this machine can read this token" "d'autres utilisateurs de cette machine peuvent lire ce jeton")"
            if [ -e /etc/homesmart/cloudflare.cred ]; then note "$(t "The token is now stored encrypted: delete $DNS_TOKEN_FILE." "Le jeton est maintenant rangé chiffré : efface $DNS_TOKEN_FILE.")"
            else note "$(t "The token is now stored in a file only root can read: delete $DNS_TOKEN_FILE." "Le jeton est maintenant rangé dans un fichier que seul root peut lire : efface $DNS_TOKEN_FILE.")"; fi
        fi
        mail=(--register-unsafely-without-email)
        [ -n "$EMAIL" ] && mail=(--email "$EMAIL")
        # The name "homesmart" is ours: certificates already on this machine are left alone.
        if "$DNS" check "$DOMAIN" 2>&"$ERR" \
            && busy certbot certonly --manual --preferred-challenges dns --manual-auth-hook "$DNS auth" --manual-cleanup-hook "$DNS cleanup" \
                --deploy-hook "$DNS deploy" --cert-name homesmart -d "$DOMAIN" --renew-with-new-domains --non-interactive --agree-tos "${mail[@]}" \
            && RENEWED_LINEAGE=/etc/letsencrypt/live/homesmart "$DNS" deploy; then
            renew_on_its_own
            say "$(t "certificate in place, renewed on its own" "certificat en place, renouvelé tout seul")"
        else
            warn "$(t "no certificate yet: HomeSmart works at home, not from the Internet. Check the Cloudflare token (Zone / DNS / Edit on this domain), then rerun with --reconfigure" "pas encore de certificat : HomeSmart marche à la maison, pas depuis Internet. Vérifie le jeton Cloudflare (Zone / DNS / Edit sur ce domaine), puis relance avec --reconfigure")"
        fi
    fi
fi

# Update: hand the certificate over again, in case a copy was interrupted one day.
if [ "$DIRECT_SET" -eq 1 ] && [ "$DIRECT" -eq 0 ] && [ -e /etc/letsencrypt/live/homesmart/fullchain.pem ]; then
    RENEWED_LINEAGE=/etc/letsencrypt/live/homesmart /usr/local/sbin/homesmart-dns deploy 2>&"$ERR" || true
fi

if [ -n "$PROXY" ] && [ "$CONFIGURE_ACCESS" -eq 1 ]; then
    step "$W_PROXY" "$PROXY, $(t "certificate" "certificat") $DOMAIN"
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
        test_cert "$LE_DIR"
    fi
    if [ ! -f "$LE_DIR/fullchain.pem" ]; then
        "${PROXY}_write" "" ""
        web_reload
        say "Let's Encrypt : $DOMAIN"
        reload_cmd="systemctl reload nginx"
        [ "$PROXY" = apache ] && reload_cmd="systemctl reload $WEB_UNIT"
        mail=(--register-unsafely-without-email)
        [ -n "$EMAIL" ] && mail=(--email "$EMAIL")
        if ! busy certbot certonly --webroot -w "$ACME" -d "$DOMAIN" --non-interactive --agree-tos "${mail[@]}" --deploy-hook "$reload_cmd"; then
            warn "$(t "no certificate yet: check that $DOMAIN points to your box and that ports 80 and 443 are forwarded to this machine, then rerun: sudo $0 --reconfigure" "pas encore de certificat : vérifie que $DOMAIN pointe vers ta box et que les ports 80 et 443 sont redirigés vers cette machine, puis relance : sudo $0 --reconfigure")"
            LE_DIR=""
        fi
    fi
    if [ -n "$LE_DIR" ]; then
        [ "$TEST_CERT" = 1 ] || renew_on_its_own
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
step 3 "$(t "firewall, last checks" "pare-feu, dernières vérifications")"
if [ "$OPEN_FW" = 1 ] && [ -n "$PORTS" ]; then
    case "$FIREWALL" in
        ufw) for p in $PORTS; do ufw allow "$p/tcp" >/dev/null; done; say "ufw : $PORTS/tcp" ;;
        firewalld) for p in $PORTS; do firewall-cmd --permanent --add-port="$p/tcp" >/dev/null; done; firewall-cmd --reload >/dev/null; say "firewalld : $PORTS/tcp" ;;
    esac
fi

# One rule per range of home addresses (IPv6: mDNS only, and not when ufw leaves IPv6 alone).
open_devices() {
    local net p
    case "$FIREWALL" in
        ufw)
            for net in $HOME_V4; do ufw allow proto udp from "$net" to any port "${DEVICE_PORTS// /,}" comment 'HomeSmart devices' >/dev/null || return 1; done
            for net in $HOME_V6; do ufw allow proto udp from "$net" to any port 5353 comment 'HomeSmart devices' >/dev/null 2>&1 || true; done ;;
        firewalld)
            for net in $HOME_V4; do for p in $DEVICE_PORTS; do
                firewall-cmd --permanent --add-rich-rule="rule family=\"ipv4\" source address=\"$net\" port port=\"$p\" protocol=\"udp\" accept" >/dev/null || return 1
            done; done
            for net in $HOME_V6; do firewall-cmd --permanent --add-rich-rule="rule family=\"ipv6\" source address=\"$net\" port port=\"5353\" protocol=\"udp\" accept" >/dev/null || true; done
            firewall-cmd --reload >/dev/null ;;
    esac
}
if [ "$OPEN_DEVICES" = 1 ]; then
    if open_devices; then say "$FIREWALL : $DEVICE_PORTS/udp ($(t "home network" "réseau de la maison"))"
    else warn "$(t "$FIREWALL refused the rule for the devices: see docs/SERVER.md, \"Firewall\"" "$FIREWALL a refusé la règle pour les appareils : voir docs/SERVER.md, « Firewall »")"; fi
fi

# --- What next -----------------------------------------------------------------------------------
FP="$(as_service "$BIN" --data /var/lib/homesmart --settings /etc/homesmart/server.json --logs /var/log/homesmart fingerprint 2>/dev/null || true)"
IP="$(hostname -I 2>/dev/null | awk '{print $1}' || true)"
gauge_stop
echo
if [ "$UP" -eq 0 ]; then say "$(t "HomeSmart server installed and started." "Serveur HomeSmart installé et démarré.")"
else say "$(t "HomeSmart server installed, but it does not answer yet." "Serveur HomeSmart installé, mais il ne répond pas encore.")"; fi
if [[ "$LISTEN_NOW" != 127.* && "$LISTEN_NOW" != "[::1]"* ]]; then
    note "$(t "Administration" "Administration") :  https://${IP:-$(hostname)}:$PORT/admin   ($(t "home network" "réseau de la maison"))"
fi
[ -n "$PUBLIC_NOW" ] && note "$(t "Administration" "Administration") :  $PUBLIC_NOW/admin"
[ "$DIRECT" -eq 1 ] && note "$(t "Internet box" "Box Internet") :      $(t "forward TCP port $PORT to ${IP:-this machine}, port $PORT; nothing else" "redirige le port TCP $PORT vers ${IP:-cette machine}, port $PORT ; rien d'autre")"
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
[ "$DEVICES_UNHEARD" = 1 ] && note "$(t "Devices" "Appareils") :           $(t "$FIREWALL does not let them be heard (UDP $DEVICE_PORTS): Tuya and Matter devices will not be found. See docs/SERVER.md, \"Firewall\"." "$FIREWALL ne les laisse pas se faire entendre (UDP $DEVICE_PORTS) : les appareils Tuya et Matter ne seront pas trouvés. Voir docs/SERVER.md, « Firewall ».")"
[ "$ZONE_KNOWN" -eq 1 ] || note "$(t "Time" "Heure") :              $(t "this machine is on $ZONE time: the programmes would follow it. For the house's: sudo homesmart-admin timezone Europe/Paris" "cette machine est à l'heure $ZONE : les programmes la suivraient. Pour celle de la maison : sudo homesmart-admin timezone Europe/Paris")"
[ "$PACKAGE" -eq 1 ] && [ "$INTERACTIVE" -eq 0 ] && note "$(t "Access (home network, Internet)" "Accès (réseau de la maison, Internet)") : sudo /usr/share/homesmart/install.sh --package --reconfigure"
true
