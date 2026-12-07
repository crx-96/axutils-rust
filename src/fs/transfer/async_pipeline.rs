use std::{io, path::Path};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::{
    checked::{destination_io, next_chunks, next_input_bytes, next_output_bytes, source_io},
    error::FsTransferError,
    options::FsTransferOptions,
    processor::FsAsyncChunkProcessor,
    stats::FsTransferStats,
};

/// 异步按固定块大小逐段读取流，消费完输入或遇到 EOF 返回最后一块。
async fn read_chunk<R: AsyncRead + Unpin>(
    reader: &mut R,
    chunk_size: usize,
) -> io::Result<Option<Vec<u8>>> {
    let mut chunk = vec![0; chunk_size];
    let mut filled = 0;
    while filled < chunk_size {
        match reader.read(&mut chunk[filled..]).await {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => {
                chunk.truncate(filled);
                return Ok(Some(chunk));
            }
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(Some(chunk))
}

/// 按块串行执行异步流式读取、处理与有界写入；每块写入后立即 flush 以确保已写前缀落盘。
pub(super) async fn process<R, W, C>(
    reader: &mut R,
    writer: &mut W,
    source: &Path,
    destination: &Path,
    options: FsTransferOptions,
    mut processor: C,
) -> Result<FsTransferStats, FsTransferError<C::Error>>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
    C: FsAsyncChunkProcessor,
{
    let mut stats = FsTransferStats::default();
    loop {
        let Some(chunk) = read_chunk(reader, options.chunk_size)
            .await
            .map_err(|error| source_io(source, error))?
        else {
            break;
        };

        let next_input = next_input_bytes(stats.input_bytes, chunk.len())?;
        let output =
            processor
                .process(chunk)
                .await
                .map_err(|error| FsTransferError::Processor {
                    error,
                    source: source.to_path_buf(),
                    destination: destination.to_path_buf(),
                })?;
        let next_output =
            next_output_bytes(stats.output_bytes, output.len(), options.max_output_bytes)?;
        let next_chunk_count = next_chunks(stats.chunks)?;

        if !output.is_empty() {
            writer
                .write_all(&output)
                .await
                .map_err(|error| destination_io(destination, error))?;
            // tokio::fs::File::write_all 仅将缓冲交由后台写入；逐块 flush 确保提前失败时已写前缀已落盘且无悬空写入。
            writer
                .flush()
                .await
                .map_err(|error| destination_io(destination, error))?;
        }
        stats.input_bytes = next_input;
        stats.output_bytes = next_output;
        stats.chunks = next_chunk_count;
    }

    writer
        .flush()
        .await
        .map_err(|error| destination_io(destination, error))?;
    Ok(stats)
}
