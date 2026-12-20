import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

// The bundle is embedded into the Rust binary (`rust-embed`) and served from
// arbitrary routes, so every asset URL has to stay relative (`base: "./"`).
export default defineConfig({
  base: "./",
  plugins: [react(), tailwindcss()],
  build: {
    outDir: "dist",
    assetsDir: "assets",
    emptyOutDir: true,
    // Deterministic, content-hashed asset names.
    sourcemap: false,
  },
});
