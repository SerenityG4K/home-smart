"""Hôte des intégrations Home Assistant de HomeSmart.

Lancé par le serveur HomeSmart dans son propre environnement Python. Il fait tourner le cœur
officiel de Home Assistant (paquet « homeassistant », Apache-2.0) sans sa page web, sans son
historique, sans ses automatismes, et n'ouvre aucun port de commande : le serveur lui parle par
l'entrée et la sortie standard, une ligne de JSON par message.

- demande :  {"id": 3, "cmd": "set", ...}   réponse : {"id": 3, "ok": ...} ou {"id": 3, "error": "…"}
- événements : {"event": "ready" | "devices" | "status" | "store", ...}

Ce que Home Assistant enregistrerait en clair (« .storage » : mots de passe et jetons des
intégrations) n'est jamais écrit ici : chaque enregistrement part au serveur, qui le chiffre.
"""

import asyncio
import json
import logging
import os
import re
import sys
import threading
from datetime import date, datetime, time, timedelta

# L'entrée et la sortie standard servent au protocole ; les bibliothèques n'en voient que des
# remplaçantes. Pour la sortie, ce qu'elles écrivent va dans les messages d'erreur. Pour l'entrée,
# c'est nécessaire sous Windows : y charger une bibliothèque C (numpy) se fige sans fin tant qu'un
# autre fil attend une ligne sur l'entrée standard.
OUT = os.fdopen(os.dup(1), "w", encoding="utf-8", newline="\n")
os.dup2(2, 1)
sys.stdout = sys.stderr
IN = os.fdopen(os.dup(0), "rb")
_nothing = os.open(os.devnull, os.O_RDONLY)
os.dup2(_nothing, 0)
os.close(_nothing)

LOG = logging.getLogger("homesmart")
STORE = {}
LOCK = threading.Lock()


def send(msg):
    line = json.dumps(msg, ensure_ascii=False, default=str, separators=(",", ":"))
    with LOCK:
        try:
            OUT.write(line + "\n")
            OUT.flush()
        except (OSError, ValueError):
            os._exit(0)  # le serveur n'est plus là


# ---------------------------------------------------------------------------------------------
# Textes
# ---------------------------------------------------------------------------------------------

KINDS = {
    "alarm_control_panel": "Alarme", "binary_sensor": "Détecteur", "button": "Action", "calendar": "Agenda",
    "camera": "Caméra", "climate": "Chauffage", "cover": "Volet", "date": "Date", "datetime": "Date et heure",
    "device_tracker": "Présence", "event": "Événement", "fan": "Ventilateur", "humidifier": "Humidificateur",
    "image": "Image", "lawn_mower": "Tondeuse", "light": "Lumière", "lock": "Serrure", "media_player": "Lecteur",
    "notify": "Message", "number": "Réglage", "remote": "Télécommande", "scene": "Ambiance", "select": "Choix",
    "sensor": "Mesure", "siren": "Sirène", "switch": "Interrupteur", "text": "Texte", "time": "Heure",
    "todo": "Liste", "update": "Mise à jour", "vacuum": "Aspirateur", "valve": "Vanne",
    "water_heater": "Chauffe-eau", "weather": "Météo",
}
MODES = {
    "off": "Éteint", "heat": "Chauffer", "cool": "Refroidir", "heat_cool": "Chauffer ou refroidir", "auto": "Automatique",
    "dry": "Déshumidifier", "fan_only": "Ventiler", "on": "Allumé", "eco": "Éco", "away": "Absent", "boost": "Boost",
    "comfort": "Confort", "home": "Présent", "sleep": "Nuit", "none": "Aucun", "low": "Lent", "medium": "Moyen",
    "high": "Rapide", "normal": "Normal", "one": "Le titre", "all": "Tout", "forward": "Avant", "reverse": "Arrière",
}
COUNTRIES = {
    "FR": "France", "BE": "Belgique", "CH": "Suisse", "LU": "Luxembourg", "CA": "Canada", "DE": "Allemagne",
    "ES": "Espagne", "IT": "Italie", "GB": "Royaume-Uni", "US": "États-Unis", "NL": "Pays-Bas", "PT": "Portugal",
    "MA": "Maroc", "DZ": "Algérie", "TN": "Tunisie", "SN": "Sénégal", "CI": "Côte d’Ivoire", "MC": "Monaco",
}
# Champs de formulaire qui portent un secret, d'après les noms qu'emploient les intégrations.
SECRET = re.compile(
    r"(?<!by)pass(?!iv|eng|age|ing)|secret|(?<!max_)token|api_?key|(?<!public)_key$|^key$|(bind|private)_?key|key_?pem|psk|irk$|credential"
    r"|pin$|^pin(?![a-z])|pin_?code|(user|access|alarm|lock|door|security|installer|arm|disarm)_?codes?$", re.I)
# Mot de passe écrit dans une adresse : « rtsp://moi:secret@192.168.1.20/ », « …/image.cgi?user=moi&pwd=secret ».
IN_URL = re.compile(r"(://[^/@\s:]*:)[^/\s]+(?=@)|([?&][^=&\s]*(?:pass|pwd|psw|token|secret|key|auth)[^=&\s]*=)[^&\s]+", re.I)
# Ce qui dit où part un secret, et comment ; un champ de texte libre en fait partie, sauf ces noms.
WHERE = re.compile(r"host|ur[il](?![fnt])|addr|server|broker|endpoint|gateway|proxy|(?<![a-z])(ip|port)(?![a-z])|transport|ssl|tls|cert|verif(?!ication)|secure|protocol|scheme|^device$|resource", re.I)
# Une réponse qui ressemble à une adresse, quel que soit le nom de son champ.
ADDRESS = re.compile(r"://|(?<![\d.])\d{1,3}(\.\d{1,3}){3}(?![\d.])|[0-9a-f]*::[0-9a-f]|([0-9a-f]{1,4}:){7}[0-9a-f]|^\s*[\w-]+(\.[\w-]+)*\.[a-z]{2,}(:\d+)?\s*$", re.I)
HARMLESS = {"name", "title", "label", "description", "language", "prompt", "device_name", "friendly_name"}
# Déjà pris en charge par HomeSmart sans ce module.
NATIVE = {"tuya": "Smart Life et Tuya", "freebox": "Freebox", "zha": "Zigbee", "zwave_js": "Z-Wave", "matter": "Matter", "mqtt": "MQTT"}
# Montré à la place d'un secret déjà enregistré ; renvoyé tel quel, il veut dire « inchangé ».
MASK = "••••••••"
RETYPE = "L'adresse ou le compte a changé : retape ce champ, l'ancien secret n'est pas envoyé ailleurs."
RESTART = "L'adresse a changé, mais le secret enregistré n'a pas été retapé : ferme ce formulaire, rouvre-le, et retape-le à l'étape où il est demandé."
REMAKE = "L'adresse a changé, et le secret enregistré ne peut pas être retapé ici : retire cette intégration, puis ajoute-la avec la nouvelle adresse."
UNMASK = "Remplace les points par les vrais secrets : en modifiant ce champ, il faut les retaper."


def hide(v, secret=False):
    """Copie de `v` où les secrets, même au fond d'un objet, sont remplacés par des points."""
    if isinstance(v, dict):
        return {k: hide(x, secret or bool(SECRET.search(str(k)))) for k, x in v.items()}
    if isinstance(v, (list, tuple)):
        return [hide(x, secret) for x in v]
    if secret and not isinstance(v, bool) and v not in (None, ""):
        return MASK
    return IN_URL.sub(lambda m: (m[1] or m[2]) + MASK, v) if isinstance(v, str) else v


def holds(v, secret):
    """`secret` est-il dans `v` ?"""
    inside = v.values() if hasattr(v, "values") else v if isinstance(v, (list, tuple)) else ()
    return v == secret or any(holds(x, secret) for x in inside)


def secrets(v, path=(), secret=False):
    """Les secrets rangés dans `v`, même au fond d'un objet, avec les noms qui y mènent. Pas ceux écrits
    dans une adresse : ils ne partent que vers elle."""
    if hasattr(v, "items"):
        for k, x in v.items():
            yield from secrets(x, (*path, str(k)), secret or bool(SECRET.search(str(k))))
    elif isinstance(v, (list, tuple)):
        for x in v:
            yield from secrets(x, path, secret)
    elif secret and not isinstance(v, bool) and not empty(v):
        yield path, v


def empty(v):
    """Rien, ou autant dire rien : une intégration le remplace souvent par ce qu'elle a enregistré."""
    return v is None or (not v.strip() if isinstance(v, str) else isinstance(v, (dict, list, tuple)) and not v)


def places(entry):
    """Où cette intégration envoie ses secrets."""
    return {k: v for d in (entry.data, entry.options) for k, v in d.items() if WHERE.search(k)} if entry else {}


def heard(**more):
    """Ce qu'un formulaire a appris jusqu'ici. `moved` : une réponse a pu changer la destination ;
    `away` : elle l'a changée à coup sûr ; `kept` : secrets non retapés ; `given` : champs remplis."""
    return {"moved": False, "away": False, "typed": [], "steps": {}, "places": {}, "now": {}, "kept": [], "given": set(), "errors": {}, **more}


def humanize(key):
    words = str(key).replace("_", " ").replace("-", " ").strip()
    return words[:1].upper() + words[1:]


def plain(text, placeholders=None):
    """Texte d'une intégration : variables remplies, Markdown retiré, nommé HomeSmart."""
    if not text:
        return ""
    text = str(text)
    for k, v in (placeholders or {}).items():
        text = text.replace("{" + str(k) + "}", str(v))
    text = re.sub(r"!\[[^\]]*\]\([^)]*\)", "", text)
    text = re.sub(r"\[([^\]]+)\]\(([^)]+)\)", lambda m: m[1] if m[1] == m[2] else f"{m[1]} ({m[2]})", text)
    text = re.sub(r"</?[a-zA-Z][^>]*>", "", text)
    text = re.sub(r"\*\*|__|`", "", text)
    text = re.sub(r"^#+\s*", "", text, flags=re.M)
    return re.sub(r"\n{3,}", "\n\n", text).replace("Home Assistant", "HomeSmart").strip()


def number(value, digits=None):
    try:
        f = float(value)
    except (TypeError, ValueError):
        return str(value)
    if f != f or f in (float("inf"), float("-inf")):
        return str(value)
    s = f"{f:.{digits}f}" if digits is not None else f"{f:.2f}".rstrip("0").rstrip(".")
    return ("0" if s in ("-0", "") else s).replace(".", ",")


def when(value):
    """Date lisible, à l'heure de la maison."""
    from homeassistant.util import dt as dt_util

    if isinstance(value, str):
        parsed = dt_util.parse_datetime(value)
        if parsed is None:
            return value
        value = parsed
    if value.tzinfo is not None:
        value = dt_util.as_local(value)
    return value.strftime("%d/%m/%Y %H:%M")


# ---------------------------------------------------------------------------------------------
# Commandes d'un appareil : chaque commande dit comment l'afficher et quoi appeler
# ---------------------------------------------------------------------------------------------


class Controls:
    """Commandes d'une entité. `power` : peut allumer l'appareil (protections du serveur)."""

    def __init__(self, domain, tr):
        self.domain = domain
        self.tr = tr
        self.items = []
        self.calls = {}

    def add(self, key, kind, label, call, value=None, **more):
        self.items.append({"key": key, "type": kind, "label": label, "value": value, **{k: v for k, v in more.items() if v is not None}})
        self.calls[key] = call

    def switch(self, key, label, value, call, **more):
        self.add(key, "switch", label, call, bool(value), **more)

    def button(self, key, label, service, data=None, **more):
        self.add(key, "button", label, lambda _v: (self.domain, service, dict(data or {})), **more)

    def range(self, key, label, value, lo, hi, step, unit, call, **more):
        if lo is None or hi is None or float(hi) <= float(lo):
            return
        self.add(key, "range", label, call, value, min=lo, max=hi, step=step or 1, unit=unit, **more)

    def choice(self, key, label, value, options, call, attr=None, **more):
        options = [o for o in (options or []) if o is not None]
        if not options:
            return
        opts = [{"v": o, "l": self.tr(attr, o)} for o in options]
        self.add(key, "choice", label, call, value, options=opts, **more)

    def run(self, key, value):
        """Vérifie la valeur, puis rend (domaine, service, données)."""
        item = next((i for i in self.items if i["key"] == key), None)
        if item is None:
            raise ValueError("cette commande n'existe plus sur l'appareil")
        kind = item["type"]
        if kind == "switch":
            value = value is True
        elif kind == "range":
            value = float(value)
            if not item["min"] <= value <= item["max"]:
                raise ValueError(f"valeur hors limites ({number(item['min'])} à {number(item['max'])})")
            if float(value).is_integer():
                value = int(value)
        elif kind == "choice":
            found = next((o["v"] for o in item["options"] if o["v"] == value or str(o["v"]) == str(value)), None)
            if found is None:
                raise ValueError("choix inconnu de l'appareil")
            value = found
        elif kind == "color":
            hue, sat = float(value[0]), float(value[1])
            if not (0 <= hue <= 360 and 0 <= sat <= 100):
                raise ValueError("couleur invalide")
            value = [hue, sat]
        elif kind in ("text", "code"):
            value = "" if value is None else str(value)
        return self.calls[key](value)


def is_password(domain, state):
    return domain == "text" and state.attributes.get("mode") == "password"


def controls_of(domain, state, tr):
    a = state.attributes
    c = Controls(domain, tr)
    feat = int(a.get("supported_features") or 0)
    svc = lambda name, **data: (domain, name, data)  # noqa: E731
    on = state.state == "on"

    def onoff(key="on", label="Allumé", value=None, **more):
        c.switch(key, label, on if value is None else value, lambda v: svc("turn_on" if v else "turn_off"), power=True, **more)

    if domain == "light":
        onoff()
        modes = {str(m) for m in a.get("supported_color_modes") or []}
        if modes - {"onoff", "unknown"}:
            level = a.get("brightness")
            c.range("brightness", "Luminosité", max(1, round(level * 100 / 255)) if level else (0 if not on else 100), 1, 100, 1, "%",
                    lambda v: svc("turn_on", brightness_pct=v), power=True)
        if "color_temp" in modes:
            c.range("temperature", "Température de blanc", a.get("color_temp_kelvin"), a.get("min_color_temp_kelvin"), a.get("max_color_temp_kelvin"), 50, "K",
                    lambda v: svc("turn_on", color_temp_kelvin=v), power=True, style="white")
        if modes & {"hs", "rgb", "rgbw", "rgbww", "xy"}:
            hs = a.get("hs_color")
            c.add("color", "color", "Couleur", lambda v: svc("turn_on", hs_color=v), list(hs) if hs else None, power=True)
        if feat & 4:
            c.choice("effect", "Effet", a.get("effect"), a.get("effect_list"), lambda v: svc("turn_on", effect=v), "effect", power=True)
    elif domain == "switch":
        onoff()
    elif domain == "cover":
        if feat & 1:
            c.button("open", "Ouvrir", "open_cover", power=True)
        if feat & 8:
            c.button("stop", "Arrêter", "stop_cover")
        if feat & 2:
            c.button("close", "Fermer", "close_cover")
        if feat & 4:
            c.range("position", "Ouverture", a.get("current_position"), 0, 100, 1, "%", lambda v: svc("set_cover_position", position=v), power=True)
        if feat & 16:
            c.button("tilt_open", "Ouvrir les lames", "open_cover_tilt")
        if feat & 64:
            c.button("tilt_stop", "Arrêter les lames", "stop_cover_tilt")
        if feat & 32:
            c.button("tilt_close", "Fermer les lames", "close_cover_tilt")
        if feat & 128:
            c.range("tilt", "Inclinaison des lames", a.get("current_tilt_position"), 0, 100, 1, "%", lambda v: svc("set_cover_tilt_position", tilt_position=v))
    elif domain == "valve":
        if feat & 1:
            c.button("open", "Ouvrir", "open_valve", power=True)
        if feat & 8:
            c.button("stop", "Arrêter", "stop_valve")
        if feat & 2:
            c.button("close", "Fermer", "close_valve")
        if feat & 4:
            c.range("position", "Ouverture", a.get("current_position"), 0, 100, 1, "%", lambda v: svc("set_valve_position", position=v), power=True)
    elif domain == "climate":
        c.choice("mode", "Mode", state.state, a.get("hvac_modes"), lambda v: svc("set_hvac_mode", hvac_mode=v), None, power=True)
        lo, hi, step = a.get("min_temp"), a.get("max_temp"), a.get("target_temp_step") or 0.5
        unit = "°C"
        if feat & 1 and (a.get("temperature") is not None or not feat & 2):
            c.range("target", "Température voulue", a.get("temperature"), lo, hi, step, unit, lambda v: svc("set_temperature", temperature=v), power=True)
        if feat & 2 and a.get("target_temp_low") is not None:
            low, high = a.get("target_temp_low"), a.get("target_temp_high")
            c.range("target_low", "Pas moins de", low, lo, hi, step, unit, lambda v: svc("set_temperature", target_temp_low=v, target_temp_high=max(v, high or v)), power=True)
            c.range("target_high", "Pas plus de", high, lo, hi, step, unit, lambda v: svc("set_temperature", target_temp_low=min(v, low or v), target_temp_high=v), power=True)
        if feat & 4:
            c.range("humidity", "Humidité voulue", a.get("humidity"), a.get("min_humidity"), a.get("max_humidity"), 1, "%", lambda v: svc("set_humidity", humidity=v))
        if feat & 16:
            c.choice("preset", "Préréglage", a.get("preset_mode"), a.get("preset_modes"), lambda v: svc("set_preset_mode", preset_mode=v), "preset_mode", power=True)
        if feat & 8:
            c.choice("fan", "Ventilation", a.get("fan_mode"), a.get("fan_modes"), lambda v: svc("set_fan_mode", fan_mode=v), "fan_mode")
        if feat & 32:
            c.choice("swing", "Balayage vertical", a.get("swing_mode"), a.get("swing_modes"), lambda v: svc("set_swing_mode", swing_mode=v), "swing_mode")
        if feat & 512:
            c.choice("swing_h", "Balayage horizontal", a.get("swing_horizontal_mode"), a.get("swing_horizontal_modes"),
                     lambda v: svc("set_swing_horizontal_mode", swing_horizontal_mode=v), "swing_horizontal_mode")
    elif domain == "water_heater":
        if feat & 8:
            onoff(value=state.state != "off")
        if feat & 2:
            c.choice("mode", "Mode", state.state, a.get("operation_list"), lambda v: svc("set_operation_mode", operation_mode=v), None, power=True)
        if feat & 1:
            c.range("target", "Température voulue", a.get("temperature"), a.get("min_temp"), a.get("max_temp"), a.get("target_temp_step") or 1, "°C",
                    lambda v: svc("set_temperature", temperature=v), power=True)
        if feat & 4:
            c.switch("away", "Mode absence", a.get("away_mode") in ("on", True), lambda v: svc("set_away_mode", away_mode=v))
    elif domain == "fan":
        onoff()
        if feat & 1:
            c.range("speed", "Vitesse", a.get("percentage") or 0, 0, 100, a.get("percentage_step") or 1, "%", lambda v: svc("set_percentage", percentage=round(v)), power=True)
        if feat & 8:
            c.choice("preset", "Préréglage", a.get("preset_mode"), a.get("preset_modes"), lambda v: svc("set_preset_mode", preset_mode=v), "preset_mode", power=True)
        if feat & 2:
            c.switch("oscillate", "Oscillation", a.get("oscillating"), lambda v: svc("oscillate", oscillating=v))
        if feat & 4:
            c.choice("direction", "Sens", a.get("direction"), ["forward", "reverse"], lambda v: svc("set_direction", direction=v), "direction")
    elif domain == "humidifier":
        onoff()
        c.range("humidity", "Humidité voulue", a.get("humidity"), a.get("min_humidity"), a.get("max_humidity"), 1, "%", lambda v: svc("set_humidity", humidity=v))
        if feat & 1:
            c.choice("mode", "Mode", a.get("mode"), a.get("available_modes"), lambda v: svc("set_mode", mode=v), "mode", power=True)
    elif domain == "media_player":
        if feat & (128 | 256):
            onoff(value=state.state not in ("off", "standby"))
        if feat & 16:
            c.button("previous", "Précédent", "media_previous_track")
        if state.state == "playing" and feat & 1:
            c.button("pause", "Pause", "media_pause")
        elif feat & 16384:
            c.button("play", "Lecture", "media_play")
        if feat & 4096:
            c.button("stop", "Arrêter", "media_stop")
        if feat & 32:
            c.button("next", "Suivant", "media_next_track")
        if feat & 4:
            vol = a.get("volume_level")
            c.range("volume", "Volume", round(vol * 100) if vol is not None else None, 0, 100, 1, "%", lambda v: svc("volume_set", volume_level=v / 100))
        elif feat & 1024:
            c.button("volume_down", "Volume −", "volume_down")
            c.button("volume_up", "Volume +", "volume_up")
        if feat & 8:
            c.switch("mute", "Muet", a.get("is_volume_muted"), lambda v: svc("volume_mute", is_volume_muted=v))
        if feat & 2048:
            c.choice("source", "Source", a.get("source"), a.get("source_list"), lambda v: svc("select_source", source=v), "source")
        if feat & 65536:
            c.choice("sound", "Mode sonore", a.get("sound_mode"), a.get("sound_mode_list"), lambda v: svc("select_sound_mode", sound_mode=v), "sound_mode")
        if feat & 32768:
            c.switch("shuffle", "Lecture aléatoire", a.get("shuffle"), lambda v: svc("shuffle_set", shuffle=v))
        if feat & 262144:
            c.choice("repeat", "Répéter", a.get("repeat"), ["off", "one", "all"], lambda v: svc("repeat_set", repeat=v), "repeat")
        if feat & 8192:
            c.button("clear", "Vider la liste", "clear_playlist")
        if feat & 512:
            c.add("play_url", "text", "Lire une adresse (https://…)", lambda v: svc("play_media", media_content_id=v, media_content_type="music"), None)
    elif domain == "vacuum":
        if feat & 8192:
            c.button("start", "Aspirer", "start", power=True)
        if feat & 4:
            c.button("pause", "Pause", "pause")
        if feat & 8:
            c.button("stop", "Arrêter", "stop")
        if feat & 16:
            c.button("dock", "À la base", "return_to_base")
        if feat & 1024:
            c.button("spot", "Nettoyer ici", "clean_spot", power=True)
        if feat & 512:
            c.button("locate", "Le faire sonner", "locate")
        if feat & 32:
            c.choice("fan", "Puissance d'aspiration", a.get("fan_speed"), a.get("fan_speed_list"), lambda v: svc("set_fan_speed", fan_speed=v), "fan_speed")
        if feat & 256:
            c.add("command", "text", "Commande propre au robot", lambda v: svc("send_command", command=v), None)
    elif domain == "lawn_mower":
        if feat & 1:
            c.button("start", "Tondre", "start_mowing", power=True)
        if feat & 2:
            c.button("pause", "Pause", "pause")
        if feat & 4:
            c.button("dock", "À la base", "dock")
    elif domain == "lock":
        fmt = a.get("code_format")
        coded = lambda name: lambda v: svc(name, **({"code": v} if v else {}))  # noqa: E731
        kind = "code" if fmt else "button"
        c.add("lock", kind, "Verrouiller", coded("lock") if fmt else lambda _v: svc("lock"))
        c.add("unlock", kind, "Déverrouiller", coded("unlock") if fmt else lambda _v: svc("unlock"), confirm="Déverrouiller la porte ?")
        if feat & 1:
            c.add("open", kind, "Ouvrir la porte", coded("open") if fmt else lambda _v: svc("open"), confirm="Ouvrir la porte ?")
    elif domain == "alarm_control_panel":
        fmt = a.get("code_format")
        arm = "code" if fmt and a.get("code_arm_required", True) else "button"
        for bit, key, label in ((1, "arm_home", "Activer, présent"), (2, "arm_away", "Activer, absent"), (4, "arm_night", "Activer, nuit"),
                                (32, "arm_vacation", "Activer, vacances"), (16, "arm_custom_bypass", "Activer, sur mesure")):
            if feat & bit:
                c.add(key, arm, label, (lambda s: lambda v: svc(s, **({"code": v} if v else {})))("alarm_" + key))
        c.add("disarm", "code" if fmt else "button", "Désactiver", lambda v: svc("alarm_disarm", **({"code": v} if v else {})), confirm="Désactiver l'alarme ?")
        if feat & 8:
            c.button("trigger", "Déclencher", "alarm_trigger", confirm="Déclencher l'alarme maintenant ?")
    elif domain == "siren":
        onoff(label="Sirène", confirm="Faire sonner la sirène ?")
        if feat & 4 and a.get("available_tones"):
            tones = a["available_tones"]
            c.choice("tone", "Faire sonner avec", None, list(tones.values()) if isinstance(tones, dict) else tones, lambda v: svc("turn_on", tone=v), "tone", power=True)
    elif domain == "remote":
        onoff()
        if feat & 4:
            c.choice("activity", "Activité", a.get("current_activity"), a.get("activity_list"), lambda v: svc("turn_on", activity=v), "activity", power=True)
        c.add("command", "text", "Envoyer une touche", lambda v: svc("send_command", command=[v]), None)
    elif domain == "number":
        try:
            value = float(state.state)
        except ValueError:
            value = None
        c.range("value", "Valeur", value, a.get("min"), a.get("max"), a.get("step"), a.get("unit_of_measurement"), lambda v: svc("set_value", value=v),
                style="box" if a.get("mode") == "box" else None)
    elif domain == "select":
        c.choice("value", "Choix", state.state, a.get("options"), lambda v: svc("select_option", option=v), None)
    elif domain == "button":
        c.button("press", "Lancer", "press")
    elif domain == "scene":
        c.button("activate", "Activer", "turn_on", power=True)
    elif domain == "text":
        c.add("value", "text", "Texte", lambda v: svc("set_value", value=v), None if is_password(domain, state) else state.state,
              secret=True if is_password(domain, state) else None)
    elif domain == "date":
        c.add("value", "date", "Date", lambda v: svc("set_value", date=str(v)), state.state)
    elif domain == "time":
        c.add("value", "time", "Heure", lambda v: svc("set_value", time=str(v)), state.state)
    elif domain == "datetime":
        c.add("value", "datetime", "Date et heure", lambda v: svc("set_value", datetime=str(v)), state.state)
    elif domain == "notify":
        c.add("message", "text", "Envoyer un message", lambda v: svc("send_message", message=v), None)
    elif domain == "update":
        if feat & 1 and on and not a.get("in_progress"):
            c.button("install", "Installer la mise à jour", "install", confirm="Installer la mise à jour de cet appareil ? Il peut redémarrer.")
    return c


# Attributs déjà montrés autrement, ou sans intérêt à l'écran.
SKIP_ATTRS = {
    "friendly_name", "icon", "supported_features", "device_class", "state_class", "unit_of_measurement", "attribution", "assumed_state",
    "entity_picture", "restored", "editable", "options", "min", "max", "step", "mode", "pattern", "supported_color_modes", "color_mode",
    "brightness", "hs_color", "rgb_color", "rgbw_color", "rgbww_color", "xy_color", "color_temp", "color_temp_kelvin", "min_mireds", "max_mireds",
    "min_color_temp_kelvin", "max_color_temp_kelvin", "effect", "effect_list", "hvac_modes", "min_temp", "max_temp", "target_temp_step", "temperature",
    "target_temp_low", "target_temp_high", "fan_mode", "fan_modes", "preset_mode", "preset_modes", "swing_mode", "swing_modes",
    "swing_horizontal_mode", "swing_horizontal_modes", "min_humidity", "max_humidity", "humidity", "current_position", "current_tilt_position", "percentage",
    "percentage_step", "oscillating", "direction", "volume_level", "is_volume_muted", "source", "source_list", "sound_mode", "sound_mode_list",
    "shuffle", "repeat", "media_content_id", "media_content_type", "media_position", "media_position_updated_at", "entity_picture_local",
    "access_token", "fan_speed", "fan_speed_list", "code_format", "code_arm_required", "available_modes", "operation_list", "operation_mode",
    "away_mode", "available_tones", "event_types", "installed_version", "latest_version", "release_url", "release_summary", "in_progress", "update_percentage",
    "auto_update", "display_precision", "skipped_version", "title", "current_activity", "activity_list", "media_duration", "token", "model_id",
    "is_closed", "supported_speeds", "open_tilt_position", "closed_tilt_positions", "tilt_start_angle", "tilt_end_angle", "target_humidity_step",
}
ATTR_NAMES = {
    "current_temperature": "Température mesurée", "current_humidity": "Humidité mesurée", "hvac_action": "En ce moment", "media_title": "Titre",
    "media_artist": "Artiste", "media_album_name": "Album", "media_series_title": "Série", "media_season": "Saison", "media_episode": "Épisode",
    "app_name": "Application", "battery_level": "Batterie", "ip": "Adresse IP", "mac": "Adresse MAC", "host_name": "Nom sur le réseau",
    "source_type": "Origine", "last_reset": "Remis à zéro", "event_type": "Dernier événement", "changed_by": "Changé par", "wind_speed": "Vent",
    "pressure": "Pression", "wind_bearing": "Direction du vent", "dew_point": "Point de rosée", "cloud_coverage": "Couverture nuageuse", "uv_index": "Indice UV",
}
# Ordre d'importance : la première entité trouvée représente l'appareil sur sa tuile.
MAIN = ["climate", "water_heater", "light", "cover", "lock", "alarm_control_panel", "vacuum", "lawn_mower", "media_player", "fan", "humidifier", "valve",
        "siren", "switch", "remote", "camera", "weather", "device_tracker", "sensor", "binary_sensor", "select", "number", "button", "scene", "event",
        "update", "notify", "text", "time", "date", "datetime", "todo", "calendar", "image"]
MEASURES = ["temperature", "humidity", "carbon_dioxide", "power", "energy", "battery", "pm25", "illuminance", "pressure", "voltage"]


# Pièces de l'assistant vocal et de la carte de Home Assistant : sans objet ici.
UNUSED = {"ai_task", "assist_satellite", "conversation", "geo_location", "stt", "tag", "tts", "wake_word", "zone"}


class Host:
    def __init__(self, init):
        self.init = init
        self.hass = None
        self.flows = {}  # identifiant du formulaire → (gestionnaire, domaine, catégorie, champs, résultat)
        self.said = {}  # identifiant du formulaire → ce qu'il a appris (`heard`)
        self.found = {}  # appareils vus sur le réseau, pas encore ajoutés
        self.sent = {}  # dernière version envoyée de chaque appareil
        self.dirty = set()
        self.all_dirty = False
        self.status_sent = None
        self.timer = None
        self.pending_status = False
        self.ready = False

    # --- Démarrage -------------------------------------------------------------------------

    def patch(self):
        """Ce qui change par rapport à un Home Assistant ordinaire."""
        from homeassistant.helpers import discovery_flow, storage
        from homeassistant.util import json as json_util

        class ServerStore(storage._FileStoreIO):
            """Enregistrements gardés en mémoire et confiés au serveur, qui les chiffre."""

            async def async_load(self):
                raw = STORE.get(self._key)
                return json_util.json_loads(raw) if raw else {}

            async def async_write(self, mode, json_data):
                text = json_data.decode("utf-8") if isinstance(json_data, bytes) else json_data
                STORE[self._key] = text
                send({"event": "store", "key": self._key, "data": text})

            async def async_move_corrupt(self, postfix):
                return self._key + postfix

            async def async_remove(self):
                if STORE.pop(self._key, None) is not None:
                    send({"event": "store", "key": self._key, "data": None})

        storage._FileStoreIO = ServerStore
        storage._StoreManager.async_fetch = lambda _self, _key: None

        # Un appareil vu sur le réseau est proposé, jamais contacté ni téléchargé de lui-même. Seule
        # exception : une intégration déjà ajoutée, qui suit ainsi le changement d'adresse des siens.
        create = discovery_flow.async_create_flow

        def noticed(hass, domain, context, data, *args, **kwargs):
            if domain in NATIVE:
                return
            if hass.config_entries.async_entries(domain):
                create(hass, domain, context, data, *args, **kwargs)
                return
            name = getattr(data, "name", None) or (getattr(data, "upnp", None) or {}).get("friendlyName") or ""
            name = re.split(r"\._[a-z0-9-]+\._(tcp|udp)", str(name))[0]
            host = str(getattr(data, "host", None) or getattr(data, "ssdp_location", None) or "")
            host = re.sub(r"^[a-z]+://([^/:]+).*$", r"\1", host)
            key = f"{domain}|{host or name}"
            if key not in self.found and len(self.found) < 200:
                self.found[key] = {"domain": domain, "context": dict(context), "data": data, "name": name, "host": host}
                self.touch_status()

        discovery_flow.async_create_flow = noticed

    async def patch_http(self):
        """La page web de Home Assistant existe pour les intégrations, mais n'écoute sur aucun port."""
        from homeassistant.components.http import server
        from homeassistant.components import http

        async def nothing(*_args, **_kwargs):
            return None

        for cls in {server.HomeAssistantHTTP, http.HomeAssistantHTTP}:
            cls.async_bind = nothing
            cls.start = nothing
            cls.stop = nothing

    async def start(self):
        from homeassistant import auth, bootstrap, config_entries, core, core_config, loader
        from homeassistant.const import EVENT_STATE_CHANGED
        from homeassistant.helpers import device_registry as dr
        from homeassistant.helpers import entity_registry as er
        from homeassistant.helpers.dispatcher import async_dispatcher_connect
        from homeassistant.setup import async_setup_component

        self.patch()
        conf = self.init["conf"]
        os.makedirs(os.path.join(conf, ".storage"), exist_ok=True)
        hass = self.hass = core.HomeAssistant(conf)
        hass.config.language = self.init.get("lang") or "fr"
        loader.async_setup(hass)
        hass.config_entries = config_entries.ConfigEntries(hass, {})
        if not await bootstrap.async_load_base_functionality(hass):
            raise RuntimeError("les données des intégrations viennent d'une version plus récente")
        hass.auth = await auth.auth_manager_from_config(hass, [], [])
        await core_config.async_process_ha_core_config(hass, {
            "name": "HomeSmart", "latitude": self.init.get("lat") or 0.0, "longitude": self.init.get("lon") or 0.0, "elevation": 0,
            "unit_system": "metric", "time_zone": self.init.get("tz") or "UTC", "language": self.init.get("lang") or "fr",
            "country": self.init.get("country") or "FR", "currency": "EUR",
        })
        for base in ("homeassistant", "network"):
            if not await async_setup_component(hass, base, {}):
                raise RuntimeError(f"le composant {base} n'a pas démarré")
        await self.patch_http()
        if self.init.get("trial"):
            # Comme pour une intégration qui en a besoin : la page web ne doit pas s'ouvrir au démarrage.
            self.web_before = await self.web_open()
            if not await async_setup_component(hass, "http", {}):
                raise RuntimeError("le composant http n'a pas démarré")
        if self.init.get("discovery", True):
            await self.start_discovery(async_setup_component)

        hass.bus.async_listen(EVENT_STATE_CHANGED, self.on_state)
        for event in (dr.EVENT_DEVICE_REGISTRY_UPDATED, er.EVENT_ENTITY_REGISTRY_UPDATED):
            hass.bus.async_listen(event, self.on_registry)
        async_dispatcher_connect(hass, config_entries.SIGNAL_CONFIG_ENTRY_CHANGED, self.on_entry)

        domains = {e.domain for e in hass.config_entries.async_entries(include_ignore=False, include_disabled=False)}
        await asyncio.gather(*(self.setup_domain(async_setup_component, d) for d in domains))
        await hass.async_start()
        self.ready = True
        from homeassistant.const import __version__

        send({"event": "ready", "version": __version__})
        await self.flush(True)
        self.touch_status()

    async def setup_domain(self, setup, domain):
        try:
            await setup(self.hass, domain, {})
        except Exception:
            LOG.exception("démarrage de %s", domain)

    async def start_discovery(self, setup):
        """Écoute les annonces du réseau, sans jamais s'annoncer comme un serveur Home Assistant."""
        async def silent(*_args, **_kwargs):
            return None

        try:
            from homeassistant.components import zeroconf

            zeroconf._async_register_hass_zc_service = silent
            await setup(self.hass, "zeroconf", {})
            from homeassistant.components.ssdp import server

            server.Server.async_start = silent
            server.Server.async_stop = silent
            await setup(self.hass, "ssdp", {})
        except Exception:
            LOG.exception("découverte du réseau")

    # --- Changements ------------------------------------------------------------------------

    def on_state(self, event):
        self.dirty.add(event.data["entity_id"])
        self.schedule()

    on_state._hass_callback = True

    def on_registry(self, _event):
        self.all_dirty = True
        self.schedule()

    on_registry._hass_callback = True

    def on_entry(self, _change, _entry):
        self.all_dirty = True
        self.pending_status = True
        self.schedule()

    on_entry._hass_callback = True

    def touch_status(self):
        self.pending_status = True
        self.schedule()

    def schedule(self):
        if self.timer is None and self.ready:
            self.timer = self.hass.loop.call_later(0.12, lambda: self.hass.async_create_task(self.flush()))

    async def flush(self, everything=False):
        self.timer = None
        dirty, self.dirty = self.dirty, set()
        everything, self.all_dirty = everything or self.all_dirty, False
        status, self.pending_status = self.pending_status, False
        try:
            if dirty or everything:
                await self.send_devices(None if everything else dirty)
            if status or everything:
                view = await self.status()
                if view != self.status_sent:
                    self.status_sent = view
                    send({"event": "status", **view})
        except Exception:
            LOG.exception("état des appareils")

    # --- Appareils ---------------------------------------------------------------------------

    def groups(self):
        """Entités rangées par appareil ; celles sans appareil, par intégration ajoutée."""
        from homeassistant.helpers import entity_registry as er
        from homeassistant.helpers.entity import entity_sources

        groups, seen = {}, set()
        for e in er.async_get(self.hass).entities.values():
            seen.add(e.entity_id)
            if e.domain in UNUSED:
                continue
            if e.config_entry_id and not e.hidden_by:
                groups.setdefault(e.device_id or f"entry-{e.config_entry_id}", []).append((e.entity_id, e, e.config_entry_id))
        for entity_id, source in entity_sources(self.hass).items():
            entry_id = source.get("config_entry")
            if entry_id and entity_id not in seen and entity_id.split(".", 1)[0] not in UNUSED:
                groups.setdefault(f"entry-{entry_id}", []).append((entity_id, None, entry_id))
        return groups

    async def send_devices(self, dirty):
        from homeassistant.helpers import translation

        hass = self.hass
        groups = self.groups()
        domains = {e.domain for e in hass.config_entries.async_entries()}
        kinds = {eid.split(".", 1)[0] for g in groups.values() for eid, _, _ in g}
        await translation.async_load_integrations(hass, domains | kinds)
        changed = []
        for dev_id, members in groups.items():
            if dirty is not None and dev_id in self.sent and not any(eid in dirty for eid, _, _ in members):
                continue
            view = self.device_view(dev_id, members)
            if view is not None and self.sent.get(dev_id) != view:
                self.sent[dev_id] = view
                changed.append(view)
        gone = [d for d in self.sent if d not in groups or self.entry_of(groups[d]) is None]
        for d in gone:
            del self.sent[d]
        if changed or gone:
            send({"event": "devices", "changed": changed, "gone": gone})

    def entry_of(self, members):
        return self.hass.config_entries.async_get_entry(members[0][2])

    def device_view(self, dev_id, members):
        from homeassistant.config_entries import ConfigEntryState
        from homeassistant.helpers import device_registry as dr

        entry = self.entry_of(members)
        if entry is None:
            return None
        device = None if dev_id.startswith("entry-") else dr.async_get(self.hass).async_get(dev_id)
        name = (device.name_by_user or device.name) if device else None
        name = name or entry.title or entry.domain
        entities = [self.entity_view(eid, reg, name) for eid, reg, _ in members]
        entities.sort(key=lambda e: (e["cat"] != "", MAIN.index(e["kind"]) if e["kind"] in MAIN else 99, e["name"].lower()))
        main = self.main_of(entities)
        loaded = entry.state is ConfigEntryState.LOADED
        live = [e for e in entities if not e["disabled"]]
        view = {
            "id": dev_id, "entry": entry.entry_id, "domain": entry.domain, "integration": self.title_of(entry.domain), "name": name,
            "maker": (device.manufacturer if device else None) or "", "model": (device.model if device else None) or "",
            "version": str((device.sw_version if device else None) or ""), "area": self.area_of(device),
            "online": loaded and any(e["ok"] for e in live), "main": main["id"] if main else None,
            "kind": self.kind_of(main), "entities": entities,
        }
        view.update(self.summary(main, live))
        return view

    def area_of(self, device):
        from homeassistant.helpers import area_registry as ar

        area = device and (device.area_id and ar.async_get(self.hass).async_get_area(device.area_id))
        return area.name if area else ""

    def main_of(self, entities):
        best = None
        for e in entities:
            if e["cat"] or e["disabled"] or e["kind"] not in MAIN:
                continue
            rank = (MAIN.index(e["kind"]), 0 if e["whole"] else 1)
            if best is None or rank < best[0]:
                best = (rank, e)
        return best[1] if best else (next((e for e in entities if not e["disabled"]), None))

    def kind_of(self, main):
        if main is None:
            return "generic"
        if main["kind"] == "switch" and main["class"] == "outlet":
            return "plug"
        return main["kind"]

    def summary(self, main, live):
        """Ce que montre la tuile : texte court, allumé ou non, niveau de remplissage."""
        if main is None:
            return {"summary": "", "on": None, "level": None}
        value = {c["key"]: c for c in main["controls"]}
        on, level, text = None, None, main["text"]
        kind = main["kind"]
        if "on" in value:
            on = bool(value["on"]["value"])
        if kind == "light" and on and "brightness" in value:
            level = (value["brightness"]["value"] or 0) / 100
            text = f"{number(value['brightness']['value'])} %"
        elif kind in ("cover", "valve") and "position" in value and value["position"]["value"] is not None:
            level = value["position"]["value"] / 100
            on = level > 0
        elif kind in ("cover", "valve"):
            on = main["state"] in ("open", "opening")
        elif kind == "climate":
            on = main["state"] not in ("off", "unavailable", "unknown")
            now = main.get("now")
            target = value.get("target", {}).get("value")
            if now is not None:
                text = f"{number(now, 1)} °C"
                if on and target is not None:
                    text += f", réglé sur {number(target)} °C"
        elif kind == "lock":
            on = main["state"] in ("unlocked", "open", "opening", "unlocking")
        elif kind in ("vacuum", "lawn_mower"):
            on = main["state"] in ("cleaning", "mowing")
        elif kind == "fan" and on and value.get("speed", {}).get("value"):
            level = value["speed"]["value"] / 100
            text = f"{number(value['speed']['value'])} %"
        elif kind in ("sensor", "binary_sensor"):
            measures = [e for e in live if e["kind"] == "sensor" and not e["cat"] and e["ok"] and e["class"] in MEASURES]
            measures.sort(key=lambda e: MEASURES.index(e["class"]))
            if kind == "sensor" and measures:
                text = ", ".join(e["text"] for e in measures[:2])
        return {"summary": text, "on": on, "level": level}

    def title_of(self, domain):
        from homeassistant.helpers import translation

        cached = translation.async_get_cached_translations(self.hass, self.hass.config.language, "title", domain)
        title = cached.get(f"component.{domain}.title")
        if not title:
            from homeassistant import loader

            try:
                title = loader.async_get_loaded_integration(self.hass, domain).name
            except Exception:
                title = humanize(domain)
        return title

    def entity_view(self, entity_id, reg, device_name):
        from homeassistant.helpers import translation

        hass = self.hass
        domain = entity_id.split(".", 1)[0]
        state = hass.states.get(entity_id)
        raw = None
        if reg is not None:
            raw = reg.name or reg.original_name
        elif state is not None:
            raw = state.attributes.get("friendly_name")
        name = (raw or "").strip()
        if name.lower().startswith(device_name.lower()):
            name = name[len(device_name):].strip(" -–:")
        whole = not name
        cat = str(getattr(reg, "entity_category", None) or "")
        device_class = (reg and (reg.device_class or reg.original_device_class)) or (state and state.attributes.get("device_class")) or ""
        view = {
            "id": entity_id, "kind": domain, "name": name[:1].upper() + name[1:] or KINDS.get(domain, humanize(domain)), "whole": whole,
            "cat": cat, "class": str(device_class), "disabled": bool(reg and reg.disabled_by), "ok": False, "state": "", "text": "", "controls": [], "info": [],
        }
        if view["disabled"]:
            view["text"] = "Pas affiché"
            return view
        if state is None or state.state == "unavailable":
            view["state"], view["text"] = "unavailable", "Injoignable"
            return view
        platform, key = (reg.platform, reg.translation_key) if reg else (None, None)

        def tr(attr, option):
            text = str(option)
            if attr is None:
                out = translation.async_translate_state(hass, text, domain, platform, key, str(device_class) or None)
            else:
                out = translation.async_translate_state_attr(hass, text, domain, platform, key, str(device_class) or None, attr)
            if out != text:
                return out
            return MODES.get(text.lower(), humanize(text) if text.islower() else text)

        view["ok"] = True
        # Un mot de passe ne quitte pas le serveur : ni en texte, ni en état brut.
        view["state"] = "" if is_password(domain, state) else state.state
        view["text"] = self.state_text(domain, state, tr)
        view["controls"] = controls_of(domain, state, tr).items
        if domain == "climate" and state.attributes.get("current_temperature") is not None:
            view["now"] = state.attributes["current_temperature"]
        view["info"] = self.info(domain, state, platform, key)
        return view

    def state_text(self, domain, state, tr):
        value, a = state.state, state.attributes
        if value == "unknown":
            return "Pas encore utilisé" if domain in ("button", "scene", "event", "notify") else "Inconnu"
        if domain == "sensor":
            if a.get("device_class") == "timestamp":
                return when(value)
            from homeassistant.components.sensor import async_rounded_state

            unit = a.get("unit_of_measurement")
            shown = async_rounded_state(self.hass, state.entity_id, state)
            try:
                float(shown)
                shown = shown.replace(".", ",")
            except ValueError:
                return tr(None, value)
            return f"{shown} {unit}" if unit else shown
        if domain == "number":
            unit = a.get("unit_of_measurement")
            return f"{number(value)} {unit}" if unit else number(value)
        if domain in ("button", "scene", "event", "datetime", "notify"):
            return when(value)
        if domain == "date":
            return "/".join(reversed(value.split("-")))
        if domain in ("text", "time", "todo"):
            return "••••" if is_password(domain, state) else value
        if domain == "update":
            if value == "on":
                return f"Version {a.get('latest_version')} disponible"
            return f"À jour ({a.get('installed_version')})"
        if domain == "media_player" and a.get("media_title") and value in ("playing", "paused"):
            return " – ".join(x for x in (a.get("media_artist"), a["media_title"]) if x) + (" (en pause)" if value == "paused" else "")
        if domain in ("cover", "valve") and a.get("current_position") not in (None, 0, 100):
            return f"Ouvert à {number(a['current_position'])} %"
        if domain == "weather" and a.get("temperature") is not None:
            return f"{tr(None, value)}, {number(a['temperature'], 1)} °C"
        return tr(None, value)

    def info(self, domain, state, platform, key):
        from homeassistant.helpers import translation

        names = translation.async_get_cached_translations(self.hass, self.hass.config.language, "entity", platform) if platform else {}
        generic = translation.async_get_cached_translations(self.hass, self.hass.config.language, "entity_component", domain)
        out = []
        for k, v in state.attributes.items():
            if k in SKIP_ATTRS or k.endswith("_unit") or SECRET.search(k) or v is None or isinstance(v, (dict, bytes)):
                continue
            label = (names.get(f"component.{platform}.entity.{domain}.{key}.state_attributes.{k}.name") or ATTR_NAMES.get(k)
                     or generic.get(f"component.{domain}.entity_component._.state_attributes.{k}.name") or humanize(k))
            if isinstance(v, bool):
                text = "Oui" if v else "Non"
            elif isinstance(v, (int, float)):
                text = number(v) + (" °C" if k.endswith("temperature") else "")
            elif isinstance(v, (datetime, date, time)):
                text = when(v) if isinstance(v, datetime) else str(v)
            elif isinstance(v, (list, tuple, set)):
                if not v or len(v) > 12 or any(isinstance(x, (dict, list)) for x in v):
                    continue
                text = ", ".join(str(x) for x in v)
            else:
                text = str(v)
                text = translation.async_translate_state_attr(self.hass, text, domain, platform, key, None, k)
            if text and len(text) <= 200:
                out.append({"label": label, "text": text})
            if len(out) == 16:
                break
        return out

    # --- Intégrations ajoutées et trouvées ------------------------------------------------------

    async def status(self):
        from homeassistant.helpers import translation

        hass = self.hass
        entries = []
        reauth = {}
        found = []
        for f in hass.config_entries.flow.async_progress():
            ctx = f["context"]
            if ctx.get("source") == "reauth":
                reauth[ctx.get("entry_id")] = f["flow_id"]
            elif ctx.get("source") not in ("user", "reconfigure", "import", "ignore"):
                found.append({"key": "flow|" + f["flow_id"], "domain": f["handler"], "name": str((ctx.get("title_placeholders") or {}).get("name") or ""), "host": ""})
        for key, f in self.found.items():
            known = " ".join(str(e.data) for e in hass.config_entries.async_entries(f["domain"]))
            if not (f["host"] and f["host"] in known):
                found.append({"key": key, "domain": f["domain"], "name": f["name"], "host": f["host"]})
        shown = hass.config_entries.async_entries(include_ignore=False)
        wanted = {f["domain"] for f in found} | {e.domain for e in shown}
        titles = await translation.async_get_translations(hass, hass.config.language, "title", wanted)
        subs = await translation.async_get_translations(hass, hass.config.language, "config_subentries", {e.domain for e in shown})
        for f in found:
            f["integration"] = titles.get(f"component.{f['domain']}.title") or await self.name_of(f["domain"])
            f["name"] = f["name"] or f["integration"]
        for e in shown:
            kinds = []
            try:
                kinds = [{"v": t, "l": subs.get(f"component.{e.domain}.config_subentries.{t}.initiate_flow.user") or humanize(t)} for t in e.supported_subentry_types]
            except Exception:
                LOG.exception("options de %s", e.domain)
            problem = ""
            if e.state.value in ("setup_error", "setup_retry", "migration_error", "failed_unload"):
                problem = plain(e.reason) or ("Injoignable, nouvel essai en cours" if e.state.value == "setup_retry" else "N'a pas démarré")
            entries.append({
                "id": e.entry_id, "domain": e.domain, "title": e.title, "integration": titles.get(f"component.{e.domain}.title") or await self.name_of(e.domain),
                "state": e.state.value, "problem": problem, "disabled": bool(e.disabled_by), "options": bool(e.supports_options),
                "reconfigure": bool(e.supports_reconfigure), "adds": kinds, "reauth": reauth.get(e.entry_id),
            })
        return {"entries": entries, "found": found}

    async def name_of(self, domain):
        from homeassistant import loader

        try:
            return (await loader.async_get_integration(self.hass, domain)).name
        except Exception:
            return humanize(domain)

    async def cmd_catalog(self, _m):
        """Les intégrations qui s'ajoutent par un formulaire."""
        from homeassistant.generated.application_credentials import APPLICATION_CREDENTIALS
        from homeassistant.helpers import translation
        import homeassistant

        def read():
            path = os.path.join(os.path.dirname(homeassistant.__file__), "generated", "integrations.json")
            with open(path, encoding="utf-8") as f:
                return json.load(f)

        data = await self.hass.async_add_executor_job(read)
        out = []

        def add(domain, it, brand):
            target = it.get("supported_by") or domain
            if it.get("integration_type") == "virtual" and not it.get("supported_by"):
                return
            if not it.get("supported_by") and (not it.get("config_flow") or it.get("integration_type") in ("helper", "entity", "system", "hardware")):
                return
            iot = str(it.get("iot_class") or "")
            links = it.get("connectivity") or []
            out.append({
                "domain": target, "name": it.get("name") or domain, "brand": brand if brand != it.get("name") else "",
                "local": iot.startswith("local") if iot else None, "browser": target in APPLICATION_CREDENTIALS, "native": NATIVE.get(target),
                "radio": next((r for r in links if r in ("bluetooth", "zigbee", "zwave", "usb", "thread")), None) if "network" not in links else None,
            })

        translated = set(data.get("translated_name") or [])
        for domain, it in data["integration"].items():
            if "integrations" in it:
                for sub, sit in it["integrations"].items():
                    add(sub, sit, it.get("name") or "")
            else:
                add(domain, it, "")
        need = {o["domain"] for o in out if o["name"] in translated or o["name"] == o["domain"]}
        if need:
            titles = await translation.async_get_translations(self.hass, self.hass.config.language, "title", need)
            for o in out:
                if o["domain"] in need:
                    o["name"] = titles.get(f"component.{o['domain']}.title") or o["name"]
        out.sort(key=lambda o: o["name"].lower())
        return out

    # --- Formulaires ------------------------------------------------------------------------------

    def manager(self, kind):
        entries = self.hass.config_entries
        return {"config": entries.flow, "options": entries.options, "subentry": entries.subentries}[kind]

    async def cmd_flow_start(self, m):
        """Ouvre un formulaire : ajouter, réglages, reconfigurer, ajouter un élément, reconnecter."""
        entries = self.hass.config_entries
        kind = m["kind"]
        entry = entries.async_get_entry(m["entry"]) if m.get("entry") else None
        if m.get("entry") and entry is None:
            raise ValueError("cette intégration n'est plus là")
        if kind == "add":
            return await self.flow_view("config", m["domain"], await entries.flow.async_init(m["domain"], context={"source": "user"}))
        if kind == "found":
            key = m["key"]
            if key.startswith("flow|"):
                flow_id = key[5:]
                domain = next((f["handler"] for f in entries.flow.async_progress() if f["flow_id"] == flow_id), None)
                if domain is None:
                    raise ValueError("cet appareil n'est plus proposé")
                return await self.flow_view("config", domain, await entries.flow.async_configure(flow_id, None))
            f = self.found.get(key)
            if f is None:
                raise ValueError("cet appareil n'est plus proposé")
            r = await entries.flow.async_init(f["domain"], context=dict(f["context"]), data=f["data"])
            if r["type"].value == "abort":
                self.found.pop(key, None)
                self.touch_status()
            return await self.flow_view("config", f["domain"], r)
        if kind == "reauth":
            flow_id = next((f["flow_id"] for f in entries.flow.async_progress() if f["context"].get("source") == "reauth" and f["context"].get("entry_id") == entry.entry_id), None)
            if flow_id is None:
                raise ValueError("cette intégration ne demande plus à être reconnectée")
            return await self.flow_view("config", entry.domain, await entries.flow.async_configure(flow_id, None))
        if kind == "reconfigure":
            r = await entries.flow.async_init(entry.domain, context={"source": "reconfigure", "entry_id": entry.entry_id})
            return await self.flow_view("config", entry.domain, r)
        if kind == "options":
            return await self.flow_view("options", entry.domain, await entries.options.async_init(entry.entry_id, context={"source": "user"}))
        if kind == "subentry":
            r = await entries.subentries.async_init((entry.entry_id, m["type"]), context={"source": "user"})
            return await self.flow_view("subentry", entry.domain, r, m["type"])
        raise ValueError("formulaire inconnu")

    async def cmd_flow_next(self, m):
        from homeassistant.data_entry_flow import InvalidData, UnknownFlow

        flow_id = m["flow"]
        if flow_id not in self.flows:
            raise ValueError("ce formulaire a expiré, recommence")
        kind, domain, sub, fields, last = self.flows[flow_id]
        task = last.get("progress_task")
        if task is not None and not task.done():
            await asyncio.wait([task], timeout=25)
            if not task.done():
                return await self.flow_view(kind, domain, last, sub)
        given = m.get("input")
        if given is not None and last["type"].value != "menu":
            said = self.said.get(flow_id) or heard()
            entry = self.entry_behind(flow_id, kind)
            seen = heard(**{k: said[k] for k in ("moved", "away", "places")}, typed=list(said["typed"]), now={**entry.data, **entry.options} if entry else {})
            given = self.answers(fields, given, seen)
            seen["steps"] = {**said["steps"], last.get("step_id"): {"kept": seen["kept"], "given": seen["given"], "asked": self.asked(fields)}}
            strays = self.strays(flow_id, kind, entry, seen, last.get("step_id"))
            if strays or seen["errors"]:
                view = await self.flow_view(kind, domain, {**last, "errors": {**seen["errors"], **strays}}, sub)
                return {**view, "refused": bool(strays)}
            self.said[flow_id] = seen
        try:
            result = await self.manager(kind).async_configure(flow_id, given)
        except InvalidData as e:
            result = dict(last)
            result["errors"] = {str(k): v if isinstance(v, str) else ", ".join(map(str, v)) for k, v in (e.schema_errors or {"base": str(e)}).items()}
        except UnknownFlow:
            self.over(flow_id)
            raise ValueError("ce formulaire a expiré, recommence") from None
        return await self.flow_view(kind, domain, result, sub)

    def over(self, flow_id):
        self.said.pop(flow_id, None)
        return self.flows.pop(flow_id, None)

    def entry_behind(self, flow_id, kind):
        """L'intégration déjà ajoutée que ce formulaire modifie."""
        flow = next((f for f in self.manager(kind).async_progress() if f["flow_id"] == flow_id), None)
        who = flow and (flow["context"].get("entry_id") if kind == "config" else flow["handler"])
        return self.hass.config_entries.async_get_entry(who[0] if isinstance(who, tuple) else who) if who else None

    def asked(self, fields):
        """Les champs où l'on peut taper une réponse, sections comprises."""
        return set().union(*(self.asked(f["fields"]) if f["kind"] == "section" else {f["key"]} for f in fields if f["kind"] not in ("constant", "qr", "unsupported")))

    def strays(self, flow_id, kind, entry, seen, step):
        """Un secret enregistré ne vaut que là où il servait : sinon, changer l'adresse suffirait à
        l'envoyer ailleurs, sans jamais l'avoir connu. Ceux qui partiraient ainsi, et quoi en dire."""
        steps, here = seen["steps"], seen["steps"][step]["asked"]
        unknown = lambda v: str(v) not in seen["typed"]  # noqa: E731
        # Un autre formulaire a pu changer l'adresse pendant que celui-ci restait ouvert.
        shifted = entry is not None and places(entry) != seen["places"]
        left = {k for name, s in steps.items() if shifted or seen["moved" if name == step else "away"]
                for k, v in s["kept"] if unknown(v) and self.stored(flow_id, kind, v)}
        # L'intégration complète souvent les réponses par ce qu'elle a enregistré : un champ laissé vide,
        # ou un secret que le formulaire ne montre pas, partirait donc aussi.
        if entry is not None and seen["away"]:
            given = set().union(*(s["given"] for s in steps.values()))
            for d in (entry.data, entry.options, *(s.data for s in entry.subentries.values())):
                left |= {next((k for k in path if k in here), path[-1]) for path, v in secrets(d) if unknown(v) and not given & set(path)}
        errors = {k: RETYPE for k in left & here}
        if left - here:
            errors["base"] = RESTART if left - here <= set().union(*(s["asked"] for s in steps.values())) else REMAKE
        return errors

    def stored(self, flow_id, kind, secret):
        """Ce secret vient-il d'une intégration déjà ajoutée, et non d'une valeur proposée d'office ?"""
        if kind != "config" or self.source_of(flow_id) in ("reconfigure", "reauth"):
            return True
        entries = self.hass.config_entries.async_entries()
        return any(holds(d, secret) for e in entries for d in (e.data, e.options, *(s.data for s in e.subentries.values())))

    async def cmd_flow_abort(self, m):
        kind, _, _, _, _ = self.flows.pop(m["flow"], None) or ("config", None, None, None, {})
        # Un appareil trouvé ou une reconnexion restent proposés : seul un formulaire ouvert ici se ferme.
        # Rouverts, ils reprennent où ils en étaient : ce qu'ils ont appris (`said`) reste donc aussi.
        try:
            if kind != "config" or self.source_of(m["flow"]) in ("user", "reconfigure", None):
                self.over(m["flow"])
                self.manager(kind).async_abort(m["flow"])
        except Exception:
            pass
        return True

    def source_of(self, flow_id):
        return next((f["context"].get("source") for f in self.hass.config_entries.flow.async_progress() if f["flow_id"] == flow_id), None)

    async def flow_view(self, kind, domain, r, sub=None):
        from homeassistant.helpers import translation

        hass, lang = self.hass, self.hass.config.language
        category = {"config": "config", "options": "options", "subentry": "config_subentries"}[kind]
        domain_tr = r.get("translation_domain") or domain
        texts = {}
        for cat in {category, "config", "selector", "title"}:
            texts.update(await translation.async_get_translations(hass, lang, cat, {domain, domain_tr}))
        base = f"component.{domain_tr}.{category}" + (f".{sub}" if sub else "")
        ph = dict(r.get("description_placeholders") or {})
        t = r["type"].value
        step = r.get("step_id")
        look = lambda *keys: next((texts[k] for k in keys if texts.get(k)), "")  # noqa: E731
        title = texts.get(f"component.{domain}.title") or await self.name_of(domain)
        view = {"flow": r["flow_id"], "domain": domain, "integration": title, "type": t, "title": "", "text": "", "fields": [], "options": [], "errors": {}}
        if t == "create_entry":
            self.over(r["flow_id"])
            made = r.get("result")
            view["type"] = "done"
            view["title"] = str(r.get("title") or title)
            view["entry"] = getattr(made, "entry_id", None)
            if kind == "config" and made is not None:
                for key in [k for k, f in self.found.items() if f["domain"] == domain and f["host"] and f["host"] in str(made.data)]:
                    self.found.pop(key, None)
            self.all_dirty = True
            self.touch_status()
            return view
        if t == "abort":
            self.over(r["flow_id"])
            reason = str(r.get("reason") or "")
            view["text"] = plain(look(f"{base}.abort.{reason}", f"component.{domain}.config.abort.{reason}"), ph) or humanize(reason)
            # « Reconnexion réussie », « Réglages changés » sont des abandons pour Home Assistant.
            view["type"] = "done" if reason.endswith("_successful") else "abort"
            if view["type"] == "done":
                view["title"] = title
            self.touch_status()
            return view
        fields = []
        view["title"] = plain(look(f"{base}.step.{step}.title"), ph) or title
        view["text"] = plain(look(f"{base}.step.{step}.description"), ph)
        if t == "form":
            import probatio
            from homeassistant import data_entry_flow
            from homeassistant.helpers import config_validation as cv

            schema = r.get("data_schema")
            raw = []
            if schema is not None:
                raw = probatio.to_field_list(schema, custom_serializer=cv.custom_serializer)
                data_entry_flow.add_visible_conditions_to_serialized_schema(schema, raw)
            fields = [self.field(f, texts, f"{base}.step.{step}", domain_tr, ph) for f in raw]
            view["fields"] = self.public(fields)
            view["last"] = r.get("last_step")
            for k, code in (r.get("errors") or {}).items():
                text = look(f"{base}.error.{code}", f"component.{domain}.config.error.{code}")
                view["errors"][str(k)] = plain(text, ph) or (str(code) if " " in str(code) else humanize(code))
        elif t == "menu":
            opts = r.get("menu_options") or []
            labels = opts if isinstance(opts, dict) else {}
            view["options"] = [{"v": o, "l": plain(labels.get(o) or look(f"{base}.step.{step}.menu_options.{o}"), ph) or humanize(o)} for o in opts]
        elif t == "progress":
            view["text"] = plain(look(f"{base}.progress.{r.get('progress_action')}"), ph) or view["text"] or "Un instant…"
        elif t == "external":
            view["url"] = r.get("url")
        self.flows[r["flow_id"]] = (kind, domain, sub, fields, r)
        if r["flow_id"] not in self.said:
            self.said[r["flow_id"]] = heard(places=places(self.entry_behind(r["flow_id"], kind)))
        return view

    def field(self, f, texts, base, domain, ph=None, section=None):
        """Champ d'un formulaire de Home Assistant, ramené à quelques types simples."""
        name = str(f.get("name"))
        where = f"{base}.sections.{section}" if section else base
        label = plain(texts.get(f"{where}.data.{name}") or texts.get(f"{where}.sections.{name}.name"), ph) or humanize(name)
        hint = plain(texts.get(f"{where}.data_description.{name}") or texts.get(f"{where}.sections.{name}.description"), ph)
        desc = f.get("description") or {}
        value = desc.get("suggested_value") if isinstance(desc, dict) else None
        if value is None and "default" in f:
            value = f["default"]
        out = {"key": name, "label": label, "help": hint, "required": bool(f.get("required")), "value": value, "kind": "text"}
        t = f.get("type")
        sel = f.get("selector") or {}
        st = next(iter(sel), None)
        cfg = (sel.get(st) or {}) if st else {}
        secret = bool(SECRET.search(name)) or cfg.get("type") == "password" or (name == "code" and value not in (None, ""))

        def choice(options, multi=False, custom=False):
            opts = []
            key = cfg.get("translation_key")
            for o in options:
                v, l = (o.get("value"), o.get("label")) if isinstance(o, dict) else (o[0], o[1]) if isinstance(o, (list, tuple)) and len(o) == 2 else (o, None)
                tr = key and texts.get(f"component.{domain}.selector.{key}.options.{v}")
                opts.append({"v": v, "l": plain(tr or l) or str(v)})
            out.update(kind="multi" if multi else "choice", options=opts, custom=custom)

        if t == "expandable":
            out.update(kind="section", fields=[self.field(s, texts, base, domain, ph, name) for s in f.get("schema") or []], open=bool(f.get("expanded")))
        elif t == "boolean" or st == "boolean":
            out.update(kind="bool", value=bool(value))
        elif t in ("integer", "float"):
            out.update(kind="number", whole=t == "integer", min=f.get("valueMin"), max=f.get("valueMax"), step=1 if t == "integer" else None)
        elif t == "select":
            choice(f.get("options") or [])
        elif t == "multi_select":
            opts = f.get("options") or {}
            choice(list(opts.items()) if isinstance(opts, dict) else opts, multi=True)
        elif t == "constant" or st == "constant":
            out.update(kind="constant", value=f.get("value", cfg.get("value")))
        elif t == "positive_time_period_dict" or st == "duration":
            out.update(kind="duration")
        elif st == "number":
            step = cfg.get("step")
            out.update(kind="number", min=cfg.get("min"), max=cfg.get("max"), step=step if isinstance(step, (int, float)) else None, unit=cfg.get("unit_of_measurement"),
                       slider=cfg.get("mode") == "slider")
        elif st == "text":
            out.update(kind="list" if cfg.get("multiple") else "text", long=bool(cfg.get("multiline")))
        elif st == "select":
            choice(cfg.get("options") or [], bool(cfg.get("multiple")), bool(cfg.get("custom_value")))
        elif st in ("date", "time", "datetime"):
            out.update(kind=st)
        elif st == "color_rgb":
            out.update(kind="rgb")
        elif st == "color_temp":
            out.update(kind="number", min=cfg.get("min"), max=cfg.get("max"), step=1, unit="K")
        elif st == "country":
            from homeassistant.generated.countries import COUNTRIES as CODES

            codes = cfg.get("countries") or sorted(CODES, key=lambda c: (c not in COUNTRIES, COUNTRIES.get(c, c)))
            choice([(c, COUNTRIES.get(c, c)) for c in codes])
        elif st == "language":
            choice(cfg.get("languages") or ["fr", "en", "de", "es", "it", "nl", "pt"], custom=True)
        elif st in ("entity", "device", "config_entry"):
            choice(self.targets(st, cfg), bool(cfg.get("multiple")))
        elif st == "location":
            out.update(kind="location")
        elif st == "qr_code":
            out.update(kind="qr", value=cfg.get("data"), required=False)
        elif st in ("file", "media", "backup_location", "addon", "assist_pipeline", "conversation_agent"):
            out.update(kind="unsupported")
        elif st in ("object", "action", "condition", "trigger", "target", "choose", "numeric_threshold"):
            out.update(kind="json")
        elif st:
            out.update(kind="text", long=st == "template")
        if isinstance(out.get("value"), (timedelta, datetime, date, time)):
            out["value"] = str(out["value"])
        self.veil(out, secret)
        return {k: v for k, v in out.items() if v is not None}

    def veil(self, f, secret):
        """Remplace par des points les secrets déjà enregistrés, quel que soit le type du champ. La
        vraie valeur reste ici, dans `was`."""
        kind, value = f["kind"], f.get("value")
        if kind in ("section", "bool", "qr", "unsupported"):
            return
        if kind == "text" and isinstance(value, (dict, list, tuple)):
            kind = f["kind"] = "json"
        if kind in ("choice", "multi"):
            # Les choix proposés ne sont pas des secrets ; une autre valeur, tapée à la main, peut l'être.
            known = {str(o["v"]) for o in f["options"]}
            secret = secret and any(str(v) not in known for v in (value if isinstance(value, (list, tuple)) else [value]))
        elif secret and kind == "number":
            # Un code à chiffres se tape comme un mot de passe ; `as` dit comment le convertir au retour.
            f.update({"kind": "text", "as": "number", "min": None, "max": None, "step": None, "unit": None, "slider": None})
        if secret and kind in ("text", "number", "list"):
            f["secret"] = True
        if value is None:
            return
        # Un objet garde sa forme, sauf si le champ entier est un secret, où seuls ses contenus sont cachés.
        shown = hide(value, secret) if kind == "json" or not secret else MASK if value not in ("", [], ()) else value
        if shown != value:
            f["was"] = value
        f["value"] = json.dumps(shown, ensure_ascii=False, default=str) if kind == "json" else shown

    def public(self, fields):
        """Champs tels qu'envoyés au client : sans les secrets déjà enregistrés."""
        return [{k: self.public(v) if k == "fields" else v for k, v in f.items() if k not in ("was", "as")} for f in fields]

    def targets(self, kind, cfg):
        """Entités, appareils ou intégrations à choisir dans un formulaire."""
        filters = cfg.get("filter") or []
        filters = filters if isinstance(filters, list) else [filters]
        filters = filters or [{k: cfg[k] for k in ("domain", "integration", "device_class") if cfg.get(k)}]
        as_list = lambda v: v if isinstance(v, list) else [v]  # noqa: E731
        if kind == "config_entry":
            return [(e.entry_id, e.title) for e in self.hass.config_entries.async_entries() if not cfg.get("integration") or e.domain == cfg["integration"]]
        out = []
        for d in self.sent.values():
            if kind == "device":
                if any(not f.get("integration") or f["integration"] == d["domain"] for f in filters):
                    out.append((d["id"], d["name"]))
                continue
            for e in d["entities"]:
                if e["disabled"]:
                    continue
                if any((not f.get("domain") or e["kind"] in as_list(f["domain"])) and (not f.get("integration") or f["integration"] == d["domain"])
                       and (not f.get("device_class") or e["class"] in as_list(f["device_class"])) for f in filters):
                    out.append((e["id"], d["name"] if e["whole"] else f"{d['name']} : {e['name']}"))
        return sorted(out, key=lambda o: o[1].lower())

    def answers(self, fields, given, seen):
        """Réponses du client, converties comme l'intégration les attend ; les champs vides sont omis.
        `seen` (voir `heard`) relève les destinations changées, et les secrets tapés ou non."""
        out = {}
        for f in fields:
            k, kind = f["key"], f["kind"]
            if kind == "section":
                out[k] = self.answers(f["fields"], given.get(k) or {}, seen)
                continue
            if kind == "constant":
                if k in given or f["required"]:
                    out[k] = f.get("was", f.get("value"))
                    if "was" in f:
                        seen["kept"].append((k, f["was"]))
                continue
            if kind in ("qr", "unsupported"):
                continue
            v = given.get(k)
            if "was" in f and self.same(f, v):
                seen["kept"].append((k, f["was"]))
                out[k] = f["was"]
                continue
            if "was" in f and MASK in (v if isinstance(v, str) else json.dumps(v, ensure_ascii=False)):
                seen["errors"][k] = UNMASK
                continue
            v = self.convert(f, v)
            if not empty(v):
                seen["given"].add(k)
                if f.get("secret") or hide(v, bool(SECRET.search(k))) != v:
                    seen["typed"].append(str(v))
            elif "was" in f:
                seen["kept"].append((k, f["was"]))
            if not f.get("secret") and self.leads(f, v) and (empty(v) or seen["now"].get(k) != v):
                seen["moved"] = True
                seen["away"] |= bool(WHERE.search(k) or ADDRESS.search(f"{v}") or ADDRESS.search(f"{f.get('value')}"))
            if v is not None:
                out[k] = v
        return out

    def same(self, f, v):
        """La réponse est-elle ce que le champ montrait, points compris ?"""
        if f["kind"] == "json" and v is not None:
            try:
                return (json.loads(v) if isinstance(v, str) else v) == json.loads(f["value"])
            except ValueError:
                return False
        return v == f["value"]

    def leads(self, f, v):
        """Cette réponse change-t-elle l'endroit où partent les secrets, le compte, ou leur protection ?"""
        if f["key"] in HARMLESS:
            return False
        if "was" not in f:
            try:
                if self.convert(f, f.get("value")) == v:
                    return False
            except ValueError:
                pass
        other = f["kind"] in ("choice", "multi") and any(str(x) not in {str(o["v"]) for o in f["options"]} for x in (v if isinstance(v, list) else [v]))
        return f["kind"] in ("text", "list", "json") or other or bool(WHERE.search(f["key"]))

    def convert(self, f, v):
        """Une réponse dans le type attendu ; `None` : pas de réponse."""
        kind = f.get("as") or f["kind"]
        if v is None or (v == "" and (not f["required"] or kind != "text")):
            return None
        if kind == "number":
            try:
                v = float(str(v).replace(",", "."))
                v = int(v) if f.get("whole") or v.is_integer() else v
            except (ValueError, OverflowError):
                # Sans citer la réponse : ce peut être un code secret.
                raise ValueError(f"« {f['label']} » : il faut un nombre") from None
        elif kind == "bool":
            v = v is True
        elif kind == "choice":
            v = next((o["v"] for o in f["options"] if o["v"] == v or str(o["v"]) == str(v)), v)
        elif kind == "multi":
            chosen = {str(x) for x in v}
            v = [o["v"] for o in f["options"] if str(o["v"]) in chosen]
        elif kind == "list":
            v = [x for x in (str(x).strip() for x in (v if isinstance(v, (list, tuple)) else str(v).splitlines())) if x]
        elif kind == "json":
            try:
                v = json.loads(v) if isinstance(v, str) else v
            except ValueError:
                raise ValueError(f"« {f['label']} » : ce n'est pas du JSON valide") from None
        elif kind == "duration" and not isinstance(v, dict):
            total = int(float(v))
            v = {"hours": total // 3600, "minutes": total % 3600 // 60, "seconds": total % 60}
        return v

    # --- Commandes -----------------------------------------------------------------------------------

    async def cmd_set(self, m):
        entity_id = m["entity"]
        state = self.hass.states.get(entity_id)
        if state is None or state.state == "unavailable":
            raise ValueError("l'appareil ne répond pas")
        controls = controls_of(entity_id.split(".", 1)[0], state, lambda _a, o: str(o))
        domain, service, data = controls.run(m["key"], m.get("value"))
        await self.call(domain, service, {**data, "entity_id": entity_id})
        # Beaucoup d'intégrations relisent l'appareil un peu après : la tuile suit tout de suite.
        self.dirty.add(entity_id)
        self.schedule()
        return True

    async def call(self, domain, service, data, **more):
        """Appelle un service. Un appareil lent (mise à jour, volet) finit en arrière-plan : la commande est partie."""
        task = self.hass.async_create_task(self.hass.services.async_call(domain, service, data, blocking=True, **more))
        done, _ = await asyncio.wait([task], timeout=10)
        if done:
            return task.result()
        task.add_done_callback(lambda t: t.cancelled() or (t.exception() and LOG.error("%s.%s : %s", domain, service, t.exception())))
        return None

    async def cmd_show(self, m):
        """Affiche ou retire une entité masquée par défaut par l'intégration."""
        from homeassistant.helpers import entity_registry as er

        reg = er.async_get(self.hass)
        e = reg.async_get(m["entity"])
        if e is None:
            raise ValueError("cet élément n'existe plus")
        reg.async_update_entity(e.entity_id, disabled_by=None if m["on"] else er.RegistryEntryDisabler.USER)
        if e.config_entry_id:
            await self.hass.config_entries.async_reload(e.config_entry_id)
        self.all_dirty = True
        self.schedule()
        return True

    async def cmd_refresh(self, m):
        from homeassistant.helpers.entity_component import async_update_entity

        for e in (self.sent.get(m["device"]) or {}).get("entities", []):
            if not e["disabled"]:
                await async_update_entity(self.hass, e["id"])
        return True

    async def cmd_remove(self, m):
        await self.hass.config_entries.async_remove(m["entry"])
        self.all_dirty = True
        self.touch_status()
        return True

    async def cmd_reload(self, m):
        return await self.hass.config_entries.async_reload(m["entry"])

    async def cmd_actions(self, m):
        return [{**a, "fields": self.public(a["fields"])} for a in await self.actions(m)]

    async def actions(self, m):
        """Actions propres à l'intégration (ses « services »), avec leur formulaire."""
        from homeassistant.helpers import translation
        from homeassistant import loader
        from homeassistant.util.yaml import load_yaml_dict

        entry = self.hass.config_entries.async_get_entry(m["entry"])
        if entry is None:
            return []
        domain = entry.domain
        # Le fichier de cette seule intégration : l'outil de Home Assistant lit ceux de toutes, dont
        # certaines réclament des bibliothèques absentes.
        path = (await loader.async_get_integration(self.hass, domain)).file_path / "services.yaml"
        described = await self.hass.async_add_executor_job(load_yaml_dict, str(path)) if path.is_file() else {}
        described = {k: v or {} for k, v in described.items() if self.hass.services.has_service(domain, k)}
        texts = {}
        for cat in ("services", "selector"):
            texts.update(await translation.async_get_translations(self.hass, self.hass.config.language, cat, {domain}))
        out = []
        for service, d in described.items():
            base = f"component.{domain}.services.{service}"
            fields = []
            for name, f in (d.get("fields") or {}).items():
                for key, sub in (f.get("fields") or {}).items() if "fields" in f else [(name, f)]:
                    spec = {"name": key, "required": bool(sub.get("required")), "selector": sub.get("selector") or {"text": {}}}
                    if "default" in sub:
                        spec["default"] = sub["default"]
                    tr = {**texts, f"{base}.data.{key}": texts.get(f"{base}.fields.{key}.name") or sub.get("name"),
                          f"{base}.data_description.{key}": texts.get(f"{base}.fields.{key}.description") or sub.get("description")}
                    fields.append(self.field(spec, tr, base, domain))
            out.append({"service": service, "name": plain(texts.get(f"{base}.name") or d.get("name")) or humanize(service),
                        "help": plain(texts.get(f"{base}.description") or d.get("description")), "target": bool(d.get("target")), "fields": fields})
        return out

    async def cmd_run(self, m):
        from homeassistant.core import SupportsResponse

        entry = self.hass.config_entries.async_get_entry(m["entry"])
        if entry is None:
            raise ValueError("cette intégration n'est plus là")
        action = next((a for a in await self.actions(m) if a["service"] == m["service"]), None)
        if action is None:
            raise ValueError("cette action n'existe plus")
        seen = heard()
        data = self.answers(action["fields"], m.get("data") or {}, seen)
        if seen["errors"]:
            raise ValueError(next(iter(seen["errors"].values())))
        target = None
        if action["target"]:
            device = self.sent.get(m.get("device"))
            if device is None:
                raise ValueError("appareil inconnu")
            target = {"device_id": [device["id"]]} if not device["id"].startswith("entry-") else {"entity_id": [e["id"] for e in device["entities"] if not e["disabled"]]}
        wants = self.hass.services.supports_response(entry.domain, m["service"]) is not SupportsResponse.NONE
        answer = await self.call(entry.domain, m["service"], data, target=target, return_response=wants)
        return json.dumps(answer, ensure_ascii=False, indent=2, default=str)[:20000] if answer else None

    async def cmd_status(self, _m):
        return await self.status()

    # --- Essai d'une nouvelle version -------------------------------------------------------------

    async def cmd_trial(self, m):
        """Essai à vide, avant de confier quoi que ce soit à cette version. Avec une intégration : `None`
        si elle se charge, sinon pourquoi. Sans : une erreur si cette version ne convient pas."""
        return await (self.try_domain(m["domain"]) if m.get("domain") else self.try_core())

    async def try_core(self):
        from homeassistant.helpers.storage import Store

        # Un secret enregistré doit partir au serveur, et ne laisser aucune trace ici.
        key, witness = "homesmart.trial", "temoin-de-l-essai"
        store = Store(self.hass, 1, key)
        await store.async_save({"password": witness})
        if witness not in (STORE.get(key) or "") or (await Store(self.hass, 1, key).async_load() or {}).get("password") != witness:
            raise ValueError("elle n'enregistre plus ses données comme HomeSmart l'attend : elles ne seraient pas chiffrées")

        def written():
            for root, _dirs, files in os.walk(self.init["conf"]):
                for name in files:
                    with open(os.path.join(root, name), "rb") as f:
                        if witness.encode() in f.read():
                            return True
            return False

        if await self.hass.async_add_executor_job(written):
            raise ValueError("elle écrit des mots de passe en clair sur le disque")
        await store.async_remove()
        if key in STORE:
            raise ValueError("elle n'efface plus ses données comme HomeSmart l'attend")
        # Sa page web ne doit écouter nulle part (si un autre programme occupait déjà le port, on n'en sait rien).
        await self.hass.async_block_till_done()
        if not self.web_before and await self.web_open():
            raise ValueError("elle ouvre sa page web sur le réseau")
        if len(await self.cmd_catalog({})) < 100:
            raise ValueError("son catalogue d'intégrations est illisible")

    async def web_open(self):
        """Quelqu'un répond-il sur le port de la page web de Home Assistant ?"""
        try:
            _reader, writer = await asyncio.wait_for(asyncio.open_connection("127.0.0.1", 8123), 2)
        except (OSError, asyncio.TimeoutError):
            return False
        writer.close()
        return True

    async def try_domain(self, domain):
        from homeassistant import loader
        from homeassistant.requirements import RequirementsNotFound, async_get_integration_with_requirements

        try:
            it = await async_get_integration_with_requirements(self.hass, domain)
            await it.async_get_component()
            await it.async_get_platforms(it.platforms_exists([*KINDS, "config_flow"]))
        except loader.IntegrationNotFound as e:
            return "Home Assistant ne la propose plus" if e.domain == domain else f"il lui manque « {e.domain} »"
        except RequirementsNotFound as e:
            return await self.error_text(e)
        except Exception as e:
            LOG.exception("essai de %s", domain)
            return plain(f"elle ne se charge pas ({type(e).__name__} : {e})")[:300]
        return None

    # --- Messages du serveur ---------------------------------------------------------------------------

    async def handle(self, m):
        from homeassistant.exceptions import HomeAssistantError

        try:
            handler = getattr(self, "cmd_" + str(m.get("cmd")), None)
            if handler is None:
                raise ValueError("commande inconnue")
            send({"id": m["id"], "ok": await handler(m)})
        except asyncio.CancelledError:
            raise
        except Exception as e:
            if isinstance(e, HomeAssistantError):
                text = await self.error_text(e)
            elif isinstance(e, NotImplementedError):
                text = "l'appareil annonce cette commande, mais son intégration ne sait pas la faire"
            elif isinstance(e, ValueError):
                text = str(e) or type(e).__name__
            else:
                LOG.exception("commande %s", m.get("cmd"))
                text = f"{type(e).__name__} : {e}" if str(e) else type(e).__name__
            send({"id": m["id"], "error": plain(text)[:600] or "échec"})

    async def error_text(self, e):
        """Erreur d'une intégration, dans la langue de l'utilisateur si elle est traduite."""
        from homeassistant.helpers import translation
        from homeassistant.requirements import RequirementsNotFound

        if isinstance(e, RequirementsNotFound):
            return (f"une bibliothèque de cette intégration ne s'installe pas sur ce système ({', '.join(e.requirements)}) : "
                    "elle n'existe pas pour lui toute prête, ou Internet ne répond pas")
        if e.translation_key and e.translation_domain:
            texts = await translation.async_get_translations(self.hass, self.hass.config.language, "exceptions", {e.translation_domain})
            text = texts.get(f"component.{e.translation_domain}.exceptions.{e.translation_key}.message")
            if text:
                return plain(text, e.translation_placeholders)
        return str(e) or type(e).__name__


async def main():
    loop = asyncio.get_running_loop()
    queue = asyncio.Queue()

    def reader():
        for line in IN:
            loop.call_soon_threadsafe(queue.put_nowait, line)
        loop.call_soon_threadsafe(queue.put_nowait, None)

    threading.Thread(target=reader, daemon=True).start()
    first = await queue.get()
    if first is None:
        return
    init = json.loads(first)
    STORE.update(init.pop("store", None) or {})
    host = Host(init)
    await host.start()
    tasks = set()
    while True:
        line = await queue.get()
        if line is None:
            break
        try:
            message = json.loads(line)
        except ValueError:
            continue
        if message.get("cmd") == "stop":
            break
        task = loop.create_task(host.handle(message))
        tasks.add(task)
        task.add_done_callback(tasks.discard)
    await host.hass.async_stop(force=True)


if __name__ == "__main__":
    logging.basicConfig(level=logging.WARNING, stream=sys.stderr, format="%(levelname)s %(name)s: %(message)s")
    try:
        asyncio.run(main())
    except KeyboardInterrupt:
        pass
    except Exception as err:
        LOG.exception("arrêt de l'hôte")
        send({"event": "failed", "error": f"{type(err).__name__} : {err}"})
        sys.stderr.flush()
        os._exit(1)
    # Des bibliothèques laissent des fils d'exécution derrière elles : rien ne doit retenir l'arrêt.
    os._exit(0)
