//! 同步文件系统操作、原子写、错误脱敏与 `ErrorMeta` 集成测试。

use std::{
    error::Error,
    fs,
    io::{self, Write},
    path::PathBuf,
    sync::Arc,
    thread,
};

use axutils_core::error::{ErrorCategory, ErrorMeta};
use axutils_fs::{
    FsError, append, copy_file, create_dir, create_dir_all, create_file, is_dir, is_file, list_dir,
    metadata, move_path, read_bytes, read_to_string, remove_dir, remove_dir_all, remove_file,
    symlink_metadata, try_exists, write, write_atomic,
};

use crate::{
    TestDir, assert_io_kind, create_dir_symlink, create_file_symlink, max_valid_bytes,
    symlink_permission_unavailable,
};

#[test]
fn public_paths_cover_all_sync_methods_and_atomic_write() {
    let temp = TestDir::new();
    let root = temp.path().to_path_buf();
    let nested = root.join("nested");
    let tree = root.join("tree").join("child");
    let file = root.join("file.txt");
    let empty = root.join("empty.txt");
    let copy = root.join("copy.txt");
    let moved = root.join("moved.txt");
    let atomic = root.join("atomic.txt");

    assert!(!try_exists(&file).unwrap());
    assert!(!is_file(&file).unwrap());
    assert!(!is_dir(&file).unwrap());
    create_dir(&nested).unwrap();
    create_dir_all(&tree).unwrap();
    create_file(&empty).unwrap();
    write(&file, b"hello").unwrap();
    assert!(is_file(&file).unwrap());
    assert!(!is_dir(&file).unwrap());
    assert!(is_dir(&nested).unwrap());
    let _ = metadata(&file).unwrap();
    let _ = symlink_metadata(&file).unwrap();
    assert!(try_exists(&file).unwrap());
    assert_eq!(read_bytes(&file, 5).unwrap(), b"hello");
    assert_eq!(read_to_string(&file, 5).unwrap(), "hello");

    write_atomic(&atomic, b"first-version").unwrap();
    assert_eq!(read_to_string(&atomic, 64).unwrap(), "first-version");
    write_atomic(&atomic, b"second-version").unwrap();
    assert_eq!(read_to_string(&atomic, 64).unwrap(), "second-version");
    // 原子写成功后不应遗留隐藏临时文件。
    let children_after_atomic = list_dir(&root, 32).unwrap();
    assert!(
        !children_after_atomic
            .iter()
            .any(|p| p.to_string_lossy().contains(".axutils-tmp-"))
    );

    assert!(children_after_atomic.iter().any(|child| child == &file));
    assert!(
        children_after_atomic
            .iter()
            .any(|child| child == &root.join("tree"))
    );
    assert!(!children_after_atomic.iter().any(|child| child == &tree));

    write(&copy, b"old").unwrap();
    assert_eq!(copy_file(&file, &copy).unwrap(), 5);
    assert_eq!(read_bytes(&copy, 5).unwrap(), b"hello");
    move_path(&copy, &moved).unwrap();
    assert!(!try_exists(&copy).unwrap());
    append(&moved, b"!").unwrap();
    assert_eq!(read_bytes(&moved, 6).unwrap(), b"hello!");
    remove_file(&moved).unwrap();
    assert!(!try_exists(&moved).unwrap());
    remove_file(&empty).unwrap();
    assert!(!try_exists(&empty).unwrap());
    remove_dir(&nested).unwrap();
    assert!(!try_exists(&nested).unwrap());
    remove_dir_all(root.join("tree")).unwrap();
    assert!(!try_exists(root.join("tree")).unwrap());
    temp.cleanup();
}

#[test]
fn write_atomic_fails_cleanly_when_parent_missing() {
    let temp = TestDir::new();
    let target = temp.path().join("no-such-dir").join("file.txt");
    assert_io_kind(
        write_atomic(&target, b"payload").unwrap_err(),
        "write_atomic",
        io::ErrorKind::NotFound,
    );
    temp.cleanup();
}

#[test]
fn sync_copy_rejects_identical_paths_without_touching_contents() {
    let temp = TestDir::new();
    let file = temp.path().join("same.bin");
    fs::write(&file, b"preserve").unwrap();
    assert!(matches!(
        copy_file(&file, &file),
        Err(FsError::PairIo {
            operation: "copy_file",
            kind: io::ErrorKind::InvalidInput,
            ..
        })
    ));
    assert_eq!(fs::read(&file).unwrap(), b"preserve");
    let missing = temp.path().join("missing.bin");
    assert!(matches!(
        copy_file(&missing, &missing),
        Err(FsError::PairIo {
            operation: "copy_file",
            kind: io::ErrorKind::InvalidInput,
            ..
        })
    ));
    assert!(!missing.exists());
    temp.cleanup();
}

#[test]
fn sync_limits_errors_and_overwrite_contracts_are_explicit() {
    let temp = TestDir::new();
    let root = temp.path();
    let file = root.join("file.bin");
    write(&file, b"abc").unwrap();
    let empty = root.join("empty.bin");
    create_file(&empty).unwrap();
    assert_eq!(read_bytes(&empty, 0), Ok(Vec::new()));
    assert_eq!(read_to_string(&empty, 0), Ok(String::new()));
    let max_bytes = max_valid_bytes();
    assert!(read_bytes(&empty, max_bytes).is_ok());
    assert_eq!(
        read_bytes(root.join("missing-max-bytes"), max_bytes + 1),
        Err(FsError::InvalidLimit { field: "max_bytes" })
    );

    let duplicate = create_file(&file).unwrap_err();
    assert_io_kind(duplicate, "create_file", io::ErrorKind::AlreadyExists);
    assert_eq!(read_bytes(&file, 3).unwrap(), b"abc");
    assert!(matches!(
        read_bytes(&file, 2),
        Err(FsError::FileTooLarge { limit: 2, .. })
    ));
    assert!(matches!(
        read_to_string(&file, 2),
        Err(FsError::FileTooLarge { limit: 2, .. })
    ));
    assert_eq!(
        read_bytes(&file, 0).unwrap_err(),
        FsError::FileTooLarge {
            path: file.clone(),
            limit: 0,
        }
    );
    assert_eq!(
        read_bytes(root.join("empty.bin"), usize::MAX),
        Err(FsError::InvalidLimit { field: "max_bytes" })
    );
    assert_eq!(
        list_dir(root.join("missing"), usize::MAX),
        Err(FsError::InvalidLimit {
            field: "max_entries",
        })
    );

    let invalid_utf8 = root.join("invalid.bin");
    let mut writer = fs::File::create(&invalid_utf8).unwrap();
    writer.write_all(&[0xff, 0xfe]).unwrap();
    assert_eq!(
        read_to_string(&invalid_utf8, 2),
        Err(FsError::NotUtf8 { path: invalid_utf8 })
    );

    let empty_dir = root.join("empty-dir");
    let exact_dir = root.join("exact-dir");
    let exact_entry = exact_dir.join("entry");
    create_dir(&empty_dir).unwrap();
    create_dir(&exact_dir).unwrap();
    create_file(&exact_entry).unwrap();
    assert_eq!(list_dir(&empty_dir, 0), Ok(Vec::new()));
    assert_eq!(list_dir(&empty_dir, usize::MAX - 1), Ok(Vec::new()));
    assert_eq!(list_dir(&exact_dir, 1), Ok(vec![exact_entry]));
    assert!(matches!(
        list_dir(root, 0),
        Err(FsError::DirectoryEntriesTooMany { limit: 0, .. })
    ));
    assert!(matches!(
        list_dir(root, 1),
        Err(FsError::DirectoryEntriesTooMany { limit: 1, .. })
    ));

    let overwrite = root.join("overwrite.txt");
    write(&overwrite, b"abcdef").unwrap();
    write(&overwrite, b"xy").unwrap();
    assert_eq!(read_bytes(&overwrite, 2).unwrap(), b"xy");
    let appended = root.join("appended.txt");
    append(&appended, b"created").unwrap();
    assert_eq!(read_bytes(&appended, 7).unwrap(), b"created");
    temp.cleanup();
}

#[test]
fn sync_error_tokens_cover_single_path_operations() {
    let temp = TestDir::new();
    let root = temp.path();
    let missing = root.join("missing");
    let missing_file = root.join("missing-parent").join("file");

    assert_io_kind(
        metadata(&missing).unwrap_err(),
        "metadata",
        io::ErrorKind::NotFound,
    );
    assert_io_kind(
        symlink_metadata(&missing).unwrap_err(),
        "symlink_metadata",
        io::ErrorKind::NotFound,
    );
    assert_io_kind(
        create_dir(&missing_file).unwrap_err(),
        "create_dir",
        io::ErrorKind::NotFound,
    );
    assert_io_kind(
        list_dir(&missing, 1).unwrap_err(),
        "list_dir",
        io::ErrorKind::NotFound,
    );
    assert_io_kind(
        read_bytes(&missing, 1).unwrap_err(),
        "read_bytes",
        io::ErrorKind::NotFound,
    );
    assert_io_kind(
        read_to_string(&missing, 1).unwrap_err(),
        "read_to_string",
        io::ErrorKind::NotFound,
    );
    assert_io_kind(
        write(&missing_file, b"data").unwrap_err(),
        "write",
        io::ErrorKind::NotFound,
    );
    assert_io_kind(
        append(&missing_file, b"data").unwrap_err(),
        "append",
        io::ErrorKind::NotFound,
    );
    assert_io_kind(
        remove_file(&missing).unwrap_err(),
        "remove_file",
        io::ErrorKind::NotFound,
    );
    assert_io_kind(
        remove_dir(&missing).unwrap_err(),
        "remove_dir",
        io::ErrorKind::NotFound,
    );
    assert_io_kind(
        remove_dir_all(&missing).unwrap_err(),
        "remove_dir_all",
        io::ErrorKind::NotFound,
    );

    let blocker = root.join("blocker");
    write(&blocker, b"file").unwrap();
    let blocked_child = blocker.join("child");
    assert!(matches!(
        create_dir_all(&blocked_child),
        Err(FsError::Io {
            operation: "create_dir_all",
            ..
        })
    ));
    temp.cleanup();
}

#[test]
fn sync_create_dir_all_allows_same_path_concurrency() {
    let temp = TestDir::new();
    let target = Arc::new(temp.path().join("concurrent/a/b"));
    let handles = (0..4)
        .map(|_| {
            let target = Arc::clone(&target);
            thread::spawn(move || create_dir_all(&*target))
        })
        .collect::<Vec<_>>();
    for handle in handles {
        handle.join().unwrap().unwrap();
    }
    assert!(target.is_dir());
    temp.cleanup();
}

#[test]
fn sync_copy_and_remove_dir_all_handle_directories_and_symlinks() {
    let temp = TestDir::new();
    let root = temp.path();
    let source = root.join("source.txt");
    let directory = root.join("directory");
    let destination = root.join("destination.txt");
    write(&source, b"source").unwrap();
    create_dir(&directory).unwrap();

    let missing_source = root.join("missing-source.txt");
    assert_eq!(
        copy_file(&missing_source, &destination),
        Err(FsError::PairIo {
            operation: "copy_file",
            source: missing_source,
            destination: destination.clone(),
            kind: io::ErrorKind::NotFound,
        })
    );
    let missing_parent_dest = root.join("missing-parent").join("destination.txt");
    assert_eq!(
        copy_file(&source, &missing_parent_dest),
        Err(FsError::PairIo {
            operation: "copy_file",
            source: source.clone(),
            destination: missing_parent_dest,
            kind: io::ErrorKind::NotFound,
        })
    );
    assert_eq!(
        copy_file(&directory, &destination),
        Err(FsError::UnsupportedEntry {
            operation: "copy_file",
            path: directory,
        })
    );
    let dest_dir = root.join("dest-dir");
    create_dir(&dest_dir).unwrap();
    assert_eq!(
        copy_file(&source, &dest_dir),
        Err(FsError::UnsupportedEntry {
            operation: "copy_file",
            path: dest_dir,
        })
    );

    let link = root.join("source-link");
    match create_file_symlink(&source, &link) {
        Ok(()) => {
            assert_io_kind(
                create_file(&link).unwrap_err(),
                "create_file",
                io::ErrorKind::AlreadyExists,
            );
            assert_eq!(
                copy_file(&link, &destination),
                Err(FsError::UnsupportedEntry {
                    operation: "copy_file",
                    path: link,
                })
            );
            let dest_link = root.join("dest-link");
            create_file_symlink(&source, &dest_link).unwrap();
            assert_eq!(
                copy_file(&source, &dest_link),
                Err(FsError::UnsupportedEntry {
                    operation: "copy_file",
                    path: dest_link,
                })
            );
        }
        Err(error) if symlink_permission_unavailable(&error) => {}
        Err(error) => panic!("failed to create symlink fixture: {error}"),
    }

    let outside = root.join("outside");
    let marker = outside.join("marker.txt");
    create_dir(&outside).unwrap();
    write(&marker, b"keep").unwrap();
    let dir_link = root.join("outside-link");
    match create_dir_symlink(&outside, &dir_link) {
        Ok(()) => {
            assert!(metadata(&dir_link).unwrap().is_dir());
            assert!(
                symlink_metadata(&dir_link)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            remove_dir_all(&dir_link).unwrap();
            assert!(outside.is_dir());
            assert!(marker.is_file());
        }
        Err(error) if symlink_permission_unavailable(&error) => {}
        Err(error) => panic!("failed to create dir symlink fixture: {error}"),
    }
    temp.cleanup();
}

#[test]
fn fs_error_display_debug_source_are_redacted_and_implement_error_meta() {
    let secret_path = PathBuf::from("/private/tenant-secret/credentials.key");
    let secret_dst = PathBuf::from("/private/tenant-secret/output.key");
    let cases = [
        (
            FsError::Io {
                operation: "read_bytes",
                path: secret_path.clone(),
                kind: io::ErrorKind::PermissionDenied,
            },
            ErrorCategory::Auth,
            "fs_io",
            false,
        ),
        (
            FsError::PairIo {
                operation: "copy_file",
                source: secret_path.clone(),
                destination: secret_dst,
                kind: io::ErrorKind::TimedOut,
            },
            ErrorCategory::Timeout,
            "fs_pair_io",
            true,
        ),
        (
            FsError::NotUtf8 {
                path: secret_path.clone(),
            },
            ErrorCategory::Codec,
            "fs_not_utf8",
            false,
        ),
        (
            FsError::FileTooLarge {
                path: secret_path.clone(),
                limit: 16,
            },
            ErrorCategory::InvalidInput,
            "fs_file_too_large",
            false,
        ),
        (
            FsError::DirectoryEntriesTooMany {
                path: secret_path.clone(),
                limit: 8,
            },
            ErrorCategory::InvalidInput,
            "fs_directory_entries_too_many",
            false,
        ),
        (
            FsError::InvalidLimit { field: "max_bytes" },
            ErrorCategory::InvalidInput,
            "fs_invalid_limit",
            false,
        ),
        (
            FsError::InvalidConfig { field: "prefix" },
            ErrorCategory::Config,
            "fs_invalid_config",
            false,
        ),
        (
            FsError::UnsupportedEntry {
                operation: "copy_file",
                path: secret_path,
            },
            ErrorCategory::InvalidInput,
            "fs_unsupported_entry",
            false,
        ),
        (
            FsError::RuntimeRequired,
            ErrorCategory::Config,
            "fs_runtime_required",
            false,
        ),
        (
            FsError::TaskJoin { operation: "write" },
            ErrorCategory::Internal,
            "fs_task_join",
            false,
        ),
    ];

    for (error, category, code, retryable) in cases {
        assert_eq!(error.category(), category);
        assert_eq!(error.error_code(), code);
        assert_eq!(error.is_retryable(), retryable);
        assert!(error.source().is_none());

        let display = error.to_string();
        let debug = format!("{error:?}");
        assert!(!display.contains("tenant-secret"));
        assert!(!display.contains("credentials.key"));
        assert!(!debug.contains("tenant-secret"));
        assert!(!debug.contains("credentials.key"));
    }
}
