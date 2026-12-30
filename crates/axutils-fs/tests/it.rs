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

mod v410_fs_extensions {
    use axutils_fs::{
        FsError, FsWalkOptions, copy_file_atomic, create_dir_all, read_bytes, read_bytes_range,
        walk_dir, write,
    };

    #[test]
    fn read_bytes_range_copy_atomic_and_walk_dir_sync() {
        let dir = crate::TestDir::new();
        let root = dir.path().to_path_buf();
        create_dir_all(root.join("sub/nested")).unwrap();

        let src = root.join("data.bin");
        write(&src, b"0123456789abcdef").unwrap();

        assert_eq!(read_bytes_range(&src, 4, 6).unwrap(), b"456789");
        assert_eq!(read_bytes_range(&src, 12, 100).unwrap(), b"cdef");
        assert_eq!(read_bytes_range(&src, 999, 10).unwrap(), b"");
        assert_eq!(read_bytes_range(&src, 0, 0).unwrap(), b"");

        let dst = root.join("copied.bin");
        let copied = copy_file_atomic(&src, &dst).unwrap();
        assert_eq!(copied, 16);
        assert_eq!(read_bytes(&dst, 64).unwrap(), b"0123456789abcdef");

        // 覆盖已有目标文件仍保持原子替换。
        let src2 = root.join("data2.bin");
        write(&src2, b"replaced").unwrap();
        assert_eq!(copy_file_atomic(&src2, &dst).unwrap(), 8);
        assert_eq!(read_bytes(&dst, 64).unwrap(), b"replaced");

        // 目标父目录不存在时必须返回 PairIo 且 operation 为 "copy_file_atomic"。
        let missing_parent_dst = root.join("no_such_dir/out.bin");
        assert!(matches!(
            copy_file_atomic(&src, &missing_parent_dst),
            Err(FsError::PairIo {
                operation: "copy_file_atomic",
                kind: std::io::ErrorKind::NotFound,
                ..
            })
        ));

        // 同路径复制被拒绝，且操作名必须为 "copy_file_atomic"。
        assert!(matches!(
            copy_file_atomic(&src, &src),
            Err(FsError::PairIo {
                operation: "copy_file_atomic",
                kind: std::io::ErrorKind::InvalidInput,
                ..
            })
        ));

        // 有界目录树遍历：深度、条目上限与 include_dirs。
        write(root.join("sub/a.txt"), b"a").unwrap();
        write(root.join("sub/nested/b.txt"), b"b").unwrap();

        let all_files = walk_dir(&root, FsWalkOptions::new()).unwrap();
        assert_eq!(all_files.len(), 5);

        let depth1 = walk_dir(&root, FsWalkOptions::new().with_max_depth(1)).unwrap();
        assert_eq!(depth1.len(), 3);

        let with_dirs = walk_dir(&root, FsWalkOptions::new().with_include_dirs(true)).unwrap();
        assert_eq!(with_dirs.len(), 7);

        // 即使 include_dirs = false，海量空子目录也受 max_entries 预算约束防止 OOM。
        let empty_dir_tree = root.join("empty_tree");
        create_dir_all(empty_dir_tree.join("d1")).unwrap();
        create_dir_all(empty_dir_tree.join("d2")).unwrap();
        create_dir_all(empty_dir_tree.join("d3")).unwrap();
        assert!(matches!(
            walk_dir(&empty_dir_tree, FsWalkOptions::new().with_max_entries(2)),
            Err(FsError::DirectoryEntriesTooMany { limit: 2, .. })
        ));

        assert!(matches!(
            walk_dir(&root, FsWalkOptions::new().with_max_depth(0)),
            Err(FsError::InvalidLimit { field: "max_depth" })
        ));
        assert!(matches!(
            walk_dir(&root, FsWalkOptions::new().with_max_entries(2)),
            Err(FsError::DirectoryEntriesTooMany { limit: 2, .. })
        ));
        assert!(matches!(
            walk_dir(&src, FsWalkOptions::new()),
            Err(FsError::UnsupportedEntry { .. })
        ));
    }

    #[cfg(feature = "async")]
    #[test]
    fn read_bytes_range_copy_atomic_and_walk_dir_async() {
        use axutils_fs::{copy_file_atomic_async, read_bytes_range_async, walk_dir_async};
        use tokio::runtime::Builder;

        let rt = Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let dir = crate::TestDir::new();
            let root = dir.path().to_path_buf();
            create_dir_all(root.join("dir")).unwrap();
            let src = root.join("src.bin");
            let dst = root.join("dst.bin");
            write(&src, b"hello world!").unwrap();
            write(root.join("dir/inner.txt"), b"x").unwrap();

            assert_eq!(read_bytes_range_async(&src, 6, 5).await.unwrap(), b"world");
            assert_eq!(copy_file_atomic_async(&src, &dst).await.unwrap(), 12);
            let walked = walk_dir_async(&root, FsWalkOptions::new()).await.unwrap();
            assert_eq!(walked.len(), 3);
        });
    }
}
