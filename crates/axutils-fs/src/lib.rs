//! `axutils-fs`：有界文件系统读写、原子写、双缓冲流式分块传输与受控临时资源子包。
//!
//! - 默认 feature 为空，仅依赖 `axutils-core`，提供全部同步文件/目录/原子写/流式传输与
//!   受控路径链安全辅助能力；
//! - 启用 `async` feature 后提供基于单次 `tokio::task::spawn_blocking` 复合操作的异步入口、
//!   有界分批流式目录读取器 [`AsyncReadDir`] 与双缓冲异步流式传输（不创建运行时、不调用
//!   `block_on`，不启用 `tokio/fs`，无 Tokio 运行时时返回 [`FsError::RuntimeRequired`]）；
//! - 启用 `temp` feature 后提供基于 `tempfile` 的同步受控临时文件与目录；同时启用
//!   `temp` 与 `async` 时额外提供异步受控临时文件与目录及可失败的异步关闭接口。
//!
//! 除 [`ensure_dir_chain_no_symlink`]、[`prune_empty_ancestors`]、[`sync_file_and_ancestors`]、
//! [`require_dir_no_symlink`] 与 [`require_regular_file_no_symlink`] 提供用户态 `symlink_metadata`
//! 检查外，其余入口直接作用于调用方路径；本包整体不提供内核 `O_NOFOLLOW` 或完全抗 TOCTOU 保证。

#![cfg_attr(not(test), forbid(unsafe_code))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs, missing_debug_implementations, unreachable_pub)]

mod error;
mod safe_ops;
mod sync_ops;
mod transfer;
mod walk;

#[cfg(feature = "async")]
#[cfg_attr(docsrs, doc(cfg(feature = "async")))]
pub mod async_ops;

#[cfg(feature = "temp")]
mod temp;

pub use error::FsError;
pub use safe_ops::{
    ensure_dir_chain_no_symlink, prune_empty_ancestors, require_dir_no_symlink,
    require_regular_file_no_symlink, sync_file_and_ancestors,
};
pub use sync_ops::{
    append, copy_file, create_dir, create_dir_all, create_file, is_dir, is_file, list_dir,
    metadata, move_path, read_bytes, read_to_string, remove_dir, remove_dir_all, remove_file,
    symlink_metadata, try_exists, write, write_atomic,
};
pub use transfer::{
    DEFAULT_CHUNK_SIZE, FsChunkProcessor, FsTransferError, FsTransferOptions, FsTransferStats,
    MAX_CHUNK_SIZE, MIN_CHUNK_SIZE, copy_file_with, transfer,
};
pub use walk::{FsWalkOptions, copy_file_atomic, read_bytes_range, walk_dir};

#[cfg(feature = "async")]
#[cfg_attr(docsrs, doc(cfg(feature = "async")))]
pub use async_ops::{
    AsyncReadDir, append_async, copy_file_async, copy_file_atomic_async, create_dir_all_async,
    create_dir_async, create_file_async, is_dir_async, is_file_async, list_dir_async,
    metadata_async, move_path_async, read_bytes_async, read_bytes_range_async, read_dir_async,
    read_dir_async_with_batch, read_to_string_async, remove_dir_all_async, remove_dir_async,
    remove_file_async, symlink_metadata_async, try_exists_async, walk_dir_async, write_async,
    write_atomic_async,
};
#[cfg(feature = "async")]
#[cfg_attr(docsrs, doc(cfg(feature = "async")))]
pub use transfer::{FsAsyncChunkProcessor, copy_file_with_async, transfer_async};

#[cfg(all(feature = "temp", feature = "async"))]
#[cfg_attr(docsrs, doc(cfg(all(feature = "temp", feature = "async"))))]
pub use temp::{FsAsyncTempDir, FsAsyncTempFile, create_temp_dir_async, create_temp_file_async};
#[cfg(feature = "temp")]
#[cfg_attr(docsrs, doc(cfg(feature = "temp")))]
pub use temp::{FsTempConfig, FsTempDir, FsTempFile, create_temp_dir, create_temp_file};
