// SPDX-License-Identifier: AGPL-3.0-or-later

import { fileURLToPath } from "node:url";
import { defineConfig, type ProxyOptions } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { tanstackRouter } from "@tanstack/router-plugin/vite";
import { paraglideVitePlugin } from "@inlang/paraglide-js";
import Icons from "unplugin-icons/vite";

const apiTarget = process.env.SORAMUX_DEV_API_TARGET ?? "http://127.0.0.1:17443";
const devPort = Number(process.env.SORAMUX_DEV_WEB_PORT ?? 5173);

function createDaemonProxy(ws = false): ProxyOptions {
  return {
    target: apiTarget,
    changeOrigin: true,
    ws,
    configure(proxy) {
      // soramuxd's WebGuard enforces exact Host + Origin matching its own loopback port.
      // Vite binds loopback-only in dev and rewrites Origin to match the proxied target,
      // while bearer-token authentication remains enforced end-to-end by soramuxd.
      proxy.on("proxyReq", (proxyReq) => {
        if (proxyReq.getHeader("origin") !== undefined) {
          proxyReq.setHeader("origin", apiTarget);
        }
      });
      proxy.on("proxyReqWs", (proxyReq) => {
        if (proxyReq.getHeader("origin") !== undefined) {
          proxyReq.setHeader("origin", apiTarget);
        }
      });
    },
  };
}

export default defineConfig({
  resolve: {
    alias: {
      "@": fileURLToPath(new URL("./src", import.meta.url)),
    },
  },
  plugins: [
    paraglideVitePlugin({
      project: "./project.inlang",
      outdir: "./src/paraglide",
      strategy: ["localStorage", "globalVariable", "preferredLanguage", "baseLocale"],
      localStorageKey: "soramux.locale",
      emitTsDeclarations: true,
      emitGitIgnore: true,
      emitPrettierIgnore: true,
      emitReadme: false,
      outputStructure: "locale-modules",
    }),
    tanstackRouter({
      target: "react",
      autoCodeSplitting: true,
      routesDirectory: "./src/routes",
      generatedRouteTree: "./src/route-tree.gen.ts",
      routeFileIgnorePattern: "_modules",
    }),
    react(),
    Icons({
      compiler: "jsx",
      jsx: "react",
    }),
    tailwindcss(),
  ],
  server: {
    host: "127.0.0.1",
    port: Number.isFinite(devPort) ? devPort : 5173,
    strictPort: true,
    proxy: {
      "/soramux.": createDaemonProxy(false),
      "/ws/pty": createDaemonProxy(true),
    },
  },
});
