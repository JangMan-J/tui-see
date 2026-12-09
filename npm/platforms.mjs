#!/usr/bin/env node
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  readFileSync,
  renameSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { homedir, tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";
import { gunzipSync, gzipSync } from "node:zlib";

const here = dirname(fileURLToPath(import.meta.url));
export const ROOT = resolve(here, "..");

/** Every native binary bundled inside each target's release tarball. */
export const BINARIES = ["tui-see", "tui-trial", "tui-test"];

/** Supported release targets (Windows users run Linux binaries inside WSL2). */
export const TARGETS = [
  { os: "linux", cpu: "x64" },
  { os: "linux", cpu: "arm64" },
  { os: "darwin", cpu: "arm64" },
  { os: "darwin", cpu: "x64" },
].map((t) => ({ ...t, target: `${t.os}-${t.cpu}` }));

export function findTarget(target) {
  const found = TARGETS.find((x) => x.target === target);
  if (!found) {
    const supported = TARGETS.map((x) => x.target).join(", ");
    throw new Error(`unsupported target ${target}; supported targets: ${supported}`);
  }
  return found;
}

export function archiveFile(target) {
  findTarget(target);
  return `tui-see-${target}.tar.gz`;
}

/** Pack `entries` (`[{ name, data, mode }]`) into a deterministic POSIX ustar `.tar.gz` buffer. */
export function packTarGz(entries) {
  const blocks = [];
  for (const { name, data, mode } of entries) {
    if (!name || name.includes("/") || name.includes("\\") || name === "." || name === "..") {
      throw new Error(`tar entry name must be a plain filename, got ${JSON.stringify(name)}`);
    }
    const header = Buffer.alloc(512);
    header.write(name, 0, 100, "utf8");
    header.write(`${mode.toString(8).padStart(7, "0")}\0`, 100, 8, "ascii");
    header.write("0000000\0", 108, 8, "ascii");
    header.write("0000000\0", 116, 8, "ascii");
    header.write(`${data.length.toString(8).padStart(11, "0")}\0`, 124, 12, "ascii");
    header.write("00000000000\0", 136, 12, "ascii");
    header.fill(0x20, 148, 156);
    header.write("0", 156, 1, "ascii");
    header.write("ustar\0", 257, 6, "ascii");
    header.write("00", 263, 2, "ascii");
    let sum = 0;
    for (let i = 0; i < 512; i++) sum += header[i];
    header.write(`${sum.toString(8).padStart(6, "0")}\0 `, 148, 8, "ascii");
    blocks.push(header);
    if (data.length > 0) {
      blocks.push(data);
      const rem = data.length % 512;
      if (rem !== 0) blocks.push(Buffer.alloc(512 - rem));
    }
  }
  blocks.push(Buffer.alloc(1024));
  return gzipSync(Buffer.concat(blocks), { level: 9 });
}

/** Extract a flat ustar `.tar.gz` buffer into `[{ name, data, mode }]`, rejecting path traversal. */
export function unpackTarGz(gzBuffer) {
  const tar = gunzipSync(gzBuffer);
  const entries = [];
  let offset = 0;
  while (offset + 512 <= tar.length) {
    const header = tar.subarray(offset, offset + 512);
    if (header.every((b) => b === 0)) break;
    const rawName = header.subarray(0, 100).toString("utf8").replace(/\0.*$/, "");
    const modeStr = header.subarray(100, 108).toString("ascii").replace(/\0.*$/, "").trim();
    const sizeStr = header.subarray(124, 136).toString("ascii").replace(/\0.*$/, "").trim();
    const size = Number.parseInt(sizeStr, 8);
    const mode = Number.parseInt(modeStr, 8) || 0o755;
    if (!Number.isFinite(size) || size < 0) {
      throw new Error(`corrupt tar entry size for ${JSON.stringify(rawName)}`);
    }
    const clean = rawName.replace(/^\.\//, "");
    if (!clean || clean.includes("/") || clean.includes("\\") || clean === "." || clean === "..") {
      throw new Error(`unsafe tar entry path: ${JSON.stringify(rawName)}`);
    }
    offset += 512;
    if (offset + size > tar.length) {
      throw new Error(`truncated tar entry ${JSON.stringify(clean)}`);
    }
    const data = Buffer.from(tar.subarray(offset, offset + size));
    entries.push({ name: clean, data, mode });
    offset += Math.ceil(size / 512) * 512;
  }
  return entries;
}

/**
 * Pack one `.tar.gz` release archive per target (containing `tui-see`, `tui-trial`, `tui-test`)
 * into `assetsDir` and write `binaries.json` with SHA-256 digests.
 */
export function createReleaseAssets({
  binariesDir,
  assetsDir,
  manifestPath = join(ROOT, "binaries.json"),
  version,
  repo = "JangMan-J/tui-see",
  tag = version ? `v${version}` : "",
}) {
  if (!version) throw new Error("release needs --version <semver>");
  if (!tag) throw new Error("release needs --tag <tag>");
  rmSync(assetsDir, { recursive: true, force: true });
  mkdirSync(assetsDir, { recursive: true });
  const assets = {};
  const archives = [];
  for (const { target } of TARGETS) {
    const dir = join(binariesDir, target);
    const entries = BINARIES.map((name) => {
      const src = join(dir, name);
      if (!existsSync(src)) throw new Error(`missing binary at ${src}`);
      return { name, data: readFileSync(src), mode: 0o755 };
    });
    const file = archiveFile(target);
    const dest = join(assetsDir, file);
    const gz = packTarGz(entries);
    writeFileSync(dest, gz);
    const sha256 = createHash("sha256").update(gz).digest("hex");
    assets[target] = { file, size: gz.length, sha256 };
    archives.push(dest);
  }
  const manifest = { version, repo, tag, binaries: BINARIES, assets };
  mkdirSync(dirname(manifestPath), { recursive: true });
  writeFileSync(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`);
  return { manifest, manifestPath, archives };
}

export function defaultCacheRoot(platform = process.platform, env = process.env) {
  if (env.TUI_SEE_CACHE_DIR) return env.TUI_SEE_CACHE_DIR;
  if (env.XDG_CACHE_HOME) return join(env.XDG_CACHE_HOME, "tui-see");
  const home = homedir() || tmpdir();
  if (platform === "darwin") return join(home, "Library", "Caches", "tui-see");
  return join(home, ".cache", "tui-see");
}

/**
 * Resolve the native executable path for `binaryName` (`"tui-see"` or `"tui-trial"`),
 * downloading and SHA-256-verifying the platform release archive on first run.
 * Writes progress only to stderr so MCP JSON-RPC on stdout stays clean.
 */
export async function resolveBinary({
  binaryName = "tui-see",
  manifestPath = join(ROOT, "binaries.json"),
  cacheRoot,
  env = process.env,
  platform = process.platform,
  arch = process.arch,
  fetchImpl = globalThis.fetch,
  stderr = process.stderr,
} = {}) {
  const overrideKey = binaryName === "tui-trial" ? "TUI_TRIAL_BIN" : "TUI_SEE_BIN";
  if (env[overrideKey]) {
    return env[overrideKey];
  }
  if (platform === "win32") {
    throw new Error(
      "@jangmanj/tui-see targets Linux and macOS. On Windows, install and run it inside WSL2 (uses the linux-x64 / linux-arm64 release binary).",
    );
  }
  const target = `${platform}-${arch}`;
  findTarget(target);

  if (!existsSync(manifestPath)) {
    throw new Error(
      `Missing ${manifestPath}. If running from a git checkout, build with \`cargo build --release --locked --bin tui-see --bin tui-trial --bin tui-test\` or set ${overrideKey}.`,
    );
  }
  const manifest = JSON.parse(readFileSync(manifestPath, "utf8"));
  const asset = manifest.assets?.[target];
  if (!asset?.file || !asset?.sha256) {
    throw new Error(`No prebuilt ${binaryName} asset for ${target} in ${manifestPath}`);
  }

  const root = cacheRoot ?? defaultCacheRoot(platform, env);
  const installDir = join(root, `v${manifest.version}`, target);
  const binPath = join(installDir, binaryName);
  if (existsSync(binPath)) {
    return binPath;
  }

  const baseUrl =
    env.TUI_SEE_DOWNLOAD_BASE_URL ||
    `https://github.com/${manifest.repo}/releases/download/${manifest.tag}`;
  const url = `${baseUrl.replace(/\/$/, "")}/${asset.file}`;
  stderr.write(`tui-see: downloading ${asset.file} (${target})...\n`);

  const response = await fetchImpl(url, { redirect: "follow" });
  if (!response.ok) {
    throw new Error(`failed to download ${url}: HTTP ${response.status} ${response.statusText}`);
  }
  const gz = Buffer.from(await response.arrayBuffer());
  const actualSha = createHash("sha256").update(gz).digest("hex");
  if (actualSha !== asset.sha256) {
    throw new Error(
      `SHA-256 mismatch for ${asset.file}: expected ${asset.sha256}, got ${actualSha}`,
    );
  }

  const entries = unpackTarGz(gz);
  if (!entries.some((e) => e.name === binaryName)) {
    throw new Error(`archive ${asset.file} did not contain ${binaryName}`);
  }

  mkdirSync(dirname(installDir), { recursive: true });
  const staging = `${installDir}.tmp-${process.pid}-${Date.now()}`;
  try {
    mkdirSync(staging, { recursive: true });
    for (const entry of entries) {
      const out = join(staging, entry.name);
      writeFileSync(out, entry.data);
      chmodSync(out, 0o755);
    }
    try {
      renameSync(staging, installDir);
    } catch (error) {
      if (!existsSync(binPath)) throw error;
      rmSync(staging, { recursive: true, force: true });
    }
  } catch (error) {
    rmSync(staging, { recursive: true, force: true });
    throw error;
  }
  return binPath;
}

export async function runBinary(binaryName, argv = process.argv.slice(2)) {
  try {
    const binPath = await resolveBinary({ binaryName });
    const result = spawnSync(binPath, argv, { stdio: "inherit" });
    if (result.error) {
      process.stderr.write(`${binaryName}: failed to launch ${binPath}: ${result.error.message}\n`);
      process.exit(1);
    }
    if (result.signal) {
      process.kill(process.pid, result.signal);
      return;
    }
    process.exit(result.status ?? 1);
  } catch (error) {
    process.stderr.write(`${binaryName}: ${error instanceof Error ? error.message : String(error)}\n`);
    process.exit(1);
  }
}

function main(argv) {
  const [command, ...rest] = argv;
  const { values } = parseArgs({
    args: rest,
    options: {
      "binaries-dir": { type: "string" },
      "assets-dir": { type: "string" },
      manifest: { type: "string" },
      version: { type: "string" },
      repo: { type: "string" },
      tag: { type: "string" },
    },
  });
  switch (command) {
    case "targets":
      for (const { target } of TARGETS) console.log(target);
      return;
    case "release": {
      if (!values["binaries-dir"]) throw new Error("release needs --binaries-dir <dir>");
      if (!values["assets-dir"]) throw new Error("release needs --assets-dir <dir>");
      if (!values.version) throw new Error("release needs --version <semver>");
      const { manifest, manifestPath, archives } = createReleaseAssets({
        binariesDir: resolve(values["binaries-dir"]),
        assetsDir: resolve(values["assets-dir"]),
        manifestPath: resolve(values.manifest ?? join(ROOT, "binaries.json")),
        version: values.version,
        repo: values.repo ?? "JangMan-J/tui-see",
        tag: values.tag ?? `v${values.version}`,
      });
      for (const a of archives) console.log(a);
      console.log(`wrote ${manifestPath} (${Object.keys(manifest.assets).length} targets)`);
      return;
    }
    default:
      console.error("usage: platforms.mjs <targets|release> [options]");
      process.exit(2);
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main(process.argv.slice(2));
}
