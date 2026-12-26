//! 零后台线程、锁外建连与 checkout 惰性淘汰的有界同步连接池。
//!
//! 彻底取代 `r2d2`：
//! - 池空且 `active + connecting < max_size` 时，先递增 `connecting` 并挂载 RAII 回滚守卫，
//!   随后**立即释放互斥锁并在锁外完成 TCP/AUTH 握手**，不阻塞其他归还或并发建连；
//! - 借出时按 `!is_open()`、`idle_timeout` 与 `max_lifetime` 执行惰性淘汰，无需后台清理线程；
//! - 连接工厂直接返回强类型 [`RedisError`]，彻底消除字符串错误解析；
//! - 所有锁操作均支持锁中毒恢复，断连或淘汰的旧连接一律在释放互斥锁后析构。

use std::{
    ops::{Deref, DerefMut},
    sync::{Condvar, Mutex, PoisonError},
    time::{Duration, Instant},
};

use redis::ConnectionLike;

use crate::error::RedisError;

/// 同步连接工厂抽象：在池锁之外建立底层单机或 Cluster 连接并返回强类型 [`RedisError`]。
pub(crate) trait ConnectionFactory: Send + Sync {
    /// 底层可复用连接类型。
    type Connection: ConnectionLike + Send;

    /// 在池互斥锁外部建立一条新连接。
    fn connect(&self) -> Result<Self::Connection, RedisError>;
}

/// 池中待复用的空闲连接条目，记录创建时间与最近归还时间用于惰性淘汰。
struct IdleEntry<C> {
    /// 底层已建立连接。
    conn: C,
    /// 连接初次建立的单调时间戳。
    created_at: Instant,
    /// 连接最近一次归还入池的单调时间戳。
    last_used_at: Instant,
}

/// 受单个互斥锁保护的同步连接池内部计数与空闲栈。
struct PoolState<C> {
    /// 空闲连接栈（LIFO：优先复用热连接，使冷连接自然触发空闲淘汰）。
    idle: Vec<IdleEntry<C>>,
    /// 当前已借出正在执行命令的连接数。
    active: usize,
    /// 当前正在锁外执行 TCP/AUTH 握手的连接槽位数。
    connecting: usize,
}

/// 有界同步连接池（`Mutex<PoolState> + Condvar`，零后台线程）。
pub(crate) struct SyncPool<F: ConnectionFactory> {
    /// 受互斥锁保护的池状态。
    state: Mutex<PoolState<F::Connection>>,
    /// 连接归还或建连槽位释放时的等待唤醒条件变量。
    condvar: Condvar,
    /// 锁外建连工厂。
    factory: F,
    /// 最大允许的并发连接总数（`idle.len() + active + connecting <= max_size`）。
    max_size: usize,
    /// 池满时获取连接的最长等待时间。
    checkout_timeout: Duration,
    /// 可选空闲连接超时淘汰阈值。
    idle_timeout: Option<Duration>,
    /// 可选单连接最大存活时长淘汰阈值。
    max_lifetime: Option<Duration>,
}

impl<F: ConnectionFactory> SyncPool<F> {
    /// 构造惰性同步连接池；构造阶段不预热任何连接，也不创建后台线程。
    pub(crate) fn new(
        factory: F,
        max_size: usize,
        checkout_timeout: Duration,
        idle_timeout: Option<Duration>,
        max_lifetime: Option<Duration>,
    ) -> Self {
        Self {
            state: Mutex::new(PoolState {
                idle: Vec::with_capacity(max_size.min(8)),
                active: 0,
                connecting: 0,
            }),
            condvar: Condvar::new(),
            factory,
            max_size: max_size.max(1),
            checkout_timeout,
            idle_timeout,
            max_lifetime,
        }
    }

    /// 借出一条可用连接：优先复用健康空闲连接，必要时在锁外建连，池满时在预算内等待。
    pub(crate) fn checkout(&self) -> Result<PooledConn<'_, F>, RedisError> {
        let deadline = Instant::now() + self.checkout_timeout;
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut discarded = Vec::new();

        loop {
            let now = Instant::now();
            // 1. 快路径：弹出空闲连接并惰性淘汰已关闭、超空闲时限或超最大寿命的旧连接。
            while let Some(entry) = state.idle.pop() {
                if !entry.conn.is_open()
                    || is_expired(entry.last_used_at, now, self.idle_timeout)
                    || is_expired(entry.created_at, now, self.max_lifetime)
                {
                    discarded.push(entry.conn);
                    continue;
                }
                state.active += 1;
                drop(state);
                drop(discarded);
                return Ok(PooledConn {
                    pool: self,
                    conn: Some(entry.conn),
                    created_at: entry.created_at,
                    broken: false,
                });
            }

            // 2. 锁外建连路径：仍有槽位时预占 connecting 并立即释放互斥锁执行 TCP/AUTH 握手。
            if state.active + state.connecting < self.max_size {
                state.connecting += 1;
                drop(state);
                drop(discarded);

                // RAII 守卫确保建连失败或 panic 时自动回滚 connecting 计数并唤醒等待线程。
                let mut guard = ConnectingGuard {
                    pool: self,
                    armed: true,
                };
                let conn = self.factory.connect()?;
                let created_at = Instant::now();

                let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                guard.armed = false;
                state.connecting -= 1;
                state.active += 1;
                drop(state);

                return Ok(PooledConn {
                    pool: self,
                    conn: Some(conn),
                    created_at,
                    broken: false,
                });
            }

            // 3. 池满等待路径：在剩余 checkout_timeout 内等待条件变量通知。
            let remaining = deadline.saturating_duration_since(now);
            if remaining.is_zero() {
                drop(state);
                drop(discarded);
                return Err(RedisError::Timeout);
            }
            let (next_state, wait_result) = self
                .condvar
                .wait_timeout(state, remaining)
                .unwrap_or_else(PoisonError::into_inner);
            state = next_state;
            if wait_result.timed_out()
                && state.idle.is_empty()
                && state.active + state.connecting >= self.max_size
            {
                drop(state);
                drop(discarded);
                return Err(RedisError::Timeout);
            }
        }
    }
}

/// 锁外建连期间的 RAII 槽位回滚守卫，防止建连错误或 panic 导致槽位永久泄漏。
struct ConnectingGuard<'a, F: ConnectionFactory> {
    /// 所属连接池引用。
    pool: &'a SyncPool<F>,
    /// 尚未提交转正为 `active` 时为 `true`。
    armed: bool,
}

impl<F: ConnectionFactory> Drop for ConnectingGuard<'_, F> {
    fn drop(&mut self) {
        if self.armed {
            let mut state = self
                .pool
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            state.connecting -= 1;
            self.pool.condvar.notify_one();
        }
    }
}

/// 从同步连接池借出的独占连接句柄；析构时自动归还或淘汰并唤醒等待者。
pub(crate) struct PooledConn<'a, F: ConnectionFactory> {
    /// 所属连接池引用。
    pool: &'a SyncPool<F>,
    /// 当前独占持有的底层连接。
    conn: Option<F::Connection>,
    /// 该连接最初建立的单调时间戳。
    created_at: Instant,
    /// 命令失败或协议失步后置为 `true`，归还时直接丢弃。
    broken: bool,
}

impl<F: ConnectionFactory> PooledConn<'_, F> {
    /// 将当前连接标记为不可复用，析构时直接淘汰而不再放回空闲栈。
    pub(crate) fn mark_broken(&mut self) {
        self.broken = true;
    }
}

impl<F: ConnectionFactory> Deref for PooledConn<'_, F> {
    type Target = F::Connection;

    fn deref(&self) -> &Self::Target {
        self.conn
            .as_ref()
            .expect("PooledConn 仅在 Drop 时移出底层连接")
    }
}

impl<F: ConnectionFactory> DerefMut for PooledConn<'_, F> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.conn
            .as_mut()
            .expect("PooledConn 仅在 Drop 时移出底层连接")
    }
}

impl<F: ConnectionFactory> Drop for PooledConn<'_, F> {
    fn drop(&mut self) {
        let Some(conn) = self.conn.take() else {
            return;
        };
        let now = Instant::now();
        let reusable = !self.broken
            && conn.is_open()
            && !is_expired(self.created_at, now, self.pool.max_lifetime);
        let mut discarded = None;
        {
            let mut state = self
                .pool
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            state.active -= 1;
            if reusable {
                state.idle.push(IdleEntry {
                    conn,
                    created_at: self.created_at,
                    last_used_at: now,
                });
            } else {
                discarded = Some(conn);
            }
            self.pool.condvar.notify_one();
        }
        // 在释放池互斥锁之后再关闭废弃连接，避免 socket 析构拉长锁持有时间。
        drop(discarded);
    }
}

/// 判断给定时间戳相对 `now` 是否已达到或超过可选过期阈值。
fn is_expired(since: Instant, now: Instant, limit: Option<Duration>) -> bool {
    limit.is_some_and(|max| now.saturating_duration_since(since) >= max)
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Arc, Barrier,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
        thread,
        time::Duration,
    };

    use redis::{ConnectionLike, RedisResult, Value};

    use super::{ConnectionFactory, SyncPool};
    use crate::error::{RedisError, RedisTransportErrorKind};

    struct FakeConn {
        id: usize,
        open: Arc<AtomicBool>,
    }

    impl ConnectionLike for FakeConn {
        fn req_packed_command(&mut self, _cmd: &[u8]) -> RedisResult<Value> {
            Ok(Value::Okay)
        }

        fn req_packed_commands(
            &mut self,
            _cmd: &[u8],
            _offset: usize,
            _count: usize,
        ) -> RedisResult<Vec<Value>> {
            Ok(Vec::new())
        }

        fn get_db(&self) -> i64 {
            0
        }

        fn check_connection(&mut self) -> bool {
            self.is_open()
        }

        fn is_open(&self) -> bool {
            self.open.load(Ordering::Acquire)
        }
    }

    struct FakeFactory {
        next_id: AtomicUsize,
        fail: AtomicBool,
        delay: Duration,
        in_flight: AtomicUsize,
        peak_in_flight: AtomicUsize,
        last_open: std::sync::Mutex<Option<Arc<AtomicBool>>>,
    }

    impl FakeFactory {
        fn new(delay: Duration) -> Self {
            Self {
                next_id: AtomicUsize::new(1),
                fail: AtomicBool::new(false),
                delay,
                in_flight: AtomicUsize::new(0),
                peak_in_flight: AtomicUsize::new(0),
                last_open: std::sync::Mutex::new(None),
            }
        }
    }

    impl ConnectionFactory for Arc<FakeFactory> {
        type Connection = FakeConn;

        fn connect(&self) -> Result<Self::Connection, RedisError> {
            let active = self.in_flight.fetch_add(1, Ordering::AcqRel) + 1;
            self.peak_in_flight.fetch_max(active, Ordering::AcqRel);
            if !self.delay.is_zero() {
                thread::sleep(self.delay);
            }
            self.in_flight.fetch_sub(1, Ordering::AcqRel);
            if self.fail.load(Ordering::Acquire) {
                return Err(RedisError::Transport(RedisTransportErrorKind::Connection));
            }
            let open = Arc::new(AtomicBool::new(true));
            *self.last_open.lock().unwrap() = Some(Arc::clone(&open));
            Ok(FakeConn {
                id: self.next_id.fetch_add(1, Ordering::AcqRel),
                open,
            })
        }
    }

    #[test]
    fn connects_concurrently_outside_lock_and_respects_max_size_timeout() {
        let factory = Arc::new(FakeFactory::new(Duration::from_millis(40)));
        let pool = Arc::new(SyncPool::new(
            Arc::clone(&factory),
            2,
            Duration::from_millis(30),
            None,
            None,
        ));
        let barrier = Arc::new(Barrier::new(2));

        let mut handles = Vec::new();
        for _ in 0..2 {
            let pool = Arc::clone(&pool);
            let barrier = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                barrier.wait();
                let conn = pool.checkout().unwrap();
                thread::sleep(Duration::from_millis(60));
                conn.id
            }));
        }

        // 等 2 个线程都在锁外建连或持有连接时，第 3 个 checkout 必然触发超时。
        thread::sleep(Duration::from_millis(20));
        assert!(matches!(pool.checkout(), Err(RedisError::Timeout)));

        let ids: Vec<usize> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(ids.len(), 2);
        // 两条连接应当并发执行锁外握手。
        assert_eq!(factory.peak_in_flight.load(Ordering::Acquire), 2);
    }

    #[test]
    fn lazy_evicts_closed_idle_and_expired_connections_and_rolls_back_on_error() {
        let factory = Arc::new(FakeFactory::new(Duration::ZERO));
        let pool = SyncPool::new(
            Arc::clone(&factory),
            1,
            Duration::from_millis(50),
            Some(Duration::from_millis(25)),
            Some(Duration::from_millis(60)),
        );

        // 1. 建连失败后立即回滚 connecting 槽位，后续重试不受影响。
        factory.fail.store(true, Ordering::Release);
        assert_eq!(
            pool.checkout().err(),
            Some(RedisError::Transport(RedisTransportErrorKind::Connection))
        );
        factory.fail.store(false, Ordering::Release);

        // 2. 正常借出并归还，短时间内复用同一连接 id=1。
        let first_id = { pool.checkout().unwrap().id };
        assert_eq!(first_id, 1);
        assert_eq!(pool.checkout().unwrap().id, 1);

        // 3. 标记连接关闭后，checkout 惰性淘汰并新建 id=2。
        factory
            .last_open
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .store(false, Ordering::Release);
        let second_id = { pool.checkout().unwrap().id };
        assert_eq!(second_id, 2);

        // 4. 超过 idle_timeout 后，checkout 惰性淘汰并新建 id=3。
        thread::sleep(Duration::from_millis(35));
        let third_id = { pool.checkout().unwrap().id };
        assert_eq!(third_id, 3);

        // 5. 标记 broken 后归还直接淘汰，下次新建 id=4。
        {
            let mut conn = pool.checkout().unwrap();
            assert_eq!(conn.id, 3);
            conn.mark_broken();
        }
        assert_eq!(pool.checkout().unwrap().id, 4);
    }
}
