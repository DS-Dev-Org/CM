# Mod ABI v1

`codex-modloader-abi` 定义宿主与原生 mod 共用的 ABI。Rust mod 依赖该 crate，C mod 在编译器的头文件搜索路径中加入 `crates/codex-modloader-abi/include`，再引入生成的 [`cm_mod.h`](../crates/codex-modloader-abi/include/cm_mod.h)。

```c
#include "cm_mod.h"
```

## Entry and layout

mod 导出 `cm_mod_entry`。宿主在入口中传入 `HostApi` 和 `Init`。mod 返回一个 `Status` 数值，成功时将 `ModApi` 指针写入输出参数。宿主 API 表和 mod API 表均在实例存活期间有效。

ABI 表开头依次是三个 `uint32_t` 字段 `abi_major`、`abi_minor` 和 `struct_size`。提供方保证前缀可读并填写它实际提供的表大小。接收方先验证主版本，再按字段检查 `struct_size`。较旧的次版本可以缺少新增字段。检查通过且函数指针非空时才调用。Rust 侧用 `field_available`，从原始指针只读取已检查的字段。C 侧可按下面方式检查。

```c
#include <stddef.h>
#include "cm_mod.h"

static int can_push_frame(const HostApi *host) {
    return host->abi_major == ABI_MAJOR &&
           host->struct_size >= offsetof(HostApi, push_frame) + sizeof(host->push_frame) &&
           host->push_frame != NULL;
}
```

`Init` 同样带 `struct_size`。它提供本实例的状态目录、配置字节和资源数组。Unix 的状态目录为本机路径字节，Windows 为小端 UTF-16 代码单元序列。长度以字节计，路径无需 NUL 结尾。无状态目录时长度为零。宿主通过 `Init` 交接路径。

`Bytes` 和指针加长度的数组借给接收方，生命周期止于当前调用返回。传入的非空区间须可读，数组须对齐，长度为零时可传空指针。跨调用使用时须复制所需数据，包括结构内嵌指针指向的内容。资源大小上限为 `MAX_RESOURCE_BYTES`，贡献名称上限为 `MAX_CONTRIBUTION_NAME_BYTES`，均包含等于上限的值。

## Requests

`Request` 包含 `uint64_t` 句柄、事件编号、状态编号、目标和数据。同一实例同一方向的句柄在实例存活期间不复用。宿主经 `ModApi.dispatch` 发出请求，mod 经 `HostApi.request` 发起服务或剪贴板操作。提交立即返回。服务目标用 `<mod>/<service>` 命名，参数和结果均为字节。

mod 可在任意 worker 调用 `HostApi.complete`。宿主仅接收同一请求的第一次完成，忽略后续完成并记录 mod 和句柄。mod 发出的请求由宿主以 `Event_Complete` 事件送回结果。宿主以 `Event_Cancel` 发送原请求的句柄，mod 仍应以 `Status_Cancelled` 完成该请求。超时时由宿主收尾。可选 `on_load` 和 `on_unload` 也使用请求与完成模型，mod 可在热重载期间读写状态。

状态、事件和贡献种类以原始 32 位无符号数传输。Rust 接收方用对应枚举的 `TryFrom<u32>` 验证。未知值应使当前请求失败并留下诊断，会话可继续处理其他请求。

### 初始化注册与宿主任务

原生 mod 在 `cm_mod_entry` 返回前用 `HostApi.request` 发送一次 `Event_Service`，目标为 `cm/register`。数据是 UTF-8 JSON 数组，最多 64 KiB、128 项。每项对应清单中的一个贡献，包含 ID、类型、资源、能力以及声明的排序约束。宿主在入口返回后比对整个列表，拒绝遗漏、重复、额外或字段不匹配的贡献。初始化注册不产生异步回调。

```json
[{"id":"echo","kind":"tool","resource":"example__echo","capability":"runtime.tool.v1","description":"Echo input.","parameters":{"type":"object"}}]
```

实例启用后可以继续用 `Event_Service` 请求宿主任务。每次使用新句柄，宿主通过 `ModApi.dispatch` 送回同一请求句柄的 `Event_Complete`。

| 目标 | 请求数据 | 完成事件 |
| --- | --- | --- |
| `<mod>/<服务名>` | 双方约定的字节 | 提供方必须是已声明的依赖。服务缺失时立即以 `Status_Unavailable` 完成 |
| `cm/background` | 最多 8 MiB 的字节 | worker 回送这些字节，mod 在回调中执行后台工作 |
| `cm/timer` | 8 字节小端无符号毫秒数，范围 1 到 86400000 | 到期后在 worker 上回调，数据为空 |

周期任务在收到完成事件后用新句柄再次请求定时器。回调遵守实例的重入设置。实例结束后，尚未执行的定时任务失效。

### 工作进程与工具审批

[独立审批用例](mod-host-approvals.md)沿用原生 ABI v1。函数表、原生句柄和借用指针都留在加载进程。工作进程返回工具包装结果或已登记规则的答复，不能以 `Event_Complete`、成功状态或额外字段授予工具权限。父进程依据正在等待的请求、最终参数和本次有效计划关联答复。断连或取消以后，成功回复也不能恢复执行权。

## Canvas

宿主以 `Event_Canvas` 传入 `CanvasSize`。mod 通过 `push_frame` 提交从 `first_row` 开始的 `row_count` 行，按行排列 `columns × row_count` 个字符格。格子包含 UTF-8 字形、颜色、样式和可选超链接 ID。宽字形用 `CELL_WIDE` 标记，同一行紧随一格 `CELL_CONTINUATION`，续格的字形为空。超链接 ID 为零表示无链接，其余 ID 对应该帧的 `Hyperlink`。

`Cursor` 表示整个区域内的零基坐标、形状和可见性。`Event_Mouse`、`Event_Paste` 和 `Event_Clipboard` 的负载分别为 `MouseEvent`、`PasteEvent` 和 `ClipboardEvent`。这些事件和 `CanvasSize` 通过 `Request.data` 传入对应的 C 布局及其大小。接收方须校验大小和对齐后再读取。剪贴板读取与写入沿用异步请求与完成。

## Versioning

ABI 版本即 `cm_api`。结构按照 64 位目标的 C 布局定义。只追加字段或枚举值时，保持 ABI 主版本并将次版本加一。字段追加在旧结构大小之后，以便旧表的 `struct_size` 正确拦下读取。变更或删除已有字段或枚举值时，ABI 和 CM 的主版本均加一。

修改 Rust 定义之后运行 `cargo xtask gen`，提交生成的头文件和布局快照。`cargo xtask gen --check` 验证生成物，`--base <提交>` 同时与基线快照比对。原生 C 夹具在 Linux x64 和 Windows x64 编译并执行，逐字段核对大小、对齐和偏移。

[架构](architecture.md)
