//! `axutils-fs` 统一集成测试入口（按领域模块化拆分至 `tests/it/*.rs`）。

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

use axutils_fs::FsError;

mod it {
    #[cfg(feature = "async")]
    pub(crate) mod async_ops;
    pub(crate) mod safe_ops;
    pub(crate) mod sync_ops;
    #[cfg(feature = "temp")]
    pub(crate) mod temp;
    pub(crate) mod transfer;
}

static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

/// 测试专用独立临时目录（不依赖 `temp` feature，确保 `--no-default-features` 可全量运行）。
pub(crate) struct TestDir {
    path: Option<PathBuf>,
}

impl TestDir {
    pub(crate) fn new() -> Self {
        let base = option_env!("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let _ = fs::create_dir_all(&base);
        for _ in 0..100 {
            let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = base.join(format!("axutils-fs-it-{}-{counter}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Self { path: Some(path) },
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("failed to create test temp dir: {error}"),
            }
        }
        panic!("failed to acquire exclusive test temp dir");
    }

    pub(crate) fn path(&self) -> &Path {
        self.path.as_deref().expect("test dir active")
    }

    pub(crate) fn cleanup(mut self) {
        let path = self.path.take().expect("test dir active");
        match fs::remove_dir_all(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => panic!("cleanup failed for {}: {error}", path.display()),
        }
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_dir_all(path);
        }
    }
}

pub(crate) fn assert_io_kind(error: FsError, operation: &str, kind: io::ErrorKind) {
    assert!(matches!(
        error,
        FsError::Io {
            operation: actual,
            kind: actual_kind,
            ..
        } if actual == operation && actual_kind == kind
    ));
}

pub(crate) fn max_valid_bytes() -> usize {
    usize::try_from(u64::MAX - 1).map_or(usize::MAX - 1, |value| value.min(usize::MAX - 1))
}

pub(crate) fn create_file_symlink(target: &Path, link: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_file(target, link)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (target, link);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "symlinks unsupported",
        ))
    }
}

pub(crate) fn create_dir_symlink(target: &Path, link: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_dir(target, link)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (target, link);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "symlinks unsupported",
        ))
    }
}

pub(crate) fn symlink_permission_unavailable(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::PermissionDenied
        || error.kind() == io::ErrorKind::Unsupported
        || (cfg!(windows) && error.raw_os_error() == Some(1314))
}
