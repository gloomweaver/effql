import { defineConfig } from "vite-plus";

export default defineConfig({
  pack: {
    dts: true,
    // package.json maps a "source" condition to src/ for in-repo use, so keep it hand-written.
    exports: false,
  },
  lint: {
    ignorePatterns: ["dist/**", "node_modules/**", ".pnpm-store/**"],
    options: {
      typeAware: true,
      typeCheck: true,
    },
  },
  fmt: {
    ignorePatterns: ["dist/**", "node_modules/**", ".pnpm-store/**"],
  },
});
