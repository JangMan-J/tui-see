#!/usr/bin/env node
// Pack @jangmanj/tui-see, install the tarball into a scratch project, and verify
// the npm CLI entry points (`tui-see`, `tui-trial`) launch cleanly (and download/verify
// via binaries.json when tested against a local mock release server).
import { execFile, execFileSync } from "node:child_process";
import { promisify } from "node:util";
const execFileAsync = promisify(execFile);
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { BINARIES, TARGETS, createReleaseAssets } from "../npm/platforms.mjs";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const pkg = JSON.parse(readFileSync(join(root, "package.json"), "utf8"));

const scratch = mkdtempSync(join(tmpdir(), "tui-see-smoke-"));
let server;
try {
  const npm = (args, cwd) =>
    execFileSync("npm", args, { cwd, encoding: "utf8", stdio: ["ignore", "pipe", "inherit"] });

  const tarballName = npm(["pack", "--silent", "--pack-destination", scratch], root)
    .trim()
    .split("\n")
    .pop();
  const tarball = join(scratch, tarballName);

  writeFileSync(join(scratch, "package.json"), JSON.stringify({ name: "smoke", private: true }));
  npm(["install", "--no-audit", "--no-fund", "--omit=dev", "--ignore-scripts", tarball], scratch);

  const installedBin = join(scratch, "node_modules", ".bin", "tui-see");
  const installedTrial = join(scratch, "node_modules", ".bin", "tui-trial");
  if (!existsSync(installedBin)) throw new Error(`missing bin shim ${installedBin}`);
  if (!existsSync(installedTrial)) throw new Error(`missing bin shim ${installedTrial}`);

  const releaseDir = join(root, "target", "release");
  const hasReleaseBins = BINARIES.every((b) => existsSync(join(releaseDir, b)));
  const currentTarget = `${process.platform}-${process.arch}`;
  const isSupportedTarget = TARGETS.some((t) => t.target === currentTarget);

  if (hasReleaseBins && isSupportedTarget) {
    // Stage fake multi-target bundle using the compiled local binaries, serve over loopback HTTP,
    // write binaries.json inside the installed package, and exercise the full download+SHA256+exec path!
    const bundleDir = join(scratch, "bundle");
    const assetsDir = join(scratch, "assets");
    for (const { target } of TARGETS) {
      const targetDir = join(bundleDir, target);
      execFileSync("mkdir", ["-p", targetDir]);
      for (const b of BINARIES) {
        if (target === currentTarget) {
          execFileSync("cp", [join(releaseDir, b), join(targetDir, b)]);
        } else {
          writeFileSync(join(targetDir, b), `stub-${target}-${b}`);
        }
      }
    }
    const installedPkgDir = join(scratch, "node_modules", pkg.name);
    createReleaseAssets({
      binariesDir: bundleDir,
      assetsDir,
      manifestPath: join(installedPkgDir, "binaries.json"),
      version: pkg.version,
      repo: "JangMan-J/tui-see",
      tag: `v${pkg.version}`,
    });

    server = createServer((req, res) => {
      const file = join(assetsDir, (req.url || "").replace(/^\/+/, ""));
      if (!existsSync(file)) {
        res.statusCode = 404;
        res.end("not found");
        return;
      }
      res.statusCode = 200;
      res.end(readFileSync(file));
    });
    await new Promise((r) => server.listen(0, "127.0.0.1", r));
    const { port } = server.address();

    const cacheDir = join(scratch, "cache");
    const env = {
      ...process.env,
      TUI_SEE_CACHE_DIR: cacheDir,
      TUI_SEE_DOWNLOAD_BASE_URL: `http://127.0.0.1:${port}`,
    };
    delete env.TUI_SEE_BIN;
    delete env.TUI_TRIAL_BIN;

    const { stdout: verOutRaw } = await execFileAsync(installedBin, ["--version"], {
      env,
      encoding: "utf8",
    });
    const verOut = verOutRaw.trim();
    if (verOut !== `tui-see ${pkg.version}`) {
      throw new Error(`expected "tui-see ${pkg.version}", got ${JSON.stringify(verOut)}`);
    }
    const { stdout: mcpOut } = await execFileAsync(installedBin, ["--mcp"], {
      env,
      encoding: "utf8",
    });
    const mcpJson = JSON.parse(mcpOut);
    if (!mcpJson?.mcpServers?.["tui-see"]?.command?.includes("tui-see")) {
      throw new Error(`unexpected --mcp output: ${mcpOut}`);
    }
    const { stdout: trialVerRaw } = await execFileAsync(installedTrial, ["--version"], {
      env,
      encoding: "utf8",
    });
    const trialVer = trialVerRaw.trim();
    if (trialVer !== `tui-trial ${pkg.version}`) {
      throw new Error(`expected "tui-trial ${pkg.version}", got ${JSON.stringify(trialVer)}`);
    }
    console.log(`${pkg.name}@${pkg.version}: smoke pack + HTTP download + SHA-256 + exec passed (${currentTarget})`);
  } else {
    console.log(`${pkg.name}@${pkg.version}: packed tarball installed cleanly (no target/release binaries to exec)`);
  }
} finally {
  if (server) {
    server.close();
    server.closeAllConnections?.();
  }
  rmSync(scratch, { recursive: true, force: true });
}
