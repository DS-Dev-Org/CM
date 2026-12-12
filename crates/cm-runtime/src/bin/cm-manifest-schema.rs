// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use cm_runtime::{
    ext::POINTS,
    modules::{MODULES, Timing},
};
use std::fmt::Write;

fn tables() -> String {
    let mut doc = String::from(
        "# 扩展点与模块表\n\n由 `cargo xtask gen` 从运行时登记表生成。配置示例见[作者指南](author-guide.md)。\n\n## 扩展点\n\n| ID | 能力 | 贡献种类 | 事件 | 作用域 | 基数 | 资源 | 最低 cm_api | 稳定性 |\n| --- | --- | --- | --- | --- | --- | --- | --- | --- |\n",
    );
    for p in POINTS {
        let kinds = p
            .kinds
            .iter()
            .map(|k| {
                serde_json::to_value(k)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(
            &mut doc,
            "| `{}` | `{}` | `{}` | {:?} | {:?} | {:?} | {:?} | {}.{} | {:?} |",
            p.id,
            p.capability,
            kinds,
            p.event,
            p.scope,
            p.cardinality,
            p.resource,
            p.since.0,
            p.since.1,
            p.stability
        )
        .unwrap();
    }
    doc.push_str("\n## 内置模块\n\n| 模块 | 说明 | 操作 | 生效时间 |\n| --- | --- | --- | --- |\n");
    for module in MODULES {
        writeln!(
            &mut doc,
            "| `{}` | {} | {} | {} |",
            module.id,
            module.description,
            module.operations.join(", "),
            match module.timing {
                Timing::Immediate => "立即",
                Timing::Restart => "下次启动",
            }
        )
        .unwrap();
    }
    doc
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut output = std::io::stdout().lock();
    let schema = cm_runtime::manifest_schema();
    if std::env::args().nth(1).as_deref() == Some("--bundle") {
        serde_json::to_writer(&mut output, &(schema, tables()))?;
    } else {
        serde_json::to_writer_pretty(&mut output, &schema)?;
    }
    std::io::Write::write_all(&mut output, b"\n")?;
    Ok(())
}
