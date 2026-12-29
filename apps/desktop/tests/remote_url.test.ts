import { expect, test } from "vitest";
import { deliveryUrl, remoteWebUrl } from "../src/remoteUrl";

test("远端地址换算为网页地址，拒绝无法识别的协议", () => {
  expect(remoteWebUrl("git@github.com:a/b.git")).toBe("https://github.com/a/b");
  expect(remoteWebUrl("ssh://git@git.example.com:2222/team/b.git")).toBe("https://git.example.com/team/b");
  expect(remoteWebUrl("https://git.example.com:8443/a/b.git")).toBe("https://git.example.com:8443/a/b");
  expect(remoteWebUrl("http://10.0.0.2:3000/a/b/")).toBe("http://10.0.0.2:3000/a/b");
  for (const bad of [null, "", "/srv/git/b.git", "file:///srv/b.git", "javascript:alert(1)", "C:\\repo\\b"]) expect(remoteWebUrl(bad)).toBeNull();
});

test("已推送的 GitHub 分支直达对比页，其余打开仓库首页", () => {
  const gh = "https://github.com/a/b.git";
  expect(deliveryUrl(gh, "feat/x#1", "main", true)).toBe("https://github.com/a/b/compare/main...feat/x%231");
  expect(deliveryUrl(gh, "feat/x", "main", false)).toBe("https://github.com/a/b");
  expect(deliveryUrl(gh, "main", "main", true)).toBe("https://github.com/a/b");
  expect(deliveryUrl("git@git.example.com:a/b.git", "feat/x", "main", true)).toBe("https://git.example.com/a/b");
});
