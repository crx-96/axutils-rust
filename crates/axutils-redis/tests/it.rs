//! `axutils-redis` 单一集成测试入口。
//!
//! 覆盖全部正交 feature 组合：配置/零化/脱敏、同步 48 类命令与自研无 `r2d2` 连接池、
//! 异步 48 类命令与锁外单飞握手/有界并发事务池、多端口 `RespClusterMock`（含慢握手、
//! 取消接手、`-MOVED`/`-ASK` 与跨槽预检）、单锁 `BinaryHeap` 失效队列、`GlobalCell`
//! 隔离以及 `tracing` 脱敏事件。

use std::{error::Error as _, time::Duration};

use axutils_core::{
    error::{ErrorCategory, ErrorMeta},
    secret::ZeroizeOnDrop,
};
use axutils_redis::{RedisConfig, RedisError, RedisTransportErrorKind};

#[test]
fn config_limits_redaction_and_zeroize_on_drop_work_without_network() {
    fn assert_zeroize<T: ZeroizeOnDrop>() {}
    assert_zeroize::<RedisConfig>();

    let config = RedisConfig::single("redis://user:top-secret-pw@127.0.0.1:6379/0")
        .unwrap()
        .with_pool_size(8)
        .unwrap()
        .with_connection_timeout(Duration::from_secs(5))
        .unwrap()
        .with_pool_checkout_timeout(Duration::from_secs(5))
        .unwrap()
        .with_response_timeout(Duration::from_secs(30))
        .unwrap()
        .with_idle_timeout(Some(Duration::from_secs(60)))
        .unwrap()
        .with_max_lifetime(Some(Duration::from_secs(120)))
        .unwrap()
        .with_max_key_bytes(16 * 1024)
        .unwrap()
        .with_max_value_bytes(64 * 1024 * 1024)
        .unwrap()
        .with_max_batch_items(16_384)
        .unwrap()
        .with_max_batch_bytes(256 * 1024 * 1024)
        .unwrap()
        .with_max_response_bytes(256 * 1024 * 1024)
        .unwrap()
        .with_max_collection_items(65_536)
        .unwrap()
        .with_max_transaction_commands(1_024)
        .unwrap()
        .with_max_transaction_bytes(256 * 1024 * 1024)
        .unwrap();

    let debug = format!("{config:?}");
    assert!(debug.contains("[REDACTED]"));
    assert!(!debug.contains("127.0.0.1"));
    assert!(!debug.contains("top-secret-pw"));
    assert!(!debug.contains("user"));
    assert!(!config.is_cluster());

    assert_eq!(
        config.clone().with_pool_size(0).unwrap_err(),
        RedisError::InvalidConfig { field: "pool_size" }
    );
    assert_eq!(
        config.clone().with_pool_size(65).unwrap_err(),
        RedisError::InvalidConfig { field: "pool_size" }
    );
    assert_eq!(
        config.with_max_key_bytes(0).unwrap_err(),
        RedisError::InvalidConfig {
            field: "max_key_bytes"
        }
    );
}

#[test]
fn error_meta_contract_and_source_redaction_hold() {
    let err = RedisError::Transport(RedisTransportErrorKind::Authentication);
    assert_eq!(err.category(), ErrorCategory::Auth);
    assert_eq!(err.error_code(), "redis_transport_authentication");
    assert!(!err.is_retryable());
    assert!(!err.is_timeout());
    assert!(err.source().is_none());

    let timeout = RedisError::Timeout;
    assert_eq!(timeout.category(), ErrorCategory::Timeout);
    assert!(timeout.is_retryable());
    assert!(timeout.is_timeout());
    assert!(timeout.source().is_none());

    let runtime_req = RedisError::RuntimeRequired;
    assert_eq!(runtime_req.category(), ErrorCategory::Unavailable);
    assert!(!runtime_req.is_retryable());
}

#[cfg(any(feature = "sync", feature = "async"))]
mod mock_helpers {
    use std::{
        collections::{BTreeMap, HashMap, VecDeque},
        sync::{Arc, Mutex},
    };

    use axutils_testkit::redis::{RespMockServer, encode_bulk};

    /// 内存 Hash 键值对列表别名。
    type HashFieldValues = Vec<(Vec<u8>, Vec<u8>)>;

    /// 支持全部 48 类命令、单机 `MULTI/EXEC` 与锁 Lua 脚本的内存 RESP2 状态机。
    #[derive(Default)]
    pub(super) struct InMemoryRespState {
        strings: HashMap<Vec<u8>, Vec<u8>>,
        ttls_ms: HashMap<Vec<u8>, i64>,
        hashes: HashMap<Vec<u8>, HashFieldValues>,
        lists: HashMap<Vec<u8>, VecDeque<Vec<u8>>>,
        sets: HashMap<Vec<u8>, Vec<Vec<u8>>>,
        in_tx: bool,
        tx_queue: Vec<Vec<Vec<u8>>>,
    }

    impl InMemoryRespState {
        fn handle_command(&mut self, args: &[Vec<u8>]) -> Vec<u8> {
            let cmd = String::from_utf8_lossy(&args[0]).to_ascii_uppercase();
            if cmd == "MULTI" {
                self.in_tx = true;
                self.tx_queue.clear();
                return b"+OK\r\n".to_vec();
            }
            if cmd == "EXEC" {
                self.in_tx = false;
                let queued = std::mem::take(&mut self.tx_queue);
                let mut out = format!("*{}\r\n", queued.len()).into_bytes();
                for sub in queued {
                    out.extend_from_slice(&self.execute_single(&sub));
                }
                return out;
            }
            if self.in_tx {
                self.tx_queue.push(args.to_vec());
                return b"+QUEUED\r\n".to_vec();
            }
            self.execute_single(args)
        }

        fn execute_single(&mut self, args: &[Vec<u8>]) -> Vec<u8> {
            let cmd = String::from_utf8_lossy(&args[0]).to_ascii_uppercase();
            match cmd.as_str() {
                "PING" => b"+PONG\r\n".to_vec(),
                "CLIENT" | "HELLO" | "AUTH" | "SELECT" => b"+OK\r\n".to_vec(),
                "GET" => match self.strings.get(&args[1]) {
                    Some(v) => encode_bulk(v),
                    None => b"$-1\r\n".to_vec(),
                },
                "SET" => {
                    let key = args[1].clone();
                    let val = args[2].clone();
                    let mut nx = false;
                    let mut px: Option<i64> = None;
                    let mut i = 3;
                    while i < args.len() {
                        let opt = String::from_utf8_lossy(&args[i]).to_ascii_uppercase();
                        if opt == "NX" {
                            nx = true;
                            i += 1;
                        } else if opt == "PX" && i + 1 < args.len() {
                            px = String::from_utf8_lossy(&args[i + 1]).parse().ok();
                            i += 2;
                        } else {
                            i += 1;
                        }
                    }
                    if nx && self.strings.contains_key(&key) {
                        return b"$-1\r\n".to_vec();
                    }
                    self.strings.insert(key.clone(), val);
                    if let Some(ms) = px {
                        self.ttls_ms.insert(key, ms);
                    } else {
                        self.ttls_ms.remove(&key);
                    }
                    b"+OK\r\n".to_vec()
                }
                "DEL" => {
                    let mut removed = 0_u64;
                    for key in &args[1..] {
                        let mut hit = false;
                        hit |= self.strings.remove(key).is_some();
                        hit |= self.hashes.remove(key).is_some();
                        hit |= self.lists.remove(key).is_some();
                        hit |= self.sets.remove(key).is_some();
                        self.ttls_ms.remove(key);
                        if hit {
                            removed += 1;
                        }
                    }
                    format!(":{removed}\r\n").into_bytes()
                }
                "EXISTS" => {
                    let key = &args[1];
                    let found = self.strings.contains_key(key)
                        || self.hashes.contains_key(key)
                        || self.lists.contains_key(key)
                        || self.sets.contains_key(key);
                    format!(":{}\r\n", i32::from(found)).into_bytes()
                }
                "MGET" => {
                    let mut out = format!("*{}\r\n", args.len() - 1).into_bytes();
                    for key in &args[1..] {
                        match self.strings.get(key) {
                            Some(v) => out.extend_from_slice(&encode_bulk(v)),
                            None => out.extend_from_slice(b"$-1\r\n"),
                        }
                    }
                    out
                }
                "MSET" => {
                    for pair in args[1..].as_chunks::<2>().0 {
                        self.strings.insert(pair[0].clone(), pair[1].clone());
                    }
                    b"+OK\r\n".to_vec()
                }
                "HSET" => {
                    let entry = self.hashes.entry(args[1].clone()).or_default();
                    let mut added = 0_u64;
                    for pair in args[2..].as_chunks::<2>().0 {
                        if let Some(existing) = entry.iter_mut().find(|(f, _)| f == &pair[0]) {
                            existing.1 = pair[1].clone();
                        } else {
                            entry.push((pair[0].clone(), pair[1].clone()));
                            added += 1;
                        }
                    }
                    format!(":{added}\r\n").into_bytes()
                }
                "HGET" => {
                    let found = self
                        .hashes
                        .get(&args[1])
                        .and_then(|list| list.iter().find(|(f, _)| f == &args[2]))
                        .map(|(_, v)| v.as_slice());
                    match found {
                        Some(v) => encode_bulk(v),
                        None => b"$-1\r\n".to_vec(),
                    }
                }
                "HMGET" => {
                    let fields = &args[2..];
                    let mut out = format!("*{}\r\n", fields.len()).into_bytes();
                    for field in fields {
                        let found = self
                            .hashes
                            .get(&args[1])
                            .and_then(|list| list.iter().find(|(f, _)| f == field))
                            .map(|(_, v)| v.as_slice());
                        match found {
                            Some(v) => out.extend_from_slice(&encode_bulk(v)),
                            None => out.extend_from_slice(b"$-1\r\n"),
                        }
                    }
                    out
                }
                "HGETALL" => {
                    let list = self.hashes.get(&args[1]).cloned().unwrap_or_default();
                    let mut out = format!("*{}\r\n", list.len() * 2).into_bytes();
                    for (f, v) in list {
                        out.extend_from_slice(&encode_bulk(&f));
                        out.extend_from_slice(&encode_bulk(&v));
                    }
                    out
                }
                "HDEL" => {
                    let removed = self
                        .hashes
                        .get_mut(&args[1])
                        .map(|list| {
                            let before = list.len();
                            list.retain(|(f, _)| f != &args[2]);
                            before - list.len()
                        })
                        .unwrap_or(0);
                    format!(":{removed}\r\n").into_bytes()
                }
                "HEXISTS" => {
                    let exists = self
                        .hashes
                        .get(&args[1])
                        .is_some_and(|list| list.iter().any(|(f, _)| f == &args[2]));
                    format!(":{}\r\n", i32::from(exists)).into_bytes()
                }
                "HLEN" => {
                    let len = self.hashes.get(&args[1]).map_or(0, Vec::len);
                    format!(":{len}\r\n").into_bytes()
                }
                "EXPIRE" => {
                    let secs: i64 = String::from_utf8_lossy(&args[2]).parse().unwrap_or(0);
                    if self.strings.contains_key(&args[1]) {
                        self.ttls_ms.insert(args[1].clone(), secs * 1000);
                        b":1\r\n".to_vec()
                    } else {
                        b":0\r\n".to_vec()
                    }
                }
                "PEXPIRE" => {
                    let ms: i64 = String::from_utf8_lossy(&args[2]).parse().unwrap_or(0);
                    if self.strings.contains_key(&args[1]) {
                        self.ttls_ms.insert(args[1].clone(), ms);
                        b":1\r\n".to_vec()
                    } else {
                        b":0\r\n".to_vec()
                    }
                }
                "PERSIST" => {
                    if self.ttls_ms.remove(&args[1]).is_some() {
                        b":1\r\n".to_vec()
                    } else {
                        b":0\r\n".to_vec()
                    }
                }
                "TTL" => {
                    if !self.strings.contains_key(&args[1]) {
                        b":-2\r\n".to_vec()
                    } else if let Some(&ms) = self.ttls_ms.get(&args[1]) {
                        format!(":{}\r\n", ms / 1000).into_bytes()
                    } else {
                        b":-1\r\n".to_vec()
                    }
                }
                "PTTL" => {
                    if !self.strings.contains_key(&args[1]) {
                        b":-2\r\n".to_vec()
                    } else if let Some(&ms) = self.ttls_ms.get(&args[1]) {
                        format!(":{ms}\r\n").into_bytes()
                    } else {
                        b":-1\r\n".to_vec()
                    }
                }
                "INCRBY" | "DECRBY" => {
                    let delta: i64 = String::from_utf8_lossy(&args[2]).parse().unwrap_or(0);
                    let signed_delta = if cmd == "INCRBY" { delta } else { -delta };
                    let current: i64 = self
                        .strings
                        .get(&args[1])
                        .and_then(|v| String::from_utf8_lossy(v).parse().ok())
                        .unwrap_or(0);
                    let next = current + signed_delta;
                    self.strings
                        .insert(args[1].clone(), next.to_string().into_bytes());
                    format!(":{next}\r\n").into_bytes()
                }
                "LPUSH" => {
                    let list = self.lists.entry(args[1].clone()).or_default();
                    list.push_front(args[2].clone());
                    format!(":{}\r\n", list.len()).into_bytes()
                }
                "RPUSH" => {
                    let list = self.lists.entry(args[1].clone()).or_default();
                    list.push_back(args[2].clone());
                    format!(":{}\r\n", list.len()).into_bytes()
                }
                "LPOP" => match self.lists.get_mut(&args[1]).and_then(VecDeque::pop_front) {
                    Some(v) => encode_bulk(&v),
                    None => b"$-1\r\n".to_vec(),
                },
                "RPOP" => match self.lists.get_mut(&args[1]).and_then(VecDeque::pop_back) {
                    Some(v) => encode_bulk(&v),
                    None => b"$-1\r\n".to_vec(),
                },
                "LRANGE" => {
                    let list = self.lists.get(&args[1]).cloned().unwrap_or_default();
                    let len = list.len() as isize;
                    let mut start: isize = String::from_utf8_lossy(&args[2]).parse().unwrap_or(0);
                    let mut stop: isize = String::from_utf8_lossy(&args[3]).parse().unwrap_or(-1);
                    if start < 0 {
                        start = (len + start).max(0);
                    }
                    if stop < 0 {
                        stop += len;
                    }
                    let items: Vec<Vec<u8>> = if len == 0 || start > stop || start >= len {
                        Vec::new()
                    } else {
                        let end = (stop as usize).min(list.len() - 1);
                        list.iter()
                            .skip(start as usize)
                            .take(end - start as usize + 1)
                            .cloned()
                            .collect()
                    };
                    let mut out = format!("*{}\r\n", items.len()).into_bytes();
                    for item in items {
                        out.extend_from_slice(&encode_bulk(&item));
                    }
                    out
                }
                "SADD" => {
                    let set = self.sets.entry(args[1].clone()).or_default();
                    if set.contains(&args[2]) {
                        b":0\r\n".to_vec()
                    } else {
                        set.push(args[2].clone());
                        b":1\r\n".to_vec()
                    }
                }
                "SREM" => {
                    let removed = self
                        .sets
                        .get_mut(&args[1])
                        .map(|set| {
                            let before = set.len();
                            set.retain(|m| m != &args[2]);
                            before - set.len()
                        })
                        .unwrap_or(0);
                    format!(":{removed}\r\n").into_bytes()
                }
                "SISMEMBER" => {
                    let found = self
                        .sets
                        .get(&args[1])
                        .is_some_and(|set| set.contains(&args[2]));
                    format!(":{}\r\n", i32::from(found)).into_bytes()
                }
                "SMEMBERS" => {
                    let set = self.sets.get(&args[1]).cloned().unwrap_or_default();
                    let mut out = format!("*{}\r\n", set.len()).into_bytes();
                    for member in set {
                        out.extend_from_slice(&encode_bulk(&member));
                    }
                    out
                }
                "EVAL" => {
                    // 支持锁释放与续租 Lua 脚本（根据脚本是否包含 PEXPIRE 区分）。
                    let script = String::from_utf8_lossy(&args[1]);
                    let key = &args[3];
                    let token = &args[4];
                    if self.strings.get(key).is_some_and(|v| v == token) {
                        if script.contains("PEXPIRE") {
                            let ms: i64 = String::from_utf8_lossy(&args[5]).parse().unwrap_or(0);
                            self.ttls_ms.insert(key.clone(), ms);
                            b":1\r\n".to_vec()
                        } else {
                            self.strings.remove(key);
                            self.ttls_ms.remove(key);
                            b":1\r\n".to_vec()
                        }
                    } else {
                        b":0\r\n".to_vec()
                    }
                }
                _ => b"-ERR unsupported command\r\n".to_vec(),
            }
        }
    }

    /// 启动带完整内存状态机的单机 RESP2 测试服务。
    pub(super) fn start_stateful_server() -> (RespMockServer, Arc<Mutex<InMemoryRespState>>) {
        let state = Arc::new(Mutex::new(InMemoryRespState::default()));
        let state_ref = Arc::clone(&state);
        let server = RespMockServer::start_raw(move |args| {
            let mut guard = state_ref.lock().unwrap();
            Some(guard.handle_command(args))
        });
        (server, state)
    }

    /// 测试用结构化 MessagePack 业务载荷。
    #[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    pub(super) struct SampleRecord {
        pub(super) id: u64,
        pub(super) label: String,
        pub(super) meta: BTreeMap<String, i32>,
    }
}

#[cfg(feature = "sync")]
mod sync_tests {
    use std::{collections::BTreeMap, thread, time::Duration};

    use axutils_redis::{RedisClient, RedisConfig, RedisError, RedisTransportErrorKind};
    use axutils_testkit::redis::{RespMockServer, encode_bulk};
    use serde::{Serialize, Serializer, ser::Error as _};

    use super::mock_helpers::{SampleRecord, start_stateful_server};

    fn test_client(url: &str) -> RedisClient {
        RedisClient::new(
            RedisConfig::single(url)
                .unwrap()
                .with_pool_size(4)
                .unwrap()
                .with_connection_timeout(Duration::from_secs(2))
                .unwrap()
                .with_pool_checkout_timeout(Duration::from_secs(2))
                .unwrap()
                .with_response_timeout(Duration::from_secs(2))
                .unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn sync_client_covers_all_48_commands_transactions_and_locks() {
        let (server, _state) = start_stateful_server();
        let client = test_client(&server.url());
        assert!(!client.is_cluster());
        assert!(format!("{client:?}").contains("[REDACTED]"));

        // 1. PING
        assert_eq!(client.ping().unwrap(), "PONG");

        // 2. Strings (10) + Lock (1)
        let rec = SampleRecord {
            id: 7,
            label: "sync-ok".to_owned(),
            meta: BTreeMap::from([("a".to_owned(), 1)]),
        };
        assert_eq!(client.get::<_, SampleRecord>("missing").unwrap(), None);
        assert_eq!(client.get_bytes("missing").unwrap(), None);
        client.set("k:typed", &rec).unwrap();
        assert_eq!(client.get::<_, SampleRecord>("k:typed").unwrap(), Some(rec));

        client.set_bytes("k:raw", b"\x00\xffbin").unwrap();
        assert_eq!(
            client.get_bytes("k:raw").unwrap(),
            Some(b"\x00\xffbin".to_vec())
        );

        client
            .set_with_expiry("k:exp", 99_u32, Duration::from_secs(10))
            .unwrap();
        assert_eq!(client.get::<_, u32>("k:exp").unwrap(), Some(99));
        assert!(client.pttl("k:exp").unwrap() > 0);

        client
            .set_bytes_with_expiry("k:raw_exp", b"v", Duration::from_millis(2500))
            .unwrap();
        assert_eq!(client.pttl("k:raw_exp").unwrap(), 2500);

        assert!(client.set_nx("k:nx", "first").unwrap());
        assert!(!client.set_nx("k:nx", "second").unwrap());
        assert!(
            client
                .set_nx_with_expiry("k:nx_exp", 1_u8, Duration::from_secs(5))
                .unwrap()
        );
        assert!(
            !client
                .set_nx_with_expiry("k:nx_exp", 2_u8, Duration::from_secs(5))
                .unwrap()
        );
        assert!(client.set_bytes_nx("k:bnx", b"1").unwrap());
        assert!(!client.set_bytes_nx("k:bnx", b"2").unwrap());
        assert!(
            client
                .set_bytes_nx_with_expiry("k:bnx_exp", b"1", Duration::from_secs(3))
                .unwrap()
        );
        assert!(
            !client
                .set_bytes_nx_with_expiry("k:bnx_exp", b"2", Duration::from_secs(3))
                .unwrap()
        );

        // Lock acquire, contention, renew, release, idempotence & Debug redaction
        let mut guard = client
            .try_lock("lock:secret-resource", Duration::from_secs(10))
            .unwrap()
            .expect("首次抢锁应成功");
        assert!(guard.is_active());
        assert_eq!(guard.ttl(), Duration::from_secs(10));
        let guard_dbg = format!("{guard:?}");
        assert!(!guard_dbg.contains("secret-resource"));
        assert!(
            client
                .try_lock("lock:secret-resource", Duration::from_secs(10))
                .unwrap()
                .is_none()
        );
        assert_eq!(
            guard.renew(Duration::ZERO),
            Err(RedisError::InvalidConfig { field: "ttl" })
        );
        assert!(guard.renew(Duration::from_secs(20)).unwrap());
        assert_eq!(guard.ttl(), Duration::from_secs(20));
        assert!(guard.release().unwrap());
        assert!(!guard.is_active());
        assert!(!guard.release().unwrap());
        assert!(!guard.renew(Duration::from_secs(5)).unwrap());

        // 3. Keys & Multi-key (7)
        assert!(client.exists("k:raw").unwrap());
        assert_eq!(client.delete("k:raw").unwrap(), 1);
        assert!(!client.exists("k:raw").unwrap());
        assert_eq!(client.delete_many(std::iter::empty::<&str>()).unwrap(), 0);
        assert_eq!(
            client.mget::<_, &str, u8>(std::iter::empty()).unwrap(),
            Vec::new()
        );
        assert_eq!(
            client.mget_bytes(std::iter::empty::<&str>()).unwrap(),
            Vec::new()
        );
        client.mset(std::iter::empty::<(&str, u8)>()).unwrap();
        client
            .mset_bytes(std::iter::empty::<(&str, &[u8])>())
            .unwrap();

        client.mset([("m1", 10_u32), ("m2", 20_u32)]).unwrap();
        assert_eq!(
            client.mget::<_, _, u32>(["m1", "missing", "m2"]).unwrap(),
            vec![Some(10), None, Some(20)]
        );
        client
            .mset_bytes([("mb1", b"aa".as_slice()), ("mb2", b"bb".as_slice())])
            .unwrap();
        assert_eq!(
            client.mget_bytes(["mb1", "mb2"]).unwrap(),
            vec![Some(b"aa".to_vec()), Some(b"bb".to_vec())]
        );
        assert_eq!(client.delete_many(["m1", "m2", "mb1", "mb2"]).unwrap(), 4);

        // 4. Hashes (11)
        assert_eq!(client.hset("h:1", "f1", "v1").unwrap(), 1);
        assert_eq!(client.hset_bytes("h:1", "f2", b"raw").unwrap(), 1);
        assert_eq!(
            client.hget::<_, _, String>("h:1", "f1").unwrap(),
            Some("v1".to_owned())
        );
        assert_eq!(
            client.hget_bytes("h:1", "f2").unwrap(),
            Some(b"raw".to_vec())
        );
        assert!(client.hexists("h:1", "f1").unwrap());
        assert_eq!(client.hlen("h:1").unwrap(), 2);
        assert_eq!(client.hdel("h:1", "f2").unwrap(), 1);
        assert_eq!(
            client
                .hset_many("h:1", [("f3", "v3"), ("f4", "v4")])
                .unwrap(),
            2
        );
        assert_eq!(
            client
                .hset_many("h:1", std::iter::empty::<(&str, u8)>())
                .unwrap(),
            0
        );
        let all_typed: Vec<(Vec<u8>, String)> = client.hgetall("h:1").unwrap();
        assert_eq!(all_typed.len(), 3);
        assert_eq!(
            client
                .hset_many_bytes("h:raw", [("a", b"1".as_slice()), ("b", b"2".as_slice())])
                .unwrap(),
            2
        );
        assert_eq!(
            client
                .hset_many_bytes("h:raw", std::iter::empty::<(&str, &[u8])>())
                .unwrap(),
            0
        );
        assert_eq!(client.hgetall_bytes("h:raw").unwrap().len(), 2);

        // 5. TTL, Counters, Lists, Sets (18)
        client.set_bytes("t:1", b"v").unwrap();
        assert!(client.expire("t:1", Duration::from_secs(30)).unwrap());
        assert_eq!(client.ttl("t:1").unwrap(), 30);
        assert!(client.pexpire("t:1", Duration::from_millis(1234)).unwrap());
        assert_eq!(client.pttl("t:1").unwrap(), 1234);
        assert!(client.persist("t:1").unwrap());
        assert_eq!(client.ttl("t:1").unwrap(), -1);

        assert_eq!(client.incr("cnt").unwrap(), 1);
        assert_eq!(client.incr_by("cnt", 5).unwrap(), 6);
        assert_eq!(client.decr("cnt").unwrap(), 5);
        assert_eq!(client.decr_by("cnt", 3).unwrap(), 2);

        assert_eq!(client.lpush("list", "b").unwrap(), 1);
        assert_eq!(client.lpush("list", "a").unwrap(), 2);
        assert_eq!(client.rpush("list", "c").unwrap(), 3);
        assert_eq!(
            client.lrange::<_, String>("list", 0, -1).unwrap(),
            vec!["a", "b", "c"]
        );
        assert_eq!(
            client.lpop::<_, String>("list").unwrap(),
            Some("a".to_owned())
        );
        assert_eq!(
            client.rpop::<_, String>("list").unwrap(),
            Some("c".to_owned())
        );

        assert_eq!(client.sadd("set", 1_u32).unwrap(), 1);
        assert_eq!(client.sadd("set", 2_u32).unwrap(), 1);
        assert!(client.sismember("set", 1_u32).unwrap());
        assert_eq!(client.smembers::<_, u32>("set").unwrap().len(), 2);
        assert_eq!(client.srem("set", 1_u32).unwrap(), 1);
        assert!(!client.sismember("set", 1_u32).unwrap());

        // 6. Transaction
        client.transaction(|_| Ok(())).unwrap();
        client
            .transaction(|tx| {
                tx.set("tx:1", 111_u32)?;
                tx.set_with_expiry("tx:2", 222_u32, Duration::from_secs(5))?;
                tx.set_bytes("tx:3", b"raw")?;
                tx.set_bytes_with_expiry("tx:4", b"raw2", Duration::from_secs(5))?;
                tx.hset("tx:h", "f1", "val")?;
                tx.hset_bytes("tx:h", "f2", b"raw")?;
                tx.hdel("tx:h", "f2")?;
                tx.expire("tx:1", Duration::from_secs(10))?;
                tx.persist("tx:1")?;
                tx.delete("tx:4")
            })
            .unwrap();
        assert_eq!(client.get::<_, u32>("tx:1").unwrap(), Some(111));
        assert_eq!(client.get_bytes("tx:4").unwrap(), None);

        // 单线程串行复用同一同步池连接，验证零额外建连。
        assert_eq!(server.connection_count(), 1);
    }

    #[test]
    fn sync_pool_lazy_evicts_idle_and_broken_connections_and_enforces_budgets() {
        let server = RespMockServer::start(|args| match args[0].as_str() {
            "PING" => Some(b"+PONG\r\n".to_vec()),
            "GET" if args.get(1).map(String::as_str) == Some("drop") => None,
            "GET" if args.get(1).map(String::as_str) == Some("big") => {
                Some(encode_bulk(&[b'x'; 64]))
            }
            "GET" if args.get(1).map(String::as_str) == Some("bad_msgpack") => {
                Some(encode_bulk(&[0xc1]))
            }
            "HGETALL" if args.get(1).map(String::as_str) == Some("bad_shape") => {
                Some(b"*1\r\n$1\r\na\r\n".to_vec())
            }
            "HGETALL" if args.get(1).map(String::as_str) == Some("empty_field") => {
                Some(b"*2\r\n$0\r\n\r\n$1\r\nv\r\n".to_vec())
            }
            "HGETALL" if args.get(1).map(String::as_str) == Some("too_many") => Some(
                b"*6\r\n$1\r\na\r\n$1\r\n1\r\n$1\r\nb\r\n$1\r\n2\r\n$1\r\nc\r\n$1\r\n3\r\n"
                    .to_vec(),
            ),
            "EVAL" => Some(b":99\r\n".to_vec()),
            "SET" => Some(b"+OK\r\n".to_vec()),
            _ => Some(b"-ERR boom\r\n".to_vec()),
        });

        let client = RedisClient::new(
            RedisConfig::single(server.url())
                .unwrap()
                .with_pool_size(1)
                .unwrap()
                .with_idle_timeout(Some(Duration::from_millis(30)))
                .unwrap()
                .with_max_value_bytes(8)
                .unwrap()
                .with_max_batch_items(2)
                .unwrap()
                .with_max_batch_bytes(16)
                .unwrap()
                .with_max_response_bytes(16)
                .unwrap()
                .with_max_collection_items(2)
                .unwrap(),
        )
        .unwrap();

        assert_eq!(client.ping().unwrap(), "PONG");
        assert_eq!(server.connection_count(), 1);
        // 超过 idle_timeout 后 checkout 惰性淘汰并重建第 2 条连接。
        thread::sleep(Duration::from_millis(45));
        assert_eq!(client.ping().unwrap(), "PONG");
        assert_eq!(server.connection_count(), 2);

        // 服务端关闭连接 -> 标记 broken 淘汰，下一次建第 3 条连接。
        assert!(matches!(
            client.get_bytes("drop"),
            Err(RedisError::Transport(_))
        ));
        assert_eq!(client.ping().unwrap(), "PONG");
        assert_eq!(server.connection_count(), 3);

        // 本地与响应预算检查。
        assert_eq!(
            client.get_bytes("big"),
            Err(RedisError::ValueTooLarge { limit: 8 })
        );
        assert_eq!(
            client.get::<_, u8>("bad_msgpack"),
            Err(RedisError::Deserialize)
        );
        assert_eq!(
            client.hgetall_bytes("bad_shape"),
            Err(RedisError::Transport(RedisTransportErrorKind::Protocol))
        );
        assert_eq!(
            client.hgetall_bytes("empty_field"),
            Err(RedisError::InvalidField)
        );
        assert_eq!(
            client.hgetall_bytes("too_many"),
            Err(RedisError::CollectionTooLarge { limit: 2 })
        );
        assert_eq!(
            client.lrange::<_, u8>("k", 0, 2),
            Err(RedisError::CollectionTooLarge { limit: 2 })
        );
        assert_eq!(
            client.delete_many(["a", "b", "c"]),
            Err(RedisError::ValueTooLarge { limit: 2 })
        );

        // Lua 协议异常值返回 Protocol 错误并保持锁 guard 活动。
        let mut lock = client
            .try_lock("lock:k", Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(
            lock.release(),
            Err(RedisError::Transport(RedisTransportErrorKind::Protocol))
        );
        assert!(lock.is_active());

        // 序列化失败不触碰网络。
        struct BadSer;
        impl Serialize for BadSer {
            fn serialize<S: Serializer>(&self, _s: S) -> Result<S::Ok, S::Error> {
                Err(S::Error::custom("fail"))
            }
        }
        assert_eq!(client.set("k", BadSer), Err(RedisError::Serialize));
    }
}

#[cfg(all(feature = "sync", feature = "cluster"))]
mod sync_cluster_tests {
    use std::time::Duration;

    use axutils_redis::{RedisClient, RedisConfig, RedisError};
    use axutils_testkit::redis::{RespClusterMock, key_slot};

    #[test]
    fn sync_cluster_routes_handles_moved_ask_and_rejects_cross_slot() {
        // 凭据一致性与节点边界校验。
        let c1 = "redis://user:p%40ss@127.0.0.1:7000/0";
        let c2 = "redis://%75ser:%70%40ss@127.0.0.1:7001/0";
        assert!(RedisConfig::cluster([c1, c2]).unwrap().is_cluster());
        assert_eq!(
            RedisConfig::cluster([c1, "redis://other:p%40ss@127.0.0.1:7001/0"]).unwrap_err(),
            RedisError::InvalidConfig {
                field: "credentials"
            }
        );
        assert_eq!(
            RedisConfig::cluster(std::iter::empty::<&str>()).unwrap_err(),
            RedisError::InvalidConfig { field: "nodes" }
        );
        assert_eq!(
            RedisConfig::cluster(["redis://127.0.0.1:7000/1"]).unwrap_err(),
            RedisError::InvalidConfig { field: "database" }
        );

        let cluster = RespClusterMock::start(3);
        let client = RedisClient::new(
            RedisConfig::cluster(cluster.node_urls())
                .unwrap()
                .with_connection_timeout(Duration::from_secs(2))
                .unwrap()
                .with_response_timeout(Duration::from_secs(2))
                .unwrap(),
        )
        .unwrap();
        assert!(client.is_cluster());

        // 事务在回调前即被拒绝。
        assert_eq!(
            client.transaction(|_| panic!("cluster 事务回调不得运行")),
            Err(RedisError::UnsupportedMode)
        );
        // 跨槽多 key 命令在发送前即被拒绝。
        assert_eq!(
            client.mget_bytes(["{slot-a}:1", "{slot-b}:2"]),
            Err(RedisError::CrossSlot)
        );
        assert_eq!(
            client.delete_many(["{slot-a}:1", "{slot-b}:2"]),
            Err(RedisError::CrossSlot)
        );
        assert_eq!(
            client.mset([("{slot-a}:1", 1_u8), ("{slot-b}:2", 2_u8)]),
            Err(RedisError::CrossSlot)
        );

        // 正常读写与同槽批量。
        client.set("{same}:k1", 42_u32).unwrap();
        assert_eq!(client.get::<_, u32>("{same}:k1").unwrap(), Some(42));

        // 注入 -MOVED 与 -ASK 重定向并验证自动路由恢复。
        let moved_key = b"{moved}:key";
        let owner = cluster.owner_of_key(moved_key);
        let target = (owner + 1) % 3;
        let slot = key_slot(moved_key);
        cluster.set_moved_redirect(slot, Some(target));
        client.set_bytes(moved_key, b"moved-val").unwrap();
        assert_eq!(
            client.get_bytes(moved_key).unwrap(),
            Some(b"moved-val".to_vec())
        );
        cluster.set_moved_redirect(slot, None);

        let ask_key = b"{ask}:key";
        let ask_owner = cluster.owner_of_key(ask_key);
        let ask_target = (ask_owner + 1) % 3;
        let ask_slot = key_slot(ask_key);
        cluster.set_ask_redirect(ask_slot, Some(ask_target));
        client.set_bytes(ask_key, b"ask-val").unwrap();
        assert_eq!(
            client.get_bytes(ask_key).unwrap(),
            Some(b"ask-val".to_vec())
        );
        cluster.set_ask_redirect(ask_slot, None);
    }
}

#[cfg(feature = "async")]
mod async_tests {
    use std::{
        collections::BTreeMap,
        future::Future,
        pin::pin,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        task::{Context, Poll, Waker},
        thread,
        time::{Duration, Instant},
    };

    use axutils_redis::{AsyncRedisClient, RedisConfig, RedisError};
    use axutils_testkit::redis::RespMockServer;
    use tokio::time::sleep;

    use super::mock_helpers::{SampleRecord, start_stateful_server};

    fn async_client(url: &str, pool_size: usize) -> AsyncRedisClient {
        AsyncRedisClient::new(
            RedisConfig::single(url)
                .unwrap()
                .with_pool_size(pool_size)
                .unwrap()
                .with_connection_timeout(Duration::from_secs(2))
                .unwrap()
                .with_pool_checkout_timeout(Duration::from_secs(2))
                .unwrap()
                .with_response_timeout(Duration::from_secs(2))
                .unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn async_client_outside_runtime_returns_runtime_required() {
        let client = async_client("redis://127.0.0.1:6379/0", 2);
        let mut cx = Context::from_waker(Waker::noop());

        let mut ping_fut = pin!(client.ping());
        assert_eq!(
            ping_fut.as_mut().poll(&mut cx),
            Poll::Ready(Err(RedisError::RuntimeRequired))
        );

        let mut tx_fut = pin!(client.transaction(|tx| tx.set("k", 1_u8)));
        assert_eq!(
            tx_fut.as_mut().poll(&mut cx),
            Poll::Ready(Err(RedisError::RuntimeRequired))
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_client_covers_all_48_commands_and_async_lock() {
        let (server, _state) = start_stateful_server();
        let client = async_client(&server.url(), 4);
        assert!(!client.is_cluster());
        assert!(format!("{client:?}").contains("[REDACTED]"));

        assert_eq!(client.ping().await.unwrap(), "PONG");

        let rec = SampleRecord {
            id: 9,
            label: "async-ok".to_owned(),
            meta: BTreeMap::from([("k".to_owned(), 2)]),
        };
        client.set("ak:typed", &rec).await.unwrap();
        assert_eq!(
            client.get::<_, SampleRecord>("ak:typed").await.unwrap(),
            Some(rec)
        );
        client.set_bytes("ak:raw", b"hello").await.unwrap();
        assert_eq!(
            client.get_bytes("ak:raw").await.unwrap(),
            Some(b"hello".to_vec())
        );
        client
            .set_with_expiry("ak:exp", 5_u8, Duration::from_secs(10))
            .await
            .unwrap();
        client
            .set_bytes_with_expiry("ak:rexp", b"x", Duration::from_millis(3000))
            .await
            .unwrap();
        assert!(client.set_nx("ak:nx", 1_u8).await.unwrap());
        assert!(!client.set_nx("ak:nx", 2_u8).await.unwrap());
        assert!(
            client
                .set_nx_with_expiry("ak:nxe", 1_u8, Duration::from_secs(5))
                .await
                .unwrap()
        );
        assert!(client.set_bytes_nx("ak:bnx", b"1").await.unwrap());
        assert!(
            client
                .set_bytes_nx_with_expiry("ak:bnxe", b"1", Duration::from_secs(5))
                .await
                .unwrap()
        );

        let mut lock = client
            .try_lock("alock:secret", Duration::from_secs(15))
            .await
            .unwrap()
            .unwrap();
        assert!(lock.is_active());
        assert_eq!(lock.ttl(), Duration::from_secs(15));
        assert!(!format!("{lock:?}").contains("secret"));
        assert!(
            client
                .try_lock("alock:secret", Duration::from_secs(15))
                .await
                .unwrap()
                .is_none()
        );
        assert!(lock.renew(Duration::from_secs(25)).await.unwrap());
        assert!(lock.release().await.unwrap());
        assert!(!lock.release().await.unwrap());
        assert!(!lock.renew(Duration::from_secs(5)).await.unwrap());

        assert!(client.exists("ak:raw").await.unwrap());
        assert_eq!(client.delete("ak:raw").await.unwrap(), 1);
        client.mset([("am1", 1_u8), ("am2", 2_u8)]).await.unwrap();
        assert_eq!(
            client.mget::<_, _, u8>(["am1", "am2"]).await.unwrap(),
            vec![Some(1), Some(2)]
        );
        client
            .mset_bytes([("amb1", b"1".as_slice()), ("amb2", b"2".as_slice())])
            .await
            .unwrap();
        assert_eq!(client.mget_bytes(["amb1", "amb2"]).await.unwrap().len(), 2);
        assert_eq!(client.delete_many(["am1", "am2"]).await.unwrap(), 2);

        assert_eq!(client.hset("ah", "f1", "v1").await.unwrap(), 1);
        assert_eq!(client.hset_bytes("ah", "f2", b"v2").await.unwrap(), 1);
        assert_eq!(
            client.hget::<_, _, String>("ah", "f1").await.unwrap(),
            Some("v1".to_owned())
        );
        assert_eq!(
            client.hget_bytes("ah", "f2").await.unwrap(),
            Some(b"v2".to_vec())
        );
        assert!(client.hexists("ah", "f1").await.unwrap());
        assert_eq!(client.hlen("ah").await.unwrap(), 2);
        assert_eq!(client.hdel("ah", "f2").await.unwrap(), 1);
        assert_eq!(client.hset_many("ah", [("f3", "v3")]).await.unwrap(), 1);
        assert_eq!(
            client
                .hset_many_bytes("ah2", [("a", b"1".as_slice())])
                .await
                .unwrap(),
            1
        );
        assert_eq!(client.hgetall::<_, String>("ah").await.unwrap().len(), 2);
        assert_eq!(client.hgetall_bytes("ah2").await.unwrap().len(), 1);

        client.set_bytes("at", b"v").await.unwrap();
        assert!(client.expire("at", Duration::from_secs(20)).await.unwrap());
        assert_eq!(client.ttl("at").await.unwrap(), 20);
        assert!(
            client
                .pexpire("at", Duration::from_millis(5000))
                .await
                .unwrap()
        );
        assert_eq!(client.pttl("at").await.unwrap(), 5000);
        assert!(client.persist("at").await.unwrap());

        assert_eq!(client.incr("acnt").await.unwrap(), 1);
        assert_eq!(client.incr_by("acnt", 9).await.unwrap(), 10);
        assert_eq!(client.decr("acnt").await.unwrap(), 9);
        assert_eq!(client.decr_by("acnt", 4).await.unwrap(), 5);

        assert_eq!(client.lpush("alist", "x").await.unwrap(), 1);
        assert_eq!(client.rpush("alist", "y").await.unwrap(), 2);
        assert_eq!(
            client.lrange::<_, String>("alist", 0, -1).await.unwrap(),
            vec!["x", "y"]
        );
        assert_eq!(
            client.lpop::<_, String>("alist").await.unwrap(),
            Some("x".to_owned())
        );
        assert_eq!(
            client.rpop::<_, String>("alist").await.unwrap(),
            Some("y".to_owned())
        );

        assert_eq!(client.sadd("aset", 7_u32).await.unwrap(), 1);
        assert!(client.sismember("aset", 7_u32).await.unwrap());
        assert_eq!(client.smembers::<_, u32>("aset").await.unwrap(), vec![7]);
        assert_eq!(client.srem("aset", 7_u32).await.unwrap(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn async_transactions_run_concurrently_with_bounded_semaphore_and_cancel_safety() {
        let exec_calls = Arc::new(AtomicUsize::new(0));
        let exec_calls_ref = Arc::clone(&exec_calls);
        let server = RespMockServer::start(move |args| match args[0].as_str() {
            "CLIENT" | "HELLO" | "MULTI" => Some(b"+OK\r\n".to_vec()),
            "SET" => Some(b"+QUEUED\r\n".to_vec()),
            "EXEC" => {
                exec_calls_ref.fetch_add(1, Ordering::AcqRel);
                thread::sleep(Duration::from_millis(80));
                Some(b"*1\r\n+OK\r\n".to_vec())
            }
            "PING" => Some(b"+PONG\r\n".to_vec()),
            _ => Some(b"+OK\r\n".to_vec()),
        });

        // 1. pool_size = 4 时 4 笔事务真正并发执行，峰值连接 >= 2 且总耗时远小于 4 * 80ms。
        let client = async_client(&server.url(), 4);
        let started = Instant::now();
        let mut joins = Vec::new();
        for i in 0..4 {
            let c = client.clone();
            joins.push(tokio::spawn(async move {
                c.transaction(|tx| tx.set(format!("tx:{i}"), i)).await
            }));
        }
        for j in joins {
            j.await.unwrap().unwrap();
        }
        assert_eq!(exec_calls.load(Ordering::Acquire), 4);
        assert!(
            server.peak_active_connections() >= 2,
            "并发异步事务池应允许同时运行多笔事务，实际峰值连接={}",
            server.peak_active_connections()
        );
        assert!(started.elapsed() < Duration::from_millis(280));

        // 2. pool_size = 1 且短 checkout 超时时，第 2 笔并发事务应返回 Timeout。
        let bounded = AsyncRedisClient::new(
            RedisConfig::single(server.url())
                .unwrap()
                .with_pool_size(1)
                .unwrap()
                .with_pool_checkout_timeout(Duration::from_millis(25))
                .unwrap(),
        )
        .unwrap();
        let b1 = bounded.clone();
        let holder = tokio::spawn(async move { b1.transaction(|tx| tx.set("a", 1_u8)).await });
        sleep(Duration::from_millis(15)).await;
        assert_eq!(
            bounded.transaction(|tx| tx.set("b", 2_u8)).await,
            Err(RedisError::Timeout)
        );
        holder.await.unwrap().unwrap();

        // 3. 在途事务被 abort 取消后，并发槽位立即归还且后续事务正常提交。
        let b2 = bounded.clone();
        let victim = tokio::spawn(async move { b2.transaction(|tx| tx.set("c", 3_u8)).await });
        sleep(Duration::from_millis(20)).await;
        victim.abort();
        let _ = victim.await;
        bounded.transaction(|tx| tx.set("d", 4_u8)).await.unwrap();
    }
}

#[cfg(feature = "cluster-async")]
mod async_cluster_tests {
    use std::time::Duration;

    use axutils_redis::{AsyncRedisClient, RedisConfig, RedisError};
    use axutils_testkit::redis::{RespClusterMock, key_slot};
    use tokio::time::sleep;

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn async_cluster_uses_lock_free_single_flight_handshake_and_cancellation_handoff() {
        let cluster = RespClusterMock::builder()
            .nodes(3)
            .handshake_delay(Duration::from_millis(80))
            .build();
        let client = AsyncRedisClient::new(
            RedisConfig::cluster(cluster.node_urls())
                .unwrap()
                .with_connection_timeout(Duration::from_secs(3))
                .unwrap()
                .with_response_timeout(Duration::from_secs(3))
                .unwrap(),
        )
        .unwrap();

        // 1. 取消接手测试：Leader 在慢握手期间被取消，Follower 自动接手并成功建立连接。
        let leader = tokio::spawn({
            let c = client.clone();
            async move { c.ping().await }
        });
        sleep(Duration::from_millis(15)).await;
        let follower = tokio::spawn({
            let c = client.clone();
            async move { c.ping().await }
        });
        sleep(Duration::from_millis(15)).await;
        leader.abort();
        let _ = leader.await;
        assert_eq!(follower.await.unwrap().unwrap(), "PONG");

        // 2. 全新客户端并发 16 路首连：单飞门闩保证仅执行一轮集群握手，绝无雪崩。
        let cluster2 = RespClusterMock::builder()
            .nodes(3)
            .handshake_delay(Duration::from_millis(60))
            .build();
        let client2 = AsyncRedisClient::new(
            RedisConfig::cluster(cluster2.node_urls())
                .unwrap()
                .with_connection_timeout(Duration::from_secs(3))
                .unwrap()
                .with_response_timeout(Duration::from_secs(3))
                .unwrap(),
        )
        .unwrap();

        let mut tasks = Vec::new();
        for _ in 0..16 {
            let c = client2.clone();
            tasks.push(tokio::spawn(async move { c.ping().await }));
        }
        for task in tasks {
            assert_eq!(task.await.unwrap().unwrap(), "PONG");
        }
        assert!(
            cluster2.handshake_count() <= 3,
            "单飞握手应合并 16 路并发首连，实际握手次数={}",
            cluster2.handshake_count()
        );

        // 3. 验证 -MOVED / -ASK 与跨槽/事务拦截。
        assert_eq!(
            client2.transaction(|_| Ok(())).await,
            Err(RedisError::UnsupportedMode)
        );
        assert_eq!(
            client2.delete_many(["{a}:1", "{b}:2"]).await,
            Err(RedisError::CrossSlot)
        );

        let moved_key = b"{async-moved}:k";
        let owner = cluster2.owner_of_key(moved_key);
        let slot = key_slot(moved_key);
        cluster2.set_moved_redirect(slot, Some((owner + 1) % 3));
        client2.set_bytes(moved_key, b"ok").await.unwrap();
        assert_eq!(
            client2.get_bytes(moved_key).await.unwrap(),
            Some(b"ok".to_vec())
        );
        cluster2.set_moved_redirect(slot, None);
    }
}

#[cfg(feature = "invalidation")]
mod invalidation_tests {
    use std::{
        collections::BTreeSet,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use axutils_redis::{
        AsyncRedisClient, RedisConfig, RedisError, RedisInvalidationConfig, RedisInvalidationQueue,
    };
    use axutils_testkit::redis::RespMockServer;
    use tokio::{runtime::Builder, sync::mpsc, time::timeout};

    fn make_config() -> RedisInvalidationConfig {
        RedisInvalidationConfig::new(16, 4, 64, Duration::from_secs(1)).unwrap()
    }

    #[test]
    fn invalidation_config_validates_bounds_and_retains_keys_outside_runtime() {
        assert_eq!(
            RedisInvalidationConfig::new(16, 4, 64, Duration::MAX),
            Err(RedisError::InvalidConfig {
                field: "io_timeout"
            })
        );
        let cfg = RedisInvalidationConfig::new(8, 0, 32, Duration::from_millis(500))
            .unwrap()
            .with_capacity(12)
            .with_batch_items(0)
            .with_batch_bytes(48)
            .with_io_timeout(Duration::from_millis(200))
            .unwrap()
            .with_retry_delays([Duration::from_millis(10)])
            .unwrap();
        assert_eq!(cfg.capacity(), 12);
        assert_eq!(cfg.batch_items(), 1);
        assert_eq!(cfg.batch_bytes(), 48);
        assert_eq!(cfg.io_timeout(), Duration::from_millis(200));
        assert_eq!(cfg.retry_delays(), &[Duration::from_millis(10)]);
        assert_eq!(
            cfg.with_retry_delays([Duration::MAX]),
            Err(RedisError::InvalidConfig {
                field: "retry_delays"
            })
        );

        let (tx, mut rx) = mpsc::unbounded_channel();
        let server = RespMockServer::start(move |args| match args[0].as_str() {
            "DEL" => {
                let _ = tx.send(args[1..].to_vec());
                Some(b":1\r\n".to_vec())
            }
            "PING" => Some(b"+PONG\r\n".to_vec()),
            _ => Some(b"+OK\r\n".to_vec()),
        });
        let client = AsyncRedisClient::new(RedisConfig::single(server.url()).unwrap()).unwrap();
        let queue = RedisInvalidationQueue::new(client, make_config());
        let report = queue.enqueue(["secret-cache-key".to_owned()]);
        assert_eq!(report.accepted, 1);
        assert_eq!(report.rejected, 0);
        assert_eq!(report.worker_error, Some(RedisError::RuntimeRequired));
        assert!(!format!("{queue:?}").contains("secret-cache-key"));

        // 进入 runtime 后投递空批次即可启动后台任务并冲刷先前保留的键。
        let rt = Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let r2 = queue.enqueue(std::iter::empty::<String>());
            assert_eq!(r2.worker_error, None);
            let batch = timeout(Duration::from_secs(2), rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(batch, vec!["secret-cache-key".to_owned()]);
        });
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn invalidation_queue_deduplicates_retries_and_aborts_on_drop() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_ref = Arc::clone(&attempts);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let server = RespMockServer::start(move |args| match args[0].as_str() {
            "DEL" => {
                let n = attempts_ref.fetch_add(1, Ordering::AcqRel);
                let _ = tx.send(args[1..].to_vec());
                if n == 0 {
                    Some(b"-ERR temporary\r\n".to_vec())
                } else {
                    Some(b":1\r\n".to_vec())
                }
            }
            "PING" => Some(b"+PONG\r\n".to_vec()),
            _ => Some(b"+OK\r\n".to_vec()),
        });

        let client = AsyncRedisClient::new(RedisConfig::single(server.url()).unwrap()).unwrap();
        let cfg = RedisInvalidationConfig::new(2, 2, 4, Duration::from_secs(1))
            .unwrap()
            .with_retry_delays([Duration::from_millis(20)])
            .unwrap();
        let queue = RedisInvalidationQueue::new(client, cfg);

        // 容量为 2：接受 2 个新键 + 1 次重复刷新，拒绝第 3 个新键。
        let rep = queue.enqueue([
            "oversized-key".to_owned(),
            "a".to_owned(),
            "a".to_owned(),
            "rejected".to_owned(),
        ]);
        assert_eq!(rep.accepted, 3);
        assert_eq!(rep.rejected, 1);
        assert_eq!(rep.worker_error, None);

        // 首批失败触发 20ms 退避重试，最终全部键成功送达。
        let mut seen = BTreeSet::new();
        let mut batches = 0usize;
        while batches < 3 {
            let batch = timeout(Duration::from_secs(2), rx.recv())
                .await
                .unwrap()
                .unwrap();
            batches += 1;
            for k in batch {
                seen.insert(k);
            }
        }
        assert!(seen.contains("oversized-key"));
        assert!(seen.contains("a"));
        assert!(!seen.contains("rejected"));

        // Drop 队列后自动中止后台 worker。
        drop(queue);
        assert!(timeout(Duration::from_millis(60), rx.recv()).await.is_err());
    }
}

#[cfg(all(feature = "global", feature = "sync", feature = "async"))]
mod global_tests {
    use std::thread;

    use axutils_redis::{
        AsyncRedisClient, GlobalError, RedisClient, RedisConfig, global, global_async,
    };
    use tokio::task::yield_now;

    #[tokio::test]
    async fn global_cells_support_scoped_isolation_replace_and_take() {
        let sync_a =
            RedisClient::new(RedisConfig::single("redis://127.0.0.1:6379/0").unwrap()).unwrap();
        let sync_b =
            RedisClient::new(RedisConfig::single("redis://127.0.0.1:6380/0").unwrap()).unwrap();

        global().with_scoped(sync_a.clone(), || {
            assert!(global().get().is_ok());
            // 另一线程不会看到当前线程的 scoped 覆盖。
            let outside = thread::spawn(|| global().get().err()).join().unwrap();
            assert_eq!(outside, Some(GlobalError::NotInitialized));
        });

        let async_a =
            AsyncRedisClient::new(RedisConfig::single("redis://127.0.0.1:6379/0").unwrap())
                .unwrap();
        let async_b =
            AsyncRedisClient::new(RedisConfig::single("redis://127.0.0.1:6380/0").unwrap())
                .unwrap();
        global_async()
            .with_scoped_async(async_a, async {
                assert!(global_async().get().is_ok());
                yield_now().await;
                assert!(global_async().get().is_ok());
            })
            .await;

        assert!(global().init(sync_a).is_ok());
        assert_eq!(
            global().init(sync_b.clone()).unwrap_err(),
            GlobalError::AlreadyInitialized
        );
        assert!(global().replace(sync_b).is_some());
        assert!(global().take().is_some());
        assert_eq!(global().get().unwrap_err(), GlobalError::NotInitialized);

        let initialized = global_async()
            .get_or_try_init_async(|| async { Ok::<_, ()>(async_b) })
            .await
            .unwrap();
        assert!(!initialized.is_cluster());
        assert!(global_async().take().is_some());
    }
}

#[cfg(all(feature = "tracing", feature = "sync", feature = "async"))]
mod tracing_tests {
    use std::{
        collections::BTreeMap,
        sync::{Arc, Mutex},
        time::Duration,
    };

    use axutils_redis::{AsyncRedisClient, RedisClient, RedisConfig};
    use axutils_testkit::redis::RespMockServer;
    use tracing::{
        Dispatch, Event, Level, Metadata, Subscriber, callsite,
        field::{Field, Visit},
        metadata::LevelFilter,
        span,
        subscriber::{Interest, set_default},
    };

    #[derive(Clone, Debug)]
    struct Captured {
        target: String,
        level: Level,
        fields: BTreeMap<String, String>,
    }

    struct CaptureSub {
        events: Arc<Mutex<Vec<Captured>>>,
    }

    struct FieldMap<'a>(&'a mut BTreeMap<String, String>);

    impl Visit for FieldMap<'_> {
        fn record_str(&mut self, field: &Field, value: &str) {
            self.0.insert(field.name().to_owned(), value.to_owned());
        }
        fn record_u64(&mut self, field: &Field, value: u64) {
            self.0.insert(field.name().to_owned(), value.to_string());
        }
        fn record_bool(&mut self, field: &Field, value: bool) {
            self.0.insert(field.name().to_owned(), value.to_string());
        }
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            self.0.insert(field.name().to_owned(), format!("{value:?}"));
        }
    }

    impl Subscriber for CaptureSub {
        fn enabled(&self, _metadata: &Metadata<'_>) -> bool {
            true
        }
        fn register_callsite(&self, _metadata: &'static Metadata<'static>) -> Interest {
            Interest::always()
        }
        fn max_level_hint(&self) -> Option<LevelFilter> {
            Some(LevelFilter::TRACE)
        }
        fn new_span(&self, _span: &span::Attributes<'_>) -> span::Id {
            span::Id::from_u64(1)
        }
        fn record(&self, _span: &span::Id, _values: &span::Record<'_>) {}
        fn record_follows_from(&self, _span: &span::Id, _follows: &span::Id) {}
        fn event(&self, event: &Event<'_>) {
            let mut fields = BTreeMap::new();
            event.record(&mut FieldMap(&mut fields));
            self.events.lock().unwrap().push(Captured {
                target: event.metadata().target().to_owned(),
                level: *event.metadata().level(),
                fields,
            });
        }
        fn enter(&self, _span: &span::Id) {}
        fn exit(&self, _span: &span::Id) {}
    }

    #[tokio::test(flavor = "current_thread")]
    async fn tracing_emits_redacted_events_without_leaking_credentials_or_keys() {
        let server = RespMockServer::start(|args| match args[0].as_str() {
            "PING" => Some(b"+PONG\r\n".to_vec()),
            "CLIENT" | "HELLO" => Some(b"+OK\r\n".to_vec()),
            _ => Some(b"-ERR secret-server-detail\r\n".to_vec()),
        });

        let events = Arc::new(Mutex::new(Vec::new()));
        // 持有第二份 Dispatch 确保脱离 tracing-core 的 has_just_one 快速缓存竞态。
        let _extra_dispatch = Dispatch::new(CaptureSub {
            events: Arc::new(Mutex::new(Vec::new())),
        });
        let _guard = set_default(CaptureSub {
            events: Arc::clone(&events),
        });
        callsite::rebuild_interest_cache();

        let sync_client = RedisClient::new(
            RedisConfig::single(server.url())
                .unwrap()
                .with_response_timeout(Duration::from_secs(2))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(sync_client.ping().unwrap(), "PONG");
        let _ = sync_client.get_bytes("secret-key-999");

        let async_client = AsyncRedisClient::new(
            RedisConfig::single(server.url())
                .unwrap()
                .with_response_timeout(Duration::from_secs(2))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(async_client.ping().await.unwrap(), "PONG");
        let _ = async_client.get_bytes("secret-async-key-888").await;

        let captured = events.lock().unwrap().clone();
        let redis_events: Vec<_> = captured
            .iter()
            .filter(|e| e.target == "axutils::redis")
            .collect();
        assert!(redis_events.len() >= 4, "应捕获同步与异步命令及连接事件");
        assert!(redis_events.iter().any(|e| e.level == Level::DEBUG));
        assert!(redis_events.iter().any(|e| e.level == Level::WARN));
        for event in redis_events {
            for value in event.fields.values() {
                assert!(!value.contains("secret-key-999"));
                assert!(!value.contains("secret-async-key-888"));
                assert!(!value.contains("secret-server-detail"));
                assert!(!value.contains("127.0.0.1"));
            }
        }
    }
}

#[cfg(all(
    feature = "sync",
    feature = "async",
    feature = "cluster",
    feature = "cluster-async"
))]
mod live_tests {
    use std::{env, process, time::Duration};

    use axutils_redis::{AsyncRedisClient, RedisClient, RedisConfig, RedisError};

    /// 默认单机 Redis 地址，与 `docker/compose.services.yml` 对齐。
    const DEFAULT_STANDALONE_URL: &str = "redis://127.0.0.1:6379/0";

    /// 默认三主微集群节点地址列表，与 `docker/compose.services.yml` 对齐。
    const DEFAULT_CLUSTER_URLS: &[&str] = &[
        "redis://127.0.0.1:7001/0",
        "redis://127.0.0.1:7002/0",
        "redis://127.0.0.1:7003/0",
    ];

    fn standalone_url() -> String {
        env::var("AXUTILS_REDIS_LIVE_URL").unwrap_or_else(|_| DEFAULT_STANDALONE_URL.to_owned())
    }

    fn cluster_urls() -> Vec<String> {
        match env::var("AXUTILS_REDIS_CLUSTER_LIVE_URLS") {
            Ok(raw) if !raw.trim().is_empty() => raw
                .split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_owned)
                .collect(),
            _ => DEFAULT_CLUSTER_URLS
                .iter()
                .map(|url| (*url).to_owned())
                .collect(),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires local Docker live-env Redis standalone (127.0.0.1:6379) & Cluster (127.0.0.1:7001-7003)"]
    async fn live_redis_standalone_and_cluster_roundtrip() {
        let ns = format!("axutils:live:redis:{}", process::id());

        // 1. 单机 Redis：同步与异步读写、原子事务、分布式租约锁。
        let single_cfg = RedisConfig::single(standalone_url())
            .unwrap()
            .with_connection_timeout(Duration::from_secs(3))
            .unwrap()
            .with_response_timeout(Duration::from_secs(3))
            .unwrap();
        let sync_single = RedisClient::new(single_cfg.clone()).unwrap();
        let async_single = AsyncRedisClient::new(single_cfg).unwrap();

        assert_eq!(sync_single.ping().unwrap(), "PONG");
        assert_eq!(async_single.ping().await.unwrap(), "PONG");

        let k_sync = format!("{ns}:sync");
        let k_async = format!("{ns}:async");
        let k_tx_sync = format!("{ns}:tx:sync");
        let k_tx_async = format!("{ns}:tx:async");
        let k_lock_sync = format!("{ns}:lock:sync");
        let k_lock_async = format!("{ns}:lock:async");

        sync_single.set(&k_sync, "hello-sync").unwrap();
        assert_eq!(
            async_single.get::<_, String>(&k_sync).await.unwrap(),
            Some("hello-sync".to_owned())
        );
        async_single
            .set_bytes(&k_async, b"hello-async")
            .await
            .unwrap();
        assert_eq!(
            sync_single.get_bytes(&k_async).unwrap(),
            Some(b"hello-async".to_vec())
        );

        sync_single
            .transaction(|tx| {
                tx.set(&k_tx_sync, 101_u64)?;
                tx.expire(&k_tx_sync, Duration::from_secs(30))
            })
            .unwrap();
        assert_eq!(sync_single.get::<_, u64>(&k_tx_sync).unwrap(), Some(101));

        async_single
            .transaction(|tx| {
                tx.set(&k_tx_async, 202_u64)?;
                tx.expire(&k_tx_async, Duration::from_secs(30))
            })
            .await
            .unwrap();
        assert_eq!(
            async_single.get::<_, u64>(&k_tx_async).await.unwrap(),
            Some(202)
        );

        let mut sync_lock = sync_single
            .try_lock(&k_lock_sync, Duration::from_secs(10))
            .unwrap()
            .expect("单机同步锁应获取成功");
        assert!(
            async_single
                .try_lock(&k_lock_sync, Duration::from_secs(10))
                .await
                .unwrap()
                .is_none()
        );
        assert!(sync_lock.renew(Duration::from_secs(15)).unwrap());
        assert!(sync_lock.release().unwrap());

        let mut async_lock = async_single
            .try_lock(&k_lock_async, Duration::from_secs(10))
            .await
            .unwrap()
            .expect("单机异步锁应获取成功");
        assert!(async_lock.renew(Duration::from_secs(15)).await.unwrap());
        assert!(async_lock.release().await.unwrap());

        let _ = async_single
            .delete_many([
                &k_sync,
                &k_async,
                &k_tx_sync,
                &k_tx_async,
                &k_lock_sync,
                &k_lock_async,
            ])
            .await
            .unwrap();

        // 2. 三主微集群：同步与异步跨节点槽位路由、同槽批量、跨槽拦截与分布式锁。
        let cluster_cfg = RedisConfig::cluster(cluster_urls())
            .unwrap()
            .with_connection_timeout(Duration::from_secs(3))
            .unwrap()
            .with_response_timeout(Duration::from_secs(3))
            .unwrap();
        let sync_cluster = RedisClient::new(cluster_cfg.clone()).unwrap();
        let async_cluster = AsyncRedisClient::new(cluster_cfg).unwrap();

        assert_eq!(sync_cluster.ping().unwrap(), "PONG");
        assert_eq!(async_cluster.ping().await.unwrap(), "PONG");

        // 使用不同 hash tag 触发跨多主节点真实路由。
        let cross_keys = [
            format!("{ns}:{{alpha}}:k"),
            format!("{ns}:{{beta}}:k"),
            format!("{ns}:{{gamma}}:k"),
        ];
        for (idx, key) in cross_keys.iter().enumerate() {
            sync_cluster.set(key, idx as u64).unwrap();
            assert_eq!(
                async_cluster.get::<_, u64>(key).await.unwrap(),
                Some(idx as u64)
            );
        }

        // 同槽批量读写与删除。
        let same_a = format!("{ns}:{{shared}}:a");
        let same_b = format!("{ns}:{{shared}}:b");
        async_cluster
            .mset([(&same_a, 1_u32), (&same_b, 2_u32)])
            .await
            .unwrap();
        assert_eq!(
            sync_cluster.mget::<_, _, u32>([&same_a, &same_b]).unwrap(),
            vec![Some(1), Some(2)]
        );
        assert_eq!(
            sync_cluster.mget::<_, _, u32>([&cross_keys[0], &cross_keys[1]]),
            Err(RedisError::CrossSlot)
        );
        assert_eq!(
            async_cluster.transaction(|_| Ok(())).await,
            Err(RedisError::UnsupportedMode)
        );

        let cluster_lock_key = format!("{ns}:{{lock}}:lease");
        let mut c_lock = async_cluster
            .try_lock(&cluster_lock_key, Duration::from_secs(10))
            .await
            .unwrap()
            .expect("Cluster 租约锁应获取成功");
        assert!(c_lock.renew(Duration::from_secs(15)).await.unwrap());
        assert!(c_lock.release().await.unwrap());

        let _ = sync_cluster.delete_many([&same_a, &same_b]).unwrap();
        for key in &cross_keys {
            let _ = async_cluster.delete(key).await.unwrap();
        }
    }
}

#[cfg(all(feature = "sync", feature = "async"))]
mod lua_eval_tests {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use axutils_redis::{
        AsyncRedisClient, RedisClient, RedisConfig, RedisError, RedisScriptReply,
        RedisTransportErrorKind,
    };
    use axutils_testkit::redis::{RespMockServer, encode_bulk};

    #[tokio::test]
    async fn eval_and_eval_ro_roundtrip_and_budget_enforcement() {
        let eval_calls = Arc::new(AtomicUsize::new(0));
        let eval_calls_ref = Arc::clone(&eval_calls);
        let server = RespMockServer::start(move |args| match args[0].as_str() {
            "EVAL" => {
                eval_calls_ref.fetch_add(1, Ordering::AcqRel);
                let mut out = b"*3\r\n:7\r\n".to_vec();
                out.extend_from_slice(&encode_bulk(args[3].as_bytes()));
                out.extend_from_slice(b"$-1\r\n");
                Some(out)
            }
            "EVAL_RO" => {
                if args[1].contains("SET") {
                    Some(b"-ERR Write commands are not allowed from read-only scripts\r\n".to_vec())
                } else {
                    Some(encode_bulk(args[4].as_bytes()))
                }
            }
            "PING" => Some(b"+PONG\r\n".to_vec()),
            _ => Some(b"+OK\r\n".to_vec()),
        });

        let cfg = RedisConfig::single(server.url())
            .unwrap()
            .with_max_key_bytes(16)
            .unwrap()
            .with_max_value_bytes(32)
            .unwrap()
            .with_max_batch_items(3)
            .unwrap()
            .with_max_batch_bytes(24)
            .unwrap();
        let sync_client = RedisClient::new(cfg.clone()).unwrap();
        let async_client = AsyncRedisClient::new(cfg).unwrap();

        // 同步与异步 EVAL 正常解码复合数组
        let expected = RedisScriptReply::Array(vec![
            RedisScriptReply::Int(7),
            RedisScriptReply::Bytes(b"k1".to_vec()),
            RedisScriptReply::Nil,
        ]);
        assert_eq!(
            sync_client.eval("return 1", ["k1"], ["a1"]).unwrap(),
            expected
        );
        assert_eq!(
            async_client.eval("return 1", ["k1"], ["a1"]).await.unwrap(),
            expected
        );

        // 同步与异步 EVAL_RO 正常与拒绝写脚本
        assert_eq!(
            sync_client
                .eval_ro("return ARGV[1]", ["k1"], ["ok"])
                .unwrap(),
            RedisScriptReply::Bytes(b"ok".to_vec())
        );
        assert_eq!(
            async_client
                .eval_ro("return ARGV[1]", ["k1"], ["ok"])
                .await
                .unwrap(),
            RedisScriptReply::Bytes(b"ok".to_vec())
        );
        assert_eq!(
            async_client.eval_ro("SET KEYS[1]", ["k1"], ["v"]).await,
            Err(RedisError::Transport(RedisTransportErrorKind::Server))
        );

        // 空脚本与超预算本地拒绝（绝不访问网络）
        let before = eval_calls.load(Ordering::Acquire);
        assert_eq!(
            async_client.eval("", ["k1"], ["a1"]).await,
            Err(RedisError::InvalidScript)
        );
        assert_eq!(
            sync_client.eval("", ["k1"], ["a1"]),
            Err(RedisError::InvalidScript)
        );
        assert_eq!(
            async_client.eval(&"x".repeat(33), ["k1"], ["a1"]).await,
            Err(RedisError::ValueTooLarge { limit: 32 })
        );
        assert_eq!(
            async_client
                .eval("return 1", ["k1", "k2"], ["a1", "a2"])
                .await,
            Err(RedisError::ValueTooLarge { limit: 3 })
        );
        assert_eq!(
            async_client
                .eval("return 1", ["01234567890123456"], ["a1"])
                .await,
            Err(RedisError::InvalidKey)
        );
        assert_eq!(
            async_client
                .eval("return 1", ["123456789012"], ["1234567890123"])
                .await,
            Err(RedisError::ValueTooLarge { limit: 24 })
        );
        assert_eq!(eval_calls.load(Ordering::Acquire), before);
    }

    #[tokio::test]
    async fn async_eval_does_not_silently_retry_on_disconnect() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_ref = Arc::clone(&attempts);
        let server = RespMockServer::start(move |args| match args[0].as_str() {
            "EVAL" => {
                attempts_ref.fetch_add(1, Ordering::AcqRel);
                // 收到写脚本后立即断开，模拟半途传输故障；客户端绝不可静默重发第二次！
                None
            }
            "PING" => Some(b"+PONG\r\n".to_vec()),
            _ => Some(b"+OK\r\n".to_vec()),
        });

        let client = AsyncRedisClient::new(
            RedisConfig::single(server.url())
                .unwrap()
                .with_response_timeout(Duration::from_secs(2))
                .unwrap(),
        )
        .unwrap();

        let err = client.eval("return 1", ["k1"], ["v1"]).await.unwrap_err();
        assert!(matches!(err, RedisError::Transport(_)), "{err:?}");
        assert_eq!(attempts.load(Ordering::Acquire), 1);
    }

    #[cfg(feature = "cluster-async")]
    #[tokio::test]
    async fn cluster_eval_rejects_cross_slot_keys_locally() {
        let cfg = RedisConfig::cluster(["redis://127.0.0.1:7000/0"]).unwrap();
        let sync_client = RedisClient::new(cfg.clone()).unwrap();
        let async_client = AsyncRedisClient::new(cfg).unwrap();

        assert_eq!(
            sync_client.eval("return 1", ["{a}:k1", "{b}:k2"], ["v"]),
            Err(RedisError::CrossSlot)
        );
        assert_eq!(
            async_client
                .eval_ro("return 1", ["{a}:k1", "{b}:k2"], ["v"])
                .await,
            Err(RedisError::CrossSlot)
        );
    }
}

#[cfg(feature = "invalidation")]
mod invalidation_observer_tests {
    use std::{
        iter,
        sync::{
            Arc, Mutex, OnceLock, Weak,
            atomic::{AtomicBool, Ordering},
        },
        thread,
        time::Duration,
    };

    use axutils_redis::{
        AsyncRedisClient, RedisConfig, RedisError, RedisInvalidationConfig, RedisInvalidationEvent,
        RedisInvalidationQueue,
    };
    use axutils_testkit::redis::RespMockServer;
    use tokio::{
        sync::mpsc,
        time::{Instant, sleep, timeout},
    };

    #[tokio::test]
    async fn observer_runs_outside_lock_and_lazy_resolver_recovers() {
        let (del_tx, mut del_rx) = mpsc::unbounded_channel::<Vec<String>>();
        let server = RespMockServer::start(move |args| match args[0].as_str() {
            "DEL" => {
                let _ = del_tx.send(args[1..].to_vec());
                Some(b":1\r\n".to_vec())
            }
            "PING" => Some(b"+PONG\r\n".to_vec()),
            _ => Some(b"+OK\r\n".to_vec()),
        });

        let client = AsyncRedisClient::new(RedisConfig::single(server.url()).unwrap()).unwrap();
        let ready = Arc::new(AtomicBool::new(false));
        let ready_ref = Arc::clone(&ready);
        let client_ref = client.clone();

        let events = Arc::new(Mutex::new(Vec::<RedisInvalidationEvent>::new()));
        let events_ref = Arc::clone(&events);
        let queue_cell: Arc<OnceLock<Weak<RedisInvalidationQueue>>> = Arc::new(OnceLock::new());
        let queue_cell_ref = Arc::clone(&queue_cell);

        let cfg = RedisInvalidationConfig::new(1, 2, 64, Duration::from_secs(1))
            .unwrap()
            .with_retry_delays([Duration::from_millis(20), Duration::from_millis(20)])
            .unwrap();

        let queue = Arc::new(
            RedisInvalidationQueue::with_client_resolver(cfg, move || {
                if ready_ref.load(Ordering::Acquire) {
                    Ok(client_ref.clone())
                } else {
                    Err(RedisError::Pool)
                }
            })
            .with_observer(move |event| {
                events_ref.lock().unwrap().push(event.clone());
                // 关键不变量验证：在 QueueFull 回调中重入 enqueue 绝不死锁。
                if matches!(event, RedisInvalidationEvent::QueueFull { .. })
                    && let Some(q) = queue_cell_ref.get().and_then(Weak::upgrade)
                {
                    let _ = q.enqueue(iter::empty());
                }
            }),
        );
        let _ = queue_cell.set(Arc::downgrade(&queue));

        // 容量为 1：k1 接受，k2 触发 QueueFull 并验证回调内重入不死锁。
        let report = queue.enqueue(["k1".to_owned(), "k2".to_owned()]);
        assert_eq!(report.accepted, 1);
        assert_eq!(report.rejected, 1);

        // 等待首次 ClientUnavailable 触发后再打开 resolver。
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if events
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(e, RedisInvalidationEvent::ClientUnavailable))
            {
                break;
            }
            assert!(Instant::now() < deadline, "未收到 ClientUnavailable");
            sleep(Duration::from_millis(5)).await;
        }

        ready.store(true, Ordering::Release);
        let deleted = timeout(Duration::from_secs(2), del_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(deleted, vec!["k1".to_owned()]);

        // Drop 队列后 worker 退出应触发 WorkerStopped。
        drop(queue);
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if events
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(e, RedisInvalidationEvent::WorkerStopped))
            {
                break;
            }
            assert!(Instant::now() < deadline, "未收到 WorkerStopped");
            sleep(Duration::from_millis(5)).await;
        }

        let recorded = events.lock().unwrap();
        assert!(recorded.contains(&RedisInvalidationEvent::QueueFull { dropped: 1 }));
        assert!(recorded.contains(&RedisInvalidationEvent::ClientUnavailable));
        assert!(recorded.contains(&RedisInvalidationEvent::WorkerStopped));
    }

    #[tokio::test]
    async fn empty_enqueue_wakes_stranded_items_and_reports_retry_exhausted() {
        let (del_tx, mut del_rx) = mpsc::unbounded_channel::<Vec<String>>();
        let server = RespMockServer::start(move |args| match args[0].as_str() {
            "DEL" => {
                let _ = del_tx.send(args[1..].to_vec());
                Some(b"-ERR boom\r\n".to_vec())
            }
            "PING" => Some(b"+PONG\r\n".to_vec()),
            _ => Some(b"+OK\r\n".to_vec()),
        });

        let client = AsyncRedisClient::new(RedisConfig::single(server.url()).unwrap()).unwrap();
        let events = Arc::new(Mutex::new(Vec::<RedisInvalidationEvent>::new()));
        let events_ref = Arc::clone(&events);

        let cfg = RedisInvalidationConfig::new(4, 2, 64, Duration::from_secs(1)).unwrap();
        let queue = Arc::new(
            RedisInvalidationQueue::new(client, cfg).with_observer(move |e| {
                events_ref.lock().unwrap().push(e.clone());
            }),
        );

        // 先在无 Tokio runtime 的普通线程投递，记录 RuntimeUnavailable 且条目滞留队列。
        let q_no_rt = Arc::clone(&queue);
        let no_rt_report = thread::spawn(move || q_no_rt.enqueue(["stranded".to_owned()]))
            .join()
            .unwrap();
        assert_eq!(no_rt_report.accepted, 1);
        assert_eq!(no_rt_report.worker_error, Some(RedisError::RuntimeRequired));

        // 回到 Tokio runtime 后仅传空迭代器即可唤醒滞留条目，并因 0 重试触发 DeleteFailed + RetryExhausted。
        let wake_report = queue.enqueue(iter::empty());
        assert_eq!(wake_report.accepted, 0);
        assert_eq!(wake_report.worker_error, None);

        let batch = timeout(Duration::from_secs(2), del_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(batch, vec!["stranded".to_owned()]);

        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if events
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(e, RedisInvalidationEvent::RetryExhausted { count: 1 }))
            {
                break;
            }
            assert!(Instant::now() < deadline, "未收到 RetryExhausted");
            sleep(Duration::from_millis(5)).await;
        }

        let recorded = events.lock().unwrap();
        assert!(recorded.contains(&RedisInvalidationEvent::RuntimeUnavailable));
        assert!(
            recorded
                .iter()
                .any(|e| matches!(e, RedisInvalidationEvent::DeleteFailed { batch_len: 1, .. }))
        );
        assert!(recorded.contains(&RedisInvalidationEvent::RetryExhausted { count: 1 }));
    }
}

#[cfg(feature = "sync")]
#[test]
fn v410_sync_hmget_and_transaction_counter_pexpire() {
    use axutils_redis::RedisClient;

    let (server, _state) = mock_helpers::start_stateful_server();
    let client = RedisClient::new(
        RedisConfig::single(server.url())
            .unwrap()
            .with_max_batch_items(2)
            .unwrap(),
    )
    .unwrap();

    client
        .hset_many("h:v410", [("f1", 10_u32), ("f2", 20_u32)])
        .unwrap();
    assert_eq!(
        client
            .hmget::<_, _, _, u32>("h:v410", ["f2", "missing"])
            .unwrap(),
        vec![Some(20), None]
    );
    assert_eq!(
        client
            .hmget::<_, _, &str, u32>("h:v410", std::iter::empty())
            .unwrap(),
        Vec::new()
    );
    assert_eq!(
        client.hmget::<_, _, _, u32>("h:v410", ["a", "b", "c"]),
        Err(RedisError::ValueTooLarge { limit: 2 })
    );
    assert_eq!(
        client
            .hmget_bytes("h:v410", std::iter::empty::<&str>())
            .unwrap(),
        Vec::new()
    );
    client
        .hset_many_bytes("h:raw410", [("x", b"1".as_slice()), ("y", b"2".as_slice())])
        .unwrap();
    assert_eq!(
        client.hmget_bytes("h:raw410", ["x", "z"]).unwrap(),
        vec![Some(b"1".to_vec()), None]
    );

    client
        .transaction(|tx| {
            tx.incr_by("tx:cnt", 5)?;
            tx.decr_by("tx:cnt", 2)?;
            tx.pexpire("tx:cnt", Duration::from_millis(1500))
        })
        .unwrap();
    assert_eq!(client.incr_by("tx:cnt", 0).unwrap(), 3);
    assert_eq!(client.pttl("tx:cnt").unwrap(), 1500);
}

#[cfg(feature = "async")]
#[tokio::test]
async fn v410_async_hmget_and_transaction_counter_pexpire() {
    use axutils_redis::AsyncRedisClient;

    let (server, _state) = mock_helpers::start_stateful_server();
    let client = AsyncRedisClient::new(RedisConfig::single(server.url()).unwrap()).unwrap();

    client
        .hset_many("h:async410", [("k1", "v1"), ("k2", "v2")])
        .await
        .unwrap();
    assert_eq!(
        client
            .hmget::<_, _, _, String>("h:async410", ["k1", "none", "k2"])
            .await
            .unwrap(),
        vec![Some("v1".to_owned()), None, Some("v2".to_owned())]
    );
    client.hset_bytes("h:raw_a", "a", b"bytes").await.unwrap();
    assert_eq!(
        client.hmget_bytes("h:raw_a", ["a", "b"]).await.unwrap(),
        vec![Some(b"bytes".to_vec()), None]
    );

    client
        .transaction(|tx| {
            tx.incr_by("tx:acnt", 10)?;
            tx.decr_by("tx:acnt", 4)?;
            tx.pexpire("tx:acnt", Duration::from_millis(2500))
        })
        .await
        .unwrap();
    assert_eq!(client.incr_by("tx:acnt", 0).await.unwrap(), 6);
    assert_eq!(client.pttl("tx:acnt").await.unwrap(), 2500);
}
