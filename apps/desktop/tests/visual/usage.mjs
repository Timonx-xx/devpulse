/** 用量页演示台账：虚构的模型、项目与任务，供巡检截图与手册配图共用。桩代码会按查询的分桶数重铺 buckets。 */
export function usageStats(now, { projects, tasks, scale = 1 }) {
  let r = 11;
  const rnd = () => (r = (r * 16807) % 2147483647) / 2147483647;
  const DAY = 864e5;
  const key = (t) => new Date(t).toISOString().slice(0, 10);
  const days = [];
  for (let d = 299; d >= 0; d--) if (d < 12 || (d > 12 && rnd() > 0.22)) days.push([key(now - d * DAY), Math.round((6e5 + rnd() * 5.2e6) * scale)]);
  const buckets = days.slice(-30).map(([, n]) => n);
  const total = buckets.reduce((a, b) => a + b, 0);
  const sum = (share, o = {}) => {
    const t = Math.round(total * share), output = Math.round(t * 0.11), input = t - output, read = Math.round(input * 0.78);
    return { total: t, input, fresh: input - read, cache_read: read, cache_write: null, cache_base: input, output, reasoning: Math.round(output * 0.4), requests: Math.round(1840 * share * 4), requests_estimated: false, tasks: Math.max(1, Math.round(64 * share)), turns: Math.max(1, Math.round(186 * share)), turns_ended: Math.round(186 * share), turns_recorded: Math.round(183 * share), completed: Math.round(171 * share), failed: Math.round(9 * share), interrupted: Math.round(6 * share), busy_ms: Math.round(31.4 * 36e5 * share), ...o };
  };
  const models = [
    ["OpenAI", "gpt-5.4", "GPT-5.4", "high", 0.31], ["Anthropic", "claude-opus-4-6", "Claude Opus 4.6", "high", 0.22, true], ["OpenAI", "gpt-5.3-codex", "GPT-5.3 Codex", "xhigh", 0.17],
    ["OpenAI", "gpt-5.4", "GPT-5.4", "medium", 0.12], ["Google", "gemini-3-pro", "Gemini 3 Pro", "", 0.09], ["xAI", "grok-4", "Grok 4", "", 0.05], ["未识别", "in-house-coder", "in-house-coder", "", 0.04],
  ].map(([vendor, model, name, effort, share, claude]) => ({ vendor, model, name, raw_ids: [model], effort, effort_requested: !!claude, sum: sum(share, claude ? { cache_write: Math.round(total * share * 0.06) } : effort ? {} : { cache_read: null, cache_base: 0, requests_estimated: true }) }));
  const shares = [0.34, 0.21, 0.14, 0.1, 0.07, 0.05, 0.04, 0.03];
  const listed = projects.slice(0, shares.length - 1).map((name, i) => ({ key: `k${i}`, name, sum: sum(shares[i]) }));
  listed.push({ key: "", name: "独立 / 临时任务", sum: sum(1 - listed.reduce((a, _, i) => a + shares[i], 0)) });
  // 取整误差归到最后一行，两张表的合计与总量一致
  for (const rows of [models, listed]) { const last = rows.at(-1).sum; last.total += total - rows.reduce((a, r) => a + r.sum.total, 0); }
  listed.sort((a, b) => b.sum.total - a.sum.total);
  return {
    sum: sum(1, { cache_write: Math.round(total * 0.013), requests: 7360 }), previous: sum(0.84), buckets, models, projects: listed,
    engines: [["codex", 0.6], ["claude", 0.22], ["gemini", 0.13], ["grok", 0.05]].map(([k, s]) => ({ key: k, sum: sum(s) })),
    purposes: [["turn", 0.9], ["kb_qa", 0.05], ["side_chat", 0.03], ["drift_audit", 0.02]].map(([k, s]) => ({ key: k, sum: sum(s) })),
    tasks: tasks.map(([task_id, title], i) => ({ task_id, title, sum: sum([0.12, 0.09, 0.07, 0.05, 0.03, 0.02][i] ?? 0.01) })).concat({ task_id: null, title: "已删除的任务", sum: sum(0.01) }),
    days, directory: projects.map((name, i) => ({ key: `k${i}`, name })).concat({ key: "", name: "独立 / 临时任务" }), spaces: ["local"], first_at: now - 299 * DAY, foreign_turns: 0,
  };
}

export const USAGE_COMMITS = { count: 128, partial: false, failed: [] };

/** 用量页的逐次运行记录，与原手册配图同一套虚构数据；`projects` 为项目 ID。 */
export function turnActivity(now, projects) {
  const DAY = 864e5, MIN = 6e4;
  let r = 11;
  const rnd = () => (r = (r * 16807) % 2147483647) / 2147483647;
  const turns = [];
  for (let d = 0; d < 300; d++) for (let k = 0; k < (d < 7 ? 4 : Math.floor(rnd() * (d < 120 ? 3.6 : 1.7))); k++) {
    const claude = rnd() > 0.62, input = Math.round(9000 + rnd() * 26000), at = Math.min(now - 20 * MIN, now - d * DAY - (rnd() * 6 - 1) * 60 * MIN), project = rnd() > 0.35 ? projects[0] : projects[1];
    turns.push({ purpose: "turn", task_id: `x${d}-${k}`, project_id: project, project_key: project, engine: claude ? "claude" : "codex", exec_device: "dev1", task_status: "done", status: "completed", created_at: at, started_at: at, ended_at: at + 7 * MIN, usage: { turn_id: "u", model: claude ? "claude-sonnet" : "gpt-5.4", effort: "high", input, cached: Math.round(input * 0.58), output: Math.round(input * 0.17), reasoning: 600, total: Math.round(input * 1.17), calls: 5 } });
  }
  return turns;
}
