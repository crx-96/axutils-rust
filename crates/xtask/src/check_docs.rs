//! 单临时 Workspace 免链接 Markdown 示例编译检查（`cargo xtask check-docs`）。
//!
//! 解析 `docs/examples/*.md` 中每个 Rust 代码块上方的自描述注释：
//! `<!-- axutils-example: features=[...] deps=[...] mode=[check|compile_fail] expect="..." -->`
//!
//! - `check` 模式（默认）：合并写入**单一临时 Cargo Workspace** 共享 `target/` 缓存，再按规范化的
//!   `(features, deps)` 签名分组执行 `cargo check --manifest-path ... --offline -j <jobs> -p <同组成员...>`
//!   （`<jobs>` 优先沿用有效正整数 `CARGO_BUILD_JOBS`，未设置时默认回退 `4`），
//!   既复用依赖编译产物又严格避免 Cargo 跨成员 feature unification 污染；
//! - `compile_fail` 模式：放入同一临时 workspace 的独立成员逐个执行 `cargo check -p ... --offline -j <jobs>`，
//!   断言必须以非零状态失败，且在指定 `expect` 时校验 stderr 包含预期关键字。

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fmt, fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
};

/// 临时 workspace 目录唯一递增序号。
static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

/// 单个示例的预期编译行为。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ExampleMode {
    /// 必须编译通过。
    Check,
    /// 必须编译失败（负向契约示例）。
    CompileFail,
}

/// 从 HTML 注释解析出的单个示例元数据。
#[derive(Clone, Debug, Eq, PartialEq)]
struct ExampleMeta {
    /// 仅对该示例启用的 `axutils` feature 列表（`default-features = false`）。
    features: Vec<String>,
    /// 示例额外需要的外部依赖（来自根 `[workspace.dependencies]`，格式如 `serde` 或 `serde:derive`）。
    deps: Vec<String>,
    /// 编译模式，默认 `ExampleMode::Check`。
    mode: ExampleMode,
    /// `compile_fail` 模式下要求 stderr 必须包含的子串。
    expect: Option<String>,
}

/// 从 Markdown 文档提取出的完整 Rust 示例。
#[derive(Clone, Debug, Eq, PartialEq)]
struct DocExample {
    /// 来源 Markdown 文件路径。
    file: PathBuf,
    /// 代码块起始行号（1 基）。
    start_line: usize,
    /// 关联的元数据。
    meta: ExampleMeta,
    /// Rust 源码正文。
    code: String,
}

/// `check-docs` 通过后的统计报告。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DocsReport {
    /// 扫描到的 Markdown 文件数量。
    pub(crate) files_scanned: usize,
    /// 执行正向 `check` 的示例数量。
    pub(crate) checked_examples: usize,
    /// 执行负向 `compile_fail` 校验的示例数量。
    pub(crate) compile_fail_examples: usize,
}

/// `check-docs` 错误汇总。
#[derive(Debug)]
pub(crate) struct CheckDocsError {
    /// 收集到的全部问题条目。
    issues: Vec<String>,
}

impl fmt::Display for CheckDocsError {
    /// 逐条输出带文件与行号的问题列表。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, issue) in self.issues.iter().enumerate() {
            if index > 0 {
                writeln!(f)?;
            }
            write!(f, "  [{}] {issue}", index + 1)?;
        }
        Ok(())
    }
}

/// 自动清理临时 Workspace 目录的 RAII 守卫。
struct TempDirGuard {
    /// 由本模块创建的唯一临时目录路径。
    path: PathBuf,
}

impl TempDirGuard {
    /// 在可写临时根目录（优先 `CARGO_TARGET_TMPDIR`、其次工作区 `target/tmp`）下创建唯一子目录。
    fn create(prefix: &str) -> Result<Self, String> {
        let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let base = env::var_os("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| repo_root().join("target").join("tmp"));
        let dir = base.join(format!("{prefix}-{}-{id}", std::process::id()));
        if dir.exists() {
            fs::remove_dir_all(&dir)
                .map_err(|error| format!("清理遗留临时目录 {} 失败: {error}", dir.display()))?;
        }
        fs::create_dir_all(&dir)
            .map_err(|error| format!("创建临时目录 {} 失败: {error}", dir.display()))?;
        Ok(Self { path: dir })
    }
}

impl Drop for TempDirGuard {
    /// 退出或 panic 时尽力回收临时目录，不残留构建垃圾。
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// 默认子 `cargo` 编译并发任务数（未设置有效 `CARGO_BUILD_JOBS` 时回退，避免打满宿主机或容器）。
const DEFAULT_SUB_CARGO_JOBS: &str = "4";

/// 从可选环境变量值解析子 `cargo` 并发任务数，仅接受正整数，否则回退安全默认值。
fn parse_sub_cargo_jobs(raw: Option<&str>) -> String {
    raw.and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|&jobs| jobs > 0)
        .map_or_else(
            || String::from(DEFAULT_SUB_CARGO_JOBS),
            |jobs| jobs.to_string(),
        )
}

/// 读取当前环境 `CARGO_BUILD_JOBS` 决定子 `cargo` 的 `-j` 并发上限。
fn resolve_sub_cargo_jobs() -> String {
    parse_sub_cargo_jobs(env::var("CARGO_BUILD_JOBS").ok().as_deref())
}

/// 定位工作区根目录（基于 `CARGO_MANIFEST_DIR` 向上两级）。
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("xtask must live under crates/xtask")
        .to_path_buf()
}

/// 解析 `check-docs` CLI 参数，支持可选 `--dir <PATH>` 覆盖默认 `docs/examples`。
fn parse_dir_arg(args: &[String]) -> Result<PathBuf, String> {
    let mut dir: Option<PathBuf> = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--dir" => {
                let value = iter
                    .next()
                    .ok_or_else(|| String::from("选项 --dir 缺少目录路径"))?;
                dir = Some(PathBuf::from(value));
            }
            other => {
                return Err(format!("未知选项 `{other}`；仅支持 [--dir <PATH>]"));
            }
        }
    }
    Ok(dir.unwrap_or_else(|| repo_root().join("docs").join("examples")))
}

/// 执行 `cargo xtask check-docs`。
pub(crate) fn run(args: &[String]) -> Result<DocsReport, CheckDocsError> {
    let examples_dir = parse_dir_arg(args).map_err(|msg| CheckDocsError { issues: vec![msg] })?;
    let root = repo_root();
    let workspace_deps = load_workspace_dependencies(&root.join("Cargo.toml"))
        .map_err(|msg| CheckDocsError { issues: vec![msg] })?;
    run_against(&examples_dir, &root, &workspace_deps)
}

/// 对给定示例目录和目标根包执行单临时 Workspace 校验（便于单元测试复用）。
fn run_against(
    examples_dir: &Path,
    axutils_root: &Path,
    workspace_deps: &BTreeMap<String, String>,
) -> Result<DocsReport, CheckDocsError> {
    let md_files =
        collect_markdown_files(examples_dir).map_err(|msg| CheckDocsError { issues: vec![msg] })?;
    if md_files.is_empty() {
        return Err(CheckDocsError {
            issues: vec![format!(
                "目录 {} 下未找到任何 .md 示例文件",
                examples_dir.display()
            )],
        });
    }

    let mut examples = Vec::new();
    let mut issues = Vec::new();

    for file in &md_files {
        let content = match fs::read_to_string(file) {
            Ok(text) => text,
            Err(error) => {
                issues.push(format!("读取 {} 失败: {error}", file.display()));
                continue;
            }
        };
        let (mut found, mut file_issues) = extract_examples(file, &content);
        examples.append(&mut found);
        issues.append(&mut file_issues);
    }

    if !issues.is_empty() {
        return Err(CheckDocsError { issues });
    }

    if examples.is_empty() {
        return Ok(DocsReport {
            files_scanned: md_files.len(),
            checked_examples: 0,
            compile_fail_examples: 0,
        });
    }

    let temp = TempDirGuard::create("axutils-check-docs")
        .map_err(|msg| CheckDocsError { issues: vec![msg] })?;
    let generated = generate_workspace(&temp.path, axutils_root, &examples, workspace_deps)
        .map_err(|msg| CheckDocsError { issues: vec![msg] })?;
    let check_groups = generated.check_groups;
    let compile_fail_members = generated.compile_fail_members;
    let checked_examples: usize = check_groups.values().map(Vec::len).sum();

    let cargo = env::var("CARGO").unwrap_or_else(|_| String::from("cargo"));
    let manifest_path = temp.path.join("Cargo.toml");
    let sub_tmp = temp.path.join(".tmp");
    fs::create_dir_all(&sub_tmp).map_err(|error| CheckDocsError {
        issues: vec![format!(
            "创建临时 TMPDIR {} 失败: {error}",
            sub_tmp.display()
        )],
    })?;
    let configure_sub_cargo = |cmd: &mut Command| {
        cmd.env("TEMP", &sub_tmp)
            .env("TMP", &sub_tmp)
            .env("TMPDIR", &sub_tmp);
        if env::var_os("AWS_LC_SYS_PREBUILT_NASM").is_none() {
            cmd.env("AWS_LC_SYS_PREBUILT_NASM", "1");
        }
    };

    let sub_jobs = resolve_sub_cargo_jobs();

    // 1. 按规范化 (features, deps) 分组批量 check，共享临时 target 缓存并严格杜绝跨组 feature unification。
    for ((features, deps), members) in &check_groups {
        let mut cmd = Command::new(&cargo);
        configure_sub_cargo(&mut cmd);
        cmd.args(["check", "--manifest-path"])
            .arg(&manifest_path)
            .args(["--offline", "-j", &sub_jobs]);
        for member in members {
            cmd.args(["-p", member]);
        }
        let output = cmd.output().map_err(|error| CheckDocsError {
            issues: vec![format!("执行 cargo check 失败: {error}")],
        })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            issues.push(format!(
                "正向示例分组 (features={features:?}, deps={deps:?}, members={members:?}) check 失败（退出码 {:?}）：\n{}",
                output.status.code(),
                stderr.trim()
            ));
        }
    }

    // 2. 逐个校验 compile_fail 模式示例必须编译失败且匹配可选预期关键字。
    for (member, example) in &compile_fail_members {
        let mut cmd = Command::new(&cargo);
        configure_sub_cargo(&mut cmd);
        let output = cmd
            .args(["check", "--manifest-path"])
            .arg(&manifest_path)
            .args(["-p", member, "--offline", "-j", &sub_jobs])
            .output()
            .map_err(|error| CheckDocsError {
                issues: vec![format!(
                    "执行 compile_fail 示例 {} ({}:{}) 失败: {error}",
                    member,
                    example.file.display(),
                    example.start_line
                )],
            })?;

        if output.status.success() {
            issues.push(format!(
                "{}:{}: compile_fail 示例意外编译通过",
                example.file.display(),
                example.start_line
            ));
            continue;
        }

        if let Some(expected) = &example.meta.expect {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if !stderr.contains(expected) {
                issues.push(format!(
                    "{}:{}: compile_fail 报错未包含预期关键字 `{expected}`",
                    example.file.display(),
                    example.start_line
                ));
            }
        }
    }

    if !issues.is_empty() {
        return Err(CheckDocsError { issues });
    }

    Ok(DocsReport {
        files_scanned: md_files.len(),
        checked_examples,
        compile_fail_examples: compile_fail_members.len(),
    })
}

/// 收集指定目录下按字典序排序的全部 `.md` 文件。
fn collect_markdown_files(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let entries = fs::read_dir(dir)
        .map_err(|error| format!("读取示例目录 {} 失败: {error}", dir.display()))?;
    let mut files = Vec::new();
    for entry in entries {
        let path = entry
            .map_err(|error| format!("遍历示例目录 {} 失败: {error}", dir.display()))?
            .path();
        if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("md") {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

/// 从单个 Markdown 文档提取全部 `rust` 围栏代码块及其上方自描述元数据注释。
fn extract_examples(file: &Path, content: &str) -> (Vec<DocExample>, Vec<String>) {
    let mut examples = Vec::new();
    let mut issues = Vec::new();
    let mut pending_meta: Option<Result<ExampleMeta, String>> = None;

    let lines: Vec<&str> = content.lines().collect();
    let mut idx = 0usize;

    while idx < lines.len() {
        let trimmed = lines[idx].trim();

        // 识别自描述 HTML 注释：`<!-- axutils-example: ... -->`。
        if let Some(rest) = trimmed.strip_prefix("<!--")
            && let Some(body) = rest.strip_suffix("-->")
            && let Some(spec) = body.trim().strip_prefix("axutils-example:")
        {
            pending_meta = Some(parse_metadata(spec.trim()));
            idx += 1;
            continue;
        }

        // 识别围栏代码块起点。
        if let Some(info) = trimmed.strip_prefix("```") {
            let start_line = idx + 1;
            let info_head = info.split([',', ' ', '\t']).next().unwrap_or("").trim();
            let is_rust = info_head == "rust";
            let mut body_lines = Vec::new();
            idx += 1;
            while idx < lines.len() && !lines[idx].trim_start().starts_with("```") {
                body_lines.push(lines[idx]);
                idx += 1;
            }
            // 跳过闭合围栏。
            if idx < lines.len() {
                idx += 1;
            }

            if is_rust {
                match pending_meta.take() {
                    Some(Ok(meta)) => examples.push(DocExample {
                        file: file.to_path_buf(),
                        start_line,
                        meta,
                        code: body_lines.join("\n"),
                    }),
                    Some(Err(err)) => issues.push(format!(
                        "{}:{start_line}: 自描述元数据无效: {err}",
                        file.display()
                    )),
                    None => issues.push(format!(
                        "{}:{start_line}: Rust 代码块缺少 `<!-- axutils-example: ... -->` 自描述元数据注释",
                        file.display()
                    )),
                }
            } else {
                pending_meta = None;
            }
            continue;
        }

        // 空行保留待绑定的元数据；非空正文清除，防止跨段落误配。
        if !trimmed.is_empty() {
            pending_meta = None;
        }
        idx += 1;
    }

    (examples, issues)
}

/// 解析 `features=[...] deps=[...] mode=[check|compile_fail] expect="..."` 属性串。
fn parse_metadata(spec: &str) -> Result<ExampleMeta, String> {
    let mut features = Vec::new();
    let mut deps = Vec::new();
    let mut mode = ExampleMode::Check;
    let mut expect = None;

    let mut chars = spec.chars().peekable();
    while chars.peek().is_some() {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        if chars.peek().is_none() {
            break;
        }

        let mut key = String::new();
        while let Some(&ch) = chars.peek() {
            if ch == '=' || ch.is_whitespace() {
                break;
            }
            key.push(ch);
            chars.next();
        }
        if chars.next() != Some('=') {
            return Err(format!("属性 `{key}` 缺少 `=`"));
        }

        let value = match chars.peek().copied() {
            Some('[') => {
                chars.next();
                let mut inner = String::new();
                let mut closed = false;
                for ch in chars.by_ref() {
                    if ch == ']' {
                        closed = true;
                        break;
                    }
                    inner.push(ch);
                }
                if !closed {
                    return Err(format!("属性 `{key}` 列表缺少闭合 `]`"));
                }
                inner
            }
            Some('"') => {
                chars.next();
                let mut inner = String::new();
                let mut closed = false;
                for ch in chars.by_ref() {
                    if ch == '"' {
                        closed = true;
                        break;
                    }
                    inner.push(ch);
                }
                if !closed {
                    return Err(format!("属性 `{key}` 字符串缺少闭合引号"));
                }
                inner
            }
            _ => {
                let mut token = String::new();
                while let Some(&ch) = chars.peek() {
                    if ch.is_whitespace() {
                        break;
                    }
                    token.push(ch);
                    chars.next();
                }
                token
            }
        };

        match key.as_str() {
            "features" => features = split_list(&value),
            "deps" => deps = split_list(&value),
            "mode" => {
                mode = match value.trim() {
                    "check" => ExampleMode::Check,
                    "compile_fail" => ExampleMode::CompileFail,
                    other => {
                        return Err(format!("未知 mode `{other}`；仅支持 check 或 compile_fail"));
                    }
                };
            }
            "expect" => {
                if !value.is_empty() {
                    expect = Some(value);
                }
            }
            other => return Err(format!("未知元数据属性 `{other}`")),
        }
    }

    Ok(ExampleMeta {
        features,
        deps,
        mode,
        expect,
    })
}

/// 拆分逗号分隔的列表项并去除空白与外层引号。
fn split_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(|item| item.trim_matches('"').to_owned())
        .collect()
}

/// 从根 `Cargo.toml` 的 `[workspace.dependencies]` 读取外部依赖声明行。
fn load_workspace_dependencies(manifest: &Path) -> Result<BTreeMap<String, String>, String> {
    let text = fs::read_to_string(manifest)
        .map_err(|error| format!("读取根 Cargo.toml {} 失败: {error}", manifest.display()))?;
    let mut in_section = false;
    let mut map = BTreeMap::new();

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_section = trimmed == "[workspace.dependencies]";
            continue;
        }
        if !in_section || trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((name, value)) = trimmed.split_once('=') {
            map.insert(name.trim().to_owned(), value.trim().to_owned());
        }
    }

    Ok(map)
}

/// 规范化分组签名：`(排序去重后的 features, 排序去重后的 deps)`。
type FeatureGroupKey = (Vec<String>, Vec<String>);

/// 生成的临时 Cargo Workspace 成员分组摘要。
struct GeneratedWorkspace {
    /// 正向 `check` 模式成员，按 `(features, deps)` 隔离分组，防止跨组 feature unification。
    check_groups: BTreeMap<FeatureGroupKey, Vec<String>>,
    /// 负向 `compile_fail` 模式的 `(成员包名, 示例元数据)` 列表。
    compile_fail_members: Vec<(String, DocExample)>,
}

/// 返回排序去重后的字符串列表，用于稳定的分组签名。
fn normalize_list(items: &[String]) -> Vec<String> {
    items
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// 生成单一临时 Cargo Workspace 与所有示例子包清单和源文件。
fn generate_workspace(
    temp_dir: &Path,
    axutils_root: &Path,
    examples: &[DocExample],
    workspace_deps: &BTreeMap<String, String>,
) -> Result<GeneratedWorkspace, String> {
    let mut members = Vec::new();
    let mut check_groups: BTreeMap<FeatureGroupKey, Vec<String>> = BTreeMap::new();
    let mut compile_fail_members = Vec::new();

    for (index, example) in examples.iter().enumerate() {
        let pkg_name = format!("axutils_example_{index:03}");
        let pkg_dir = temp_dir.join(&pkg_name);
        let src_dir = pkg_dir.join("src");
        fs::create_dir_all(&src_dir)
            .map_err(|error| format!("创建示例源码目录 {} 失败: {error}", src_dir.display()))?;

        let is_bin = example.code.contains("fn main(");
        let source_file = if is_bin { "main.rs" } else { "lib.rs" };

        fs::write(src_dir.join(source_file), format!("{}\n", example.code))
            .map_err(|error| format!("写入示例源码失败: {error}"))?;

        let manifest =
            render_example_manifest(&pkg_name, axutils_root, &example.meta, workspace_deps)?;
        fs::write(pkg_dir.join("Cargo.toml"), manifest)
            .map_err(|error| format!("写入示例 Cargo.toml 失败: {error}"))?;

        members.push(pkg_name.clone());
        match example.meta.mode {
            ExampleMode::Check => {
                let key = (
                    normalize_list(&example.meta.features),
                    normalize_list(&example.meta.deps),
                );
                check_groups.entry(key).or_default().push(pkg_name);
            }
            ExampleMode::CompileFail => compile_fail_members.push((pkg_name, example.clone())),
        }
    }

    let member_list = members
        .iter()
        .map(|name| format!("    \"{name}\","))
        .collect::<Vec<_>>()
        .join("\n");
    let root_manifest = format!(
        "[workspace]\nresolver = \"3\"\nmembers = [\n{member_list}\n]\n\n[profile.dev]\ndebug = false\ncodegen-units = 32\n\n[profile.dev.package.\"*\"]\ndebug = false\n"
    );
    fs::write(temp_dir.join("Cargo.toml"), root_manifest)
        .map_err(|error| format!("写入临时 workspace Cargo.toml 失败: {error}"))?;

    // 复用仓库根 Cargo.lock（若存在），确保离线模式下解析与主工作区一致且避开 yanked 版本。
    let root_lock = axutils_root.join("Cargo.lock");
    if root_lock.is_file() {
        fs::copy(&root_lock, temp_dir.join("Cargo.lock"))
            .map_err(|error| format!("复制根 Cargo.lock 至临时 workspace 失败: {error}"))?;
    }

    Ok(GeneratedWorkspace {
        check_groups,
        compile_fail_members,
    })
}

/// 生成单个示例包的最小隔离 `Cargo.toml`，聚合同一依赖声明的全部 extra features 并正确写入 inline table。
fn render_example_manifest(
    pkg_name: &str,
    axutils_root: &Path,
    meta: &ExampleMeta,
    workspace_deps: &BTreeMap<String, String>,
) -> Result<String, String> {
    let features = normalize_list(&meta.features)
        .iter()
        .map(|f| format!("\"{f}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let root_path = axutils_root.to_string_lossy().replace('\\', "/");

    let mut manifest = format!(
        "[package]\nname = \"{pkg_name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[dependencies]\naxutils = {{ path = \"{root_path}\", default-features = false, features = [{features}] }}\n"
    );

    // 按依赖名聚合同一示例声明的全部附加 feature（例如 `deps=[tokio:rt, tokio:macros]`）。
    let mut aggregated_deps: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for dep_spec in &meta.deps {
        let (name, extra_feature) = match dep_spec.split_once(':') {
            Some((n, f)) => (n.trim(), Some(f.trim())),
            None => (dep_spec.trim(), None),
        };
        let extras = aggregated_deps.entry(name.to_owned()).or_default();
        if let Some(feat) = extra_feature
            && !feat.is_empty()
        {
            extras.insert(feat.to_owned());
        }
    }

    for (name, extras) in aggregated_deps {
        let Some(entry) = workspace_deps.get(&name) else {
            return Err(format!(
                "示例依赖 `{name}` 未在根 Cargo.toml [workspace.dependencies] 中登记"
            ));
        };
        let value = if extras.is_empty() {
            entry.clone()
        } else {
            merge_dependency_features(entry, &extras)?
        };
        manifest.push_str(&format!("{name} = {value}\n"));
    }

    Ok(manifest)
}

/// 将附加 feature 列表合并到版本字符串或 inline table 依赖声明中。
fn merge_dependency_features(entry: &str, extras: &BTreeSet<String>) -> Result<String, String> {
    let trimmed = entry.trim();
    if trimmed.starts_with('"') {
        let formatted = format_feature_array(extras);
        return Ok(format!(
            "{{ version = {trimmed}, features = [{formatted}] }}"
        ));
    }

    if trimmed.starts_with('{') && trimmed.ends_with('}') {
        // 检查 inline table 中是否已存在 `features = [...]`，存在则去重合并，否则追加字段。
        if let Some(pos) = find_features_key(trimmed) {
            let after_key = &trimmed[pos + "features".len()..];
            let eq_offset = after_key
                .find('=')
                .ok_or_else(|| format!("无法解析依赖 features 字段：{trimmed}"))?;
            let after_eq = &after_key[eq_offset + 1..];
            let open_offset = after_eq
                .find('[')
                .ok_or_else(|| format!("依赖 features 字段缺少 `[`：{trimmed}"))?;
            let close_offset = after_eq[open_offset + 1..]
                .find(']')
                .ok_or_else(|| format!("依赖 features 字段缺少 `]`：{trimmed}"))?;

            let list_start = pos + "features".len() + eq_offset + 1 + open_offset + 1;
            let list_end = list_start + close_offset;
            let mut merged = BTreeSet::new();
            for existing in split_list(&trimmed[list_start..list_end]) {
                merged.insert(existing);
            }
            for extra in extras {
                merged.insert(extra.clone());
            }
            let formatted = format_feature_array(&merged);
            return Ok(format!(
                "{}{formatted}{}",
                &trimmed[..list_start],
                &trimmed[list_end..]
            ));
        }

        let inner = trimmed[1..trimmed.len() - 1].trim();
        let formatted = format_feature_array(extras);
        let sep = if inner.is_empty() { "" } else { ", " };
        return Ok(format!("{{ {inner}{sep}features = [{formatted}] }}"));
    }

    Err(format!("不支持的依赖声明格式：{trimmed}"))
}

/// 在 inline table 顶层定位 `features` 键名起点（要求键名前后为分隔符）。
fn find_features_key(table: &str) -> Option<usize> {
    let key = "features";
    let mut search_from = 0usize;
    while let Some(rel) = table[search_from..].find(key) {
        let start = search_from + rel;
        let end = start + key.len();
        let left_ok = start == 0
            || table[..start]
                .chars()
                .next_back()
                .is_some_and(|c| c == '{' || c == ',' || c.is_whitespace());
        let right_ok = table[end..]
            .chars()
            .next()
            .is_some_and(|c| c == '=' || c.is_whitespace());
        if left_ok && right_ok {
            return Some(start);
        }
        search_from = end;
    }
    None
}

/// 将有序 feature 集合格式化为 TOML 字符串数组内容。
fn format_feature_array(features: &BTreeSet<String>) -> String {
    features
        .iter()
        .map(|f| format!("\"{f}\""))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, fs, path::Path};

    use super::{
        ExampleMode, TempDirGuard, extract_examples, generate_workspace, parse_metadata,
        parse_sub_cargo_jobs, render_example_manifest, run_against,
    };

    #[test]
    fn resolves_sub_cargo_jobs_with_safe_fallback() {
        assert_eq!(parse_sub_cargo_jobs(Some("2")), "2");
        assert_eq!(parse_sub_cargo_jobs(Some(" 6 ")), "6");
        assert_eq!(parse_sub_cargo_jobs(Some("0")), "4");
        assert_eq!(parse_sub_cargo_jobs(Some("-3")), "4");
        assert_eq!(parse_sub_cargo_jobs(Some("abc")), "4");
        assert_eq!(parse_sub_cargo_jobs(Some("")), "4");
        assert_eq!(parse_sub_cargo_jobs(None), "4");
    }

    #[test]
    fn parses_valid_and_invalid_metadata() {
        let meta = parse_metadata(
            "features=[http-sync, http-json] deps=[serde:derive] mode=[compile_fail] expect=\"not found\"",
        )
        .unwrap();
        assert_eq!(meta.features, vec!["http-sync", "http-json"]);
        assert_eq!(meta.deps, vec!["serde:derive"]);
        assert_eq!(meta.mode, ExampleMode::CompileFail);
        assert_eq!(meta.expect.as_deref(), Some("not found"));

        let default_meta = parse_metadata("features=[]").unwrap();
        assert!(default_meta.features.is_empty());
        assert_eq!(default_meta.mode, ExampleMode::Check);

        assert!(parse_metadata("mode=[invalid]").is_err());
        assert!(parse_metadata("unknown=[x]").is_err());
        assert!(parse_metadata("features=[unclosed").is_err());
    }

    #[test]
    fn extracts_examples_and_reports_missing_metadata_line_numbers() {
        let doc = r#"# 示例文档

```bash
echo "ignored non-rust"
```

<!-- axutils-example: features=[base64] mode=[check] -->

```rust,no_run
fn main() {}
```

```rust
fn missing() {}
```
"#;
        let (examples, issues) = extract_examples(Path::new("demo.md"), doc);
        assert_eq!(examples.len(), 1);
        assert_eq!(examples[0].meta.features, vec!["base64"]);
        assert_eq!(examples[0].start_line, 9);
        assert_eq!(issues.len(), 1);
        assert!(issues[0].contains("demo.md:13"), "issue={}", issues[0]);
    }

    #[test]
    fn generates_isolated_workspace_and_runs_check_and_compile_fail() {
        let fixture = TempDirGuard::create("axutils-xtask-docs-fixture").unwrap();
        let fake_crate = fixture.path.join("fake_axutils");
        let examples_dir = fixture.path.join("examples");
        fs::create_dir_all(fake_crate.join("src")).unwrap();
        fs::create_dir_all(&examples_dir).unwrap();

        fs::write(
            fake_crate.join("Cargo.toml"),
            "[package]\nname = \"axutils\"\nversion = \"4.0.0\"\nedition = \"2024\"\n\n[features]\ndefault = []\nalpha = []\n",
        )
        .unwrap();
        fs::write(
            fake_crate.join("src/lib.rs"),
            "#[cfg(feature = \"alpha\")]\npub fn alpha_only() -> u32 { 42 }\npub fn base() -> u32 { 1 }\n",
        )
        .unwrap();

        fs::write(
            examples_dir.join("sample.md"),
            r#"
<!-- axutils-example: features=[alpha] mode=[check] -->
```rust
fn main() {
    let _ = axutils::alpha_only();
}
```

<!-- axutils-example: features=[] mode=[compile_fail] expect="alpha_only" -->
```rust
fn main() {
    let _ = axutils::alpha_only();
}
```
"#,
        )
        .unwrap();

        let report = run_against(&examples_dir, &fake_crate, &BTreeMap::new()).unwrap();
        assert_eq!(report.files_scanned, 1);
        assert_eq!(report.checked_examples, 1);
        assert_eq!(report.compile_fail_examples, 1);
    }

    #[test]
    fn generate_workspace_keeps_minimal_features_and_cleans_temp_dir() {
        let temp = TempDirGuard::create("axutils-xtask-gen-test").unwrap();
        let saved_path = temp.path.clone();
        let (examples, issues) = extract_examples(
            Path::new("x.md"),
            "<!-- axutils-example: features=[codec-int] -->\n```rust\npub fn f() {}\n```\n",
        );
        assert!(issues.is_empty());
        let generated =
            generate_workspace(&temp.path, Path::new("/repo"), &examples, &BTreeMap::new())
                .unwrap();
        assert_eq!(generated.check_groups.len(), 1);
        assert_eq!(
            generated
                .check_groups
                .get(&(vec![String::from("codec-int")], vec![]))
                .unwrap(),
            &vec![String::from("axutils_example_000")]
        );
        assert!(generated.compile_fail_members.is_empty());

        let root_manifest = fs::read_to_string(temp.path.join("Cargo.toml")).unwrap();
        assert!(root_manifest.contains("codegen-units = 32"));

        let manifest =
            fs::read_to_string(temp.path.join("axutils_example_000/Cargo.toml")).unwrap();
        assert!(manifest.contains("default-features = false, features = [\"codec-int\"]"));
        drop(temp);
        assert!(!saved_path.exists());
    }

    #[test]
    fn check_groups_prevent_cross_member_feature_unification_and_support_pure_lib() {
        let fixture = TempDirGuard::create("axutils-xtask-unify-test").unwrap();
        let fake_crate = fixture.path.join("fake_axutils");
        let examples_dir = fixture.path.join("examples");
        fs::create_dir_all(fake_crate.join("src")).unwrap();
        fs::create_dir_all(&examples_dir).unwrap();

        fs::write(
            fake_crate.join("Cargo.toml"),
            "[package]\nname = \"axutils\"\nversion = \"4.0.0\"\nedition = \"2024\"\n\n[features]\ndefault = []\nalpha = []\n",
        )
        .unwrap();
        fs::write(
            fake_crate.join("src/lib.rs"),
            "#[cfg(feature = \"alpha\")]\npub fn alpha_only() -> u32 { 42 }\n",
        )
        .unwrap();

        // 正向纯 lib 示例开启 alpha；同文档第二个 check 示例未开 alpha 却调用 alpha_only，必须失败而非被并集污染放过。
        fs::write(
            examples_dir.join("unify.md"),
            r#"
<!-- axutils-example: features=[alpha] mode=[check] -->
```rust
pub fn ok_lib() -> u32 {
    axutils::alpha_only()
}
```

<!-- axutils-example: features=[] mode=[check] -->
```rust
pub fn bad_lib() -> u32 {
    axutils::alpha_only()
}
```
"#,
        )
        .unwrap();

        let err = run_against(&examples_dir, &fake_crate, &BTreeMap::new()).unwrap_err();
        let rendered = err.to_string();
        assert!(rendered.contains("features=[]"), "err={rendered}");
        assert!(rendered.contains("alpha_only"), "err={rendered}");
    }

    #[test]
    fn merges_multiple_extra_features_into_inline_table_dependencies() {
        let meta = parse_metadata(
            "features=[] deps=[tokio:rt, tokio:macros, serde:derive, tracing:attributes, plain]",
        )
        .unwrap();
        let workspace_deps = BTreeMap::from([
            (
                String::from("tokio"),
                String::from("{ version = \"1.54.1\", default-features = false }"),
            ),
            (
                String::from("serde"),
                String::from("{ version = \"1.0.229\" }"),
            ),
            (
                String::from("tracing"),
                String::from(
                    "{ version = \"0.1.44\", default-features = false, features = [\"std\"] }",
                ),
            ),
            (String::from("plain"), String::from("\"1.2.3\"")),
        ]);

        let manifest =
            render_example_manifest("ex_0", Path::new("/repo"), &meta, &workspace_deps).unwrap();
        assert!(
            manifest.contains(
                "tokio = { version = \"1.54.1\", default-features = false, features = [\"macros\", \"rt\"] }"
            ),
            "manifest=\n{manifest}"
        );
        assert!(
            manifest.contains("serde = { version = \"1.0.229\", features = [\"derive\"] }"),
            "manifest=\n{manifest}"
        );
        assert!(
            manifest.contains(
                "tracing = { version = \"0.1.44\", default-features = false, features = [\"attributes\", \"std\"] }"
            ),
            "manifest=\n{manifest}"
        );
        assert!(
            manifest.contains("plain = \"1.2.3\""),
            "manifest=\n{manifest}"
        );
    }
}
