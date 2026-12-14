import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// `base: "./"` keeps asset URLs relative, so the build works from a
// GitHub Pages sub-path such as https://you.github.io/glassdb/.
export default defineConfig({
  base: "./",
  plugins: [react()],
});
