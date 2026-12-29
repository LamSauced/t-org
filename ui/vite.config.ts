import { defineConfig } from "vite";
import { svelte } from "@sveltejs/vite-plugin-svelte";

// `npm run dev` proxies the API to a local t-org server (default port 7700).
export default defineConfig({
  plugins: [svelte()],
  server: {
    proxy: { "/api": { target: process.env.T_ORG_API ?? "http://127.0.0.1:7700", changeOrigin: false } },
  },
  build: {
    target: "es2022",
    assetsDir: "assets",
    sourcemap: false,
    reportCompressedSize: true,
  },
  test: { include: ["src/**/*.test.ts"] },
});
