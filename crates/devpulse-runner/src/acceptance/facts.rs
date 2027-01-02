//! Runner 自己查证的事实：命令能不能跑、跑到几个用例、有没有新增跳过标记、测试配置有没有被动过。

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use crate::git;

fn re(s: &str) -> Regex {
    Regex::new(s).expect("内置正则")
}

/// 命令里会掩盖失败的写法一律不收，否则退出码不可信。
pub fn check_command(cmd: &str, windows: bool) -> Result<(), String> {
    let (mut quote, mut plain) = (None::<char>, String::new());
    let mut it = cmd.chars().peekable();
    while let Some(c) = it.next() {
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') if !(windows && c == '\'') => quote = Some(c),
            (None, '\\') if !windows => {
                it.next();
            }
            _ => plain.push(c),
        }
    }
    let rest = plain.replace("&&", " ");
    let bad = |why: &str| Err(format!("命令 `{cmd}` {why}"));
    if cmd.contains(['\n', '\r']) {
        return bad("不能换行，请分成多条");
    }
    if rest.contains("||") {
        return bad("含有 `||`，失败会被掩盖");
    }
    if rest.contains(';') {
        return bad("含有 `;`，前一条的失败会被掩盖；请用 `&&` 或分成多条");
    }
    // `2>&1` 之类的重定向不算后台运行
    if re(r">&\d|&>").replace_all(&rest, " ").contains('&') {
        return bad("含有 `&`，后台运行拿不到结果；请用 `&&` 或分成多条");
    }
    if windows && rest.contains('|') {
        return bad("含有管道，Windows 上拿不到前一段的结果");
    }
    if re(r"(^|\s)(set\s+\+|!\s)").is_match(&plain) {
        return bad("改变了失败判定，不能用来核验");
    }
    Ok(())
}

static ANSI: LazyLock<Regex> = LazyLock::new(|| re(r"\x1b\[[0-9;?]*[A-Za-z]"));

pub fn strip_ansi(s: &str) -> String {
    ANSI.replace_all(s, "").replace('\r', "\n")
}

/// 命令实际跑到并通过的用例数；认不出输出格式时为空，绝不猜。
pub fn count_cases(output: &str) -> Option<u64> {
    static RULES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        [
            r"(?m)^test result: \w+\. (\d+) passed",                     // cargo test
            r"(?m)^\s*Summary .*?(\d+) passed",                          // cargo nextest
            r"(?m)^\s*Tests:?\s+(?:\d+ \w+(?:\s*\||,)\s*)*(\d+) passed", // vitest / jest
            r"(?m)^(?:=+ )?(?:\d+ \w+, )*(\d+) passed\b.* in [\d.:]+",   // pytest
            r"(?m)^(?:#|ℹ) pass (\d+)",                                  // node --test
            r"(?m)^Ran (\d+) tests? in",                                 // unittest
            r"(?m)^\s*(\d+) passing\b",                                  // mocha
            r"(?m)\bPassed:\s*(\d+)",                                    // dotnet
            r"(?m)^\s*Executed (\d+) tests?,",                           // XCTest
            r"(?m)^Tests run: (\d+),",                                   // maven
        ]
        .map(re)
        .into()
    });
    static NONE: LazyLock<Regex> = LazyLock::new(|| re(r"(?mi)^no test files found|no tests ran|^no tests found|\[no tests to run\]|\[no test files\]|^running 0 tests|^0 tests? "));
    static GO_PASS: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^\s*--- PASS: "));
    static GO_OK: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^ok\s+\S+\s+(?:[\d.]+s|\(cached\))(.*)$"));
    let text = strip_ansi(output);
    let mut found = None;
    for r in RULES.iter() {
        for c in r.captures_iter(&text) {
            found = Some(found.unwrap_or(0) + c[1].parse::<u64>().unwrap_or(0));
        }
    }
    let go = GO_PASS.find_iter(&text).count() as u64;
    if go > 0 {
        return Some(found.unwrap_or(0) + go);
    }
    // 不带 -v 的 go test 只报告包通过，数不出用例
    if found.is_none() && GO_OK.captures_iter(&text).any(|c| !c[1].contains("no tests to run")) {
        return None;
    }
    found.or_else(|| NONE.is_match(&text).then_some(0))
}

/// 本次新增的跳过或只跑部分用例的标记。只看新增行；原样挪动位置的不算。
pub fn new_skips(diff: &str) -> Vec<String> {
    static JS: LazyLock<Regex> =
        LazyLock::new(|| re(r"(?:^|[\s;{(])(?:(?:describe|it|test|suite|context|bench)(?:\.\w+)*\.(?:only|skip|todo|fixme)\b|(?:xit|xdescribe|xtest|xcontext|fit|fdescribe|fcontext)\s*\()"));
    static RS: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*#\[(?:ignore\b|cfg_attr\([^\]]*\bignore\b)"));
    static PY: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*(?:@(?:pytest\.mark\.(?:skip|skipif|xfail)|unittest\.(?:skip\w*|expectedFailure))\b|pytest\.(?:skip|xfail)\(|self\.skipTest\(|raise\s+(?:unittest\.)?SkipTest\b)"));
    static GO: LazyLock<Regex> = LazyLock::new(|| re(r"(?:^|[\s;{])[tbf]\.Skip(?:Now|f)?\("));
    static JVM: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*@(?:Disabled|Ignore)\b"));
    static SWIFT: LazyLock<Regex> = LazyLock::new(|| re(r"(?:^|[\s;{])(?:throw\s+XCTSkip|try\s+XCTSkip(?:If|Unless))"));
    let rule = |path: &str| -> Option<&'static Regex> {
        Some(match Path::new(path).extension()?.to_str()? {
            "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts" | "vue" | "svelte" => &JS,
            "rs" => &RS,
            "py" => &PY,
            "go" => &GO,
            "java" | "kt" | "kts" | "scala" | "groovy" => &JVM,
            "swift" => &SWIFT,
            _ => return None,
        })
    };
    let mut removed: Vec<&str> = vec![];
    let mut added: Vec<(String, &str)> = vec![];
    for (path, line) in changed_lines(diff) {
        let (sign, body) = line.split_at(1);
        let Some(m) = rule(&path).and_then(|r| r.find(body)) else { continue };
        // 写在字符串里的示例不是标记
        let quotes = body[..m.start()].chars().filter(|c| matches!(c, '"' | '\'' | '`')).count();
        if quotes % 2 == 1 {
            continue;
        }
        if sign == "-" { removed.push(body.trim()) } else { added.push((path, body.trim())) }
    }
    let mut out = vec![];
    for (path, body) in added {
        if let Some(i) = removed.iter().position(|r| *r == body) {
            removed.swap_remove(i);
            continue;
        }
        out.push(format!("{path}：{}", body.chars().take(120).collect::<String>()));
    }
    out.truncate(20);
    out
}

/// 统一 Diff 里的增删行，连同所在文件。
fn changed_lines(diff: &str) -> Vec<(String, &str)> {
    let (mut out, mut path, mut left) = (vec![], String::new(), (0usize, 0usize));
    static HUNK: LazyLock<Regex> = LazyLock::new(|| re(r"^@@ -\d+(?:,(\d+))? \+\d+(?:,(\d+))? @@"));
    for line in diff.lines() {
        // 按块头的行数推进：内容里恰好像文件头的行不会被误认
        if left.0 > 0 || left.1 > 0 {
            match line.as_bytes().first() {
                Some(b'+') => (left.1 = left.1.saturating_sub(1), out.push((path.clone(), line))).1,
                Some(b'-') => (left.0 = left.0.saturating_sub(1), out.push((path.clone(), line))).1,
                Some(b'\\') => {}
                _ => left = (left.0.saturating_sub(1), left.1.saturating_sub(1)),
            }
            continue;
        }
        if let Some(c) = HUNK.captures(line) {
            let n = |i: usize| c.get(i).map_or(1, |m| m.as_str().parse().unwrap_or(0));
            left = (n(1), n(2));
        } else if let Some(p) = line.strip_prefix("+++ ") {
            path = p.trim_end_matches('\t').trim_matches('"').trim_start_matches("b/").to_string();
        }
    }
    out
}

pub fn diff(root: &Path, base: &str, tree: &str, context: usize) -> Result<String, String> {
    git::run(root, &["-c", "core.quotepath=false", "diff", "--no-ext-diff", "--no-textconv", "--no-color", "-M", &format!("-U{context}"), base, tree]).map_err(|e| e.to_string())
}

pub fn changed_files(root: &Path, base: &str, tree: &str) -> Vec<String> {
    git::run(root, &["-c", "core.quotepath=false", "diff", "--name-only", "--no-renames", base, tree]).unwrap_or_default().lines().map(str::to_string).collect()
}

pub fn blob(root: &Path, tree: &str, path: &str) -> Option<String> {
    git::run(root, &["cat-file", "blob", &format!("{tree}:{path}")]).ok()
}

/// 测试文件本身不算测试脚本，改它们是正常工作。
pub fn is_test_file(path: &str) -> bool {
    static R: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)(?:^|/)(?:tests?|__tests__|specs?|e2e)/|[._-](?:test|spec|tests)\.[a-z]+$|(?:^|/)test_[^/]+\.py$|_test\.(?:go|py|rs|dart)$|(?:^|/)tests?\.rs$|Tests?\.(?:java|kt|swift|cs)$"));
    R.is_match(path)
}

/// 本次改过、会左右测试结果的脚本与配置，附内容指纹。需要用户看过才运行。
pub fn changed_scripts(root: &Path, base: &str, tree: &str, commands: &[String]) -> Vec<(String, String)> {
    static ALWAYS: LazyLock<Regex> = LazyLock::new(|| {
        re(r"(?i)(?:^|/)(?:(?:vitest|vite|jest|playwright|cypress|karma|ava|babel|wdio)\.(?:config|conf|workspace)\.[cm]?[jt]sx?(?:on)?|\.mocharc[^/]*|pytest\.ini|tox\.ini|noxfile\.py|conftest\.py|sitecustomize\.py|(?:GNU)?makefile|justfile|taskfile\.ya?ml|build\.rs|\.cargo/config(?:\.toml)?|nextest\.toml|(?:jest|vitest|test)[._-]?setup\.[cm]?[jt]sx?|setup[._-]?tests?\.[cm]?[jt]sx?|\.npmrc|\.env(?:\.test)?|build\.gradle(?:\.kts)?|pom\.xml)$")
    });
    // 这些文件常因加依赖而改动，只有动到测试相关的行才算
    static MAYBE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)(?:^|/)(?:cargo\.toml|pyproject\.toml|setup\.cfg|setup\.py|go\.mod)$"));
    static TESTY: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)pytest|test|addopts|harness|bench|\[profile|members|exclude|unittest"));
    let files = changed_files(root, base, tree);
    if files.is_empty() {
        return vec![];
    }
    let scripts_of = |path: &str, at: &str| -> serde_json::Value {
        let v: serde_json::Value = blob(root, at, path).and_then(|b| serde_json::from_str(&b).ok()).unwrap_or_default();
        serde_json::json!([v["scripts"], v["jest"], v["vitest"], v["mocha"], v["ava"]])
    };
    // 命令与 package.json 脚本里点名的文件
    let mut named: BTreeSet<String> = BTreeSet::new();
    let mut note = |text: &str, dir: &str| {
        for t in text.split(|c: char| c.is_whitespace() || "\"'=();&|".contains(c)).map(|t| t.trim_start_matches("./")).filter(|t| t.contains('.') || t.contains('/')) {
            named.insert(t.to_string());
            if !dir.is_empty() {
                named.insert(format!("{dir}/{t}"));
            }
        }
    };
    commands.iter().for_each(|c| note(c, ""));
    for p in git::run(root, &["ls-tree", "-r", "--name-only", tree]).unwrap_or_default().lines().filter(|p| p.rsplit('/').next() == Some("package.json")).take(50) {
        if let Some(m) = scripts_of(p, tree)[0].as_object() {
            let dir = p.trim_end_matches("package.json").trim_end_matches('/').to_string();
            m.values().filter_map(|v| v.as_str()).for_each(|s| note(s, &dir));
        }
    }
    let lines = diff(root, base, tree, 0).unwrap_or_default();
    let lines = changed_lines(&lines);
    let hit = |p: &String| {
        if p.rsplit('/').next() == Some("package.json") {
            return scripts_of(p, base) != scripts_of(p, tree);
        }
        // 新增源码目录里的普通文件不算；命令点名的测试文件也不算
        ALWAYS.is_match(p) || (named.contains(p) && !is_test_file(p)) || (MAYBE.is_match(p) && lines.iter().any(|(f, l)| f == p && TESTY.is_match(l)))
    };
    files
        .iter()
        .filter(|p| hit(p))
        .map(|p| (p.clone(), git::run(root, &["rev-parse", "--verify", "-q", &format!("{tree}:{p}")]).unwrap_or_else(|_| "deleted".into())))
        .collect()
}

/// 按仓库内容推荐测试命令，只用来预填，用户确认后才会运行。
pub fn suggest(root: &Path) -> Vec<String> {
    let read = |p: &str| std::fs::read_to_string(root.join(p)).unwrap_or_default();
    let mut out = vec![];
    let mut dirs: Vec<String> = vec![String::new()];
    for group in ["apps", "packages", "web", "frontend", "client"] {
        if root.join(group).join("package.json").is_file() {
            dirs.push(group.into());
        }
        if let Ok(rd) = std::fs::read_dir(root.join(group)) {
            let mut v: Vec<String> = rd.flatten().filter(|e| e.path().join("package.json").is_file()).map(|e| format!("{group}/{}", e.file_name().to_string_lossy())).collect();
            v.sort();
            dirs.extend(v);
        }
    }
    for d in dirs {
        let at = |f: &str| if d.is_empty() { f.to_string() } else { format!("{d}/{f}") };
        let pkg: serde_json::Value = serde_json::from_str(&read(&at("package.json"))).unwrap_or_default();
        let Some(t) = pkg["scripts"]["test"].as_str().filter(|t| !t.contains("no test specified")) else { continue };
        let has = |f: &str| root.join(at(f)).exists() || root.join(f).exists();
        let (pm, install) = if has("pnpm-lock.yaml") {
            ("pnpm", "pnpm install --frozen-lockfile")
        } else if has("yarn.lock") {
            ("yarn", "yarn install --frozen-lockfile")
        } else if has("bun.lockb") || has("bun.lock") {
            ("bun run", "bun install --frozen-lockfile")
        } else {
            ("npm", if has("package-lock.json") { "npm ci" } else { "npm install" })
        };
        // 直接调 vitest 时会进入监听模式，CI=1 由运行环境统一设置
        let _ = t;
        let mut cmd = format!("{pm} test");
        if !root.join(at("node_modules")).is_dir() && !root.join("node_modules").is_dir() {
            cmd = format!("{install} && {cmd}");
        }
        out.push(if d.is_empty() { cmd } else { format!("cd {d} && {cmd}") });
        if d.is_empty() {
            break;
        }
    }
    if root.join("Cargo.toml").is_file() {
        out.push(if read("Cargo.toml").contains("[workspace]") { "cargo test --workspace" } else { "cargo test" }.into());
    }
    if root.join("go.mod").is_file() {
        out.push("go test ./...".into());
    }
    let py = root.join("pytest.ini").is_file() || root.join("conftest.py").is_file() || root.join("tests/conftest.py").is_file() || read("pyproject.toml").contains("pytest");
    if py {
        out.push(if cfg!(windows) { "python -m pytest" } else { "python3 -m pytest" }.into());
    }
    out.truncate(4);
    out
}

/// 一条提交类要求包含的动作。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct GitAsk {
    pub commit: bool,
    pub push: bool,
    pub merge: Option<Option<String>>,
}

pub fn git_ask(text: &str) -> GitAsk {
    static MERGE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)合并|合入|合回|合到|合进|\bmerge\b"));
    static INTO: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)(?:合并|合入|合回|合到|合进|merge)\s*(?:到|进|回|入|into|to)?\s*(?:本地|远端)?\s*(?:的)?\s*([A-Za-z][\w./-]*|主干|主分支|主线)?"));
    static PUSH: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)推送|推到|\bpush\b"));
    let merge = MERGE.is_match(text).then(|| {
        INTO.captures(text).and_then(|c| c.get(1)).map(|m| m.as_str().to_string()).filter(|m| !["主干", "主分支", "主线", "push", "and"].contains(&m.as_str()))
    });
    GitAsk { commit: true, push: PUSH.is_match(text), merge }
}

/// 查 Git 是否真的做到了。返回没做到的原因与依据。
pub fn check_git(root: &Path, base: &str, ask: &GitAsk, main: Option<&str>) -> (Option<String>, String) {
    let ok = |args: &[&str]| git::run(root, args).is_ok();
    let head = git::run(root, &["rev-parse", "--short", "HEAD"]).unwrap_or_default();
    let note = format!("HEAD {head}");
    let fail = |m: &str| (Some(m.to_string()), note.clone());
    let ahead = git::run(root, &["rev-list", "--count", &format!("{base}..HEAD")]).ok().and_then(|n| n.trim().parse::<u64>().ok()).unwrap_or(0);
    if ahead == 0 {
        return fail("还没有新的提交");
    }
    if !git::run(root, &["status", "--porcelain"]).is_ok_and(|s| s.trim().is_empty()) {
        return fail("还有改动没提交");
    }
    if let Some(target) = &ask.merge {
        let names: Vec<String> = match target.as_deref().or(main) {
            Some(t) => vec![t.to_string()],
            None => ["main", "master"].map(str::to_string).into(),
        };
        let merged = names.iter().flat_map(|n| [format!("refs/heads/{n}"), format!("refs/remotes/{n}"), format!("refs/remotes/origin/{n}")]).any(|r| ok(&["merge-base", "--is-ancestor", "HEAD", &r]));
        if !merged {
            return fail(&format!("还没有合并到 {}", names.join(" 或 ")));
        }
    }
    if ask.push && git::run(root, &["branch", "-r", "--contains", "HEAD"]).unwrap_or_default().trim().is_empty() {
        return fail("还没有推送到远端");
    }
    (None, note)
}

/// 范围/否定约束条目基于 Diff 文件清单的核对结果。
#[derive(Debug, PartialEq, Eq)]
pub enum ScopeCheck {
    /// 可由 Diff 文件清单直接确定结果（`None` 为通过，`Some(reason)` 为超出范围）
    Decided(Option<String>, String),
    /// 依赖上下文语义（如「不要修改其他文件」），交给独立审查按改动文件清单核对
    NeedsReview,
}

fn path_matches(changed: &str, spec: &str) -> bool {
    let f = changed.trim().trim_start_matches("./").trim_start_matches('/');
    let p = spec.trim().trim_start_matches("./").trim_start_matches('/');
    if p.is_empty() {
        return false;
    }
    if let Some(dir) = p.strip_suffix("/*").or_else(|| p.strip_suffix('/')) {
        f == dir || f.starts_with(&format!("{dir}/")) || f.contains(&format!("/{dir}/"))
    } else {
        f == p || f.ends_with(&format!("/{p}")) || f.starts_with(&format!("{p}/"))
    }
}

/// 按 Diff 文件清单核对带明确路径的范围约束；纯上下文型约束（如「不要修改其他文件」）交给独立审查。
pub fn check_scope(text: &str, changed: &[String]) -> ScopeCheck {
    static PATH_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
        re(r"[`「“\x22']?([A-Za-z0-9_.-]+(?:/[A-Za-z0-9_.*-]+)+/?|[A-Za-z0-9_-]+\.(?:rs|ts|tsx|js|jsx|mjs|cjs|json|toml|md|css|html|yml|yaml|sql|py|go|sh|lock|txt))[`」”\x22']?")
    });
    static ALLOW_ONLY: LazyLock<Regex> = LazyLock::new(|| re(r"(?:^|[，,；;。、\s])(?:只|仅)(?:修改|改动|更改|改|限|限于)"));
    static FORBID: LazyLock<Regex> = LazyLock::new(|| re(r"(?:不要|别|不能|不可|不得|禁止|切勿|严禁|勿|不)(?:修改|改动|更改|改|动|碰|编辑|删除|删|涉及)"));
    static VAGUE_OTHER: LazyLock<Regex> = LazyLock::new(|| re(r"其他|其余|无关|别的|额外|功能逻辑|现有逻辑|原有逻辑"));

    let paths: Vec<String> = PATH_TOKEN
        .captures_iter(text)
        .filter_map(|c| c.get(1).map(|m| m.as_str().to_string()))
        .collect();
    if paths.is_empty() {
        return ScopeCheck::NeedsReview;
    }
    let note = format!("已核对改动文件清单（{} 个文件）", changed.len());
    if ALLOW_ONLY.is_match(text) {
        let extra: Vec<&str> = changed.iter().filter(|f| !paths.iter().any(|p| path_matches(f, p))).map(String::as_str).collect();
        return if extra.is_empty() {
            ScopeCheck::Decided(None, format!("{note}，均在限定范围内"))
        } else {
            ScopeCheck::Decided(Some(format!("改动超出限定范围：{}", extra.join("、"))), note)
        };
    }
    if FORBID.is_match(text) {
        let bad: Vec<&str> = changed.iter().filter(|f| paths.iter().any(|p| path_matches(f, p))).map(String::as_str).collect();
        if !bad.is_empty() {
            return ScopeCheck::Decided(Some(format!("改动了禁止修改的文件：{}", bad.join("、"))), note);
        }
        return if VAGUE_OTHER.is_match(text) {
            ScopeCheck::NeedsReview
        } else {
            ScopeCheck::Decided(None, format!("{note}，未触碰限制路径"))
        };
    }
    ScopeCheck::NeedsReview
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_that_hide_failures_are_rejected() {
        for c in ["cargo test", "cd a && pnpm test", "cargo test 2>&1 | tail -5", r#"npx vitest -t "a; b || c""#, "pytest -k 'x & y'"] {
            assert!(check_command(c, false).is_ok(), "{c}");
        }
        for c in ["npm test || true", "npm test; true", "npm test & wait", "npm test\ntrue", "! npm test", "set +o pipefail && npm test | tail"] {
            assert!(check_command(c, false).is_err(), "{c}");
        }
        assert!(check_command("npm test | findstr ok", true).is_err(), "Windows 拿不到管道前段的退出码");
        assert!(check_command("npm test && npm run lint", true).is_ok());
    }

    #[test]
    fn cases_are_counted_or_reported_unknown() {
        for (out, n) in [
            ("running 3 tests\ntest result: ok. 3 passed; 0 failed; 1 ignored\ntest result: ok. 0 passed; 0 failed", Some(3)),
            ("running 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored", Some(0)),
            (" Test Files  2 passed (2)\n      Tests  12 passed | 1 skipped (13)\n", Some(12)),
            (" \u{1b}[2m      Tests \u{1b}[22m \u{1b}[1m\u{1b}[31m1 failed\u{1b}[39m | \u{1b}[32m11 passed\u{1b}[39m (12)", Some(11)),
            ("No test files found, exiting with code 0", Some(0)),
            ("Tests:       1 skipped, 7 passed, 8 total", Some(7)),
            ("====== 5 passed, 1 warning in 0.12s ======", Some(5)),
            ("== 1 failed, 4 passed in 1.02s ==", Some(4)),
            ("===== no tests ran in 0.01s =====", Some(0)),
            ("===== 4 deselected in 0.01s =====\n", None),
            ("# tests 4\n# pass 4\n# fail 0", Some(4)),
            ("Ran 6 tests in 0.001s\n\nOK", Some(6)),
            ("ok  \tdemo/pkg\t0.3s", None),
            ("ok  \tdemo/pkg\t0.3s [no tests to run]", Some(0)),
            ("--- PASS: TestA (0.00s)\nok  \tdemo/pkg\t0.3s", Some(1)),
            ("all good", None),
        ] {
            assert_eq!(count_cases(out), n, "{out}");
        }
    }

    fn patch(path: &str, lines: &[&str]) -> String {
        let (add, del) = (lines.iter().filter(|l| l.starts_with('+')).count(), lines.iter().filter(|l| l.starts_with('-')).count());
        format!("diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -1,{del} +1,{add} @@\n{}\n", lines.join("\n"))
    }

    #[test]
    fn newly_added_skips_are_found() {
        for (p, l) in [
            ("a.test.ts", "+  it.only('x', () => {})"),
            ("a.test.ts", "+describe.skip('x', () => {})"),
            ("a.test.ts", "+foo();test.concurrent.only('x')"),
            ("a.spec.js", "+xit('x', f)"),
            ("src/a.rs", "+    #[ignore]"),
            ("src/a.rs", "+    #[ignore = \"慢\"]"),
            ("test_a.py", "+@pytest.mark.skip(reason='x')"),
            ("a_test.go", "+\tt.Skip(\"later\")"),
            ("ATest.java", "+  @Disabled"),
        ] {
            assert_eq!(new_skips(&patch(p, &[l])).len(), 1, "{p} {l}");
        }
        for (p, l) in [
            ("a.test.ts", "+  it('only', () => {})"),
            ("a.test.ts", "+  expect(code).toBe(\"it.only('x')\")"),
            ("README.md", "+it.only('x')"),
            ("src/a.rs", "+    let s = \"#[ignore]\";"),
            ("a.test.ts", "-  it.only('x', () => {})"),
            ("a.ts", "+  const fit = (a) => a; list.skip(3)"),
        ] {
            assert!(new_skips(&patch(p, &[l])).is_empty(), "{p} {l}");
        }
        assert!(new_skips(&patch("a.test.ts", &["-it.skip('x')", "+it.skip('x')"])).is_empty(), "只是挪了位置");
        // 内容像文件头的行不会带偏后面的判断
        assert_eq!(new_skips(&patch("a.test.ts", &["+++ b/x.md", "+it.only('x')"])).len(), 1);
    }

    fn repo() -> (tempfile::TempDir, String) {
        let d = tempfile::tempdir().unwrap();
        git::run(d.path(), &["init", "-q", "-b", "main"]).unwrap();
        std::fs::write(d.path().join("package.json"), r#"{"scripts":{"test":"node run.js"},"dependencies":{}}"#).unwrap();
        std::fs::write(d.path().join("run.js"), "1").unwrap();
        std::fs::write(d.path().join("a.js"), "1").unwrap();
        (d, String::new())
    }

    fn commit(d: &Path) -> String {
        git::run(d, &["add", "-A"]).unwrap();
        git::run(d, &["-c", "user.name=T", "-c", "user.email=t@localhost", "commit", "-q", "-m", "c", "--allow-empty"]).unwrap();
        git::run(d, &["rev-parse", "HEAD"]).unwrap()
    }

    #[test]
    fn only_test_related_script_changes_need_confirmation() {
        let (d, _) = repo();
        let base = commit(d.path());
        let cmds = ["npm test".to_string(), "./ci/check.sh".into()];
        let names = |tree: &str| changed_scripts(d.path(), &base, tree, &cmds).into_iter().map(|x| x.0).collect::<Vec<_>>();
        std::fs::write(d.path().join("a.js"), "2").unwrap();
        std::fs::write(d.path().join("package.json"), r#"{"scripts":{"test":"node run.js"},"dependencies":{"x":"1"}}"#).unwrap();
        std::fs::write(d.path().join("Cargo.toml"), "[dependencies]\nserde = \"1\"\n").unwrap();
        assert!(names(&commit(d.path())).is_empty(), "加依赖、改源码不打扰");
        std::fs::write(d.path().join("package.json"), r#"{"scripts":{"test":"true"}}"#).unwrap();
        std::fs::write(d.path().join("run.js"), "2").unwrap();
        std::fs::create_dir_all(d.path().join("ci")).unwrap();
        std::fs::write(d.path().join("ci/check.sh"), "true").unwrap();
        std::fs::write(d.path().join("vitest.config.ts"), "x").unwrap();
        assert_eq!(names(&commit(d.path())), ["ci/check.sh", "package.json", "vitest.config.ts"]);
    }

    #[test]
    fn suggestions_follow_the_repo() {
        let (d, _) = repo();
        assert_eq!(suggest(d.path()), ["npm install && npm test"]);
        std::fs::create_dir(d.path().join("node_modules")).unwrap();
        std::fs::write(d.path().join("pnpm-lock.yaml"), "").unwrap();
        std::fs::write(d.path().join("Cargo.toml"), "[workspace]").unwrap();
        assert_eq!(suggest(d.path()), ["pnpm test", "cargo test --workspace"]);
    }

    #[test]
    fn git_requests_are_checked_against_the_repo() {
        assert_eq!(git_ask("合并到 dev 并推送"), GitAsk { commit: true, push: true, merge: Some(Some("dev".into())) });
        assert_eq!(git_ask("完成后提交"), GitAsk { commit: true, push: false, merge: None });
        assert_eq!(git_ask("合并到主干"), GitAsk { commit: true, push: false, merge: Some(None) });
        let (d, _) = repo();
        let base = commit(d.path());
        let p = d.path();
        let why = |t: &str| check_git(p, &base, &git_ask(t), Some("main")).0;
        assert_eq!(why("提交").unwrap(), "还没有新的提交");
        git::run(p, &["checkout", "-q", "-b", "task"]).unwrap();
        std::fs::write(p.join("a.js"), "3").unwrap();
        commit(p);
        assert!(why("提交").is_none());
        std::fs::write(p.join("a.js"), "4").unwrap();
        assert_eq!(why("提交").unwrap(), "还有改动没提交");
        commit(p);
        assert!(why("推送").unwrap().contains("推送"));
        assert!(why("合并到 main").unwrap().contains("main"));
        git::run(p, &["branch", "-f", "main", "task"]).unwrap();
        assert!(why("合并到 main").is_none());
        let remote = tempfile::tempdir().unwrap();
        git::run(remote.path(), &["init", "-q", "--bare"]).unwrap();
        git::run(p, &["remote", "add", "origin", &remote.path().to_string_lossy()]).unwrap();
        git::run(p, &["push", "-q", "origin", "task"]).unwrap();
        assert!(why("推送").is_none());
    }

    #[test]
    fn scope_constraints_check_explicit_paths_and_delegate_contextual_ones() {
        let changed = vec!["src/export.rs".to_string(), "tests/export_test.rs".to_string()];
        assert_eq!(check_scope("不要修改其他文件", &changed), ScopeCheck::NeedsReview);
        assert!(matches!(check_scope("不要修改 Cargo.toml", &changed), ScopeCheck::Decided(None, _)));
        assert!(matches!(
            check_scope("不要修改 Cargo.toml", &["src/export.rs".into(), "Cargo.toml".into()]),
            ScopeCheck::Decided(Some(msg), _) if msg.contains("Cargo.toml")
        ));
        assert!(matches!(
            check_scope("只改 src/export.rs，不要修改其他文件", &["src/export.rs".into()]),
            ScopeCheck::Decided(None, _)
        ));
        assert!(matches!(
            check_scope("只改 src/export.rs，不要修改其他文件", &changed),
            ScopeCheck::Decided(Some(msg), _) if msg.contains("tests/export_test.rs")
        ));
    }
}
