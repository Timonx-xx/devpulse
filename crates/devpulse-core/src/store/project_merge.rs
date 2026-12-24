//! 识别并归并「本地登记」与「团队中心」两侧的同一项目。
//!
//! - 同一团队空间内：把本地登记并入团队项目，任务、飞书绑定、需求与本机目录一并迁移。
//! - 跨空间（个人空间与团队空间）：数据保持隔离，只标注 `group_id` 供选择器合并展示。
//!
//! 两侧绑定了不同本机目录时视为有意登记，不归并；同时命中多个团队项目时无法判定归属，也不归并。

use std::collections::HashMap;

use rusqlite::params;

use super::{Result, Store};
use crate::model::ProjectView;

/// 中心为旧数据保留的默认项目标识，不代表具体项目。
const LEGACY_DEFAULT_SLUG: &str = "default";

struct Ident {
    id: String,
    space_id: String,
    is_hub: bool,
    slugs: Vec<String>,
    remote: Option<String>,
    repo_key: Option<String>,
    path: Option<String>,
}

fn norm_slug(raw: &str) -> Option<String> {
    let s = raw.trim().to_lowercase().replace(['_', ' ', '.'], "-");
    (!s.is_empty() && s != LEGACY_DEFAULT_SLUG).then_some(s)
}

fn norm_path(raw: &str) -> Option<String> {
    let s = raw.trim().replace('\\', "/");
    let s = s.trim_end_matches('/');
    let windows = s.as_bytes().get(1) == Some(&b':');
    (!s.is_empty()).then(|| if windows { s.to_lowercase() } else { s.to_string() })
}

/// 匹配强度：3 同仓库 > 2 同本机目录 > 1 标识一致；`None` 表示不是同一项目。
fn strength(hub: &Ident, local: &Ident) -> Option<u8> {
    let same_path = match (&hub.path, &local.path) {
        (Some(a), Some(b)) if a != b => return None,
        (Some(_), Some(_)) => true,
        _ => false,
    };
    if hub.repo_key.is_some() && hub.repo_key == local.repo_key {
        return Some(3);
    }
    if let (Some(a), Some(b)) = (&hub.remote, &local.remote) {
        return crate::remote::same_repo(a, b).then_some(3);
    }
    if hub.repo_key.is_some() && local.repo_key.is_some() {
        return None;
    }
    if same_path {
        return Some(2);
    }
    hub.slugs.iter().any(|s| local.slugs.contains(s)).then_some(1)
}

/// 唯一的最强匹配；并列时放弃。
fn best_hub<'a>(hubs: &[&'a Ident], local: &Ident) -> Option<&'a Ident> {
    let scored: Vec<(u8, &Ident)> = hubs.iter().filter_map(|h| Some((strength(h, local)?, *h))).collect();
    let top = scored.iter().map(|(n, _)| *n).max()?;
    let mut hits = scored.into_iter().filter(|(n, _)| *n == top);
    let (_, hit) = hits.next()?;
    hits.next().is_none().then_some(hit)
}

impl Store {
    fn project_idents(&self) -> Result<Vec<Ident>> {
        let mut st = self.conn.prepare(
            "SELECT p.id,p.space_id,p.hub_project_id,p.hub_slug,p.name,p.remote_url,p.repo_key,c.path
             FROM projects p LEFT JOIN project_checkouts c ON c.project_id=p.id AND c.device_id=?1
             WHERE p.deleted_at IS NULL ORDER BY p.created_at,p.id",
        )?;
        let rows = st.query_map([&self.device_id], |r| {
            let is_hub = r.get::<_, Option<String>>(2)?.is_some();
            let slug: Option<String> = r.get(3)?;
            let name: String = r.get(4)?;
            let remote: Option<String> = r.get::<_, Option<String>>(5)?.filter(|s| !s.trim().is_empty());
            let repo_key: Option<String> = r.get(6)?;
            // 团队项目只认中心登记的标识；本地登记用显示名（即目录名）比对
            let slugs = if is_hub { vec![slug] } else { vec![slug, Some(name)] };
            Ok(Ident {
                id: r.get(0)?,
                space_id: r.get(1)?,
                is_hub,
                slugs: slugs.into_iter().flatten().filter_map(|s| norm_slug(&s)).collect(),
                repo_key: repo_key.or_else(|| remote.as_deref().and_then(crate::sync::repo_key)),
                remote,
                path: r.get::<_, Option<String>>(7)?.as_deref().and_then(norm_path),
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// 记录团队项目在中心的标识。
    pub fn set_project_hub_slug(&mut self, project_id: &str, slug: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE projects SET hub_slug=COALESCE(?1,hub_slug) WHERE id=?2",
            params![slug.map(str::trim).filter(|s| !s.is_empty()), project_id],
        )?;
        Ok(())
    }

    /// 把团队空间内与某个团队项目重复的本地登记并入该团队项目，返回归并数量。
    pub fn merge_duplicate_hub_projects(&mut self, space_id: &str) -> Result<usize> {
        let mut merged = 0;
        // 归并可能让团队项目获得本机目录，影响后续判定，因此逐条重新读取
        loop {
            let idents = self.project_idents()?;
            let hubs: Vec<&Ident> = idents.iter().filter(|p| p.is_hub && p.space_id == space_id).collect();
            let Some((dup, hub)) = idents
                .iter()
                .filter(|p| !p.is_hub && p.space_id == space_id)
                .find_map(|p| Some((p, best_hub(&hubs, p)?)))
            else {
                return Ok(merged);
            };
            let key = dup.repo_key.as_deref().unwrap_or_default();
            let tx = self.conn.transaction()?;
            crate::sync::merge_project_into(&tx, &self.device_id, &dup.id, &hub.id, key)?;
            tx.commit()?;
            merged += 1;
        }
    }

    /// 已归并的项目：`(旧 ID, 现 ID)`。
    pub fn merged_projects(&self) -> Result<Vec<(String, String)>> {
        let mut st = self.conn.prepare("SELECT alias_id,canonical_id FROM sync_project_aliases")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub(super) fn annotate_project_groups(&self, list: &mut [ProjectView]) -> Result<()> {
        let idents = self.project_idents()?;
        let hubs: Vec<&Ident> = idents.iter().filter(|p| p.is_hub).collect();
        let groups: HashMap<&str, &str> = idents
            .iter()
            .filter(|p| !p.is_hub)
            .filter_map(|p| Some((p.id.as_str(), best_hub(&hubs, p)?.id.as_str())))
            .collect();
        let mut merged: HashMap<String, Vec<String>> = HashMap::new();
        for (old, now) in self.merged_projects()? {
            merged.entry(now).or_default().push(old);
        }
        for p in list {
            p.group_id = groups.get(p.project.id.as_str()).map(|s| s.to_string());
            p.merged_ids = merged.remove(&p.project.id).unwrap_or_default();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::Store;
    use crate::model::*;
    use rusqlite::params;

    const HTTP: &str = "http://gitlab.example.com/game/mlbb_lingguang.git";

    fn team() -> (Store, String) {
        let mut s = Store::open_in_memory().unwrap();
        let t = s.upsert_team_space("https://hub.example.com", Some("t"), "团队").unwrap();
        (s, t.id)
    }
    fn hub(s: &mut Store, sp: &str, id: &str, slug: &str, remote: Option<&str>) -> String {
        let p = s.upsert_hub_project(sp, id, "沐瞳灵光", remote, None).unwrap().project.id;
        s.set_project_hub_slug(&p, Some(slug)).unwrap();
        p
    }
    fn bind_doc(s: &Store, id: &str, project: &str, doc: &str) {
        s.conn
            .execute(
                "INSERT INTO feishu_bindings(id,project_id,doc_token,doc_url,doc_type,kind,title,created_at,updated_at)
                 VALUES (?1,?2,?3,'u','docx','doc','t',1,1)",
                params![id, project, doc],
            )
            .unwrap();
    }

    #[test]
    fn same_repo_merges_and_keeps_both_sides_bindings() {
        let (mut s, sp) = team();
        // 先本地登记，后同步到团队项目：旧实现会留下两条
        let local = s
            .add_project_in_space(&sp, "mlbb_lingguang", "E:/code/mlbb_lingguang", Some("ssh://git@gitlab.example.com:2222/game/mlbb_lingguang.git"))
            .unwrap()
            .project
            .id;
        let task = s
            .create_task(&NewTask { title: Some("t".into()), project_id: Some(local.clone()), ..Default::default() })
            .unwrap();
        let team_id = hub(&mut s, &sp, "hp", "lingguang", Some(HTTP));
        bind_doc(&s, "b1", &local, "doc-local");
        bind_doc(&s, "b2", &team_id, "doc-team");
        s.meta_set("feishu_bot_default_project_id", Some(&local)).unwrap();
        s.meta_set(&format!("project_history_ends:{local}"), Some("[]")).unwrap();

        assert_eq!(s.merge_duplicate_hub_projects(&sp).unwrap(), 1);
        assert_eq!(s.merge_duplicate_hub_projects(&sp).unwrap(), 0);
        let list = s.list_projects().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].project.id, team_id);
        assert_eq!(list[0].local_path.as_deref(), Some("E:/code/mlbb_lingguang"));
        assert_eq!(list[0].merged_ids, vec![local]);
        assert_eq!(s.list_feishu_bindings(Some(&team_id)).unwrap().len(), 2);
        assert_eq!(s.get_task(&task.task.id).unwrap().project_id.as_deref(), Some(team_id.as_str()));
        assert_eq!(s.meta_get("feishu_bot_default_project_id").unwrap().as_deref(), Some(team_id.as_str()));
        assert!(s.meta_get(&format!("project_history_ends:{team_id}")).unwrap().is_some());
    }

    #[test]
    fn slug_matches_only_without_conflicting_repo() {
        let (mut s, sp) = team();
        let id = hub(&mut s, &sp, "hp", "mlbb-lingguang", None);
        // 新登记立即并入团队项目
        let p = s.add_project_in_space(&sp, "mlbb_lingguang", "/w/a", Some(HTTP)).unwrap();
        assert_eq!(p.project.id, id);
        assert_eq!(p.local_path.as_deref(), Some("/w/a"));
        assert_eq!(p.project.remote_url.as_deref(), Some(HTTP));

        let (mut s, sp) = team();
        hub(&mut s, &sp, "hp", "web", Some("https://a.example.com/x/web.git"));
        s.add_project_in_space(&sp, "web", "/w/web", Some("https://b.example.com/y/web.git")).unwrap();
        assert_eq!(s.list_projects().unwrap().len(), 2);
    }

    #[test]
    fn different_checkouts_and_ambiguous_matches_stay_separate() {
        let (mut s, sp) = team();
        let id = hub(&mut s, &sp, "hp", "lingguang", Some(HTTP));
        s.bind_project_checkout(&id, "/w/a").unwrap();
        s.add_project_in_space(&sp, "copy", "/w/b", Some(HTTP)).unwrap();
        assert_eq!(s.list_projects().unwrap().len(), 2);

        let (mut s, sp) = team();
        hub(&mut s, &sp, "h1", "one", Some(HTTP));
        hub(&mut s, &sp, "h2", "two", Some(HTTP));
        s.conn
            .execute(
                "INSERT INTO projects(id,space_id,name,remote_url,created_at,updated_at,origin_device) VALUES ('x',?1,'x',?2,1,1,'d')",
                params![sp, HTTP],
            )
            .unwrap();
        assert_eq!(s.merge_duplicate_hub_projects(&sp).unwrap(), 0);
    }

    #[test]
    fn personal_and_team_rows_are_grouped_but_not_merged() {
        let (mut s, sp) = team();
        let mine = s.add_project("mlbb_lingguang", "/w/a", Some(HTTP)).unwrap().project.id;
        let id = hub(&mut s, &sp, "hp", "lingguang", Some(HTTP));
        assert_eq!(s.merge_duplicate_hub_projects(&sp).unwrap(), 0);
        let list = s.list_projects().unwrap();
        assert_eq!(list.len(), 2);
        let personal = list.iter().find(|p| p.project.id == mine).unwrap();
        assert_eq!(personal.group_id.as_deref(), Some(id.as_str()));
    }

    #[test]
    fn repo_comparison_ignores_ports_only_across_protocols() {
        use crate::remote::same_repo;
        assert!(same_repo("git@h.com:g/a.git", "http://h.com:8080/g/a"));
        assert!(same_repo("https://h.com:443/g/a", "https://h.com/g/a.git"));
        assert!(!same_repo("http://h.com:8080/g/a", "http://h.com:9090/g/a"));
        assert!(!same_repo("git@h.com:g/a.git", "git@h.com:g/b.git"));
    }
}
