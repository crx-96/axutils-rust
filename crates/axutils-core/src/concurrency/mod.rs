//! 进程内并发准入原语；管理共享实例中的键去重与总并发配额，不提供分布式互斥。

mod keyed_admission;

pub use keyed_admission::{AdmissionError, KeyedAdmission, KeyedPermit};
