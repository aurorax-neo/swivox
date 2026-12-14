#!/usr/bin/env node
/**
 * 拉取并校验 MIT 开源上游 `InterceptSuite/ProxyBridge` 官方发布包，提取 Windows / Linux
 * 插件内置免外挂运行时文件至目标目录（供 `scripts/package-plugins.mjs` 打入 Gemini 插件包）。
 *
 * 方案 B 跨平台策略：
 *   - Windows (windows-x64): 从官方 NSIS 安装包无执行静默提取（7z）`ProxyBridge_CLI.exe`、
 *     `ProxyBridgeCore.dll`、`WinDivert.dll`、`WinDivert64.sys` + MIT 许可与元数据；
 *   - Linux (linux-x64 / linux-arm64): 从官方 `.tar.gz` 安全提取纯 glibc 自包含 `ProxyBridge`
 *     二进制并校验 ELF 架构头 + MIT 许可与元数据；
 *   - macOS (macos-*): 显式跳过内置，继续借用上游已公证 `/Applications/ProxyBridge.app`。
 *
 * 用法：
 *   node scripts/fetch-proxybridge-runtime.mjs --platform <windows-x64|linux-x64|linux-arm64> --out <dir>
 *     [--releases-api-url <url>] [--asset-file <local-archive>] [--tag-name <tag>]
 */

import { execFileSync } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __filename = fileURLToPath(import.meta.url);

export const UPSTREAM_REPO = "InterceptSuite/ProxyBridge";
export const UPSTREAM_RELEASES_API =
  "https://api.github.com/repos/InterceptSuite/ProxyBridge/releases?per_page=15";
export const WINDOWS_REQUIRED_FILES = [
  "ProxyBridge_CLI.exe",
  "ProxyBridgeCore.dll",
  "WinDivert.dll",
  "WinDivert64.sys",
];
export const LINUX_REQUIRED_FILES = ["ProxyBridge"];
const MAX_DOWNLOAD_BYTES = 64 * 1024 * 1024;

export const UPSTREAM_MIT_LICENSE_TEXT = `MIT License

Copyright (c) 2025 Anof-cyber/InterceptSuite

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
`;

export const UPSTREAM_WINDIVERT_LGPL_NOTICE_TEXT = `WinDivert (WinDivert.dll / WinDivert64.sys) — Third-Party License Notice

WinDivert is Copyright (C) 2018 basil (https://reqrypt.org/windivert.html)
and is distributed under the GNU Lesser General Public License v3.0 or later
(LGPL-3.0-or-later).

Upstream Repository & Complete Corresponding Source Code:
  https://github.com/basil00/Divert

License Text (GNU Lesser General Public License v3.0):
  https://www.gnu.org/licenses/lgpl-3.0.txt
  https://github.com/basil00/Divert/blob/master/LICENSE

ProxyBridge_CLI.exe / ProxyBridgeCore.dll dynamically link against unmodified,
Microsoft WHQL-signed WinDivert.dll and WinDivert64.sys binaries extracted from
the official InterceptSuite/ProxyBridge Windows release. Users may replace
WinDivert.dll inside runtime/proxybridge/ with a compatible modified LGPL build.
`;

export function parseSha256DigestHex(raw) {
  if (typeof raw !== "string") return null;
  const stripped = raw.trim().replace(/^sha256:/i, "").trim().toLowerCase();
  return /^[0-9a-f]{64}$/.test(stripped) ? stripped : null;
}

export function sha256Hex(buf) {
  return crypto.createHash("sha256").update(buf).digest("hex");
}

export function extractVersionFromTagOrAsset(tagName, assetName) {
  for (const text of [tagName || "", assetName || ""]) {
    const m = String(text).match(/v?(\d+\.\d+\.\d+)/i);
    if (m) return m[1];
  }
  return "0.0.0";
}

export function isBundledProxyBridgePlatform(platform) {
  const norm = String(platform || "").trim().toLowerCase();
  return norm.startsWith("windows-") || norm.startsWith("linux-");
}

export function requiredRuntimeFilesForPlatform(platform) {
  const norm = String(platform || "").trim().toLowerCase();
  if (norm.startsWith("windows-")) return [...WINDOWS_REQUIRED_FILES];
  if (norm.startsWith("linux-")) return [...LINUX_REQUIRED_FILES];
  return [];
}

/**
 * 从 GitHub Releases 数组筛选适配目标平台的最新正式资产。
 * macOS 返回 `null`（方案 B 明确不内置 macOS 扩展，使用上游已公证 ProxyBridge.app）。
 */
export function selectPlatformReleaseAsset(releases, platform) {
  if (!Array.isArray(releases)) {
    throw new Error("GitHub Releases 响应格式无效（预期为数组）");
  }
  const norm = String(platform || "").trim().toLowerCase();
  if (norm.startsWith("macos-")) {
    return null;
  }
  const isWindows = norm === "windows-x64";
  const isLinuxX64 = norm === "linux-x64";
  const isLinuxArm64 = norm === "linux-arm64";
  if (!isWindows && !isLinuxX64 && !isLinuxArm64) {
    throw new Error(
      `不支持内置 ProxyBridge 的目标平台: "${platform}"（支持 windows-x64 | linux-x64 | linux-arm64）`,
    );
  }

  for (const rel of releases) {
    if (!rel || rel.draft === true || rel.prerelease === true) continue;
    const tagName = String(rel.tag_name || "").trim();
    const assets = Array.isArray(rel.assets) ? rel.assets : [];

    let bestScore = 0;
    let best = null;
    for (const asset of assets) {
      const name = String(asset?.name || "").trim();
      const url = String(asset?.browser_download_url || "").trim();
      if (!name || !url) continue;
      const lower = name.toLowerCase();
      if (lower.endsWith(".sha256") || lower.endsWith(".sig") || lower.endsWith(".asc")) continue;

      let score = 0;
      if (isWindows) {
        if (lower.endsWith(".exe") && lower.includes("setup")) score = 3;
        else if (lower.endsWith(".exe")) score = 2;
      } else if (lower.endsWith(".tar.gz")) {
        const hasArm = lower.includes("arm64") || lower.includes("aarch64");
        const hasX64 = lower.includes("x64") || lower.includes("amd64") || lower.includes("x86_64");
        if ((isLinuxArm64 && hasArm) || (isLinuxX64 && hasX64)) score = 3;
      }

      if (score > bestScore) {
        bestScore = score;
        best = {
          tagName,
          version: extractVersionFromTagOrAsset(tagName, name),
          assetName: name,
          downloadUrl: url,
          sizeBytes: Number(asset.size || 0),
          sha256Hex: parseSha256DigestHex(asset.digest),
        };
      }
    }
    if (best) return best;
  }

  throw new Error(`未在 ${UPSTREAM_REPO} 官方 Releases 中找到适配 ${platform} 的发布包`);
}

function find7zBinary() {
  const candidates =
    process.platform === "win32"
      ? [
          "7z.exe",
          "7z",
          "C:\\Program Files\\7-Zip\\7z.exe",
          "C:\\Program Files (x86)\\7-Zip\\7z.exe",
        ]
      : ["7z", "7zz"];

  for (const cand of candidates) {
    try {
      execFileSync(cand, ["i"], { stdio: "pipe" });
      return cand;
    } catch {
      // try next
    }
  }
  throw new Error(
    "未找到 7-Zip (`7z`/`7zz`)，无法无执行提取 Windows NSIS 安装包中的 ProxyBridge 运行时文件",
  );
}

function findFileRecursiveCaseInsensitive(rootDir, targetFileName) {
  const wanted = targetFileName.toLowerCase();
  const queue = [rootDir];
  while (queue.length > 0) {
    const dir = queue.shift();
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) {
        queue.push(full);
      } else if (entry.isFile() && entry.name.toLowerCase() === wanted) {
        return full;
      }
    }
  }
  return null;
}

export function verifyLinuxElfHeader(buf, platform) {
  if (buf.length < 20) {
    throw new Error("Linux ProxyBridge 二进制过小，无法校验 ELF 头");
  }
  if (buf[0] !== 0x7f || buf[1] !== 0x45 || buf[2] !== 0x4c || buf[3] !== 0x46) {
    throw new Error("提取的 Linux ProxyBridge 文件不是合法的 ELF 可执行文件");
  }
  const eMachine = buf.readUInt16LE(18);
  const expectedMachine = platform === "linux-arm64" ? 0xb7 : 0x3e;
  if (eMachine !== expectedMachine) {
    throw new Error(
      `Linux ProxyBridge ELF 架构不匹配: 平台 ${platform} 预期 e_machine=0x${expectedMachine.toString(16)}，实际 0x${eMachine.toString(16)}`,
    );
  }
}

export function extractLinuxTarballToDir(archivePath, outDir, platform, { skipElfCheck = false } = {}) {
  const listOut = execFileSync("tar", ["-tzf", archivePath], { encoding: "utf8" });
  const targetEntry = listOut
    .split(/\r?\n/)
    .map((line) => line.trim())
    .find((line) => {
      if (!line || line.startsWith("/") || line.includes("..")) return false;
      const base = path.posix.basename(line);
      return base === "ProxyBridge" || base.toLowerCase() === "proxybridge";
    });
  if (!targetEntry) {
    throw new Error(`Linux 压缩包 ${archivePath} 中未找到 ProxyBridge 二进制`);
  }

  const binBuf = execFileSync("tar", ["-xzOf", archivePath, targetEntry], {
    maxBuffer: MAX_DOWNLOAD_BYTES,
  });
  if (!binBuf || binBuf.length === 0) {
    throw new Error("解压得到的 Linux ProxyBridge 二进制为空");
  }
  if (!skipElfCheck) {
    verifyLinuxElfHeader(binBuf, platform);
  }

  fs.mkdirSync(outDir, { recursive: true });
  const dest = path.join(outDir, "ProxyBridge");
  fs.writeFileSync(dest, binBuf, { mode: 0o755 });
  try {
    fs.chmodSync(dest, 0o755);
  } catch {
    // non-unix fallback
  }
  return [
    {
      name: "ProxyBridge",
      sha256: sha256Hex(binBuf),
      sizeBytes: binBuf.length,
    },
  ];
}

export function extractWindowsInstallerToDir(archivePath, outDir, { sevenZipBin = null } = {}) {
  const bin7z = sevenZipBin || find7zBinary();
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "swivox-pb-nsis-"));
  try {
    execFileSync(bin7z, ["x", "-y", `-o${tmpDir}`, archivePath], { stdio: "pipe" });
    fs.mkdirSync(outDir, { recursive: true });

    const extracted = [];
    for (const reqName of WINDOWS_REQUIRED_FILES) {
      const found = findFileRecursiveCaseInsensitive(tmpDir, reqName);
      if (!found) {
        throw new Error(`Windows ProxyBridge 安装包中缺少必需文件: ${reqName}`);
      }
      const data = fs.readFileSync(found);
      if (data.length < 2 || data[0] !== 0x4d || data[1] !== 0x5a) {
        throw new Error(`提取的 Windows 文件 ${reqName} 不是合法的 PE 二进制（缺少 MZ 头）`);
      }
      const dest = path.join(outDir, reqName);
      fs.writeFileSync(dest, data);
      extracted.push({
        name: reqName,
        sha256: sha256Hex(data),
        sizeBytes: data.length,
      });
    }
    return extracted;
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

async function fetchBuffer(url, headers = {}) {
  const resp = await fetch(url, { headers, redirect: "follow" });
  if (!resp.ok) {
    throw new Error(`请求失败 (${resp.status} ${resp.statusText}): ${url}`);
  }
  const arrBuf = await resp.arrayBuffer();
  const buf = Buffer.from(arrBuf);
  if (buf.length === 0) {
    throw new Error(`下载响应体为空: ${url}`);
  }
  if (buf.length > MAX_DOWNLOAD_BYTES) {
    throw new Error(`下载文件超过安全大小上限 (64 MB): ${url}`);
  }
  return buf;
}

function buildGithubHeaders() {
  const headers = {
    Accept: "application/vnd.github+json",
    "User-Agent": "Swivox-ProxyBridge-Bundler/1.0",
  };
  const token = process.env.GH_TOKEN || process.env.GITHUB_TOKEN || "";
  if (token.trim()) {
    headers.Authorization = `Bearer ${token.trim()}`;
  }
  return headers;
}

function parseArgs(argv) {
  const opts = {
    platform: "",
    out: "",
    releasesApiUrl: UPSTREAM_RELEASES_API,
    assetFile: "",
    tagName: "",
  };
  for (let i = 2; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--platform" && argv[i + 1]) opts.platform = argv[++i].trim();
    else if (a === "--out" && argv[i + 1]) opts.out = argv[++i].trim();
    else if (a === "--releases-api-url" && argv[i + 1]) opts.releasesApiUrl = argv[++i].trim();
    else if (a === "--asset-file" && argv[i + 1]) opts.assetFile = argv[++i].trim();
    else if (a === "--tag-name" && argv[i + 1]) opts.tagName = argv[++i].trim();
  }
  return opts;
}

export async function fetchAndStageProxyBridgeRuntime(opts) {
  const platform = String(opts.platform || "").trim().toLowerCase();
  if (!platform) {
    throw new Error("必须指定 --platform <windows-x64|linux-x64|linux-arm64|macos-* >");
  }
  if (platform.startsWith("macos-")) {
    console.log(
      `[fetch-proxybridge] ${platform} 使用上游已公证 /Applications/ProxyBridge.app（方案 B），跳过插件内嵌运行时`,
    );
    return { skipped: true, platform };
  }
  if (!opts.out) {
    throw new Error("必须指定 --out <目录>");
  }

  const outDir = path.resolve(opts.out);
  let archivePath = "";
  let tmpDownloadDir = "";
  let metaTag = opts.tagName || "";
  let metaVersion = "0.0.0";
  let metaAssetName = "";
  let metaAssetSha256 = "";

  try {
    if (opts.assetFile) {
      archivePath = path.resolve(opts.assetFile);
      if (!fs.existsSync(archivePath)) {
        throw new Error(`指定的本地安装包不存在: ${archivePath}`);
      }
      const rawBuf = fs.readFileSync(archivePath);
      metaAssetName = path.basename(archivePath);
      metaAssetSha256 = sha256Hex(rawBuf);
      metaVersion = extractVersionFromTagOrAsset(metaTag, metaAssetName);
      if (!metaTag) metaTag = `v${metaVersion}`;
    } else {
      const ghHeaders = buildGithubHeaders();
      const relBuf = await fetchBuffer(opts.releasesApiUrl, ghHeaders);
      const releases = JSON.parse(relBuf.toString("utf8"));
      const asset = selectPlatformReleaseAsset(releases, platform);
      if (!asset) {
        return { skipped: true, platform };
      }

      console.log(
        `[fetch-proxybridge] downloading ${asset.assetName} (${asset.tagName}) for ${platform}...`,
      );
      const assetBuf = await fetchBuffer(asset.downloadUrl, {
        "User-Agent": "Swivox-ProxyBridge-Bundler/1.0",
      });
      const actualSha = sha256Hex(assetBuf);
      if (asset.sha256Hex && actualSha !== asset.sha256Hex) {
        throw new Error(
          `${asset.assetName} SHA-256 校验失败: 预期 ${asset.sha256Hex}，实际 ${actualSha}`,
        );
      }

      tmpDownloadDir = fs.mkdtempSync(path.join(os.tmpdir(), "swivox-pb-dl-"));
      archivePath = path.join(tmpDownloadDir, path.basename(asset.assetName));
      fs.writeFileSync(archivePath, assetBuf);
      metaTag = asset.tagName;
      metaVersion = asset.version;
      metaAssetName = asset.assetName;
      metaAssetSha256 = actualSha;
    }

    const files = platform.startsWith("windows-")
      ? extractWindowsInstallerToDir(archivePath, outDir)
      : extractLinuxTarballToDir(archivePath, outDir, platform);

    const licensePath = path.join(outDir, "LICENSE-ProxyBridge-MIT.txt");
    fs.writeFileSync(licensePath, UPSTREAM_MIT_LICENSE_TEXT, "utf8");
    if (platform.startsWith("windows-")) {
      fs.writeFileSync(
        path.join(outDir, "LICENSE-WinDivert-LGPL-3.0.txt"),
        UPSTREAM_WINDIVERT_LGPL_NOTICE_TEXT,
        "utf8",
      );
    }

    const metadata = {
      schemaVersion: 1,
      upstream: UPSTREAM_REPO,
      license: "MIT",
      platform,
      tagName: metaTag,
      version: metaVersion,
      assetName: metaAssetName,
      assetSha256: metaAssetSha256,
      files,
    };
    fs.writeFileSync(
      path.join(outDir, "proxybridge-runtime.json"),
      `${JSON.stringify(metadata, null, 2)}\n`,
      "utf8",
    );

    console.log(
      `[fetch-proxybridge] staged ${platform} v${metaVersion} (${files.map((f) => f.name).join(", ")}) -> ${outDir}`,
    );
    return { skipped: false, platform, outDir, metadata };
  } finally {
    if (tmpDownloadDir) {
      fs.rmSync(tmpDownloadDir, { recursive: true, force: true });
    }
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === __filename) {
  fetchAndStageProxyBridgeRuntime(parseArgs(process.argv)).catch((err) => {
    console.error(`[fetch-proxybridge] ERROR: ${err.message || err}`);
    process.exit(1);
  });
}
