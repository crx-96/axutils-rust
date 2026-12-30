//! 异步文件系统单次 `spawn_blocking` 复合操作与零运行时守卫测试。

use std::{
    future::Future,
    io,
    pin::pin,
    task::{Context, Poll, Waker},
};

use axutils_fs::{
    FsError, append_async, copy_file_async, create_dir_all_async, create_dir_async,
    create_file_async, is_dir_async, is_file_async, list_dir_async, metadata_async,
    move_path_async, read_bytes_async, read_dir_async, read_dir_async_with_batch,
    read_to_string_async, remove_dir_all_async, remove_dir_async, remove_file_async,
    symlink_metadata_async, try_exists_async, write_async, write_atomic_async,
};

use crate::{
    TestDir, assert_io_kind, create_dir_symlink, create_file_symlink, max_valid_bytes,
    symlink_permission_unavailable,
};

#[tokio::test]
async fn public_paths_cover_all_async_methods_and_owned_write_inputs() {
    let temp = TestDir::new();
    let root = temp.path().to_path_buf();
    let nested = root.join("nested");
    let tree = root.join("tree").join("child");
    let file = root.join("file.txt");
    let empty = root.join("empty.txt");
    let copy = root.join("copy.txt");
    let moved = root.join("moved.txt");
    let atomic = root.join("atomic.txt");

    assert!(!try_exists_async(&file).await.unwrap());
    assert!(!is_file_async(&file).await.unwrap());
    assert!(!is_dir_async(&file).await.unwrap());
    create_dir_async(&nested).await.unwrap();
    create_dir_all_async(&tree).await.unwrap();
    create_file_async(&empty).await.unwrap();
    assert_eq!(read_bytes_async(&empty, 0).await, Ok(Vec::new()));
    assert_eq!(read_to_string_async(&empty, 0).await, Ok(String::new()));

    let max_bytes = max_valid_bytes();
    assert!(read_bytes_async(&empty, max_bytes).await.is_ok());
    assert_eq!(
        read_bytes_async(root.join("missing"), max_bytes + 1).await,
        Err(FsError::InvalidLimit { field: "max_bytes" })
    );

    // 验证写接口接受拥有型 Vec<u8>/String（避免额外深拷贝）与借用切片。
    write_async(&file, String::from("hello")).await.unwrap();
    assert!(is_file_async(&file).await.unwrap());
    assert!(!is_dir_async(&file).await.unwrap());
    assert!(is_dir_async(&nested).await.unwrap());
    let _ = metadata_async(&file).await.unwrap();
    let _ = symlink_metadata_async(&file).await.unwrap();
    assert!(try_exists_async(&file).await.unwrap());
    assert_eq!(read_bytes_async(&file, 5).await.unwrap(), b"hello");
    assert_eq!(read_to_string_async(&file, 5).await.unwrap(), "hello");

    write_atomic_async(&atomic, b"atomic-v1".to_vec())
        .await
        .unwrap();
    write_atomic_async(&atomic, "atomic-v2").await.unwrap();
    assert_eq!(
        read_to_string_async(&atomic, 32).await.unwrap(),
        "atomic-v2"
    );

    let children = list_dir_async(&root, 20).await.unwrap();
    assert!(children.iter().any(|child| child == &file));
    assert!(children.iter().any(|child| child == &root.join("tree")));
    assert!(!children.iter().any(|child| child == &tree));

    write_async(&copy, b"old".as_slice()).await.unwrap();
    assert_eq!(copy_file_async(&file, &copy).await.unwrap(), 5);
    assert_eq!(read_bytes_async(&copy, 5).await.unwrap(), b"hello");
    move_path_async(&copy, &moved).await.unwrap();
    assert!(!try_exists_async(&copy).await.unwrap());
    append_async(&moved, vec![b'!']).await.unwrap();
    assert_eq!(read_bytes_async(&moved, 6).await.unwrap(), b"hello!");
    assert!(matches!(
        read_to_string_async(&file, 4).await,
        Err(FsError::FileTooLarge { limit: 4, .. })
    ));

    let invalid = root.join("invalid.bin");
    write_async(&invalid, vec![0xff, 0xfe]).await.unwrap();
    assert!(matches!(
        read_to_string_async(&invalid, 2).await,
        Err(FsError::NotUtf8 { .. })
    ));

    remove_file_async(&moved).await.unwrap();
    remove_file_async(&empty).await.unwrap();
    remove_dir_async(&nested).await.unwrap();
    remove_dir_all_async(root.join("tree")).await.unwrap();
    assert!(!try_exists_async(root.join("tree")).await.unwrap());
    temp.cleanup();
}

#[tokio::test]
async fn async_create_dir_all_allows_same_path_concurrency_and_owns_arguments() {
    let temp = TestDir::new();
    let target = temp.path().join("concurrent/a/b");
    let (r1, r2, r3, r4) = tokio::join!(
        create_dir_all_async(&target),
        create_dir_all_async(&target),
        create_dir_all_async(&target),
        create_dir_all_async(&target),
    );
    for result in [r1, r2, r3, r4] {
        result.unwrap();
    }
    assert!(target.is_dir());

    let path = temp.path().join("owned.txt");
    let verify_path = path.clone();
    let future = write_async(&path, b"owned".as_slice());
    drop(path);
    tokio::spawn(future).await.unwrap().unwrap();
    assert_eq!(read_bytes_async(verify_path, 5).await.unwrap(), b"owned");
    temp.cleanup();
}

#[tokio::test]
async fn async_copy_rejects_same_path_directories_and_symlinks() {
    let temp = TestDir::new();
    let root = temp.path();
    let source = root.join("source.txt");
    let destination = root.join("destination.txt");
    write_async(&source, "preserve").await.unwrap();

    assert!(matches!(
        copy_file_async(&source, &source).await,
        Err(FsError::PairIo {
            operation: "copy_file",
            kind: io::ErrorKind::InvalidInput,
            ..
        })
    ));
    assert_eq!(read_bytes_async(&source, 16).await.unwrap(), b"preserve");

    let src_dir = root.join("src-dir");
    create_dir_async(&src_dir).await.unwrap();
    assert_eq!(
        copy_file_async(&src_dir, &destination).await,
        Err(FsError::UnsupportedEntry {
            operation: "copy_file",
            path: src_dir,
        })
    );

    let file_link = root.join("file-link");
    match create_file_symlink(&source, &file_link) {
        Ok(()) => {
            assert_eq!(
                copy_file_async(&file_link, &destination).await,
                Err(FsError::UnsupportedEntry {
                    operation: "copy_file",
                    path: file_link,
                })
            );
        }
        Err(error) if symlink_permission_unavailable(&error) => {}
        Err(error) => panic!("failed to create symlink: {error}"),
    }

    let outside = root.join("outside");
    let marker = outside.join("marker.txt");
    create_dir_async(&outside).await.unwrap();
    write_async(&marker, "keep").await.unwrap();
    let dir_link = root.join("dir-link");
    match create_dir_symlink(&outside, &dir_link) {
        Ok(()) => {
            remove_dir_all_async(&dir_link).await.unwrap();
            assert!(outside.is_dir());
            assert!(marker.is_file());
            assert_io_kind(
                symlink_metadata_async(&dir_link).await.unwrap_err(),
                "symlink_metadata",
                io::ErrorKind::NotFound,
            );
        }
        Err(error) if symlink_permission_unavailable(&error) => {}
        Err(error) => panic!("failed to create dir symlink: {error}"),
    }
    temp.cleanup();
}

#[test]
fn async_limits_and_same_path_are_checked_before_runtime() {
    fn poll_once<F: Future>(future: F) -> Poll<F::Output> {
        let mut future = pin!(future);
        let mut context = Context::from_waker(Waker::noop());
        future.as_mut().poll(&mut context)
    }

    macro_rules! assert_runtime_required {
        ($future:expr) => {
            assert!(matches!(
                poll_once($future),
                Poll::Ready(Err(FsError::RuntimeRequired))
            ));
        };
    }

    assert!(matches!(
        poll_once(read_bytes_async("missing", usize::MAX)),
        Poll::Ready(Err(FsError::InvalidLimit { field: "max_bytes" }))
    ));
    assert!(matches!(
        poll_once(copy_file_async("same", "same")),
        Poll::Ready(Err(FsError::PairIo {
            operation: "copy_file",
            kind: io::ErrorKind::InvalidInput,
            ..
        }))
    ));
    assert!(matches!(
        poll_once(list_dir_async("missing", usize::MAX)),
        Poll::Ready(Err(FsError::InvalidLimit {
            field: "max_entries"
        }))
    ));

    assert_runtime_required!(try_exists_async("missing"));
    assert_runtime_required!(is_file_async("missing"));
    assert_runtime_required!(is_dir_async("missing"));
    assert_runtime_required!(metadata_async("missing"));
    assert_runtime_required!(symlink_metadata_async("missing"));
    assert_runtime_required!(create_file_async("missing"));
    assert_runtime_required!(create_dir_async("missing"));
    assert_runtime_required!(create_dir_all_async("missing"));
    assert_runtime_required!(list_dir_async("missing", 0));
    assert_runtime_required!(remove_file_async("missing"));
    assert_runtime_required!(remove_dir_async("missing"));
    assert_runtime_required!(remove_dir_all_async("missing"));
    assert_runtime_required!(move_path_async("missing", "destination"));
    assert_runtime_required!(copy_file_async("missing", "destination"));
    assert_runtime_required!(read_bytes_async("missing", 0));
    assert_runtime_required!(read_to_string_async("missing", 0));
    assert_runtime_required!(write_async("missing", b"data".as_slice()));
    assert_runtime_required!(write_atomic_async("missing", b"data".as_slice()));
    assert_runtime_required!(append_async("missing", b"data".as_slice()));
    assert_runtime_required!(read_dir_async("missing"));
    assert_runtime_required!(read_dir_async_with_batch("missing", 4));
    assert!(matches!(
        poll_once(read_dir_async_with_batch("missing", 0)),
        Poll::Ready(Err(FsError::InvalidLimit {
            field: "batch_size"
        }))
    ));
    assert!(matches!(
        poll_once(read_dir_async_with_batch("missing", usize::MAX)),
        Poll::Ready(Err(FsError::InvalidLimit {
            field: "batch_size"
        }))
    ));
}

#[tokio::test]
async fn read_dir_async_streams_in_bounded_batches_and_reports_errors() {
    let temp = TestDir::new();
    let root = temp.path();

    let empty = root.join("empty");
    create_dir_async(&empty).await.unwrap();
    let mut empty_reader = read_dir_async(&empty).await.unwrap();
    assert!(!format!("{empty_reader:?}").contains(&empty.to_string_lossy().to_string()));
    assert_eq!(empty_reader.next_entry().await.unwrap(), None);
    assert_eq!(empty_reader.next_entry().await.unwrap(), None);

    let batch_dir = root.join("batched");
    create_dir_async(&batch_dir).await.unwrap();
    let mut expected = Vec::new();
    for idx in 0..7 {
        let entry = batch_dir.join(format!("item-{idx}.txt"));
        write_async(&entry, format!("payload-{idx}")).await.unwrap();
        expected.push(entry);
    }
    expected.sort();

    let mut reader = read_dir_async_with_batch(&batch_dir, 2).await.unwrap();
    let mut actual = Vec::new();
    while let Some(path) = reader.next_entry().await.unwrap() {
        actual.push(path);
    }
    actual.sort();
    assert_eq!(actual, expected);
    assert_eq!(reader.next_entry().await.unwrap(), None);

    let missing = root.join("no-such-dir");
    assert_io_kind(
        read_dir_async(&missing).await.unwrap_err(),
        "read_dir_async",
        io::ErrorKind::NotFound,
    );

    let file = root.join("not-a-dir.txt");
    write_async(&file, "x").await.unwrap();
    assert!(matches!(
        read_dir_async(&file).await,
        Err(FsError::Io {
            operation: "read_dir_async",
            ..
        })
    ));

    temp.cleanup();
}
