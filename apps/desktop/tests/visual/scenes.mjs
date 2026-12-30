/** 概览巡检场景：个人与多个团队同时有任务、空闲、空项目、中心离线。全部为虚构数据。 */
export function overviewScenes(now) {
  const M = 6e4;
  const space = (id, kind, name) => ({ id, kind, name, hub_url: null, created_at: now, updated_at: now, rev: 1 });
  const hub = (space_id, name, connected = true) => ({ space_id, team_id: space_id, name, url: "https://hub.example.com", connected, user: { id: "m1", name: "林舟", display_name: "林舟", role: "owner" } });
  const project = (id, space_id, name) => ({ id, space_id, name, remote_url: null, local_path: `D:\\work\\${id}`, group_id: null, merged_ids: [], created_at: now, updated_at: now, rev: 1 });
  const task = (id, space_id, project_id, status, title, ago) => ({ id, space_id, project_id, title, title_source: "user", status, scratch: false, pinned: false, archived_at: null, last_activity_at: now - ago * M, created_at: now - ago * M - 9e6, updated_at: now - ago * M, rev: 1, origin_device: "dev1" });
  const brief = (task_id, engine, turn_status, branch, source = null, min = 6) => ({ task_id, engine, model: null, exec_device: "dev1", branch, turns: 1, turn_status, started_at: now - min * M, ended_at: turn_status === "completed" ? now - M : null, failure_message: null, source });
  const spaces = [space("sp-local", "local", "个人空间"), space("sp-team", "team", "演练团队"), space("sp-b", "team", "外包协作组")];
  const projects = [project("s1", "sp-local", "个人站"), project("p1", "sp-team", "支付网关"), project("p2", "sp-team", "核心风控"), project("p3", "sp-team", "运营后台"), project("x1", "sp-b", "商城小程序"), project("x2", "sp-b", "会员中心")];
  const done = [task("d1", "sp-team", "p1", "done", "补齐支付回调幂等键与超时退避单测", 25), task("d2", "sp-team", "p2", "done", "风控规则引擎新增限流阈值配置项", 1500), task("d3", "sp-team", "p3", "stopped", "运营后台权限矩阵导出", 3000)];
  const doneBriefs = [brief("d1", "codex", "completed", "fix/pay-idempotent"), brief("d2", "claude", "completed", "feat/limit"), brief("d3", "codex", "interrupted", "dp/perm")];
  const live = [task("t1", "sp-team", "p1", "active", "订单导出超过 10 万行偶发空列排查", 1), task("t2", "sp-local", "s1", "active", "文章页改为静态生成", 2), task("t3", "sp-b", "x1", "attention", "商品详情页首屏加载优化", 3), task("t4", "sp-b", "x2", "attention", "会员等级同步失败", 9)];
  const liveBriefs = [brief("t1", "claude", "running", "dp/export-empty-col", { kind: "feishu", name: "周宁", group: "前端反馈群" }), brief("t2", "codex", "running", "main", null, 12), brief("t3", "codex", "waiting_input", "perf/detail"), { ...brief("t4", "claude", "failed", "fix/member"), failure_message: "依赖安装失败" }];
  const base = { task_git_marks: {}, pending_approvals: ["a1"], list_spaces: spaces, list_projects: projects, hub_spaces: [hub("sp-team", "演练团队"), hub("sp-b", "外包协作组")] };
  const one = { list_spaces: spaces.slice(0, 1), hub_spaces: [], hub_state: null };
  const v = (name, cmd, extra = {}, action) => [name, { kind: "overview" }, action, { cmd: { ...base, ...cmd }, hub: { "GET /api/activity": { activity: acts } }, ...extra }];
  const busy = { list_tasks: [...live, ...done], task_briefs: [...liveBriefs, ...doneBriefs] };
  const node = (label) => `[...document.querySelectorAll(".route-node.project")].find((n) => n.textContent.includes(${JSON.stringify(label)}))?.click()`;
  const acts = [
    ["claim", "支付回调超时缺少幂等重试", "认领了提单", "林舟", 6, "manual", 21], ["intake", "结算页金额精度丢失", "从飞书多维表同步提单", "产品小美", 30, "feishu_record", 22],
    ["pool", "风控规则灰度阈值热更新", "进入待认领池", "研发阿北", 95, "manual", 23], ["kb", "对账延迟复盘", "沉淀到知识库", "林舟", 1500, "manual", null],
  ].map(([kind, title, summary, actor, ago, source_kind, capsule_no], i) => ({ id: `v${i}`, ref_id: `v${i}`, badge: capsule_no ? `#H-${capsule_no}` : "", status: "accepted", source_url: null, kind, title, summary, actor_name: actor, actor_id: "m1", related_to_me: true, project_name: "支付网关", project_id: "p1", source_kind, at: now - ago * M }));
  const end = "document.querySelector('.page-body').scrollTop = 1e6";
  const glance = (git_state, extra = {}) => ({ branch: "dp/export-empty-col", files: 6, additions: 255, deletions: 12, commits: 4, last_commit: { hash: "8c1f0e2d9a", short: "8c1f0e2", parents: [], author: "林舟", committed_at: now, refs: [], subject: "fix(export): 分块写入时保留跨块列映射，补齐大批量导出回归用例" }, dirty_files: 0, commits_ahead: 4, target_ref: "main", git_state, ...extra });
  const glances = { "task_glance:t1": glance("unpushed"), "task_glance:d1": glance("merged", { branch: "fix/pay-idempotent" }), "task_glance:d2": glance("pushed", { branch: "feat/limit" }), "task_glance:d3": glance("dirty", { branch: "dp/perm", dirty_files: 3, commits: 0, last_commit: null }) };
  const linked = projects.map((p) => ({ ...p, remote_url: `https://github.com/example/${p.id}.git` }));
  const hover = (title) => `[...document.querySelectorAll(".side .row")].find((r) => r.textContent.includes(${JSON.stringify(title)}))?.dispatchEvent(new KeyboardEvent("keyup", { key: "Tab", bubbles: true }))`;
  const card = (name, title) => v(name, { ...busy, ...glances, list_projects: linked }, {}, hover(title));
  return [
    card("card-running", "订单导出"), card("card-merged", "补齐支付回调"), card("card-pushed", "风控规则"), card("card-dirty", "权限矩阵"),
    v("overview-multi", { ...busy, task_glance: glance("dirty", { dirty_files: 3 }) }),
    v("overview-devices", { ...busy, ...one, list_projects: projects.slice(0, 1), task_glance: glance("dirty", { branch: "main", target_ref: "main", dirty_files: 2 }), sync_status: { enabled: true, target: null, device_name: "DESKTOP-01", last_error: null, conflicts: [], devices: { dev1: { seq: 1, name: "DESKTOP-01", last_push_at: now }, dev2: { seq: 1, name: "书房主机", last_push_at: now - 180 * M } } } }, { space: "sp-local" }),
    v("overview-multi-end", busy, {}, end),
    v("overview-pick", busy, {}, node("支付网关")),
    v("overview-spaces-menu", busy, {}, "document.querySelector('.space-sw')?.click()"),
    v("overview-offline", { ...busy, hub_spaces: [hub("sp-team", "演练团队", false), hub("sp-b", "外包协作组")] }),
    ["team-activity", { kind: "team", tab: "activity", at: 1 }, null, { cmd: { ...base, ...busy }, hub: { "GET /api/activity": { activity: acts } } }],
    v("overview-idle", { ...one, list_projects: projects.slice(0, 1).concat(project("s2", "sp-local", "脚本工具")), list_tasks: [task("i1", "sp-local", "s1", "done", "首页改版", 90)], task_briefs: [brief("i1", "codex", "completed", "main")] }, { space: "sp-local" }),
    v("overview-empty", { ...one, list_projects: [], list_tasks: [], task_briefs: [] }, { space: "sp-local" }),
  ];
}

/** 全屏引导与更新弹窗：首次安装三步、引导内环境自检，以及检查更新的每种结果。 */
export function gateScenes(now) {
  const click = (label) => `[...document.querySelectorAll("button")].filter(b => b.textContent.trim().includes(${JSON.stringify(label)})).at(-1)?.click()`;
  const project = (id, name) => ({ id, space_id: "sp-local", name, remote_url: null, local_path: `D:\\work\\${id}`, group_id: null, merged_ids: [], created_at: now, updated_at: now, rev: 1 });
  const first = { space: "sp-local", cmd: { onboarding_done: false, list_tasks: [], task_briefs: [], pending_approvals: [], list_projects: [project("pay-gateway", "支付网关"), project("ops-admin", "运营后台")] } };
  const gate = (name, steps = []) => [name, { kind: "new" }, steps, first];
  const about = { kind: "settings", pane: "about" };
  const base = { current_version: "0.2.135", current_tag: "v0.2.135", current_commit: "demo135", repo: "Timonx-xx/devpulse", include_prerelease: false, has_update: false, dismissed: false, checked_at: now, manual_download_url: "https://github.com/Timonx-xx/devpulse/releases", latest: null };
  const body = "- **新手引导改为全屏**：首次打开先走完引导再进入主界面，中途不会被其他页面打断。\n- **更新弹窗**：发现新版时直接展示版本号与更新内容，可安装或稍后再说。\n- **已是最新也有反馈**：手动检查后弹窗写明当前版本。\n- **Hub 同步说明**：**无需升级 Hub**。";
  const found = { ...base, has_update: true, latest: { tag_name: "v0.2.136", version: "0.2.136", name: "DevPulse v0.2.136", body, html_url: base.manual_download_url, published_at: null, prerelease: false, asset: { name: "DevPulse_0.2.136_x64-setup.exe", size: 12_400_000, download_url: "", target: "windows", signed: true } } };
  const update = (name, update_check, steps = [click("检查更新")]) => [name, about, steps, { cmd: { update_check } }];
  // 动效核对：开启时中途有过渡、关闭弹窗有退场副本；系统要求减弱动效时必须立即到位、没有副本
  const wait = (ms) => `await new Promise((r) => setTimeout(r, ${ms}));`;
  const segCheck = `(async () => {
    const still = matchMedia("(prefers-reduced-motion: reduce)").matches, seg = document.querySelector('.seg[aria-label="概览视图"]');
    const on = () => seg.querySelector("button.on"), left = () => on().offsetLeft + parseFloat(getComputedStyle(on(), "::before").left);
    const from = left(); [...seg.children].at(-1).click(); ${wait(50)}
    // 后台标签页的动画时间轴会冻结，直接推进动画对象取中途与终点
    const run = document.getAnimations().find((a) => a.effect.target === on() && a.effect.pseudoElement === "::before");
    if (still !== !run) throw new Error("分段滑块不符合动效设置 " + [still, !!run]);
    if (run) { run.pause(); run.currentTime = 60; const mid = left(); run.finish(); if (!(mid > from && mid < left())) throw new Error("分段滑块中途位置不对 " + [from, mid, left()]); }
    if (!(left() > from)) throw new Error("分段滑块没有移动 " + [from, left()]);
  })()`;
  const dialogCheck = `(async () => {
    const still = matchMedia("(prefers-reduced-motion: reduce)").matches;
    [...document.querySelectorAll(".dialog-f button")].find((b) => b.textContent === "取消").click(); ${wait(40)}
    const n = document.querySelectorAll(".scrim.leaving").length; ${wait(400)}
    if (n !== (still ? 0 : 1) || document.querySelector(".scrim")) throw new Error("弹窗退场不符合动效设置 " + [still, n]);
  })()`;
  return [
    ["motion-seg", { kind: "overview" }, segCheck],
    ["motion-dialog", { kind: "new" }, [click("扫描本机仓库"), dialogCheck], { space: "sp-local", cmd: { list_projects: [], list_tasks: [], task_briefs: [] } }],
    gate("gate-welcome"),
    gate("gate-agent", [click("开始设置"), click("Codex")]),
    gate("gate-project", [click("开始设置"), click("Codex"), click("下一步：选项目")]),
    gate("gate-sample", [click("开始设置"), click("Codex"), click("下一步：选项目"), click("支付网关"), click("下一步：示例任务")]),
    ["repo-scan", { kind: "new" }, [click("扫描本机仓库"), click("开始扫描")], { space: "sp-local", cmd: { list_projects: [], list_tasks: [], task_briefs: [], scan_local_repos: { scanned_dirs: 210, denied: 1, truncated: false, cancelled: false, repos: [["支付网关", "fix/pay-idempotent", 0.2, true], ["risk-core", "main", 3], ["ops-admin", "feat/export", 26], ["docs-site", "main", 400]].map(([name, branch, h, added]) => ({ path: `/Users/demo/dev/${name}`, name, branch, last_used_at: now - h * 36e5, added: !!added })) } } }],
    gate("gate-env", [click("环境自检")]),
    update("update-available", found),
    update("update-latest", base),
    update("update-error", { __error: "无法连接到 GitHub 更新服务器，请检查网络或代理设置后重试，也可直接点击「手动下载」。" }),
    ["update-auto", { kind: "overview" }, ["new Promise(r => setTimeout(r, 1500))"], { cmd: { update_check: found, update_config: { repo: base.repo, default_repo: base.repo, include_prerelease: false, auto_check: true, check_interval_hours: 6, dismissed_tag: null, manual_download_url: "" } } }],
    ["update-installing", about, ["window.__hang = ['update_download_install']", click("检查更新"), click("安装并重启")], { cmd: { update_check: found, update_running_tasks: [] } }],
  ];
}
