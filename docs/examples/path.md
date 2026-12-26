# 词法路径操作 (`axutils::path`)

`axutils::path` 默认零外部第三方依赖，提供纯词法路径判断、查询与归一化拼接（不访问文件系统，
不解析符号链接）。

## 路径判断、归一化与拼接

<!-- axutils-example: features=[] -->
```rust
use std::path::PathBuf;

use axutils::path;

fn main() {
    assert!(!path::is_absolute("./var/log"));
    assert_eq!(path::normalize("a/./b/../c"), PathBuf::from("a").join("c"));
    assert_eq!(
        path::join(["project", "src", "..", "./README.md"]),
        PathBuf::from("project").join("README.md")
    );
}
```
