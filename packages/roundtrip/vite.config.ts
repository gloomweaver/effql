import { defineConfig } from "vite-plus";

export default defineConfig({
  test: {
    // Generating with the native binary and booting Postgres connections is slow on CI.
    testTimeout: 60_000,
  },
  lint: {
    ignorePatterns: ["node_modules/**", "tests/project/generated/**"],
    options: {
      typeAware: true,
      typeCheck: true,
    },
  },
  fmt: {
    ignorePatterns: ["node_modules/**", "tests/project/generated/**"],
  },
});
