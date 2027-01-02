import { readFileSync } from "node:fs";
import { expect, test } from "vitest";

test("返回分屏按钮改为正常文档流底栏，不以绝对定位悬浮遮挡页面右下角", () => {
  const styles = readFileSync("src/styles.css", "utf8");
  const rooms = readFileSync("src/pages/rooms.css", "utf8");
  expect(styles).toContain(".split-back-bar { flex: none;");
  const splitBackRule = styles.match(/\.split-back\s*\{([^}]+)\}/)?.[1] ?? "";
  expect(splitBackRule).not.toContain("position: absolute");
  expect(splitBackRule).not.toContain("position: fixed");
  const roomLayoutRule = rooms.match(/\.room-layout\s*\{([^}]+)\}/)?.[1] ?? "";
  expect(roomLayoutRule).not.toContain("height: 100%");
});
