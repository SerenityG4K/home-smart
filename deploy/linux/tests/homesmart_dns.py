#!/usr/bin/env python3
"""homesmart-dns against a fake Cloudflare on this machine. Never contacts the real one.

  python3 deploy/linux/tests/homesmart_dns.py
"""
import http.server
import importlib.machinery
import importlib.util
import io
import json
import os
import shutil
import sys
import tempfile
import threading
import unittest
import urllib.parse
from contextlib import redirect_stderr, redirect_stdout

HERE = os.path.dirname(os.path.abspath(__file__))
TOKEN = "essai-jeton_0123456789"
ZONE, RECORD = "a" * 32, "b" * 32


def load_tool():
    sys.dont_write_bytecode = True
    loader = importlib.machinery.SourceFileLoader("homesmart_dns_tool", os.path.join(HERE, "..", "homesmart-dns"))
    module = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
    loader.exec_module(module)
    return module


class Cloudflare(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def answer(self, code, body, headers=()):
        raw = body if isinstance(body, bytes) else json.dumps(body).encode()
        self.send_response(code)
        for k, v in headers:
            self.send_header(k, v)
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def handle_any(self):
        s = self.server
        body = json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"null")
        s.seen.append((self.command, self.path, body))
        if s.mode == "redirect":
            return self.answer(302, b"", [("Location", "http://127.0.0.1:%d/stolen" % s.server_address[1])])
        if s.mode == "garbage":
            return self.answer(200, b"<html>")
        if s.mode == "list":
            return self.answer(200, [])
        if self.headers.get("Authorization") != "Bearer " + TOKEN:
            return self.answer(403, {"success": False, "errors": [{"code": 9109, "message": "Invalid access token"}]})
        url = urllib.parse.urlparse(self.path)
        if url.path == "/zones":
            name = urllib.parse.parse_qs(url.query)["name"][0]
            return self.answer(200, {"success": True, "result": [{"id": ZONE, "name": name}] if name == "example.com" else []})
        if self.command == "POST" and url.path == "/zones/%s/dns_records" % ZONE:
            s.records.append(body)
            return self.answer(200, {"success": True, "result": {"id": RECORD}})
        if self.command == "DELETE" and url.path == "/zones/%s/dns_records/%s" % (ZONE, RECORD):
            s.records.clear()
            return self.answer(200, {"success": True, "result": {"id": RECORD}})
        return self.answer(404, {"success": False, "errors": [{"message": "not found"}]})

    do_GET = do_POST = do_DELETE = handle_any


class Dns(unittest.TestCase):
    def setUp(self):
        self.tool = load_tool()
        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Cloudflare)
        self.server.seen, self.server.records, self.server.mode = [], [], "ok"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.tool.API = "http://127.0.0.1:%d" % self.server.server_address[1]
        self.tool.SEALED = os.path.join(folder.name, "token.cred")
        self.tool.PLAIN = os.path.join(folder.name, "token")
        self.tool.SETTLE = 0
        self.tool.can_seal = lambda: False

    def run_tool(self, *args, stdin=""):
        out, err, before = io.StringIO(), io.StringIO(), sys.stdin
        sys.stdin = io.StringIO(stdin)
        try:
            with redirect_stdout(out), redirect_stderr(err):
                code = self.tool.main(list(args))
        finally:
            sys.stdin = before
        self.assertNotIn(TOKEN, out.getvalue() + err.getvalue())
        return code, out.getvalue(), err.getvalue()

    def store(self, token=TOKEN):
        self.assertEqual(self.run_tool("store", stdin=token + "\n")[0], 0)

    def test_record_is_added_then_removed(self):
        self.store()
        self.store()  # again: replaced
        self.assertEqual(self.run_tool("check", "maison.example.com")[0], 0)
        os.environ.update(CERTBOT_DOMAIN="maison.example.com", CERTBOT_VALIDATION="preuve")
        code, out, _ = self.run_tool("auth")
        self.assertEqual((code, out.split()), (0, [ZONE, RECORD]))
        r = self.server.records[0]
        self.assertEqual((r["type"], r["name"], r["content"]), ("TXT", "_acme-challenge.maison.example.com", '"preuve"'))
        os.environ["CERTBOT_AUTH_OUTPUT"] = out
        self.assertEqual(self.run_tool("cleanup")[0], 0)
        self.assertEqual(self.server.records, [])

    def test_failed_check_leaves_nothing_to_clean(self):
        self.store()
        for said in ("", "one", "../x y"):
            os.environ["CERTBOT_AUTH_OUTPUT"] = said
            self.assertEqual(self.run_tool("cleanup")[0], 0)
        self.assertEqual(self.server.seen, [])

    def test_refusals_are_explained(self):
        code, _, err = self.run_tool("check", "maison.example.com")
        self.assertEqual(code, 1)
        self.assertIn("no Cloudflare token", err)
        self.assertEqual(self.run_tool("store", stdin="deux mots\nX: y")[0], 1)
        self.assertEqual(self.run_tool("store", stdin="\n")[0], 1)
        self.store("autre-jeton")
        self.assertIn("Invalid access token", self.run_tool("check", "maison.example.com")[2])
        self.store()
        self.assertIn("does not open the zone", self.run_tool("check", "maison.example.org")[2])
        for mode in ("garbage", "list"):
            self.server.mode = mode
            code, _, err = self.run_tool("check", "maison.example.com")
            self.assertEqual(code, 1, mode)
            self.assertIn("Cloudflare", err)

    def test_token_does_not_follow_a_redirect(self):
        self.store()
        self.server.mode = "redirect"
        self.assertEqual(self.run_tool("check", "maison.example.com")[0], 1)
        self.assertNotIn("/stolen", [p for _, p, _ in self.server.seen])

    def on_this_machine(self, fail=()):
        """The programs called are only noted; `install` copies."""
        calls, tool = [], self.tool
        folder = os.path.dirname(tool.PLAIN)
        tool.CERTS, tool.SELF, tool.RENEWAL, tool.SETTINGS = (os.path.join(folder, n) for n in ("tls-public", "homesmart-dns", "homesmart.conf", "server.json"))

        class Fake:
            CalledProcessError = tool.subprocess.CalledProcessError

            @staticmethod
            def run(cmd, **_):
                calls.append(cmd[0])
                if cmd[0] in fail or cmd[-1].endswith(fail or ("\0",)):
                    raise Fake.CalledProcessError(1, cmd)
                if cmd[:2] == ["install", "-d"]:
                    os.makedirs(cmd[-1], exist_ok=True)
                elif cmd[0] == "install":
                    shutil.copyfile(cmd[-2], cmd[-1])

        tool.subprocess = Fake
        return folder, calls

    def lineage(self, folder, text):
        where = os.path.join(folder, "live")
        os.makedirs(where, exist_ok=True)
        for name in ("privkey.pem", "fullchain.pem"):
            with open(os.path.join(where, name), "w", encoding="ascii") as f:
                f.write(text)
        os.environ["RENEWED_LINEAGE"] = where

    def served(self):
        out = {}
        for name in sorted(os.listdir(self.tool.CERTS)):
            with open(os.path.join(self.tool.CERTS, name), encoding="ascii") as f:
                out[name] = f.read()
        return out

    def test_key_and_certificate_change_together(self):
        folder, calls = self.on_this_machine()
        self.lineage(folder, "un")
        self.assertEqual(self.run_tool("deploy")[0], 0)
        self.assertEqual(self.served(), {"fullchain.pem": "un", "privkey.pem": "un"})
        self.assertEqual(calls[-1], "systemctl")

    def test_interrupted_copy_keeps_the_previous_pair(self):
        folder, _ = self.on_this_machine()
        self.lineage(folder, "un")
        self.assertEqual(self.run_tool("deploy")[0], 0)
        self.tool = load_tool()
        self.tool.PLAIN = os.path.join(folder, "token")
        _, calls = self.on_this_machine(fail=("fullchain.pem.new",))
        self.lineage(folder, "deux")
        self.assertEqual(self.run_tool("deploy")[0], 1)
        kept = self.served()
        self.assertEqual((kept["fullchain.pem"], kept["privkey.pem"]), ("un", "un"))
        self.assertNotIn("systemctl", calls)

    def test_remove_leaves_nothing(self):
        self.store()
        folder, calls = self.on_this_machine()
        self.lineage(folder, "un")
        self.run_tool("deploy")
        for path in (self.tool.SELF, self.tool.RENEWAL):
            open(path, "w").close()
        self.assertEqual(self.run_tool("remove")[0], 0)
        self.assertIn("certbot", calls)
        for path in (self.tool.PLAIN, self.tool.CERTS, self.tool.SELF):
            self.assertFalse(os.path.exists(path), path)
        self.assertEqual(self.run_tool("remove")[0], 0, "again: nothing to do")

    def test_remove_closes_the_settings(self):
        self.on_this_machine()

        def after(text):
            with open(self.tool.SETTINGS, "w", encoding="utf-8") as f:
                f.write(text)
            self.assertEqual(self.run_tool("remove")[0], 0)
            with open(self.tool.SETTINGS, encoding="utf-8") as f:
                return f.read()

        direct = {"listen": ["0.0.0.0:8130"], "tls": {"mode": "auto"}, "public_tls": {"cert": "c", "key": "k"}, "public_url": "https://maison.example.com:8130"}
        self.assertEqual(json.loads(after(json.dumps(direct))), {"listen": ["0.0.0.0:8130"], "tls": {"mode": "auto"}})
        # Another access chosen since: its settings are not ours to change.
        for kept in ('{ "public_url": "https://maison.example.com" }', "damaged", "[]"):
            self.assertEqual(after(kept), kept)

    def test_failed_remove_is_tried_again(self):
        self.store()
        self.on_this_machine(fail=("certbot",))
        for path in (self.tool.SELF, self.tool.RENEWAL):
            open(path, "w").close()
        code, _, err = self.run_tool("remove")
        self.assertEqual(code, 1)
        self.assertIn("certbot delete", err)
        self.assertFalse(os.path.exists(self.tool.PLAIN), "the token goes away in any case")
        self.assertTrue(os.path.exists(self.tool.SELF))

    def test_unknown_command_shows_the_help(self):
        self.assertEqual(self.run_tool()[0], 2)
        self.assertEqual(self.run_tool("check")[0], 2)

    @unittest.skipUnless(os.name == "posix", "file rights")
    def test_stored_for_root_only(self):
        self.store()
        self.assertEqual(os.stat(self.tool.PLAIN).st_mode & 0o777, 0o600)

    @unittest.skipUnless(os.name == "posix" and os.geteuid() == 0 and load_tool().can_seal(), "root and systemd-creds")
    def test_sealed_by_systemd(self):
        self.tool.can_seal = lambda: True
        self.store()
        with open(self.tool.SEALED, "rb") as f:
            self.assertNotIn(TOKEN.encode(), f.read())
        self.assertFalse(os.path.exists(self.tool.PLAIN))
        self.assertEqual(self.tool.load(), TOKEN)


if __name__ == "__main__":
    unittest.main(verbosity=2)
