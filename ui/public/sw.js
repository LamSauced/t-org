// t-org service worker: offline app shell and push notifications. API
// responses are never cached (they're personal data and must always be fresh).
const CACHE = "t-org-shell-v2";
const SHELL = ["/", "/manifest.webmanifest", "/icon.svg", "/icon-192.png"];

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
  if (e.request.method !== "GET" || url.origin !== location.origin || url.pathname.startsWith("/api/")) return;
  if (url.pathname.startsWith("/assets/")) {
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
    e.respondWith(
      fetch(e.request)
        .then((r) => {
          if (r.ok) caches.open(CACHE).then((c) => c.put("/", r.clone()));
          return r;
        })
        .catch(() => caches.match("/")),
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
      if (wins.some((w) => w.focused && w.visibilityState === "visible")) return;
      return self.registration.showNotification(msg.title, {
        body: msg.body,
        tag: msg.tag,
        icon: "/icon-192.png",
        badge: "/icon-192.png",
        data: { url: msg.url },
      });
    }),
  );
});

self.addEventListener("notificationclick", (e) => {
  e.notification.close();
  const target = new URL(e.notification.data?.url || "/", self.location.origin);
  if (target.origin !== self.location.origin) return;
  e.waitUntil(
    self.clients.matchAll({ type: "window", includeUncontrolled: true }).then((wins) => {
      const win = wins.find((w) => new URL(w.url).origin === target.origin);
      if (win) return win.focus().then((w) => w && w.navigate(target.href));
      return self.clients.openWindow(target.href);
    }),
  );
});
