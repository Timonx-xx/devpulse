import { api } from "./api";

/** 查询成员离开会影响的未完成工作，返回给确认框用的一句话；没有影响或旧版 Hub 不支持时为空。 */
export async function memberWorkNotice(userId: string, spaceId: string | null, projectId?: string): Promise<string> {
  const query = projectId ? `?project_id=${encodeURIComponent(projectId)}` : "";
  const work = await api.hub("GET", `/api/members/${userId}/work${query}`, undefined, spaceId).catch(() => null);
  const parts = [
    work?.capsules > 0 && `${work.capsules} 个未完成胶囊将退回待认领池或发起人`,
    work?.dispatches > 0 && `${work.dispatches} 个进行中的派活将取消`,
  ].filter(Boolean);
  return parts.length ? `名下有${parts.join("，")}。` : "";
}
