//! 验收清单：需求验收标准 → 原文的编号或列表 → 一次只读拆分；都不可用时整段原话作一条。
//!
//! 每条都带用户原话片段，由这里校验确实出自原文，模型编不出用户没说过的要求。

use std::sync::LazyLock;

use devpulse_core::acceptance::{AcceptanceItem, ItemKind};
use devpulse_core::drift::AcceptanceCriterion;
use devpulse_core::store::acceptance::NewItem;
use regex::Regex;
use serde::Deserialize;

/// 清单上限；再多就没人逐条看了。
pub const MAX_ITEMS: usize = 30;
pub const MAX_TEXT: usize = 500;

fn re(s: &str) -> Regex {
    Regex::new(s).expect("内置正则")
}

static BULLET: LazyLock<Regex> = LazyLock::new(|| re(r"^(\s*)(?:(\d{1,2})\s*[.、．)）](?:\s*)|[（(](\d{1,2})[)）]\s*|([①-⑳])\s*|[-*•·]\s+(?:\[[ xX]\]\s*)?)(.+)$"));
static INLINE: LazyLock<Regex> = LazyLock::new(|| re(r"(?:^|[\s；;。，,：:、])(?:(\d{1,2})[、．)）]|(\d{1,2})\.(?:\s|\D)|[（(](\d{1,2})[)）]|([①-⑳]))"));
static MAC: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\bmac(?:os|\s?book|\s?mini)?\b|mac\s*(?:端|版|上|和|与|、)|苹果电脑"));
static WIN: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\bwin(?:dows|\s?10|\s?11)?\b|win(?:dows)?\s*(?:端|版|上|和|与|、)"));
static LINUX: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\blinux\b|linux\s*(?:端|版|上|和|与|、)"));
static IOS: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\bios\b|iphone|ipad|苹果手机"));
static ANDROID: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)android|安卓"));
static BOTH: LazyLock<Regex> = LazyLock::new(|| re(r"双端|两端|双平台|两个平台|跨平台"));
static DEVICE: LazyLock<Regex> = LazyLock::new(|| re(r"真机|实机"));
static RELEASE: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)安装包|发版|上架|打包|发布(?:到|版本|新版|正式|一版|上线|$|[，。,.；;])|\brelease\b|\bdmg\b|\bmsi\b|部署(?:到|上线|$|[，。,.；;])|上线"));
static GIT: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)(?:^|[，,。；;并后再然且]|\s)请?把?(?:代码|改动|修改)?\s*(?:提交(?:代码|改动|修改|到|一下|推送|并|后|$|[，。,.；;])|推送|git\s+(?:commit|push|merge)|push(?:\s|$|到)|commit(?:\s|$|[，。,.；;])|合[并入](?:到|进|回|入)?\s*(?:本地\s*)?(?:main|master|主干|主分支|主线|dev(?:elop)?\b|远端|$))|合[并入到进回]?到?\s*(?:本地\s*)?(?:(?:main|master)(?-u:\b)|主干|主分支|主线)")
});
static UI: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)界面|页面|按钮|入口|弹窗|弹层|浮层|样式|布局|颜色|配色|文案|显示|展示|动画|动效|交互|体验|图标|菜单|提示|点击|点开|拖拽|拖动|滚动|暗色|深色|主题|侧栏|侧边栏|卡片|字体|对齐|闪烁|卡顿|手感|看起来|好看|美观|间距|圆角|悬停|居中|窗口|标题栏|\bui\b|\bux\b|hover|tooltip")
});
/// 像是一项要求的说法，用来判断没被引用的句子是否可能漏掉。
static ASK: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)加|新增|增加|改|修|删|去掉|移除|支持|实现|优化|需要|要求|必须|不要|不能|不许|禁止|确保|保证|保留|迁移|补|调整|隐藏|显示|写|测试|测一|提交|推送|合并|发布|打包|升级|更新|替换|重构|拆|接入|兼容|同步|记录|导出|导入|\b(?:add|fix|remove|support|update|must|should|implement|ensure|test)\b")
});
static QUESTION: LazyLock<Regex> = LazyLock::new(|| re(r"^(?:为什么|为啥|怎么(?:回事|会)|是什么|什么(?:意思|原因)|解释|说明一下|why\b|what\b|how\b)|[?？]\s*$"));
static FILLER: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)^(?:好的?|可以|行|嗯+|继续(?:吧|做|执行|处理)?|谢谢|辛苦了?|ok(?:ay)?|go(?: on| ahead)?|continue|yes|对|是的|收到|没问题|就这样)[。.!！~\s]*$"));

fn platforms(text: &str) -> Vec<&'static str> {
    let mut out = Vec::new();
    for (r, name) in [(&MAC, "macOS"), (&WIN, "Windows"), (&LINUX, "Linux"), (&IOS, "iOS"), (&ANDROID, "Android")] {
        if r.is_match(text) {
            out.push(name);
        }
    }
    if out.is_empty() && BOTH.is_match(text) {
        out = vec!["macOS", "Windows"];
    }
    out
}

/// 分期、排期或暂缓说明（如「本轮只完成第 1 项」「其余留待下一轮」），不作为功能验收条目，也不当作遗漏需求。
static PHASING: LazyLock<Regex> = LazyLock::new(|| {
    re(r"^(?:(?:并且|而且|另外|另|且|并|注意|说明|备注|注)[：:，,\s]*)?(?:(?:本轮|本次|这一轮|这一批|当前轮|此轮|第[一1]轮|本阶段)\s*(?:只|仅|先)(?:完成|做|实现|处理|改|修|交付|推进)|(?:其余|其他|剩下|剩余|余下|后面|后续|第\s*\d+\s*[项条步个])(?:的)?(?:内容|条目|项|功能|需求|部分|任务)?\s*(?:留待|留到|放到|推迟|延后|下(?:一)?[轮批期次个]|后续(?:再|处理|完成|做|补)|暂不(?:做|完成|处理|实现|改|修|纳入)|先不做|不在本(?:轮|次)|本(?:轮|次)不做)|(?:留待|留到|放到|推迟到?|延后到?)\s*下(?:一)?[轮批期次个]|下(?:一)?[轮批期次个]再(?:做|完成|处理|实现|补)|(?:暂不|先不)(?:做|完成|处理|实现|纳入))")
});
/// 改动范围与否定约束（如「不要修改其他文件」「只改 src/a.rs」「不改功能逻辑」），按 Diff 文件清单核对，不要求正向代码行号。
static SCOPE: LazyLock<Regex> = LazyLock::new(|| {
    re(r#"(?i)(?:不要|别|不能|不可|不得|禁止|切勿|严禁|勿|不)(?:修改|改动|更改|改|动|碰|编辑|涉及)(?:任何)?(?:其他|其余|无关|别的|额外|已有|现有|外部)?(?:文件|代码|目录|模块|逻辑|功能|接口|测试|配置|依赖|迁移|文档|仓库)|(?:不要|别|不能|不可|不得|禁止|切勿|严禁|勿)(?:修改|改动|更改|改|动|碰|编辑|删除|删)\s*[`「“"']?[A-Za-z0-9_.*-]+(?:/[A-Za-z0-9_.*-]+|\.[A-Za-z0-9]{1,8})[`」”"']?|(?:^|[，,；;。、\s])(?:只|仅)(?:修改|改动|更改|改|限|限于)\s*(?:[`「“"']?[A-Za-z0-9_.*-]+(?:/[A-Za-z0-9_.*-]+|\.[A-Za-z0-9]{1,8})[`」”"']?|指定(?:文件|目录|模块)|文案)"#)
});
static POSITIVE_WORK: LazyLock<Regex> = LazyLock::new(|| {
    re(r"新增|增加|补齐|补充|补上|修复|支持|实现|优化|重构|接入|替换|迁移|加一个|加上|改成|改为")
});
static PAREN_SEG: LazyLock<Regex> = LazyLock::new(|| re(r"[（(]([^()（）]+)[)）]"));

fn trim_clause(s: &str) -> &str {
    s.trim().trim_matches(|c: char| "（）()，,。；;、!！?？：:\"'`「」“” ".contains(c))
}

/// 整段话是否只包含分期、排期或暂缓限定语（不包含本轮要做的具体需求）。
pub fn is_phasing_text(text: &str) -> bool {
    let pieces: Vec<&str> = text
        .split(['。', '！', '？', '!', '?', '；', ';', '，', ',', '、', '\n'])
        .map(trim_clause)
        .filter(|s| !s.is_empty())
        .collect();
    !pieces.is_empty() && pieces.iter().all(|p| PHASING.is_match(p))
}

/// 从条目文本中剥离附带的分期/暂缓限定语；若整条都是限定语则返回空串。
pub fn strip_phasing(text: &str) -> String {
    let no_paren = PAREN_SEG.replace_all(text, |c: &regex::Captures| {
        if is_phasing_text(&c[1]) { String::new() } else { c[0].to_string() }
    });
    if is_phasing_text(&no_paren) {
        return String::new();
    }
    let mut kept: Vec<String> = vec![];
    let mut changed = no_paren.as_ref() != text;
    for raw in no_paren.split(['。', '！', '？', '!', '?', '；', ';', '，', ',', '\n']) {
        let s = raw.trim();
        if s.is_empty() {
            continue;
        }
        if is_phasing_text(s) {
            changed = true;
            continue;
        }
        if s.contains('、') {
            let sub: Vec<&str> = s.split('、').map(str::trim).filter(|p| !p.is_empty()).collect();
            let rest: Vec<&str> = sub.iter().copied().filter(|p| !is_phasing_text(p)).collect();
            if rest.len() < sub.len() {
                changed = true;
                if !rest.is_empty() {
                    kept.push(rest.join("、"));
                }
                continue;
            }
        }
        kept.push(s.to_string());
    }
    if !changed {
        return text.trim().to_string();
    }
    kept.join("，").trim().trim_end_matches(['，', ',', '；', ';', '、', '。']).trim().to_string()
}

/// 是否为纯改动范围/否定约束条目（不含新增/修复等正向实现要求）。
pub fn is_scope_constraint(text: &str) -> bool {
    SCOPE.is_match(text) && !POSITIVE_WORK.is_match(text)
}

/// 原话是否明确包含 Git 提交/推送/合并交付要求。
pub(crate) fn has_git_deliverable(text: &str) -> bool {
    GIT.is_match(text)
}

/// 按原话定类。拿不准时宁可交给用户实测，也不让机器替界面与体验放行。
pub fn classify(text: &str) -> ItemKind {
    if !platforms(text).is_empty() || DEVICE.is_match(text) {
        ItemKind::Platform
    } else if RELEASE.is_match(text) {
        // 又合并又发版时按发版算：合并了不等于发出去了
        ItemKind::Release
    } else if GIT.is_match(text) {
        ItemKind::Git
    } else if is_scope_constraint(text) {
        ItemKind::Scope
    } else if UI.is_match(text) {
        ItemKind::Ui
    } else {
        ItemKind::Feature
    }
}

/// 一条原话变成条目；同时点名多个平台的按平台拆开，只测一端不能算两端都过。
pub fn expand(text: &str, quote: &str, hint: Option<ItemKind>, required: bool) -> Vec<NewItem> {
    let cleaned = strip_phasing(text);
    let text: String = cleaned.trim().chars().take(MAX_TEXT).collect();
    if text.is_empty() {
        return vec![];
    }
    let own = classify(&text);
    // 模型只能把条目收紧为由用户确认，或在文本本身确属范围约束时标为 scope，不能把功能条放松掉
    let kind = match hint {
        Some(h) if own == ItemKind::Feature && h.user_only() => h,
        Some(ItemKind::Scope) if own == ItemKind::Feature && is_scope_constraint(&text) => ItemKind::Scope,
        _ => own,
    };
    let item = |text: String, platform: Option<String>| NewItem { quote: quote.trim().to_string(), text, kind, platform, required, origin_item_id: None };
    let p = platforms(&text);
    match p.len() {
        0 => vec![item(text, None)],
        1 => vec![item(text, Some(p[0].into()))],
        _ => p.iter().map(|p| item(format!("{text}（{p}）"), Some(p.to_string()))).collect(),
    }
}

/// 原文的编号或列表。少于两条不算列表。
pub fn listed(text: &str) -> Vec<String> {
    let (mut out, mut base, mut fenced): (Vec<String>, Option<usize>, bool) = (vec![], None, false);
    // 列表之后隔着空行的普通段落不再属于最后一条
    let mut gap = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        if line.trim().is_empty() {
            gap = true;
            continue;
        }
        match BULLET.captures(line) {
            // `1.5 倍` 不是编号
            Some(c) if !(c.get(2).is_some() && c[5].starts_with(|x: char| x.is_ascii_digit()) && !line.contains(". ")) => {
                let indent = c[1].chars().map(|x| if x == '\t' { 4 } else { 1 }).sum::<usize>();
                let body = c[5].trim().to_string();
                match (base, out.last_mut()) {
                    (Some(b), Some(last)) if indent > b + 1 => last.push_str(&format!("；{body}")),
                    _ => {
                        base = base.or(Some(indent));
                        out.push(body);
                    }
                }
            }
            _ => {
                if let (false, Some(last), true) = (gap, out.last_mut(), line.starts_with([' ', '\t'])) {
                    last.push_str(line.trim());
                }
            }
        }
        gap = false;
    }
    if out.len() >= 2 {
        return out;
    }
    for line in text.lines() {
        let v = inline(line);
        if v.len() >= 2 {
            return v;
        }
    }
    vec![]
}

/// 写在一行里的 `1、… 2、…`；编号必须从 1 连续递增。
fn inline(line: &str) -> Vec<String> {
    let mut marks: Vec<(usize, usize)> = vec![];
    for c in INLINE.captures_iter(line) {
        let n = match c.get(4) {
            Some(m) => m.as_str().chars().next().map_or(0, |x| x as u32 - '①' as u32 + 1) as usize,
            None => (1..=3).find_map(|i| c.get(i)).and_then(|m| m.as_str().parse().ok()).unwrap_or(0),
        };
        if n != marks.len() + 1 {
            continue;
        }
        let first = (1..=4).find_map(|i| c.get(i)).expect("至少命中一种编号");
        let end = first.end() + line[first.end()..].chars().next().filter(|x| ".、．)）".contains(*x)).map_or(0, char::len_utf8);
        let start = first.start() - usize::from(line[..first.start()].ends_with('(')) - if line[..first.start()].ends_with('（') { '（'.len_utf8() } else { 0 };
        marks.push((start, end));
    }
    (0..marks.len())
        .map(|i| line[marks[i].1..marks.get(i + 1).map_or(line.len(), |n| n.0)].trim().trim_end_matches(['；', ';', '，', ',', '。']).to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

pub enum Plan {
    Items(Vec<NewItem>),
    /// 需要模型拆一次
    Ask,
}

/// 不花模型调用就能定下来的部分。`followup` 为追问：问题与应答不产生要求。
pub fn plan(text: &str, criteria: &[AcceptanceCriterion], followup: bool) -> Plan {
    let own: Vec<NewItem> = criteria.iter().flat_map(|c| expand(&c.text, &c.text, None, c.required)).collect();
    if !own.is_empty() {
        return Plan::Items(own);
    }
    let list = listed(text);
    if !list.is_empty() {
        return Plan::Items(list.iter().flat_map(|t| expand(t, t, None, true)).collect());
    }
    let t = text.trim();
    if t.is_empty() || is_phasing_text(t) || (followup && (FILLER.is_match(t) || (QUESTION.is_match(t) && clauses(t).len() <= 2))) {
        return Plan::Items(vec![]);
    }
    // 只有一个短句，没有可拆的余地
    if clauses(t).len() == 1 && t.chars().count() <= 60 && !t.contains(['和', '并', '及', '、']) {
        return Plan::Items(whole(t));
    }
    Plan::Ask
}

pub fn whole(text: &str) -> Vec<NewItem> {
    expand(text, text, None, true)
}

fn squash(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

/// 引用必须逐字出自原文，只忽略空白差异。
pub fn quoted(source: &str, quote: &str) -> bool {
    let q = squash(quote);
    !q.is_empty() && squash(source).contains(&q)
}

fn clauses(text: &str) -> Vec<&str> {
    text.split(['。', '！', '？', '!', '?', '；', ';', '，', ',', '\n']).map(str::trim).filter(|s| !s.is_empty()).collect()
}

const LIST_SEP: [char; 4] = ['、', '/', '及', '与'];

/// 一段里至少一半的相邻字对出现在条目里；模型会改语序、补主语，不能要求逐字相同。
fn overlaps(quote: &str, part: &str) -> bool {
    let c: Vec<char> = part.chars().collect();
    let pairs: Vec<String> = c.windows(2).map(|w| w.iter().collect()).collect();
    pairs.iter().filter(|p| quote.contains(p.as_str())).count() * 2 >= pairs.len()
}

/// 没有被任何条目引用、又像是要求的句子。
pub fn missing(sources: &[String], items: &[AcceptanceItem]) -> Vec<String> {
    let quotes: Vec<String> = items.iter().flat_map(|i| [squash(&i.quote), squash(&i.text)]).filter(|q| !q.is_empty()).collect();
    let mut out: Vec<String> = vec![];
    for s in sources {
        if FILLER.is_match(s.trim()) || (QUESTION.is_match(s.trim()) && clauses(s).len() <= 2) {
            continue;
        }
        for c in clauses(s) {
            if is_phasing_text(c) {
                continue;
            }
            let k = squash(c);
            let covered = quotes.iter().any(|q| q.contains(&k) || (k.contains(q.as_str()) && q.chars().count() * 2 >= k.chars().count()));
            // 「甲、乙及丙」拆成多条时没有哪条含整句，改看各段是否都有着落
            // 冒号前只是标题
            let body = c.rsplit(['：', ':']).next().unwrap_or(c);
            let parts: Vec<String> = body.split(LIST_SEP).map(squash).filter(|p| p.chars().count() >= 2).collect();
            let covered = covered || (!parts.is_empty() && (parts.len() > 1 || body != c) && parts.iter().all(|p| quotes.iter().any(|q| overlaps(q, p))));
            if k.chars().count() >= 4 && !c.ends_with(['：', ':']) && ASK.is_match(c) && !covered && !out.iter().any(|o| o == c) {
                out.push(c.to_string());
            }
        }
    }
    // 列表条目自带编号或短横，去掉标记后再比一次
    out.retain(|c| BULLET.captures(c).is_none_or(|m| { let k = squash(&m[5]); !quotes.iter().any(|q| q.contains(&k)) }));
    out
}

pub const SYSTEM: &str = "你只负责把用户的需求原话拆成可逐条核对的验收清单。不要执行需求，不要读写文件，不要运行命令。\n\
规则：\n\
- 每条只写一件可以独立核对的事，用用户的说法，不补充用户没提的要求；\n\
- quote 必须逐字摘自原话，是这条要求所在的最短完整片段；\n\
- 同一件事的限制条件并入该条，不单独成条；背景、原因、寒暄不成条；\n\
- 分期、排期或暂缓说明（如「本轮只完成第 1 项」「其余留待下一轮」「第 2 项先不做」）不要并入功能条目文本，也不单独作为验收条目；\n\
- 「不要修改其他文件」「只改某文件」「不改功能逻辑」这类改动范围/否定约束单独列为一条，kind 标为 scope，不要混入要求新增代码的功能条；\n\
- 点名多个平台时按平台拆开；\n\
- kind 取值：feature 功能或修复；ui 界面、入口、体验；platform 指定平台或真机；git 提交、推送、合并；release 安装包或发布；scope 改动范围与否定约束；\n\
- 只输出 JSON：{\"items\":[{\"text\":\"…\",\"quote\":\"…\",\"kind\":\"feature\"}]}，没有新要求时 items 为空数组。";

pub fn prompt(text: &str, existing: &[AcceptanceItem]) -> String {
    let mut out = String::new();
    if !existing.is_empty() {
        out.push_str("清单里已有以下条目。只列出下面这条新消息里新增的要求；提问、催促、对已有条目的重复说明都不算新增。\n");
        for i in existing {
            out.push_str(&format!("- {}\n", i.text));
        }
        out.push('\n');
    }
    out.push_str("用户原话：\n<<<\n");
    out.push_str(text);
    out.push_str("\n>>>");
    out
}

#[derive(Deserialize)]
struct Reply {
    items: Vec<ReplyItem>,
}

#[derive(Deserialize)]
struct ReplyItem {
    #[serde(default)]
    text: String,
    #[serde(default)]
    quote: String,
    #[serde(default)]
    kind: String,
}

/// 解析拆分结果。引用对不上原文的条目丢弃；全部对不上视为失败，由调用方退回整段原话。
pub fn parse(source: &str, reply: &str) -> Result<Vec<NewItem>, String> {
    let raw = crate::drift::extract_json_object(reply).ok_or("没有返回清单")?;
    let r: Reply = serde_json::from_str(raw).map_err(|e| format!("清单格式不对：{e}"))?;
    let had = !r.items.is_empty();
    let mut matched = false;
    let out: Vec<NewItem> = r
        .items
        .into_iter()
        .filter(|i| quoted(source, &i.quote))
        .inspect(|_| matched = true)
        .flat_map(|i| {
            let text = if i.text.trim().is_empty() { i.quote.clone() } else { i.text.clone() };
            let mut v = expand(&text, &i.quote, ItemKind::parse(&i.kind), true);
            // 模型改写时可能丢掉平台名，以原话为准
            let p = platforms(&i.quote);
            if p.len() == 1 {
                v.iter_mut().filter(|n| n.platform.is_none()).for_each(|n| (n.kind, n.platform) = (ItemKind::Platform, Some(p[0].into())));
            } else if p.len() > 1 && v.iter().all(|n| n.platform.is_none()) {
                v = p.iter().map(|p| NewItem { text: format!("{text}（{p}）"), kind: ItemKind::Platform, platform: Some(p.to_string()), ..v[0].clone() }).collect();
            }
            v
        })
        .take(MAX_ITEMS)
        .collect();
    if had && !matched { Err("清单引用与原话对不上".into()) } else { Ok(out) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(v: &[NewItem]) -> Vec<&str> {
        v.iter().map(|i| i.text.as_str()).collect()
    }

    fn stored(v: &[NewItem]) -> Vec<AcceptanceItem> {
        v.iter()
            .map(|n| AcceptanceItem {
                id: String::new(), task_id: String::new(), project_id: None, ordinal: 1, quote: n.quote.clone(), text: n.text.clone(), kind: n.kind,
                platform: n.platform.clone(), required: true, passed: None, source: None, reason: String::new(), evidence: Default::default(), tree: None,
                decision: None, decision_tree: None, origin_item_id: None, closed_by: None, created_at: 0, updated_at: 0,
            })
            .collect()
    }

    #[test]
    fn numbered_and_bulleted_lists_split_without_a_model() {
        for src in [
            "做这些：\n1. 导出支持 CSV\n2. 修复空指针\n3、补单元测试",
            "做这些：\n- 导出支持 CSV\n- [ ] 修复空指针\n* 补单元测试",
            "（1）导出支持 CSV\n（2）修复空指针\n（3）补单元测试",
            "① 导出支持 CSV\n② 修复空指针\n③ 补单元测试",
            "做这些：1、导出支持 CSV；2、修复空指针；3、补单元测试。",
            "做这些：1. 导出支持 CSV 2. 修复空指针 3. 补单元测试",
            "做这些：(1)导出支持 CSV；(2)修复空指针；(3)补单元测试",
        ] {
            assert_eq!(listed(src), ["导出支持 CSV", "修复空指针", "补单元测试"], "{src}");
        }
        assert_eq!(listed("1. 导出\n   - 支持 CSV\n   - 支持 JSON\n2. 导入"), ["导出；支持 CSV；支持 JSON", "导入"]);
        for src in ["把超时从 1.5 秒改成 2.5 秒", "升级到 v1.2.3", "```\n- a\n- b\n```\n照着改", "只有一条：\n- 导出"] {
            assert!(listed(src).is_empty(), "{src}");
        }
    }

    #[test]
    fn kinds_lean_towards_user_confirmation() {
        use ItemKind::*;
        for (t, k) in [
            ("修复并发写入丢数据", Feature),
            ("提交按钮加防抖", Ui),
            ("合并单元格时保留格式", Feature),
            ("合并到 main 并推送", Git),
            ("改完合main", Git),
            ("改完合main发版", Release),
            ("完成后提交", Git),
            ("把改动推送到远端", Git),
            ("打 dmg 安装包", Release),
            ("设置页加一个入口", Ui),
            ("Windows 上可以正常启动", Platform),
            ("真机验证一遍", Platform),
            ("windowed 读取要分页", Feature),
        ] {
            assert_eq!(classify(t), k, "{t}");
        }
    }

    #[test]
    fn two_platforms_become_two_items() {
        let v = whole("Mac 和 Windows 都要能正常启动");
        assert_eq!(v.iter().map(|i| i.platform.as_deref().unwrap()).collect::<Vec<_>>(), ["macOS", "Windows"]);
        assert_eq!(whole("双端验证").len(), 2);
    }

    #[test]
    fn invented_quotes_are_dropped_and_reported_as_missing() {
        let src = "给导出加 CSV 支持，顺便修复空列表时崩溃，Mac 和 Windows 都要验证";
        let v = parse(
            src,
            r#"```json
{"items":[{"text":"导出支持 CSV","quote":"给导出加 CSV 支持","kind":"feature"},
{"text":"支持 PDF","quote":"支持 PDF 导出","kind":"feature"},
{"text":"两端验证","quote":"Mac 和 Windows 都要验证","kind":"platform"}]}
```"#,
        )
        .unwrap();
        assert_eq!(texts(&v), ["导出支持 CSV", "两端验证（macOS）", "两端验证（Windows）"]);
        assert_eq!(missing(&[src.into()], &stored(&v)), ["顺便修复空列表时崩溃"]);
        assert!(parse(src, r#"{"items":[{"text":"x","quote":"没说过的话"}]}"#).is_err());
        assert!(parse(src, "拆不了").is_err());
        assert!(parse(src, r#"{"items":[]}"#).unwrap().is_empty());
        // 模型不能把界面条目放松成机器可判
        let v = parse("设置页加一个入口", r#"{"items":[{"text":"设置页加一个入口","quote":"设置页加一个入口","kind":"feature"}]}"#).unwrap();
        assert_eq!(v[0].kind, ItemKind::Ui);
    }

    #[test]
    fn follow_ups_only_add_real_requests() {
        for t in ["继续", "好的。", "为什么这么改？", "这个字段是什么意思？"] {
            assert!(matches!(plan(t, &[], true), Plan::Items(v) if v.is_empty()), "{t}");
        }
        assert!(matches!(plan("修复登录超时", &[], true), Plan::Items(v) if v.len() == 1));
        assert!(matches!(plan("修复登录超时，再补一个重试", &[], true), Plan::Ask));
        let c = AcceptanceCriterion { id: "1".into(), text: "超时后重试三次".into(), required: true };
        assert!(matches!(plan("修复登录超时，再补一个重试", &[c], false), Plan::Items(v) if texts(&v) == ["超时后重试三次"]));
    }

    #[test]
    fn enumerations_split_into_items_are_not_missing() {
        let src = "通知机制补齐：先试响再保存、Hub 重试与历史、离开转飞书";
        let v = |t: &[&str]| stored(&t.iter().flat_map(|t| whole(t)).collect::<Vec<_>>());
        assert!(missing(&[src.into()], &v(&["通知先试响再保存", "Hub 支持重试", "Hub 支持查看历史", "离开转飞书"])).is_empty());
        assert_eq!(missing(&[src.into()], &v(&["通知先试响再保存", "Hub 支持重试", "Hub 支持查看历史"])).len(), 1, "少一段仍要提醒");
    }

    #[test]
    fn full_lists_leave_nothing_missing() {
        let src = "请完成以下修改：\n1. 导出支持 CSV，文件名带日期\n2. 修复空列表崩溃\n\n另外要补一个回归测试。";
        let v: Vec<NewItem> = listed(src).iter().flat_map(|t| expand(t, t, None, true)).collect();
        assert_eq!(missing(&[src.into()], &stored(&v)), ["另外要补一个回归测试"]);
    }

    #[test]
    fn phasing_clauses_are_stripped_from_items_and_ignored_by_missing() {
        let src = "1. 导出支持 CSV\n2. 导入支持 JSON，本轮只完成第 1 项、其余留待下一轮。";
        let v: Vec<NewItem> = listed(src).iter().flat_map(|t| expand(t, t, None, true)).collect();
        assert_eq!(texts(&v), ["导出支持 CSV", "导入支持 JSON"]);
        assert!(missing(&[src.into()], &stored(&v)).is_empty(), "分期限定语不当作遗漏需求");

        // 括号里的暂缓说明与独立分期行同样剥离
        assert_eq!(strip_phasing("导入支持 JSON（其余留待下一轮）"), "导入支持 JSON");
        assert!(expand("本轮只完成第 1 项、其余留待下一轮", "本轮只完成第 1 项、其余留待下一轮", None, true).is_empty());
        assert!(matches!(plan("本轮只完成第 1 项，其余留待下一轮", &[], true), Plan::Items(v) if v.is_empty()));

        // 模型拆分若仍误带分期语，解析时也自动剥离且不判解析失败
        let parsed = parse(
            src,
            r#"{"items":[{"text":"导出支持 CSV","quote":"导出支持 CSV","kind":"feature"},{"text":"导入支持 JSON（其余留待下一轮）","quote":"导入支持 JSON","kind":"feature"},{"text":"本轮只完成第 1 项、其余留待下一轮","quote":"本轮只完成第 1 项、其余留待下一轮","kind":"feature"}]}"#,
        )
        .unwrap();
        assert_eq!(texts(&parsed), ["导出支持 CSV", "导入支持 JSON"]);
    }

    #[test]
    fn negative_and_scope_constraints_classify_as_scope_without_weakening_features() {
        for t in ["不要修改其他文件", "不改其他文件", "不要改动无关代码", "不要修改 Cargo.toml", "只改 src/export.rs", "只改文案，不改功能逻辑"] {
            assert_eq!(classify(t), ItemKind::Scope, "{t}");
        }
        // 带正向实现要求的条目不能被误归为 scope 而跳过代码与测试核验
        assert_eq!(classify("修复空指针，不要修改其他文件"), ItemKind::Feature);
        assert_eq!(classify("设置页加一个入口，不要修改其他文件"), ItemKind::Ui);
        assert_eq!(classify("其余字段保持原样"), ItemKind::Feature);
        assert!(!is_phasing_text("不要修改其他文件"));
    }
}
