#!/usr/bin/env node
// Sync Cargo.toml, crates/tui-trial/Cargo.toml, and Cargo.lock to package.json's version.
// Invoked automatically by `npm version patch|minor|major`.
import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const { version } = JSON.parse(readFileSync(join(root, "package.json"), "utf8"));

function updateCargoPackageVersion(filePath, crateName) {
  const src = readFileSync(filePath, "utf8");
  const pattern = new RegExp(`(\\[package\\][\\s\\S]*?name\\s*=\\s*"${crateName}"[\\s\\S]*?^version\\s*=\\s*)"[^"]+"`, "m");
  if (!pattern.test(src)) {
    throw new Error(`Could not locate [package] version for ${crateName} in ${filePath}`);
  }
  const next = src.replace(pattern, `$1"${version}"`);
  if (next !== src) {
    writeFileSync(filePath, next);
    console.log(`updated ${filePath} (${crateName}) -> ${version}`);
  }
}

updateCargoPackageVersion(join(root, "Cargo.toml"), "tui-see");
updateCargoPackageVersion(join(root, "crates/tui-trial/Cargo.toml"), "tui-trial");

execFileSync("cargo", ["update", "--workspace", "--offline"], {
  cwd: root,
  stdio: "inherit",
});
