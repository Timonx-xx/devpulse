// @vitest-environment happy-dom
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { CapsuleItem, TeamActivityItem } from "../src/api";
import { SourceMark } from "../src/components/SessionInfo";
import {
  FeishuLogo,
  SourceBadge,
  isFeishuSourceKind,
  resolveActivitySourceDisplay,
  resolveCapsuleSourceDisplay,
  resolveKbSourceDisplay,
} from "../src/components/SourceBadge";
import { TeamActivityFeed } from "../src/components/TeamActivityFeed";

describe("Feishu official logo & unified source badges", () => {
  it("renders official Feishu SVG logo for feishu tasks and icon marks for other task sources", () => {
    const feishuHtml = renderToStaticMarkup(<SourceMark source={{ kind: "feishu", group: "研发群" }} />);
    expect(feishuHtml).toContain('data-source="feishu"');
    expect(feishuHtml).toContain("feishu-logo");
    expect(feishuHtml).toMatch(/data:image\/svg|\.svg/);
    expect(feishuHtml).not.toContain("<svg");

    for (const kind of ["desktop", "capsule", "requirement", "snapshot"] as const) {
      const html = renderToStaticMarkup(<SourceMark source={{ kind }} />);
      expect(html).toContain(`data-source="${kind}"`);
      expect(html).toContain("<svg");
      expect(html).not.toContain("feishu-logo");
    }

    const museHtml = renderToStaticMarkup(<SourceMark source={{ kind: "private_bot", name: "Muse" }} />);
    expect(museHtml).toContain('data-source="private_bot"');
    expect(museHtml).toContain('data-engine="muse"');
    expect(museHtml).toContain('title="来自 Muse"');

    const genericBotHtml = renderToStaticMarkup(<SourceMark source={{ kind: "private_bot", name: "值班助手" }} />);
    expect(genericBotHtml).toContain('data-source="private_bot"');
    expect(genericBotHtml).toContain("<svg");
    expect(genericBotHtml).toContain('title="来自 值班助手"');
  });

  it("renders Feishu logo on Feishu source badges and distinct identifiers on non-Feishu sources", () => {
    const logoHtml = renderToStaticMarkup(<FeishuLogo size={16} />);
    expect(logoHtml).toContain('data-source="feishu"');
    expect(logoHtml).toMatch(/data:image\/svg|\.svg/);

    for (const kind of ["feishu", "feishu_record", "feishu_mention", "feishu_bot", "lark"]) {
      expect(isFeishuSourceKind(kind)).toBe(true);
      const html = renderToStaticMarkup(<SourceBadge kind={kind} />);
      expect(html).toContain("source-badge-feishu");
      expect(html).toContain("feishu-logo");
    }

    const manualHtml = renderToStaticMarkup(<SourceBadge kind="manual" label="手动提单" />);
    expect(manualHtml).toContain('data-source="manual"');
    expect(manualHtml).toContain("手动提单");
    expect(manualHtml).not.toContain("feishu-logo");

    const repoHtml = renderToStaticMarkup(<SourceBadge kind="repo_sync" />);
    expect(repoHtml).toContain("仓库同步");
    expect(repoHtml).not.toContain("feishu-logo");
  });

  it("resolves capsule, activity and KB source displays accurately", () => {
    expect(
      resolveCapsuleSourceDisplay({ source_kind: "feishu_record", status: "pool" } as CapsuleItem),
    ).toEqual({ kind: "feishu_record", label: "飞书多维表", isFeishu: true });

    expect(
      resolveCapsuleSourceDisplay({ source_kind: "feishu_bot", status: "pool" } as CapsuleItem),
    ).toEqual({ kind: "feishu_bot", label: "飞书群聊", isFeishu: true });

    expect(
      resolveCapsuleSourceDisplay({ source_kind: "manual", status: "pool" } as CapsuleItem),
    ).toEqual({ kind: "manual", label: "手动提单", isFeishu: false });

    expect(
      resolveCapsuleSourceDisplay({ source_kind: "manual", status: "open" } as CapsuleItem),
    ).toEqual({ kind: "manual", label: "桌面胶囊", isFeishu: false });

    expect(
      resolveCapsuleSourceDisplay({
        source_kind: "feishu_record",
        source_meta: { req_batch_id: "b1" },
        status: "pool",
      } as CapsuleItem),
    ).toEqual({ kind: "requirement_split", label: "需求拆解", isFeishu: false });

    expect(resolveKbSourceDisplay("feishu")).toEqual({ kind: "feishu", label: "飞书沉淀", isFeishu: true });
    expect(resolveKbSourceDisplay("apifox")).toEqual({ kind: "apifox", label: "Apifox", isFeishu: false });
    expect(resolveKbSourceDisplay("docs")).toBeNull();
  });

  it("renders Feishu logo for Feishu activity entries and source badges for non-Feishu entries", () => {
    const items: TeamActivityItem[] = [
      {
        id: "cap:f1",
        kind: "intake",
        ref_id: "f1",
        badge: "#H-11",
        title: "飞书同步缺陷",
        summary: "进入待认领池",
        status: "pool",
        source_kind: "feishu_record",
        actor_name: "飞书源同步",
        related_to_me: true,
        project_id: "p1",
        project_name: "主项目",
        source_url: "https://example.feishu.cn/base/1",
        at: 1_700_000_010_000,
      },
      {
        id: "kb:r1",
        kind: "kb",
        ref_id: "r1",
        badge: "知识沉淀",
        title: "架构规范更新",
        summary: "仓库知识同步（v2）· docs/arch.md",
        status: "repo_sync",
        source_kind: "repo_sync",
        actor_name: "爱丽丝",
        related_to_me: true,
        project_id: "p1",
        project_name: "主项目",
        source_url: null,
        at: 1_700_000_000_000,
      },
    ];
    expect(resolveActivitySourceDisplay(items[0]).isFeishu).toBe(true);
    expect(resolveActivitySourceDisplay(items[1])).toEqual({ kind: "repo_sync", label: "仓库同步", isFeishu: false });

    const html = renderToStaticMarkup(
      <TeamActivityFeed items={items} scope="all" onScopeChange={() => {}} defaultLimit={10} />,
    );
    expect(html).toContain("feishu-logo");
    // 来源只标一次：不再并列来源徽标与编号胶囊
    expect(html).not.toContain("source-badge");
    expect(html).not.toContain("pill");
    expect(html).toContain("#H-11");
    expect(html).toContain("飞书多维表");
    expect(html).toContain("仓库同步");
  });
});
