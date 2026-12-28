// Page d'administration du serveur HomeSmart. Aucune dépendance, aucun script en ligne (CSP) ;
// rien de ce qui vient du serveur n'est inséré comme HTML (textContent seulement).
// Les requêtes qui modifient quelque chose portent l'en-tête X-HomeSmart (protection CSRF) ;
// la session est un cookie HttpOnly, SameSite=Strict, que ce script ne peut pas lire.
"use strict";

// ---------- Outils ----------

const $ = (sel, root = document) => root.querySelector(sel);
const SVG = "http://www.w3.org/2000/svg";
const reduceMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;

/** Élément : h("button", { class: "primary", text: "OK", on: { click } }, enfants…). */
function h(tag, props = {}, ...kids) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(props || {})) {
    if (v === undefined || v === null || v === false) continue;
    if (k === "class") e.className = v;
    else if (k === "text") e.textContent = String(v);
    else if (k === "on") for (const [ev, fn] of Object.entries(v)) e.addEventListener(ev, fn);
    else if (k === "hidden") e.hidden = true;
    else e.setAttribute(k, v === true ? "" : String(v));
  }
  for (const k of kids.flat()) if (k !== null && k !== undefined && k !== false) e.append(k instanceof Node ? k : String(k));
  return e;
}

/** Remplace le contenu d'un élément (tableaux aplatis, vides ignorés). */
function fill(el, ...kids) {
  el.replaceChildren(...kids.flat(2).filter((k) => k !== null && k !== undefined && k !== false));
}

function svg(tag, attrs = {}, ...kids) {
  const e = document.createElementNS(SVG, tag);
  for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, String(v));
  e.append(...kids);
  return e;
}

const ICONS = {
  check: "M5 12.5l4.5 4.5L19 7",
  todo: "M12 6.5v7M12 17.5v.01",
  unknown: "M9.5 9.2a2.6 2.6 0 1 1 3.6 2.4c-.7.3-1.1.9-1.1 1.6v.6M12 17.5v.01",
  neutral: "M7.5 12h9",
  desktop: "M3 5h18v11H3zM9 20h6M12 16v4",
  phone: "M8 3h8a1 1 0 0 1 1 1v16a1 1 0 0 1-1 1H8a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1zM11 18h2",
  web: "M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18zM3.5 9h17M3.5 15h17M12 3c2.5 2.6 3.6 5.6 3.6 9s-1.1 6.4-3.6 9c-2.5-2.6-3.6-5.6-3.6-9S9.5 5.6 12 3z",
};
const icon = (name, len) => svg("svg", { viewBox: "0 0 24 24", "aria-hidden": "true" }, svg("path", len ? { d: ICONS[name], pathLength: len } : { d: ICONS[name] }));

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
    err.needConfirm = !!(data && data.need_confirm);
    throw err;
  }
  return data;
}

/** Session finie pendant qu'on regardait : retour à la connexion. */
function lost(e) {
  if (e && !e.needConfirm && (e.status === 401 || (e.status === 403 && /double authentification/.test(e.message)))) { start(); return true; }
  return false;
}

function busy(btn, on) {
  btn.classList.toggle("busy", on);
  btn.disabled = on;
}

const fmtDay = (iso) => new Date(iso).toLocaleDateString("fr-FR", { day: "numeric", month: "long", year: "numeric" });
const fmtWhen = (iso) => new Date(iso).toLocaleString("fr-FR", { day: "2-digit", month: "2-digit", hour: "2-digit", minute: "2-digit", second: "2-digit" });
function ago(iso) {
  const s = (Date.now() - new Date(iso).getTime()) / 1000;
  if (s < 60) return "à l'instant";
  if (s < 3600) return `il y a ${Math.floor(s / 60)} min`;
  if (s < 86400) return `il y a ${Math.floor(s / 3600)} h`;
  return `le ${new Date(iso).toLocaleDateString("fr-FR", { day: "numeric", month: "short" })}`;
}

// ---------- Notifications, confirmation ----------

function toast(text, bad = false) {
  const t = h("div", { class: `toast${bad ? " bad" : ""}`, role: bad ? "alert" : "status" }, text);
  $("#toasts").append(t);
  setTimeout(() => {
    t.classList.add("out");
    t.addEventListener("animationend", () => t.remove(), { once: true });
    if (reduceMotion) t.remove();
  }, bad ? 6000 : 3800);
}

function ask({ title, text, ok = "Confirmer", danger = false }) {
  const d = $("#dialog");
  $("#dialog-title").textContent = title;
  $("#dialog-text").textContent = text;
  $("#dialog-ok").textContent = ok;
  d.classList.toggle("danger", danger);
  d.showModal();
  return new Promise((resolve) => d.addEventListener("close", () => resolve(d.returnValue === "ok"), { once: true }));
}

/**
 * Réglage critique : redemande le mot de passe, et le code si la double authentification est
 * active (une session laissée ouverte ne suffit pas). Renvoie { password, code } ou null.
 */
function confirmIdentity({ title, text, ok = "Confirmer" }) {
  const d = $("#confirm-dialog");
  $("#confirm-title").textContent = title;
  $("#confirm-text").textContent = text;
  $("#confirm-ok").textContent = ok;
  const pw = $("#confirm-password");
  pw.value = "";
  const slot = $("#confirm-code");
  const code = me.mfa && me.mfa.enabled ? otp(() => $("#confirm-ok").focus()) : null;
  if (code) fill(slot, h("span", { text: "Code de l'application" }), code.el);
  else slot.replaceChildren();
  slot.hidden = !code;
  $("#confirm-cancel").onclick = () => d.close("cancel");
  d.returnValue = "";
  d.showModal();
  pw.focus();
  return new Promise((resolve) => d.addEventListener("close", () => {
    const r = d.returnValue === "ok" ? { password: pw.value, code: code ? code.value() : null } : null;
    pw.value = "";
    resolve(r);
  }, { once: true }));
}

async function copy(text) {
  try { await navigator.clipboard.writeText(text); toast("Copié dans le presse-papiers."); } catch (_) { toast("Copie impossible ici : sélectionne le texte.", true); }
}

// ---------- Code à 6 chiffres ----------

/** Six cases ; `done(code)` quand elles sont remplies (frappe, collage, remplissage automatique). */
function otp(done) {
  const wrap = h("div", { class: "otp", role: "group", "aria-label": "Code à 6 chiffres" });
  const boxes = [];
  const value = () => boxes.map((b) => b.value).join("");
  const fill = (from, digits) => {
    let i = from;
    for (const d of digits) { if (i > 5) break; boxes[i++].value = d; }
    boxes[Math.min(i, 5)].focus();
    if (value().length === 6) done(value());
  };
  for (let i = 0; i < 6; i++) {
    const b = h("input", { inputmode: "numeric", autocomplete: i === 0 ? "one-time-code" : "off", "aria-label": `Chiffre ${i + 1}`, maxlength: i === 0 ? 6 : 1 });
    b.addEventListener("input", () => {
      const digits = b.value.replace(/\D/g, "");
      b.value = "";
      if (digits) fill(i, digits);
    });
    b.addEventListener("keydown", (ev) => {
      if (ev.key === "Backspace" && !b.value && i > 0) { boxes[i - 1].value = ""; boxes[i - 1].focus(); ev.preventDefault(); }
      else if (ev.key === "ArrowLeft" && i > 0) boxes[i - 1].focus();
      else if (ev.key === "ArrowRight" && i < 5) boxes[i + 1].focus();
    });
    b.addEventListener("paste", (ev) => {
      ev.preventDefault();
      fill(i, (ev.clipboardData.getData("text") || "").replace(/\D/g, ""));
    });
    b.addEventListener("focus", () => b.select());
    boxes.push(b);
    wrap.append(b);
  }
  return {
    el: wrap,
    value,
    focus: () => (boxes.find((b) => !b.value) || boxes[5]).focus(),
    clear: () => { boxes.forEach((b) => (b.value = "")); boxes[0].focus(); },
    bad: () => {
      wrap.classList.remove("bad");
      void wrap.offsetWidth;
      wrap.classList.add("bad");
      boxes.forEach((b) => (b.value = ""));
      boxes[0].focus();
    },
  };
}

// ---------- État ----------

let me = null;          // /api/auth/me
let access = null;      // /api/settings/access (droit Sécurité)
let security = null;    // /api/security (droit Sécurité)
let freshCodes = null;  // codes de secours à montrer une seule fois
let guideStep = null;   // étape du guide affichée (null : page normale)
let houseDrawn = false; // la maison de l'aperçu ne se dessine qu'une fois par visite

const canSecurity = () => !!me && me.perms.includes("security");

const LABELS = {
  LOGIN_OK: "Connexion", LOGIN_FAILED: "Connexion refusée", THROTTLED: "Essai freiné", BLOCKED: "Adresse bloquée",
  DEFAULT_REFUSED: "admin/admin refusé depuis Internet", RESUMED: "Reconnexion", TOKEN_REFUSED: "Jeton refusé",
  LOGOUT: "Déconnexion", SESSION_EXPIRED: "Session expirée", SESSION_REVOKED: "Session fermée", WS_OPEN: "Canal ouvert",
  WS_CLOSE: "Canal fermé", PLAIN_HTTP: "HTTP clair refusé", ORIGIN_REFUSED: "Site étranger refusé",
  PASSWORD_CHANGED: "Identifiants changés", CERT_RELOADED: "Certificat rechargé", ADMIN_RESET: "Identifiants remis par défaut",
  MFA_FAILED: "Code refusé", MFA_REQUIRED: "Sans double authentification, depuis Internet", MFA_RECOVERY: "Code de secours utilisé",
  MFA_ENABLED: "Double authentification activée", MFA_DISABLED: "Double authentification désactivée",
};
const FAILURES = new Set(["LOGIN_FAILED", "THROTTLED", "BLOCKED", "DEFAULT_REFUSED", "TOKEN_REFUSED", "PLAIN_HTTP", "ORIGIN_REFUSED", "MFA_FAILED", "MFA_REQUIRED"]);

async function loadMe() { me = await api("GET", "/api/auth/me"); return me; }
async function loadAccess() { if (canSecurity()) access = await api("GET", "/api/settings/access"); return access; }

/** Ce qui protège la maison, dans l'ordre de la maison dessinée (toit gauche, toit droit, murs, porte). */
function checks() {
  const list = [
    { key: "password", ok: !me.default_credentials, view: "compte", title: "Ton propre mot de passe",
      ok_text: "admin / admin n'ouvre plus rien", todo_text: "admin / admin ouvre encore tout depuis ton réseau" },
    { key: "mfa", ok: me.mfa.enabled, view: "compte", title: "Double authentification",
      ok_text: "un code du téléphone en plus du mot de passe", todo_text: "sans elle, ton compte est refusé depuis Internet" },
  ];
  if (access) {
    const open = !!access.public_url;
    const direct = access.public_certificate;
    list.push({ key: "internet", ok: open && !(direct && direct.error), view: "acces", title: "Accès depuis Internet",
      ok_text: direct ? `par ${access.public_url}, en direct avec un certificat reconnu` : access.loopback_only ? `par ${access.public_url}, derrière le proxy` : `par ${access.public_url} ; aussi en direct sur ton réseau`,
      todo_text: open ? "certificat pas obtenu : relance l'installation sur le serveur" : "pas prévu : la maison n'est joignable que de chez toi", neutral: !open });
    list.push({ key: "fail2ban", ok: access.checks.fail2ban, view: "acces", title: "fail2ban",
      ok_text: "le pare-feu bannit les adresses qui insistent", todo_text: access.checks.fail2ban === null ? "pas vérifiable sur ce système" : "pas installé : relance l'installation pour l'ajouter" });
  }
  return list;
}

function markFor(c, delay) {
  const state = c.ok === true ? "ok" : c.neutral ? "neutral" : c.ok === null ? "unknown" : "todo";
  const m = h("span", { class: `mark ${state === "neutral" ? "unknown" : state}` }, icon(state === "ok" ? "check" : state, state === "ok" ? 20 : undefined));
  if (delay !== undefined) m.style.setProperty("--delay", `${delay}s`);
  return m;
}

function checkList(clickable, delayFrom) {
  return h("ul", { class: "checks" }, checks().map((c, i) => {
    const li = h("li", { class: clickable ? "" : "static", tabindex: clickable ? 0 : undefined },
      markFor(c, delayFrom === undefined ? undefined : delayFrom + i * 0.12),
      h("span", { class: "txt" }, h("strong", { text: c.title }), h("small", { text: c.ok ? c.ok_text : c.todo_text })),
      clickable ? h("span", { class: "go", "aria-hidden": "true", text: "›" }) : null);
    if (clickable) {
      const go = () => { location.hash = c.view; };
      li.addEventListener("click", go);
      li.addEventListener("keydown", (ev) => { if (ev.key === "Enter") go(); });
    }
    return li;
  }));
}

const HOUSE = { password: "M10 55 L60 12", mfa: "M60 12 L110 55", internet: "M22 46 V100 H98 V46", fail2ban: "M50 100 V74 Q50 67 57 67 H63 Q70 67 70 74 V100" };

/** La maison dessinée : un trait par protection, allumé quand elle est en place. */
function house(animate) {
  const byKey = Object.fromEntries(checks().map((c) => [c.key, c]));
  const s = svg("svg", { class: "house house-big", viewBox: "0 0 120 110", role: "img", "aria-label": "État de la sécurité" });
  Object.entries(HOUSE).forEach(([key, d], i) => {
    const c = byKey[key];
    const cls = !c ? "" : c.ok === true ? "on" : c.ok === null || c.neutral ? "" : "off";
    const p = svg("path", { d, class: `seg ${cls}${animate ? " draw" : ""}`, pathLength: 100 });
    if (animate) p.style.setProperty("--delay", `${0.15 + i * 0.22}s`);
    s.append(p);
  });
  return s;
}

// ---------- Connexion ----------

let loginStage = "password";
let loginOtp = null;
let useRecovery = false;

function showOnly(id) {
  for (const x of ["#loading", "#login", "#guide", "#shell"]) $(x).hidden = x !== id;
}

function showLogin(message) {
  me = null; access = null; security = null; guideStep = null; freshCodes = null; houseDrawn = false;
  showOnly("#login");
  setLoginStage("password");
  $("#login-error").textContent = message || "";
  const f = $("#login-form").elements;
  (f.user.value ? f.password : f.user).focus();
}

function setLoginStage(stage) {
  loginStage = stage;
  $("#pane-password").hidden = stage !== "password";
  $("#pane-code").hidden = stage !== "code";
  $("#login-back").hidden = stage !== "code";
  $("#login-submit").firstChild.textContent = stage === "code" ? "Valider" : "Se connecter";
  if (stage === "code") {
    useRecovery = false;
    $("#login-recovery").hidden = true;
    $("#login-otp").hidden = false;
    $("#toggle-recovery").textContent = "Utiliser un code de secours";
    loginOtp = otp(() => $("#login-form").requestSubmit());
    $("#login-otp").replaceChildren(loginOtp.el);
    loginOtp.focus();
  }
}

function shakeLogin() {
  const f = $("#login-form");
  f.classList.remove("shake");
  void f.offsetWidth;
  f.classList.add("shake");
}

$("#toggle-recovery").addEventListener("click", () => {
  useRecovery = !useRecovery;
  $("#login-recovery").hidden = !useRecovery;
  $("#login-otp").hidden = useRecovery;
  $("#toggle-recovery").textContent = useRecovery ? "Utiliser le code de l'application" : "Utiliser un code de secours";
  if (useRecovery) $("#login-form").elements.recovery.focus(); else loginOtp.focus();
});

$("#login-back").addEventListener("click", () => { $("#login-error").textContent = ""; setLoginStage("password"); $("#login-form").elements.password.focus(); });

$("#login-form").addEventListener("submit", async (ev) => {
  ev.preventDefault();
  const f = ev.target.elements;
  const btn = $("#login-submit");
  $("#login-error").textContent = "";
  if (!f.user.value.trim() || !f.password.value) { $("#login-error").textContent = "Indique ton identifiant et ton mot de passe."; shakeLogin(); return; }
  let code = null;
  if (loginStage === "code") {
    code = useRecovery ? f.recovery.value.trim() : loginOtp.value();
    if (code.replace(/[^0-9a-z]/gi, "").length < 6) { $("#login-error").textContent = "Tape les 6 chiffres du code."; return; }
  }
  busy(btn, true);
  try {
    await api("POST", "/api/auth/login", { user: f.user.value, password: f.password.value, code });
    f.password.value = "";
    f.recovery.value = "";
    await start();
  } catch (e) {
    if (e.needCode && loginStage === "password") {
      setLoginStage("code");
    } else if (e.needCode) {
      $("#login-error").textContent = e.message;
      if (useRecovery) shakeLogin(); else loginOtp.bad();
    } else {
      if (loginStage === "code") setLoginStage("password");
      $("#login-error").textContent = e.message;
      shakeLogin();
    }
  } finally {
    busy(btn, false);
  }
});

// ---------- Démarrage ----------

async function start() {
  try {
    await loadMe();
    await loadAccess().catch(() => null);
  } catch (e) {
    showLogin(e.status === 403 ? e.message : "");
    return;
  }
  if (!me.setup_done && canSecurity()) {
    enterGuide(firstStep());
  } else {
    enterShell();
  }
}

function firstStep() {
  if (me.default_credentials) return 1;
  if (!me.mfa.enabled) return 2;
  return 3;
}

// ---------- Guide de première configuration ----------

const STEPS = {
  1: { title: "Ton mot de passe", lede: "Garde « admin » comme identifiant si tu veux, mais choisis un vrai mot de passe : 10 caractères au moins. Tes autres sessions seront fermées.", body: () => accountPanel(true) },
  2: { title: "Double authentification", lede: "En plus du mot de passe, un code de 6 chiffres qui change toutes les 30 secondes, donné par une application de ton téléphone. Sans elle, ce compte est refusé depuis Internet.", body: () => mfaPanel(true) },
  3: { title: "Accès depuis Internet", lede: "Ce que l'installation a mis en place, et ce qu'il reste à vérifier avant d'ouvrir la maison sur Internet. Rien n'est obligatoire si tu restes sur ton réseau.", body: () => accessPanel(true) },
};

const stepDone = (n) => (n === 1 ? !me.default_credentials : n === 2 ? me.mfa.enabled : false);

function enterGuide(step) {
  showOnly("#guide");
  guideStep = null;
  showStep(step);
}

function showStep(step) {
  const dir = guideStep === null || step >= guideStep ? "step-next" : "step-prev";
  guideStep = step;
  document.querySelectorAll("#stepper li").forEach((li) => {
    const n = Number(li.dataset.step);
    li.classList.toggle("current", n === step);
    li.classList.toggle("done", stepDone(n));
    li.setAttribute("aria-current", n === step ? "step" : "false");
  });
  const s = STEPS[step];
  const view = $("#guide-view");
  const body = h("div", { class: reduceMotion ? "" : dir },
    h("div", { class: "step-head" }, h("h2", { text: s.title }), h("p", { class: "muted", text: s.lede })),
    s.body());
  view.replaceChildren(body);
  updateGuideNav();
  const first = view.querySelector("input:not([type=hidden])");
  if (first && step !== 3) setTimeout(() => first.focus(), 60);
}

function updateGuideNav() {
  if (guideStep === null) return;
  const done = stepDone(guideStep);
  $("#guide-prev").disabled = guideStep === 1;
  $("#guide-later").hidden = guideStep === 3 || done;
  $("#guide-next").textContent = guideStep === 3 ? "Terminer" : "Suivant";
  $("#guide-next").disabled = guideStep !== 3 && !done;
  document.querySelectorAll("#stepper li").forEach((li) => li.classList.toggle("done", stepDone(Number(li.dataset.step))));
}

async function finishSetup(done) {
  try {
    await api("POST", "/api/setup", { done });
    me.setup_done = done;
  } catch (e) { if (!lost(e)) toast(e.message, true); return; }
  if (done) { guideStep = null; houseDrawn = false; location.hash = "apercu"; enterShell(); }
  else enterGuide(firstStep());
}

$("#guide-prev").addEventListener("click", () => showStep(Math.max(1, guideStep - 1)));
$("#guide-later").addEventListener("click", () => showStep(guideStep + 1));
$("#guide-next").addEventListener("click", () => (guideStep === 3 ? finishSetup(true) : showStep(guideStep + 1)));
$("#guide-skip").addEventListener("click", () => finishSetup(true));
document.querySelectorAll("#stepper li").forEach((li) => li.addEventListener("click", () => showStep(Number(li.dataset.step))));

// ---------- Panneaux (guide et page) ----------

function accountPanel(inGuide) {
  const msg = h("p", { class: "form-error" });
  const save = h("button", { class: "primary", type: "submit", text: "Enregistrer" });
  const form = h("form", { class: "form-grid", autocomplete: "off", novalidate: true },
    h("label", { class: "field" }, h("span", { text: "Identifiant" }), h("input", { name: "name", autocomplete: "username", value: me.user, required: true })),
    h("label", { class: "field" }, h("span", { text: "Mot de passe actuel" }), h("input", { name: "current", type: "password", autocomplete: "current-password", required: true })),
    h("label", { class: "field" }, h("span", { text: "Nouveau mot de passe" }), h("input", { name: "password", type: "password", autocomplete: "new-password", placeholder: "10 caractères au moins", required: true })),
    h("label", { class: "field" }, h("span", { text: "Encore une fois" }), h("input", { name: "confirm", type: "password", autocomplete: "new-password", required: true })),
    h("div", { class: "full" }, msg),
    h("div", { class: "form-foot full" }, save));
  form.addEventListener("submit", async (ev) => {
    ev.preventDefault();
    const f = form.elements;
    msg.textContent = "";
    if (f.password.value !== f.confirm.value) { msg.textContent = "Les deux saisies du nouveau mot de passe diffèrent."; f.confirm.focus(); return; }
    busy(save, true);
    try {
      const r = await api("POST", "/api/auth/credentials", { current: f.current.value, name: f.name.value, password: f.password.value });
      for (const k of ["current", "password", "confirm"]) f[k].value = "";
      toast(`Mot de passe enregistré pour « ${r.user} ». Tes autres sessions sont fermées.`);
      await loadMe();
      if (inGuide) { updateGuideNav(); setTimeout(() => showStep(2), 500); } else refreshChrome();
    } catch (e) {
      if (!lost(e)) msg.textContent = e.message;
    } finally {
      busy(save, false);
    }
  });
  const state = me.default_credentials ? h("span", { class: "state crit", text: "admin / admin" }) : h("span", { class: "state ok", text: "Personnel" });
  if (inGuide) return h("section", { class: "panel" }, form);
  return h("section", { class: "panel" },
    h("div", { class: "panel-row" }, h("div", { class: "grow" }, h("h2", { text: "Identifiant et mot de passe" }),
      h("p", { class: "muted", text: "10 caractères au moins. Le changer ferme toutes tes autres sessions (client de bureau, téléphone, autres navigateurs)." })), state),
    form);
}

/** Double authentification : activation (mot de passe, QR code, code), codes de secours, désactivation. */
function mfaPanel(inGuide) {
  const panel = h("section", { class: "panel" });
  let enrol = null; // { secret, qr } pendant l'activation

  const render = () => {
    const m = me.mfa;
    const head = (title, stateEl) => inGuide ? null :
      h("div", { class: "panel-row" }, h("div", { class: "grow" }, h("h2", { text: title })), stateEl);

    if (freshCodes) {
      const list = h("ul", { class: "codes" }, freshCodes.map((c, i) => { const li = h("li", { text: c }); li.style.setProperty("--i", i); return li; }));
      fill(panel, 
        head("Double authentification", h("span", { class: "state ok", text: "Activée" })),
        h("p", {}, h("strong", { text: "Tes codes de secours. " }), h("span", { class: "muted", text: "Chacun remplace une seule fois le code de l'application, si le téléphone est perdu ou changé. Range-les hors du téléphone : ils ne seront plus affichés." })),
        list,
        h("div", { class: "form-foot" },
          h("button", { type: "button", class: "ghost", text: "Copier", on: { click: () => copy(freshCodes.join("\n")) } }),
          h("button", { type: "button", class: "ghost", text: "Télécharger (.txt)", on: { click: downloadCodes } }),
          h("button", { type: "button", class: "primary", text: "Je les ai rangés", on: { click: () => { freshCodes = null; render(); if (inGuide) { updateGuideNav(); setTimeout(() => showStep(3), 350); } else refreshChrome(); } } })));
      return;
    }

    if (m.enabled) {
      fill(panel, 
        head("Double authentification", h("span", { class: "state ok", text: "Activée" })),
        h("p", { class: "muted", text: `Depuis le ${fmtDay(m.since)}. Un code est demandé à chaque connexion par mot de passe : cette page, le client de bureau, l'application mobile. ${m.recovery_left} code(s) de secours encore valable(s).` }),
        fold("Nouveaux codes de secours", () => {
          const err = h("p", { class: "form-error" });
          const code = otp(async (v) => {
            try {
              const r = await api("POST", "/api/auth/mfa/recovery", { code: v });
              freshCodes = r.recovery;
              await loadMe();
              render();
            } catch (e) { if (!lost(e)) { err.textContent = e.message; code.bad(); } }
          });
          return [h("p", { class: "muted small", text: "Les anciens codes de secours ne vaudront plus rien. Tape le code de l'application :" }), code.el, err];
        }),
        fold("Désactiver", () => {
          const err = h("p", { class: "form-error" });
          const btn = h("button", { class: "danger", type: "submit", text: "Désactiver" });
          const form = h("form", { class: "form-grid", autocomplete: "off", novalidate: true },
            h("label", { class: "field" }, h("span", { text: "Mot de passe" }), h("input", { name: "password", type: "password", autocomplete: "current-password", required: true })),
            h("label", { class: "field" }, h("span", { text: "Code (ou code de secours)" }), h("input", { name: "code", autocomplete: "one-time-code", maxlength: 11, required: true })),
            h("div", { class: "full" }, err),
            h("div", { class: "form-foot full" }, btn));
          form.addEventListener("submit", async (ev) => {
            ev.preventDefault();
            err.textContent = "";
            const ok = await ask({ title: "Désactiver la double authentification ?", text: "Ce compte sera de nouveau refusé depuis Internet, et ses sessions ne serviront plus que depuis ton réseau.", ok: "Désactiver", danger: true });
            if (!ok) return;
            busy(btn, true);
            try {
              await api("POST", "/api/auth/mfa/disable", { password: form.elements.password.value, code: form.elements.code.value });
              toast("Double authentification désactivée.");
              await loadMe();
              render();
              refreshChrome();
            } catch (e) { if (!lost(e)) err.textContent = e.message; } finally { busy(btn, false); }
          });
          return [h("p", { class: "muted small", text: "Ce compte sera refusé depuis Internet tant qu'elle n'est pas réactivée." }), form];
        }));
      return;
    }

    if (enrol) {
      const err = h("p", { class: "form-error" });
      const code = otp(async (v) => {
        err.textContent = "";
        try {
          const r = await api("POST", "/api/auth/mfa/confirm", { code: v });
          enrol = null;
          freshCodes = r.recovery;
          await loadMe();
          toast("Double authentification activée.");
          render();
        } catch (e) { if (!lost(e)) { err.textContent = e.message; code.bad(); } }
      });
      fill(panel, 
        head("Double authentification", h("span", { class: "state warn", text: "En cours" })),
        h("div", { class: "enrol" },
          h("img", { class: "qr", src: enrol.qr, alt: "QR code à scanner avec l'application", width: 200, height: 200 }),
          h("div", {},
            h("ol", { class: "howto" },
              h("li", { text: "Dans l'application (Aegis, 2FAS, Google Authenticator, Bitwarden…), ajoute un compte en scannant ce QR code." }),
              h("li", {}, "Pas de caméra ? Saisis cette clé à la main :", h("br"), h("span", { class: "key", text: enrol.secret.match(/.{1,4}/g).join(" ") })),
              h("li", { text: "Tape le code à 6 chiffres qu'elle affiche :" })),
            code.el, err,
            h("button", { type: "button", class: "link", text: "Annuler", on: { click: () => { enrol = null; render(); } } }))));
      setTimeout(() => code.focus(), 80);
      return;
    }

    const err = h("p", { class: "form-error" });
    const btn = h("button", { class: "primary", type: "submit", text: "Activer" });
    const form = h("form", { class: "form-grid", autocomplete: "off", novalidate: true },
      h("label", { class: "field" }, h("span", { text: "Ton mot de passe, pour confirmer" }), h("input", { name: "password", type: "password", autocomplete: "current-password", required: true })),
      h("div", { class: "full" }, err),
      h("div", { class: "form-foot full" }, btn));
    form.addEventListener("submit", async (ev) => {
      ev.preventDefault();
      err.textContent = "";
      busy(btn, true);
      try {
        enrol = await api("POST", "/api/auth/mfa/start", { password: form.elements.password.value });
        render();
      } catch (e) { if (!lost(e)) err.textContent = e.message; } finally { busy(btn, false); }
    });
    fill(panel, 
      head("Double authentification", h("span", { class: "state warn", text: "Pas activée" })),
      inGuide ? null : h("p", { class: "muted", text: "En plus du mot de passe, un code de 6 chiffres donné par une application de ton téléphone : Aegis ou 2FAS (libres), Google Authenticator, Microsoft Authenticator, Bitwarden… Sans elle, ce compte est refusé depuis Internet." }),
      form);
  };
  render();
  return panel;
}

function downloadCodes() {
  const host = (me.server && me.server.host) || "serveur";
  const text = `Codes de secours HomeSmart (${me.user} sur ${host})\nChacun remplace une seule fois le code de l'application de double authentification.\n\n${freshCodes.join("\n")}\n`;
  const a = h("a", { href: URL.createObjectURL(new Blob([text], { type: "text/plain" })), download: `homesmart-codes-de-secours-${me.user}.txt` });
  document.body.append(a);
  a.click();
  setTimeout(() => { URL.revokeObjectURL(a.href); a.remove(); }, 1000);
}

/** Partie repliable, ouverte et fermée en douceur. */
function fold(title, content) {
  const id = `fold-${Math.random().toString(36).slice(2)}`;
  const box = h("div", { class: "fold", id });
  const inner = h("div", {}, h("div", { class: "fold-inner" }));
  box.append(inner);
  let built = false;
  const btn = h("button", { type: "button", class: "disclosure", "aria-expanded": "false", "aria-controls": id, text: title });
  btn.addEventListener("click", () => {
    const open = btn.getAttribute("aria-expanded") !== "true";
    if (open && !built) { inner.firstChild.append(...[].concat(content())); built = true; }
    btn.setAttribute("aria-expanded", String(open));
    box.classList.toggle("open", open);
    if (open) setTimeout(() => { const i = box.querySelector("input"); if (i) i.focus(); }, 200);
  });
  return [btn, box];
}

function accessPanel(inGuide) {
  if (!access) return h("section", { class: "panel" }, h("p", { class: "muted", text: "Réservé au droit « Sécurité »." }));
  const a = access;
  const err = h("p", { class: "form-error" });
  const save = h("button", { class: "primary", type: "submit", text: "Enregistrer" });
  const form = h("form", { class: "form-grid", autocomplete: "off", novalidate: true },
    h("label", { class: "field" }, h("span", { text: "Adresse publique" }), h("input", { name: "public_url", placeholder: "https://maison.exemple.fr", value: a.public_url || "" })),
    h("label", { class: "field" }, h("span", { text: "Proxys de confiance" }), h("input", { name: "trusted_proxies", placeholder: "127.0.0.1, ::1", value: a.trusted_proxies.join(", ") })),
    h("p", { class: "faint small full", text: "L'adresse publique est celle qu'on tape depuis Internet (nginx, Apache, ou l'accès direct) ; vide, la maison n'est prévue que pour ton réseau. Les proxys de confiance sont les seuls dont on croit l'adresse du client qu'ils transmettent. Pris en compte tout de suite." }),
    h("div", { class: "full" }, err),
    h("div", { class: "form-foot full" }, save));
  form.addEventListener("submit", async (ev) => {
    ev.preventDefault();
    err.textContent = "";
    busy(save, true);
    try {
      const f = form.elements;
      const proxies = f.trusted_proxies.value.split(/[\s,;]+/).filter(Boolean);
      const body = { public_url: f.public_url.value, trusted_proxies: proxies };
      // Les proxys de confiance décident de qui est « à la maison » : mot de passe (et code) exigés.
      const same = proxies.length === a.trusted_proxies.length && proxies.every((p) => a.trusted_proxies.includes(p));
      if (!same) {
        const who = await confirmIdentity({
          title: "Changer les proxys de confiance ?",
          text: "Un proxy de confiance peut faire passer ses clients pour ta maison. Confirme que c'est bien toi.",
        });
        if (!who) return;
        Object.assign(body, who);
      }
      await api("POST", "/api/settings/access", body);
      await loadAccess();
      toast(access.public_url ? `Adresse publique : ${access.public_url}` : "Adresse publique retirée : réseau local seulement.");
      const fresh = accessPanel(inGuide);
      wrap.replaceWith(fresh);
      if (!inGuide) refreshChrome();
    } catch (e) { if (!lost(e)) err.textContent = e.message; } finally { busy(save, false); }
  });
  const cert = a.public_certificate;
  const until = cert && cert.until ? new Date(cert.until) : null;
  const certText = !cert ? "" : cert.error ? `pas servi : ${cert.error}`
    : until && until < new Date() ? `expiré depuis le ${until.toLocaleDateString("fr-FR")} : son renouvellement a échoué`
      : `reconnu${until ? `, valable jusqu'au ${until.toLocaleDateString("fr-FR")}` : ""} ; renouvelé tout seul`;
  const props = h("dl", { class: "props" },
    h("dt", { text: "Écoute (HTTPS seul)" }), h("dd", { text: a.listen.join(", ") }),
    h("dt", { text: "Certificat du serveur" }), h("dd", { text: a.tls_mode === "auto" ? "auto-signé, épinglé par les clients et par le proxy" : "fourni par fichiers" }),
    cert ? h("dt", { text: "Certificat de l'adresse publique" }) : null,
    cert ? h("dd", { text: certText }) : null,
    h("dt", { text: "Cette page" }), h("dd", { text: a.via_proxy && !a.client_ip ? "vue à travers un proxy de confiance qui ne donne pas ton adresse : traitée comme Internet" : a.via_proxy ? `vue à travers un proxy de confiance (ton adresse : ${a.client_ip}${a.client_local ? ", réseau de la maison" : ", Internet"})` : `vue directement, depuis ${a.client_ip}${a.client_local ? " (réseau de la maison)" : " (Internet)"}` }));
  // Adresses privées traitées comme Internet : la box qui réécrit les adresses, un proxy non déclaré.
  const outside = (a.outside || []).length
    ? h("div", { class: "banner warn" }, h("span", { class: "grow" },
      h("strong", { text: "Adresses du réseau traitées comme Internet" }),
      h("ul", { class: "plain" }, a.outside.map((n) => h("li", { text: `${n.ip} : ${n.reason}, ${ago(n.last)}` }))),
      "Double authentification exigée, admin/admin refusé depuis ces adresses.",
      a.outside.some((n) => n.declare) ? " Si le proxy non déclaré est le tien, ajoute-le aux proxys de confiance." : ""))
    : null;
  const wrap = h("div", {},
    h("section", { class: "panel" }, inGuide ? null : h("h2", { text: "Ce qui protège l'accès" }), checkList(false)),
    h("section", { class: "panel" }, h("h2", { text: "Réglages" }), outside, props, h("div", { class: "fold-inner" }), form,
      h("p", { class: "faint small", text: inGuide
        ? "L'écoute et le certificat du serveur se règlent ensuite dans la section Réseau. L'accès depuis Internet (direct, nginx ou Apache), le domaine et Let's Encrypt : relance « sudo ./install.sh » sur le serveur, il propose de reconfigurer."
        : "L'accès depuis Internet (direct, nginx ou Apache), le domaine, Let's Encrypt et le pare-feu : relance « sudo ./install.sh » sur le serveur, il propose de reconfigurer. L'écoute et le certificat se règlent juste en dessous." })));
  return wrap;
}

// ---------- Page normale : menu, bandeaux, vues ----------

function enterShell() {
  showOnly("#shell");
  document.querySelectorAll("#nav a[data-sec]").forEach((a) => (a.hidden = !canSecurity()));
  $("#who").textContent = me.user;
  $("#avatar").textContent = me.user.slice(0, 1).toUpperCase();
  $("#host").textContent = me.server && me.server.host ? me.server.host : "";
  route();
}

function refreshChrome() {
  const banners = $("#banners");
  banners.replaceChildren();
  if (me.default_credentials) {
    banners.append(h("div", { class: "banner crit" },
      h("span", { class: "grow" }, h("strong", { text: "admin / admin ouvre encore tout" }), "N'importe qui sur ton réseau peut prendre la main. Choisis ton mot de passe."),
      h("button", { type: "button", class: "ghost", text: "Changer", on: { click: () => (location.hash = "compte") } })));
  } else if (!me.mfa.enabled) {
    banners.append(h("div", { class: "banner warn" },
      h("span", { class: "grow" }, h("strong", { text: "Double authentification pas activée" }), "Ce compte est refusé depuis Internet tant qu'elle ne l'est pas."),
      h("button", { type: "button", class: "ghost", text: "Activer", on: { click: () => (location.hash = "compte") } })));
  }
  const pending = me.default_credentials || !me.mfa.enabled;
  const link = $('#nav a[data-view="compte"]');
  const badge = link.querySelector(".badge");
  if (pending && !badge) link.append(h("span", { class: "badge", "aria-label": "à faire" }));
  if (!pending && badge) badge.remove();
}

const VIEWS = { apercu: viewOverview, compte: viewAccount, acces: viewAccess, sessions: viewSessions, connexions: viewLog, serveur: viewServer };
let currentView = null;
let refreshView = null;

function viewName() {
  const name = location.hash.replace("#", "");
  return !VIEWS[name] || (["acces", "connexions", "serveur"].includes(name) && !canSecurity()) ? "apercu" : name;
}

function route() {
  const name = viewName();
  if ($("#shell").hidden) return;
  refreshChrome();
  document.querySelectorAll("#nav a").forEach((a) => a.classList.toggle("active", a.dataset.view === name));
  moveInk();
  const view = $("#view");
  refreshView = null;
  const content = VIEWS[name]();
  view.replaceChildren(...[].concat(content));
  if (!reduceMotion && currentView !== name) { view.classList.remove("enter"); void view.offsetWidth; view.classList.add("enter"); }
  currentView = name;
  window.scrollTo({ top: 0 });
}

function moveInk() {
  const ink = $("#nav-ink");
  const a = $("#nav a.active");
  if (!a) { ink.style.opacity = "0"; return; }
  const horizontal = getComputedStyle($("#nav")).flexDirection === "row";
  ink.style.opacity = "1";
  if (horizontal) {
    ink.style.top = "0"; ink.style.bottom = "0"; ink.style.height = "auto"; ink.style.right = "auto";
    ink.style.width = `${a.offsetWidth}px`;
    ink.style.transform = `translateX(${a.offsetLeft}px)`;
    // Téléphone : la barre défile jusqu'à l'onglet ouvert.
    $("#nav").scrollLeft = a.offsetLeft + a.offsetWidth / 2 - $("#nav").clientWidth / 2;
  } else {
    ink.style.width = ""; ink.style.right = "0"; ink.style.bottom = "";
    ink.style.height = `${a.offsetHeight}px`;
    ink.style.transform = `translateY(${a.offsetTop}px)`;
  }
}

// La vue est déjà affichée quand le changement d'adresse vient du script lui-même.
window.addEventListener("hashchange", () => { if (viewName() !== currentView) route(); });
window.addEventListener("resize", moveInk);

function head(title, lede) {
  return h("div", { class: "view-head" }, h("h1", { text: title }), lede ? h("p", { class: "muted", text: lede }) : null);
}

function viewOverview() {
  const list = checks();
  const todo = list.filter((c) => c.ok === false && !c.neutral);
  const say = todo.length === 0
    ? ["Ta maison est bien gardée.", access && access.public_url ? `Elle est joignable depuis Internet par ${access.public_url}, et seulement avec ton mot de passe et ton téléphone.` : "Elle n'est ouverte qu'à ton réseau, à ton mot de passe et à ton téléphone."]
    : todo.length === 1
      ? ["Encore un réglage et la maison est bien gardée.", `Il manque : ${todo[0].title.toLowerCase()}.`]
      : [`Encore ${todo.length} réglages pour bien garder la maison.`, "Chaque trait orange de la maison en est un : touche-le dans la liste pour t'en occuper."];
  const animate = !houseDrawn && !reduceMotion;
  houseDrawn = true;
  const tiles = h("div", { class: "tiles" });
  const fillTiles = async () => {
    const out = [];
    out.push(h("div", { class: "tile" }, h("small", { text: "Serveur" }), h("strong", { text: me.server ? me.server.host || "HomeSmart" : "HomeSmart" }), h("small", { text: me.server ? `HomeSmart ${me.server.version}${me.server.demo ? ", démonstration" : ""}` : "" })));
    try {
      const sessions = await api("GET", "/api/auth/sessions");
      out.push(h("div", { class: "tile" }, h("small", { text: "Sessions ouvertes" }), h("strong", { text: String(sessions.length) }), h("small", { text: sessions.length > 1 ? "toi compris" : "la tienne" })));
    } catch (e) { if (lost(e)) return; }
    if (canSecurity()) {
      try {
        const conns = await api("GET", "/api/connections?limit=500&failures_only=true");
        const day = conns.filter((r) => Date.now() - new Date(r.at).getTime() < 86400000).length;
        const t = h("div", { class: `tile${day ? " alert" : ""}`, tabindex: 0 }, h("small", { text: "Échecs de connexion, 24 h" }), h("strong", { text: String(day) }), h("small", { text: day ? "voir le journal" : "aucun" }));
        if (day) { t.addEventListener("click", () => (location.hash = "connexions")); t.style.cursor = "pointer"; }
        out.push(t);
      } catch (e) { if (lost(e)) return; }
    }
    tiles.replaceChildren(...out);
  };
  fillTiles();
  refreshView = fillTiles;
  return [
    h("div", { class: "overview" }, house(animate),
      h("div", { class: "overview-say" }, h("h1", { text: say[0] }), h("p", { class: "muted", text: say[1] }), checkList(true, animate ? 0.4 : undefined))),
    tiles,
  ];
}

function viewAccount() {
  return [head("Mon compte", "Ton identifiant, ton mot de passe et ce qui les protège."), accountPanel(false), mfaPanel(false)];
}

function viewAccess() {
  return [head("Réseau et accès Internet", "Comment la maison est joignable, et par qui on passe pour y arriver."), accessPanel(false), access ? networkPanel() : null].filter(Boolean);
}

/** Écoute et certificat : décidés à l'installation, changés ici, appliqués par un redémarrage. */
function networkPanel() {
  const a = access;
  const addrs = a.listen.map((x) => ({ host: x.replace(/:\d+$/, "").replace(/^\[|\]$/g, ""), port: Number(x.split(":").pop()) }));
  const port0 = addrs.length ? addrs[0].port : 8130;
  const isAll = addrs.every((x) => x.host === "0.0.0.0" || x.host === "::");
  const isLocal = addrs.every((x) => x.host === "127.0.0.1" || x.host === "::1");
  const mode0 = isAll ? "all" : isLocal ? "local" : "custom";
  const proxy = a.proxy;
  const radio = (name, value, checked, title, sub, extra) => h("label", { class: "choice" },
    h("input", { type: "radio", name, value, checked: checked || undefined }),
    h("span", { class: "choice-txt" }, h("strong", { text: title }), h("small", { text: sub }), extra || null));
  const custom = h("input", { name: "custom", placeholder: "192.168.1.10:8130, 127.0.0.1:8130", value: mode0 === "custom" ? a.listen.join(", ") : "" });
  const port = h("input", { name: "port", type: "number", min: 1, max: 65535, value: port0, disabled: proxy ? true : undefined });
  const certPath = h("input", { name: "cert", placeholder: "/etc/homesmart/tls/fullchain.pem", value: a.tls.mode === "files" ? a.tls.cert : "" });
  const keyPath = h("input", { name: "key", placeholder: "/etc/homesmart/tls/privkey.pem", value: a.tls.mode === "files" ? a.tls.key : "" });
  const err = h("p", { class: "form-error" });
  const apply = h("button", { class: "primary", type: "submit", text: "Appliquer et redémarrer" });
  const form = h("form", { autocomplete: "off", novalidate: true },
    h("h3", { class: "sub", text: "Écoute" }),
    h("div", { class: "choices" },
      radio("listen", "all", mode0 === "all", "Tout le réseau", proxy ? `Tes appareils en direct sur le port ${port0}, et ${proxy.name}` : `Tes appareils te joignent en direct, https://<cette machine>:${port0}`),
      radio("listen", "local", mode0 === "local", "Cette machine seulement", proxy ? `Seul ${proxy.name} joint le serveur : tout passe par ${a.public_url || "l'adresse publique"}` : "Rien ne joint le serveur hors de cette machine, sauf un proxy que tu y fais tourner"),
      radio("listen", "custom", mode0 === "custom", "Adresses précises", "Une ou plusieurs adresses de cette machine, avec leur port", custom)),
    h("label", { class: "field narrow" }, h("span", { text: "Port" }), port),
    proxy ? h("p", { class: "faint small", text: `${proxy.name} envoie vers 127.0.0.1:${proxy.port} : le port reste ${proxy.port}. Pour en changer, relance install.sh, qui refait aussi ${proxy.name}.` }) : null,
    h("h3", { class: "sub", text: "Certificat du serveur" }),
    h("div", { class: "choices" },
      radio("tls", "auto", a.tls.mode !== "files", "Auto-signé", "Créé par le serveur et épinglé par tes clients ; son empreinte ne change pas"),
      radio("tls", "files", a.tls.mode === "files", "Mes fichiers", "Une chaîne complète et sa clé privée (PEM), lisibles par l'utilisateur homesmart",
        h("span", { class: "pair" }, certPath, keyPath))),
    err,
    h("div", { class: "form-foot" },
      a.network_from_page ? h("button", { type: "button", class: "ghost", text: "Revenir à ceux de l'installation", on: { click: () => submit(true) } }) : null,
      apply));
  const sync = () => {
    const f = form.elements;
    custom.disabled = f.listen.value !== "custom";
    certPath.disabled = keyPath.disabled = f.tls.value !== "files";
    if (f.listen.value === "custom") port.disabled = true; else port.disabled = !!proxy;
  };
  form.addEventListener("change", sync);
  sync();
  const submit = async (reset) => {
    err.textContent = "";
    const f = form.elements;
    const p = Number(f.port.value);
    let listen = [];
    if (!reset) {
      if (f.listen.value === "custom") listen = f.custom.value.split(/[\s,;]+/).filter(Boolean);
      else if (!(p >= 1 && p <= 65535)) { err.textContent = "Port entre 1 et 65535."; return; }
      else listen = [f.listen.value === "all" ? `0.0.0.0:${p}` : `127.0.0.1:${p}`];
    }
    const tls = f.tls.value === "files" ? { mode: "files", cert: f.cert.value.trim(), key: f.key.value.trim() } : { mode: "auto" };
    if (!reset && tls.mode === "files" && (!tls.cert || !tls.key)) { err.textContent = "Indique le certificat et sa clé."; return; }
    const who = await confirmIdentity({
      title: reset ? "Revenir aux réglages de l'installation ?" : "Appliquer et redémarrer le serveur ?",
      text: "Le serveur redémarre : quelques secondes sans maison. Les clients se reconnectent seuls ; si le port ou le certificat change, ils te demanderont la nouvelle adresse ou de comparer la nouvelle empreinte. Confirme que c'est bien toi.",
      ok: "Redémarrer",
    });
    if (!who) return;
    busy(apply, true);
    try {
      const r = await api("POST", "/api/settings/network", { ...(reset ? { reset: true } : { listen, tls }), ...who });
      waitRestart(r.listen);
    } catch (e) { if (!lost(e)) err.textContent = e.message; busy(apply, false); }
  };
  form.addEventListener("submit", (ev) => { ev.preventDefault(); submit(false); });
  return h("section", { class: "panel" },
    h("div", { class: "panel-row" }, h("div", { class: "grow" }, h("h2", { text: "Écoute et certificat" }),
      h("p", { class: "muted", text: "Décidés à l'installation, réglables ici. Ils s'appliquent par un redémarrage du serveur, de quelques secondes." })),
      a.network_from_page ? h("span", { class: "state warn", text: "Réglés ici" }) : h("span", { class: "state idle", text: "De l'installation" })),
    form);
}

/** Attend le retour du serveur après un redémarrage, puis recharge la vue. */
function waitRestart(listen) {
  const here = Number(location.port || 443);
  const viaProxy = access && access.via_proxy;
  const served = viaProxy || listen.some((x) => Number(x.split(":").pop()) === here);
  const overlay = h("div", { class: "restarting", role: "status" },
    h("div", { class: "restarting-card" },
      svg("svg", { class: "house house-sm", viewBox: "0 0 120 110", "aria-hidden": "true" }, svg("path", { class: "seg on", d: "M10 55 L60 12 L110 55" }), svg("path", { class: "seg on", d: "M22 46 V100 H98 V46" })),
      h("h2", { text: "Le serveur redémarre…" }),
      h("p", { class: "muted", text: served ? "La page revient d'elle-même dès qu'il répond." : "Il n'écoute plus à cette adresse." }),
      served ? null : h("p", {}, "Nouvelle adresse : ", h("a", { href: `https://${location.hostname}:${listen[0].split(":").pop()}/admin`, text: `https://${location.hostname}:${listen[0].split(":").pop()}/admin` }))));
  document.body.append(overlay);
  if (!served) return;
  const until = Date.now() + 60000;
  const poll = async () => {
    await new Promise((r) => setTimeout(r, 1500));
    try {
      await loadMe();
      await loadAccess();
      overlay.classList.add("out");
      setTimeout(() => overlay.remove(), reduceMotion ? 0 : 300);
      toast("Serveur redémarré avec les nouveaux réglages.");
      route();
    } catch (e) {
      if (e.status === 401) { overlay.remove(); start(); return; }
      if (Date.now() < until) poll();
      else overlay.querySelector("p").textContent = "Il ne répond pas encore. Si l'écoute réglée était impossible, il est revenu à celle de l'installation : vérifie l'adresse.";
    }
  };
  poll();
}

function clientIcon(client) {
  const c = client || "";
  return h("span", { class: "client-ico" }, icon(/mobile/i.test(c) ? "phone" : /page web/i.test(c) ? "web" : "desktop"));
}

function viewSessions() {
  const list = h("div", { class: "list" });
  const load = async () => {
    try {
      const sessions = await api("GET", "/api/auth/sessions");
      list.replaceChildren(...sessions.map((s) => {
        const row = h("div", { class: "row" }, clientIcon(s.client),
          h("div", { class: "grow" }, h("strong", { text: s.client || "Client inconnu" }), s.current ? h("span", { class: "pill", text: "cette session" }) : null,
            h("small", { text: `${s.ip} · vue ${ago(s.last_seen)} · ouverte le ${fmtWhen(s.created)}${s.remember ? " · reste connectée" : ""}` })));
        if (!s.current) {
          const btn = h("button", { type: "button", class: "danger", text: "Fermer" });
          btn.addEventListener("click", async () => {
            const ok = await ask({ title: "Fermer cette session ?", text: `${s.client || "Ce client"} (${s.ip}) devra se reconnecter avec le mot de passe.`, ok: "Fermer la session", danger: true });
            if (!ok) return;
            busy(btn, true);
            try {
              await api("POST", "/api/auth/sessions/revoke", { id: s.id });
              row.classList.add("leaving");
              setTimeout(load, reduceMotion ? 0 : 300);
              toast("Session fermée.");
            } catch (e) { if (!lost(e)) toast(e.message, true); busy(btn, false); }
          });
          row.append(btn);
        }
        return row;
      }));
    } catch (e) { lost(e); }
  };
  load();
  refreshView = load;
  return [head("Sessions", "Chaque appareil connecté à ton compte. Fermer une session l'oblige à se reconnecter."), h("section", { class: "panel" }, list)];
}

function viewLog() {
  let failuresOnly = false;
  const user = h("input", { placeholder: "compte", "aria-label": "Filtrer par compte" });
  const ip = h("input", { placeholder: "adresse", "aria-label": "Filtrer par adresse" });
  const all = h("button", { type: "button", class: "on", text: "Tout" });
  const fails = h("button", { type: "button", text: "Échecs" });
  const body = h("tbody");
  const load = async () => {
    const q = new URLSearchParams({ limit: "500", user: user.value, ip: ip.value });
    if (failuresOnly) q.set("failures_only", "true");
    try {
      const list = await api("GET", `/api/connections?${q}`);
      body.replaceChildren(...(list.length ? list.map((r) => h("tr", { class: FAILURES.has(r.event) ? "fail" : "" },
        h("td", { class: "when", text: fmtWhen(r.at) }),
        h("td", { class: "ev", text: LABELS[r.event] || r.event }),
        h("td", { text: r.user }),
        h("td", { class: "mono", text: r.via ? `${r.ip || "inconnue"} via ${r.via}` : r.ip }),
        h("td", { class: "client", text: r.client }),
        h("td", { class: "detail muted", text: r.detail }))) : [h("tr", {}, h("td", { class: "empty", colspan: 6, text: "Rien à afficher." }))]));
    } catch (e) { lost(e); }
  };
  const pick = (f) => { failuresOnly = f; all.classList.toggle("on", !f); fails.classList.toggle("on", f); load(); };
  all.addEventListener("click", () => pick(false));
  fails.addEventListener("click", () => pick(true));
  let timer = null;
  for (const i of [user, ip]) i.addEventListener("input", () => { clearTimeout(timer); timer = setTimeout(load, 250); });
  load();
  refreshView = load;
  return [head("Connexions", "Chaque connexion, refus et blocage, avec l'adresse et le client. fail2ban lit le même journal."),
    h("section", { class: "panel" },
      h("div", { class: "toolbar" }, h("div", { class: "seg-ctrl", role: "group", "aria-label": "Événements" }, all, fails), user, ip),
      h("div", { class: "log-wrap" }, h("table", { class: "log" },
        h("thead", {}, h("tr", {}, ["Date", "Événement", "Compte", "Adresse", "Client", "Détail"].map((t) => h("th", { text: t })))), body)))];
}

/** Mises à jour : version installée, dernière release signée, installation depuis la page. */
function updatePanel() {
  const state = h("span", { class: "state idle", text: "…" });
  const body = h("div", { class: "update-body" });
  const err = h("p", { class: "form-error", role: "alert" });
  let u = null;
  const setState = (cls, text) => { state.className = `state ${cls}`; state.textContent = text; };
  const render = () => {
    if (!u) return;
    if (!u.signed) setState("idle", "Indisponibles");
    else if (u.pending) setState("warn", "Installation demandée");
    else if (u.newer) setState("warn", `${u.latest} disponible`);
    else if (u.error) setState("idle", "Pas vérifiées");
    else if (!u.checked) setState("idle", "Pas encore vérifiées");
    else setState("ok", "À jour");
    const lines = [];
    lines.push(h("p", {}, `Installée : HomeSmart ${u.current}`, u.latest ? ` · dernière release : ${u.latest}${u.published ? `, publiée le ${new Date(u.published).toLocaleDateString("fr-FR")}` : ""}` : ""));
    if (!u.signed) lines.push(h("p", { class: "muted small", text: "Ce programme a été compilé sans la clé des releases : il ne peut pas vérifier une mise à jour, donc n'en installe aucune." }));
    else if (u.error) lines.push(h("p", { class: "muted small", text: `Dernière vérification impossible : ${u.error}` }));
    else lines.push(h("p", { class: "muted small", text: `${u.checked ? `Vérifié ${ago(u.checked)}` : "Vérifié chaque jour"}. Chaque release est signée : une archive qui n'est pas signée par la clé de HomeSmart est refusée.` }));
    if (u.last) {
      lines.push(u.last.ok
        ? h("p", { class: "muted small", text: `Dernière installation, le ${fmtWhen(u.last.at)} : ${u.last.message}.` })
        : h("p", { class: "form-error", text: `Dernière installation refusée ou échouée, le ${fmtWhen(u.last.at)} : ${u.last.message}` }));
    }
    if (u.newer && u.page) lines.push(h("p", {}, h("a", { href: u.page, target: "_blank", rel: "noopener noreferrer", text: `Notes de la version ${u.latest}` })));
    if (u.how !== "page") lines.push(h("p", { class: "muted small", text: `Ici, pas d'installation depuis la page : ${u.not_from_page}.` }));
    const check = h("button", { type: "button", class: "ghost", text: "Vérifier maintenant" });
    check.addEventListener("click", async () => {
      err.textContent = "";
      busy(check, true);
      try { u = await api("POST", "/api/update/check"); render(); toast(u.newer ? `HomeSmart ${u.latest} est disponible.` : u.error ? "Vérification impossible." : "HomeSmart est à jour."); } catch (e) { if (!lost(e)) err.textContent = e.message; busy(check, false); }
    });
    const foot = h("div", { class: "form-foot" }, check);
    if (u.how === "page" && u.newer && !u.pending) {
      const install = h("button", { type: "button", class: "primary", text: `Installer ${u.latest}` });
      install.addEventListener("click", async () => {
        err.textContent = "";
        const who = await confirmIdentity({
          title: `Installer HomeSmart ${u.latest} ?`,
          text: "Le serveur télécharge la release, vérifie sa signature, l'installe puis redémarre : une à deux minutes sans maison. S'il ne repart pas, l'ancienne version revient d'elle-même. Confirme que c'est bien toi.",
          ok: "Installer",
        });
        if (!who) return;
        busy(install, true);
        try {
          const r = await api("POST", "/api/update/install", who);
          waitUpdate(r.requested);
        } catch (e) { if (!lost(e)) err.textContent = e.message; busy(install, false); }
      });
      foot.append(install);
    }
    const parts = [...lines];
    if (u.how === "page" && u.signed) {
      const signal = h("button", { type: "button", class: u.auto ? "" : "on", text: "Me prévenir" });
      const auto = h("button", { type: "button", class: u.auto ? "on" : "", text: "Installer la nuit" });
      const pick = async (enabled) => {
        if (enabled === u.auto) return;
        err.textContent = "";
        let who = {};
        if (enabled) {
          who = await confirmIdentity({
            title: "Installer les mises à jour automatiquement ?",
            text: "Chaque nouvelle release signée sera installée seule, entre 3 h et 5 h, avec retour à l'ancienne version si la nouvelle ne démarre pas. Tout est noté au journal. Confirme que c'est bien toi.",
            ok: "Activer",
          });
          if (!who) return;
        }
        try { u = await api("POST", "/api/update/auto", { enabled, ...who }); render(); toast(enabled ? "Mises à jour installées automatiquement la nuit." : "Les nouvelles versions seront seulement signalées."); } catch (e) { if (!lost(e)) err.textContent = e.message; }
      };
      signal.addEventListener("click", () => pick(false));
      auto.addEventListener("click", () => pick(true));
      parts.push(h("div", { class: "update-auto" }, h("span", { class: "muted small", text: "Nouvelles versions" }),
        h("div", { class: "seg-ctrl", role: "group", "aria-label": "Nouvelles versions" }, signal, auto)));
    }
    body.replaceChildren(...parts, err, foot);
  };
  const load = async () => { try { u = await api("GET", "/api/update"); render(); } catch (e) { lost(e); } };
  load();
  return h("section", { class: "panel" },
    h("div", { class: "panel-row" }, h("div", { class: "grow" }, h("h2", { text: "Mises à jour" }),
      h("p", { class: "muted", text: "Les nouvelles versions viennent des releases de HomeSmart sur GitHub, signées." })), state),
    body);
}

/** Attend la fin d'une mise à jour (le serveur redémarre sur la nouvelle version). */
function waitUpdate(target) {
  const started = Date.now();
  const text = h("p", { class: "muted", text: "Téléchargement, vérification de la signature, installation puis redémarrage. La page revient d'elle-même." });
  const overlay = h("div", { class: "restarting", role: "status" },
    h("div", { class: "restarting-card" },
      svg("svg", { class: "house house-sm", viewBox: "0 0 120 110", "aria-hidden": "true" }, svg("path", { class: "seg on", d: "M10 55 L60 12 L110 55" }), svg("path", { class: "seg on", d: "M22 46 V100 H98 V46" })),
      h("h2", { text: `Mise à jour vers HomeSmart ${target}…` }), text));
  document.body.append(overlay);
  const close = () => { overlay.classList.add("out"); setTimeout(() => overlay.remove(), reduceMotion ? 0 : 300); };
  const poll = async () => {
    await new Promise((r) => setTimeout(r, 3000));
    try {
      const u = await api("GET", "/api/update");
      // Nouvelle version : la page se recharge pour prendre le script et le style qu'elle sert.
      if (u.current === target) { sessionStorage.setItem("hs-updated", target); location.reload(); return; }
      if (u.last && Date.parse(u.last.at) >= started - 5000 && !u.pending) {
        close();
        toast(u.last.ok ? u.last.message : `Mise à jour non installée : ${u.last.message}`, !u.last.ok);
        route();
        return;
      }
      if (u.pending && Date.now() - started > 120000) {
        text.textContent = "Le service de mise à jour n'a pas pris la demande. Sur le serveur : « sudo homesmart-admin update », ou relance le script d'installation pour l'installer.";
        return;
      }
    } catch (e) {
      if (e.status === 401) { overlay.remove(); start(); return; }
    }
    if (Date.now() - started < 6 * 60000) poll();
    else text.textContent = "Toujours pas de réponse. Sur le serveur : « journalctl -u homesmart-update -u homesmart » dit où il en est.";
  };
  poll();
}

function viewServer() {
  const dl = h("dl", { class: "props" });
  (async () => {
    try {
      const i = (security = await api("GET", "/api/security"));
      const row = (k, v) => dl.append(h("dt", { text: k }), h("dd", {}, v));
      row("Machine", `${i.host} · HomeSmart ${i.version}${i.demo ? " (démonstration)" : ""}`);
      row("Écoute (HTTPS seul)", i.listen.join(", "));
      row("Certificat", i.tls_mode === "auto" ? "auto-signé" : "fourni par fichiers (Let's Encrypt…)");
      row("Empreinte SHA-256", h("div", { class: "copy-line" }, h("span", { class: "mono", text: i.fingerprint }), h("button", { type: "button", class: "ghost copy", text: "Copier", on: { click: () => copy(i.fingerprint) } })));
      row("Secrets au repos", i.at_rest);
      row("Proxys de confiance", i.trusted_proxies.join(", ") || "aucun");
      row("Adresse publique", i.public_url || "aucune");
      row("Réglages", h("span", { class: "mono", text: i.settings_file }));
      row("Journal des connexions", h("span", { class: "mono", text: i.connections_log }));
    } catch (e) { lost(e); }
  })();
  return [head("Serveur", "La machine, son certificat, ses mises à jour et où vivent ses réglages."),
    h("section", { class: "panel" }, dl),
    updatePanel(),
    h("section", { class: "panel" }, h("div", { class: "panel-row" },
      h("div", { class: "grow" }, h("h2", { text: "Première configuration" }), h("p", { class: "muted small", text: "Le guide en trois étapes : mot de passe, double authentification, accès depuis Internet." })),
      h("button", { type: "button", class: "ghost", text: "Revoir le guide", on: { click: () => finishSetup(false) } })))];
}

$("#logout").addEventListener("click", async () => {
  try { await api("POST", "/api/auth/logout"); } catch (_) { /* déjà fermée */ }
  location.hash = "";
  showLogin();
});

setInterval(() => { if (me && guideStep === null && refreshView && !document.hidden) refreshView(); }, 15000);
start();
{
  const updated = sessionStorage.getItem("hs-updated");
  if (updated) { sessionStorage.removeItem("hs-updated"); toast(`HomeSmart ${updated} installé.`); }
}
