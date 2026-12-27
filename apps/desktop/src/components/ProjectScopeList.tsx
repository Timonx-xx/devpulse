import { groupSelection, projectBadges, toggleGroup, type ProjectGroup } from "../projects";

/** 连接器的项目勾选列表：同一项目的本地与团队登记合并为一行，勾选对两侧同时生效。 */
export function ProjectScopeList({ groups, ids, onChange, labels }: {
  groups: ProjectGroup[]; ids: string[]; onChange: (ids: string[]) => void; labels: { on: string; off: string };
}) {
  return (
    <div className="pds-proj-list">
      {groups.map((g) => {
        const st = groupSelection(g, ids);
        return (
          <label key={g.id} className="fr pick pds-proj-row">
            <input
              type="checkbox"
              checked={st === "all"}
              ref={(el) => { if (el) el.indeterminate = st === "some"; }}
              onChange={() => onChange(toggleGroup(g, ids))}
            />
            <div className="fr-t">
              {g.name}{projectBadges(g).map((b) => <span key={b} className="opt-badge">{b}</span>)}
              <small>{g.local_path ?? g.remote_url ?? "未检出路径"}</small>
            </div>
            <span className={"pds-pill " + (st === "none" ? "off" : "ro")}>
              {st === "all" ? labels.on : st === "some" ? `部分${labels.on}` : labels.off}
            </span>
          </label>
        );
      })}
    </div>
  );
}
