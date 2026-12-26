//! 基于 `tempfile` 的同步与异步受控临时文件及目录集成测试。

use std::io::{self, Write};

use axutils_fs::{FsError, FsTempConfig, create_temp_dir, create_temp_file};

use crate::TestDir;

#[test]
fn sync_temp_config_validates_affixes_and_manages_lifecycle() {
    let temp = TestDir::new();

    // 私有字段前置校验：拒绝路径分隔符与 NUL。
    assert_eq!(
        FsTempConfig::new().with_prefix("bad/name"),
        Err(FsError::InvalidConfig { field: "prefix" })
    );
    assert_eq!(
        FsTempConfig::new().with_prefix(r"bad\name"),
        Err(FsError::InvalidConfig { field: "prefix" })
    );
    assert_eq!(
        FsTempConfig::new().with_suffix("bad\0ext"),
        Err(FsError::InvalidConfig { field: "suffix" })
    );

    let config = FsTempConfig::new()
        .with_directory(temp.path())
        .with_prefix("axutils-")
        .unwrap()
        .with_suffix(".fixture")
        .unwrap();
    assert_eq!(config.directory(), Some(temp.path()));
    assert_eq!(config.prefix(), Some("axutils-"));
    assert_eq!(config.suffix(), Some(".fixture"));

    // Debug 脱敏：不泄露父目录路径。
    let debug_cfg = format!("{config:?}");
    assert!(!debug_cfg.contains(&temp.path().to_string_lossy().to_string()));

    let mut file = config.create_file().unwrap();
    let file_path = file.path().to_path_buf();
    assert!(file_path.starts_with(temp.path()));
    assert!(file_path.file_name().is_some_and(|name| {
        let name = name.to_string_lossy();
        name.starts_with("axutils-") && name.ends_with(".fixture")
    }));
    assert!(!format!("{file:?}").contains(&file_path.to_string_lossy().to_string()));
    file.as_file_mut().write_all(b"temporary").unwrap();
    assert_eq!(file.as_file().metadata().unwrap().len(), 9);
    file.close().unwrap();
    assert!(!file_path.exists());

    // 隐式 Drop 自动删除且两次创建路径独立。
    let f1 = config.create_file().unwrap();
    let f2 = config.create_file().unwrap();
    let p1 = f1.path().to_path_buf();
    let p2 = f2.path().to_path_buf();
    assert_ne!(p1, p2);
    drop((f1, f2));
    assert!(!p1.exists());
    assert!(!p2.exists());

    let dir = config.create_dir().unwrap();
    let dir_path = dir.path().to_path_buf();
    assert!(!format!("{dir:?}").contains(&dir_path.to_string_lossy().to_string()));
    dir.close().unwrap();
    assert!(!dir_path.exists());

    // 默认顶层工厂（若当前运行环境沙箱禁止写系统默认 TEMP，则验证其返回脱敏 PermissionDenied 错误）。
    match create_temp_file() {
        Ok(default_file) => {
            let default_file_path = default_file.path().to_path_buf();
            default_file.close().unwrap();
            assert!(!default_file_path.exists());
        }
        Err(FsError::Io {
            operation: "create_temp_file",
            kind: io::ErrorKind::PermissionDenied,
            ..
        }) => {}
        Err(other) => panic!("unexpected create_temp_file error: {other:?}"),
    }

    match create_temp_dir() {
        Ok(default_dir) => {
            let default_dir_path = default_dir.path().to_path_buf();
            default_dir.close().unwrap();
            assert!(!default_dir_path.exists());
        }
        Err(FsError::Io {
            operation: "create_temp_dir",
            kind: io::ErrorKind::PermissionDenied,
            ..
        }) => {}
        Err(other) => panic!("unexpected create_temp_dir error: {other:?}"),
    }

    // 父目录缺失或为普通文件时报错且不自动创建父目录。
    let missing_parent = temp.path().join("missing-parent");
    assert!(matches!(
        FsTempConfig::new()
            .with_directory(&missing_parent)
            .create_file(),
        Err(FsError::Io {
            operation: "create_temp_file",
            kind: io::ErrorKind::NotFound,
            ..
        })
    ));
    assert!(!missing_parent.exists());

    let not_dir = temp.path().join("plain-file");
    std::fs::write(&not_dir, b"x").unwrap();
    assert!(matches!(
        FsTempConfig::new().with_directory(&not_dir).create_dir(),
        Err(FsError::Io {
            operation: "create_temp_dir",
            kind: io::ErrorKind::NotADirectory,
            ..
        })
    ));
    temp.cleanup();
}

#[cfg(feature = "async")]
mod async_temp {
    use std::{
        future::Future,
        pin::pin,
        task::{Context, Poll, Waker},
    };

    use axutils_fs::{
        FsError, FsTempConfig, create_temp_dir_async, create_temp_file_async, read_bytes_async,
        write_async,
    };

    use crate::TestDir;

    #[tokio::test]
    async fn async_temp_supports_close_async_sync_close_and_drop_fallback() {
        let temp = TestDir::new();
        let config = FsTempConfig::new()
            .with_directory(temp.path())
            .with_prefix("axutils-async-")
            .unwrap();

        let file = config.create_file_async().await.unwrap();
        let file_path = file.path().to_path_buf();
        assert!(!format!("{file:?}").contains(&file_path.to_string_lossy().to_string()));
        write_async(&file_path, "hello-temp").await.unwrap();
        assert_eq!(
            read_bytes_async(&file_path, 16).await.unwrap(),
            b"hello-temp"
        );
        file.close_async().await.unwrap();
        assert!(!file_path.exists());

        let dir = config.create_dir_async().await.unwrap();
        let dir_path = dir.path().to_path_buf();
        assert!(!format!("{dir:?}").contains(&dir_path.to_string_lossy().to_string()));
        write_async(dir_path.join("payload.bin"), "payload")
            .await
            .unwrap();
        dir.close_async().await.unwrap();
        assert!(!dir_path.exists());

        // 同步 close 与隐式 Drop 均正常清理（位于受控 TestDir，不依赖外部系统 TEMP）。
        let sync_closed = config.create_file_async().await.unwrap();
        let sync_closed_path = sync_closed.path().to_path_buf();
        sync_closed.close().unwrap();
        assert!(!sync_closed_path.exists());

        let sync_closed_dir = config.create_dir_async().await.unwrap();
        let sync_closed_dir_path = sync_closed_dir.path().to_path_buf();
        sync_closed_dir.close().unwrap();
        assert!(!sync_closed_dir_path.exists());

        let dropped_dir = config.create_dir_async().await.unwrap();
        let dropped_dir_path = dropped_dir.path().to_path_buf();
        drop(dropped_dir);
        assert!(!dropped_dir_path.exists());

        // 默认顶层异步工厂同样覆盖（兼容沙箱禁写系统默认 TEMP）。
        match create_temp_file_async().await {
            Ok(f) => {
                let p = f.path().to_path_buf();
                f.close_async().await.unwrap();
                assert!(!p.exists());
            }
            Err(FsError::Io {
                operation: "create_temp_file_async",
                kind: std::io::ErrorKind::PermissionDenied,
                ..
            }) => {}
            Err(other) => panic!("unexpected create_temp_file_async error: {other:?}"),
        }
        match create_temp_dir_async().await {
            Ok(d) => {
                let p = d.path().to_path_buf();
                d.close_async().await.unwrap();
                assert!(!p.exists());
            }
            Err(FsError::Io {
                operation: "create_temp_dir_async",
                kind: std::io::ErrorKind::PermissionDenied,
                ..
            }) => {}
            Err(other) => panic!("unexpected create_temp_dir_async error: {other:?}"),
        }

        temp.cleanup();
    }

    #[test]
    fn async_temp_creation_requires_runtime() {
        fn poll_once<F: Future>(future: F) -> Poll<F::Output> {
            let mut future = pin!(future);
            let mut cx = Context::from_waker(Waker::noop());
            future.as_mut().poll(&mut cx)
        }

        assert!(matches!(
            poll_once(create_temp_file_async()),
            Poll::Ready(Err(FsError::RuntimeRequired))
        ));
        assert!(matches!(
            poll_once(create_temp_dir_async()),
            Poll::Ready(Err(FsError::RuntimeRequired))
        ));
    }
}
