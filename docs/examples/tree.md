# 树与森林构建 (`axutils::tree`)

`axutils::tree` 默认零外部第三方依赖，采用连续 `Vec<(Id, usize)>` 排序与二分查找索引、
显式栈后序组装，拒绝重复 ID、缺失父节点、环与超深节点。

## 从平铺记录构建有序森林与后序转换

<!-- axutils-example: features=[] -->
```rust
use axutils::tree::{self, TreeBuildError};

#[derive(Debug)]
struct Row {
    id: u32,
    parent_id: Option<u32>,
    order: i32,
}

fn main() -> Result<(), TreeBuildError> {
    let rows = vec![
        Row { id: 3, parent_id: Some(1), order: 1 },
        Row { id: 2, parent_id: Some(1), order: 0 },
        Row { id: 1, parent_id: None, order: 0 },
    ];
    let forest = tree::build_forest(rows, 4, |r| r.id, |r| r.parent_id, |r| r.order)?;
    assert_eq!(forest.len(), 1);
    assert_eq!(forest[0].item.id, 1);
    assert_eq!(forest[0].children[0].item.id, 2);
    assert_eq!(forest[0].children[1].item.id, 3);
    Ok(())
}
```
