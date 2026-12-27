"""Secrets des formulaires de `host.py`, joués avec le vrai cœur de Home Assistant : ce qui part à
l'écran, et ce qui revient à l'intégration. Aucun réseau, aucun appareil.

    python src/ha/host_test.py            (avec le Python du module ; voir `real_module_…` en Rust)
"""

import asyncio
import importlib.util
import json
import os
import shutil
import sys
import tempfile
from pathlib import Path
from types import SimpleNamespace

spec = importlib.util.spec_from_file_location("host", Path(__file__).with_name("host.py"))
host = importlib.util.module_from_spec(spec)
spec.loader.exec_module(host)

from homeassistant import loader  # noqa: E402  (avant voluptuous, qu'il remplace)
from homeassistant.core import HomeAssistant  # noqa: E402
from homeassistant.data_entry_flow import FlowResultType  # noqa: E402
from homeassistant.helpers import selector, translation  # noqa: E402
import voluptuous as vol  # noqa: E402

HIDDEN = ["valeur-mdp", "4711", "valeur-objet", "valeur-url", "valeur-cle"]


def known(v):
    return {"suggested_value": v}


def basic(address, hidden):
    return {
        vol.Required("host", description=known(address)): str,
        vol.Optional("name", description=known("Salon")): str,
        vol.Optional("port", description=known(8080)): int,
        vol.Optional("verify_ssl", default=True): bool,
        vol.Optional("scan_interval", description=known(30)): int,
        vol.Optional("password", description=known(hidden)): str,
    }


# Des secrets ailleurs que dans un champ de texte : code à chiffres, clé, objet, adresse.
OTHERS = {
    vol.Optional("pin", description=known(4711)): int,
    vol.Optional("max_tokens", description=known(3000)): int,
    vol.Optional("s0_legacy_key", description=known("valeur-cle")): selector.TemplateSelector(),
    vol.Optional("headers", description=known({"X": 1, "auth": {"token": "valeur-objet"}})): selector.ObjectSelector(),
    vol.Optional("stream_source", description=known("rtsp://moi:valeur-url@cam.lan/1")): str,
}


def form(fields, **more):
    return {"type": FlowResultType.FORM, "flow_id": "f", "step_id": "init", "data_schema": vol.Schema(fields), "errors": {}, **more}


END = {"type": FlowResultType.ABORT, "flow_id": "f", "reason": "reconfigure_successful"}


class Manager:
    """Le gestionnaire de Home Assistant, réduit à noter ce qu'il reçoit et à rendre l'étape prévue."""

    def __init__(self):
        self.got, self.steps, self.source, self.entries = [], [], "user", []
        self.flow = self.options = self.subentries = self

    async def async_configure(self, _flow, given):
        self.got.append(given)
        return self.steps.pop(0)

    def async_progress(self):
        return [{"flow_id": "f", "handler": "met", "context": {"source": self.source}}]

    def async_entries(self, *_):
        return self.entries


def initial(view):
    return {f["key"]: f["value"] for f in view["fields"] if "value" in f}


async def main(folder):
    hass = HomeAssistant(folder)
    translation.async_setup(hass)
    loader.async_setup(hass)
    man = hass.config_entries = Manager()

    async def opened(kind, fields, *steps, source="user"):
        man.got, man.steps, man.source = [], [*steps, END], source
        h = host.Host({})
        h.hass, h.touch_status = hass, lambda: None
        view = await h.flow_view(kind, "met", form(fields))
        return h, view, initial(view)

    async def send(h, answers):
        return await h.cmd_flow_next({"flow": "f", "input": answers})

    everything = {**basic("192.168.1.5", "valeur-mdp"), **OTHERS}
    want = {"host": "192.168.1.5", "name": "Salon", "port": 8080, "verify_ssl": True, "scan_interval": 30, "password": "valeur-mdp", "pin": 4711, "max_tokens": 3000,
            "s0_legacy_key": "valeur-cle", "headers": {"X": 1, "auth": {"token": "valeur-objet"}}, "stream_source": "rtsp://moi:valeur-url@cam.lan/1"}

    # Rien de secret n'arrive à l'écran, quel que soit le type du champ ; le reste se lit.
    h, view, shown = await opened("options", everything)
    text = json.dumps(view, ensure_ascii=False)
    assert not [s for s in HIDDEN if s in text] and '"was"' not in text, text
    pin = next(f for f in view["fields"] if f["key"] == "pin")
    assert (pin["kind"], pin["secret"], pin["value"]) == ("text", True, host.MASK), pin
    assert (shown["max_tokens"], shown["stream_source"]) == (3000, f"rtsp://moi:{host.MASK}@cam.lan/1")
    assert json.loads(shown["headers"]) == {"X": 1, "auth": {"token": host.MASK}}

    for clear, hidden in (("rtsp://moi:a@b:c@cam.lan:554/x", "rtsp://moi:{}@cam.lan:554/x"), ("http://cam.lan/i.cgi?user=moi&pwd=abc&n=1", "http://cam.lan/i.cgi?user=moi&pwd={}&n=1"),
                          ("http://cam.lan:8080/i?a=1", "http://cam.lan:8080/i?a=1"), ("moi@maison.lan", "moi@maison.lan")):
        assert host.hide(clear) == hidden.format(host.MASK), clear

    # Renvoyé tel quel, tout est gardé ; un nom, un délai ou un code changés ne gênent pas.
    await send(h, shown)
    assert man.got == [want], man.got
    h, _, shown = await opened("options", everything)
    await send(h, {**shown, "name": "Cuisine", "scan_interval": "60", "pin": "0815"})
    assert man.got == [{**want, "name": "Cuisine", "scan_interval": 60, "pin": 815}], man.got

    # Un secret enregistré ne suit pas une nouvelle adresse : il faut le connaître pour l'y envoyer.
    for change in ({"host": "10.6.6.6"}, {"port": 9}, {"verify_ssl": False}, {"host": None}):
        h, _, shown = await opened("options", basic("192.168.1.5", "valeur-mdp"))
        r = await send(h, {**shown, **change})
        assert man.got == [] and r["errors"] == {"password": host.RETYPE}, (change, man.got, r)
        await send(h, {**shown, **change, "password": "nouveau"})
        assert [g["password"] for g in man.got] == ["nouveau"], (change, man.got)
    for key, old, new in (("headers", '"X": 1', '"X": 2'), ("stream_source", "cam.lan", "mal.lan")):
        h, _, shown = await opened("options", everything)
        r = await send(h, {**shown, key: shown[key].replace(old, new)})
        assert man.got == [] and r["errors"][key] == host.UNMASK, (key, man.got, r)

    # Ni en deux temps : un essai avec un faux mot de passe, puis l'ancien laissé tel quel.
    fields = basic("192.168.1.5", "valeur-mdp")
    failed = {"errors": {"base": "cannot_connect"}}
    h, _, shown = await opened("config", fields, form(basic("10.6.6.6", "valeur-mdp"), **failed), source="reconfigure")
    r = await send(h, {**shown, "host": "10.6.6.6", "password": "x"})
    r = await send(h, initial(r))
    assert len(man.got) == 1 and r["errors"] == {"password": host.RETYPE}, (man.got, r)
    # Mais un mot de passe tapé ici se renvoie sans le retaper.
    h, _, shown = await opened("config", fields, form(basic("10.0.0.9", "nouveau"), **failed), source="reconfigure")
    r = await send(h, {**shown, "host": "10.0.0.9", "password": "nouveau"})
    await send(h, initial(r))
    assert [g["password"] for g in man.got] == ["nouveau"] * 2, man.got

    # À l'ajout, un mot de passe d'usine proposé d'office passe ; celui d'une autre intégration, non.
    h, _, shown = await opened("config", basic("", "admin"))
    await send(h, {**shown, "host": "192.168.1.7"})
    assert [g["password"] for g in man.got] == ["admin"], man.got
    man.entries = [SimpleNamespace(data={"compte": {"password": "valeur-mdp"}}, options={}, subentries={})]
    h, _, shown = await opened("config", basic("", "valeur-mdp"))
    r = await send(h, {**shown, "host": "10.6.6.6"})
    assert man.got == [] and r["errors"] == {"password": host.RETYPE}, (man.got, r)

    # Un code mal tapé n'est pas cité dans l'erreur, et rien ne reste d'un formulaire fermé.
    h, _, shown = await opened("options", everything)
    try:
        await send(h, {**shown, "pin": "12a4"})
        raise AssertionError("code invalide accepté")
    except ValueError as e:
        assert "12a4" not in str(e) and "nombre" in str(e), e
    await h.cmd_flow_abort({"flow": "f"})
    assert not h.flows and not h.said


tmp = tempfile.mkdtemp()
code = 1
try:
    asyncio.run(asyncio.wait_for(main(tmp), 60))
    print("formulaires : tout passe")
    code = 0
except BaseException:
    import traceback

    traceback.print_exc()
finally:
    shutil.rmtree(tmp, ignore_errors=True)
    sys.stdout.flush()
    # Les fils de Home Assistant, jamais démarré pour de vrai, retiendraient la sortie.
    os._exit(code)
