// t-org service worker: offline app shell only. API responses are never
// cached (they're personal data and must always be fresh).
const CACHE = "t-org-shell-v1";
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
