#!/usr/bin/env node
/**
 * 合并多个平台的 latest.json：node scripts/merge-latest-json.mjs <输出文件> <输入文件...>
 * 不存在的输入会跳过；全部不存在时报错。
 */
import fs from "node:fs";
import { mergeLatestManifests } from "./generate-latest-json.mjs";

const [out, ...inputs] = process.argv.slice(2);
try {
  const merged = mergeLatestManifests(
    inputs.filter((f) => fs.existsSync(f)).map((f) => JSON.parse(fs.readFileSync(f, "utf8"))),
  );
  fs.writeFileSync(out, `${JSON.stringify(merged, null, 2)}\n`, "utf8");
  console.log(`[devpulse-release] 已合并 latest.json（version=${merged.version}）：${Object.keys(merged.platforms).join(", ")}`);
} catch (err) {
  console.error(`[devpulse-release] 失败：${err instanceof Error ? err.message : String(err)}`);
  process.exit(1);
}
