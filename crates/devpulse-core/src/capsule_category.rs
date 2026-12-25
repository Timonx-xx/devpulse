//! 胶囊固定类别：库内存稳定英文键，标题统一为「类别：内容」。

/// (库内键, 中文名)；前端 `capsuleCategory.ts` 与此保持一致。
pub const CATEGORIES: [(&str, &str); 6] = [
    ("relay", "接力"),
    ("requirement", "需求"),
    ("bug", "缺陷"),
    ("ops", "运维"),
    ("decision", "决策"),
    ("retro", "复盘"),
];

/// 校验类别键，返回静态键（可安全拼入 SQL）。
pub fn parse_key(raw: &str) -> Option<&'static str> {
    let raw = raw.trim();
    CATEGORIES.iter().find(|(k, _)| *k == raw).map(|(k, _)| *k)
}

/// 拆出标题的类别前缀，支持 `缺陷：`、`缺陷:`、`【缺陷】`、`[缺陷]`；无前缀返回 `None`。
pub fn split_title(title: &str) -> Option<(&'static str, &str)> {
    let t = title.trim();
    CATEGORIES.iter().find_map(|(key, label)| {
        let rest = match t.strip_prefix(label) {
            Some(r) => r.trim_start().strip_prefix(['：', ':'])?,
            None => {
                let r = t.strip_prefix(['【', '['])?.strip_prefix(label)?.strip_prefix(['】', ']'])?;
                r.trim_start().trim_start_matches(['：', ':'])
            }
        };
        Some((*key, rest.trim()))
    })
}

/// 仅取标题前缀对应的类别键。
pub fn from_title(title: &str) -> Option<&'static str> {
    split_title(title).map(|(k, _)| k)
}

/// 拼出「类别：内容」；内容已带同类别前缀时不重复拼接，内容为空返回 `None`。
pub fn compose_title(key: &str, content: &str) -> Option<String> {
    let (key, label) = CATEGORIES.iter().find(|(k, _)| *k == key)?;
    let content = match split_title(content) {
        Some((k, rest)) if k == *key => rest,
        _ => content.trim(),
    };
    (!content.is_empty()).then(|| format!("{label}：{content}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_prefix_split_and_compose() {
        assert_eq!(split_title("缺陷：登录白屏"), Some(("bug", "登录白屏")));
        assert_eq!(split_title(" 运维: 扩容 "), Some(("ops", "扩容")));
        assert_eq!(split_title("【复盘】发布回滚"), Some(("retro", "发布回滚")));
        assert_eq!(split_title("[决策]：选型"), Some(("decision", "选型")));
        // 普通文字以类别词开头不算前缀
        assert_eq!(split_title("需求评审纪要"), None);
        assert_eq!(split_title("登录 缺陷：白屏"), None);

        assert_eq!(compose_title("bug", "登录白屏").as_deref(), Some("缺陷：登录白屏"));
        assert_eq!(compose_title("bug", "缺陷: 登录白屏").as_deref(), Some("缺陷：登录白屏"));
        assert_eq!(compose_title("relay", "需求：导出").as_deref(), Some("接力：需求：导出"));
        assert_eq!(compose_title("bug", "缺陷："), None);
        assert_eq!(compose_title("nope", "x"), None);
        assert_eq!(parse_key(" ops "), Some("ops"));
        assert_eq!(parse_key("ops' OR 1=1"), None);
    }
}
