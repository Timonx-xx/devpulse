//! 核验交付：验收清单、核验状态与判定规则。
//!
//! 执行者只能改代码，不能写入这里的任何结论。条目通过只有两种来源：Runner 核实过的事实，
//! 或用户在桌面端的明确操作；两者都绑定当时的工作区树哈希，内容变了就要重新核验。

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcceptanceState {
    /// 执行者在干活
    Running,
    /// 执行回合正常结束，Runner 正在核验
    Verifying,
    Gap,
    Passed,
    /// 用户接受了剩余未完成项
    Accepted,
}

impl AcceptanceState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Verifying => "verifying",
            Self::Gap => "gap",
            Self::Passed => "passed",
            Self::Accepted => "accepted",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "running" => Self::Running,
            "verifying" => Self::Verifying,
            "gap" => Self::Gap,
            "passed" => Self::Passed,
            "accepted" => Self::Accepted,
            _ => return None,
        })
    }

    /// 只有这两种状态对应任务「已完成」。
    pub fn closed(self) -> bool {
        matches!(self, Self::Passed | Self::Accepted)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    /// 功能、修复：代码位置 + 覆盖测试 + 同一内容上测试通过
    #[default]
    Feature,
    /// 界面入口、体验：只认用户实测
    Ui,
    /// 指定平台、真机：只认该平台上的用户实测
    Platform,
    /// 提交、推送、合并：Runner 查询 Git
    Git,
    /// 安装包、发布：由用户确认
    Release,
    /// 改动范围与否定约束（如不要修改其他文件、只改指定文件）：按 Diff 文件清单核对
    Scope,
}

impl ItemKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Feature => "feature",
            Self::Ui => "ui",
            Self::Platform => "platform",
            Self::Git => "git",
            Self::Release => "release",
            Self::Scope => "scope",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "feature" => Self::Feature,
            "ui" => Self::Ui,
            "platform" => Self::Platform,
            "git" => Self::Git,
            "release" => Self::Release,
            "scope" => Self::Scope,
            _ => return None,
        })
    }

    /// 机器无论查到什么都不能替用户判通过。
    pub fn user_only(self) -> bool {
        matches!(self, Self::Ui | Self::Platform | Self::Release)
    }
}

/// 用户对单条的决定，与机器结论分开记录。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    /// 我已实测；只对当时的内容有效
    Tested,
    /// 免验
    Waived,
    /// 不做了
    Dropped,
    /// 先收下任务时保留为未完成项
    Deferred,
}

impl Decision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tested => "tested",
            Self::Waived => "waived",
            Self::Dropped => "dropped",
            Self::Deferred => "deferred",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "tested" => Self::Tested,
            "waived" => Self::Waived,
            "dropped" => Self::Dropped,
            "deferred" => Self::Deferred,
            _ => return None,
        })
    }
}

/// 通过或未通过的依据。界面默认折叠，点开才显示。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Evidence {
    /// `path:line`
    pub code: Vec<String>,
    /// `path · 测试名`
    pub tests: Vec<String>,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptanceItem {
    pub id: String,
    pub task_id: String,
    pub project_id: Option<String>,
    pub ordinal: i64,
    /// 用户原话片段，由 Runner 校验出自原文；用户手动添加的条目为空
    pub quote: String,
    pub text: String,
    pub kind: ItemKind,
    pub platform: Option<String>,
    pub required: bool,
    /// Runner 的结论：`None` 还没有核验过
    pub passed: Option<bool>,
    /// 结论来自哪里：`machine` / `git`
    pub source: Option<String>,
    /// 没通过的原因，一句话
    pub reason: String,
    pub evidence: Evidence,
    /// 结论对应的内容
    pub tree: Option<String>,
    pub decision: Option<Decision>,
    pub decision_tree: Option<String>,
    /// 由哪条未完成项带入
    pub origin_item_id: Option<String>,
    /// 未完成项关闭方式：`evidence` / `user`
    pub closed_by: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// 条目在当前内容下的实际结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Standing {
    Pending,
    Gap,
    Passed,
    Tested,
    Waived,
    Deferred,
    Dropped,
}

impl AcceptanceItem {
    /// `tree` 为空表示取不到当前内容，此时任何绑定内容的证据都不算数。
    pub fn standing(&self, tree: Option<&str>) -> Standing {
        let fresh = |t: &Option<String>| tree.is_some() && t.as_deref() == tree;
        match self.decision {
            Some(Decision::Dropped) => return Standing::Dropped,
            Some(Decision::Tested) if fresh(&self.decision_tree) => return Standing::Tested,
            Some(Decision::Waived) => return Standing::Waived,
            _ => {}
        }
        // 界面、平台、发布类条目即使被写了通过也不认
        if self.passed == Some(true) && fresh(&self.tree) && !self.kind.user_only() {
            return Standing::Passed;
        }
        if self.decision == Some(Decision::Deferred) {
            return Standing::Deferred;
        }
        if self.passed.is_none() && self.decision.is_none() { Standing::Pending } else { Standing::Gap }
    }

    /// 是否仍为未完成项：免验与先收下时保留的都算，只有有效证据或用户明确操作才能关闭。
    pub fn outstanding(&self) -> bool {
        self.required
            && self.closed_by.is_none()
            && !matches!(self.decision, Some(Decision::Tested | Decision::Dropped))
            && !(self.passed == Some(true) && !self.kind.user_only())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tally {
    /// 必需且没有取消的条目数
    pub total: i64,
    pub ok: i64,
    pub waived: i64,
    pub deferred: i64,
    pub gaps: i64,
}

pub fn tally(items: &[AcceptanceItem], tree: Option<&str>) -> Tally {
    let mut t = Tally::default();
    for i in items.iter().filter(|i| i.required) {
        match i.standing(tree) {
            Standing::Dropped => continue,
            Standing::Passed | Standing::Tested => t.ok += 1,
            Standing::Waived => t.waived += 1,
            Standing::Deferred => t.deferred += 1,
            Standing::Pending | Standing::Gap => t.gaps += 1,
        }
        t.total += 1;
    }
    t
}

/// 唯一的放行规则。`blocked`：整体性问题（测试失败、新增跳过标记、清单遗漏未处理），有它就不能算通过。
pub fn conclude(items: &[AcceptanceItem], tree: Option<&str>, blocked: bool) -> AcceptanceState {
    let t = tally(items, tree);
    if t.total == 0 || t.gaps > 0 || blocked {
        AcceptanceState::Gap
    } else if t.waived + t.deferred > 0 {
        AcceptanceState::Accepted
    } else {
        AcceptanceState::Passed
    }
}

/// 一句话结论。所有出口共用，避免各处说法不一。
pub fn headline(state: AcceptanceState, t: &Tally, note: &str) -> String {
    match state {
        AcceptanceState::Running => "执行中".into(),
        AcceptanceState::Verifying => "核验中".into(),
        AcceptanceState::Passed => format!("核验通过 {}/{}", t.ok, t.total),
        AcceptanceState::Gap if t.gaps > 0 && !note.is_empty() => format!("{} 项未通过核验 · {note}", t.gaps),
        AcceptanceState::Gap if t.gaps > 0 => format!("{} 项未通过核验", t.gaps),
        AcceptanceState::Gap if !note.is_empty() => format!("未通过核验 · {note}"),
        AcceptanceState::Gap => "未通过核验".into(),
        AcceptanceState::Accepted => {
            let mut out = "已收下".to_string();
            if t.waived > 0 {
                out.push_str(&format!(" · 免验 {} 项", t.waived));
            }
            // 收下之后内容又变时，没有免验的条目会重新变成未通过项，同样计入未完成保留
            if t.deferred + t.gaps > 0 {
                out.push_str(&format!(" · 未完成保留 {} 项", t.deferred + t.gaps));
            }
            if t.waived + t.deferred + t.gaps == 0 && !note.is_empty() {
                out.push_str(&format!(" · {note}"));
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn item(kind: ItemKind) -> AcceptanceItem {
        AcceptanceItem {
            id: "i".into(),
            task_id: "t".into(),
            project_id: None,
            ordinal: 1,
            quote: String::new(),
            text: "x".into(),
            kind,
            platform: None,
            required: true,
            passed: None,
            source: None,
            reason: String::new(),
            evidence: Evidence::default(),
            tree: None,
            decision: None,
            decision_tree: None,
            origin_item_id: None,
            closed_by: None,
            created_at: 0,
            updated_at: 0,
        }
    }

    #[test]
    fn only_fresh_evidence_passes() {
        let mut a = item(ItemKind::Feature);
        (a.passed, a.tree) = (Some(true), Some("t1".into()));
        assert_eq!(conclude(&[a.clone()], Some("t1"), false), AcceptanceState::Passed);
        assert_eq!(conclude(&[a.clone()], Some("t2"), false), AcceptanceState::Gap, "内容变了证据失效");
        assert_eq!(conclude(&[a.clone()], None, false), AcceptanceState::Gap, "取不到内容不放行");
        assert_eq!(conclude(&[a.clone()], Some("t1"), true), AcceptanceState::Gap, "测试失败等整体问题不放行");
        assert_eq!(conclude(&[], Some("t1"), false), AcceptanceState::Gap, "空清单不算通过");

        let mut ui = item(ItemKind::Ui);
        (ui.passed, ui.tree) = (Some(true), Some("t1".into()));
        assert_eq!(conclude(&[a.clone(), ui.clone()], Some("t1"), false), AcceptanceState::Gap, "界面类机器不能判通过");
        (ui.decision, ui.decision_tree) = (Some(Decision::Tested), Some("t1".into()));
        assert_eq!(conclude(&[a.clone(), ui.clone()], Some("t1"), false), AcceptanceState::Passed);
        assert_eq!(ui.standing(Some("t2")), Standing::Gap, "实测也绑定当时内容");

        let mut w = item(ItemKind::Feature);
        w.decision = Some(Decision::Waived);
        assert_eq!(conclude(&[a.clone(), w.clone()], Some("t1"), false), AcceptanceState::Accepted, "免验不显示通过");
        assert!(w.outstanding(), "免验默认保留为未完成项");
        w.decision = Some(Decision::Dropped);
        assert_eq!(conclude(&[w], Some("t1"), false), AcceptanceState::Gap, "全部取消不等于通过");

        let mut opt = item(ItemKind::Feature);
        opt.required = false;
        assert_eq!(conclude(&[a, opt], Some("t1"), false), AcceptanceState::Passed, "可选项不拦");
    }

    #[test]
    fn headlines_never_call_waived_passed() {
        let t = Tally { total: 5, ok: 3, waived: 1, deferred: 1, gaps: 0 };
        assert_eq!(headline(AcceptanceState::Accepted, &t, ""), "已收下 · 免验 1 项 · 未完成保留 1 项");
        assert_eq!(headline(AcceptanceState::Gap, &Tally { gaps: 2, ..t }, "测试未通过"), "2 项未通过核验 · 测试未通过");
        assert_eq!(headline(AcceptanceState::Passed, &Tally { total: 5, ok: 5, ..Default::default() }, ""), "核验通过 5/5");
    }
}
