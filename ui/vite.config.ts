import { defineConfig, type Plugin } from "vite";
import { svelte } from "@sveltejs/vite-plugin-svelte";

// The web app for remote devices (GitHub Pages, `npm run build:pages`) has no
// server behind it: it reaches the paired server through relays and WebRTC,
// so its policy allows WebSocket connections to relays (wss:).
// Only local E2E tests (T_ORG_LOCAL_RELAYS=1) allow ws:// to localhost relays.
const PAGES_CONNECT =
  process.env.T_ORG_LOCAL_RELAYS === "1"
    ? "'self' wss: ws://127.0.0.1:* ws://localhost:*"
    : "'self' wss:";
const PAGES_CSP =
  `default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self'; ` +
  `connect-src ${PAGES_CONNECT}; worker-src 'self'; manifest-src 'self'; media-src 'self' blob:; ` +
  `base-uri 'none'; form-action 'self'; object-src 'none'`;

function pagesCsp(): Plugin {
  return {
    name: "t-org-pages-csp",
    transformIndexHtml: (html) => html.replace("<head>", `<head>\n    <meta http-equiv="Content-Security-Policy" content="${PAGES_CSP}" />`),
  };
}

// `npm run dev` proxies the API to a local t-org server (default port 7700).
export default defineConfig(({ mode }) => {
  const pages = mode === "pages";
  return {
    plugins: [svelte(), ...(pages ? [pagesCsp()] : [])],
    // Pages serves the app from a subfolder (/t-org/): use relative paths.
    base: pages ? "./" : "/",
    server: {
      proxy: { "/api": { target: process.env.T_ORG_API ?? "http://127.0.0.1:7700", changeOrigin: false } },
    },
    build: {
      target: "es2022",
      outDir: pages ? "dist-pages" : "dist",
      assetsDir: "assets",
      sourcemap: false,
      reportCompressedSize: true,
    },
    test: { include: ["src/**/*.test.ts"] },
  };
});
