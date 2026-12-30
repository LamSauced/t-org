// t-org service worker: offline app shell and push notifications. API
// responses are never cached (they're personal data and must always be fresh).
// Paths are relative to where the app lives: "/" when the server serves it,
// "/t-org/" for the web app on GitHub Pages.
const CACHE = "t-org-shell-v4";
const BASE = new URL(self.registration.scope);
const at = (p) => new URL(p, BASE);
const SHELL = ["", "manifest.webmanifest", "icon.svg", "icon-192.png"].map((p) => at(p).href);
const API = at("api/").pathname;
const ASSETS = at("assets/").pathname;

self.addEventListener("install", (e) => {
  e.waitUntil(caches.open(CACHE).then((c) => c.addAll(SHELL)).then(() => self.skipWaiting()));
});

self.addEventListener("activate", (e) => {
  e.waitUntil(
    caches.keys().then((keys) => Promise.all(keys.filter((k) => k !== CACHE).map((k) => caches.delete(k)))).then(() => self.clients.claim()),
  );
});

self.addEventListener("fetch", (e) => {
  const url = new URL(e.request.url);
  if (e.request.method !== "GET" || url.origin !== location.origin || url.pathname.startsWith(API)) return;
  if (url.pathname.startsWith(ASSETS)) {
    // Content-hashed: cache first.
    e.respondWith(
      caches.match(e.request).then(
        (hit) => hit || fetch(e.request).then((r) => {
          if (r.ok) caches.open(CACHE).then((c) => c.put(e.request, r.clone()));
          return r;
        }),
      ),
    );
    return;
  }
  if (e.request.mode === "navigate") {
    // Network first so updates show up; the cached shell when offline.
    // Don't cache redirected responses (e.g. /t-org -> /t-org/): browsers reject
    // serving a cached redirect to a navigate request.
    const shell = at("").href;
    e.respondWith(
      fetch(e.request)
        .then((r) => {
          if (r.ok && !r.redirected) caches.open(CACHE).then((c) => c.put(shell, r.clone()));
          return r;
        })
        .catch(() => caches.match(shell)),
    );
  }
});

// Push: {title, body, tag, url} from the server. When t-org is open and in
// front, the page shows its own toast, so skip the system notification.
self.addEventListener("push", (e) => {
  let msg = { title: "t-org", body: "", tag: "t-org", url: "/" };
  try {
    msg = { ...msg, ...e.data.json() };
  } catch {
    if (e.data) msg.body = e.data.text();
  }
  e.waitUntil(
    self.clients.matchAll({ type: "window", includeUncontrolled: true }).then((wins) => {
      if (wins.some((w) => w.url.startsWith(BASE.href) && w.focused && w.visibilityState === "visible")) return;
      return self.registration.showNotification(msg.title, {
        body: msg.body,
        tag: msg.tag,
        icon: at("icon-192.png").href,
        badge: at("icon-192.png").href,
        data: { url: msg.url },
      });
    }),
  );
});

self.addEventListener("notificationclick", (e) => {
  e.notification.close();
  // Server URLs look like "/#/calendar": resolve them inside this app's folder.
  const target = at(String(e.notification.data?.url || "/").replace(/^\//, ""));
  if (target.origin !== self.location.origin) return;
  e.waitUntil(
    self.clients.matchAll({ type: "window", includeUncontrolled: true }).then((wins) => {
      const win = wins.find((w) => w.url.startsWith(BASE.href));
      if (win) return win.focus().then((w) => w && w.navigate(target.href));
      return self.clients.openWindow(target.href);
    }),
  );
});
