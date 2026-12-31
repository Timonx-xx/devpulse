#!/usr/bin/env node
/**
 * 扫描 Tauri 打包产物与 `.sig` 签名文件，整理到发布目录并生成/合并 `latest.json`。
 *
 * 用法示例：
 *   node scripts/generate-latest-json.mjs \
 *     --tag v0.2.29-v2-rust.abc1234 \
 *     --repo Timonx-xx/miaomo \
 *     --target-dir ../../target \
 *     --out-dir dist-release/v0.2.29-v2-rust.abc1234 \
 *     --notes "修复若干问题并支持应用内静默更新"
 */

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const DEFAULT_REPO = "Timonx-xx/miaomo";

const SEMVER_CORE_RE = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/;
const SEMVER_IDENT_RE = /^[0-9A-Za-z-]+$/;
const NUMERIC_LEADING_ZERO_RE = /^0\d+$/;

/**
 * 去掉标签前导 v/V，并按严格 SemVer 2.0.0（与 Rust `semver` crate / Tauri CLI 一致）校验。
 */
export function normalizeVersion(tagOrVersion) {
  const raw = String(tagOrVersion ?? "").trim();
  const stripped = raw.replace(/^[vV]/, "");
  if (!stripped) {
    throw new Error(`无效版本号或发布标签「${raw}」，需满足严格 SemVer 2.0.0（如 v0.2.76 或 v0.2.76-v2-rust.g03623308）`);
  }

  const plusIdx = stripped.indexOf("+");
  const beforeBuild = plusIdx === -1 ? stripped : stripped.slice(0, plusIdx);
  const buildMeta = plusIdx === -1 ? null : stripped.slice(plusIdx + 1);

  const dashIdx = beforeBuild.indexOf("-");
  const core = dashIdx === -1 ? beforeBuild : beforeBuild.slice(0, dashIdx);
  const prerelease = dashIdx === -1 ? null : beforeBuild.slice(dashIdx + 1);

  if (!SEMVER_CORE_RE.test(core)) {
    throw new Error(
      `无效版本号或发布标签「${raw}」：主版本号段「${core}」必须为无前导零的三段数字（如 0.2.76）`,
    );
  }

  if (prerelease !== null) {
    if (!prerelease) {
      throw new Error(`无效版本号或发布标签「${raw}」：预发布标识不能为空`);
    }
    for (const seg of prerelease.split(".")) {
      if (!seg || !SEMVER_IDENT_RE.test(seg)) {
        throw new Error(
          `无效版本号或发布标签「${raw}」：预发布段「${seg}」仅允许非空 ASCII 字母、数字或连字符`,
        );
      }
      if (NUMERIC_LEADING_ZERO_RE.test(seg)) {
        throw new Error(
          `无效版本号或发布标签「${raw}」：纯数字预发布段「${seg}」包含前导 0，违反 SemVer 2.0.0 规范且会被 Tauri CLI 拒绝；请改用纯版本号（如 v${core}）或为短提交号加 g 前缀（如 v${core}-v2-rust.g${seg}）`,
        );
      }
    }
  }

  if (buildMeta !== null) {
    if (!buildMeta) {
      throw new Error(`无效版本号或发布标签「${raw}」：构建元数据不能为空`);
    }
    for (const seg of buildMeta.split(".")) {
      if (!seg || !SEMVER_IDENT_RE.test(seg)) {
        throw new Error(
          `无效版本号或发布标签「${raw}」：构建元数据段「${seg}」仅允许非空 ASCII 字母、数字或连字符`,
        );
      }
    }
  }

  return stripped;
}

/**
 * 解析严格 SemVer 2.0.0 为可比较结构（忽略 build metadata）。
 */
function parseSemverParts(tagOrVersion) {
  const norm = normalizeVersion(tagOrVersion);
  const beforeBuild = norm.split("+")[0];
  const dashIdx = beforeBuild.indexOf("-");
  const coreStr = dashIdx === -1 ? beforeBuild : beforeBuild.slice(0, dashIdx);
  const preStr = dashIdx === -1 ? null : beforeBuild.slice(dashIdx + 1);
  const [major, minor, patch] = coreStr.split(".").map((n) => Number.parseInt(n, 10));
  const pre = preStr ? preStr.split(".") : [];
  return { major, minor, patch, pre };
}

/**
 * 按 SemVer 2.0.0 §11 比较两个版本/标签，返回 -1 / 0 / 1。
 */
export function compareSemver(a, b) {
  const pa = parseSemverParts(a);
  const pb = parseSemverParts(b);
  if (pa.major !== pb.major) return pa.major < pb.major ? -1 : 1;
  if (pa.minor !== pb.minor) return pa.minor < pb.minor ? -1 : 1;
  if (pa.patch !== pb.patch) return pa.patch < pb.patch ? -1 : 1;
  if (pa.pre.length === 0 && pb.pre.length === 0) return 0;
  if (pa.pre.length === 0) return 1;
  if (pb.pre.length === 0) return -1;
  const len = Math.max(pa.pre.length, pb.pre.length);
  for (let i = 0; i < len; i++) {
    const sa = pa.pre[i];
    const sb = pb.pre[i];
    if (sa === undefined) return -1;
    if (sb === undefined) return 1;
    if (sa === sb) continue;
    const na = /^\d+$/.test(sa);
    const nb = /^\d+$/.test(sb);
    if (na && nb) {
      const da = BigInt(sa);
      const db = BigInt(sb);
      if (da !== db) return da < db ? -1 : 1;
    } else if (na !== nb) {
      return na ? -1 : 1;
    } else {
      return sa < sb ? -1 : 1;
    }
  }
  return 0;
}

/**
 * 判断待发布的正式版 tag 是否应标记为 GitHub Release Latest，并给出线上最大正式版标签（用于防并发竞态覆盖）。
 */
export function resolveLatestDecision(targetTag, releases = [], { isPrerelease = false } = {}) {
  normalizeVersion(targetTag);
  const stableTags = [];
  let currentLatestTag = null;
  for (const rel of releases) {
    const tag = String(rel?.tagName ?? rel?.tag_name ?? "").trim();
    if (!tag) continue;
    const draft = Boolean(rel?.isDraft ?? rel?.draft);
    const pre = Boolean(rel?.isPrerelease ?? rel?.prerelease);
    const latest = Boolean(rel?.isLatest ?? rel?.latest);
    if (latest && !draft) currentLatestTag = tag;
    if (draft || pre) continue;
    try {
      normalizeVersion(tag);
      stableTags.push(tag);
    } catch {
      /* 忽略非 SemVer 历史标签 */
    }
  }

  let highestExisting = null;
  for (const t of stableTags) {
    if (!highestExisting || compareSemver(t, highestExisting) > 0) {
      highestExisting = t;
    }
  }

  const shouldMarkLatest = !isPrerelease && (!highestExisting || compareSemver(targetTag, highestExisting) >= 0);
  let highestStableTag = highestExisting;
  if (!isPrerelease && (!highestStableTag || compareSemver(targetTag, highestStableTag) > 0)) {
    highestStableTag = targetTag;
  }

  // 与 currentLatestTag 比较：用于在全平台产物齐全后再提升 Latest，避免把尚未完成 macOS 构建的更高版本提前标为 Latest。
  let currentLatestSemver = null;
  if (currentLatestTag) {
    try {
      normalizeVersion(currentLatestTag);
      currentLatestSemver = currentLatestTag;
    } catch {
      currentLatestSemver = null;
    }
  }
  const shouldPromoteTarget =
    !isPrerelease && (!currentLatestSemver || compareSemver(targetTag, currentLatestSemver) >= 0);

  return {
    shouldMarkLatest,
    shouldPromoteTarget,
    highestStableTag,
    highestExistingStableTag: highestExisting,
    currentLatestTag,
  };
}

/**
 * 生成 GitHub Release 资产直链（对标签与文件名逐段做 URL 编码）。
 */
export function buildReleaseAssetUrl(repo, tag, fileName) {
  const cleanRepo = String(repo).trim().replace(/^\/+|\/+$/g, "");
  return `https://github.com/${cleanRepo}/releases/download/${encodeURIComponent(tag)}/${encodeURIComponent(fileName)}`;
}

/**
 * 读取 `.sig` 文件内容并做基本格式校验（Tauri minisign 签名为单行或多行 Base64 字符串）。
 */
export function readSignatureFile(sigPath) {
  if (!fs.existsSync(sigPath)) {
    throw new Error(`缺少签名文件：${sigPath}（请确认打包时已提供 TAURI_SIGNING_PRIVATE_KEY）`);
  }
  const content = fs.readFileSync(sigPath, "utf8").trim();
  if (!content) {
    throw new Error(`签名文件为空：${sigPath}`);
  }
  return content;
}

/**
 * 扫描 Tauri `target/` 下已生成的 updater 产物与配套 `.sig` 文件。
 * 返回平台条目列表与需要一起上传的辅助安装包（如 `.dmg`）。
 * `macArch` 指定时只取该架构（aarch64 / x86_64 / universal），避免带上 target/ 里其他架构的旧产物。
 */
export function discoverUpdaterArtifacts(targetDir, version, onlyTarget = null, macArch = null) {
  const platforms = [];
  const extraFiles = [];

  const wantWin = !onlyTarget || onlyTarget === "win" || onlyTarget === "windows";
  const wantMac = !onlyTarget || onlyTarget === "mac" || onlyTarget === "macos" || onlyTarget === "darwin";

  if (wantWin) {
    const nsisDirs = [
      path.join(targetDir, "x86_64-pc-windows-msvc", "release", "bundle", "nsis"),
      path.join(targetDir, "release", "bundle", "nsis"),
    ];
    for (const dir of nsisDirs) {
      if (!fs.existsSync(dir)) continue;
      const entries = fs.readdirSync(dir);
      const setupExe = entries
        .filter((f) => f.endsWith("-setup.exe"))
        .sort((a, b) => fs.statSync(path.join(dir, b)).mtimeMs - fs.statSync(path.join(dir, a)).mtimeMs)[0];
      if (!setupExe) continue;
      const exePath = path.join(dir, setupExe);
      const sigPath = `${exePath}.sig`;
      platforms.push({
        platform: "windows-x86_64",
        sourceFile: exePath,
        sigFile: sigPath,
        uploadName: setupExe,
      });
      break;
    }
  }

  if (wantMac) {
    const allCandidates = [
      {
        platform: "darwin-aarch64",
        arch: "aarch64",
        archSuffix: "aarch64",
        bundleDir: path.join(targetDir, "aarch64-apple-darwin", "release", "bundle"),
      },
      {
        platform: "darwin-x86_64",
        arch: "x86_64",
        archSuffix: "x64",
        bundleDir: path.join(targetDir, "x86_64-apple-darwin", "release", "bundle"),
      },
      // 通用包同时供两种架构更新，清单中两个平台指向同一文件
      ...["darwin-aarch64", "darwin-x86_64"].map((platform) => ({
        platform,
        arch: "universal",
        archSuffix: "universal",
        bundleDir: path.join(targetDir, "universal-apple-darwin", "release", "bundle"),
      })),
      {
        platform: process.arch === "arm64" ? "darwin-aarch64" : "darwin-x86_64",
        archSuffix: process.arch === "arm64" ? "aarch64" : "x64",
        bundleDir: path.join(targetDir, "release", "bundle"),
      },
    ];
    const macCandidates = macArch ? allCandidates.filter((c) => c.arch === macArch) : allCandidates;
    const seenMacPlatforms = new Set();
    for (const c of macCandidates) {
      if (seenMacPlatforms.has(c.platform)) continue;
      const macosDir = path.join(c.bundleDir, "macos");
      if (!fs.existsSync(macosDir)) continue;
      const entries = fs.readdirSync(macosDir);
      const tarGz = entries
        .filter((f) => f.endsWith(".app.tar.gz"))
        .sort((a, b) => fs.statSync(path.join(macosDir, b)).mtimeMs - fs.statSync(path.join(macosDir, a)).mtimeMs)[0];
      if (!tarGz) continue;
      const tarPath = path.join(macosDir, tarGz);
      const sigPath = `${tarPath}.sig`;
      const basePrefix = tarGz.replace(/\.app\.tar\.gz$/, "");
      // 防止 aarch64 与 x64 产物在同一个 GitHub Release 里重名覆盖
      const uploadName = `${basePrefix}_${version}_${c.archSuffix}.app.tar.gz`;
      platforms.push({
        platform: c.platform,
        sourceFile: tarPath,
        sigFile: sigPath,
        uploadName,
      });
      seenMacPlatforms.add(c.platform);

      const dmgDir = path.join(c.bundleDir, "dmg");
      if (fs.existsSync(dmgDir)) {
        for (const f of fs.readdirSync(dmgDir).filter((x) => x.endsWith(".dmg") && x.includes(`_${version}_`))) {
          if (extraFiles.some((x) => x.uploadName === f)) continue;
          extraFiles.push({ sourceFile: path.join(dmgDir, f), uploadName: f });
        }
      }
    }
  }

  return { platforms, extraFiles };
}

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..", "..");
const isPlaceholderNotes = (notes) => /^(Miaomo|DevPulse) v?\d\S*$/i.test(String(notes ?? "").trim());

/**
 * 从根目录 CHANGELOG.md 取出某个版本的更新内容，供应用内更新弹窗与 Release 正文使用；没有该版本时返回空串。
 * 仓库内相对链接改为该标签下的绝对地址。
 */
export function changelogNotes(tag, { repo = DEFAULT_REPO, file = path.join(REPO_ROOT, "CHANGELOG.md") } = {}) {
  if (!fs.existsSync(file)) return "";
  const lines = fs.readFileSync(file, "utf8").replace(/\r\n/g, "\n").split("\n");
  const start = lines.findIndex((l) => l.startsWith(`### [${tag}](`));
  if (start === -1) return "";
  const rest = lines.slice(start + 1);
  const end = rest.findIndex((l) => /^(#{1,3} |---\s*$)/.test(l));
  return (end === -1 ? rest : rest.slice(0, end))
    .join("\n")
    .replace(/\]\((?!https?:|#)([^)]+)\)/g, `](https://github.com/${repo}/blob/${tag}/$1)`)
    .trim();
}

/**
 * 构建或合并 Tauri v2 静态更新清单 `latest.json`。
 */
export function buildLatestManifest({
  tag,
  repo = DEFAULT_REPO,
  notes = "",
  pubDate = new Date().toISOString(),
  artifacts,
  existingManifest = null,
}) {
  const version = normalizeVersion(tag);
  const mergedPlatforms =
    existingManifest && existingManifest.version === version && existingManifest.platforms
      ? { ...existingManifest.platforms }
      : {};

  for (const item of artifacts) {
    const signature = item.signature ?? readSignatureFile(item.sigFile);
    const url = item.url ?? buildReleaseAssetUrl(repo, tag, item.uploadName);
    mergedPlatforms[item.platform] = {
      signature,
      url,
    };
  }

  if (Object.keys(mergedPlatforms).length === 0) {
    throw new Error("未发现任何带签名的 updater 产物，无法生成 latest.json");
  }

  return {
    version,
    notes:
      notes ||
      (isPlaceholderNotes(existingManifest?.notes) ? "" : existingManifest?.notes) ||
      changelogNotes(tag, { repo }) ||
      `Miaomo ${tag}`,
    pub_date: pubDate,
    platforms: mergedPlatforms,
  };
}

/**
 * 合并各平台流水线分别产出的 `latest.json`（后者覆盖前者的同名平台）。版本必须一致，防止把旧包指给新版本。
 */
export function mergeLatestManifests(manifests) {
  if (manifests.length === 0) throw new Error("没有可合并的 latest.json");
  const versions = [...new Set(manifests.map((m) => m.version))];
  if (versions.length > 1) throw new Error(`latest.json 版本不一致，拒绝合并：${versions.join("、")}`);
  return {
    ...manifests[0],
    pub_date: manifests.map((m) => m.pub_date).sort().at(-1),
    platforms: Object.assign({}, ...manifests.map((m) => m.platforms)),
  };
}

/**
 * 将 updater 产物、`.sig`、附加安装包（如 `.dmg`）和 `latest.json` 一并整理到输出目录。
 */
export function stageReleaseDirectory({
  tag,
  repo = DEFAULT_REPO,
  notes = "",
  pubDate = new Date().toISOString(),
  artifacts,
  extraFiles = [],
  outDir,
  mergeExisting = true,
}) {
  fs.mkdirSync(outDir, { recursive: true });
  const manifestPath = path.join(outDir, "latest.json");
  let existingManifest = null;
  if (mergeExisting && fs.existsSync(manifestPath)) {
    try {
      existingManifest = JSON.parse(fs.readFileSync(manifestPath, "utf8"));
    } catch {
      existingManifest = null;
    }
  }

  const stagedFiles = [];
  for (const item of artifacts) {
    const sigContent = readSignatureFile(item.sigFile);
    const destArtifact = path.join(outDir, item.uploadName);
    const destSig = `${destArtifact}.sig`;
    fs.copyFileSync(item.sourceFile, destArtifact);
    fs.writeFileSync(destSig, `${sigContent}\n`, "utf8");
    stagedFiles.push(destArtifact, destSig);
  }
  for (const extra of extraFiles) {
    const dest = path.join(outDir, extra.uploadName);
    fs.copyFileSync(extra.sourceFile, dest);
    stagedFiles.push(dest);
  }

  const manifest = buildLatestManifest({
    tag,
    repo,
    notes,
    pubDate,
    artifacts,
    existingManifest,
  });
  fs.writeFileSync(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`, "utf8");
  stagedFiles.push(manifestPath);

  return { manifest, manifestPath, stagedFiles };
}

function parseCliArgs(argv) {
  const opts = {
    tag: process.env.MIAOMO_RELEASE_TAG ?? process.env.DEVPULSE_RELEASE_TAG ?? "",
    repo: process.env.MIAOMO_UPDATE_REPO ?? process.env.DEVPULSE_UPDATE_REPO ?? DEFAULT_REPO,
    targetDir: path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..", "..", "target"),
    outDir: "",
    notes: "",
    onlyTarget: null,
    explicitArtifacts: [],
    noMerge: false,
    checkLatest: false,
    releasesFile: "",
    isPrerelease: false,
  };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--tag") opts.tag = argv[++i] ?? "";
    else if (arg === "--repo") opts.repo = argv[++i] ?? DEFAULT_REPO;
    else if (arg === "--target-dir") opts.targetDir = path.resolve(argv[++i] ?? "");
    else if (arg === "--out-dir") opts.outDir = path.resolve(argv[++i] ?? "");
    else if (arg === "--notes") opts.notes = argv[++i] ?? "";
    else if (arg === "--only") opts.onlyTarget = argv[++i] ?? null;
    else if (arg === "--print-notes") opts.printNotes = true;
    else if (arg === "--no-merge") opts.noMerge = true;
    else if (arg === "--check-latest") opts.checkLatest = true;
    else if (arg === "--releases-file") opts.releasesFile = path.resolve(argv[++i] ?? "");
    else if (arg === "--prerelease") opts.isPrerelease = true;
    else if (arg === "--artifact") {
      // 格式：--artifact windows-x86_64=/path/to/DevPulse_0.2.29_x64-setup.exe
      const raw = argv[++i] ?? "";
      const eq = raw.indexOf("=");
      if (eq <= 0) throw new Error(`--artifact 参数格式应为 <platform>=<filePath>，收到：${raw}`);
      const platform = raw.slice(0, eq).trim();
      const sourceFile = path.resolve(raw.slice(eq + 1).trim());
      opts.explicitArtifacts.push({
        platform,
        sourceFile,
        sigFile: `${sourceFile}.sig`,
        uploadName: path.basename(sourceFile),
      });
    } else if (arg === "--help" || arg === "-h") {
      console.log(
        "用法: node scripts/generate-latest-json.mjs --tag <vX.Y.Z[-pre]> [--repo owner/repo] [--target-dir path] [--out-dir path] [--only win|mac] [--notes text] [--print-notes] [--artifact platform=file]",
      );
      process.exit(0);
    }
  }
  return opts;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    const opts = parseCliArgs(process.argv.slice(2));
    if (!opts.tag) {
      throw new Error("请通过 --tag 或环境变量 DEVPULSE_RELEASE_TAG 指定发布标签（例如 v0.2.29-v2-rust.abc1234）");
    }
    const version = normalizeVersion(opts.tag);
    if (opts.checkLatest) {
      const releases =
        opts.releasesFile && fs.existsSync(opts.releasesFile)
          ? JSON.parse(fs.readFileSync(opts.releasesFile, "utf8"))
          : [];
      const decision = resolveLatestDecision(opts.tag, Array.isArray(releases) ? releases : [], {
        isPrerelease: opts.isPrerelease,
      });
      console.log(JSON.stringify(decision));
      process.exit(0);
    }
    if (opts.printNotes) {
      console.log(changelogNotes(opts.tag, { repo: opts.repo }));
      process.exit(0);
    }
    const outDir =
      opts.outDir ||
      path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "dist-release", opts.tag);

    let artifacts = opts.explicitArtifacts;
    let extraFiles = [];
    if (artifacts.length === 0) {
      const discovered = discoverUpdaterArtifacts(opts.targetDir, version, opts.onlyTarget);
      artifacts = discovered.platforms;
      extraFiles = discovered.extraFiles;
    }

    const { manifest, manifestPath, stagedFiles } = stageReleaseDirectory({
      tag: opts.tag,
      repo: opts.repo,
      notes: opts.notes,
      artifacts,
      extraFiles,
      outDir,
      mergeExisting: !opts.noMerge,
    });

    console.log(`\n[devpulse-release] 已生成更新清单：${manifestPath}`);
    console.log(`[devpulse-release] 版本：${manifest.version} · 平台：${Object.keys(manifest.platforms).join(", ")}`);
    console.log("[devpulse-release] 待上传到 GitHub Release 的文件：");
    for (const f of stagedFiles) {
      console.log(`  - ${f}`);
    }
  } catch (err) {
    console.error(`[devpulse-release] 失败：${err instanceof Error ? err.message : String(err)}`);
    process.exit(1);
  }
}
