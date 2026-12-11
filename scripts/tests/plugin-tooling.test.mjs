import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, "..", "..");
const PLUGIN_VERSION_SCRIPT = path.join(REPO_ROOT, "scripts", "plugin-version.mjs");
const PACKAGE_PLUGINS_SCRIPT = path.join(REPO_ROOT, "scripts", "package-plugins.mjs");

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
  }
  return root;
}

test("decoupled repository versions: host is 0.2.5 while official plugins version independently", () => {
  const out = execFileSync(process.execPath, [PLUGIN_VERSION_SCRIPT, "list", "--json"], {
    encoding: "utf8",
  });
  const info = JSON.parse(out);
  assert.equal(info.hostVersion, "0.2.5");
  assert.equal(info.plugins.length, 3);
  const expectedById = {
    codex: "0.3.0",
    antigravity: "0.3.0",
    gemini: "0.3.1",
  };
  for (const p of info.plugins) {
    assert.equal(p.cargoVersion, expectedById[p.id]);
    assert.equal(p.manifestVersion, expectedById[p.id]);
    assert.equal(p.minHostVersion, "0.2.5");
  }
});

test("plugin-version.mjs verify validates single-plugin tags and writes GitHub Actions outputs", () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "swivox-gh-out-"));
  const ghOut = path.join(tmpDir, "github_output.txt");

  execFileSync(
    process.execPath,
    [PLUGIN_VERSION_SCRIPT, "verify", "--tag", "plugin-gemini-v0.3.1", "--github-output", ghOut],
    { encoding: "utf8" },
  );
  const lines = fs.readFileSync(ghOut, "utf8");
  assert.match(lines, /^plugin_id=gemini$/m);
  assert.match(lines, /^version=0\.3\.1$/m);
  assert.match(lines, /^crate_name=swivox-plugin-gemini$/m);
  assert.match(lines, /^macos_only=true$/m);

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
      [PLUGIN_VERSION_SCRIPT, "verify", "--tag", "v0.2.5"],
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
    fs.copyFileSync(
      builtZip,
      path.join(assetsDir, `swivox-plugin-gemini-v${step.ver}-macos-arm64.zip`),
    );
    fs.copyFileSync(
      builtZip,
      path.join(assetsDir, `swivox-plugin-gemini-v${step.ver}-macos-x64.zip`),
    );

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
});
