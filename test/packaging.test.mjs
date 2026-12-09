import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import {
  BINARIES,
  TARGETS,
  createReleaseAssets,
  packTarGz,
  resolveBinary,
  unpackTarGz,
} from "../npm/platforms.mjs";

test("packTarGz and unpackTarGz round-trip multiple binaries cleanly", () => {
  const input = [
    { name: "tui-see", data: Buffer.from("#!/bin/sh\necho hi\n"), mode: 0o755 },
    { name: "tui-trial", data: Buffer.alloc(1027, 0x42), mode: 0o755 },
    { name: "tui-test", data: Buffer.from("binary-data"), mode: 0o755 },
  ];
  const gz = packTarGz(input);
  const out = unpackTarGz(gz);
  assert.equal(out.length, 3);
  for (let i = 0; i < input.length; i++) {
    assert.equal(out[i].name, input[i].name);
    assert.deepEqual(out[i].data, input[i].data);
    assert.equal(out[i].mode, 0o755);
  }
});

test("packTarGz rejects unsafe entry names", () => {
  assert.throws(() => packTarGz([{ name: "../escape", data: Buffer.from("x"), mode: 0o755 }]));
  assert.throws(() => packTarGz([{ name: "/abs", data: Buffer.from("x"), mode: 0o755 }]));
});

test("createReleaseAssets and resolveBinary download, verify SHA-256, and cache", async () => {
  const scratch = mkdtempSync(join(tmpdir(), "tui-see-pkg-test-"));
  try {
    const binariesDir = join(scratch, "bundle");
    const assetsDir = join(scratch, "assets");
    const manifestPath = join(scratch, "binaries.json");
    const cacheRoot = join(scratch, "cache");

    for (const { target } of TARGETS) {
      const dir = join(binariesDir, target);
      mkdirSync(dir, { recursive: true });
      for (const bin of BINARIES) {
        writeFileSync(join(dir, bin), `#!/bin/sh\necho "${bin}:${target}"\n`);
        chmodSync(join(dir, bin), 0o755);
      }
    }

    const { manifest, archives } = createReleaseAssets({
      binariesDir,
      assetsDir,
      manifestPath,
      version: "0.1.0",
      repo: "JangMan-J/tui-see",
      tag: "v0.1.0",
    });
    assert.equal(archives.length, TARGETS.length);
    assert.equal(manifest.version, "0.1.0");
    assert.equal(manifest.tag, "v0.1.0");

    // Verify SHA-256 matches actual archive bytes.
    const linuxAsset = manifest.assets["linux-x64"];
    const archiveBytes = readFileSync(join(assetsDir, linuxAsset.file));
    assert.equal(createHash("sha256").update(archiveBytes).digest("hex"), linuxAsset.sha256);

    // First resolution downloads & caches all 3 binaries.
    let fetchCalls = 0;
    let stderrText = "";
    const fakeStderr = { write: (s) => { stderrText += s; } };
    const fetchImpl = async (url) => {
      fetchCalls++;
      assert.equal(url, `https://github.com/JangMan-J/tui-see/releases/download/v0.1.0/${linuxAsset.file}`);
      return { ok: true, status: 200, statusText: "OK", arrayBuffer: async () => archiveBytes };
    };

    const binPath = await resolveBinary({
      binaryName: "tui-see",
      manifestPath,
      cacheRoot,
      env: {},
      platform: "linux",
      arch: "x64",
      fetchImpl,
      stderr: fakeStderr,
    });
    assert.equal(fetchCalls, 1);
    assert.match(stderrText, /downloading tui-see-linux-x64\.tar\.gz/);
    assert.equal(existsSync(binPath), true);
    assert.equal(existsSync(join(binPath, "..", "tui-test")), true);
    assert.equal(existsSync(join(binPath, "..", "tui-trial")), true);
    assert.equal(statSync(binPath).mode & 0o111, 0o111);

    // Second resolution hits cache without fetching.
    const binPath2 = await resolveBinary({
      binaryName: "tui-trial",
      manifestPath,
      cacheRoot,
      env: {},
      platform: "linux",
      arch: "x64",
      fetchImpl,
      stderr: fakeStderr,
    });
    assert.equal(fetchCalls, 1);
    assert.equal(binPath2, join(binPath, "..", "tui-trial"));

    // Corrupted download is rejected before writing cache.
    const badCache = join(scratch, "bad-cache");
    await assert.rejects(
      () =>
        resolveBinary({
          binaryName: "tui-see",
          manifestPath,
          cacheRoot: badCache,
          env: {},
          platform: "linux",
          arch: "x64",
          fetchImpl: async () => ({
            ok: true,
            status: 200,
            statusText: "OK",
            arrayBuffer: async () => Buffer.from("corrupted"),
          }),
          stderr: fakeStderr,
        }),
      /SHA-256 mismatch/,
    );
    assert.equal(existsSync(join(badCache, "v0.1.0", "linux-x64", "tui-see")), false);
  } finally {
    rmSync(scratch, { recursive: true, force: true });
  }
});

test("resolveBinary points Windows users to WSL2 and honors env override", async () => {
  await assert.rejects(
    () => resolveBinary({ binaryName: "tui-see", env: {}, platform: "win32", arch: "x64" }),
    /WSL2/,
  );
  const custom = await resolveBinary({
    binaryName: "tui-see",
    env: { TUI_SEE_BIN: "/custom/tui-see" },
    platform: "win32",
    arch: "x64",
  });
  assert.equal(custom, "/custom/tui-see");
});
