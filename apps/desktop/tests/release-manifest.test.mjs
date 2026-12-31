import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, expect, test } from "vitest";
import {
  buildLatestManifest,
  buildReleaseAssetUrl,
  changelogNotes,
  compareSemver,
  discoverUpdaterArtifacts,
  mergeLatestManifests,
  normalizeVersion,
  resolveLatestDecision,
  stageReleaseDirectory,
} from "../scripts/generate-latest-json.mjs";

const tempDirs = [];

function makeTempDir() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "devpulse-release-manifest-"));
  tempDirs.push(dir);
  return dir;
}

afterEach(() => {
  while (tempDirs.length) {
    fs.rmSync(tempDirs.pop(), { recursive: true, force: true });
  }
});

test("规范化版本号与 GitHub Release 下载链接", () => {
  expect(normalizeVersion("v0.2.29-v2-rust.abc1234")).toBe("0.2.29-v2-rust.abc1234");
  expect(normalizeVersion("v0.2.76")).toBe("0.2.76");
  expect(normalizeVersion("v0.2.76-v2-rust.g03623308")).toBe("0.2.76-v2-rust.g03623308");
  expect(normalizeVersion("v0.2.76-v2-rust.0")).toBe("0.2.76-v2-rust.0");
  expect(normalizeVersion("v0.2.76-rc.1+build.01")).toBe("0.2.76-rc.1+build.01");
  expect(normalizeVersion("0.3.0")).toBe("0.3.0");
  expect(() => normalizeVersion("legacy-archive")).toThrow(/无效版本号/);
  // SemVer 2.0.0 §9 禁止纯数字预发布段带前导 0（v0.2.75-v2-rust.03623308 回归用例）
  expect(() => normalizeVersion("v0.2.75-v2-rust.03623308")).toThrow(/前导 0.*SemVer 2\.0\.0/);
  expect(() => normalizeVersion("v0.02.75")).toThrow(/无前导零/);
  expect(() => normalizeVersion("v0.2.75-")).toThrow(/预发布标识不能为空/);
  expect(() => normalizeVersion("v0.2.75-v2-rust..abc")).toThrow(/预发布段/);
  expect(() => normalizeVersion("v0.2.75+")).toThrow(/构建元数据不能为空/);
  expect(
    buildReleaseAssetUrl("Timonx-xx/miaomo", "v0.2.29-v2-rust.abc1234", "DevPulse_0.2.29_x64-setup.exe"),
  ).toBe(
    "https://github.com/Timonx-xx/miaomo/releases/download/v0.2.29-v2-rust.abc1234/DevPulse_0.2.29_x64-setup.exe",
  );
});

test("分步构建 Windows 与 macOS 产物可合并生成统一 latest.json 且校验缺失签名", () => {
  const root = makeTempDir();
  const targetDir = path.join(root, "target");
  const outDir = path.join(root, "dist-release");
  const tag = "v0.2.29-v2-rust.abc1234";
  const version = normalizeVersion(tag);

  // 1. 模拟 Windows NSIS 产物 + 签名
  const nsisDir = path.join(targetDir, "x86_64-pc-windows-msvc", "release", "bundle", "nsis");
  fs.mkdirSync(nsisDir, { recursive: true });
  const winExe = path.join(nsisDir, `DevPulse_${version}_x64-setup.exe`);
  fs.writeFileSync(winExe, "fake-nsis-binary");
  fs.writeFileSync(`${winExe}.sig`, "WIN_BASE64_SIGNATURE\n");

  const winDiscovered = discoverUpdaterArtifacts(targetDir, version, "win");
  expect(winDiscovered.platforms).toHaveLength(1);
  const winStaged = stageReleaseDirectory({
    tag,
    repo: "Timonx-xx/miaomo",
    notes: "支持静默更新",
    pubDate: "2026-12-24T08:00:00Z",
    artifacts: winDiscovered.platforms,
    extraFiles: winDiscovered.extraFiles,
    outDir,
    mergeExisting: true,
  });
  expect(Object.keys(winStaged.manifest.platforms)).toEqual(["windows-x86_64"]);

  // 2. 模拟 macOS aarch64 updater 产物 + 签名 + DMG，再合并到同一个 latest.json
  const macDir = path.join(targetDir, "aarch64-apple-darwin", "release", "bundle", "macos");
  const dmgDir = path.join(targetDir, "aarch64-apple-darwin", "release", "bundle", "dmg");
  fs.mkdirSync(macDir, { recursive: true });
  fs.mkdirSync(dmgDir, { recursive: true });
  const macTar = path.join(macDir, "DevPulse.app.tar.gz");
  fs.writeFileSync(macTar, "fake-mac-tarball");
  fs.writeFileSync(`${macTar}.sig`, "MAC_BASE64_SIGNATURE\n");
  fs.writeFileSync(path.join(dmgDir, `DevPulse_${version}_aarch64.dmg`), "fake-dmg");

  const macDiscovered = discoverUpdaterArtifacts(targetDir, version, "mac");
  expect(macDiscovered.platforms).toHaveLength(1);
  expect(macDiscovered.platforms[0].uploadName).toBe(`DevPulse_${version}_aarch64.app.tar.gz`);

  const merged = stageReleaseDirectory({
    tag,
    repo: "Timonx-xx/miaomo",
    notes: "支持静默更新",
    pubDate: "2026-12-24T08:00:00Z",
    artifacts: macDiscovered.platforms,
    extraFiles: macDiscovered.extraFiles,
    outDir,
    mergeExisting: true,
  });

  expect(merged.manifest.version).toBe(version);
  expect(merged.manifest.platforms["windows-x86_64"]).toEqual({
    signature: "WIN_BASE64_SIGNATURE",
    url: `https://github.com/Timonx-xx/miaomo/releases/download/${tag}/DevPulse_${version}_x64-setup.exe`,
  });
  expect(merged.manifest.platforms["darwin-aarch64"]).toEqual({
    signature: "MAC_BASE64_SIGNATURE",
    url: `https://github.com/Timonx-xx/miaomo/releases/download/${tag}/DevPulse_${version}_aarch64.app.tar.gz`,
  });
  expect(fs.existsSync(path.join(outDir, `DevPulse_${version}_aarch64.dmg`))).toBe(true);
  expect(fs.existsSync(path.join(outDir, `DevPulse_${version}_aarch64.app.tar.gz.sig`))).toBe(true);

  // 3. 缺少 .sig 时应明确报错拦截
  fs.unlinkSync(`${winExe}.sig`);
  expect(() =>
    stageReleaseDirectory({
      tag,
      repo: "Timonx-xx/miaomo",
      artifacts: winDiscovered.platforms,
      outDir: path.join(root, "out-missing-sig"),
      mergeExisting: false,
    }),
  ).toThrow(/缺少签名文件/);
});

test("macOS 按架构收集产物，忽略其他架构与旧版本 dmg，通用包同时登记两种架构", () => {
  const targetDir = path.join(makeTempDir(), "target");
  const put = (triple, name, dmgs) => {
    const bundle = path.join(targetDir, triple, "release", "bundle");
    fs.mkdirSync(path.join(bundle, "macos"), { recursive: true });
    fs.mkdirSync(path.join(bundle, "dmg"), { recursive: true });
    fs.writeFileSync(path.join(bundle, "macos", name), "x");
    for (const d of dmgs) fs.writeFileSync(path.join(bundle, "dmg", d), "x");
  };
  put("aarch64-apple-darwin", "DevPulse.app.tar.gz", ["DevPulse_0.3.0_aarch64.dmg", "DevPulse_0.2.9_aarch64.dmg"]);
  put("x86_64-apple-darwin", "DevPulse.app.tar.gz", ["DevPulse_0.3.0_x64.dmg"]);
  put("universal-apple-darwin", "DevPulse.app.tar.gz", ["DevPulse_0.3.0_universal.dmg"]);

  const arm = discoverUpdaterArtifacts(targetDir, "0.3.0", "mac", "aarch64");
  expect(arm.platforms.map((p) => p.platform)).toEqual(["darwin-aarch64"]);
  expect(arm.extraFiles.map((f) => f.uploadName)).toEqual(["DevPulse_0.3.0_aarch64.dmg"]);

  const x64 = discoverUpdaterArtifacts(targetDir, "0.3.0", "mac", "x86_64");
  expect(x64.platforms.map((p) => p.platform)).toEqual(["darwin-x86_64"]);
  expect(x64.platforms[0].uploadName).toBe("DevPulse_0.3.0_x64.app.tar.gz");
  expect(x64.extraFiles.map((f) => f.uploadName)).toEqual(["DevPulse_0.3.0_x64.dmg"]);

  const uni = discoverUpdaterArtifacts(targetDir, "0.3.0", "mac", "universal");
  expect(uni.platforms.map((p) => p.platform)).toEqual(["darwin-aarch64", "darwin-x86_64"]);
  expect(new Set(uni.platforms.map((p) => p.uploadName))).toEqual(new Set(["DevPulse_0.3.0_universal.app.tar.gz"]));
  expect(uni.extraFiles).toHaveLength(1);
});

test("合并各平台 latest.json 保留 Windows 与 macOS 双架构条目，版本不一致时拒绝", () => {
  const win = { version: "0.3.0", notes: "n", pub_date: "2026-01-01T00:00:00Z", platforms: { "windows-x86_64": { signature: "w", url: "u1" } } };
  const macArm = { version: "0.3.0", notes: "n", pub_date: "2026-01-01T00:05:00Z", platforms: { "darwin-aarch64": { signature: "m-arm", url: "u2" } } };
  const macX64 = { version: "0.3.0", notes: "n", pub_date: "2026-01-01T00:06:00Z", platforms: { "darwin-x86_64": { signature: "m-x64", url: "u3" } } };
  const merged = mergeLatestManifests([win, macArm, macX64]);
  expect(Object.keys(merged.platforms)).toEqual(["windows-x86_64", "darwin-aarch64", "darwin-x86_64"]);
  expect(merged.platforms["windows-x86_64"]).toEqual(win.platforms["windows-x86_64"]);
  expect(merged.platforms["darwin-aarch64"]).toEqual(macArm.platforms["darwin-aarch64"]);
  expect(merged.platforms["darwin-x86_64"]).toEqual(macX64.platforms["darwin-x86_64"]);
  expect(merged.pub_date).toBe(macX64.pub_date);
  expect(mergeLatestManifests([win])).toEqual(win);
  expect(() => mergeLatestManifests([win, { ...macArm, version: "0.2.9" }])).toThrow(/版本不一致/);
  expect(() => mergeLatestManifests([])).toThrow(/没有可合并/);
});

test("未手填更新说明时取 CHANGELOG.md 对应版本，旧占位文字不保留", () => {
  const file = path.join(makeTempDir(), "CHANGELOG.md");
  fs.writeFileSync(file, "# 变更\n\n### [v0.3.1](https://x)（标题）\n- **引导**：全屏，见[说明](docs/a.md#b)\n- [外链](https://y)\n\n### [v0.3.0](https://x)\n- 旧\n\n---\n尾注\n");
  expect(changelogNotes("v0.3.1", { repo: "o/r", file })).toBe(
    "- **引导**：全屏，见[说明](https://github.com/o/r/blob/v0.3.1/docs/a.md#b)\n- [外链](https://y)",
  );
  expect(changelogNotes("v0.3.0", { file })).toBe("- 旧");
  expect(changelogNotes("v9.9.9", { file })).toBe("");

  const artifacts = [{ platform: "windows-x86_64", signature: "s", url: "u" }];
  const existingManifest = { version: "0.2.134", notes: "DevPulse v0.2.134", platforms: {} };
  expect(buildLatestManifest({ tag: "v0.2.134", artifacts, existingManifest }).notes).toContain("侧栏恢复文字");
  expect(buildLatestManifest({ tag: "v0.2.134", artifacts, notes: "手填" }).notes).toBe("手填");
  expect(buildLatestManifest({ tag: "v9.9.9", artifacts }).notes).toBe("Miaomo v9.9.9");
});

test("SemVer 比较与 Latest 竞态防护（B1 回归：旧版晚发布不得抢占新版 Latest）", () => {
  expect(compareSemver("v0.2.144", "v0.2.145")).toBe(-1);
  expect(compareSemver("v0.2.145", "v0.2.144")).toBe(1);
  expect(compareSemver("v0.2.145", "v0.2.145")).toBe(0);
  expect(compareSemver("v0.10.0", "v0.2.145")).toBe(1);
  expect(compareSemver("v0.2.145-rc.1", "v0.2.145")).toBe(-1);
  expect(compareSemver("v0.2.145-rc.2", "v0.2.145-rc.10")).toBe(-1);

  const onlineWith145 = [
    { tagName: "v0.2.145", isDraft: false, isPrerelease: false, isLatest: true },
    { tagName: "v0.2.143", isDraft: false, isPrerelease: false, isLatest: false },
    { tagName: "v0.3.0-rc.1", isDraft: false, isPrerelease: true, isLatest: false },
    { tagName: "v0.9.9", isDraft: true, isPrerelease: false, isLatest: false },
  ];

  // v0.2.144 晚于 v0.2.145 完成发布：禁止标记 --latest，最高正式版仍为 v0.2.145
  const oldLate = resolveLatestDecision("v0.2.144", onlineWith145);
  expect(oldLate.shouldMarkLatest).toBe(false);
  expect(oldLate.highestStableTag).toBe("v0.2.145");
  expect(oldLate.currentLatestTag).toBe("v0.2.145");

  // v0.2.147 高于所有线上正式版：允许标记 --latest
  const newer = resolveLatestDecision("v0.2.147", onlineWith145);
  expect(newer.shouldMarkLatest).toBe(true);
  expect(newer.highestStableTag).toBe("v0.2.147");

  // 预发布版本即使主版本更高也不标记 --latest
  const pre = resolveLatestDecision("v0.3.0-beta.1", onlineWith145, { isPrerelease: true });
  expect(pre.shouldMarkLatest).toBe(false);
  expect(pre.highestStableTag).toBe("v0.2.145");

  // 并发竞态后校准：若 v0.2.144 意外抢占了 Latest，应识别出最高正式版 v0.2.145 != currentLatestTag
  const hijacked = resolveLatestDecision("v0.2.144", [
    { tagName: "v0.2.145", isDraft: false, isPrerelease: false, isLatest: false },
    { tagName: "v0.2.144", isDraft: false, isPrerelease: false, isLatest: true },
  ]);
  expect(hijacked.highestStableTag).toBe("v0.2.145");
  expect(hijacked.currentLatestTag).toBe("v0.2.144");

  // 并行更高版本 v0.2.149 已先建 Release（--latest=false，等待 macOS 构建）时，
  // 先完成双平台合并的 v0.2.148 仍可安全提升为 Latest，且不会误把缺 macOS 的 v0.2.149 提前标为 Latest
  const parallelComplete = resolveLatestDecision("v0.2.148", [
    { tagName: "v0.2.149", isDraft: false, isPrerelease: false, isLatest: false },
    { tagName: "v0.2.147", isDraft: false, isPrerelease: false, isLatest: true },
  ]);
  expect(parallelComplete.shouldMarkLatest).toBe(false);
  expect(parallelComplete.shouldPromoteTarget).toBe(true);
  expect(parallelComplete.currentLatestTag).toBe("v0.2.147");

  // 旧版 v0.2.146 补发 macOS 时，线上 Latest 已是 v0.2.148，禁止倒退抢占 Latest
  const olderBackfill = resolveLatestDecision("v0.2.146", [
    { tagName: "v0.2.148", isDraft: false, isPrerelease: false, isLatest: true },
    { tagName: "v0.2.146", isDraft: false, isPrerelease: false, isLatest: false },
  ]);
  expect(olderBackfill.shouldPromoteTarget).toBe(false);
});
