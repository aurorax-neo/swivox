#!/usr/bin/env node
/**
 * Swivox 主体与官方服务商插件独立版本治理工具（零外部依赖）。
 *
 * 子命令：
 *   node scripts/plugin-version.mjs list [--json]
 *   node scripts/plugin-version.mjs bump <id> <semver> [--min-host <ver>] [--max-host <ver|none>] [--changelog-zh <text>] [--changelog-en <text>] [--repo <owner/repo>]
 *   node scripts/plugin-version.mjs verify [--tag plugin-<id>-v<semver>] [--github-output <path>]
 */

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const DEFAULT_REPO_ROOT = path.resolve(__dirname, "..");

export const PLUGIN_CRATES = [
  {
    id: "codex",
    crateName: "swivox-plugin-codex",
    crateDir: "crates/swivox-plugin-codex",
    binBase: "swivox-plugin-codex",
    macosOnly: false,
    targets: ["macos-arm64", "macos-x64", "windows-x64"],
  },
  {
    id: "antigravity",
    crateName: "swivox-plugin-antigravity",
    crateDir: "crates/swivox-plugin-antigravity",
    binBase: "swivox-plugin-antigravity",
    macosOnly: false,
    targets: ["macos-arm64", "macos-x64", "windows-x64"],
  },
  {
    id: "gemini",
    crateName: "swivox-plugin-gemini",
    crateDir: "crates/swivox-plugin-gemini",
    binBase: "swivox-plugin-gemini",
    macosOnly: false,
    targets: ["macos-arm64", "macos-x64", "windows-x64", "linux-x64", "linux-arm64"],
  },
];

export function parseSemVerStrict(raw) {
  if (typeof raw !== "string" || raw.length === 0 || raw.trim() !== raw) {
    throw new Error(`SemVer 版本号不能为空或包含首尾空白: "${raw}"`);
  }
  const plusIdx = raw.indexOf("+");
  const withoutBuild = plusIdx >= 0 ? raw.slice(0, plusIdx) : raw;
  const build = plusIdx >= 0 ? raw.slice(plusIdx + 1) : null;
  if (build !== null) {
    if (!build || !build.split(".").every((s) => /^[0-9A-Za-z-]+$/.test(s))) {
      throw new Error(`SemVer +build 元数据非法: "${raw}"`);
    }
  }

  const dashIdx = withoutBuild.indexOf("-");
  const corePart = dashIdx >= 0 ? withoutBuild.slice(0, dashIdx) : withoutBuild;
  const preRaw = dashIdx >= 0 ? withoutBuild.slice(dashIdx + 1) : null;

  const coreSegs = corePart.split(".");
  if (coreSegs.length !== 3) {
    throw new Error(`SemVer 核心版本必须为 MAJOR.MINOR.PATCH 三段: "${raw}"`);
  }
  const [major, minor, patch] = coreSegs.map((seg, idx) => {
    if (!/^[0-9]+$/.test(seg)) {
      throw new Error(`SemVer 第 ${idx + 1} 段必须为非负整数: "${raw}"`);
    }
    if (seg.length > 1 && seg.startsWith("0")) {
      throw new Error(`SemVer 核心段禁止前导零: "${raw}"`);
    }
    return Number(seg);
  });

  const pre = [];
  if (preRaw !== null) {
    if (!preRaw) {
      throw new Error(`SemVer 预发布段不能为空: "${raw}"`);
    }
    for (const seg of preRaw.split(".")) {
      if (!/^[0-9A-Za-z-]+$/.test(seg)) {
        throw new Error(`SemVer 预发布段包含非法字符: "${seg}"`);
      }
      if (/^[0-9]+$/.test(seg)) {
        if (seg.length > 1 && seg.startsWith("0")) {
          throw new Error(`SemVer 数字预发布段禁止前导零: "${seg}"`);
        }
        pre.push({ numeric: true, value: Number(seg) });
      } else {
        pre.push({ numeric: false, value: seg });
      }
    }
  }

  return { raw, major, minor, patch, pre, build };
}

export function compareSemVer(aRaw, bRaw) {
  const a = typeof aRaw === "string" ? parseSemVerStrict(aRaw.replace(/^[vV]/, "")) : aRaw;
  const b = typeof bRaw === "string" ? parseSemVerStrict(bRaw.replace(/^[vV]/, "")) : bRaw;
  if (a.major !== b.major) return a.major < b.major ? -1 : 1;
  if (a.minor !== b.minor) return a.minor < b.minor ? -1 : 1;
  if (a.patch !== b.patch) return a.patch < b.patch ? -1 : 1;
  if (a.pre.length === 0 && b.pre.length === 0) return 0;
  if (a.pre.length === 0) return 1;
  if (b.pre.length === 0) return -1;

  const len = Math.max(a.pre.length, b.pre.length);
  for (let i = 0; i < len; i++) {
    if (i >= a.pre.length) return -1;
    if (i >= b.pre.length) return 1;
    const ap = a.pre[i];
    const bp = b.pre[i];
    if (ap.numeric && bp.numeric) {
      if (ap.value !== bp.value) return ap.value < bp.value ? -1 : 1;
    } else if (!ap.numeric && !bp.numeric) {
      if (ap.value !== bp.value) return ap.value < bp.value ? -1 : 1;
    } else {
      return ap.numeric ? -1 : 1;
    }
  }
  return 0;
}

export function readWorkspaceHostVersion(repoRoot) {
  const cargoToml = fs.readFileSync(path.join(repoRoot, "Cargo.toml"), "utf8");
  const match = cargoToml.match(/\[workspace\.package\][\s\S]*?^\s*version\s*=\s*"([^"]+)"/m);
  if (!match) {
    throw new Error("未能从根 Cargo.toml 读取 [workspace.package] version");
  }
  const ver = match[1].trim();
  parseSemVerStrict(ver);
  return ver;
}

export function readPluginCrateVersion(repoRoot, spec) {
  const cargoPath = path.join(repoRoot, spec.crateDir, "Cargo.toml");
  const raw = fs.readFileSync(cargoPath, "utf8");
  if (/^\s*version\.workspace\s*=\s*true/m.test(raw)) {
    throw new Error(
      `插件 ${spec.crateName} (${cargoPath}) 仍在使用 version.workspace = true，必须声明独立 version = "X.Y.Z"`,
    );
  }
  const match = raw.match(/\[package\][\s\S]*?^\s*version\s*=\s*"([^"]+)"/m);
  if (!match) {
    throw new Error(`未能从 ${cargoPath} 读取 [package] version`);
  }
  const ver = match[1].trim();
  parseSemVerStrict(ver);
  return ver;
}

export function buildRepoBranchPluginEntry(manifest, repo) {
  const spec = PLUGIN_CRATES.find((c) => c.id === manifest.id);
  const targets = spec ? spec.targets : ["macos-arm64", "macos-x64", "windows-x64"];
  const releaseTag = manifest.releaseTag || `plugin-${manifest.id}-v${manifest.version}`;
  const packages = {};
  for (const plat of targets) {
    const zipName = `swivox-plugin-${manifest.id}-v${manifest.version}-${plat}.zip`;
    packages[plat] = {
      url: `https://github.com/${repo}/releases/download/${releaseTag}/${zipName}`,
    };
  }
  const entry = {
    id: manifest.id,
    name: manifest.name,
    vendor: manifest.vendor,
    version: manifest.version,
    apiVersion: manifest.apiVersion || 1,
    official: true,
    minHostVersion: manifest.minHostVersion || "0.3.0",
    ...(manifest.maxHostVersion ? { maxHostVersion: manifest.maxHostVersion } : {}),
    releaseTag,
    ...(manifest.releasedAt ? { releasedAt: manifest.releasedAt } : {}),
    ...(manifest.changelogZh ? { changelogZh: manifest.changelogZh } : {}),
    ...(manifest.changelogEn ? { changelogEn: manifest.changelogEn } : {}),
    summaryZh: manifest.summaryZh,
    summaryEn: manifest.summaryEn,
    capabilitiesZh: manifest.capabilitiesZh,
    capabilitiesEn: manifest.capabilitiesEn,
    supportedPlatforms: manifest.supportedPlatforms,
    packages,
  };
  return entry;
}

function collectVersionMatrix(repoRoot) {
  const hostVersion = readWorkspaceHostVersion(repoRoot);
  const plugins = PLUGIN_CRATES.map((spec) => {
    const cargoVersion = readPluginCrateVersion(repoRoot, spec);
    const manifestPath = path.join(repoRoot, spec.crateDir, "plugin.json");
    const manifest = JSON.parse(fs.readFileSync(manifestPath, "utf8"));
    parseSemVerStrict(manifest.version);
    if (manifest.minHostVersion) {
      parseSemVerStrict(manifest.minHostVersion.replace(/^[vV]/, ""));
    }
    if (manifest.maxHostVersion) {
      parseSemVerStrict(manifest.maxHostVersion.replace(/^[vV]/, ""));
      if (
        manifest.minHostVersion &&
        compareSemVer(manifest.minHostVersion, manifest.maxHostVersion) > 0
      ) {
        throw new Error(
          `插件 ${spec.id} 的 minHostVersion (${manifest.minHostVersion}) > maxHostVersion (${manifest.maxHostVersion})`,
        );
      }
    }
    return {
      id: spec.id,
      crateName: spec.crateName,
      macosOnly: spec.macosOnly,
      targets: spec.targets,
      cargoVersion,
      manifestVersion: manifest.version,
      minHostVersion: manifest.minHostVersion || null,
      maxHostVersion: manifest.maxHostVersion || null,
      releaseTag: manifest.releaseTag || `plugin-${spec.id}-v${manifest.version}`,
    };
  });
  return { hostVersion, plugins };
}

function updatePluginCargoTomlVersion(cargoPath, nextVersion) {
  const raw = fs.readFileSync(cargoPath, "utf8");
  const updated = raw
    .replace(/^\s*version\.workspace\s*=\s*true\s*$/m, `version = "${nextVersion}"`)
    .replace(/(\[package\][\s\S]*?^\s*version\s*=\s*)"[^"]+"/m, `$1"${nextVersion}"`);
  if (!updated.includes(`version = "${nextVersion}"`)) {
    throw new Error(`更新 ${cargoPath} 版本号失败`);
  }
  fs.writeFileSync(cargoPath, updated);
}

function runList(repoRoot, asJson) {
  const matrix = collectVersionMatrix(repoRoot);
  if (asJson) {
    console.log(JSON.stringify(matrix, null, 2));
    return;
  }
  console.log(`Swivox Host (workspace): v${matrix.hostVersion}`);
  for (const p of matrix.plugins) {
    const range = p.maxHostVersion
      ? `host >= v${p.minHostVersion || "0.0.0"}, <= v${p.maxHostVersion}`
      : `host >= v${p.minHostVersion || "0.0.0"}`;
    console.log(
      `  - ${p.id.padEnd(12)} v${p.manifestVersion.padEnd(10)} (${p.crateName}, ${range}, tag=${p.releaseTag})`,
    );
  }
}

function runBump(repoRoot, args) {
  const pluginId = args[0];
  const nextVersion = args[1];
  if (!pluginId || !nextVersion) {
    throw new Error(
      "用法: node scripts/plugin-version.mjs bump <codex|antigravity|gemini> <semver> [--min-host <ver>] [--max-host <ver|none>] [--changelog-zh <text>] [--changelog-en <text>]",
    );
  }
  const spec = PLUGIN_CRATES.find((c) => c.id === pluginId);
  if (!spec) {
    throw new Error(`未知官方插件 ID: "${pluginId}"`);
  }
  parseSemVerStrict(nextVersion);

  let minHost = null;
  let maxHost = undefined;
  let changelogZh = undefined;
  let changelogEn = undefined;
  let repo = process.env.GITHUB_REPOSITORY || "aurorax-neo/swivox";

  for (let i = 2; i < args.length; i++) {
    const a = args[i];
    if (a === "--min-host" && args[i + 1]) {
      minHost = args[++i].replace(/^[vV]/, "");
      parseSemVerStrict(minHost);
    } else if (a === "--max-host" && args[i + 1]) {
      const val = args[++i];
      if (val === "none" || val === "") {
        maxHost = null;
      } else {
        maxHost = val.replace(/^[vV]/, "");
        parseSemVerStrict(maxHost);
      }
    } else if (a === "--changelog-zh" && args[i + 1] !== undefined) {
      changelogZh = args[++i];
    } else if (a === "--changelog-en" && args[i + 1] !== undefined) {
      changelogEn = args[++i];
    } else if (a === "--repo" && args[i + 1]) {
      repo = args[++i];
    }
  }

  const cargoPath = path.join(repoRoot, spec.crateDir, "Cargo.toml");
  const manifestPath = path.join(repoRoot, spec.crateDir, "plugin.json");
  const manifest = JSON.parse(fs.readFileSync(manifestPath, "utf8"));

  manifest.version = nextVersion;
  manifest.releaseTag = `plugin-${spec.id}-v${nextVersion}`;
  if (minHost !== null) {
    manifest.minHostVersion = minHost;
  }
  if (maxHost === null) {
    delete manifest.maxHostVersion;
  } else if (maxHost !== undefined) {
    manifest.maxHostVersion = maxHost;
  }
  if (
    manifest.minHostVersion &&
    manifest.maxHostVersion &&
    compareSemVer(manifest.minHostVersion, manifest.maxHostVersion) > 0
  ) {
    throw new Error(
      `宿主兼容区间非法: minHostVersion (${manifest.minHostVersion}) > maxHostVersion (${manifest.maxHostVersion})`,
    );
  }
  if (changelogZh !== undefined) {
    manifest.changelogZh = changelogZh;
  }
  if (changelogEn !== undefined) {
    manifest.changelogEn = changelogEn;
  }

  updatePluginCargoTomlVersion(cargoPath, nextVersion);
  fs.writeFileSync(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`);

  // 增量同步仓库 plugins/index.json 中该单个插件的元数据，不触碰其他插件条目
  const repoIndexPath = path.join(repoRoot, "plugins", "index.json");
  let repoIndex = { schemaVersion: 1, repository: repo, plugins: [] };
  if (fs.existsSync(repoIndexPath)) {
    repoIndex = JSON.parse(fs.readFileSync(repoIndexPath, "utf8"));
  }
  const nextEntry = buildRepoBranchPluginEntry(manifest, repoIndex.repository || repo);
  const existingIdx = (repoIndex.plugins || []).findIndex((p) => p.id === spec.id);
  if (existingIdx >= 0) {
    const prev = repoIndex.plugins[existingIdx];
    if (prev.previousReleases) {
      nextEntry.previousReleases = prev.previousReleases;
    }
    repoIndex.plugins[existingIdx] = nextEntry;
  } else {
    repoIndex.plugins = [...(repoIndex.plugins || []), nextEntry];
  }
  fs.mkdirSync(path.dirname(repoIndexPath), { recursive: true });
  fs.writeFileSync(repoIndexPath, `${JSON.stringify(repoIndex, null, 2)}\n`);

  console.log(
    `[plugin-version] bumped ${spec.id} -> v${nextVersion} (tag: plugin-${spec.id}-v${nextVersion})`,
  );
}

function runVerify(repoRoot, args) {
  let tag = null;
  let ghOutput = null;
  for (let i = 0; i < args.length; i++) {
    if (args[i] === "--tag" && args[i + 1]) {
      tag = args[++i].trim();
    } else if (args[i] === "--github-output" && args[i + 1]) {
      ghOutput = args[++i];
    }
  }

  const matrix = collectVersionMatrix(repoRoot);
  for (const p of matrix.plugins) {
    if (p.cargoVersion !== p.manifestVersion) {
      throw new Error(
        `插件 ${p.id} 版本不一致: Cargo.toml=${p.cargoVersion}, plugin.json=${p.manifestVersion}`,
      );
    }
  }

  if (tag !== null) {
    const m = tag.match(/^plugin-([a-z0-9][a-z0-9_-]*)-v(.+)$/);
    if (!m) {
      throw new Error(
        `单插件发版标签 "${tag}" 格式非法（必须为 plugin-<id>-v<semver>，例如 plugin-gemini-v0.3.1）`,
      );
    }
    const [, tagPluginId, tagVer] = m;
    parseSemVerStrict(tagVer);
    const found = matrix.plugins.find((p) => p.id === tagPluginId);
    if (!found) {
      throw new Error(`发版标签 "${tag}" 指向未知官方插件 ID: "${tagPluginId}"`);
    }
    if (found.manifestVersion !== tagVer) {
      throw new Error(
        `标签版本 (${tagVer}) 与插件 ${tagPluginId} 代码声明版本 (${found.manifestVersion}) 不一致，请先执行 node scripts/plugin-version.mjs bump ${tagPluginId} ${tagVer}`,
      );
    }

    if (ghOutput) {
      const buildLinux = found.targets.some((t) => t.startsWith("linux-"));
      const outLines = [
        `plugin_id=${found.id}`,
        `version=${found.manifestVersion}`,
        `release_tag=${tag}`,
        `crate_name=${found.crateName}`,
        `macos_only=${found.macosOnly ? "true" : "false"}`,
        `build_linux=${buildLinux ? "true" : "false"}`,
      ];
      fs.appendFileSync(ghOutput, `${outLines.join("\n")}\n`);
    }
    console.log(
      `[plugin-version] verified tag ${tag} -> ${found.crateName} v${found.manifestVersion} (macosOnly=${found.macosOnly}, targets=${found.targets.join(",")})`,
    );
    return;
  }

  console.log(
    `[plugin-version] verified host v${matrix.hostVersion} and ${matrix.plugins.length} independent plugins`,
  );
}

function main() {
  const rawArgs = process.argv.slice(2);
  let repoRoot = DEFAULT_REPO_ROOT;
  const filtered = [];
  for (let i = 0; i < rawArgs.length; i++) {
    if (rawArgs[i] === "--repo-root" && rawArgs[i + 1]) {
      repoRoot = path.resolve(rawArgs[++i]);
    } else {
      filtered.push(rawArgs[i]);
    }
  }

  const sub = filtered[0] || "list";
  const rest = filtered.slice(1);
  if (sub === "list") {
    runList(repoRoot, rest.includes("--json"));
  } else if (sub === "bump") {
    runBump(repoRoot, rest);
  } else if (sub === "verify") {
    runVerify(repoRoot, rest);
  } else {
    throw new Error(`未知子命令 "${sub}"（支持 list | bump | verify）`);
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === __filename) {
  try {
    main();
  } catch (err) {
    console.error(`[plugin-version] ERROR: ${err.message || err}`);
    process.exit(1);
  }
}
