//! 整行三方冲突合并引擎：
//! - 同文件/同记录不同行改动自动合并；
//! - 同行并发改动为不同内容时，保留本机与远端双版本并标记冲突区间，供人工选择。

use serde::{Deserialize, Serialize};

/// 冲突解决时选择的一侧。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FieldSide {
    Local,
    Remote,
}

/// 单个同行冲突块（保留共同基线、本机版本与远端版本）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LineConflict {
    /// 冲突在基线文本中的起始行索引（0-based）。
    pub base_start: usize,
    pub base_lines: Vec<String>,
    pub local_lines: Vec<String>,
    pub remote_lines: Vec<String>,
}

/// 整行三方合并结果。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LineMergeResult {
    /// 合并后文本；存在同行冲突时，冲突块以 `<<<<<<< local` / `=======` / `>>>>>>> remote` 包裹双版本。
    pub merged: String,
    /// 所有未能自动消解的同行冲突（空表示完全自动合并成功）。
    pub conflicts: Vec<LineConflict>,
}

impl LineMergeResult {
    pub fn is_clean(&self) -> bool {
        self.conflicts.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct EditHunk {
    base_start: usize,
    base_end: usize,
    replacement: Vec<String>,
}

fn split_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    text.split('\n').collect()
}

/// 计算 `base -> target` 的最小行级编辑块（公共前后缀剪枝 + LCS）。
fn diff_lines(base: &[&str], target: &[&str]) -> Vec<EditHunk> {
    let mut prefix = 0;
    while prefix < base.len() && prefix < target.len() && base[prefix] == target[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < base.len() - prefix
        && suffix < target.len() - prefix
        && base[base.len() - 1 - suffix] == target[target.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let b_mid = &base[prefix..base.len() - suffix];
    let t_mid = &target[prefix..target.len() - suffix];
    if b_mid.is_empty() && t_mid.is_empty() {
        return Vec::new();
    }
    if b_mid.is_empty() || t_mid.is_empty() {
        return vec![EditHunk {
            base_start: prefix,
            base_end: base.len() - suffix,
            replacement: t_mid.iter().map(|s| (*s).to_string()).collect(),
        }];
    }

    let n = b_mid.len();
    let m = t_mid.len();
    // 防止极端大文本导致 O(n*m) 内存膨胀：超过阈值时退化为整段替换块
    if n.saturating_mul(m) > 2_000_000 {
        return vec![EditHunk {
            base_start: prefix,
            base_end: base.len() - suffix,
            replacement: t_mid.iter().map(|s| (*s).to_string()).collect(),
        }];
    }

    let mut dp = vec![0u32; (n + 1) * (m + 1)];
    let idx = |i: usize, j: usize| i * (m + 1) + j;
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[idx(i, j)] = if b_mid[i] == t_mid[j] {
                dp[idx(i + 1, j + 1)] + 1
            } else {
                dp[idx(i + 1, j)].max(dp[idx(i, j + 1)])
            };
        }
    }

    let mut matches: Vec<(usize, usize)> = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if b_mid[i] == t_mid[j] {
            matches.push((i, j));
            i += 1;
            j += 1;
        } else if dp[idx(i + 1, j)] >= dp[idx(i, j + 1)] {
            i += 1;
        } else {
            j += 1;
        }
    }
    matches.push((n, m));

    let mut hunks = Vec::new();
    let (mut bi, mut tj) = (0, 0);
    for (mb, mt) in matches {
        if bi < mb || tj < mt {
            hunks.push(EditHunk {
                base_start: prefix + bi,
                base_end: prefix + mb,
                replacement: t_mid[tj..mt].iter().map(|s| (*s).to_string()).collect(),
            });
        }
        bi = mb + 1;
        tj = mt + 1;
    }
    hunks
}

/// 两个编辑区间是否冲突（重叠，或同一点处的并发插入）。
fn hunks_overlap(a: &EditHunk, b: &EditHunk) -> bool {
    if a.base_start == a.base_end && b.base_start == b.base_end {
        return a.base_start == b.base_start;
    }
    if a.base_start == a.base_end {
        return a.base_start >= b.base_start && a.base_start <= b.base_end;
    }
    if b.base_start == b.base_end {
        return b.base_start >= a.base_start && b.base_start <= a.base_end;
    }
    a.base_start < b.base_end && b.base_start < a.base_end
}

/// 把 `hunks` 中落入 `[span_start..span_end]` 的编辑回放到基线片段上。
fn apply_hunks_on_span(base: &[&str], span_start: usize, span_end: usize, hunks: &[EditHunk]) -> Vec<String> {
    let mut out = Vec::new();
    let mut pos = span_start;
    for h in hunks {
        while pos < h.base_start {
            out.push(base[pos].to_string());
            pos += 1;
        }
        out.extend(h.replacement.iter().cloned());
        pos = h.base_end;
    }
    while pos < span_end {
        out.push(base[pos].to_string());
        pos += 1;
    }
    out
}

/// 对任意多行文本执行整行三方合并：
/// - 同文件不同行修改自动合并；
/// - 同一行（或重叠行区间）被两方改为不同内容时，保留双版本并记录冲突块；
/// - 两方做出完全相同的修改时自动消解，不产生冲突。
pub fn merge_lines_3way(base: &str, local: &str, remote: &str) -> LineMergeResult {
    if local == remote {
        return LineMergeResult { merged: local.to_string(), conflicts: Vec::new() };
    }
    if local == base {
        return LineMergeResult { merged: remote.to_string(), conflicts: Vec::new() };
    }
    if remote == base {
        return LineMergeResult { merged: local.to_string(), conflicts: Vec::new() };
    }

    let b_lines = split_lines(base);
    let l_lines = split_lines(local);
    let r_lines = split_lines(remote);

    let l_hunks = diff_lines(&b_lines, &l_lines);
    let r_hunks = diff_lines(&b_lines, &r_lines);

    let mut out: Vec<String> = Vec::new();
    let mut conflicts: Vec<LineConflict> = Vec::new();
    let (mut li, mut ri, mut pos) = (0usize, 0usize, 0usize);

    while li < l_hunks.len() || ri < r_hunks.len() {
        let next_l = l_hunks.get(li);
        let next_r = r_hunks.get(ri);

        match (next_l, next_r) {
            (Some(lh), None) => {
                while pos < lh.base_start {
                    out.push(b_lines[pos].to_string());
                    pos += 1;
                }
                out.extend(lh.replacement.iter().cloned());
                pos = lh.base_end;
                li += 1;
            }
            (None, Some(rh)) => {
                while pos < rh.base_start {
                    out.push(b_lines[pos].to_string());
                    pos += 1;
                }
                out.extend(rh.replacement.iter().cloned());
                pos = rh.base_end;
                ri += 1;
            }
            (Some(lh), Some(rh)) if !hunks_overlap(lh, rh) => {
                let take_local = (lh.base_start, lh.base_end) < (rh.base_start, rh.base_end);
                if take_local {
                    while pos < lh.base_start {
                        out.push(b_lines[pos].to_string());
                        pos += 1;
                    }
                    out.extend(lh.replacement.iter().cloned());
                    pos = lh.base_end;
                    li += 1;
                } else {
                    while pos < rh.base_start {
                        out.push(b_lines[pos].to_string());
                        pos += 1;
                    }
                    out.extend(rh.replacement.iter().cloned());
                    pos = rh.base_end;
                    ri += 1;
                }
            }
            (Some(_), Some(_)) => {
                // 收集互相传递重叠的编辑簇
                let l_start_idx = li;
                let r_start_idx = ri;
                let mut span_start = l_hunks[li].base_start.min(r_hunks[ri].base_start);
                let mut span_end = l_hunks[li].base_end.max(r_hunks[ri].base_end);
                li += 1;
                ri += 1;
                loop {
                    let mut grew = false;
                    while li < l_hunks.len()
                        && (l_hunks[li].base_start < span_end
                            || (l_hunks[li].base_start == span_end && l_hunks[li].base_start == l_hunks[li].base_end))
                    {
                        span_start = span_start.min(l_hunks[li].base_start);
                        span_end = span_end.max(l_hunks[li].base_end);
                        li += 1;
                        grew = true;
                    }
                    while ri < r_hunks.len()
                        && (r_hunks[ri].base_start < span_end
                            || (r_hunks[ri].base_start == span_end && r_hunks[ri].base_start == r_hunks[ri].base_end))
                    {
                        span_start = span_start.min(r_hunks[ri].base_start);
                        span_end = span_end.max(r_hunks[ri].base_end);
                        ri += 1;
                        grew = true;
                    }
                    if !grew {
                        break;
                    }
                }

                while pos < span_start {
                    out.push(b_lines[pos].to_string());
                    pos += 1;
                }

                let local_slice = apply_hunks_on_span(&b_lines, span_start, span_end, &l_hunks[l_start_idx..li]);
                let remote_slice = apply_hunks_on_span(&b_lines, span_start, span_end, &r_hunks[r_start_idx..ri]);
                if local_slice == remote_slice {
                    out.extend(local_slice);
                } else {
                    let base_slice: Vec<String> =
                        b_lines[span_start..span_end].iter().map(|s| (*s).to_string()).collect();
                    emit_refined_cluster(span_start, &base_slice, &local_slice, &remote_slice, &mut out, &mut conflicts);
                }
                pos = span_end;
            }
            (None, None) => break,
        }
    }

    while pos < b_lines.len() {
        out.push(b_lines[pos].to_string());
        pos += 1;
    }

    LineMergeResult { merged: out.join("\n"), conflicts }
}

/// 在重叠编辑簇内细化到逐行边界：若首尾行仅有一侧改动（另一侧与基线一致），自动剥离合并，只保留真正同行冲突的最小区间。
fn emit_refined_cluster(
    span_start: usize,
    base: &[String],
    local: &[String],
    remote: &[String],
    out: &mut Vec<String>,
    conflicts: &mut Vec<LineConflict>,
) {
    if base.len() == local.len() && base.len() == remote.len() {
        let mut i = 0;
        while i < base.len() {
            if local[i] == remote[i] {
                out.push(local[i].clone());
                i += 1;
            } else if local[i] == base[i] {
                out.push(remote[i].clone());
                i += 1;
            } else if remote[i] == base[i] {
                out.push(local[i].clone());
                i += 1;
            } else {
                let start = i;
                while i < base.len() && local[i] != remote[i] && local[i] != base[i] && remote[i] != base[i] {
                    i += 1;
                }
                out.push("<<<<<<< local".into());
                out.extend_from_slice(&local[start..i]);
                out.push("=======".into());
                out.extend_from_slice(&remote[start..i]);
                out.push(">>>>>>> remote".into());
                conflicts.push(LineConflict {
                    base_start: span_start + start,
                    base_lines: base[start..i].to_vec(),
                    local_lines: local[start..i].to_vec(),
                    remote_lines: remote[start..i].to_vec(),
                });
            }
        }
        return;
    }
    out.push("<<<<<<< local".into());
    out.extend_from_slice(local);
    out.push("=======".into());
    out.extend_from_slice(remote);
    out.push(">>>>>>> remote".into());
    conflicts.push(LineConflict {
        base_start: span_start,
        base_lines: base.to_vec(),
        local_lines: local.to_vec(),
        remote_lines: remote.to_vec(),
    });
}

/// 按人工对每个冲突块的选择，将含冲突标记的合并文本收敛为最终版本。
pub fn apply_line_conflict_choices(merged_with_markers: &str, picks: &[FieldSide]) -> String {
    let lines = split_lines(merged_with_markers);
    let mut out: Vec<&str> = Vec::with_capacity(lines.len());
    let mut i = 0;
    let mut idx = 0;
    while i < lines.len() {
        if lines[i] == "<<<<<<< local" {
            let mut sep = None;
            let mut end = None;
            let mut j = i + 1;
            while j < lines.len() {
                if lines[j] == "=======" && sep.is_none() {
                    sep = Some(j);
                } else if lines[j] == ">>>>>>> remote" && sep.is_some() {
                    end = Some(j);
                    break;
                }
                j += 1;
            }
            if let (Some(s), Some(e)) = (sep, end) {
                let side = picks.get(idx).copied().unwrap_or(FieldSide::Local);
                match side {
                    FieldSide::Local => out.extend_from_slice(&lines[i + 1..s]),
                    FieldSide::Remote => out.extend_from_slice(&lines[s + 1..e]),
                }
                idx += 1;
                i = e + 1;
                continue;
            }
        }
        out.push(lines[i]);
        i += 1;
    }
    out.join("\n")
}
