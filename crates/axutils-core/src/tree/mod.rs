//! 平铺记录的完整森林构建与可失败的后序转换；默认可用，不依赖第三方 crate。
//!
//! ID、父 ID、排序值及允许深度由调用方提供，本模块仅验证树结构并执行确定性排序。
//! 索引构建采用连续 `Vec<(Id, usize)>` 排序与二分查找，遍历与组装采用显式栈；
//! 返回的 [`TreeNode`] 仍为递归对象，调用方应按后续析构或序列化需求设置合理深度上限。

mod build;
mod error;
mod node;

pub use build::build_forest;
pub use error::TreeBuildError;
pub use node::TreeNode;
