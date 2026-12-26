# 文本格式化、脱敏与模板渲染示例（`axutils::text`）

默认零依赖提供 HTML 转义、非递归占位符替换、UTF-8 安全掩码与中文持续时间格式化；
启用 `template-strfmt` 或 `template-minijinja` 后可按需使用双引擎模板渲染，错误统一为脱敏的
`TemplateError`。

## 默认零依赖文本处理与脱敏

<!-- axutils-example: features=[] -->

```rust
use axutils::text::{duration, format, mask};

fn main() {
    assert_eq!(format::escape_html("中文<&>\"'"), "中文&lt;&amp;&gt;&quot;&#39;");
    assert_eq!(
        format::replace_placeholders("hi {a}", &[("{a}", "{b}"), ("{b}", "no")]),
        "hi {b}"
    );
    assert_eq!(mask::mask("13812345678", &[(3, 7)], None), Some("138****5678".to_owned()));
    assert_eq!(mask::mask_email("alice@example.com", None), Some("ali****@example.com".to_owned()));
    assert_eq!(duration::seconds_to_human(3_661), "1小时1分钟1秒");
}
```

## 双引擎模板渲染（`strfmt` 扁平快路径与 `MiniJinja`）

<!-- axutils-example: features=[template-strfmt, template-minijinja] deps=[serde:derive] -->

```rust
use axutils::text::template::{self, TemplateEngine};
use serde::Serialize;

#[derive(Serialize)]
struct Context<'a> {
    name: &'a str,
    count: u32,
}

fn main() {
    let ctx = Context { name: "小王", count: 3 };
    assert_eq!(
        template::render("你好，{name}（{count}）", &ctx, TemplateEngine::Strfmt).unwrap(),
        "你好，小王（3）"
    );
    assert_eq!(
        template::render("你好，{{ name }}（{{ count }}）", &ctx, TemplateEngine::MiniJinja).unwrap(),
        "你好，小王（3）"
    );
    assert_eq!(
        template::render_or_default("{missing}", &ctx, "默认文本", TemplateEngine::Strfmt),
        "默认文本"
    );
}
```
