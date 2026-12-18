// Prepares npm packages for publishing.
//
//   node scripts/prepare-npm.mjs check [tag]       verify Cargo, @effql/cli, @effql/testing, @effql/migrator and platform versions (and the tag) match
//   node scripts/prepare-npm.mjs stage <artifacts> copy built binaries into npm/cli-*/bin and
//                                                  add optionalDependencies to @effql/cli
//   node scripts/prepare-npm.mjs version <x.y.z>   set that version everywhere `check` looks,
//                                                  and in Cargo.lock
//
// <artifacts> holds one directory per platform key (e.g. artifacts/linux-x64/effql).
import {
  chmodSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  readFileSync,
  writeFileSync,
} from "node:fs";
import { join } from "node:path";

const root = new URL("..", import.meta.url).pathname;
const readJson = (file) => JSON.parse(readFileSync(join(root, file), "utf8"));
const writeJson = (file, value) =>
  writeFileSync(join(root, file), `${JSON.stringify(value, null, 2)}\n`);

const targets = readJson("npm/targets.json");
const cargoVersion = /\[workspace\.package\][^[]*?\nversion = "([^"]+)"/.exec(
  readFileSync(join(root, "Cargo.toml"), "utf8"),
)?.[1];

function check(tag) {
  const versions = {
    "Cargo.toml": cargoVersion,
    "packages/cli": readJson("packages/cli/package.json").version,
    "packages/testing": readJson("packages/testing/package.json").version,
    "packages/migrator": readJson("packages/migrator/package.json").version,
    ...Object.fromEntries(
      Object.keys(targets).map((key) => [
        `npm/cli-${key}`,
        readJson(`npm/cli-${key}/package.json`).version,
      ]),
    ),
  };
  if (tag !== undefined) {
    versions[`tag ${tag}`] = tag.replace(/^v/, "");
  }

  const distinct = new Set(Object.values(versions));
  if (distinct.size !== 1) {
    console.error("Version mismatch:");
    for (const [where, version] of Object.entries(versions)) {
      console.error(`  ${where}: ${version}`);
    }
    process.exit(1);
  }
  console.log(`All packages at ${cargoVersion}`);
}

function stage(artifactsDir) {
  check();
  const cli = readJson("packages/cli/package.json");
  cli.optionalDependencies = {};

  for (const key of Object.keys(targets)) {
    const exe = key.startsWith("win32") ? "effql.exe" : "effql";
    const source = join(artifactsDir, key, exe);
    if (!existsSync(source)) {
      console.error(`Missing binary for ${key}: ${source}`);
      process.exit(1);
    }
    const binDir = join(root, `npm/cli-${key}/bin`);
    mkdirSync(binDir, { recursive: true });
    copyFileSync(source, join(binDir, exe));
    chmodSync(join(binDir, exe), 0o755);
    cli.optionalDependencies[`@effql/cli-${key}`] = cargoVersion;
  }

  writeJson("packages/cli/package.json", cli);
  console.log(`Staged ${Object.keys(targets).length} binaries`);
}

function setVersion(version) {
  if (!/^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$/.test(version)) {
    console.error(`Not a version: ${version}`);
    process.exit(1);
  }
  const replaceIn = (file, pattern, replacement) => {
    const path = join(root, file);
    const before = readFileSync(path, "utf8");
    const after = before.replace(pattern, replacement);
    if (after === before && !before.includes(replacement)) {
      console.error(`Could not find the version in ${file}`);
      process.exit(1);
    }
    writeFileSync(path, after);
  };
  replaceIn("Cargo.toml", /(\[workspace\.package\][^[]*?\nversion = ")[^"]+(")/, `$1${version}$2`);
  replaceIn("Cargo.lock", /(\nname = "effql"\nversion = ")[^"]+(")/, `$1${version}$2`);
  const packages = [
    "packages/cli",
    "packages/testing",
    "packages/migrator",
    ...Object.keys(targets).map((key) => `npm/cli-${key}`),
  ];
  for (const dir of packages) {
    const pkg = readJson(`${dir}/package.json`);
    pkg.version = version;
    writeJson(`${dir}/package.json`, pkg);
  }
  console.log(`Set ${version} in Cargo.toml, Cargo.lock and ${packages.length} packages`);
}

const [command, arg] = process.argv.slice(2);
if (command === "check") {
  check(arg);
} else if (command === "stage" && arg !== undefined) {
  stage(arg);
} else if (command === "version" && arg !== undefined) {
  setVersion(arg);
} else {
  console.error("Usage: prepare-npm.mjs check [tag] | stage <artifacts-dir> | version <x.y.z>");
  process.exit(1);
}
