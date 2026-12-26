# 有界文件系统与流式传输示例（`axutils::fs`）

`axutils::fs` 默认零第三方依赖提供同步有界读写、目录管理、原子写与双缓冲零重分配流式
`transfer`；启用 `fs-async` 后提供基于单次 `spawn_blocking` 的异步复合操作；启用 `fs-temp`
后提供统一基于 `tempfile` 的受控临时资源。

## 双缓冲零重分配流式传输

<!-- axutils-example: features=[] -->

```rust
use std::convert::Infallible;
use std::io::Cursor;

use axutils::fs::{self, FsChunkProcessor, FsTransferOptions};

struct UpperAscii;

impl FsChunkProcessor for UpperAscii {
    type Error = Infallible;

    fn process(&mut self, input: &[u8], output: &mut Vec<u8>) -> Result<(), Self::Error> {
        output.extend(input.iter().map(u8::to_ascii_uppercase));
        Ok(())
    }
}

fn main() {
    let mut reader = Cursor::new(b"hello axutils 4.0");
    let mut writer = Vec::new();
    let options = FsTransferOptions::default()
        .with_chunk_size(4096)
        .unwrap()
        .with_max_output_bytes(Some(1024));

    let stats = fs::transfer(&mut reader, &mut writer, options, &mut UpperAscii).unwrap();
    assert_eq!(writer, b"HELLO AXUTILS 4.0");
    assert_eq!(stats.output_bytes, 17);
}
```

## 受控临时文件与原子写

<!-- axutils-example: features=[fs-temp] -->

```rust
use axutils::fs::{self, FsTempConfig};

fn main() {
    let config = FsTempConfig::default().with_prefix("axutils-demo-").unwrap();
    let temp = config.create_file().unwrap();
    fs::write_atomic(temp.path(), b"atomic-content").unwrap();
    let text = fs::read_to_string(temp.path(), 1024).unwrap();
    assert_eq!(text, "atomic-content");
    temp.close().unwrap();
}
```
