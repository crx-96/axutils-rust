//! 同步与异步双缓冲流式分块传输、预算检查、单次 flush 实证及错误脱敏测试。

use std::{
    convert::Infallible,
    error::Error,
    io::{self, Read, Write},
    path::PathBuf,
};

use axutils_core::error::{ErrorCategory, ErrorMeta};
use axutils_fs::{
    DEFAULT_CHUNK_SIZE, FsChunkProcessor, FsError, FsTransferError, FsTransferOptions,
    FsTransferStats, MAX_CHUNK_SIZE, MIN_CHUNK_SIZE, copy_file_with, create_dir, read_bytes,
    transfer, write,
};

use crate::TestDir;

struct IdentityProcessor;

impl FsChunkProcessor for IdentityProcessor {
    type Error = Infallible;

    fn process(&mut self, input: &[u8], output: &mut Vec<u8>) -> Result<(), Self::Error> {
        output.extend_from_slice(input);
        Ok(())
    }
}

struct UppercaseReuseCheckProcessor {
    observed_ptrs: Vec<usize>,
}

impl FsChunkProcessor for UppercaseReuseCheckProcessor {
    type Error = Infallible;

    fn process(&mut self, input: &[u8], output: &mut Vec<u8>) -> Result<(), Self::Error> {
        assert!(output.is_empty(), "管线应在每次调用前清空复用输出缓冲");
        self.observed_ptrs.push(output.as_ptr() as usize);
        output.extend(input.iter().map(u8::to_ascii_uppercase));
        Ok(())
    }
}

struct DuplicateProcessor;

impl FsChunkProcessor for DuplicateProcessor {
    type Error = Infallible;

    fn process(&mut self, input: &[u8], output: &mut Vec<u8>) -> Result<(), Self::Error> {
        output.extend_from_slice(input);
        output.extend_from_slice(input);
        Ok(())
    }
}

struct NoDisplayError;

struct FailingProcessor;

impl FsChunkProcessor for FailingProcessor {
    type Error = NoDisplayError;

    fn process(&mut self, _input: &[u8], _output: &mut Vec<u8>) -> Result<(), Self::Error> {
        Err(NoDisplayError)
    }
}

struct PanicProcessor;

impl FsChunkProcessor for PanicProcessor {
    type Error = Infallible;

    fn process(&mut self, _input: &[u8], _output: &mut Vec<u8>) -> Result<(), Self::Error> {
        panic!("空输入不应调用处理器");
    }
}

struct ShortReader {
    data: Vec<u8>,
    offset: usize,
    max_read: usize,
}

impl Read for ShortReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.offset == self.data.len() {
            return Ok(0);
        }
        let count = self
            .max_read
            .min(buf.len())
            .min(self.data.len() - self.offset);
        buf[..count].copy_from_slice(&self.data[self.offset..self.offset + count]);
        self.offset += count;
        Ok(count)
    }
}

struct ShortWriter {
    data: Vec<u8>,
    max_write: usize,
    flushes: usize,
}

impl Write for ShortWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let count = self.max_write.min(buf.len());
        self.data.extend_from_slice(&buf[..count]);
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flushes += 1;
        Ok(())
    }
}

struct ZeroWriter;

impl Write for ZeroWriter {
    fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
        Ok(0)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct FailingReader;

impl Read for FailingReader {
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "reader failure",
        ))
    }
}

struct FlushFailWriter;

impl Write for FlushFailWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Err(io::Error::other("flush failure"))
    }
}

#[test]
fn transfer_options_enforce_chunk_size_bounds() {
    let default = FsTransferOptions::default();
    assert_eq!(default.chunk_size(), DEFAULT_CHUNK_SIZE);
    assert_eq!(default.max_output_bytes(), None);

    assert_eq!(
        FsTransferOptions::new().with_chunk_size(MIN_CHUNK_SIZE - 1),
        Err(FsError::InvalidConfig {
            field: "chunk_size"
        })
    );
    assert_eq!(
        FsTransferOptions::new().with_chunk_size(MAX_CHUNK_SIZE + 1),
        Err(FsError::InvalidConfig {
            field: "chunk_size"
        })
    );
    let valid = FsTransferOptions::new()
        .with_chunk_size(MIN_CHUNK_SIZE)
        .unwrap()
        .with_max_output_bytes(Some(4096));
    assert_eq!(valid.chunk_size(), MIN_CHUNK_SIZE);
    assert_eq!(valid.max_output_bytes(), Some(4096));
}

#[test]
fn sync_transfer_handles_short_io_reuse_errors_and_empty_input() {
    let options = FsTransferOptions::new()
        .with_chunk_size(MIN_CHUNK_SIZE)
        .unwrap();

    // 空输入不调用处理器但正常结束。
    let mut empty_reader = io::Cursor::new(Vec::<u8>::new());
    let mut empty_writer = Vec::new();
    let empty_stats = transfer(
        &mut empty_reader,
        &mut empty_writer,
        options.with_max_output_bytes(Some(0)),
        PanicProcessor,
    )
    .unwrap();
    assert_eq!(empty_stats, FsTransferStats::default());

    // 短读与短写合并，验证仅末尾 flush 1 次且稳态复用同一输出缓冲区。
    let payload: Vec<u8> = (0..2500).map(|i| b'a' + (i % 26) as u8).collect();
    let mut reader = ShortReader {
        data: payload.clone(),
        offset: 0,
        max_read: 137,
    };
    let mut writer = ShortWriter {
        data: Vec::new(),
        max_write: 97,
        flushes: 0,
    };
    let mut processor = UppercaseReuseCheckProcessor {
        observed_ptrs: Vec::new(),
    };
    let stats = transfer(&mut reader, &mut writer, options, &mut processor).unwrap();
    assert_eq!(
        stats,
        FsTransferStats {
            input_bytes: 2500,
            output_bytes: 2500,
            chunks: 3,
        }
    );
    assert_eq!(writer.flushes, 1);
    assert_eq!(processor.observed_ptrs.len(), 3);
    assert!(
        processor
            .observed_ptrs
            .windows(2)
            .all(|pair| pair[0] == pair[1]),
        "稳态分块传输应复用同一 output 缓冲避免重分配"
    );
    let expected: Vec<u8> = payload.iter().map(u8::to_ascii_uppercase).collect();
    assert_eq!(writer.data, expected);

    // 处理器无 Display 约束错误原样保留。
    let mut fail_reader = io::Cursor::new(b"abc".to_vec());
    let mut sink = Vec::new();
    let proc_err = transfer(&mut fail_reader, &mut sink, options, FailingProcessor).unwrap_err();
    assert!(matches!(
        proc_err,
        FsTransferError::Processor {
            error: NoDisplayError,
            ..
        }
    ));

    // WriteZero / SourceIo / Flush 失败均保留各自角色。
    let mut r = io::Cursor::new(b"abc".to_vec());
    assert!(matches!(
        transfer(&mut r, &mut ZeroWriter, options, IdentityProcessor),
        Err(FsTransferError::DestinationIo {
            error: FsError::Io {
                kind: io::ErrorKind::WriteZero,
                ..
            }
        })
    ));
    let mut w = Vec::new();
    assert!(matches!(
        transfer(&mut FailingReader, &mut w, options, IdentityProcessor),
        Err(FsTransferError::SourceIo {
            error: FsError::Io {
                kind: io::ErrorKind::PermissionDenied,
                ..
            }
        })
    ));
    let mut r2 = io::Cursor::new(b"abc".to_vec());
    assert!(matches!(
        transfer(&mut r2, &mut FlushFailWriter, options, IdentityProcessor),
        Err(FsTransferError::DestinationIo {
            error: FsError::Io {
                kind: io::ErrorKind::Other,
                ..
            }
        })
    ));
}

#[test]
fn sync_copy_file_with_validates_entries_and_output_limit() {
    let temp = TestDir::new();
    let source = temp.path().join("source.bin");
    let destination = temp.path().join("destination.bin");
    write(&source, [b'x'; 1024]).unwrap();
    write(&destination, b"stale").unwrap();

    assert!(matches!(
        copy_file_with(
            &source,
            &source,
            FsTransferOptions::default(),
            IdentityProcessor
        ),
        Err(FsTransferError::SameFile { .. })
    ));

    let dir = temp.path().join("dir");
    create_dir(&dir).unwrap();
    assert!(matches!(
        copy_file_with(
            &dir,
            &destination,
            FsTransferOptions::default(),
            IdentityProcessor
        ),
        Err(FsTransferError::SourceIo {
            error: FsError::UnsupportedEntry { .. }
        })
    ));
    assert!(matches!(
        copy_file_with(
            &source,
            &dir,
            FsTransferOptions::default(),
            IdentityProcessor
        ),
        Err(FsTransferError::DestinationIo {
            error: FsError::UnsupportedEntry { .. }
        })
    ));

    let options = FsTransferOptions::new()
        .with_chunk_size(1024)
        .unwrap()
        .with_max_output_bytes(Some(1024));
    let err = copy_file_with(&source, &destination, options, DuplicateProcessor).unwrap_err();
    assert!(matches!(
        err,
        FsTransferError::OutputLimitExceeded {
            limit: 1024,
            observed: 2048
        }
    ));
    // 超限块在写入前被拒绝，目标文件保持为空。
    assert_eq!(read_bytes(&destination, 0), Ok(Vec::new()));
    temp.cleanup();
}

#[test]
fn transfer_error_is_redacted_and_implements_error_meta() {
    let err: FsTransferError<io::Error> = FsTransferError::Processor {
        error: io::Error::other("secret-processor-detail"),
        source: PathBuf::from("/secret/src.bin"),
        destination: PathBuf::from("/secret/dst.bin"),
    };
    assert_eq!(err.category(), ErrorCategory::Codec);
    assert_eq!(err.error_code(), "fs_transfer_processor");
    assert!(!err.is_retryable());
    assert!(err.source().is_none());
    let rendered = format!("{err} {err:?}");
    assert!(!rendered.contains("secret-processor-detail"));
    assert!(!rendered.contains("/secret/src.bin"));

    let io_err: FsTransferError<io::Error> = FsTransferError::SourceIo {
        error: FsError::Io {
            operation: "copy_file_with",
            path: PathBuf::from("/secret/src.bin"),
            kind: io::ErrorKind::TimedOut,
        },
    };
    assert_eq!(io_err.category(), ErrorCategory::Timeout);
    assert!(io_err.is_retryable());
    assert!(io_err.source().is_some());
}

#[cfg(feature = "async")]
mod async_transfer {
    use std::{
        convert::Infallible,
        future::Future,
        io,
        pin::{Pin, pin},
        sync::Arc,
        task::{Context, Poll, Waker},
        time::Duration,
    };

    use axutils_fs::{
        FsAsyncChunkProcessor, FsError, FsTransferError, FsTransferOptions, FsTransferStats,
        copy_file_with_async, create_dir, metadata, read_bytes, read_bytes_async, transfer_async,
        write,
    };
    use tokio::{
        io::{AsyncRead, AsyncWrite, ReadBuf},
        sync::Notify,
        time::timeout,
    };

    use crate::TestDir;

    struct AsyncIdentity;

    impl FsAsyncChunkProcessor for AsyncIdentity {
        type Error = Infallible;

        async fn process(&mut self, input: &[u8], output: &mut Vec<u8>) -> Result<(), Self::Error> {
            output.extend_from_slice(input);
            Ok(())
        }
    }

    struct AsyncDuplicate;

    impl FsAsyncChunkProcessor for AsyncDuplicate {
        type Error = Infallible;

        async fn process(&mut self, input: &[u8], output: &mut Vec<u8>) -> Result<(), Self::Error> {
            output.extend_from_slice(input);
            output.extend_from_slice(input);
            Ok(())
        }
    }

    struct AsyncCancelAfterFirst {
        processed: usize,
        second_block: Arc<Notify>,
    }

    impl FsAsyncChunkProcessor for AsyncCancelAfterFirst {
        type Error = Infallible;

        async fn process(&mut self, input: &[u8], output: &mut Vec<u8>) -> Result<(), Self::Error> {
            self.processed += 1;
            if self.processed == 1 {
                output.extend_from_slice(input);
                Ok(())
            } else {
                self.second_block.notify_one();
                std::future::pending::<Result<(), Self::Error>>().await
            }
        }
    }

    struct AsyncShortReader {
        data: Vec<u8>,
        offset: usize,
        max_read: usize,
    }

    impl AsyncRead for AsyncShortReader {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            if self.offset == self.data.len() {
                return Poll::Ready(Ok(()));
            }
            let count = self
                .max_read
                .min(buf.remaining())
                .min(self.data.len() - self.offset);
            buf.put_slice(&self.data[self.offset..self.offset + count]);
            self.offset += count;
            Poll::Ready(Ok(()))
        }
    }

    struct AsyncCountingWriter {
        data: Vec<u8>,
        max_write: usize,
        flushes: usize,
    }

    impl AsyncWrite for AsyncCountingWriter {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            let count = self.max_write.min(buf.len());
            self.data.extend_from_slice(&buf[..count]);
            Poll::Ready(Ok(count))
        }

        fn poll_flush(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            self.flushes += 1;
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn transfer_async_flushes_only_once_at_the_end_not_per_chunk() {
        // 4 个块（4096 字节 / 1024 块大小），验证循环内不触发 flush，仅末尾单次 flush。
        let payload = vec![b'z'; 4096];
        let mut reader = AsyncShortReader {
            data: payload.clone(),
            offset: 0,
            max_read: 300,
        };
        let mut writer = AsyncCountingWriter {
            data: Vec::new(),
            max_write: 200,
            flushes: 0,
        };
        let options = FsTransferOptions::new().with_chunk_size(1024).unwrap();
        let stats = transfer_async(&mut reader, &mut writer, options, AsyncIdentity)
            .await
            .unwrap();
        assert_eq!(
            stats,
            FsTransferStats {
                input_bytes: 4096,
                output_bytes: 4096,
                chunks: 4,
            }
        );
        assert_eq!(writer.data, payload);
        assert_eq!(
            writer.flushes, 1,
            "异步流式传输循环内不应每块 flush，仅允许在结束时单次 flush"
        );
    }

    #[tokio::test]
    async fn copy_file_with_async_supports_multi_chunk_limit_and_cancellation() {
        let temp = TestDir::new();
        let source = temp.path().join("source.bin");
        let destination = temp.path().join("destination.bin");
        let input: Vec<u8> = (0..2050).map(|i| b'a' + (i % 26) as u8).collect();
        write(&source, &input).unwrap();

        // 1. 正常多块复制并验证拥有型 future 可 spawn。
        let expected_dst = destination.clone();
        let fut = copy_file_with_async(
            &source,
            &destination,
            FsTransferOptions::new().with_chunk_size(1024).unwrap(),
            AsyncDuplicate,
        );
        let stats = tokio::spawn(fut).await.unwrap().unwrap();
        assert_eq!(stats.input_bytes, 2050);
        assert_eq!(stats.output_bytes, 4100);
        assert_eq!(stats.chunks, 3);
        let expected: Vec<u8> = input
            .chunks(1024)
            .flat_map(|c| c.iter().copied().chain(c.iter().copied()))
            .collect();
        assert_eq!(read_bytes_async(&expected_dst, 4100).await, Ok(expected));

        // 2. 累计输出超限保留已写前序块并拒绝超限块。
        let limit_err = copy_file_with_async(
            &source,
            &destination,
            FsTransferOptions::new()
                .with_chunk_size(1024)
                .unwrap()
                .with_max_output_bytes(Some(2050)),
            AsyncDuplicate,
        )
        .await
        .unwrap_err();
        assert!(matches!(
            limit_err,
            FsTransferError::OutputLimitExceeded {
                limit: 2050,
                observed: 4096
            }
        ));
        assert_eq!(metadata(&destination).unwrap().len(), 2048);

        // 3. 拒绝目录等非普通文件。
        let dir = temp.path().join("dir");
        create_dir(&dir).unwrap();
        assert!(matches!(
            copy_file_with_async(
                &dir,
                &destination,
                FsTransferOptions::default(),
                AsyncIdentity
            )
            .await,
            Err(FsTransferError::SourceIo {
                error: FsError::UnsupportedEntry { .. }
            })
        ));

        // 4. 第二块挂起时取消 future，第一块前缀保持已写入。
        let second_block = Arc::new(Notify::new());
        {
            let mut transfer_fut = pin!(copy_file_with_async(
                &source,
                &destination,
                FsTransferOptions::new().with_chunk_size(1024).unwrap(),
                AsyncCancelAfterFirst {
                    processed: 0,
                    second_block: Arc::clone(&second_block),
                },
            ));
            timeout(Duration::from_secs(5), async {
                tokio::select! {
                    res = &mut transfer_fut => panic!("第二块应保持挂起：{res:?}"),
                    () = second_block.notified() => {},
                }
            })
            .await
            .unwrap();
        }
        assert_eq!(read_bytes(&destination, 1024).unwrap().len(), 1024);
        temp.cleanup();
    }

    #[test]
    fn copy_file_with_async_checks_same_file_before_runtime() {
        fn poll_once<F: Future>(future: F) -> Poll<F::Output> {
            let mut future = pin!(future);
            let mut cx = Context::from_waker(Waker::noop());
            future.as_mut().poll(&mut cx)
        }

        assert!(matches!(
            poll_once(copy_file_with_async(
                "same",
                "same",
                FsTransferOptions::default(),
                AsyncIdentity
            )),
            Poll::Ready(Err(FsTransferError::SameFile { .. }))
        ));
        assert!(matches!(
            poll_once(copy_file_with_async(
                "a",
                "b",
                FsTransferOptions::default(),
                AsyncIdentity
            )),
            Poll::Ready(Err(FsTransferError::RuntimeRequired))
        ));
    }
}
