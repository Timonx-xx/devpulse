/** 把 Git 远端地址换算成可在浏览器打开的仓库页；去掉其中的账号口令，无法识别时返回 null。 */
export function remoteWebUrl(remote?: string | null): string | null {
  const raw = remote?.trim();
  if (!raw) return null;
  const scp = /^[\w.-]+@([\w.-]+):(?!\/)(.+)$/.exec(raw);
  let scheme = "https:", host: string, path: string;
  if (scp) [, host, path] = scp;
  else {
    let u: URL;
    try { u = new URL(raw); } catch { return null; }
    if (!["http:", "https:", "ssh:", "git:"].includes(u.protocol) || !u.hostname) return null;
    const web = u.protocol === "http:" || u.protocol === "https:";
    if (web) scheme = u.protocol;
    host = web ? u.host : u.hostname;
    path = u.pathname;
  }
  path = path.replace(/^\/+|\/+$/g, "").replace(/\.git$/, "");
  return path ? `${scheme}//${host}/${path}` : null;
}

/** 已推送的 GitHub 分支直达与目标分支的对比页，其余情况打开仓库首页。 */
export function deliveryUrl(remote: string | null | undefined, branch: string | null, target: string | null | undefined, pushed: boolean): string | null {
  const repo = remoteWebUrl(remote);
  if (!repo || !pushed || !branch || !target || branch === target || !/^https:\/\/github\.com\//.test(repo)) return repo;
  const ref = (s: string) => s.split("/").map(encodeURIComponent).join("/");
  return `${repo}/compare/${ref(target)}...${ref(branch)}`;
}
