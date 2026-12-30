//! 受控路径链安全校验、空祖先裁剪与文件/父目录持久化同步测试。

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use axutils_fs::{
    FsError, ensure_dir_chain_no_symlink, prune_empty_ancestors, require_dir_no_symlink,
    require_regular_file_no_symlink, sync_file_and_ancestors,
};

use crate::{
    TestDir, assert_io_kind, create_dir_symlink, create_file_symlink,
    symlink_permission_unavailable,
};

#[test]
fn require_regular_file_and_dir_reject_wrong_types_and_symlinks() {
    let temp = TestDir::new();
    let root = temp.path();
    let file = root.join("file.txt");
    let dir = root.join("dir");
    let missing = root.join("missing");
    fs::write(&file, b"ok").unwrap();
    fs::create_dir(&dir).unwrap();

    require_regular_file_no_symlink(&file).unwrap();
    require_dir_no_symlink(&dir).unwrap();

    assert!(matches!(
        require_regular_file_no_symlink(&dir),
        Err(FsError::UnsupportedEntry {
            operation: "require_regular_file_no_symlink",
            ..
        })
    ));
    assert!(matches!(
        require_dir_no_symlink(&file),
        Err(FsError::UnsupportedEntry {
            operation: "require_dir_no_symlink",
            ..
        })
    ));
    assert_io_kind(
        require_regular_file_no_symlink(&missing).unwrap_err(),
        "require_regular_file_no_symlink",
        io::ErrorKind::NotFound,
    );
    assert_io_kind(
        require_dir_no_symlink(&missing).unwrap_err(),
        "require_dir_no_symlink",
        io::ErrorKind::NotFound,
    );

    let file_link = root.join("file-link");
    match create_file_symlink(&file, &file_link) {
        Ok(()) => assert!(matches!(
            require_regular_file_no_symlink(&file_link),
            Err(FsError::UnsupportedEntry {
                operation: "require_regular_file_no_symlink",
                ..
            })
        )),
        Err(error) if symlink_permission_unavailable(&error) => {}
        Err(error) => panic!("failed to create file symlink: {error}"),
    }

    let dir_link = root.join("dir-link");
    match create_dir_symlink(&dir, &dir_link) {
        Ok(()) => assert!(matches!(
            require_dir_no_symlink(&dir_link),
            Err(FsError::UnsupportedEntry {
                operation: "require_dir_no_symlink",
                ..
            })
        )),
        Err(error) if symlink_permission_unavailable(&error) => {}
        Err(error) => panic!("failed to create dir symlink: {error}"),
    }

    temp.cleanup();
}

#[test]
fn ensure_dir_chain_creates_nested_and_rejects_traversal_prefixes_and_symlinks() {
    let temp = TestDir::new();
    let root = temp.path().join("storage");
    let created = ensure_dir_chain_no_symlink(&root, Path::new("2026/12/ab")).unwrap();
    assert_eq!(created, root.join("2026").join("12").join("ab"));
    assert!(created.is_dir());

    // 幂等重复调用。
    assert_eq!(
        ensure_dir_chain_no_symlink(&root, Path::new("2026/12/ab")).unwrap(),
        created
    );
    assert_eq!(ensure_dir_chain_no_symlink(&root, "").unwrap(), root);

    // 拒绝空 root。
    assert_io_kind(
        ensure_dir_chain_no_symlink("", "a").unwrap_err(),
        "ensure_dir_chain_no_symlink",
        io::ErrorKind::InvalidInput,
    );

    // 拒绝 ..、.、绝对路径与根前缀。
    for bad_rel in [
        Path::new(".."),
        Path::new("a/../b"),
        Path::new("./a"),
        Path::new("a/."),
        Path::new("/abs"),
        root.as_path(),
    ] {
        assert_io_kind(
            ensure_dir_chain_no_symlink(&root, bad_rel).unwrap_err(),
            "ensure_dir_chain_no_symlink",
            io::ErrorKind::InvalidInput,
        );
    }

    #[cfg(windows)]
    for bad_win in [
        Path::new(r"C:\abs"),
        Path::new("C:rel"),
        Path::new(r"\rooted"),
        Path::new(r"\\server\share\dir"),
    ] {
        assert_io_kind(
            ensure_dir_chain_no_symlink(&root, bad_win).unwrap_err(),
            "ensure_dir_chain_no_symlink",
            io::ErrorKind::InvalidInput,
        );
    }

    // 普通文件占据目录段时拒绝。
    let blocker = root.join("blocker");
    fs::write(&blocker, b"x").unwrap();
    assert!(matches!(
        ensure_dir_chain_no_symlink(&root, "blocker/sub"),
        Err(FsError::UnsupportedEntry {
            operation: "ensure_dir_chain_no_symlink",
            ..
        })
    ));

    // 中间符号链接段与根符号链接均被拒绝。
    let outside = temp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let mid_link = root.join("mid-link");
    match create_dir_symlink(&outside, &mid_link) {
        Ok(()) => {
            assert!(matches!(
                ensure_dir_chain_no_symlink(&root, "mid-link/child"),
                Err(FsError::UnsupportedEntry {
                    operation: "ensure_dir_chain_no_symlink",
                    ..
                })
            ));
            assert!(!outside.join("child").exists());
            assert!(matches!(
                ensure_dir_chain_no_symlink(&mid_link, "child"),
                Err(FsError::UnsupportedEntry {
                    operation: "ensure_dir_chain_no_symlink",
                    ..
                })
            ));
        }
        Err(error) if symlink_permission_unavailable(&error) => {}
        Err(error) => panic!("failed to create dir symlink: {error}"),
    }

    temp.cleanup();
}

#[test]
fn prune_empty_ancestors_preserves_root_siblings_and_handles_missing() {
    let temp = TestDir::new();
    let root = temp.path().join("uploads");
    let deep = ensure_dir_chain_no_symlink(&root, "a/b/c").unwrap();

    // 全部为空时裁剪至 root，严格保留 root。
    prune_empty_ancestors(&root, &deep).unwrap();
    assert!(root.is_dir());
    assert!(!root.join("a").exists());

    // 并发/重复 NotFound 幂等忽略。
    prune_empty_ancestors(&root, &deep).unwrap();
    prune_empty_ancestors(&root, &root).unwrap();
    prune_empty_ancestors(
        temp.path().join("absent-root"),
        temp.path().join("absent-root/a"),
    )
    .unwrap();

    // 遇到非空兄弟目录立即停止并保留该目录与上级。
    let deep2 = ensure_dir_chain_no_symlink(&root, "x/y/z").unwrap();
    let sibling = root.join("x").join("keep.txt");
    fs::write(&sibling, b"keep").unwrap();
    prune_empty_ancestors(&root, &deep2).unwrap();
    assert!(root.is_dir());
    assert!(root.join("x").is_dir());
    assert!(sibling.is_file());
    assert!(!root.join("x").join("y").exists());
    assert!(!deep2.exists());

    // 拒绝越出 root 或含 ..。
    let outside = temp.path().join("uploads-other").join("d");
    assert_io_kind(
        prune_empty_ancestors(&root, &outside).unwrap_err(),
        "prune_empty_ancestors",
        io::ErrorKind::InvalidInput,
    );
    let traversal: PathBuf = root.join("x").join("..").join("outside");
    assert_io_kind(
        prune_empty_ancestors(&root, &traversal).unwrap_err(),
        "prune_empty_ancestors",
        io::ErrorKind::InvalidInput,
    );

    // 路径链含符号链接时拒绝，不删除外部空目录。
    let ext_empty = temp.path().join("ext-empty");
    let ext_child = ext_empty.join("child");
    fs::create_dir_all(&ext_child).unwrap();
    let link = root.join("ext-link");
    match create_dir_symlink(&ext_empty, &link) {
        Ok(()) => {
            assert!(matches!(
                prune_empty_ancestors(&root, link.join("child")),
                Err(FsError::UnsupportedEntry {
                    operation: "prune_empty_ancestors",
                    ..
                })
            ));
            assert!(ext_child.is_dir());
        }
        Err(error) if symlink_permission_unavailable(&error) => {}
        Err(error) => panic!("failed to create dir symlink: {error}"),
    }

    temp.cleanup();
}

#[test]
fn sync_file_and_ancestors_succeeds_and_rejects_invalid_targets() {
    let temp = TestDir::new();
    let root = temp.path().join("sync-root");
    let dir = ensure_dir_chain_no_symlink(&root, "2026/01").unwrap();
    let file = dir.join("object.bin");
    fs::write(&file, b"durable-payload").unwrap();

    sync_file_and_ancestors(&root, &file).unwrap();

    // 拒绝等同 root、越出 root、含 ..、目录目标与缺失文件。
    assert_io_kind(
        sync_file_and_ancestors(&root, &root).unwrap_err(),
        "sync_file_and_ancestors",
        io::ErrorKind::InvalidInput,
    );
    assert_io_kind(
        sync_file_and_ancestors(&root, temp.path().join("elsewhere.bin")).unwrap_err(),
        "sync_file_and_ancestors",
        io::ErrorKind::InvalidInput,
    );
    assert_io_kind(
        sync_file_and_ancestors(&root, root.join("2026").join("..").join("file")).unwrap_err(),
        "sync_file_and_ancestors",
        io::ErrorKind::InvalidInput,
    );
    assert!(matches!(
        sync_file_and_ancestors(&root, &dir),
        Err(FsError::UnsupportedEntry {
            operation: "sync_file_and_ancestors",
            ..
        })
    ));
    assert_io_kind(
        sync_file_and_ancestors(&root, dir.join("missing.bin")).unwrap_err(),
        "sync_file_and_ancestors",
        io::ErrorKind::NotFound,
    );

    let file_link = dir.join("obj-link");
    match create_file_symlink(&file, &file_link) {
        Ok(()) => assert!(matches!(
            sync_file_and_ancestors(&root, &file_link),
            Err(FsError::UnsupportedEntry {
                operation: "sync_file_and_ancestors",
                ..
            })
        )),
        Err(error) if symlink_permission_unavailable(&error) => {}
        Err(error) => panic!("failed to create file symlink: {error}"),
    }

    temp.cleanup();
}
