import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

const host = process.env.TAURI_DEV_HOST;

// https://v2.tauri.app/start/frontend/vite/
export default defineConfig({
  plugins: [react(), tailwindcss()],
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    host: host || false,
    hmr: host ? { protocol: "ws", host, port: 1421 } : undefined,
    watch: { ignored: ["**/crates/**", "**/target/**"] },
  },
  envPrefix: ["VITE_", "TAURI_ENV_*"],
  build: {
    target: process.env.TAURI_ENV_PLATFORM === "windows" ? "chrome105" : "safari15",
    minify: process.env.TAURI_ENV_DEBUG ? false : "oxc",
    sourcemap: !!process.env.TAURI_ENV_DEBUG,
    // Libraries in chunks of their own (they change less often than the app);
    // rarely opened tabs are loaded on first use (see EditorPane).
    chunkSizeWarningLimit: 800,
    rolldownOptions: {
      output: {
        // A higher priority claims its modules first. Without it a group would
        // also take the libraries it imports (the grid group would swallow React).
        codeSplitting: {
          groups: [
            { name: "react", test: /[\\/]node_modules[\\/](react|react-dom|scheduler)[\\/]/, priority: 3 },
            { name: "codemirror", test: /[\\/]node_modules[\\/](@codemirror|@lezer|style-mod|w3c-keyname|crelt)[\\/]/, priority: 2 },
            { name: "grid", test: /[\\/]node_modules[\\/]@glideapps[\\/]/, priority: 2 },
            {
              name: "vendor",
              // sql-formatter and the Vim keys (@replit, sqlEditorSetup's loadVim)
              // are loaded on first use, so they stay out of the vendor chunk.
              test: (id) => /[\\/]node_modules[\\/]/.test(id) && !/[\\/]node_modules[\\/](sql-formatter|@replit)[\\/]/.test(id),
              priority: 1,
            },
          ],
        },
      },
    },
  },
  test: {
    projects: [
      // Pure logic: no DOM.
      { extends: true, test: { name: "unit", environment: "node", include: ["src/**/*.test.ts"] } },
      // Components: rendered with Testing Library in jsdom. The Windows CI runner is
      // several times slower, and a file's first test also pays for loading its
      // components (SessionBot's took 5.2 s there, 0.6 s on a Mac): 15 s, not 5.
      {
        extends: true,
        test: { name: "dom", environment: "jsdom", include: ["src/**/*.test.tsx"], setupFiles: ["src/test/setup.ts"], testTimeout: 15_000 },
      },
    ],
  },
});
