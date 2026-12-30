# mod.toml 与 .cmod

CM 读取归档根目录的 UTF-8 `mod.toml`。新包使用 format 4。字段结构见[生成的 JSON Schema](../schemas/mod.schema.json)。运行时还会检查字段之间的关系、宿主版本、平台、实际文件和初始化时的注册结果。未知字段会使校验失败。

## 先打一个纯数据包

在空目录中创建 `theme.toml`，写入一行 `accent = 'green'`，以单个 LF 结束。下面的清单与这 17 个字节对应。发布自己的包时，请替换示例来源并重新计算每个文件的大小和摘要。

```toml
format_version = 4
id = "test.theme"
version = "1.2.3"
kind = "sdk"
cm_api = "^1.0"

[[resources]]
path = "theme.toml"
size = 17
sha256 = "eb3170753fdf1c4f0959f20494e1eec88ff7ce08d0fa231f9bad43b9bae62a0c"

[compat]
abi_major = 1
abi_minor_min = 0
abi_minor_max = 0
host_api_min = "0.0.0"
required_capabilities = []

[provenance]
repository = "https://example.com/theme"
revision = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
license = "Apache-2.0"
release_notes = "Portable theme fixture"
```

将目录传给 `cm_runtime::pack_cmod`，成功时返回文件名 `test.theme-1.2.3-any.cmod` 和 ZIP 字节。调用者负责写出归档。纯数据包省略 `binary` 和 `contributions`，各平台共用一份。旧 format 3 包仍可接受元数据检查。打包和运行时启用要求 format 4。

## 身份与兼容性

| 字段 | 约束 |
| --- | --- |
| `format_version`、`id`、`version` | 格式号为整数 4。ID 为 1 到 128 个小写 ASCII 字母、数字、点、下划线或短横线。保留 `cm`、`core` 和它们的点分子命名空间。版本是最长 128 字节的 SemVer。 |
| `kind` | `sdk` 按接口协商。`exact_host` 还要求 `compat.exact_host` 中的 `build_id`（`sha256:` 加摘要）与 `executable_sha256` 匹配。若声明 `patch_map_sha256`，宿主也必须提供相同摘要。 |
| `cm_api`、`codex` | Rust semver 版本范围字符串，各至多 128 字节。`cm_api` 必填，匹配当前 ABI 版本（1.0.0）。`codex` 可选，指定后要求宿主提供满足范围的上游版本。 |
| `compat` | `abi_major` 对应 ABI 主版本，`abi_minor_min` 到 `abi_minor_max` 含两端。`host_api_min` 是宿主 API 最低版本。`required_capabilities` 最多 8 个互异的能力名，原生包至少列出一个。 |
| `reload`、`reentrant` | 重载策略取 `automatic`（默认）或 `restart`，本阶段只读取声明。默认 `reentrant = false`，同一实例串行处理请求。只有实现能够安全并发回调时才设为 `true`。 |
| `dependencies`、`conflicts` | 各至多 32 项。`[dependencies]` 的键为 mod ID，值为版本范围。也可使用含 `id`、`version` 的数组项，并设置 `optional = true`。可选依赖存在时仍要满足版本范围。冲突列表写 mod ID。 |
| `provenance` | HTTPS 仓库地址最长 512 字节，修订号为 40 或 64 位小写十六进制。许可证和发布说明非空，分别最长 128 和 2048 字节。来源声明不证明签名或兼容性。 |

## 原生包与贡献

每个原生归档只包含一份与当前目标匹配的动态库，命名为 `<id>-<version>-<平台>.cmod`。`[binary]` 必填 `path`、`size`、`sha256`、`target`、`cpu`、`entry = "cm_mod_entry"`。Windows 写 `windows_min = "主.次.构建号"`。macOS 与 Linux musl 都省略 `glibc_min` 和 `windows_min`。

下表列出本分支作者工具与共享工作进程候选的六个目标。旧 GNU 版 Linux 使用 `x86_64-unknown-linux-gnu` 或 `aarch64-unknown-linux-gnu`，并带有 `glibc_min`。两代包短名相同，禁止混用。见 [Linux 迁移指南](linux-migration.md)。

| 平台 | target | cpu | 后缀 |
| --- | --- | --- | --- |
| linux-x64 | x86_64-unknown-linux-musl | x86-64 | .so |
| linux-arm64 | aarch64-unknown-linux-musl | armv8-a | .so |
| windows-x64 | x86_64-pc-windows-msvc | x86-64 | .dll |
| windows-arm64 | aarch64-pc-windows-msvc | armv8-a | .dll |
| macos-x64 | x86_64-apple-darwin | x86-64 | .dylib |
| macos-arm64 | aarch64-apple-darwin | armv8-a | .dylib |

原生包声明 1 到 128 个 `[[contributions]]`，每项包含 `id`、`kind`、`resource` 和 `capability`。能力必须列入 `compat.required_capabilities`。以 `id = "example"` 的工具 mod 为例，清单中的一项可以写成

```toml
[[contributions]]
id = "echo"
kind = "tool"
resource = "example__echo"
capability = "runtime.tool.v1"
description = "Echo input."
parameters = {type="object"}
```

工具名可以写成 `greet` 或 `<mod>__<名称>`，仅用小写 ASCII 字母、数字、下划线和短横线，含前缀最多 64 字节。注册时提交与清单一致的贡献，详见 [ABI 请求约定](abi.md#requests) 和[示例 mod](../tests/mods/example-tool/src/lib.rs)。

叠加和包装贡献的 `before`、`after` 列表可写 mod ID 或 `<mod>::<贡献 ID>`。每个列表最多 128 项，不得重复。`priority` 只能是 0。依赖环会阻止初始化。扩展点的环与独占争用按位置处理，见[排序与冲突](author-guide.md#排序与冲突)。

## 配置、状态和命令

- `[config]` 使用 `schema_version = 1`，在 `schema` 与 `defaults` 中分别提供配置约束和默认值。合并设置后验证完整配置。
- `[state]` 的 `owner` 与 mod ID 一致，`schema` 为标识符，`version` 为正整数，`preserve` 为布尔值。声明 `state.files.v1` 能力时必须声明状态。
- format 4 直接在命令贡献中写 `description`。兼容的 `[commands]` 表使用 `version = 1` 和最多 32 个匹配的 `entries`。每项使用唯一 ID 和非零、互异的路由，字段见 schema 的 `Declaration`。

## 归档边界

CM 不按 mod 总数设限。每份运行计划仍限制为 128 项贡献、64 项资源、64 MiB 资源数据和 256 MiB 动态库载荷。单包和整组快照的校验仍分别执行。

| 对象 | 限制 |
| --- | --- |
| ZIP | 支持 Stored 和 Deflate。压缩包及解压后的总量各至多 128 MiB。最多 256 个条目，计入隐式目录的逻辑路径数也至多 256。 |
| 清单 | 归档根目录只允许一份 `mod.toml`，至多 64 KiB。 |
| 动态库 | 1 字节到 64 MiB。PE 检查另有 32 MiB 文件上限。 |
| `[[resources]]` | 至多 64 项，每项至多 8 MiB。每项写 `path`、`size` 和 `sha256`。资源中不得夹带可执行载荷。 |

路径用 UTF-8 和 `/` 分隔，最长 512 字节，最多 16 段。禁止绝对路径、空段、点段、反斜杠、控制字符、Windows 保留设备名和以空格或点结尾的路径段。拒绝符号链接、加密条目、重名、大小写冲突、文件与目录重叠及未声明的附件。大小按文件原始字节数填写，SHA-256 使用 64 位小写十六进制。

维护模型后运行 `cargo xtask gen` 更新 schema，使用 `cargo xtask gen --check` 校验生成物。加载失败时使用 `cm mod list --json` 查看文件与规则。运行时边界见[架构](architecture.md)。
