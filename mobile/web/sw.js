// Module que le navigateur garde pour HomeSmart, app fermée comprise : il affiche les alertes du
// serveur, et rouvre l'app même quand le serveur ne répond pas (dernière version reçue).
'use strict';

const CACHE = 'homesmart-app';

self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', (e) => e.waitUntil(self.clients.claim()));

// ---- Fichiers de l'app ----
// Toujours ceux du serveur s'il répond (il dit « inchangé » quand c'est le cas) : une mise à jour
// du serveur se voit tout de suite. Sinon, la copie gardée. Jamais les réponses de /api/.
self.addEventListener('fetch', (e) => {
  const url = new URL(e.request.url);
  if (e.request.method !== 'GET' || url.origin !== self.location.origin || !url.pathname.startsWith('/app/')) {
    return;
  }
  const key = url.origin + url.pathname;
  e.respondWith(
    (async () => {
      try {
        const fresh = await fetch(e.request);
        if (fresh.ok) {
          const copy = fresh.clone();
          e.waitUntil(caches.open(CACHE).then((c) => c.put(key, copy)).catch(() => {}));
        }
        return fresh;
      } catch (err) {
        const kept = await (await caches.open(CACHE)).match(key);
        if (kept) {
          return kept;
        }
        throw err;
      }
    })(),
  );
});

// ---- Alertes ----
// Le message est arrivé chiffré par le serveur de la maison ; le navigateur vient de le déchiffrer.
self.addEventListener('push', (e) => {
  let m = {};
  try {
    m = e.data.json();
  } catch (_) {
    // Message illisible : une notification est due quand même (sinon l'iPhone coupe l'abonnement).
  }
  const at = typeof m.at === 'number' ? m.at : Date.now();
  let body = typeof m.body === 'string' ? m.body : "Ouvre l'app pour voir l'alerte.";
  // Téléphone éteint ou sans réseau au moment de l'alerte : l'heure vraie est dite.
  if (Date.now() - at > 2 * 60 * 1000) {
    body = `${new Date(at).toLocaleTimeString('fr', { hour: '2-digit', minute: '2-digit' })} : ${body}`;
  }
  e.waitUntil(
    Promise.all([
      self.registration.showNotification(typeof m.title === 'string' ? m.title : 'HomeSmart', {
        body,
        tag: typeof m.tag === 'string' ? m.tag : undefined,
        timestamp: at,
        lang: 'fr',
        icon: 'icons/192.png',
        badge: 'icons/badge.png',
        requireInteraction: m.level === 'critical',
        data: { page: 'journal' },
      }),
      self.navigator.setAppBadge ? self.navigator.setAppBadge().catch(() => {}) : null,
    ]),
  );
});

self.addEventListener('notificationclick', (e) => {
  e.notification.close();
  e.waitUntil(
    (async () => {
      const pages = await self.clients.matchAll({ type: 'window', includeUncontrolled: true });
      const app = pages.find((p) => new URL(p.url).pathname.startsWith('/app/'));
      if (app) {
        await app.focus();
        app.postMessage('ouvre-journal');
      } else {
        await self.clients.openWindow('/app/?ouvre=journal');
      }
    })(),
  );
});
