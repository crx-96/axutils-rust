//! 词法路径判断、进程路径查询与归一化拼接函数。
//!
//! 所有路径归一化函数仅执行纯词法处理，不访问文件系统，也不解析符号链接或挂载点。

use std::{
    env, io,
    path::{Component, Path, PathBuf},
};

/// 判断路径在当前平台语法下是否为绝对路径。
///
/// 仅依据路径语法判断，不访问文件系统，也不检查路径是否存在。
///
/// # 示例
///
/// ```
/// use axutils_core::path;
///
/// let current_dir = path::current_dir().expect("当前工作目录应可获取");
/// assert!(path::is_absolute(current_dir));
/// assert!(!path::is_absolute("./var/log"));
/// ```
pub fn is_absolute<P>(path: P) -> bool
where
    P: AsRef<Path>,
{
    path.as_ref().is_absolute()
}

/// 获取当前进程的工作目录。
///
/// 直接委托操作系统接口；当工作目录不存在、无权访问或系统调用失败时返回 [`io::Error`]。
pub fn current_dir() -> io::Result<PathBuf> {
    env::current_dir()
}

/// 获取当前进程可执行文件的路径。
///
/// 直接委托操作系统接口，不主动解析符号链接，也不保证返回后目标文件仍保持不变。
pub fn executable_path() -> io::Result<PathBuf> {
    env::current_exe()
}

/// 在词法层面折叠单个路径中的 `.` 与 `..`，不访问文件系统。
///
/// 有根路径不会越出根目录；无根相对路径开头超出当前层级的 `..` 会被保留；
/// 空路径或全部折叠后为空的相对路径返回 `PathBuf::from(".")`。
pub fn normalize<P>(path: P) -> PathBuf
where
    P: AsRef<Path>,
{
    let path = path.as_ref();
    let has_root = path.has_root();
    let mut normalized = PathBuf::with_capacity(path.as_os_str().len());
    let mut normal_depth = 0usize;

    push_normalized_components(
        &mut normalized,
        &mut normal_depth,
        has_root,
        path.components(),
    );

    // 有根路径至少保留根或前缀组件且不会被 pop，因此结果为空时必为无根空路径。
    if normalized.as_os_str().is_empty() {
        normalized.push(".");
    }

    normalized
}

/// 按顺序拼接多个路径片段，并在词法层面折叠 `.` 与 `..`。
///
/// - 后续片段若是绝对路径（或 Windows 根相对/带盘符路径），遵循 [`PathBuf::push`] 规则覆盖前段；
/// - 有根路径根目录之外的 `..` 会被忽略；无根相对路径开头超出的 `..` 会被保留；
/// - 输入为空迭代器时返回当前目录词法表示 `PathBuf::from(".")`。
///
/// # 示例
///
/// ```
/// use std::path::PathBuf;
/// use axutils_core::path;
///
/// let joined = path::join(["project", "src", "..", "./README.md"]);
/// assert_eq!(joined, PathBuf::from("project").join("README.md"));
/// ```
pub fn join<I, P>(paths: I) -> PathBuf
where
    I: IntoIterator<Item = P>,
    P: AsRef<Path>,
{
    #[cfg(not(windows))]
    {
        // 非 Windows 平台绝对路径必以根开头，可在单遍迭代中边拼接边折叠，避免二次分配。
        let mut normalized = PathBuf::new();
        let mut normal_depth = 0usize;
        let mut has_root = false;

        for segment in paths {
            let segment = segment.as_ref();
            if segment.is_absolute() {
                normalized.clear();
                normal_depth = 0;
                has_root = true;
            }
            push_normalized_components(
                &mut normalized,
                &mut normal_depth,
                has_root,
                segment.components(),
            );
        }

        if normalized.as_os_str().is_empty() {
            normalized.push(".");
        }
        normalized
    }

    #[cfg(windows)]
    {
        // Windows 保留 PathBuf::push 对盘符前缀与根相对路径（如 `\foo`）的原生替换规则。
        let mut joined = PathBuf::new();
        for segment in paths {
            joined.push(segment);
        }
        normalize(&joined)
    }
}

/// 按组件栈状态折叠 `.` 与 `..` 并写入目标缓冲区。
fn push_normalized_components<'a>(
    normalized: &mut PathBuf,
    normal_depth: &mut usize,
    has_root: bool,
    components: impl Iterator<Item = Component<'a>>,
) {
    for component in components {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if *normal_depth > 0 {
                    normalized.pop();
                    *normal_depth -= 1;
                } else if !has_root {
                    normalized.push("..");
                }
            }
            Component::Normal(segment) => {
                normalized.push(segment);
                *normal_depth += 1;
            }
            component => {
                normalized.push(component.as_os_str());
                *normal_depth = 0;
            }
        }
    }
}
