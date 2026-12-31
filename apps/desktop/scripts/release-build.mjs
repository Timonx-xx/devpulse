#!/usr/bin/env node
/**
 * Miaomo（喵蘑）桌面端签名打包与 `latest.json` 一键产出脚本。
 *
 * 1. 自动读取 `MIAOMO_RELEASE_TAG` / `DEVPULSE_RELEASE_TAG`（未传时读取 HEAD 精确标签，或回退 `tauri.conf.json` 版本）；
 * 2. 自动加载本机更新签名私钥（`TAURI_SIGNING_PRIVATE_KEY` / `TAURI_SIGNING_PRIVATE_KEY_PATH` / `~/.tauri/miaomo-updater.key` 或 `~/.tauri/devpulse-updater.key`）；
 * 3. 通过 `--config '{"version":"..."}'` 注入一致的 SemVer，避免签名中的版本号与 `latest.json` 不一致；
 * 4. 构建完成后自动收集 updater 产物与 `.sig`，生成/合并 `dist-release/<tag>/latest.json`。
 */

import { execFileSync, spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import {
  DEFAULT_REPO,
  discoverUpdaterArtifacts,
  normalizeVersion,
  stageReleaseDirectory,
} from "./generate-latest-json.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const desktopDir = path.resolve(__dirname, "..");
const repoRoot = path.resolve(desktopDir, "..", "..");
const defaultKeyPath = path.join(os.homedir(), ".tauri", "miaomo-updater.key");
const legacyKeyPath = path.join(os.homedir(), ".tauri", "devpulse-updater.key");

const MAC_ARCHES = ["aarch64", "x86_64", "universal"];

function resolveReleaseTag() {
  const fromEnv = (process.env.MIAOMO_RELEASE_TAG ?? process.env.DEVPULSE_RELEASE_TAG ?? "").trim();
  if (fromEnv) return fromEnv;
  try {
    const exact = execFileSync("git", ["describe", "--tags", "--exact-match"], {
      cwd: repoRoot,
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
    }).trim();
    if (exact) return exact;
  } catch {
    /* HEAD 无精确标签 */
  }
  const conf = JSON.parse(fs.readFileSync(path.join(desktopDir, "src-tauri", "tauri.conf.json"), "utf8"));
  return `v${conf.version}`;
}

function resolveSigningEnv(baseEnv) {
  const env = { ...baseEnv };
  const inlineKey = (env.TAURI_SIGNING_PRIVATE_KEY ?? "").trim();
  if (inlineKey) return env;

  const explicitKeyPath = (env.TAURI_SIGNING_PRIVATE_KEY_PATH ?? "").trim();
  const keyPath = explicitKeyPath || (fs.existsSync(defaultKeyPath) ? defaultKeyPath : legacyKeyPath);
  if (!fs.existsSync(keyPath)) {
    throw new Error(
      [
        `未找到更新包签名私钥：${keyPath}`,
        "请确认已设置 TAURI_SIGNING_PRIVATE_KEY（或 TAURI_SIGNING_PRIVATE_KEY_PATH），",
        `或将备份私钥恢复到 ${defaultKeyPath}（权限 600）。详见 docs/build-and-release.md。`,
      ].join("\n"),
    );
  }
  env.TAURI_SIGNING_PRIVATE_KEY = fs.readFileSync(keyPath, "utf8").trim();
  if (env.TAURI_SIGNING_PRIVATE_KEY_PASSWORD === undefined) {
    env.TAURI_SIGNING_PRIVATE_KEY_PASSWORD = "";
  }
  return env;
}

function parseArgs(argv) {
  let target = process.platform === "darwin" ? "mac" : "win";
  let repo = process.env.MIAOMO_UPDATE_REPO ?? process.env.DEVPULSE_UPDATE_REPO ?? DEFAULT_REPO;
  let notes = "";
  let outDir = "";
  let arch = null;
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--target") target = (argv[++i] ?? target).toLowerCase();
    else if (a === "--repo") repo = argv[++i] ?? repo;
    else if (a === "--notes") notes = argv[++i] ?? "";
    else if (a === "--arch") arch = argv[++i] ?? "";
    else if (a === "--out-dir") outDir = path.resolve(argv[++i] ?? "");
    else if (a === "--help" || a === "-h") {
      console.log(
        "用法: node scripts/release-build.mjs --target <win|mac> [--arch aarch64|x86_64|universal] [--repo owner/repo] [--notes text] [--out-dir path]",
      );
      process.exit(0);
    }
  }
  if (!["win", "windows", "mac", "macos", "darwin"].includes(target)) {
    throw new Error(`不支持的打包目标「${target}」，可选 win 或 mac`);
  }
  if (arch !== null && (!MAC_ARCHES.includes(arch) || target.startsWith("win"))) {
    throw new Error(`--arch 仅用于 macOS，可选 ${MAC_ARCHES.join(" / ")}`);
  }
  return { target, repo, notes, outDir, arch };
}

function main() {
  const { target, repo, notes, outDir, arch } = parseArgs(process.argv.slice(2));
  const tag = resolveReleaseTag();
  const version = normalizeVersion(tag);
  const isWin = target === "win" || target === "windows";
  const env = resolveSigningEnv(process.env);
  env.MIAOMO_RELEASE_TAG = tag;
  env.DEVPULSE_RELEASE_TAG = tag;

  // 在 macOS 上使用 Homebrew LLVM 交叉编译 Windows 时自动补齐 PATH
  if (isWin && process.platform === "darwin" && fs.existsSync("/opt/homebrew/opt/llvm/bin")) {
    env.PATH = `/opt/homebrew/opt/llvm/bin:${env.PATH ?? ""}`;
  }

  const versionConfig = JSON.stringify({ version });
  const isNativeWin = isWin && process.platform === "win32";
  // 直接传递 argv，避免 Windows cmd.exe 剥掉 --config JSON 的双引号。
  const cli = createRequire(import.meta.url).resolve("@tauri-apps/cli/tauri.js");
  const tauriArgs = isWin
    ? [
        cli,
        "build",
        ...(isNativeWin ? [] : ["--runner", "cargo-xwin"]),
        "--target",
        "x86_64-pc-windows-msvc",
        "--bundles",
        "nsis",
        "--config",
        versionConfig,
      ]
    : [cli, "build", ...(arch ? ["--target", `${arch}-apple-darwin`] : []), "--bundles", "app,dmg", "--config", versionConfig];

  console.log(
    `[devpulse-release] 开始构建 ${isWin ? (isNativeWin ? "Windows 原生 (NSIS)" : "Windows 交叉编译 (NSIS)") : `macOS ${arch ?? process.arch} (app,dmg)`} · 标签 ${tag}（version=${version}）`,
  );
  const res = spawnSync(process.execPath, tauriArgs, {
    cwd: desktopDir,
    env,
    stdio: "inherit",
  });
  if (res.status !== 0) {
    process.exit(res.status ?? 1);
  }

  const releaseOutDir = outDir || path.join(desktopDir, "dist-release", tag);
  const targetDir = path.join(repoRoot, "target");
  const { platforms, extraFiles } = discoverUpdaterArtifacts(
    targetDir,
    version,
    isWin ? "win" : "mac",
    arch,
  );
  if (platforms.length === 0) {
    throw new Error(`未找到 ${version} 的更新包产物：${targetDir}`);
  }

  const { manifest, manifestPath, stagedFiles } = stageReleaseDirectory({
    tag,
    repo,
    notes,
    artifacts: platforms,
    extraFiles,
    outDir: releaseOutDir,
    mergeExisting: true,
  });

  console.log(`\n[devpulse-release] 打包与签名校验清单已就绪：${manifestPath}`);
  console.log(`[devpulse-release] 已纳入平台：${Object.keys(manifest.platforms).join(", ")}`);
  console.log("[devpulse-release] 发布到 GitHub Release 示例：");
  console.log(`  gh release create ${tag} ${releaseOutDir}/* --repo ${repo} --latest --title "Miaomo ${tag}"`);
  console.log("[devpulse-release] 产物列表：");
  for (const f of stagedFiles) {
    console.log(`  - ${f}`);
  }
}

try {
  main();
} catch (err) {
  console.error(`[devpulse-release] 失败：${err instanceof Error ? err.message : String(err)}`);
  process.exit(1);
}
