import { defineConfig } from "vite-plus";

export default defineConfig({
  pack: {
    dts: true,
    exports: {
      // Keep the published command name `effql` (tsdown would otherwise name it after the package, `cli`).
      bin: { effql: "./src/index.ts" },
    },
    deps: {
      skipNodeModulesBundle: true,
      neverBundle: ["@effql/core"],
    },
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
