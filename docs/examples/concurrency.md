# 并发准入控制示例（`axutils::concurrency`）

`axutils::concurrency::KeyedAdmission` 默认零外部依赖可用，采用 16 个缓存行对齐分片锁与
`AtomicUsize` CAS 总配额预扣。同键冲突与容量满均在拒绝路径保持零堆分配。

## 按键去重与全局配额限制

<!-- axutils-example: features=[] -->

```rust
use axutils::concurrency::{AdmissionError, KeyedAdmission};

fn main() {
    let admission = KeyedAdmission::new(2);

    let first = admission.try_enter("job:alpha").unwrap();
    let second = admission.try_enter("job:beta").unwrap();
    assert_eq!(admission.active_count(), 2);

    // 同键冲突优先返回 Busy，即使总配额已满。
    assert_eq!(admission.try_enter("job:alpha").unwrap_err(), AdmissionError::Busy);
    // 不同新键受总配额限制返回 Full。
    assert_eq!(admission.try_enter("job:gamma").unwrap_err(), AdmissionError::Full);

    // 释放凭证后自动归还分片键与全局配额。
    drop(first);
    assert_eq!(admission.active_count(), 1);
    let _third = admission.try_enter("job:gamma").unwrap();
    drop(second);
}
```
