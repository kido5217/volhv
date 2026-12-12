// Throwaway build config for the browser verification harness: real
// production chunking, separate outDir, app dist untouched.
import { defineConfig } from "vite";

export default defineConfig({
  build: {
    outDir: "dist-browser",
    emptyOutDir: true,
    rollupOptions: { input: "browser-check.html" },
  },
});
