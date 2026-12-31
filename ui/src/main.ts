import { mount } from "svelte";
import "./app.css";
import App from "./App.svelte";
import { capturePairingLink, watchRemote } from "./lib/remoteState.svelte";
import { initTheme } from "./lib/theme.svelte";

// Apply theme before mounting so there is no flash on load (CSP-safe: no inline script).
initTheme();

// A pairing link (…#pair=…) opened on this device: take it out of the address bar first.
capturePairingLink();
watchRemote();

mount(App, { target: document.getElementById("app")! });

// Offline app shell (the API is never cached). Relative: the web app lives in a subfolder.
if ("serviceWorker" in navigator && import.meta.env.PROD) {
  navigator.serviceWorker.register(`${import.meta.env.BASE_URL}sw.js`).catch(() => {});
}
