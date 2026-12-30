//! 基于单次 `cargo metadata --format-version 1 --offline` 的工作区依赖拓扑门禁。

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fmt,
    process::Command,
};

use serde::Deserialize;

/// 4.0 工作区允许的包角色与分层编号（仅允许严格高层依赖低层）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PackageRole {
    /// 可发布业务或门面子包，附带层级编号（L0 = 0 ..= L4 = 4）。
    Published(u8),
    /// 跨子包测试替身内部包，仅允许出现在 `dev-dependencies` 中且 `publish = false`。
    Testkit,
    /// 工作区自动化内部包，禁止被任何其他包依赖且 `publish = false`。
    Xtask,
}

/// 单个已知工作区包的静态架构规格。
struct PackageSpec {
    /// Cargo 包名。
    name: &'static str,
    /// 分层角色。
    role: PackageRole,
    /// 允许出现在 normal/build 依赖中的工作区内部包白名单。
    allowed_internal_deps: &'static [&'static str],
    /// 是否要求 `default` feature 必须为空数组 `[]`。
    require_empty_default: bool,
    /// 是否要求默认（非 optional）normal 依赖不得包含外部第三方 crate。
    require_zero_default_external_deps: bool,
    /// 若设置，限定该包全部 normal 依赖（含 optional）只能来自指定集合。
    allowed_all_external_deps: Option<&'static [&'static str]>,
}

/// 4.0 工作区全部 20 个成员包的架构基线表。
const WORKSPACE_SPECS: &[PackageSpec] = &[
    PackageSpec {
        name: "axutils-core",
        role: PackageRole::Published(0),
        allowed_internal_deps: &[],
        require_empty_default: true,
        require_zero_default_external_deps: true,
        allowed_all_external_deps: Some(&["tracing", "zeroize"]),
    },
    PackageSpec {
        name: "axutils-codec",
        role: PackageRole::Published(1),
        allowed_internal_deps: &["axutils-core"],
        require_empty_default: true,
        require_zero_default_external_deps: true,
        allowed_all_external_deps: None,
    },
    PackageSpec {
        name: "axutils-text",
        role: PackageRole::Published(1),
        allowed_internal_deps: &["axutils-core", "axutils-codec"],
        require_empty_default: true,
        require_zero_default_external_deps: true,
        allowed_all_external_deps: None,
    },
    PackageSpec {
        name: "axutils-time",
        role: PackageRole::Published(1),
        allowed_internal_deps: &["axutils-core"],
        require_empty_default: true,
        require_zero_default_external_deps: true,
        allowed_all_external_deps: None,
    },
    PackageSpec {
        name: "axutils-crypto",
        role: PackageRole::Published(1),
        allowed_internal_deps: &["axutils-core", "axutils-codec"],
        require_empty_default: true,
        require_zero_default_external_deps: true,
        allowed_all_external_deps: None,
    },
    PackageSpec {
        name: "axutils-jwt",
        role: PackageRole::Published(2),
        allowed_internal_deps: &["axutils-core", "axutils-codec"],
        require_empty_default: true,
        require_zero_default_external_deps: false,
        allowed_all_external_deps: None,
    },
    PackageSpec {
        name: "axutils-fs",
        role: PackageRole::Published(2),
        allowed_internal_deps: &["axutils-core"],
        require_empty_default: true,
        require_zero_default_external_deps: true,
        allowed_all_external_deps: None,
    },
    PackageSpec {
        name: "axutils-config",
        role: PackageRole::Published(2),
        allowed_internal_deps: &["axutils-core", "axutils-fs"],
        require_empty_default: true,
        require_zero_default_external_deps: false,
        allowed_all_external_deps: None,
    },
    PackageSpec {
        name: "axutils-log",
        role: PackageRole::Published(2),
        allowed_internal_deps: &["axutils-core"],
        require_empty_default: true,
        require_zero_default_external_deps: false,
        allowed_all_external_deps: None,
    },
    PackageSpec {
        name: "axutils-rt",
        role: PackageRole::Published(2),
        allowed_internal_deps: &["axutils-core"],
        require_empty_default: true,
        require_zero_default_external_deps: false,
        allowed_all_external_deps: None,
    },
    PackageSpec {
        name: "axutils-scheduler",
        role: PackageRole::Published(3),
        allowed_internal_deps: &["axutils-core", "axutils-rt"],
        require_empty_default: true,
        require_zero_default_external_deps: false,
        allowed_all_external_deps: None,
    },
    PackageSpec {
        name: "axutils-http",
        role: PackageRole::Published(3),
        allowed_internal_deps: &["axutils-core"],
        require_empty_default: true,
        require_zero_default_external_deps: true,
        allowed_all_external_deps: None,
    },
    PackageSpec {
        name: "axutils-redis",
        role: PackageRole::Published(3),
        allowed_internal_deps: &["axutils-core", "axutils-rt"],
        require_empty_default: true,
        require_zero_default_external_deps: false,
        allowed_all_external_deps: None,
    },
    PackageSpec {
        name: "axutils-sql",
        role: PackageRole::Published(3),
        allowed_internal_deps: &["axutils-core"],
        require_empty_default: true,
        require_zero_default_external_deps: false,
        allowed_all_external_deps: None,
    },
    PackageSpec {
        name: "axutils-email",
        role: PackageRole::Published(3),
        allowed_internal_deps: &["axutils-core"],
        require_empty_default: true,
        require_zero_default_external_deps: false,
        allowed_all_external_deps: None,
    },
    PackageSpec {
        name: "axutils-axum",
        role: PackageRole::Published(3),
        allowed_internal_deps: &["axutils-core", "axutils-rt"],
        require_empty_default: true,
        require_zero_default_external_deps: false,
        allowed_all_external_deps: None,
    },
    PackageSpec {
        name: "axutils-image",
        role: PackageRole::Published(3),
        allowed_internal_deps: &["axutils-core", "axutils-rt"],
        require_empty_default: true,
        require_zero_default_external_deps: true,
        allowed_all_external_deps: None,
    },
    PackageSpec {
        name: "axutils",
        role: PackageRole::Published(4),
        allowed_internal_deps: &[
            "axutils-core",
            "axutils-codec",
            "axutils-text",
            "axutils-time",
            "axutils-crypto",
            "axutils-jwt",
            "axutils-fs",
            "axutils-config",
            "axutils-log",
            "axutils-rt",
            "axutils-scheduler",
            "axutils-http",
            "axutils-redis",
            "axutils-sql",
            "axutils-email",
            "axutils-axum",
            "axutils-image",
        ],
        require_empty_default: true,
        require_zero_default_external_deps: true,
        allowed_all_external_deps: None,
    },
    PackageSpec {
        name: "axutils-testkit",
        role: PackageRole::Testkit,
        allowed_internal_deps: &[
            "axutils-core",
            "axutils-codec",
            "axutils-text",
            "axutils-time",
            "axutils-crypto",
            "axutils-jwt",
            "axutils-fs",
            "axutils-config",
            "axutils-log",
            "axutils-rt",
            "axutils-scheduler",
            "axutils-http",
            "axutils-redis",
            "axutils-sql",
            "axutils-email",
            "axutils-axum",
            "axutils-image",
        ],
        require_empty_default: false,
        require_zero_default_external_deps: false,
        allowed_all_external_deps: None,
    },
    PackageSpec {
        name: "xtask",
        role: PackageRole::Xtask,
        allowed_internal_deps: &[],
        require_empty_default: false,
        require_zero_default_external_deps: false,
        allowed_all_external_deps: None,
    },
];

/// `spec.md` 1.2 节已明确移除的 6 个内部同质或冗余旧依赖。
const FORBIDDEN_RETIRED_DEPS: &[&str] = &[
    "chrono-tz",
    "ryu",
    "regex",
    "r2d2",
    "futures-timer",
    "async-tempfile",
];

/// `check-deps` 校验通过后的汇总统计。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CheckReport {
    /// 本次纳入检查的工作区成员数量。
    pub(crate) checked_packages: usize,
    /// 本次执行的规则检查总数。
    pub(crate) checks_executed: usize,
}

/// `cargo metadata --format-version 1` 的最小反序列化模型。
#[derive(Debug, Deserialize)]
struct CargoMetadata {
    /// 工作区及传递依赖的包列表。
    packages: Vec<MetadataPackage>,
    /// 工作区成员的包 ID 列表。
    workspace_members: Vec<String>,
}

/// 单个包在 `cargo metadata` 中的关键字段。
#[derive(Debug, Deserialize)]
struct MetadataPackage {
    /// Cargo 唯一包标识。
    id: String,
    /// 包名。
    name: String,
    /// 版本号字符串（用于区分 3.x 过渡期根包与 4.0.0 正式包）。
    version: String,
    /// 声明的依赖列表。
    dependencies: Vec<MetadataDependency>,
    /// 声明的 feature 映射表。
    features: BTreeMap<String, Vec<String>>,
    /// 允许发布的仓库白名单；`Some([])` 表示 `publish = false`。
    publish: Option<Vec<String>>,
}

/// 单条依赖声明的关键字段。
#[derive(Debug, Deserialize)]
struct MetadataDependency {
    /// 依赖包的真实名称。
    name: String,
    /// 若 Cargo.toml 使用 `alias = { package = "real" }` 重命名，此处为别名。
    #[serde(default)]
    rename: Option<String>,
    /// 依赖类型：`None` 表示 normal，`"dev"` 表示 dev，`"build"` 表示 build。
    kind: Option<String>,
    /// 是否为可选依赖。
    optional: bool,
    /// 该依赖显式启用的 feature 列表。
    #[serde(default)]
    features: Vec<String>,
    /// 该依赖是否启用了默认 features（`default-features = true`）。
    #[serde(default)]
    uses_default_features: bool,
}

/// 规则检查失败汇总错误。
#[derive(Debug)]
pub(crate) struct CheckDepsError {
    /// 收集到的全部违规条目。
    violations: Vec<String>,
}

impl fmt::Display for CheckDepsError {
    /// 逐条缩进输出全部违规详情，便于一次修复所有问题。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, item) in self.violations.iter().enumerate() {
            if index > 0 {
                writeln!(formatter)?;
            }
            write!(formatter, "  [{}] {item}", index + 1)?;
        }
        Ok(())
    }
}

/// 运行单次 `cargo metadata --format-version 1 --offline` 并执行全部依赖架构校验。
pub(crate) fn run(verbose: bool) -> Result<CheckReport, CheckDepsError> {
    let cargo = env::var("CARGO").unwrap_or_else(|_| String::from("cargo"));
    let output = Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--offline"])
        .output()
        .map_err(|error| CheckDepsError {
            violations: vec![format!("无法执行 cargo metadata: {error}")],
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(CheckDepsError {
            violations: vec![format!(
                "cargo metadata 执行失败（退出码 {:?}）：{}",
                output.status.code(),
                stderr.trim()
            )],
        });
    }

    let metadata: CargoMetadata =
        serde_json::from_slice(&output.stdout).map_err(|error| CheckDepsError {
            violations: vec![format!("解析 cargo metadata JSON 失败: {error}")],
        })?;

    validate_metadata(&metadata, verbose)
}

/// 按架构基线表核验工作区成员的 DAG 分层、白名单、零依赖与隔离约束。
fn validate_metadata(
    metadata: &CargoMetadata,
    verbose: bool,
) -> Result<CheckReport, CheckDepsError> {
    let member_ids: BTreeSet<&str> = metadata
        .workspace_members
        .iter()
        .map(String::as_str)
        .collect();
    let workspace_packages: Vec<&MetadataPackage> = metadata
        .packages
        .iter()
        .filter(|pkg| member_ids.contains(pkg.id.as_str()))
        .collect();
    let workspace_names: BTreeSet<&str> = workspace_packages
        .iter()
        .map(|pkg| pkg.name.as_str())
        .collect();

    let spec_map: BTreeMap<&str, &PackageSpec> = WORKSPACE_SPECS
        .iter()
        .map(|spec| (spec.name, spec))
        .collect();

    let mut violations = Vec::new();
    let mut checks_executed = 0usize;

    for pkg in &workspace_packages {
        let Some(spec) = spec_map.get(pkg.name.as_str()).copied() else {
            violations.push(format!(
                "工作区包含未在架构规格表中登记的未知成员包 `{}`",
                pkg.name
            ));
            continue;
        };

        // 阶段 1~4 期间根包 `axutils` 仍为 3.x 过渡形态，待阶段 5 升至 4.0.0 后启用全部门面校验。
        let is_legacy_root_transition = pkg.name == "axutils" && !pkg.version.starts_with("4.");

        if verbose {
            println!(
                "检查成员包 `{}` (v{}, role={:?}{})",
                pkg.name,
                pkg.version,
                spec.role,
                if is_legacy_root_transition {
                    ", 3.x 过渡期"
                } else {
                    ""
                }
            );
        }

        // 规则 1：内部工具包与测试替身必须设置 `publish = false`。
        checks_executed += 1;
        if matches!(spec.role, PackageRole::Testkit | PackageRole::Xtask) {
            let publish_disabled = matches!(pkg.publish.as_deref(), Some([]));
            if !publish_disabled {
                violations.push(format!("内部包 `{}` 必须声明 `publish = false`", pkg.name));
            }
        }

        // 规则 2：默认 feature 必须为空（除 `axutils-log` 外）。
        if spec.require_empty_default {
            checks_executed += 1;
            let default_items = pkg
                .features
                .get("default")
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            if !default_items.is_empty() {
                violations.push(format!(
                    "包 `{}` 的 `default` feature 必须为空，当前为 {:?}",
                    pkg.name, default_items
                ));
            }
        }

        // 逐条检查依赖声明。
        for dep in &pkg.dependencies {
            let is_dev = dep.kind.as_deref() == Some("dev");
            let is_internal = workspace_names.contains(dep.name.as_str())
                || spec_map.contains_key(dep.name.as_str());

            // 规则 3：`xtask` 不得被任何其他工作区包以任何方式依赖。
            checks_executed += 1;
            if dep.name == "xtask" {
                violations.push(format!("包 `{}` 禁止依赖内部工具包 `xtask`", pkg.name));
                continue;
            }

            // 规则 4：`axutils-testkit` 仅允许作为 `dev-dependencies` 引入。
            if dep.name == "axutils-testkit" && !is_dev {
                violations.push(format!(
                    "包 `{}` 禁止将 `axutils-testkit` 声明为非 dev 依赖",
                    pkg.name
                ));
                continue;
            }

            // dev-dependencies 不参与生产 DAG 与外部默认依赖约束。
            if is_dev {
                continue;
            }

            if is_internal {
                // 规则 5：四层单向分层（禁止低层反向依赖高层；同层仅允许在架构白名单内无环依赖）。
                checks_executed += 1;
                if let (PackageRole::Published(pkg_layer), Some(dep_spec)) =
                    (spec.role, spec_map.get(dep.name.as_str()))
                {
                    match dep_spec.role {
                        PackageRole::Published(dep_layer) if dep_layer <= pkg_layer => {}
                        PackageRole::Published(dep_layer) => {
                            violations.push(format!(
                                "包 `{}` (L{pkg_layer}) 违反单向 DAG 分层：禁止反向依赖高层包 `{}` (L{dep_layer})",
                                pkg.name, dep.name
                            ));
                        }
                        other => {
                            violations.push(format!(
                                "发布包 `{}` 禁止在生产依赖中引用内部包 `{}` ({other:?})",
                                pkg.name, dep.name
                            ));
                        }
                    }
                }

                // 规则 6：内部依赖必须在架构表白名单内（拦截未批准的同层或跨层依赖）。
                checks_executed += 1;
                if !spec.allowed_internal_deps.contains(&dep.name.as_str()) {
                    violations.push(format!(
                        "包 `{}` 引入了未获架构批准的内部依赖 `{}`",
                        pkg.name, dep.name
                    ));
                }
            } else {
                // 规则 7：默认零外部依赖契约（非 optional normal 依赖不得出现外部 crate）。
                if spec.require_zero_default_external_deps && !dep.optional {
                    checks_executed += 1;
                    violations.push(format!(
                        "包 `{}` 违反默认零外部依赖契约：出现非可选外部依赖 `{}`",
                        pkg.name, dep.name
                    ));
                }

                // 规则 8：严格外部依赖白名单（例如 L0 `axutils-core` 仅允许 optional `tracing`/`zeroize`）。
                if let Some(allowed) = spec.allowed_all_external_deps {
                    checks_executed += 1;
                    if !allowed.contains(&dep.name.as_str()) {
                        violations.push(format!(
                            "包 `{}` 禁止引入白名单之外的外部依赖 `{}`（允许列表：{:?}）",
                            pkg.name, dep.name, allowed
                        ));
                    }
                }

                // 规则 9：禁用已淘汰的 6 个内部同质/冗余依赖（3.x 过渡期根包除外）。
                if !is_legacy_root_transition && matches!(spec.role, PackageRole::Published(_)) {
                    checks_executed += 1;
                    if FORBIDDEN_RETIRED_DEPS.contains(&dep.name.as_str()) {
                        violations.push(format!(
                            "包 `{}` 禁止引入已淘汰的旧依赖 `{}`",
                            pkg.name, dep.name
                        ));
                    }
                }

                // 规则 10：特定子包隔离约束（随对应子包入列自动生效）。
                if pkg.name == "axutils-scheduler" && dep.name == "croner" {
                    checks_executed += 1;
                    if dep.uses_default_features {
                        violations.push(String::from(
                            "包 `axutils-scheduler` 的 `croner` 依赖必须关闭默认 features（禁止隐式启用 `chrono`）",
                        ));
                    }
                    if dep.features.iter().any(|feat| feat == "chrono") {
                        violations.push(String::from(
                            "包 `axutils-scheduler` 的 `croner` 依赖禁止启用 `chrono` feature",
                        ));
                    }
                }
            }
        }

        // 规则 11：特定子包 feature 路由互斥与转发禁令。
        if pkg.name == "axutils-scheduler" {
            checks_executed += 1;
            for (feature_name, items) in &pkg.features {
                if items
                    .iter()
                    .any(|item| item == "croner/chrono" || item == "croner?/chrono")
                {
                    violations.push(format!(
                        "包 `axutils-scheduler` 的 feature `{feature_name}` 禁止转发 `croner/chrono` 或 `croner?/chrono`"
                    ));
                }
            }
        }
        if pkg.name == "axutils-http" {
            checks_executed += 1;
            if let Some(async_items) = pkg.features.get("async")
                && async_items
                    .iter()
                    .any(|item| item.contains("ureq") || item == "sync")
            {
                violations.push(String::from(
                    "包 `axutils-http` 的 `async` feature 禁止引入 `ureq` 或 `sync`",
                ));
            }
            if let Some(sync_items) = pkg.features.get("sync")
                && sync_items
                    .iter()
                    .any(|item| item.contains("reqwest") || item == "async")
            {
                violations.push(String::from(
                    "包 `axutils-http` 的 `sync` feature 禁止引入 `reqwest` 或 `async`",
                ));
            }
        }
    }

    // 规则 12：对工作区内部 normal/build 依赖图执行环检测，保证整体为严格 DAG。
    checks_executed += 1;
    detect_workspace_cycles(&workspace_packages, &workspace_names, &mut violations);

    // 规则 13：L4 根门面 `axutils 4.x` 完整性与 62 条正交 Feature 依赖隔离闭包校验。
    if let Some(root_pkg) = workspace_packages
        .iter()
        .copied()
        .find(|pkg| pkg.name == "axutils" && pkg.version.starts_with("4."))
    {
        checks_executed += validate_l4_facade_and_feature_isolation(
            root_pkg,
            &workspace_packages,
            verbose,
            &mut violations,
        );
    }

    if violations.is_empty() {
        Ok(CheckReport {
            checked_packages: workspace_packages.len(),
            checks_executed,
        })
    } else {
        Err(CheckDepsError { violations })
    }
}

/// L4 根门面默认零第三方依赖的 5 个必选内部子包。
const FACADE_REQUIRED_CRATES: &[&str] = &[
    "axutils-core",
    "axutils-codec",
    "axutils-text",
    "axutils-time",
    "axutils-fs",
];

/// L4 根门面按需启用的 12 个可选内部子包。
const FACADE_OPTIONAL_CRATES: &[&str] = &[
    "axutils-crypto",
    "axutils-jwt",
    "axutils-config",
    "axutils-log",
    "axutils-rt",
    "axutils-scheduler",
    "axutils-http",
    "axutils-redis",
    "axutils-sql",
    "axutils-email",
    "axutils-axum",
    "axutils-image",
];

/// 单条正交 Feature 依赖隔离断言规格。
struct FeatureIsolationRule {
    /// 根门面 `axutils` 启用的 feature 集合。
    features: &'static [&'static str],
    /// 必须可达的包或 `pkg/feature`（用于防空规则漏检）。
    must_reach: &'static [&'static str],
    /// 严禁可达的包或 `pkg/feature`（如 `ureq`、`tokio/fs`、`croner/chrono`）。
    must_not_reach: &'static [&'static str],
}

/// 62 条覆盖 L4 根门面全量正交 feature 的依赖隔离断言矩阵。
const FACADE_ISOLATION_RULES: &[FeatureIsolationRule] = &[
    // 1. 默认 / --no-default-features 零第三方依赖基线
    FeatureIsolationRule {
        features: &[],
        must_reach: &[
            "axutils-core",
            "axutils-codec",
            "axutils-text",
            "axutils-time",
            "axutils-fs",
        ],
        must_not_reach: &[
            "axutils-crypto",
            "axutils-jwt",
            "axutils-config",
            "axutils-log",
            "axutils-rt",
            "axutils-scheduler",
            "axutils-http",
            "axutils-redis",
            "axutils-sql",
            "axutils-email",
            "axutils-axum",
            "axutils-image",
            "tracing",
            "tokio",
            "serde",
        ],
    },
    // 2. tracing 弱依赖级联：绝不反向拉起 12 个可选业务子包
    FeatureIsolationRule {
        features: &["tracing"],
        must_reach: &["axutils-core/tracing", "tracing"],
        must_not_reach: &[
            "axutils-crypto",
            "axutils-jwt",
            "axutils-config",
            "axutils-log",
            "axutils-rt",
            "axutils-scheduler",
            "axutils-http",
            "axutils-redis",
            "axutils-sql",
            "axutils-email",
            "axutils-axum",
            "axutils-image",
        ],
    },
    // 3. base64 弱转发：绝不反向拉起 axutils-crypto / aes / md5
    FeatureIsolationRule {
        features: &["base64"],
        must_reach: &["axutils-codec/base64", "base64"],
        must_not_reach: &[
            "axutils-crypto",
            "aes",
            "aes-gcm",
            "cbc",
            "md-5",
            "getrandom",
        ],
    },
    // 4-7. codec 正交 feature 隔离
    FeatureIsolationRule {
        features: &["codec-int"],
        must_reach: &["itoa"],
        must_not_reach: &["zmij", "ryu", "uuid", "base64", "encoding_rs"],
    },
    FeatureIsolationRule {
        features: &["codec-float"],
        must_reach: &["zmij"],
        must_not_reach: &["ryu", "itoa", "uuid", "base64"],
    },
    FeatureIsolationRule {
        features: &["codec-uuid"],
        must_reach: &["uuid"],
        must_not_reach: &["itoa", "zmij", "rand", "getrandom"],
    },
    FeatureIsolationRule {
        features: &["charset"],
        must_reach: &["encoding_rs"],
        must_not_reach: &["base64", "itoa", "zmij", "uuid", "serde"],
    },
    FeatureIsolationRule {
        features: &["codec-serde"],
        must_reach: &["axutils-codec/serde", "serde"],
        must_not_reach: &["itoa", "zmij", "uuid", "base64", "encoding_rs"],
    },
    // 8-11. text 正交 feature 隔离（零 regex）
    FeatureIsolationRule {
        features: &["phone-validation"],
        must_reach: &["phonenumber"],
        must_not_reach: &["regex", "strfmt", "minijinja", "rand"],
    },
    FeatureIsolationRule {
        features: &["template-strfmt"],
        must_reach: &["strfmt", "axutils-codec/int", "axutils-codec/float"],
        must_not_reach: &["minijinja", "phonenumber", "rand", "regex"],
    },
    FeatureIsolationRule {
        features: &["template-minijinja"],
        must_reach: &["minijinja"],
        must_not_reach: &["strfmt", "phonenumber", "rand", "regex"],
    },
    FeatureIsolationRule {
        features: &["rand"],
        must_reach: &["rand"],
        must_not_reach: &["axutils-crypto", "getrandom", "strfmt", "minijinja"],
    },
    // 12-14. time 三引擎互不污染（零 chrono-tz）
    FeatureIsolationRule {
        features: &["chrono"],
        must_reach: &["chrono"],
        must_not_reach: &["time", "jiff", "chrono-tz"],
    },
    FeatureIsolationRule {
        features: &["time"],
        must_reach: &["time"],
        must_not_reach: &["chrono", "jiff", "chrono-tz"],
    },
    FeatureIsolationRule {
        features: &["jiff"],
        must_reach: &["jiff"],
        must_not_reach: &["chrono", "time", "chrono-tz"],
    },
    // 16-21. crypto 正交能力隔离
    FeatureIsolationRule {
        features: &["md5"],
        must_reach: &["md-5"],
        must_not_reach: &[
            "aes",
            "aes-gcm",
            "cbc",
            "sha2",
            "hmac",
            "subtle",
            "getrandom",
            "base64",
        ],
    },
    FeatureIsolationRule {
        features: &["sha256"],
        must_reach: &["axutils-crypto/sha256", "sha2"],
        must_not_reach: &[
            "aes",
            "aes-gcm",
            "cbc",
            "md-5",
            "hmac",
            "subtle",
            "zeroize",
            "getrandom",
            "base64",
        ],
    },
    FeatureIsolationRule {
        features: &["hmac"],
        must_reach: &["axutils-crypto/hmac", "hmac", "sha2", "zeroize"],
        must_not_reach: &[
            "aes",
            "aes-gcm",
            "cbc",
            "md-5",
            "subtle",
            "getrandom",
            "base64",
        ],
    },
    FeatureIsolationRule {
        features: &["constant-time"],
        must_reach: &["axutils-crypto/constant-time", "subtle"],
        must_not_reach: &[
            "aes",
            "aes-gcm",
            "cbc",
            "md-5",
            "sha2",
            "hmac",
            "getrandom",
            "base64",
        ],
    },
    FeatureIsolationRule {
        features: &["secure-random"],
        must_reach: &["getrandom", "zeroize"],
        must_not_reach: &[
            "aes", "aes-gcm", "cbc", "md-5", "sha2", "hmac", "subtle", "rand",
        ],
    },
    FeatureIsolationRule {
        features: &["aes"],
        must_reach: &["aes", "aes-gcm", "cbc", "zeroize"],
        must_not_reach: &["base64", "md-5", "sha2", "hmac", "subtle", "jsonwebtoken"],
    },
    // 18. jwt 隔离
    FeatureIsolationRule {
        features: &["jwt"],
        must_reach: &["jsonwebtoken", "axutils-codec/base64"],
        must_not_reach: &["axutils-config", "tokio", "aes", "md-5"],
    },
    // 19-20. fs 正交能力（零 tokio/fs、零 async-tempfile）
    FeatureIsolationRule {
        features: &["fs-async"],
        must_reach: &["axutils-fs/async", "tokio"],
        must_not_reach: &["tokio/fs", "tempfile", "async-tempfile", "axutils-rt"],
    },
    FeatureIsolationRule {
        features: &["fs-temp"],
        must_reach: &["axutils-fs/temp", "tempfile"],
        must_not_reach: &["async-tempfile", "tokio", "axutils-rt"],
    },
    // 21-25. config 5 格式与 async 正交隔离
    FeatureIsolationRule {
        features: &["config"],
        must_reach: &["axutils-config", "serde", "serde_json"],
        must_not_reach: &["serde-saphyr", "toml", "rust-ini", "tokio"],
    },
    FeatureIsolationRule {
        features: &["config-yaml"],
        must_reach: &["serde-saphyr"],
        must_not_reach: &["toml", "rust-ini", "tokio"],
    },
    FeatureIsolationRule {
        features: &["config-toml"],
        must_reach: &["toml"],
        must_not_reach: &["serde-saphyr", "rust-ini", "tokio"],
    },
    FeatureIsolationRule {
        features: &["config-ini"],
        must_reach: &["rust-ini"],
        must_not_reach: &["serde-saphyr", "toml", "tokio"],
    },
    FeatureIsolationRule {
        features: &["config-async"],
        must_reach: &["axutils-config/async", "axutils-fs/async"],
        must_not_reach: &["tokio/fs", "serde-saphyr", "toml", "rust-ini"],
    },
    // 26-28. log / rt / task-group 隔离（零 futures-timer）
    FeatureIsolationRule {
        features: &["log"],
        must_reach: &["axutils-log", "tracing-subscriber", "tracing-appender"],
        must_not_reach: &["tokio", "axutils-rt", "axutils-axum"],
    },
    FeatureIsolationRule {
        features: &["rt"],
        must_reach: &["axutils-rt", "tokio/signal"],
        must_not_reach: &["tokio-util", "futures-timer", "axutils-scheduler"],
    },
    FeatureIsolationRule {
        features: &["task-group"],
        must_reach: &["axutils-rt/task-group", "tokio-util"],
        must_not_reach: &["futures-timer", "axutils-scheduler"],
    },
    // 29. scheduler 彻底隔离 chrono / chrono-tz / futures-timer
    FeatureIsolationRule {
        features: &["scheduler"],
        must_reach: &["axutils-scheduler", "croner", "jiff"],
        must_not_reach: &["chrono", "chrono-tz", "croner/chrono", "futures-timer"],
    },
    // 30-32. http sync/async/json 严格正交（async 零 ureq，sync 零 reqwest/tokio）
    FeatureIsolationRule {
        features: &["http-sync"],
        must_reach: &["axutils-http/sync", "ureq"],
        must_not_reach: &[
            "reqwest",
            "tokio",
            "serde",
            "serde_json",
            "axutils-http/async",
        ],
    },
    FeatureIsolationRule {
        features: &["http-async"],
        must_reach: &["axutils-http/async", "reqwest", "tokio"],
        must_not_reach: &["ureq", "serde", "serde_json", "axutils-http/sync"],
    },
    FeatureIsolationRule {
        features: &["http-json"],
        must_reach: &[
            "axutils-http/json",
            "serde",
            "serde_json",
            "serde_urlencoded",
        ],
        must_not_reach: &["ureq", "reqwest", "tokio"],
    },
    // 33-34. email sync/async 正交隔离
    FeatureIsolationRule {
        features: &["email-sync"],
        must_reach: &["axutils-email/sync", "lettre/pool"],
        must_not_reach: &["tokio", "lettre/tokio1-rustls", "axutils-email/async"],
    },
    FeatureIsolationRule {
        features: &["email-async"],
        must_reach: &["axutils-email/async", "tokio", "lettre/tokio1-rustls"],
        must_not_reach: &["lettre/pool", "axutils-email/sync"],
    },
    // 35-39. redis sync/async/cluster/invalidation 正交隔离（零 r2d2）
    FeatureIsolationRule {
        features: &["redis-sync"],
        must_reach: &["axutils-redis/sync", "redis", "getrandom"],
        must_not_reach: &["r2d2", "redis/r2d2", "tokio", "axutils-rt", "redis/cluster"],
    },
    FeatureIsolationRule {
        features: &["redis-async"],
        must_reach: &["axutils-redis/async", "redis", "tokio", "redis/tokio-comp"],
        must_not_reach: &["r2d2", "redis/r2d2", "axutils-rt", "redis/cluster-async"],
    },
    FeatureIsolationRule {
        features: &["redis-cluster"],
        must_reach: &["axutils-redis/cluster", "redis/cluster"],
        must_not_reach: &["r2d2", "redis/r2d2", "tokio", "redis/cluster-async"],
    },
    FeatureIsolationRule {
        features: &["redis-cluster-async"],
        must_reach: &["axutils-redis/cluster-async", "redis/cluster-async"],
        must_not_reach: &["r2d2", "redis/r2d2", "axutils-rt"],
    },
    FeatureIsolationRule {
        features: &["redis-invalidation"],
        must_reach: &["axutils-redis/invalidation", "axutils-rt", "tokio"],
        must_not_reach: &["r2d2", "redis/r2d2", "axutils-redis/sync"],
    },
    // 40-43. sql 四驱动严格互不串味
    FeatureIsolationRule {
        features: &["sql-postgres"],
        must_reach: &["sqlx/postgres"],
        must_not_reach: &["sqlx/mysql", "sqlx/sqlite-bundled", "sqlx/any"],
    },
    FeatureIsolationRule {
        features: &["sql-mysql"],
        must_reach: &["sqlx/mysql"],
        must_not_reach: &["sqlx/postgres", "sqlx/sqlite-bundled", "sqlx/any"],
    },
    FeatureIsolationRule {
        features: &["sql-sqlite"],
        must_reach: &["sqlx/sqlite-bundled"],
        must_not_reach: &["sqlx/postgres", "sqlx/mysql", "sqlx/any"],
    },
    FeatureIsolationRule {
        features: &["sql-any"],
        must_reach: &["sqlx/any"],
        must_not_reach: &["sqlx/postgres", "sqlx/mysql", "sqlx/sqlite-bundled"],
    },
    // 44-47. axum 正交中间件隔离（零 futures-timer）
    FeatureIsolationRule {
        features: &["axum"],
        must_reach: &["axutils-axum", "axum", "axutils-rt"],
        must_not_reach: &["tower-http", "tower_governor", "futures-timer"],
    },
    FeatureIsolationRule {
        features: &["axum-tower"],
        must_reach: &["axutils-axum/tower"],
        must_not_reach: &[
            "tower/limit",
            "tower/load-shed",
            "tower-http",
            "tower_governor",
            "futures-timer",
        ],
    },
    FeatureIsolationRule {
        features: &["axum-tower-http"],
        must_reach: &["tower-http", "axum/matched-path"],
        must_not_reach: &["tower_governor", "futures-timer"],
    },
    FeatureIsolationRule {
        features: &["axum-governor"],
        must_reach: &["tower_governor"],
        must_not_reach: &["tower-http", "futures-timer"],
    },
    FeatureIsolationRule {
        features: &["axum-pagination"],
        must_reach: &["axutils-axum/pagination", "serde"],
        must_not_reach: &["tower-http", "tower_governor", "futures-timer"],
    },
    // 54-62. image 正交格式与异步池隔离（默认零外部图片依赖）
    FeatureIsolationRule {
        features: &["image"],
        must_reach: &["axutils-image"],
        must_not_reach: &[
            "image",
            "zune-core",
            "zune-jpeg",
            "tiff",
            "tokio",
            "axutils-rt",
        ],
    },
    FeatureIsolationRule {
        features: &["image-jpeg"],
        must_reach: &["axutils-image/jpeg", "zune-core", "zune-jpeg"],
        must_not_reach: &["image", "tiff", "tokio", "axutils-rt"],
    },
    FeatureIsolationRule {
        features: &["image-png"],
        must_reach: &["axutils-image/png", "image/png"],
        must_not_reach: &["zune-jpeg", "tiff", "tokio", "axutils-rt"],
    },
    FeatureIsolationRule {
        features: &["image-webp"],
        must_reach: &["axutils-image/webp", "image/webp"],
        must_not_reach: &["zune-jpeg", "tiff", "tokio", "axutils-rt"],
    },
    FeatureIsolationRule {
        features: &["image-gif"],
        must_reach: &["axutils-image/gif", "image/gif"],
        must_not_reach: &["zune-jpeg", "tiff", "tokio", "axutils-rt"],
    },
    FeatureIsolationRule {
        features: &["image-bmp"],
        must_reach: &["axutils-image/bmp", "image/bmp"],
        must_not_reach: &["zune-jpeg", "tiff", "tokio", "axutils-rt"],
    },
    FeatureIsolationRule {
        features: &["image-tiff"],
        must_reach: &["axutils-image/tiff", "tiff", "zune-core", "zune-jpeg"],
        must_not_reach: &["image", "tokio", "axutils-rt"],
    },
    FeatureIsolationRule {
        features: &["image-ico"],
        must_reach: &["axutils-image/ico", "image/ico", "image/png", "image/bmp"],
        must_not_reach: &["zune-jpeg", "tiff", "tokio", "axutils-rt"],
    },
    FeatureIsolationRule {
        features: &["image-async"],
        must_reach: &["axutils-image/async", "axutils-rt", "tokio"],
        must_not_reach: &["image", "zune-jpeg", "tiff"],
    },
];

/// 单次 feature 闭包求解结果：已激活的包集合与各包激活的 feature 集合。
#[derive(Default)]
struct ResolvedClosure {
    /// 已激活的所有包名（含工作区子包与直接外部依赖）。
    crates: BTreeSet<String>,
    /// 各包已激活的 feature 名集合。
    features: BTreeMap<String, BTreeSet<String>>,
}

impl ResolvedClosure {
    /// 判断某个目标（`"crate"` 或 `"crate/feature"`）是否处于激活闭包内。
    fn contains_target(&self, target: &str) -> bool {
        if let Some((pkg, feat)) = target.split_once('/') {
            self.crates.contains(pkg)
                && self.features.get(pkg).is_some_and(|set| set.contains(feat))
        } else {
            self.crates.contains(target)
        }
    }
}

/// 校验 L4 根门面 17 子包完整接入、零直接外部依赖、弱依赖级联及 62 条正交 feature 隔离断言。
fn validate_l4_facade_and_feature_isolation(
    root_pkg: &MetadataPackage,
    workspace_packages: &[&MetadataPackage],
    verbose: bool,
    violations: &mut Vec<String>,
) -> usize {
    let mut checks = 0usize;
    let pkg_map: BTreeMap<&str, &MetadataPackage> = workspace_packages
        .iter()
        .map(|pkg| (pkg.name.as_str(), *pkg))
        .collect();

    // 1. 核对根门面无任何外部第三方 normal 依赖，且精确接入全部 5 必选 + 12 可选子包。
    let mut actual_required = BTreeSet::new();
    let mut actual_optional = BTreeSet::new();
    for dep in &root_pkg.dependencies {
        if dep.kind.as_deref() == Some("dev") || dep.kind.as_deref() == Some("build") {
            continue;
        }
        checks += 1;
        if !pkg_map.contains_key(dep.name.as_str()) {
            violations.push(format!(
                "L4 根门面 `axutils` 禁止直接声明外部第三方 normal 依赖 `{}`",
                dep.name
            ));
            continue;
        }
        if dep.optional {
            actual_optional.insert(dep.name.as_str());
        } else {
            actual_required.insert(dep.name.as_str());
        }
    }

    let expected_required: BTreeSet<&str> = FACADE_REQUIRED_CRATES.iter().copied().collect();
    let expected_optional: BTreeSet<&str> = FACADE_OPTIONAL_CRATES.iter().copied().collect();
    checks += 2;
    if actual_required != expected_required {
        violations.push(format!(
            "L4 根门面必选内部子包集合不匹配：期望 {expected_required:?}，实际 {actual_required:?}"
        ));
    }
    if actual_optional != expected_optional {
        violations.push(format!(
            "L4 根门面可选内部子包集合不匹配：期望 {expected_optional:?}，实际 {actual_optional:?}"
        ));
    }

    // 2. 验证 `axutils/tracing` 对可选业务子包仅使用弱依赖 `?/tracing` 语法。
    checks += 1;
    if let Some(tracing_items) = root_pkg.features.get("tracing") {
        for item in tracing_items {
            if item.starts_with("dep:")
                || (item.contains('/')
                    && !item.contains("?/")
                    && !item.starts_with("axutils-core/"))
            {
                violations.push(format!(
                    "L4 根门面 `tracing` feature 包含强依赖激活项 `{item}`，必须使用弱依赖 `?/tracing`"
                ));
            }
        }
    } else {
        violations.push(String::from("L4 根门面缺少 `tracing` feature 定义"));
    }

    // 3. 当工作区包含全部 17 子包时，对 62 条正交 feature 隔离断言执行内存传递闭包核验。
    let all_subcrates_present = FACADE_REQUIRED_CRATES
        .iter()
        .chain(FACADE_OPTIONAL_CRATES.iter())
        .all(|name| pkg_map.contains_key(name));
    if !all_subcrates_present {
        return checks;
    }

    for rule in FACADE_ISOLATION_RULES {
        checks += 1;
        let closure = resolve_feature_closure(&pkg_map, "axutils", rule.features);
        if verbose {
            println!(
                "  核验门面 feature 隔离 {:?}（激活包数={}）",
                rule.features,
                closure.crates.len()
            );
        }

        // 特例断言：`axutils --no-default-features` 闭包内绝不允许出现任何工作区外包。
        if rule.features.is_empty() {
            for crate_name in &closure.crates {
                if !pkg_map.contains_key(crate_name.as_str()) {
                    violations.push(format!(
                        "L4 根门面 `--no-default-features` 违反零第三方依赖契约：可达外部包 `{crate_name}`"
                    ));
                }
            }
        }

        for required in rule.must_reach {
            if !closure.contains_target(required) {
                violations.push(format!(
                    "L4 根门面 feature {:?} 未按预期激活 `{required}`",
                    rule.features
                ));
            }
        }
        for forbidden in rule.must_not_reach {
            if closure.contains_target(forbidden) {
                violations.push(format!(
                    "L4 根门面 feature {:?} 违反隔离红线：意外激活了 `{forbidden}`",
                    rule.features
                ));
            }
        }
    }

    checks
}

/// 在工作区 `cargo metadata` 图上按 Cargo 规则（含 `dep:`、`foo/bar`、`foo?/bar` 弱依赖）求解
/// 给定根包与 feature 集合的激活闭包。
fn resolve_feature_closure(
    pkg_map: &BTreeMap<&str, &MetadataPackage>,
    root_name: &str,
    initial_features: &[&str],
) -> ResolvedClosure {
    let mut result = ResolvedClosure::default();
    let mut weak_pending: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    let mut crate_queue: Vec<String> = Vec::new();
    let mut feat_queue: Vec<(String, String)> = Vec::new();

    activate_crate(root_name, &mut result, &mut crate_queue);
    for &feat in initial_features {
        activate_feature(root_name, feat, &mut result, &mut feat_queue);
    }

    loop {
        let mut progressed = false;

        while let Some(pkg_name) = crate_queue.pop() {
            progressed = true;
            let Some(pkg) = pkg_map.get(pkg_name.as_str()).copied() else {
                continue;
            };
            // 激活所有非 optional 的 normal 依赖。
            for dep in &pkg.dependencies {
                if dep.kind.as_deref().is_some() || dep.optional {
                    continue;
                }
                activate_dependency(
                    dep,
                    &mut result,
                    &mut crate_queue,
                    &mut feat_queue,
                    &mut weak_pending,
                );
            }
            // 若该包处于已被记录的弱依赖待激活列表中，立即释放对应的弱 feature。
            let alias_keys: Vec<(String, String)> = weak_pending
                .keys()
                .filter(|(_, target)| target == &pkg_name)
                .cloned()
                .collect();
            for key in alias_keys {
                if let Some(pending_feats) = weak_pending.remove(&key) {
                    for feat in pending_feats {
                        activate_feature(&pkg_name, &feat, &mut result, &mut feat_queue);
                    }
                }
            }
        }

        while let Some((pkg_name, feat_name)) = feat_queue.pop() {
            progressed = true;
            let Some(pkg) = pkg_map.get(pkg_name.as_str()).copied() else {
                continue;
            };
            let Some(items) = pkg.features.get(&feat_name) else {
                continue;
            };
            for item in items {
                if let Some(dep_key) = item.strip_prefix("dep:") {
                    if let Some(dep) = find_normal_dep(pkg, dep_key) {
                        activate_dependency(
                            dep,
                            &mut result,
                            &mut crate_queue,
                            &mut feat_queue,
                            &mut weak_pending,
                        );
                    }
                } else if let Some((dep_key, sub_feat)) = item.split_once("?/") {
                    if let Some(dep) = find_normal_dep(pkg, dep_key) {
                        if result.crates.contains(&dep.name) {
                            activate_feature(&dep.name, sub_feat, &mut result, &mut feat_queue);
                        } else {
                            weak_pending
                                .entry((pkg_name.clone(), dep.name.clone()))
                                .or_default()
                                .insert(sub_feat.to_owned());
                        }
                    }
                } else if let Some((dep_key, sub_feat)) = item.split_once('/') {
                    if let Some(dep) = find_normal_dep(pkg, dep_key) {
                        activate_dependency(
                            dep,
                            &mut result,
                            &mut crate_queue,
                            &mut feat_queue,
                            &mut weak_pending,
                        );
                        activate_feature(&dep.name, sub_feat, &mut result, &mut feat_queue);
                    }
                } else if pkg.features.contains_key(item) {
                    activate_feature(&pkg_name, item, &mut result, &mut feat_queue);
                } else if let Some(dep) = find_normal_dep(pkg, item) {
                    activate_dependency(
                        dep,
                        &mut result,
                        &mut crate_queue,
                        &mut feat_queue,
                        &mut weak_pending,
                    );
                }
            }
        }

        if !progressed {
            break;
        }
    }

    result
}

/// 按 Cargo 依赖键名（优先匹配 `rename`，否则匹配 `name`）查找 normal 依赖声明。
fn find_normal_dep<'a>(pkg: &'a MetadataPackage, key: &str) -> Option<&'a MetadataDependency> {
    pkg.dependencies.iter().find(|dep| {
        dep.kind.as_deref().is_none() && dep.rename.as_deref().unwrap_or(&dep.name) == key
    })
}

/// 激活指定包名并在首次进入闭包时入队展开。
fn activate_crate(name: &str, result: &mut ResolvedClosure, crate_queue: &mut Vec<String>) {
    if result.crates.insert(name.to_owned()) {
        crate_queue.push(name.to_owned());
    }
}

/// 激活指定包的 feature 并在首次激活时入队展开。
fn activate_feature(
    pkg_name: &str,
    feat_name: &str,
    result: &mut ResolvedClosure,
    feat_queue: &mut Vec<(String, String)>,
) {
    if result
        .features
        .entry(pkg_name.to_owned())
        .or_default()
        .insert(feat_name.to_owned())
    {
        feat_queue.push((pkg_name.to_owned(), feat_name.to_owned()));
    }
}

/// 激活一条依赖边，并同步展开其声明的 `features`、`uses_default_features` 与暂存的弱依赖 feature。
fn activate_dependency(
    dep: &MetadataDependency,
    result: &mut ResolvedClosure,
    crate_queue: &mut Vec<String>,
    feat_queue: &mut Vec<(String, String)>,
    weak_pending: &mut BTreeMap<(String, String), BTreeSet<String>>,
) {
    activate_crate(&dep.name, result, crate_queue);
    if dep.uses_default_features {
        activate_feature(&dep.name, "default", result, feat_queue);
    }
    for feat in &dep.features {
        activate_feature(&dep.name, feat, result, feat_queue);
    }
    // 若先前有 `dep?/feat` 挂起，依赖一经激活立即补发对应 feature。
    let matching: Vec<(String, String)> = weak_pending
        .keys()
        .filter(|(_, target)| target == &dep.name)
        .cloned()
        .collect();
    for key in matching {
        if let Some(feats) = weak_pending.remove(&key) {
            for feat in feats {
                activate_feature(&dep.name, &feat, result, feat_queue);
            }
        }
    }
}

/// 通过三色 DFS 检测工作区内部生产依赖图是否存在环。
fn detect_workspace_cycles(
    workspace_packages: &[&MetadataPackage],
    workspace_names: &BTreeSet<&str>,
    violations: &mut Vec<String>,
) {
    let mut graph: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for pkg in workspace_packages {
        let edges = pkg
            .dependencies
            .iter()
            .filter(|dep| dep.kind.as_deref() != Some("dev"))
            .map(|dep| dep.name.as_str())
            .filter(|name| workspace_names.contains(name))
            .collect();
        graph.insert(pkg.name.as_str(), edges);
    }

    // 0 = 未访问，1 = 正在当前路径上访问，2 = 已确认无环。
    let mut state: BTreeMap<&str, u8> = BTreeMap::new();
    for &node in graph.keys() {
        if state.get(node).copied().unwrap_or(0) != 0 {
            continue;
        }
        let mut stack: Vec<(&str, usize)> = vec![(node, 0)];
        state.insert(node, 1);
        while let Some((current, next_idx)) = stack.last_mut() {
            let neighbors = graph.get(*current).map(Vec::as_slice).unwrap_or(&[]);
            if *next_idx < neighbors.len() {
                let target = neighbors[*next_idx];
                *next_idx += 1;
                match state.get(target).copied().unwrap_or(0) {
                    0 => {
                        state.insert(target, 1);
                        stack.push((target, 0));
                    }
                    1 => {
                        violations.push(format!(
                            "工作区内部生产依赖存在循环引用：`{current}` -> `{target}`"
                        ));
                    }
                    _ => {}
                }
            } else {
                state.insert(*current, 2);
                stack.pop();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{CargoMetadata, MetadataDependency, MetadataPackage, validate_metadata};

    fn make_pkg(
        name: &str,
        version: &str,
        deps: Vec<MetadataDependency>,
        default_features: Vec<&str>,
        publish: Option<Vec<String>>,
    ) -> MetadataPackage {
        let mut features = BTreeMap::new();
        features.insert(
            String::from("default"),
            default_features.into_iter().map(String::from).collect(),
        );
        MetadataPackage {
            id: format!("{name} {version}"),
            name: name.to_owned(),
            version: version.to_owned(),
            dependencies: deps,
            features,
            publish,
        }
    }

    fn normal_dep(name: &str, optional: bool) -> MetadataDependency {
        MetadataDependency {
            name: name.to_owned(),
            rename: None,
            kind: None,
            optional,
            features: Vec::new(),
            uses_default_features: false,
        }
    }

    #[test]
    fn valid_l0_and_xtask_metadata_passes() {
        let core = make_pkg(
            "axutils-core",
            "4.0.0",
            vec![normal_dep("tracing", true), normal_dep("zeroize", true)],
            vec![],
            None,
        );
        let xtask = make_pkg(
            "xtask",
            "0.1.0",
            vec![normal_dep("serde_json", false)],
            vec![],
            Some(vec![]),
        );
        let metadata = CargoMetadata {
            workspace_members: vec![core.id.clone(), xtask.id.clone()],
            packages: vec![core, xtask],
        };

        let report = validate_metadata(&metadata, false).unwrap();
        assert_eq!(report.checked_packages, 2);
        assert!(report.checks_executed > 0);
    }

    #[test]
    fn core_with_tokio_or_non_optional_external_dep_is_rejected() {
        let core = make_pkg(
            "axutils-core",
            "4.0.0",
            vec![normal_dep("tokio", true), normal_dep("tracing", false)],
            vec![],
            None,
        );
        let metadata = CargoMetadata {
            workspace_members: vec![core.id.clone()],
            packages: vec![core],
        };

        let err = validate_metadata(&metadata, false).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("tokio"));
        assert!(text.contains("默认零外部依赖"));
    }

    #[test]
    fn same_layer_and_reverse_dag_dependencies_are_rejected() {
        let codec = make_pkg(
            "axutils-codec",
            "4.0.0",
            vec![normal_dep("axutils-time", false)],
            vec![],
            None,
        );
        let time = make_pkg(
            "axutils-time",
            "4.0.0",
            vec![normal_dep("axutils-jwt", false)],
            vec![],
            None,
        );
        let metadata = CargoMetadata {
            workspace_members: vec![codec.id.clone(), time.id.clone()],
            packages: vec![codec, time],
        };

        let err = validate_metadata(&metadata, false).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("未获架构批准的内部依赖 `axutils-time`"));
        assert!(text.contains("违反单向 DAG 分层"));
        assert!(text.contains("axutils-jwt"));
    }

    #[test]
    fn approved_same_layer_dag_edge_passes() {
        let core = make_pkg("axutils-core", "4.0.0", vec![], vec![], None);
        let codec = make_pkg(
            "axutils-codec",
            "4.0.0",
            vec![normal_dep("axutils-core", false)],
            vec![],
            None,
        );
        let text = make_pkg(
            "axutils-text",
            "4.0.0",
            vec![
                normal_dep("axutils-core", false),
                normal_dep("axutils-codec", true),
            ],
            vec![],
            None,
        );
        let metadata = CargoMetadata {
            workspace_members: vec![core.id.clone(), codec.id.clone(), text.id.clone()],
            packages: vec![core, codec, text],
        };

        let report = validate_metadata(&metadata, false).unwrap();
        assert_eq!(report.checked_packages, 3);
    }

    #[test]
    fn retired_dependency_and_publishable_xtask_are_rejected() {
        let text_pkg = make_pkg(
            "axutils-text",
            "4.0.0",
            vec![normal_dep("regex", true)],
            vec![],
            None,
        );
        let xtask = make_pkg("xtask", "0.1.0", vec![], vec![], None);
        let metadata = CargoMetadata {
            workspace_members: vec![text_pkg.id.clone(), xtask.id.clone()],
            packages: vec![text_pkg, xtask],
        };

        let err = validate_metadata(&metadata, false).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("已淘汰的旧依赖 `regex`"));
        assert!(text.contains("`publish = false`"));
    }

    #[test]
    fn scheduler_croner_chrono_bypass_paths_are_all_rejected() {
        let mut croner_default = normal_dep("croner", false);
        croner_default.uses_default_features = true;
        croner_default.features.push(String::from("chrono"));

        let mut scheduler = make_pkg(
            "axutils-scheduler",
            "4.0.0",
            vec![croner_default],
            vec![],
            None,
        );
        scheduler
            .features
            .insert(String::from("legacy"), vec![String::from("croner/chrono")]);
        scheduler
            .features
            .insert(String::from("weak"), vec![String::from("croner?/chrono")]);

        let metadata = CargoMetadata {
            workspace_members: vec![scheduler.id.clone()],
            packages: vec![scheduler],
        };

        let err = validate_metadata(&metadata, false).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("必须关闭默认 features"));
        assert!(text.contains("禁止启用 `chrono` feature"));
        assert!(text.contains("feature `legacy` 禁止转发"));
        assert!(text.contains("feature `weak` 禁止转发"));
    }

    #[test]
    fn facade_strong_tracing_and_direct_external_dep_are_rejected() {
        let mut root = make_pkg(
            "axutils",
            "4.0.0",
            vec![normal_dep("axutils-core", false), normal_dep("tokio", true)],
            vec![],
            None,
        );
        root.features.insert(
            String::from("tracing"),
            vec![
                String::from("axutils-core/tracing"),
                String::from("axutils-http/tracing"),
            ],
        );

        let metadata = CargoMetadata {
            workspace_members: vec![root.id.clone()],
            packages: vec![root],
        };
        let err = validate_metadata(&metadata, false).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("禁止直接声明外部第三方 normal 依赖 `tokio`"));
        assert!(text.contains("必须使用弱依赖 `?/tracing`"));
        assert!(text.contains("必选内部子包集合不匹配"));
    }
}
