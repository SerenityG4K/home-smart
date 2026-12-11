// Page d'administration du serveur HomeSmart. Aucune dépendance, aucun script en ligne (CSP).
// Les requêtes qui modifient quelque chose portent l'en-tête X-HomeSmart (protection CSRF) ;
// la session est un cookie HttpOnly, SameSite=Strict, que ce script ne peut pas lire.
"use strict";

const PERMS = [
  ["view", "Voir", "L'état de la maison, le journal, les caméras"],
  ["control", "Commander les appareils", "Prises, lumières, aspirateurs, minuteries"],
  ["cameras", "Piloter les caméras", "Orientation, enregistrements, son, vision"],
  ["settings", "Réglages", "Ajouter, retirer, régler appareils, caméras, programmes"],
  ["security", "Sécurité", "Comptes, sessions, journal des connexions"],
];

const $ = (sel) => document.querySelector(sel);

async function api(method, path, body) {
  const opts = { method, credentials: "same-origin", headers: {} };
  if (method !== "GET") {
    opts.headers["X-HomeSmart"] = "1";
    opts.headers["Content-Type"] = "application/json";
    opts.body = JSON.stringify(body || {});
  }
  const res = await fetch(path, opts);
  let data = null;
  try { data = await res.json(); } catch (_) { /* vide */ }
  if (!res.ok) {
    const err = new Error((data && data.error) || `erreur ${res.status}`);
    err.status = res.status;
    throw err;
  }
  return data;
}

function el(tag, text, cls) {
  const e = document.createElement(tag);
  if (text !== undefined && text !== null) e.textContent = String(text);
  if (cls) e.className = cls;
  return e;
}

function when(iso) {
  const d = new Date(iso);
  return d.toLocaleString("fr-FR", { day: "2-digit", month: "2-digit", hour: "2-digit", minute: "2-digit", second: "2-digit" });
}

const LABELS = {
  LOGIN_OK: "Connexion", LOGIN_FAILED: "Connexion refusée", THROTTLED: "Essai freiné", BLOCKED: "Adresse bloquée",
  DEFAULT_REFUSED: "admin/admin refusé depuis Internet", RESUMED: "Reconnexion", TOKEN_REFUSED: "Jeton refusé",
  LOGOUT: "Déconnexion", SESSION_EXPIRED: "Session expirée", SESSION_REVOKED: "Session révoquée", WS_OPEN: "Canal ouvert",
  WS_CLOSE: "Canal fermé", PLAIN_HTTP: "HTTP clair refusé", ORIGIN_REFUSED: "Site étranger refusé",
  PASSWORD_CHANGED: "Identifiants changés", CERT_RELOADED: "Certificat rechargé", ADMIN_RESET: "Identifiants remis par défaut",
};
const FAILURES = new Set(["LOGIN_FAILED", "THROTTLED", "BLOCKED", "DEFAULT_REFUSED", "TOKEN_REFUSED", "PLAIN_HTTP", "ORIGIN_REFUSED"]);

let me = null;

function show(logged) {
  $("#login").classList.toggle("hidden", logged);
  $("#app").classList.toggle("hidden", !logged);
}

async function start() {
  try {
    me = await api("GET", "/api/auth/me");
    show(true);
    render();
  } catch (_) {
    show(false);
  }
}

function render() {
  $("#who").textContent = me.user;
  $("#host").textContent = me.server && me.server.host ? `· ${me.server.host}` : "";
  $("#defaults").classList.toggle("hidden", !me.default_credentials);
  $("#cred-form").elements.name.value = me.user;
  const sec = me.perms.includes("security");
  $("#conn-card").classList.toggle("hidden", !sec);
  $("#server-card").classList.toggle("hidden", !sec);
  renderPerms();
  loadSessions();
  if (sec) { loadConns(); loadServer(); }
}

function renderPerms() {
  const body = $("#perms tbody");
  body.replaceChildren();
  $("#perm-user").textContent = me.user;
  for (const [key, label, what] of PERMS) {
    const tr = el("tr");
    tr.append(el("td", label), el("td", what, "muted"));
    const has = me.perms.includes(key);
    tr.append(el("td", has ? "✓" : "—", has ? "yes" : "no"));
    body.append(tr);
  }
}

async function loadSessions() {
  const body = $("#sessions tbody");
  try {
    const list = await api("GET", "/api/auth/sessions");
    body.replaceChildren();
    for (const s of list) {
      const tr = el("tr");
      const client = el("td", s.client || "?");
      if (s.current) { client.append(" ", el("span", "cette session", "pill")); }
      tr.append(client, el("td", s.ip, "mono"), el("td", when(s.last_seen)), el("td", when(s.created)));
      const act = el("td");
      if (!s.current) {
        const b = el("button", "Fermer", "danger");
        b.addEventListener("click", async () => {
          try { await api("POST", "/api/auth/sessions/revoke", { id: s.id }); } catch (e) { alert(e.message); }
          loadSessions();
        });
        act.append(b);
      }
      tr.append(act);
      body.append(tr);
    }
  } catch (e) { if (e.status === 401) start(); }
}

async function loadConns() {
  const f = $("#conn-filter").elements;
  const q = new URLSearchParams({ limit: "500", user: f.user.value, ip: f.ip.value });
  if (f.failures_only.checked) q.set("failures_only", "true");
  const body = $("#conns tbody");
  try {
    const list = await api("GET", `/api/connections?${q}`);
    body.replaceChildren();
    for (const r of list) {
      const tr = el("tr", null, FAILURES.has(r.event) ? "fail" : "");
      const ip = r.via ? `${r.ip} via ${r.via}` : r.ip;
      tr.append(el("td", when(r.at), "mono"), el("td", LABELS[r.event] || r.event, "ev"), el("td", r.user), el("td", ip, "mono"), el("td", r.client), el("td", r.detail, "muted"));
      body.append(tr);
    }
    if (!list.length) { const tr = el("tr"); const td = el("td", "Rien à afficher.", "muted"); td.colSpan = 6; tr.append(td); body.append(tr); }
  } catch (e) { if (e.status === 401) start(); }
}

async function loadServer() {
  const dl = $("#server");
  try {
    const i = await api("GET", "/api/security");
    dl.replaceChildren();
    const row = (k, v, cls) => { dl.append(el("dt", k), el("dd", v, cls)); };
    row("Machine", `${i.host} · HomeSmart ${i.version}`);
    row("Écoute (HTTPS seul)", i.listen.join(", "));
    row("Certificat", i.tls_mode === "auto" ? "auto-signé (empreinte ci-dessous)" : "fourni par fichiers (ex. Let's Encrypt)");
    row("Empreinte SHA-256", i.fingerprint, "mono");
    row("Secrets au repos", i.at_rest);
    row("Proxys de confiance", `${i.trusted_proxies.join(", ")} (seuls à pouvoir donner X-Forwarded-For)`);
    if (i.public_url) row("Adresse publique", i.public_url);
    row("Réglages", i.settings_file, "mono");
    row("Journal des connexions", i.connections_log, "mono");
  } catch (e) { if (e.status === 401) start(); }
}

$("#login-form").addEventListener("submit", async (ev) => {
  ev.preventDefault();
  const f = ev.target.elements;
  $("#login-error").textContent = "";
  try {
    await api("POST", "/api/auth/login", { user: f.user.value, password: f.password.value });
    f.password.value = "";
    start();
  } catch (e) {
    $("#login-error").textContent = e.message;
  }
});

$("#logout").addEventListener("click", async () => {
  try { await api("POST", "/api/auth/logout"); } catch (_) { /* déjà fermée */ }
  me = null;
  show(false);
});

$("#cred-form").addEventListener("submit", async (ev) => {
  ev.preventDefault();
  const f = ev.target.elements;
  const msg = $("#cred-msg");
  msg.className = "msg";
  if (f.password.value !== f.confirm.value) {
    msg.textContent = "Les deux saisies du nouveau mot de passe diffèrent.";
    msg.classList.add("bad");
    return;
  }
  try {
    const r = await api("POST", "/api/auth/credentials", { current: f.current.value, name: f.name.value, password: f.password.value });
    for (const k of ["current", "password", "confirm"]) f[k].value = "";
    msg.textContent = `Identifiants enregistrés pour « ${r.user} » ; les autres sessions sont fermées.`;
    msg.classList.add("ok");
    me = await api("GET", "/api/auth/me");
    render();
  } catch (e) {
    msg.textContent = e.message;
    msg.classList.add("bad");
  }
});

$("#conn-filter").addEventListener("submit", (ev) => { ev.preventDefault(); loadConns(); });
$("#conn-filter").elements.failures_only.addEventListener("change", loadConns);

setInterval(() => { if (me) { loadSessions(); if (me.perms.includes("security")) loadConns(); } }, 15000);
start();
