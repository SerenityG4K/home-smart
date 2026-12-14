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
    err.needCode = !!(data && data.need_code);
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

function day(iso) {
  return new Date(iso).toLocaleDateString("fr-FR", { day: "numeric", month: "long", year: "numeric" });
}

function say(node, text, ok) {
  node.className = "msg " + (ok ? "ok" : "bad");
  node.textContent = text;
}

const LABELS = {
  LOGIN_OK: "Connexion", LOGIN_FAILED: "Connexion refusée", THROTTLED: "Essai freiné", BLOCKED: "Adresse bloquée",
  DEFAULT_REFUSED: "admin/admin refusé depuis Internet", RESUMED: "Reconnexion", TOKEN_REFUSED: "Jeton refusé",
  LOGOUT: "Déconnexion", SESSION_EXPIRED: "Session expirée", SESSION_REVOKED: "Session révoquée", WS_OPEN: "Canal ouvert",
  WS_CLOSE: "Canal fermé", PLAIN_HTTP: "HTTP clair refusé", ORIGIN_REFUSED: "Site étranger refusé",
  PASSWORD_CHANGED: "Identifiants changés", CERT_RELOADED: "Certificat rechargé", ADMIN_RESET: "Identifiants remis par défaut",
  MFA_FAILED: "Code refusé", MFA_REQUIRED: "Sans double authentification : refusé depuis Internet", MFA_RECOVERY: "Code de secours utilisé",
  MFA_ENABLED: "Double authentification activée", MFA_DISABLED: "Double authentification désactivée",
};
const FAILURES = new Set(["LOGIN_FAILED", "THROTTLED", "BLOCKED", "DEFAULT_REFUSED", "TOKEN_REFUSED", "PLAIN_HTTP", "ORIGIN_REFUSED", "MFA_FAILED", "MFA_REQUIRED"]);

let me = null;
/** Étape du guide de première configuration affichée (null : page normale). */
let step = null;
/** Codes de secours qui viennent d'être remis (affichés une seule fois). */
let freshCodes = null;

function show(logged) {
  $("#login").classList.toggle("hidden", logged);
  $("#app").classList.toggle("hidden", !logged);
}

async function start() {
  try {
    me = await api("GET", "/api/auth/me");
    show(true);
    if (!me.setup_done && canSecurity() && step === null) step = firstStep();
    render();
  } catch (_) {
    show(false);
  }
}

function canSecurity() {
  return me && me.perms.includes("security");
}

/** Première étape qui reste à faire. */
function firstStep() {
  if (me.default_credentials) return 1;
  if (!me.mfa.enabled) return 2;
  return 3;
}

function render() {
  $("#who").textContent = me.user;
  $("#host").textContent = me.server && me.server.host ? `· ${me.server.host}` : "";
  $("#defaults").classList.toggle("hidden", !me.default_credentials);
  $("#nomfa").classList.toggle("hidden", me.mfa.enabled || me.default_credentials);
  $("#cred-form").elements.name.value = me.user;
  const sec = canSecurity();
  $("#conn-card").classList.toggle("hidden", !sec);
  $("#server-card").classList.toggle("hidden", !sec);
  $("#access-card").classList.toggle("hidden", !sec);
  renderSetup();
  renderMfa();
  renderPerms();
  loadSessions();
  if (sec) { loadConns(); loadServer(); loadAccess(); }
}

// ---------- Guide de première configuration ----------

function renderSetup() {
  const guided = step !== null;
  $("#setup").classList.toggle("hidden", !guided);
  $("#setup-nav").classList.toggle("hidden", !guided);
  document.querySelectorAll(".rest").forEach((c) => c.classList.toggle("hidden", guided || (c.id !== "sessions-card" && c.id !== "perm-card" && !canSecurity())));
  document.querySelectorAll("section[data-step]").forEach((c) => {
    const n = Number(c.dataset.step);
    const hiddenBySec = n === 3 && !canSecurity();
    c.classList.toggle("hidden", hiddenBySec || (guided && n !== step));
  });
  document.querySelectorAll(".step-help").forEach((p) => p.classList.toggle("hidden", !guided));
  if (!guided) return;
  const done = { 1: !me.default_credentials, 2: me.mfa.enabled, 3: false };
  document.querySelectorAll(".steps li").forEach((li) => {
    const n = Number(li.dataset.step);
    li.classList.toggle("current", n === step);
    li.classList.toggle("done", !!done[n] && n !== step);
  });
  $("#setup-prev").disabled = step === 1;
  $("#setup-later").classList.toggle("hidden", step === 3 || done[step]);
  $("#setup-next").textContent = step === 3 ? "Terminer" : "Suivant";
  $("#setup-next").disabled = step !== 3 && !done[step];
}

async function finishSetup(done) {
  try {
    await api("POST", "/api/setup", { done });
    me.setup_done = done;
  } catch (e) { alert(e.message); return; }
  step = done ? null : firstStep();
  render();
  window.scrollTo(0, 0);
}

function goStep(n) {
  if (n > 3) { finishSetup(true); return; }
  step = Math.max(1, n);
  renderSetup();
  window.scrollTo(0, 0);
}

$("#setup-prev").addEventListener("click", () => goStep(step - 1));
$("#setup-next").addEventListener("click", () => goStep(step + 1));
$("#setup-later").addEventListener("click", () => goStep(step + 1));
$("#setup-skip").addEventListener("click", () => finishSetup(true));
$("#setup-again").addEventListener("click", () => finishSetup(false));
document.querySelectorAll(".steps li").forEach((li) => li.addEventListener("click", () => goStep(Number(li.dataset.step))));

// ---------- Double authentification ----------

function renderMfa() {
  const m = me.mfa;
  const enrolling = !$("#mfa-enrol").classList.contains("hidden") && !m.enabled;
  $("#mfa-off").classList.toggle("hidden", m.enabled || enrolling || !!freshCodes);
  $("#mfa-enrol").classList.toggle("hidden", m.enabled || !enrolling);
  $("#mfa-codes").classList.toggle("hidden", !freshCodes);
  $("#mfa-on").classList.toggle("hidden", !m.enabled || !!freshCodes);
  if (m.enabled) {
    $("#mfa-since").textContent = m.since ? `depuis le ${day(m.since)}` : "";
    $("#mfa-left").textContent = `${m.recovery_left} code(s) de secours encore valable(s).`;
  }
  const list = $("#mfa-code-list");
  list.replaceChildren(...(freshCodes || []).map((c) => el("li", c)));
}

$("#mfa-start").addEventListener("click", async () => {
  try {
    const r = await api("POST", "/api/auth/mfa/start");
    $("#mfa-qr").src = r.qr;
    $("#mfa-secret").textContent = r.secret.match(/.{1,4}/g).join(" ");
    $("#mfa-enrol-msg").textContent = "";
    $("#mfa-enrol").classList.remove("hidden");
    renderMfa();
    $("#mfa-confirm-form").elements.code.focus();
  } catch (e) { alert(e.message); }
});

$("#mfa-cancel").addEventListener("click", () => {
  $("#mfa-enrol").classList.add("hidden");
  $("#mfa-confirm-form").reset();
  renderMfa();
});

$("#mfa-confirm-form").addEventListener("submit", async (ev) => {
  ev.preventDefault();
  const f = ev.target.elements;
  try {
    const r = await api("POST", "/api/auth/mfa/confirm", { code: f.code.value });
    ev.target.reset();
    $("#mfa-enrol").classList.add("hidden");
    freshCodes = r.recovery;
    me = await api("GET", "/api/auth/me");
    render();
  } catch (e) { say($("#mfa-enrol-msg"), e.message, false); }
});

$("#mfa-recovery-form").addEventListener("submit", async (ev) => {
  ev.preventDefault();
  try {
    const r = await api("POST", "/api/auth/mfa/recovery", { code: ev.target.elements.code.value });
    ev.target.reset();
    freshCodes = r.recovery;
    me = await api("GET", "/api/auth/me");
    render();
  } catch (e) { say($("#mfa-msg"), e.message, false); }
});

$("#mfa-disable-form").addEventListener("submit", async (ev) => {
  ev.preventDefault();
  const f = ev.target.elements;
  if (!confirm("Désactiver la double authentification ? Ce compte sera refusé depuis Internet.")) return;
  try {
    await api("POST", "/api/auth/mfa/disable", { password: f.password.value, code: f.code.value });
    ev.target.reset();
    me = await api("GET", "/api/auth/me");
    render();
  } catch (e) { say($("#mfa-msg"), e.message, false); }
});

$("#mfa-download").addEventListener("click", () => {
  const host = (me.server && me.server.host) || "serveur";
  const text = `Codes de secours HomeSmart (${me.user} @ ${host})\n` +
    `Chacun remplace une seule fois le code de l'application de double authentification.\n\n` +
    freshCodes.join("\n") + "\n";
  const a = el("a");
  a.href = URL.createObjectURL(new Blob([text], { type: "text/plain" }));
  a.download = `homesmart-codes-de-secours-${me.user}.txt`;
  document.body.append(a);
  a.click();
  setTimeout(() => { URL.revokeObjectURL(a.href); a.remove(); }, 1000);
});

$("#mfa-codes-done").addEventListener("click", () => {
  freshCodes = null;
  renderMfa();
  renderSetup();
});

// ---------- Accès depuis Internet ----------

async function loadAccess() {
  try {
    const a = await api("GET", "/api/settings/access");
    const checks = $("#checks");
    const item = (ok, text, detail) => {
      const li = el("li", null, ok === true ? "ok" : ok === false ? "ko" : "unknown");
      li.append(el("span", ok === true ? "✓" : ok === false ? "✗" : "?", "mark"), el("span", text));
      if (detail) li.append(el("span", detail, "faint small detail"));
      checks.append(li);
    };
    checks.replaceChildren();
    item(!a.checks.default_credentials, "Identifiants par défaut remplacés", a.checks.default_credentials ? "admin / admin est refusé depuis Internet, mais pas depuis ton réseau" : "");
    item(a.checks.mfa, "Double authentification activée pour ton compte", a.checks.mfa ? "" : "sans elle, ton compte est refusé depuis Internet");
    item(!!a.public_url, "Adresse publique réglée", a.public_url || "aucune : pas d'accès prévu depuis Internet");
    if (a.public_url) {
      if (a.loopback_only) item(true, "Le serveur n'écoute que derrière le proxy (nginx ou Apache)");
      else item(null, `Le serveur écoute aussi directement (${a.listen.join(", ")}), pour le réseau de la maison`, "sur ta box, ne redirige que les ports 80 et 443 (vers le proxy), jamais celui-ci");
    }
    item(a.checks.fail2ban, "fail2ban surveille les connexions", a.checks.fail2ban === null ? "pas vérifiable sur ce système" : a.checks.fail2ban ? "" : "relance l'installation et accepte fail2ban");
    const dl = $("#access-info");
    dl.replaceChildren();
    const row = (k, v, cls) => { dl.append(el("dt", k), el("dd", v, cls)); };
    row("Écoute (HTTPS seul)", a.listen.join(", "));
    row("Certificat du serveur", a.tls_mode === "auto" ? "auto-signé (épinglé par les clients et par le proxy)" : "fourni par fichiers");
    row("Cette page", a.via_proxy ? `vue à travers un proxy de confiance (ton adresse : ${a.client_ip})` : `vue directement (ton adresse : ${a.client_ip}${a.client_local ? ", réseau local" : ""})`);
    row("Réglages", `${a.settings_file}, et par-dessus ${a.web_settings_file} (cette page)`, "mono");
    const f = $("#access-form").elements;
    if (document.activeElement !== f.public_url) f.public_url.value = a.public_url || "";
    if (document.activeElement !== f.trusted_proxies) f.trusted_proxies.value = a.trusted_proxies.join(", ");
  } catch (e) { if (e.status === 401) start(); }
}

$("#access-form").addEventListener("submit", async (ev) => {
  ev.preventDefault();
  const f = ev.target.elements;
  const proxies = f.trusted_proxies.value.split(/[\s,;]+/).filter(Boolean);
  try {
    const r = await api("POST", "/api/settings/access", { public_url: f.public_url.value, trusted_proxies: proxies });
    say($("#access-msg"), `Enregistré : adresse publique ${r.public_url || "aucune"}, proxys de confiance ${r.trusted_proxies.join(", ") || "aucun"}.`, true);
    f.public_url.value = r.public_url || "";
    loadAccess();
    loadServer();
  } catch (e) { say($("#access-msg"), e.message, false); }
});

// ---------- Compte, sessions, journal, serveur ----------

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

// ---------- Connexion ----------

$("#login-form").addEventListener("submit", async (ev) => {
  ev.preventDefault();
  const f = ev.target.elements;
  const codeRow = $("#code-row");
  const withCode = !codeRow.classList.contains("hidden");
  $("#login-error").textContent = "";
  try {
    await api("POST", "/api/auth/login", { user: f.user.value, password: f.password.value, code: withCode ? f.code.value : null });
    f.password.value = "";
    f.code.value = "";
    codeRow.classList.add("hidden");
    step = null;
    start();
  } catch (e) {
    if (e.needCode) {
      codeRow.classList.remove("hidden");
      f.code.value = "";
      f.code.focus();
      if (withCode) $("#login-error").textContent = e.message;
    } else {
      codeRow.classList.add("hidden");
      $("#login-error").textContent = e.message;
    }
  }
});

$("#logout").addEventListener("click", async () => {
  try { await api("POST", "/api/auth/logout"); } catch (_) { /* déjà fermée */ }
  me = null;
  step = null;
  freshCodes = null;
  show(false);
});

$("#cred-form").addEventListener("submit", async (ev) => {
  ev.preventDefault();
  const f = ev.target.elements;
  const msg = $("#cred-msg");
  if (f.password.value !== f.confirm.value) {
    say(msg, "Les deux saisies du nouveau mot de passe diffèrent.", false);
    return;
  }
  try {
    const r = await api("POST", "/api/auth/credentials", { current: f.current.value, name: f.name.value, password: f.password.value });
    for (const k of ["current", "password", "confirm"]) f[k].value = "";
    say(msg, `Identifiants enregistrés pour « ${r.user} » ; les autres sessions sont fermées.`, true);
    me = await api("GET", "/api/auth/me");
    render();
  } catch (e) {
    say(msg, e.message, false);
  }
});

$("#conn-filter").addEventListener("submit", (ev) => { ev.preventDefault(); loadConns(); });
$("#conn-filter").elements.failures_only.addEventListener("change", loadConns);

setInterval(() => { if (me && step === null) { loadSessions(); if (canSecurity()) loadConns(); } }, 15000);
start();
