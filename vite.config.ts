import { defineConfig } from "vite-plus";

export default defineConfig({
  fmt: {
    // Generated modules are checked byte-for-byte by `effql check`, so the formatter leaves them alone.
    ignorePatterns: [
      "dist/**",
      "node_modules/**",
      ".pnpm-store/**",
      "target/**",
      "**/generated/**",
    ],
  },
  lint: {
    ignorePatterns: ["dist/**", "node_modules/**", ".pnpm-store/**", "target/**"],
    options: { typeAware: true, typeCheck: true },
  },
  run: {
    cache: true,
  },
});
