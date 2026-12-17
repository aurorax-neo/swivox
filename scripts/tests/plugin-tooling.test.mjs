import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import {
  extractLinuxTarballToDir,
  selectPlatformReleaseAsset,
} from "../fetch-proxybridge-runtime.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, "..", "..");
const PLUGIN_VERSION_SCRIPT = path.join(REPO_ROOT, "scripts", "plugin-version.mjs");
const PACKAGE_PLUGINS_SCRIPT = path.join(REPO_ROOT, "scripts", "package-plugins.mjs");
const FETCH_PROXYBRIDGE_SCRIPT = path.join(REPO_ROOT, "scripts", "fetch-proxybridge-runtime.mjs");

function listZipEntries(zipPath) {
  const buf = fs.readFileSync(zipPath);
  // 解析 Central Directory 条目名与外部属性（含 Unix 权限位）
  let eocdOffset = -1;
  for (let i = buf.length - 22; i >= Math.max(0, buf.length - 65557); i--) {
    if (buf.readUInt32LE(i) === 0x06054b50) {
      eocdOffset = i;
      break;
    }
  }
  assert.ok(eocdOffset >= 0, `valid zip EOCD in ${zipPath}`);
  const count = buf.readUInt16LE(eocdOffset + 10);
  let ptr = buf.readUInt32LE(eocdOffset + 16);
  const entries = [];
  for (let i = 0; i < count; i++) {
    assert.equal(buf.readUInt32LE(ptr), 0x02014b50);
    const nameLen = buf.readUInt16LE(ptr + 28);
    const extraLen = buf.readUInt16LE(ptr + 30);
    const commentLen = buf.readUInt16LE(ptr + 32);
    const extAttr = buf.readUInt32LE(ptr + 38);
    const name = buf.subarray(ptr + 46, ptr + 46 + nameLen).toString("utf8");
    const unixMode = (extAttr >>> 16) & 0o777;
    entries.push({ name, unixMode });
    ptr += 46 + nameLen + extraLen + commentLen;
  }
  return entries;
}

function createTempRepoFixture() {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "swivox-plugin-tooling-"));
  fs.copyFileSync(path.join(REPO_ROOT, "Cargo.toml"), path.join(root, "Cargo.toml"));
  fs.mkdirSync(path.join(root, "plugins"), { recursive: true });
  fs.copyFileSync(
    path.join(REPO_ROOT, "plugins", "index.json"),
    path.join(root, "plugins", "index.json"),
  );
  for (const id of ["codex", "antigravity", "gemini"]) {
    const relDir = path.join("crates", `swivox-plugin-${id}`);
    fs.mkdirSync(path.join(root, relDir), { recursive: true });
    for (const file of ["Cargo.toml", "plugin.json", "icon.svg"]) {
      fs.copyFileSync(path.join(REPO_ROOT, relDir, file), path.join(root, relDir, file));
    }
  }
  const binDir = path.join(root, "target", "release");
  fs.mkdirSync(binDir, { recursive: true });
  for (const id of ["codex", "antigravity", "gemini"]) {
    fs.writeFileSync(path.join(binDir, `swivox-plugin-${id}`), "#!/bin/sh\nexit 0\n", {
      mode: 0o755,
    });
    fs.writeFileSync(path.join(binDir, `swivox-plugin-${id}.exe`), "MZ-stub-plugin");
  }
  return root;
}

test("decoupled repository versions: host and official plugins version independently", () => {
  const out = execFileSync(process.execPath, [PLUGIN_VERSION_SCRIPT, "list", "--json"], {
    encoding: "utf8",
  });
  const info = JSON.parse(out);
  const rootCargo = fs.readFileSync(path.join(REPO_ROOT, "Cargo.toml"), "utf8");
  const expectedHostVer = rootCargo.match(/\[workspace\.package\][\s\S]*?\nversion\s*=\s*"([^"]+)"/)?.[1];
  assert.ok(expectedHostVer, "root Cargo.toml must declare [workspace.package] version");
  assert.equal(info.hostVersion, expectedHostVer);
  assert.equal(info.plugins.length, 3);
  for (const p of info.plugins) {
    const manifest = JSON.parse(
      fs.readFileSync(path.join(REPO_ROOT, "crates", `swivox-plugin-${p.id}`, "plugin.json"), "utf8"),
    );
    assert.equal(p.cargoVersion, manifest.version);
    assert.equal(p.manifestVersion, manifest.version);
    assert.equal(p.minHostVersion, "0.3.0");
  }
  const gemini = info.plugins.find((p) => p.id === "gemini");
  assert.notEqual(gemini.manifestVersion, info.hostVersion);
  assert.equal(gemini.macosOnly, false);
  assert.deepEqual(gemini.targets, [
    "macos-arm64",
    "macos-x64",
    "windows-x64",
    "linux-x64",
    "linux-arm64",
  ]);
});

test("plugin-version.mjs verify validates single-plugin tags and writes GitHub Actions outputs", () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "swivox-gh-out-"));
  const ghOut = path.join(tmpDir, "github_output.txt");
  const geminiManifest = JSON.parse(
    fs.readFileSync(path.join(REPO_ROOT, "crates", "swivox-plugin-gemini", "plugin.json"), "utf8"),
  );
  const ver = geminiManifest.version;

  execFileSync(
    process.execPath,
    [PLUGIN_VERSION_SCRIPT, "verify", "--tag", `plugin-gemini-v${ver}`, "--github-output", ghOut],
    { encoding: "utf8" },
  );
  const lines = fs.readFileSync(ghOut, "utf8");
  assert.match(lines, /^plugin_id=gemini$/m);
  assert.match(lines, new RegExp(`^version=${ver.replace(/\./g, "\\.")}$`, "m"));
  assert.match(lines, /^crate_name=swivox-plugin-gemini$/m);
  assert.match(lines, /^macos_only=false$/m);
  assert.match(lines, /^build_linux=true$/m);

  // Mismatched version tag and host tag must fail
  assert.throws(() => {
    execFileSync(
      process.execPath,
      [PLUGIN_VERSION_SCRIPT, "verify", "--tag", "plugin-gemini-v9.9.9"],
      { stdio: "pipe" },
    );
  });
  assert.throws(() => {
    execFileSync(
      process.execPath,
      [PLUGIN_VERSION_SCRIPT, "verify", "--tag", "v0.3.0"],
      { stdio: "pipe" },
    );
  });
});

test("plugin-version.mjs bump & package-plugins.mjs --merge-index isolate single plugin and cap previousReleases at 3", () => {
  const fixture = createTempRepoFixture();

  // Start with a 3-plugin baseline catalog
  const baselineIndex = path.join(fixture, "catalog-live.json");
  fs.writeFileSync(
    baselineIndex,
    JSON.stringify(
      {
        schemaVersion: 1,
        repository: "aurorax-neo/swivox",
        updatedAt: "2026-12-11T00:00:00Z",
        plugins: [
          {
            id: "codex",
            name: "Codex",
            vendor: "OpenAI",
            version: "0.3.0",
            official: true,
            minHostVersion: "0.2.5",
            packages: {
              "macos-arm64": {
                url: "https://github.com/aurorax-neo/swivox/releases/download/plugin-codex-v0.3.0/swivox-plugin-codex-v0.3.0-macos-arm64.zip",
                sha256: "aaaa",
                sizeBytes: 100,
              },
            },
          },
          {
            id: "antigravity",
            name: "Antigravity",
            vendor: "Google DeepMind",
            version: "0.3.0",
            official: true,
            minHostVersion: "0.2.5",
            packages: {
              "macos-arm64": {
                url: "https://github.com/aurorax-neo/swivox/releases/download/plugin-antigravity-v0.3.0/swivox-plugin-antigravity-v0.3.0-macos-arm64.zip",
                sha256: "bbbb",
                sizeBytes: 200,
              },
            },
          },
          {
            id: "gemini",
            name: "Gemini",
            vendor: "Google",
            version: "0.3.0",
            official: true,
            minHostVersion: "0.2.5",
            releaseTag: "plugin-gemini-v0.3.0",
            packages: {
              "macos-arm64": {
                url: "https://github.com/aurorax-neo/swivox/releases/download/plugin-gemini-v0.3.0/swivox-plugin-gemini-v0.3.0-macos-arm64.zip",
                sha256: "cccc",
                sizeBytes: 300,
              },
            },
          },
        ],
      },
      null,
      2,
    ),
  );

  // Release 4 sequential versions of gemini (0.3.1, 0.3.2, 0.3.3, 0.4.0) + duplicate re-merge of 0.4.0
  const sequence = [
    { ver: "0.3.1", minHost: "0.2.5", logZh: "修复切号" },
    { ver: "0.3.2", minHost: "0.2.5", logZh: "优化配额" },
    { ver: "0.3.3", minHost: "0.2.6", logZh: "新增 MCP" },
    { ver: "0.4.0", minHost: "0.3.0", logZh: "新一代协议" },
    { ver: "0.4.0", minHost: "0.3.0", logZh: "新一代协议（重发补传）" },
  ];

  for (const step of sequence) {
    execFileSync(
      process.execPath,
      [
        PLUGIN_VERSION_SCRIPT,
        "--repo-root",
        fixture,
        "bump",
        "gemini",
        step.ver,
        "--min-host",
        step.minHost,
        "--changelog-zh",
        step.logZh,
      ],
      { encoding: "utf8" },
    );

    const assetsDir = path.join(fixture, `assets-${step.ver}`);
    fs.mkdirSync(assetsDir, { recursive: true });
    execFileSync(
      process.execPath,
      [
        PACKAGE_PLUGINS_SCRIPT,
        "--repo-root",
        fixture,
        "--plugin",
        "gemini",
        "--platform",
        "macos-arm64",
        "--bin-dir",
        path.join(fixture, "target", "release"),
        "--expect-version",
        step.ver,
      ],
      { encoding: "utf8" },
    );

    const builtZip = path.join(
      fixture,
      "dist",
      "plugins",
      `swivox-plugin-gemini-v${step.ver}-macos-arm64.zip`,
    );
    assert.ok(fs.existsSync(builtZip), `expected versioned zip ${builtZip}`);
    for (const plat of ["macos-arm64", "macos-x64", "windows-x64", "linux-x64", "linux-arm64"]) {
      fs.copyFileSync(
        builtZip,
        path.join(assetsDir, `swivox-plugin-gemini-v${step.ver}-${plat}.zip`),
      );
    }

    execFileSync(
      process.execPath,
      [
        PACKAGE_PLUGINS_SCRIPT,
        "--repo-root",
        fixture,
        "--plugin",
        "gemini",
        "--release-tag",
        `plugin-gemini-v${step.ver}`,
        "--merge-index",
        baselineIndex,
        "--release-assets-dir",
        assetsDir,
        "--out-index",
        baselineIndex,
      ],
      { encoding: "utf8" },
    );
  }

  const finalCatalog = JSON.parse(fs.readFileSync(baselineIndex, "utf8"));
  const codex = finalCatalog.plugins.find((p) => p.id === "codex");
  const agy = finalCatalog.plugins.find((p) => p.id === "antigravity");
  const gemini = finalCatalog.plugins.find((p) => p.id === "gemini");

  // Untouched plugins preserved verbatim!
  assert.equal(codex.version, "0.3.0");
  assert.equal(codex.packages["macos-arm64"].sha256, "aaaa");
  assert.equal(agy.version, "0.3.0");
  assert.equal(agy.packages["macos-arm64"].sha256, "bbbb");

  // Gemini updated to 0.4.0 with capped & deduplicated previousReleases (newest-first: 0.3.3, 0.3.2, 0.3.1)
  assert.equal(gemini.version, "0.4.0");
  assert.equal(gemini.minHostVersion, "0.3.0");
  assert.equal(gemini.changelogZh, "新一代协议（重发补传）");
  assert.equal(gemini.previousReleases.length, 3);
  assert.deepEqual(
    gemini.previousReleases.map((r) => r.version),
    ["0.3.3", "0.3.2", "0.3.1"],
  );

  // Version mismatch between Cargo.toml and plugin.json must be rejected by package-plugins.mjs
  const gemManifestPath = path.join(fixture, "crates", "swivox-plugin-gemini", "plugin.json");
  const broken = JSON.parse(fs.readFileSync(gemManifestPath, "utf8"));
  broken.version = "0.9.9";
  fs.writeFileSync(gemManifestPath, JSON.stringify(broken, null, 2));
  assert.throws(() => {
    execFileSync(
      process.execPath,
      [
        PACKAGE_PLUGINS_SCRIPT,
        "--repo-root",
        fixture,
        "--plugin",
        "gemini",
        "--platform",
        "macos-arm64",
        "--bin-dir",
        path.join(fixture, "target", "release"),
      ],
      { stdio: "pipe" },
    );
  });
});

test("CI workflows keep host releases/latest isolated from single-plugin releases and plugins-catalog", () => {
  const hostWf = fs.readFileSync(
    path.join(REPO_ROOT, ".github", "workflows", "release-assets.yml"),
    "utf8",
  );
  assert.match(hostWf, /v\[0-9\]\*/);
  assert.match(hostWf, /verify-release-tag:/);
  assert.match(hostWf, /matrix\.hostVersion !== tagVer/);
  assert.doesNotMatch(hostWf, /swivox-plugin-/);
  assert.doesNotMatch(hostWf, /plugins-index\.json/);

  const pluginWf = fs.readFileSync(
    path.join(REPO_ROOT, ".github", "workflows", "release-plugin.yml"),
    "utf8",
  );
  assert.match(pluginWf, /plugin-\*-v\*/);
  assert.match(pluginWf, /plugins-catalog/);
  assert.match(pluginWf, /--latest=false/);
  assert.doesNotMatch(pluginWf, /--latest(?!=false)/);
  // Must check `gh release view "$CATALOG_TAG"` first and NOT swallow `gh release download` errors via `if gh release download`
  assert.doesNotMatch(pluginWf, /if\s+gh\s+release\s+download\s+"\$CATALOG_TAG"/);
  assert.match(pluginWf, /if\s+gh\s+release\s+view\s+"\$CATALOG_TAG"/);
  // First-run plugins-catalog must start empty (never copying unbuilt plugins/index.json entries)
  assert.doesNotMatch(pluginWf, /cp\s+plugins\/index\.json\s+catalog-work\/plugins-index\.json/);
  assert.match(pluginWf, /"plugins":\[\]/);
  // macOS plugin archives must support Apple Notarization
  assert.match(pluginWf, /xcrun\s+notarytool\s+submit\s+"\$ZIP_PATH"/);
  // Scheme B: Windows and Linux Gemini builds must fetch & bundle ProxyBridge runtime
  assert.match(pluginWf, /linux-plugin:/);
  assert.match(pluginWf, /fetch-proxybridge-runtime\.mjs/);
  assert.match(pluginWf, /--require-bundled-proxybridge/);
});

test("Scheme B packaging: bundles ProxyBridge into Windows & Linux Gemini zips, skips macOS, and enforces --require-bundled-proxybridge", () => {
  const fixture = createTempRepoFixture();
  const geminiVer = JSON.parse(
    fs.readFileSync(path.join(fixture, "crates", "swivox-plugin-gemini", "plugin.json"), "utf8"),
  ).version;

  // Stage fake Windows & Linux ProxyBridge runtimes
  const winPbDir = path.join(fixture, "pb-stage", "windows-x64");
  const linPbDir = path.join(fixture, "pb-stage", "linux-x64");
  fs.mkdirSync(winPbDir, { recursive: true });
  fs.mkdirSync(linPbDir, { recursive: true });
  for (const name of [
    "ProxyBridge_CLI.exe",
    "ProxyBridgeCore.dll",
    "WinDivert.dll",
    "WinDivert64.sys",
  ]) {
    fs.writeFileSync(path.join(winPbDir, name), `MZ-stub-${name}`);
  }
  fs.writeFileSync(path.join(winPbDir, "LICENSE-ProxyBridge-MIT.txt"), "MIT License");
  fs.writeFileSync(
    path.join(winPbDir, "proxybridge-runtime.json"),
    JSON.stringify({ version: "4.4.0", license: "MIT" }),
  );
  fs.writeFileSync(path.join(linPbDir, "ProxyBridge"), "\x7fELF-linux-stub", { mode: 0o755 });
  fs.writeFileSync(path.join(linPbDir, "LICENSE-ProxyBridge-MIT.txt"), "MIT License");
  fs.writeFileSync(
    path.join(linPbDir, "proxybridge-runtime.json"),
    JSON.stringify({ version: "4.2.0", license: "MIT" }),
  );

  // 1. Windows-x64 Gemini zip includes runtime/proxybridge/*
  execFileSync(
    process.execPath,
    [
      PACKAGE_PLUGINS_SCRIPT,
      "--repo-root",
      fixture,
      "--plugin",
      "gemini",
      "--platform",
      "windows-x64",
      "--bin-dir",
      path.join(fixture, "target", "release"),
      "--bundle-proxybridge-dir",
      path.join(fixture, "pb-stage"),
      "--require-bundled-proxybridge",
    ],
    { encoding: "utf8" },
  );
  const winEntries = listZipEntries(
    path.join(fixture, "dist", "plugins", `swivox-plugin-gemini-v${geminiVer}-windows-x64.zip`),
  );
  const winNames = new Set(winEntries.map((e) => e.name));
  assert.ok(winNames.has("bin/swivox-plugin-gemini.exe"));
  assert.ok(winNames.has("runtime/proxybridge/ProxyBridge_CLI.exe"));
  assert.ok(winNames.has("runtime/proxybridge/ProxyBridgeCore.dll"));
  assert.ok(winNames.has("runtime/proxybridge/WinDivert.dll"));
  assert.ok(winNames.has("runtime/proxybridge/WinDivert64.sys"));
  assert.ok(winNames.has("runtime/proxybridge/LICENSE-ProxyBridge-MIT.txt"));
  assert.ok(winNames.has("runtime/proxybridge/proxybridge-runtime.json"));

  // 2. Linux-x64 Gemini zip includes executable runtime/proxybridge/ProxyBridge (0755)
  execFileSync(
    process.execPath,
    [
      PACKAGE_PLUGINS_SCRIPT,
      "--repo-root",
      fixture,
      "--plugin",
      "gemini",
      "--platform",
      "linux-x64",
      "--bin-dir",
      path.join(fixture, "target", "release"),
      "--bundle-proxybridge-dir",
      linPbDir,
      "--require-bundled-proxybridge",
    ],
    { encoding: "utf8" },
  );
  const linEntries = listZipEntries(
    path.join(fixture, "dist", "plugins", `swivox-plugin-gemini-v${geminiVer}-linux-x64.zip`),
  );
  const pbEntry = linEntries.find((e) => e.name === "runtime/proxybridge/ProxyBridge");
  assert.ok(pbEntry, "linux zip must contain runtime/proxybridge/ProxyBridge");
  assert.equal(pbEntry.unixMode, 0o755, "bundled Linux ProxyBridge must be executable (0755)");

  // 3. macOS-arm64 Gemini zip MUST NOT bundle ProxyBridge even if --bundle-proxybridge-dir is passed
  execFileSync(
    process.execPath,
    [
      PACKAGE_PLUGINS_SCRIPT,
      "--repo-root",
      fixture,
      "--plugin",
      "gemini",
      "--platform",
      "macos-arm64",
      "--bin-dir",
      path.join(fixture, "target", "release"),
      "--bundle-proxybridge-dir",
      linPbDir,
      "--require-bundled-proxybridge",
    ],
    { encoding: "utf8" },
  );
  const macEntries = listZipEntries(
    path.join(fixture, "dist", "plugins", `swivox-plugin-gemini-v${geminiVer}-macos-arm64.zip`),
  );
  assert.ok(
    !macEntries.some((e) => e.name.startsWith("runtime/proxybridge/")),
    "macOS zip must stay clean and rely on upstream notarized /Applications/ProxyBridge.app",
  );

  // 4. --require-bundled-proxybridge must fail loudly when runtime dir is missing or incomplete
  assert.throws(() => {
    execFileSync(
      process.execPath,
      [
        PACKAGE_PLUGINS_SCRIPT,
        "--repo-root",
        fixture,
        "--plugin",
        "gemini",
        "--platform",
        "windows-x64",
        "--bin-dir",
        path.join(fixture, "target", "release"),
        "--require-bundled-proxybridge",
      ],
      { stdio: "pipe" },
    );
  });

  // Incomplete Windows bundle (missing WinDivert64.sys) must also fail
  fs.unlinkSync(path.join(winPbDir, "WinDivert64.sys"));
  assert.throws(() => {
    execFileSync(
      process.execPath,
      [
        PACKAGE_PLUGINS_SCRIPT,
        "--repo-root",
        fixture,
        "--plugin",
        "gemini",
        "--platform",
        "windows-x64",
        "--bin-dir",
        path.join(fixture, "target", "release"),
        "--bundle-proxybridge-dir",
        winPbDir,
        "--require-bundled-proxybridge",
      ],
      { stdio: "pipe" },
    );
  });
});

test("fetch-proxybridge-runtime.mjs selects Windows/Linux releases, skips macOS, and validates Linux ELF arch", () => {
  const sampleReleases = [
    {
      tag_name: "v4.4.0_Windows",
      draft: false,
      prerelease: false,
      assets: [
        {
          name: "ProxyBridge-Setup-4.4.0.exe",
          size: 822000,
          digest: "sha256:9215b580de4e98e8d28c88273137aa642cda05a23eab5ff9fa7c3cf500d24a5a",
          browser_download_url: "https://example.invalid/ProxyBridge-Setup-4.4.0.exe",
        },
      ],
    },
    {
      tag_name: "v4.2.0_Linux",
      draft: false,
      prerelease: false,
      assets: [
        {
          name: "ProxyBridge-Linux-x64-v4.2.0_Linux.tar.gz",
          size: 943060,
          digest: "sha256:9c626e48cbff17f4ba68fa98af4f340ddae48bd2541745d1c9c02acb915e191d",
          browser_download_url: "https://example.invalid/x64.tar.gz",
        },
        {
          name: "ProxyBridge-Linux-arm64-v4.2.0_Linux.tar.gz",
          size: 968461,
          digest: "sha256:df40fb79790a54d32905ebaa27808134d038d9a5faffcd0d093226b5fec147e5",
          browser_download_url: "https://example.invalid/arm64.tar.gz",
        },
      ],
    },
  ];

  const win = selectPlatformReleaseAsset(sampleReleases, "windows-x64");
  assert.equal(win.version, "4.4.0");
  assert.equal(win.assetName, "ProxyBridge-Setup-4.4.0.exe");

  const linX64 = selectPlatformReleaseAsset(sampleReleases, "linux-x64");
  assert.equal(linX64.version, "4.2.0");
  assert.equal(linX64.assetName, "ProxyBridge-Linux-x64-v4.2.0_Linux.tar.gz");

  const linArm = selectPlatformReleaseAsset(sampleReleases, "linux-arm64");
  assert.equal(linArm.assetName, "ProxyBridge-Linux-arm64-v4.2.0_Linux.tar.gz");

  // macOS returns null under Scheme B
  assert.equal(selectPlatformReleaseAsset(sampleReleases, "macos-arm64"), null);
  assert.equal(selectPlatformReleaseAsset(sampleReleases, "macos-x64"), null);

  // Build synthetic x86_64 ELF tarball and verify extraction + arch mismatch rejection
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "swivox-pb-elf-"));
  const elfX64 = Buffer.alloc(64, 0);
  elfX64[0] = 0x7f;
  elfX64[1] = 0x45;
  elfX64[2] = 0x4c;
  elfX64[3] = 0x46;
  elfX64.writeUInt16LE(0x3e, 18); // EM_X86_64
  fs.writeFileSync(path.join(tmpDir, "ProxyBridge"), elfX64);
  const tarPath = path.join(tmpDir, "pb-linux-x64.tar.gz");
  execFileSync("tar", ["-czf", tarPath, "-C", tmpDir, "ProxyBridge"]);

  const outOk = path.join(tmpDir, "out-x64");
  const files = extractLinuxTarballToDir(tarPath, outOk, "linux-x64");
  assert.equal(files.length, 1);
  assert.equal(files[0].name, "ProxyBridge");
  assert.ok(fs.existsSync(path.join(outOk, "ProxyBridge")));

  // Extracting an x86_64 ELF for linux-arm64 must fail arch check
  assert.throws(() => {
    extractLinuxTarballToDir(tarPath, path.join(tmpDir, "out-arm64"), "linux-arm64");
  }, /ELF 架构不匹配/);

  // CLI macos-arm64 exits 0 cleanly without downloading
  const skipOut = execFileSync(
    process.execPath,
    [FETCH_PROXYBRIDGE_SCRIPT, "--platform", "macos-arm64", "--out", path.join(tmpDir, "skip")],
    { encoding: "utf8" },
  );
  assert.match(skipOut, /ProxyBridge\.app/);
});
