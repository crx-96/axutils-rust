//! 流式分块传输配置（[`FsTransferOptions`]）、统计快照（[`FsTransferStats`]）与共享预算状态机。

use super::error::FsTransferError;
use crate::error::FsError;

/// 流式传输允许的最小分块字节数（1 KiB）。
pub const MIN_CHUNK_SIZE: usize = 1024;

/// 流式传输默认分块字节数（64 KiB）。
pub const DEFAULT_CHUNK_SIZE: usize = 64 * 1024;

/// 流式传输允许的最大分块字节数（16 MiB）。
pub const MAX_CHUNK_SIZE: usize = 16 * 1024 * 1024;

/// 流式分块传输配置（私有字段防绕过校验）。
///
/// `chunk_size` 表示处理器每次收到的最大输入块大小，允许范围为 [`MIN_CHUNK_SIZE`]（1 KiB）
/// 到 [`MAX_CHUNK_SIZE`]（16 MiB），默认值为 [`DEFAULT_CHUNK_SIZE`]（64 KiB）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FsTransferOptions {
    /// 每个输入块的目标最大字节数，始终保证位于合法区间内。
    chunk_size: usize,
    /// 可选的累计输出字节上限；超限块在写入目标前被拒绝。
    max_output_bytes: Option<u64>,
}

impl Default for FsTransferOptions {
    /// 返回默认 64 KiB 分块且无输出上限的传输配置。
    fn default() -> Self {
        Self {
            chunk_size: DEFAULT_CHUNK_SIZE,
            max_output_bytes: None,
        }
    }
}

impl FsTransferOptions {
    /// 创建默认传输配置（64 KiB 分块、无输出上限）。
    #[must_use]
    pub const fn new() -> Self {
        Self {
            chunk_size: DEFAULT_CHUNK_SIZE,
            max_output_bytes: None,
        }
    }

    /// 设置分块字节数并立即校验范围 `[MIN_CHUNK_SIZE, MAX_CHUNK_SIZE]`。
    pub fn with_chunk_size(mut self, chunk_size: usize) -> Result<Self, FsError> {
        if !(MIN_CHUNK_SIZE..=MAX_CHUNK_SIZE).contains(&chunk_size) {
            return Err(FsError::InvalidConfig {
                field: "chunk_size",
            });
        }
        self.chunk_size = chunk_size;
        Ok(self)
    }

    /// 设置可选的累计输出字节上限；`None` 表示不限制输出总量。
    #[must_use]
    pub const fn with_max_output_bytes(mut self, max_output_bytes: Option<u64>) -> Self {
        self.max_output_bytes = max_output_bytes;
        self
    }

    /// 返回当前生效的分块字节数。
    #[must_use]
    pub const fn chunk_size(&self) -> usize {
        self.chunk_size
    }

    /// 返回当前生效的累计输出字节上限。
    #[must_use]
    pub const fn max_output_bytes(&self) -> Option<u64> {
        self.max_output_bytes
    }

    /// 计算输出缓冲区允许保留的最大复用容量（`2 * chunk_size`），防止偶发大块长期占内存。
    pub(super) const fn max_reusable_capacity(&self) -> usize {
        self.chunk_size.saturating_mul(2)
    }
}

/// 流式传输成功后的统计信息。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FsTransferStats {
    /// 从源流实际读出的总字节数。
    pub input_bytes: u64,
    /// 实际写入目标流的总字节数。
    pub output_bytes: u64,
    /// 处理器成功处理且对应输出已写入的块数量。
    pub chunks: u64,
}

/// 同步与异步流式传输共用的预算与统计状态机。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct TransferBudgetState {
    /// 已成功提交写入的累计统计。
    stats: FsTransferStats,
    /// 可选的累计输出字节上限。
    max_output_bytes: Option<u64>,
}

/// 单块传输校验通过后的待提交统计快照，仅在实际写入完成后提交。
#[derive(Clone, Copy, Debug)]
pub(super) struct PendingChunkCommit {
    /// 本块提交后的累计输入字节数。
    next_input: u64,
    /// 本块提交后的累计输出字节数。
    next_output: u64,
    /// 本块提交后的累计块数。
    next_chunks: u64,
}

impl TransferBudgetState {
    /// 根据配置创建初始预算状态。
    pub(super) const fn new(max_output_bytes: Option<u64>) -> Self {
        Self {
            stats: FsTransferStats {
                input_bytes: 0,
                output_bytes: 0,
                chunks: 0,
            },
            max_output_bytes,
        }
    }

    /// 预校验当前块的输入长度、输出长度、累计输出上限及块计数溢出，不修改已提交统计。
    pub(super) fn preview_chunk<E>(
        &self,
        input_len: usize,
        output_len: usize,
    ) -> Result<PendingChunkCommit, FsTransferError<E>> {
        let next_input = next_input_bytes(self.stats.input_bytes, input_len)?;
        let next_output =
            next_output_bytes(self.stats.output_bytes, output_len, self.max_output_bytes)?;
        let next_chunks = next_chunks(self.stats.chunks)?;
        Ok(PendingChunkCommit {
            next_input,
            next_output,
            next_chunks,
        })
    }

    /// 在目标写入完成后提交单块统计。
    pub(super) fn commit(&mut self, pending: PendingChunkCommit) {
        self.stats.input_bytes = pending.next_input;
        self.stats.output_bytes = pending.next_output;
        self.stats.chunks = pending.next_chunks;
    }

    /// 返回最终累计统计。
    pub(super) const fn finish(self) -> FsTransferStats {
        self.stats
    }
}

/// 带溢出保护累加输入字节数。
fn next_input_bytes<E>(current: u64, chunk_len: usize) -> Result<u64, FsTransferError<E>> {
    let chunk_len = u64::try_from(chunk_len).map_err(|_| FsTransferError::InputSizeOverflow)?;
    current
        .checked_add(chunk_len)
        .ok_or(FsTransferError::InputSizeOverflow)
}

/// 带溢出与上限保护累加输出字节数。
fn next_output_bytes<E>(
    current: u64,
    output_len: usize,
    max_output_bytes: Option<u64>,
) -> Result<u64, FsTransferError<E>> {
    let output_len = u64::try_from(output_len).map_err(|_| FsTransferError::OutputSizeOverflow)?;
    let observed = current
        .checked_add(output_len)
        .ok_or(FsTransferError::OutputSizeOverflow)?;
    if let Some(limit) = max_output_bytes
        && observed > limit
    {
        return Err(FsTransferError::OutputLimitExceeded { limit, observed });
    }
    Ok(observed)
}

/// 带溢出保护递增已处理块计数。
fn next_chunks<E>(current: u64) -> Result<u64, FsTransferError<E>> {
    current
        .checked_add(1)
        .ok_or(FsTransferError::ChunkCountOverflow)
}

#[cfg(test)]
mod tests {
    use super::{
        FsTransferError, FsTransferOptions, TransferBudgetState, next_chunks, next_input_bytes,
        next_output_bytes,
    };

    #[test]
    fn checked_counters_distinguish_overflow_and_limit() {
        assert!(matches!(next_input_bytes::<()>(0, 4), Ok(4)));
        assert!(matches!(
            next_input_bytes::<()>(u64::MAX, 1),
            Err(FsTransferError::InputSizeOverflow)
        ));
        assert!(matches!(next_output_bytes::<()>(0, 0, Some(0)), Ok(0)));
        assert!(matches!(
            next_output_bytes::<()>(0, 1, Some(0)),
            Err(FsTransferError::OutputLimitExceeded {
                limit: 0,
                observed: 1
            })
        ));
        assert!(matches!(
            next_output_bytes::<()>(u64::MAX, 1, None),
            Err(FsTransferError::OutputSizeOverflow)
        ));
        assert!(matches!(
            next_chunks::<()>(u64::MAX),
            Err(FsTransferError::ChunkCountOverflow)
        ));

        let mut budget = TransferBudgetState::new(Some(10));
        let p1 = budget.preview_chunk::<()>(4, 6).unwrap();
        budget.commit(p1);
        assert!(matches!(
            budget.preview_chunk::<()>(4, 5),
            Err(FsTransferError::OutputLimitExceeded {
                limit: 10,
                observed: 11
            })
        ));
        let stats = budget.finish();
        assert_eq!(stats.input_bytes, 4);
        assert_eq!(stats.output_bytes, 6);
        assert_eq!(stats.chunks, 1);

        let _ = FsTransferOptions::new();
    }
}
