#!/usr/bin/env node
/**
 * 将官方独立服务商插件（codex / antigravity / gemini）按各自独立 SemVer 版本打包为
 * `swivox-plugin-<id>-v<ver>-<platform>.zip`，或对固定滚动目录 `plugins-catalog` 的 `plugins-index.json`
 * 执行单插件无损增量合并（自动归档最近 3 个历史版本至 `previousReleases`）。
 *
 * 用法：
 *   1. 打包单插件或全部插件：
 *      node scripts/package-plugins.mjs [--plugin <id|all>] [--platform <target>] [--bin-dir target/release] [--expect-version <ver>] [--sync-repo-index]
 *   2. CI 增量合并单个已发布插件至全局 plugins-index.json：
 *      node scripts/package-plugins.mjs --plugin <id> --release-tag plugin-<id>-v<ver> --merge-index existing.json --release-assets-dir ./release-assets --out-index plugins-index.json
 */

import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import zlib from "node:zlib";

import {
  PLUGIN_CRATES,
  buildRepoBranchPluginEntry,
  compareSemVer,
  parseSemVerStrict,
  readPluginCrateVersion,
} from "./plugin-version.mjs";
import {
  isBundledProxyBridgePlatform,
  requiredRuntimeFilesForPlatform,
} from "./fetch-proxybridge-runtime.mjs";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const DEFAULT_REPO_ROOT = path.resolve(__dirname, "..");
const MAX_PREVIOUS_RELEASES = 3;

function detectPlatformTarget() {
  const plat = process.platform;
  const arch = process.arch;
  if (plat === "darwin" && arch === "arm64") return "macos-arm64";
  if (plat === "darwin" && arch === "x64") return "macos-x64";
  if (plat === "win32" && arch === "x64") return "windows-x64";
  if (plat === "win32" && arch === "arm64") return "windows-arm64";
  if (plat === "linux" && arch === "x64") return "linux-x64";
  if (plat === "linux" && arch === "arm64") return "linux-arm64";
  throw new Error(`无法自动映射当前平台架构: ${plat}-${arch}`);
}

const CRC32_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let i = 0; i < 256; i++) {
    let c = i;
    for (let k = 0; k < 8; k++) {
      c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    }
    table[i] = c >>> 0;
  }
  return table;
})();

function crc32(buf) {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i++) {
    c = CRC32_TABLE[(c ^ buf[i]) & 0xff] ^ (c >>> 8);
  }
  return (c ^ 0xffffffff) >>> 0;
}

function createZipBuffer(entries) {
  const localParts = [];
  const centralParts = [];
  let offset = 0;

  for (const entry of entries) {
    const nameBuf = Buffer.from(entry.name.replace(/\\/g, "/"), "utf8");
    const rawData = Buffer.isBuffer(entry.data) ? entry.data : Buffer.from(entry.data);
    const compressed = zlib.deflateRawSync(rawData, { level: 9 });
    const crc = crc32(rawData);
    const mode = entry.executable ? 0o100755 : 0o100644;
    const extAttr = ((mode & 0xffff) << 16) >>> 0;

    const localHdr = Buffer.alloc(30);
    localHdr.writeUInt32LE(0x04034b50, 0);
    localHdr.writeUInt16LE(20, 4);
    localHdr.writeUInt16LE(0x0800, 6);
    localHdr.writeUInt16LE(8, 8);
    localHdr.writeUInt16LE(0, 10);
    localHdr.writeUInt16LE(0x5821, 12);
    localHdr.writeUInt32LE(crc, 14);
    localHdr.writeUInt32LE(compressed.length, 18);
    localHdr.writeUInt32LE(rawData.length, 22);
    localHdr.writeUInt16LE(nameBuf.length, 26);
    localHdr.writeUInt16LE(0, 28);

    localParts.push(localHdr, nameBuf, compressed);

    const centralHdr = Buffer.alloc(46);
    centralHdr.writeUInt32LE(0x02014b50, 0);
    centralHdr.writeUInt16LE((3 << 8) | 20, 4);
    centralHdr.writeUInt16LE(20, 6);
    centralHdr.writeUInt16LE(0x0800, 8);
    centralHdr.writeUInt16LE(8, 10);
    centralHdr.writeUInt16LE(0, 12);
    centralHdr.writeUInt16LE(0x5821, 14);
    centralHdr.writeUInt32LE(crc, 16);
    centralHdr.writeUInt32LE(compressed.length, 20);
    centralHdr.writeUInt32LE(rawData.length, 24);
    centralHdr.writeUInt16LE(nameBuf.length, 28);
    centralHdr.writeUInt16LE(0, 30);
    centralHdr.writeUInt16LE(0, 32);
    centralHdr.writeUInt16LE(0, 34);
    centralHdr.writeUInt16LE(0, 36);
    centralHdr.writeUInt32LE(extAttr, 38);
    centralHdr.writeUInt32LE(offset, 42);

    centralParts.push(centralHdr, nameBuf);
    offset += localHdr.length + nameBuf.length + compressed.length;
  }

  const centralSize = centralParts.reduce((acc, b) => acc + b.length, 0);
  const eocd = Buffer.alloc(22);
  eocd.writeUInt32LE(0x06054b50, 0);
  eocd.writeUInt16LE(0, 4);
  eocd.writeUInt16LE(0, 6);
  eocd.writeUInt16LE(entries.length, 8);
  eocd.writeUInt16LE(entries.length, 10);
  eocd.writeUInt32LE(centralSize, 12);
  eocd.writeUInt32LE(offset, 16);
  eocd.writeUInt16LE(0, 20);

  return Buffer.concat([...localParts, ...centralParts, eocd]);
}

function parseArgs(argv) {
  const opts = {
    repoRoot: DEFAULT_REPO_ROOT,
    plugin: "all",
    platform: "",
    binDir: process.env.BINARY_DIR || "target/release",
    expectVersion: "",
    releaseTag: process.env.RELEASE_TAG || "",
    repo: process.env.GITHUB_REPOSITORY || "aurorax-neo/swivox",
    syncRepoIndex: false,
    mergeIndex: "",
    releaseAssetsDir: "",
    outIndex: "",
    bundleProxybridgeDir: "",
    requireBundledProxybridge: false,
  };
  for (let i = 2; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--repo-root" && argv[i + 1]) {
      opts.repoRoot = path.resolve(argv[++i]);
    } else if (arg === "--plugin" && argv[i + 1]) {
      opts.plugin = argv[++i].trim();
    } else if (arg === "--platform" && argv[i + 1]) {
      opts.platform = argv[++i].trim();
    } else if (arg === "--bin-dir" && argv[i + 1]) {
      opts.binDir = argv[++i];
    } else if (arg === "--expect-version" && argv[i + 1]) {
      opts.expectVersion = argv[++i].trim();
    } else if (arg === "--release-tag" && argv[i + 1]) {
      opts.releaseTag = argv[++i].trim();
    } else if (arg === "--repo" && argv[i + 1]) {
      opts.repo = argv[++i].trim();
    } else if (arg === "--sync-repo-index") {
      opts.syncRepoIndex = true;
    } else if (arg === "--merge-index" && argv[i + 1]) {
      opts.mergeIndex = argv[++i];
    } else if (arg === "--release-assets-dir" && argv[i + 1]) {
      opts.releaseAssetsDir = argv[++i];
    } else if (arg === "--out-index" && argv[i + 1]) {
      opts.outIndex = argv[++i];
    } else if (arg === "--bundle-proxybridge-dir" && argv[i + 1]) {
      opts.bundleProxybridgeDir = argv[++i];
    } else if (arg === "--require-bundled-proxybridge") {
      opts.requireBundledProxybridge = true;
    }
  }
  return opts;
}

/**
 * 方案 B：仅在打包 `gemini` 插件的 Windows / Linux 目标时内嵌 `runtime/proxybridge/` 免外挂运行时；
 * macOS 目标始终跳过内嵌（借用上游已公证 `/Applications/ProxyBridge.app`）。
 */
function collectBundledProxyBridgeEntries(opts, spec, platform) {
  if (spec.id !== "gemini" || !isBundledProxyBridgePlatform(platform)) {
    return [];
  }

  let runtimeDir = "";
  if (opts.bundleProxybridgeDir) {
    const base = path.resolve(opts.repoRoot, opts.bundleProxybridgeDir);
    const platSub = path.join(base, platform);
    if (fs.existsSync(platSub) && fs.statSync(platSub).isDirectory()) {
      runtimeDir = platSub;
    } else if (fs.existsSync(base) && fs.statSync(base).isDirectory()) {
      runtimeDir = base;
    }
  } else {
    const autoDir = path.join(opts.repoRoot, "dist", "proxybridge-runtime", platform);
    if (fs.existsSync(autoDir) && fs.statSync(autoDir).isDirectory()) {
      runtimeDir = autoDir;
    }
  }

  const requiredFiles = requiredRuntimeFilesForPlatform(platform);
  if (!runtimeDir) {
    if (opts.requireBundledProxybridge) {
      throw new Error(
        `打包 gemini (${platform}) 需要内置 ProxyBridge 运行时，但未找到目录。请先执行: node scripts/fetch-proxybridge-runtime.mjs --platform ${platform} --out dist/proxybridge-runtime/${platform}`,
      );
    }
    return [];
  }

  for (const req of requiredFiles) {
    const reqPath = path.join(runtimeDir, req);
    if (!fs.existsSync(reqPath) || !fs.statSync(reqPath).isFile() || fs.statSync(reqPath).size === 0) {
      throw new Error(
        `内置 ProxyBridge 运行时目录 (${runtimeDir}) 缺少或为空的必需文件: ${req}`,
      );
    }
  }

  const fileNames = fs
    .readdirSync(runtimeDir, { withFileTypes: true })
    .filter((d) => d.isFile())
    .map((d) => d.name)
    .sort();

  const isLinux = platform.startsWith("linux-");
  return fileNames.map((name) => {
    const lower = name.toLowerCase();
    const executable = isLinux
      ? name === "ProxyBridge" || lower === "proxybridge"
      : lower.endsWith(".exe") || lower.endsWith(".dll");
    return {
      name: `runtime/proxybridge/${name}`,
      data: fs.readFileSync(path.join(runtimeDir, name)),
      executable,
    };
  });
}

function loadAndVerifyPluginManifest(repoRoot, spec, expectVersion) {
  const cargoVersion = readPluginCrateVersion(repoRoot, spec);
  const manifestPath = path.join(repoRoot, spec.crateDir, "plugin.json");
  const manifest = JSON.parse(fs.readFileSync(manifestPath, "utf8"));
  parseSemVerStrict(manifest.version);
  if (cargoVersion !== manifest.version) {
    throw new Error(
      `插件 ${spec.id} 版本冲突: Cargo.toml (${cargoVersion}) !== plugin.json (${manifest.version})`,
    );
  }
  if (expectVersion && manifest.version !== expectVersion) {
    throw new Error(
      `插件 ${spec.id} 版本 (${manifest.version}) 与期望版本 (--expect-version ${expectVersion}) 不一致`,
    );
  }
  return manifest;
}

function toHistoricalSnapshot(entry) {
  return {
    version: entry.version,
    apiVersion: entry.apiVersion || 1,
    ...(entry.minHostVersion ? { minHostVersion: entry.minHostVersion } : {}),
    ...(entry.maxHostVersion ? { maxHostVersion: entry.maxHostVersion } : {}),
    ...(entry.releaseTag ? { releaseTag: entry.releaseTag } : {}),
    ...(entry.releasedAt ? { releasedAt: entry.releasedAt } : {}),
    ...(entry.changelogZh ? { changelogZh: entry.changelogZh } : {}),
    ...(entry.changelogEn ? { changelogEn: entry.changelogEn } : {}),
    packages: entry.packages || {},
  };
}

function buildArchivedPreviousReleases(existingEntry, newVersion) {
  if (!existingEntry) {
    return [];
  }
  const candidates = [];
  if (
    existingEntry.version &&
    compareSemVer(existingEntry.version, newVersion) !== 0 &&
    existingEntry.packages &&
    Object.keys(existingEntry.packages).length > 0
  ) {
    candidates.push(toHistoricalSnapshot(existingEntry));
  }
  for (const old of existingEntry.previousReleases || []) {
    if (old && old.version && compareSemVer(old.version, newVersion) !== 0) {
      candidates.push(toHistoricalSnapshot(old));
    }
  }

  candidates.sort((a, b) => compareSemVer(b.version, a.version));
  const deduped = [];
  for (const item of candidates) {
    if (!deduped.some((d) => compareSemVer(d.version, item.version) === 0)) {
      deduped.push(item);
    }
    if (deduped.length >= MAX_PREVIOUS_RELEASES) {
      break;
    }
  }
  return deduped;
}

function runMergeReleaseIndex(opts) {
  if (!opts.plugin || opts.plugin === "all") {
    throw new Error("--merge-index 模式必须显式指定单个 --plugin <id>");
  }
  const spec = PLUGIN_CRATES.find((c) => c.id === opts.plugin);
  if (!spec) {
    throw new Error(`未知官方插件 ID: "${opts.plugin}"`);
  }
  if (!opts.releaseAssetsDir || !opts.outIndex) {
    throw new Error("--merge-index 模式必须同时提供 --release-assets-dir 与 --out-index");
  }

  const manifest = loadAndVerifyPluginManifest(opts.repoRoot, spec, opts.expectVersion);
  const version = manifest.version;
  const releaseTag = opts.releaseTag || manifest.releaseTag || `plugin-${spec.id}-v${version}`;
  if (releaseTag !== `plugin-${spec.id}-v${version}`) {
    throw new Error(
      `--release-tag (${releaseTag}) 与插件 ${spec.id} 版本 (${version}) 不匹配`,
    );
  }

  const assetsDirAbs = path.resolve(opts.repoRoot, opts.releaseAssetsDir);
  const baseUrl = `https://github.com/${opts.repo}/releases/download/${releaseTag}`;
  const packages = {};
  for (const plat of spec.targets) {
    const zipName = `${spec.binBase}-v${version}-${plat}.zip`;
    const filePath = path.join(assetsDirAbs, zipName);
    if (!fs.existsSync(filePath)) {
      throw new Error(`单插件发版附件缺失: ${filePath}`);
    }
    const buf = fs.readFileSync(filePath);
    if (buf.length === 0) {
      throw new Error(`单插件发版附件为空文件: ${filePath}`);
    }
    const sha256 = crypto.createHash("sha256").update(buf).digest("hex");
    packages[plat] = {
      url: `${baseUrl}/${encodeURIComponent(zipName)}`,
      sha256,
      sizeBytes: buf.length,
    };
  }

  let catalog = {
    schemaVersion: 1,
    repository: opts.repo,
    updatedAt: new Date().toISOString(),
    plugins: [],
  };
  const mergePathAbs = path.resolve(opts.repoRoot, opts.mergeIndex);
  if (fs.existsSync(mergePathAbs)) {
    const raw = fs.readFileSync(mergePathAbs, "utf8").trim();
    if (raw) {
      catalog = JSON.parse(raw);
    }
  }

  const existingList = Array.isArray(catalog.plugins) ? catalog.plugins : [];
  const existingEntry = existingList.find((p) => p.id === spec.id) || null;
  const previousReleases = buildArchivedPreviousReleases(existingEntry, version);

  const nowIso = new Date().toISOString();
  const updatedEntry = {
    id: manifest.id,
    name: manifest.name,
    vendor: manifest.vendor,
    version,
    apiVersion: manifest.apiVersion || 1,
    official: true,
    minHostVersion: manifest.minHostVersion || "0.3.0",
    ...(manifest.maxHostVersion ? { maxHostVersion: manifest.maxHostVersion } : {}),
    releaseTag,
    releasedAt: manifest.releasedAt || nowIso,
    ...(manifest.changelogZh ? { changelogZh: manifest.changelogZh } : {}),
    ...(manifest.changelogEn ? { changelogEn: manifest.changelogEn } : {}),
    summaryZh: manifest.summaryZh,
    summaryEn: manifest.summaryEn,
    capabilitiesZh: manifest.capabilitiesZh,
    capabilitiesEn: manifest.capabilitiesEn,
    supportedPlatforms: manifest.supportedPlatforms,
    packages,
    ...(previousReleases.length > 0 ? { previousReleases } : {}),
  };

  const nextPlugins = existingList.some((p) => p.id === spec.id)
    ? existingList.map((p) => (p.id === spec.id ? updatedEntry : p))
    : [...existingList, updatedEntry];

  // 按官方默认顺序稳定排列，未知插件保持原相对顺序在后
  const orderRank = (id) => {
    const idx = PLUGIN_CRATES.findIndex((c) => c.id === id);
    return idx >= 0 ? idx : 999;
  };
  nextPlugins.sort((a, b) => orderRank(a.id) - orderRank(b.id));

  const mergedCatalog = {
    schemaVersion: 1,
    repository: catalog.repository || opts.repo,
    updatedAt: nowIso,
    plugins: nextPlugins,
  };
  const outAbs = path.resolve(opts.repoRoot, opts.outIndex);
  fs.mkdirSync(path.dirname(outAbs), { recursive: true });
  fs.writeFileSync(outAbs, `${JSON.stringify(mergedCatalog, null, 2)}\n`);
  console.log(
    `[package-plugins] merged ${spec.id} v${version} into ${outAbs} (previousReleases=${previousReleases.length})`,
  );
}

function runPackageArchives(opts) {
  const platform = opts.platform || detectPlatformTarget();
  const selectedSpecs =
    opts.plugin === "all"
      ? PLUGIN_CRATES
      : PLUGIN_CRATES.filter((c) => c.id === opts.plugin);
  if (selectedSpecs.length === 0) {
    throw new Error(`未知插件 ID: "${opts.plugin}"（可选 codex | antigravity | gemini | all）`);
  }

  const isWindows = platform.startsWith("windows-");
  const binExt = isWindows ? ".exe" : "";
  const binDirAbs = path.resolve(opts.repoRoot, opts.binDir);
  const outDir = path.join(opts.repoRoot, "dist", "plugins");
  fs.mkdirSync(outDir, { recursive: true });

  const packagedEntries = [];
  const repoCatalogPlugins = [];

  for (const spec of PLUGIN_CRATES) {
    const manifest = loadAndVerifyPluginManifest(
      opts.repoRoot,
      spec,
      selectedSpecs.includes(spec) ? opts.expectVersion : "",
    );
    repoCatalogPlugins.push(buildRepoBranchPluginEntry(manifest, opts.repo));

    if (!selectedSpecs.includes(spec)) {
      continue;
    }
    if (spec.macosOnly && !platform.startsWith("macos-")) {
      continue;
    }

    const version = manifest.version;
    const releaseTag = manifest.releaseTag || `plugin-${spec.id}-v${version}`;
    const manifestForZip = {
      ...manifest,
      releaseTag,
    };

    const binFileName = `${spec.binBase}${binExt}`;
    const binPath = path.join(binDirAbs, binFileName);
    if (!fs.existsSync(binPath)) {
      throw new Error(
        `未找到已编译插件二进制: ${binPath}（请先执行 cargo build --release -p ${spec.crateName}）`,
      );
    }
    const iconPath = path.join(opts.repoRoot, spec.crateDir, "icon.svg");
    const bundledPbEntries = collectBundledProxyBridgeEntries(opts, spec, platform);
    const zipEntries = [
      {
        name: "plugin.json",
        data: `${JSON.stringify(manifestForZip, null, 2)}\n`,
        executable: false,
      },
      {
        name: "icon.svg",
        data: fs.readFileSync(iconPath),
        executable: false,
      },
      {
        name: `bin/${binFileName}`,
        data: fs.readFileSync(binPath),
        executable: true,
      },
      ...bundledPbEntries,
    ];

    const zipBuf = createZipBuffer(zipEntries);
    const sha256 = crypto.createHash("sha256").update(zipBuf).digest("hex");
    const zipName = `${spec.binBase}-v${version}-${platform}.zip`;
    const zipOutPath = path.join(outDir, zipName);
    fs.writeFileSync(zipOutPath, zipBuf);

    if (bundledPbEntries.length > 0) {
      console.log(
        `[package-plugins] bundled ${bundledPbEntries.length} ProxyBridge runtime file(s) into ${zipName}`,
      );
    }

    packagedEntries.push({
      id: manifest.id,
      name: manifest.name,
      vendor: manifest.vendor,
      version,
      apiVersion: manifest.apiVersion || 1,
      official: true,
      minHostVersion: manifest.minHostVersion || "0.3.0",
      ...(manifest.maxHostVersion ? { maxHostVersion: manifest.maxHostVersion } : {}),
      releaseTag,
      ...(manifest.changelogZh ? { changelogZh: manifest.changelogZh } : {}),
      ...(manifest.changelogEn ? { changelogEn: manifest.changelogEn } : {}),
      summaryZh: manifest.summaryZh,
      summaryEn: manifest.summaryEn,
      capabilitiesZh: manifest.capabilitiesZh,
      capabilitiesEn: manifest.capabilitiesEn,
      supportedPlatforms: manifest.supportedPlatforms,
      packages: {
        [platform]: {
          url: zipName,
          sha256,
          sizeBytes: zipBuf.length,
        },
      },
    });

    console.log(
      `[package-plugins] packaged ${zipName} (${zipBuf.length} bytes, sha256=${sha256})`,
    );
  }

  // 更新本地 dist/plugins/index.json：单插件打包时保留本地其它已打包插件并归档旧版至 previousReleases
  const localIndexPath = path.join(outDir, "index.json");
  let nextLocalPlugins = packagedEntries;
  if (fs.existsSync(localIndexPath)) {
    try {
      const prevLocal = JSON.parse(fs.readFileSync(localIndexPath, "utf8"));
      if (Array.isArray(prevLocal.plugins)) {
        const map = new Map(prevLocal.plugins.map((p) => [p.id, p]));
        for (const fresh of packagedEntries) {
          const oldEntry = map.get(fresh.id) || null;
          const previousReleases = buildArchivedPreviousReleases(oldEntry, fresh.version);
          map.set(fresh.id, {
            ...fresh,
            ...(previousReleases.length > 0 ? { previousReleases } : {}),
          });
        }
        nextLocalPlugins = Array.from(map.values());
      }
    } catch {
      nextLocalPlugins = packagedEntries;
    }
  }

  const localIndex = {
    schemaVersion: 1,
    repository: opts.repo,
    updatedAt: new Date().toISOString(),
    plugins: nextLocalPlugins,
  };
  fs.writeFileSync(localIndexPath, `${JSON.stringify(localIndex, null, 2)}\n`);

  if (opts.syncRepoIndex) {
    const repoPluginsDir = path.join(opts.repoRoot, "plugins");
    fs.mkdirSync(repoPluginsDir, { recursive: true });
    const repoIndex = {
      schemaVersion: 1,
      repository: opts.repo,
      plugins: repoCatalogPlugins,
    };
    fs.writeFileSync(
      path.join(repoPluginsDir, "index.json"),
      `${JSON.stringify(repoIndex, null, 2)}\n`,
    );
    console.log(`[package-plugins] updated plugins/index.json for ${opts.repo}`);
  }
}

function main() {
  const opts = parseArgs(process.argv);
  if (opts.mergeIndex) {
    runMergeReleaseIndex(opts);
  } else {
    runPackageArchives(opts);
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === __filename) {
  try {
    main();
  } catch (err) {
    console.error(`[package-plugins] ERROR: ${err.message || err}`);
    process.exit(1);
  }
}
