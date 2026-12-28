// @vitest-environment happy-dom
import { expect, test } from "vitest";
import type { CommitInfo } from "../src/api";
import { computeGraph } from "../src/pages/GitPage";

const commit = (hash: string, ...parents: string[]): CommitInfo => ({ hash, short: hash, parents, author: "t", committed_at: 0, subject: hash, refs: [] });

/** 沿车道向下追踪每一行引出的连线，返回实际连到的 [上, 下] 提交对。 */
function edgesOf(commits: CommitInfo[]) {
  const { rows } = computeGraph(commits);
  const edges: string[] = [];
  rows.forEach((row, i) => {
    // 相邻两行的车道必须首尾相接，图线才不会断开
    if (i) expect(row.before).toEqual(rows[i - 1].after);
    for (const lane of row.nextLanes) {
      const want = row.after[lane];
      const end = commits.findIndex((c, j) => j > i && c.hash === want);
      for (let j = i + 1; j < (end < 0 ? rows.length : end); j++) expect(rows[j].after[lane]).toBe(want);
      if (end >= 0) edges.push(`${commits[i].hash}-${want}`);
    }
  });
  return { edges: edges.sort(), last: rows[rows.length - 1].after };
}

test("并行分支按时间交错排列时，连线仍准确连到各自的父提交", () => {
  const { edges, last } = edgesOf([commit("merge", "m2", "a2"), commit("m2", "m1"), commit("a2", "a1"), commit("m1", "base"), commit("a1", "base"), commit("base")]);
  expect(edges).toEqual(["a1-base", "a2-a1", "m1-base", "m2-m1", "merge-a2", "merge-m2"]);
  expect(last).toEqual([]);
});

test("时钟偏差使父提交排在子提交上方时，由父提交向下连线且不留悬空车道", () => {
  const { edges, last } = edgesOf([commit("p", "base"), commit("other", "base"), commit("child", "p"), commit("base")]);
  expect(edges).toEqual(["other-base", "p-base", "p-child"]);
  expect(last).toEqual([]);
});
