"""L'essai à part d'une nouvelle version (`cmd_trial` de `host.py`), joué avec le vrai cœur de Home
Assistant : une version saine passe, une version où nos adaptations ne prennent plus est refusée.
Aucun réseau, aucun appareil.

    python src/ha/trial_test.py           (avec le Python du module ; voir `real_module_…` en Rust)
"""

import asyncio
import importlib.util
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path


def load():
    spec = importlib.util.spec_from_file_location("host", Path(__file__).with_name("host.py"))
    host = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(host)
    return host


def nothing_changed(host):
    """La nouvelle version range ses données autrement : notre remplacement ne sert plus à rien."""
    host.Host.patch = lambda self: None


def double(host):
    """Elle les confie au serveur, mais en garde une copie."""
    patch = host.Host.patch

    def both(self):
        from homeassistant.helpers import storage

        disk = storage._FileStoreIO
        patch(self)
        ours = storage._FileStoreIO
        write = ours.async_write

        async def twice(io, mode, data):
            await write(io, mode, data)
            await disk.async_write(io, mode, data)

        ours.async_write = twice
        ours._write = disk._write

    host.Host.patch = both


def web(host):
    """Elle ouvre sa page web malgré nous."""
    async def nothing(self):
        return None

    host.Host.patch_http = nothing


CASES = {
    "saine": (lambda _host: None, None),
    "stockage": (nothing_changed, "ne seraient pas chiffrées"),
    "copie": (double, "en clair sur le disque"),
    "page": (web, "ouvre sa page web"),
}


async def play(name, conf):
    host = load()
    change, expected = CASES[name]
    change(host)
    h = host.Host({"conf": conf, "lang": "fr", "tz": "UTC", "discovery": False, "trial": True})
    await h.start()
    if h.web_before and name == "page":
        return "port 8123 déjà pris : essai impossible"
    try:
        await h.cmd_trial({})
        got = None
    except ValueError as e:
        got = str(e)
    if (got is None) != (expected is None) or (expected and expected not in got):
        return f"attendu {expected!r}, reçu {got!r}"
    if name == "saine":
        gone = await h.cmd_trial({"domain": "jamais_vue"})
        if "ne la propose plus" not in (gone or ""):
            return f"intégration inconnue : {gone!r}"
        if (sound := await h.cmd_trial({"domain": "sun"})) is not None:
            return f"intégration saine refusée : {sound}"
    return None


if len(sys.argv) > 1:
    tmp, code = tempfile.mkdtemp(), 1
    try:
        problem = asyncio.run(asyncio.wait_for(play(sys.argv[1], tmp), 90))
        print(problem or "bien", file=sys.stderr)
        code = 1 if problem else 0
    except BaseException:
        import traceback

        traceback.print_exc()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
        sys.stderr.flush()
        os._exit(code)

# Chaque cas change le cœur pour tout son processus : un processus par cas. « page » d'abord et seul,
# puisqu'il ouvre le port que les autres regardent.
bad = 0
for group in (["page"], ["saine", "stockage", "copie"]):
    runs = [(n, subprocess.Popen([sys.executable, "-B", __file__, n], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, encoding="utf-8", errors="replace")) for n in group]
    for n, p in runs:
        err = p.communicate()[1]
        print(f"{n} : {err.strip().splitlines()[-1] if err.strip() else 'sans réponse'}")
        if p.returncode:
            bad += 1
            print(err)
sys.exit(1 if bad else 0)
