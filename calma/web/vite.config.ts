import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

// The bundle is embedded into the Rust binary (`rust-embed`) and served from
// arbitrary routes. The asset paths therefore have to be absolute: with a
// relative base (`base: "./"`) the browser resolves `./assets/index.js`
// against the current document URL, so a deep link such as `/dashboards/123`
// would request `/dashboards/assets/index.js` — the SPA fallback answers it
// with `index.html`, the module script fails to parse and the page stays
// blank. Absolute paths (`base: "/"`) resolve to `/assets/index.js` from
// every client route.
export default defineConfig({
  base: "/",
  plugins: [react(), tailwindcss()],
  build: {
    outDir: "dist",
    assetsDir: "assets",
    emptyOutDir: true,
    // Deterministic, content-hashed asset names.
    sourcemap: false,
  },
});
