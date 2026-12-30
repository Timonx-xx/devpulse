/** 工作台巡检场景：分屏、边聊、赛马。沿用 mock.js 的任务 t1–t7。 */
const open = (id, dir) => `window.__actions.splitOpen({ kind: "task", id: "${id}" }, "${dir}")`;
/** 打开赛马并排视图；mock.js 里 t1–t3 同属一场。 */
const race = `window.__openRace("r1")`;
const click = (text) => `[...document.querySelectorAll(".race-bar button")].find((b) => b.textContent.includes("${text}"))?.click()`;
const addLane = [`document.querySelector(".race-add")?.click()`, `[...document.querySelectorAll(".menu [role=menuitem]")].at(-1)?.click()`];
const label = (text) => `[...document.querySelectorAll('button[aria-label^="${text}"]')].at(-1)?.click()`;

export function workbenchScenes() {
  const t = (id) => ({ kind: "task", id });
  return [
    ["split-2", t("t1"), open("t2", "right")],
    ["split-4", t("t1"), [open("t2", "right"), open("t3", "down"), open("t4", "left")]],
    ["split-drawer", t("t1"), [open("t3", "right"), label("改动")]],
    ["split-picker", t("t1"), `window.__actions.splitOpen({ kind: "picker" }, "right")`],
    ["split-new", t("t1"), `window.__actions.splitOpen({ kind: "new" }, "right")`],
    ["split-back", t("t1"), [open("t2", "right"), `window.__go({ kind: "overview" })`]],
    ["sidechat", t("t1"), label("边聊")],
    ["sidechat-split", t("t1"), [open("t2", "right"), label("边聊")]],
    ["race-roster", { kind: "new" }, addLane, { ls: { "dp.lastAgent": "codex" } }],
    ["race-arena", t("t1"), race],
    ["race-diff", t("t1"), [race, click("改动对比")]],
    ["race-pick", t("t1"), [race, click("选定方案")]],
    ["race-chip", t("t1")],
    ["open-location", t("t1"), label("打开目录")],
    ["open-location-narrow", t("t1"), [open("t2", "right"), label("更多操作")]],
  ];
}
