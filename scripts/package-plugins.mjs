#!/usr/bin/env node
/**
 * 将三大官方独立服务商插件（codex / antigravity / gemini）打包为独立 `.zip` 分发包，
 * 并生成带 SHA-256 与字节大小的 `dist/plugins/index.json`（及可选同步仓库 `plugins/index.json`）。
 *
 * 用法：
 *   node scripts/package-plugins.mjs [--platform macos-arm64|macos-x64|windows-x64] [--bin-dir target/release] [--release-tag v0.2.5] [--sync-repo-index]
 */

import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import zlib from "node:zlib";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, "..");

const PLUGIN_CRATES = [
  { id: "codex", crateDir: "crates/swivox-plugin-codex", binBase: "swivox-plugin-codex" },
  { id: "antigravity", crateDir: "crates/swivox-plugin-antigravity", binBase: "swivox-plugin-antigravity" },
  { id: "gemini", crateDir: "crates/swivox-plugin-gemini", binBase: "swivox-plugin-gemini", macosOnly: true },
];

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

function readWorkspaceVersion() {
  const cargoToml = fs.readFileSync(path.join(REPO_ROOT, "Cargo.toml"), "utf8");
  const match = cargoToml.match(/\[workspace\.package\][\s\S]*?^\s*version\s*=\s*"([^"]+)"/m);
  if (!match) {
    throw new Error("未能从根 Cargo.toml 读取 [workspace.package] version");
  }
  return match[1].trim();
}

// 纯内置 CRC-32 表与跨平台 ZIP 打包器（在 macOS / Linux / Windows 上统一写入 Unix 0755/0644 权限位，零外部依赖）
const CRC32_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let i = 0; i < 256; i++) {
    let c = i;
    for (let k = 0; k < 8; k++) {
      c = (c & 1) ? (0xedb88320 ^ (c >>> 1)) : (c >>> 1);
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

    // Local file header (30 bytes + filename)
    const localHdr = Buffer.alloc(30);
    localHdr.writeUInt32LE(0x04034b50, 0);
    localHdr.writeUInt16LE(20, 4); // version needed: 2.0
    localHdr.writeUInt16LE(0x0800, 6); // UTF-8 filename flag
    localHdr.writeUInt16LE(8, 8); // method: deflate
    localHdr.writeUInt16LE(0, 10); // mod time
    localHdr.writeUInt16LE(0x5821, 12); // fixed mod date (2024-01-01)
    localHdr.writeUInt32LE(crc, 14);
    localHdr.writeUInt32LE(compressed.length, 18);
    localHdr.writeUInt32LE(rawData.length, 22);
    localHdr.writeUInt16LE(nameBuf.length, 26);
    localHdr.writeUInt16LE(0, 28);

    localParts.push(localHdr, nameBuf, compressed);

    // Central directory header (46 bytes + filename)
    const centralHdr = Buffer.alloc(46);
    centralHdr.writeUInt32LE(0x02014b50, 0);
    centralHdr.writeUInt16LE((3 << 8) | 20, 4); // version made by Unix (3) + 2.0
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
    platform: "",
    binDir: process.env.BINARY_DIR || "target/release",
    releaseTag: process.env.RELEASE_TAG || "",
    repo: process.env.GITHUB_REPOSITORY || "aurorax-neo/swivox",
    syncRepoIndex: false,
  };
  for (let i = 2; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--platform" && argv[i + 1]) {
      opts.platform = argv[++i];
    } else if (arg === "--bin-dir" && argv[i + 1]) {
      opts.binDir = argv[++i];
    } else if (arg === "--release-tag" && argv[i + 1]) {
      opts.releaseTag = argv[++i];
    } else if (arg === "--repo" && argv[i + 1]) {
      opts.repo = argv[++i];
    } else if (arg === "--sync-repo-index") {
      opts.syncRepoIndex = true;
    }
  }
  if (!opts.platform) {
    opts.platform = detectPlatformTarget();
  }
  return opts;
}

function buildRepoBranchIndexEntry(manifest, version, repo) {
  const platforms = manifest.id === "gemini"
    ? ["macos-arm64", "macos-x64"]
    : ["macos-arm64", "macos-x64", "windows-x64"];
  const packages = {};
  for (const plat of platforms) {
    const zipName = `swivox-plugin-${manifest.id}-${plat}.zip`;
    packages[plat] = {
      url: `https://github.com/${repo}/releases/latest/download/${zipName}`,
    };
  }
  return {
    id: manifest.id,
    name: manifest.name,
    vendor: manifest.vendor,
    version,
    official: true,
    minHostVersion: manifest.minHostVersion || version,
    summaryZh: manifest.summaryZh,
    summaryEn: manifest.summaryEn,
    capabilitiesZh: manifest.capabilitiesZh,
    capabilitiesEn: manifest.capabilitiesEn,
    supportedPlatforms: manifest.supportedPlatforms,
    packages,
  };
}

function main() {
  const opts = parseArgs(process.argv);
  const wsVersion = readWorkspaceVersion();
  const version = opts.releaseTag ? opts.releaseTag.replace(/^[vV]/, "") : wsVersion;
  const isWindows = opts.platform.startsWith("windows-");
  const binExt = isWindows ? ".exe" : "";
  const binDirAbs = path.resolve(REPO_ROOT, opts.binDir);
  const outDir = path.join(REPO_ROOT, "dist", "plugins");
  fs.mkdirSync(outDir, { recursive: true });

  const localCatalogPlugins = [];
  const repoCatalogPlugins = [];

  for (const spec of PLUGIN_CRATES) {
    const crateAbs = path.join(REPO_ROOT, spec.crateDir);
    const manifestRaw = fs.readFileSync(path.join(crateAbs, "plugin.json"), "utf8");
    const manifest = JSON.parse(manifestRaw);
    manifest.version = version;

    repoCatalogPlugins.push(buildRepoBranchIndexEntry(manifest, version, opts.repo));

    if (spec.macosOnly && !opts.platform.startsWith("macos-")) {
      continue;
    }

    const binFileName = `${spec.binBase}${binExt}`;
    const binPath = path.join(binDirAbs, binFileName);
    if (!fs.existsSync(binPath)) {
      throw new Error(`未找到已编译插件二进制: ${binPath}（请先执行 cargo build --release -p ${spec.binBase}）`);
    }
    const iconPath = path.join(crateAbs, "icon.svg");
    const zipEntries = [
      {
        name: "plugin.json",
        data: `${JSON.stringify(manifest, null, 2)}\n`,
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
    ];

    const zipBuf = createZipBuffer(zipEntries);
    const sha256 = crypto.createHash("sha256").update(zipBuf).digest("hex");
    const zipName = `${spec.binBase}-${opts.platform}.zip`;
    const zipOutPath = path.join(outDir, zipName);
    fs.writeFileSync(zipOutPath, zipBuf);

    localCatalogPlugins.push({
      id: manifest.id,
      name: manifest.name,
      vendor: manifest.vendor,
      version,
      official: true,
      minHostVersion: manifest.minHostVersion || version,
      summaryZh: manifest.summaryZh,
      summaryEn: manifest.summaryEn,
      capabilitiesZh: manifest.capabilitiesZh,
      capabilitiesEn: manifest.capabilitiesEn,
      supportedPlatforms: manifest.supportedPlatforms,
      packages: {
        [opts.platform]: {
          url: zipName,
          sha256,
          sizeBytes: zipBuf.length,
        },
      },
    });

    console.log(`[package-plugins] packaged ${zipName} (${zipBuf.length} bytes, sha256=${sha256})`);
  }

  const localIndex = {
    schemaVersion: 1,
    repository: opts.repo,
    updatedAt: new Date().toISOString(),
    plugins: localCatalogPlugins,
  };
  fs.writeFileSync(
    path.join(outDir, "index.json"),
    `${JSON.stringify(localIndex, null, 2)}\n`,
  );

  if (opts.syncRepoIndex) {
    const repoPluginsDir = path.join(REPO_ROOT, "plugins");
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

main();
