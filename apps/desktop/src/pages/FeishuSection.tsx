import { useEffect, useState } from "react";
import { api } from "../api";
import { actions, activeTeamOf, useStore } from "../store";
import { getFeishuFlow } from "../feishuFlow";
import { Icon } from "../components/Icon";
import { FeishuBotSection } from "./FeishuBotSection";
import { TeamFeishuSection } from "./TeamFeishuSection";

const PERSONAL = "personal";

/**
 * 「设置 → 飞书」唯一入口：
 * 没有团队时先选「我自己用 / 和团队一起用」；有团队时页顶直接切换团队与个人，不受左下角空间影响。
 * 团队内再由 TeamFeishuSection 按成员 / 管理员分流。
 */
export function FeishuSection({ initialSpaceId }: { initialSpaceId?: string } = {}) {
  const teams = useStore((s) => s.hubSpaces);
  const activeTeam = useStore(activeTeamOf);
  const [picked, setPicked] = useState<string | null>(() => initialSpaceId ?? null);
  /** null 表示还在读取本机是否已用过个人飞书。 */
  const [hasPersonal, setHasPersonal] = useState<boolean | null>(null);

  useEffect(() => {
    api.feishuAppLink()
      .then((l) => setHasPersonal(l.state !== "none" || getFeishuFlow(PERSONAL) !== null))
      .catch(() => setHasPersonal(getFeishuFlow(PERSONAL) !== null));
  }, []);

  const joinTeam = () => actions.go({ kind: "team", connect: true });
  const fallback = activeTeam?.space_id ?? (hasPersonal ? PERSONAL : (teams.find((t) => t.connected) ?? teams[0])?.space_id);
  const mode = picked ?? fallback;
  if (hasPersonal === null && !activeTeam && !picked) return null;

  if (teams.length === 0 && !hasPersonal && picked !== PERSONAL) {
    return (
      <div className="fw-gate" data-testid="feishu-gate">
        <p className="fw-lead">在飞书里发消息派活、群聊提单，或把缺陷表和需求文档同步到项目。你准备怎么用？</p>
        <div className="fw-gate-cards">
          <article>
            <h4><Icon name="device" />我自己用</h4>
            <p>手机扫一下，生成你的专属机器人。私聊发一句话，就能让本机 AI 干活。</p>
            <small>共 2 步，不需要服务器</small>
            <button type="button" className="btn primary" onClick={() => setPicked(PERSONAL)}>开始个人绑定 →</button>
          </article>
          <article>
            <h4><Icon name="team" />和团队一起用</h4>
            <p>全团队共用一个机器人，群里提单进待认领池。成员不用自己建机器人。</p>
            <small>成员 2 步，管理员 3 步</small>
            <button type="button" className="btn" onClick={joinTeam}>去连接团队 →</button>
          </article>
        </div>
      </div>
    );
  }

  return (
    <>
      {teams.length > 0 && (
        <div className="fw-mode">
          <div className="seg" role="group" aria-label="飞书使用方式">
            {teams.map((t) => (
              <button key={t.space_id} type="button" className={mode === t.space_id ? "on" : ""} aria-pressed={mode === t.space_id} onClick={() => setPicked(t.space_id)}>
                团队飞书 · {t.name}
              </button>
            ))}
            <button type="button" className={mode === PERSONAL ? "on" : ""} aria-pressed={mode === PERSONAL} onClick={() => setPicked(PERSONAL)}>个人独立飞书</button>
          </div>
          <span className="small muted">{mode === PERSONAL ? "只归你自己用，和团队互不影响" : "全团队共用一个机器人"}</span>
        </div>
      )}
      {mode && mode !== PERSONAL ? <TeamFeishuSection key={mode} spaceId={mode} /> : <FeishuBotSection onJoinTeam={teams.length ? undefined : joinTeam} />}
    </>
  );
}
