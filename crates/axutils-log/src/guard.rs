//! 异步日志写入线程的刷盘守卫。

use std::fmt;

use tracing_appender::non_blocking::WorkerGuard;

/// 非阻塞日志写入线程的生命周期守卫。
///
/// 通过 `tracing_appender::non_blocking` 创建的控制台或滚动文件写入器会在后台线程异步
/// 落盘。调用方必须在期望保留日志的整个生命周期内持有本守卫；释放（`Drop`）守卫时会等待
/// 后台线程完成已提交日志的刷盘并安全退出。
#[must_use = "必须持有 LogGuard，释放它时才会刷盘并关闭异步日志写入线程"]
pub struct LogGuard {
    /// 持有的全部后台非阻塞写入守卫；按添加顺序在析构时逐个刷盘关闭。
    workers: Vec<WorkerGuard>,
}

impl LogGuard {
    /// 创建管理一组后台写入守卫的 `LogGuard`。
    pub(crate) fn new(workers: Vec<WorkerGuard>) -> Self {
        Self { workers }
    }

    /// 返回当前守卫托管的后台异步写入线程数量。
    pub fn worker_count(&self) -> usize {
        self.workers.len()
    }
}

impl fmt::Debug for LogGuard {
    /// 仅输出托管的后台写入线程数量，不暴露内部写入器细节。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LogGuard")
            .field("worker_count", &self.workers.len())
            .finish()
    }
}
