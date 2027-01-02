# 参与开发

在干净的 CM checkout 根目录运行以下命令。`rust-toolchain.toml` 固定了 workspace 使用的 Rust 版本，Cargo 使用仓库里的锁文件解析依赖。

```sh
cargo xtask ci nextest linux-x64
export PATH="$PWD/target/ci-tools/nextest:$PATH"
cargo nextest --version
cargo nextest run --workspace --locked --features codex-modloader/testing
cargo test --doc --locked --workspace --features codex-modloader/testing
cargo xtask lint
```

上例为 Linux x64。ARM64 改用 `linux-arm64`。Windows PowerShell 运行 `cargo xtask ci nextest windows-x64` 或 `cargo xtask ci nextest windows-arm64`，随后执行 `$env:PATH = "$PWD/target/ci-tools/nextest;$env:PATH"`。xtask 校验官方归档和本机版本 0.9.152。快速通道和构建库在工作区内各自安装并校验，工具缺失或校验失败会中止执行。

本地默认使用 `.config/nextest.toml` 的 default。加 `--profile ci` 可收集 JUnit、继续执行普通失败后的其他用例，重试次数为零。文档测试由 Cargo 独立运行。嵌套工作区 `examples/mods` 有同样的通用设置，不引用仅根工作区拥有的测试目标。在根目录运行 `cargo xtask ci examples` 可测试并打包全部示例。

测试支持库提供 Host 身份，本地按需构建动态库，文件锁和本轮 nextest 运行编号让多个进程共享相同的构建结果。快速通道由 `cargo xtask ci test-mods linux-x64` 预构建，Windows 改用 `windows-x64`。随后执行 `cargo xtask ci rust-tests linux-x64` 或 `cargo xtask ci rust-tests windows-x64`。显式指定的 `CM_TEST_MODS_TARGET_DIR` 必须已经包含产物，缺文件时立即失败。构建库从同样的预构建目录向 `CM_HOST_FIXTURES_DIR` 导出冒烟夹具。

普通用例按 CPU 并发。Windows 上的 state、upgrade、验证器、加载器快照以及安装、配置和锁文件用例共享一个互斥组。需要刷新父目录的用例各自保留一层独立的临时父目录，避免与并行进程共享 TEMP 的目录句柄。runtime、crash、reload、store 和 cargo-cm 的作者集成测试最多并发两项。普通用例每 30 秒报告慢测，180 秒终止。作者用例含独立项目冷编译，阈值分别为 60 和 600 秒。Windows 临时目录优先使用 RUNNER_TEMP，每次测试调用结束后检查回收结果。

## CI

每个 PR 在 GitHub 托管 runner 上运行 workspace 快速检查。Linux x64 使用 `cm-workspace`，Windows x64 使用 `cm-windows-x64-workspace`。首次构建前各自从 main 恢复 Cargo 下载和依赖的编译缓存。记录精确命中、同平台前缀回退或未命中及恢复耗时。所有情况都执行必需的测试、文档检查和示例打包。

只有推送到 main 且对应作业成功时才允许保存。PR、失败和取消的作业不写入。核对日志中的实际保存结果和缓存键，收尾步骤成功本身不能证明发生了写入。

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo xtask ci test-mods linux-x64
cargo xtask ci rust-tests linux-x64
cargo deny check
cargo xtask lint
cargo xtask gen --check
cargo xtask upstream check
```

主仓库 PR 只在低权限工作流中执行快速检查。默认分支的受信任调度器按合并差异选择构建库，Host 在构建库运行。在 Linux x64 上安装 Rust 和 Docker 后运行 `cargo xtask ci linux-x64`。命令进入 manylinux_2_28 容器，构建同版本的集成 Host，校验 glibc 符号、版本、CLI 与共享目录，打包到 `target/ci-output/`。其他平台在对应的 runner 或本机执行 `cargo xtask ci <平台>`。

在同一 checkout 中可以分开准备、编译、测试、冒烟、打包和查看报告。打包检查本轮冒烟结果，重新编译或测试会清除旧的下游结果。

```sh
cargo xtask ci linux-x64 --stage setup,compile --cache sccache
cargo xtask ci linux-x64 --stage test --cache sccache
cargo xtask ci linux-x64 --stage smoke --cache sccache
cargo xtask ci linux-x64 --stage package,report --cache sccache
```

`sccache` 模式由 setup 下载并校验固定版本的 sccache，编译阶段结束后在 `target/cache-report.json` 记录统计。`mbx` 模式使用构建环境 PATH 上的 mbx。`none` 模式沿用调用方的 Cargo 编译环境。

用 `cargo xtask ci dispatch-plan linux-x64 sccache --trigger push --ref refs/heads/main` 查看指定平台的计划，其中包含提交 SHA、缓存键、恢复顺序和写入许可。省略 `--trigger` 时生成只读手动计划。

正式派发由主仓库的受信任任务执行。正式计划沿用第一版协议，`main`、维护分支、`v*` 标签、原标签补发和预热分别沿用各自的缓存权限。单平台补发在原始标签对应的提交运行 `dispatch-plan <平台> standard --trigger backfill --ref refs/tags/<原标签>`，计划投影为只读的标签构建。第一版计划的 test 和 package 之间运行一次独立的 smoke，package 只打包。预热只跑 setup、compile。

### Linux 原生沙箱验收

Linux 构建库在 manylinux_2_28 编译并运行工作区测试。需要冒烟时，受信任的工作流把本次程序清单、二进制、测试夹具、复用记录和阶段报告作为一天期工件交给同架构的原生 Ubuntu 26.04 作业。下载按本次作业输出的工件 ID 选择，恢复前核对运行、尝试号、计划、程序路径和 SHA-256。原生作业检查 glibc 2.28 基线，运行 Host 套件，按计划打包。只在原生冒烟通过后才允许打包。预热、仅编译和协议检查不启动原生作业。

`CM Ubuntu sandbox` 是独立的 PR 环境预检。它用小型夹具验证 manylinux 到 Ubuntu 的传递，并在 x64 与 ARM64 上用 `bwrap` 实测工作区可写、只读目录拒写。该预检不构建 Codex CLI。M1-06 的真实验收仍以构建库 `native-smoke` 作业和同一批次的 Host 报告为准。若找不到原生作业或核验失败，请检查模板是否已同步以及编译作业的交接步骤。

上线需协调更新 CM 调度器和 Linux 标准、mbx 构建库的两套固定入口。维护期间暂停新派发。先用下文的只读检查核对差异，按分支显式同步后复查所有入口，再恢复派发。普通 PR 不会自行更新构建库。

### 维护构建库

在主仓库所属组织内安装 GitHub App，选择主仓库和构建库。App 需要 Actions 写权限来派发任务、内容读权限来核对工作流。mbx 升级需要主仓库的内容和 Pull requests 写权限。主仓库配置变量 `CM_BUILD_APP_CLIENT_ID` 与 secret `CM_BUILD_APP_PRIVATE_KEY`。有最新正式版维护分支时，将完整分支名如 `release/0.175` 填入变量 `CM_LATEST_MAINTENANCE_BRANCH`。

在主仓库启用自动合并，并将 PR 快速通道设为合入检查。同一大版本的 mbx 升级通过六平台对照后进入自动合并。

### 固定入口和协议

六个平台各有标准库与 mbx 对照库。每库的 `main` 与 `ci-test` 都只用 `.github/workflows/build.yml`，唯一输入为 `plan`。默认分支 `main` 继续接收第一版正式计划。六个标准库另接收第三版普通推送计划，`workers status` 显示 `1+3`。测试分支 `ci-test` 在第三版中分开接收生产和验收请求，保留独立样本和过渡期的第二版入口，使用只读缓存并禁止写 Git。新套件在 CM 的 `xtask/src/ci/suites.txt` 登记，入口从调度提交读取名单，构建库不需要为每个套件更新模板。

用 `cargo xtask ci dispatch-plan linux-x64 standard --test request.json` 生成基础计划。受信任调度器按所缺项目加入 `role`、`request`、`generation`、`units`、`origins` 等字段。请求包含用途 `purpose`、源码 `source`、调度来源 `dispatch`、预期入口提交 `worker_sha`、有序阶段 `stages`、套件列表 `suites` 和复用模式 `reuse`。源码提交指向 CM 的完整 SHA，PR 使用实际目标分支与来源生成的模拟合并提交。调度提交负责决定范围。入口提交指向构建库的 `ci-test`，与前两个提交分别核对。缓存路径、平台和目标库由 xtask 填充，测试请求不能覆盖它们或传入命令。测试计划不能投递给正式入口。

### 审批、路由与专项测试

用 `cargo xtask ci preflight <PR 号>` 查询实际目标、来源身份及模拟合并 SHA。调度器只在可信 checkout 中运行，要求合并提交的两个父提交依次匹配最新目标和来源。目标分支可以是另一条 PR 分支。发生冲突时先解决冲突。目标前移时重新计算差异和合并提交。

同仓库中有写权限的作者可自动派发。对于 Fork 或其他需审批的来源，维护者核对差异后提交 GitHub 的批准审阅，正文单独写一行 `/cm approve <实际目标分支> <40 位来源 SHA>`，审阅本身也要指向这个来源提交。调度器记录审阅 ID、批准者、来源 SHA 和目标分支。来源提交或目标分支名变化后重新批准。只移动同一目标分支的头部可以沿用批准。标签、普通评论和已撤销的审阅均不能授权。

在本地已有目标和模拟合并对象时，用 `cargo xtask ci host-plan <目标 SHA> <合并 SHA>` 预览必需项。文档及普通运行时改动只跑快速检查。补丁、Host、界面与通用集成测试默认追加 Linux x64。仅改模型输入输出断言时选择 `model-io`。平台专用路径选择对应架构，跨平台或不明确的依赖覆盖全部目标。删除和重命名同时考虑移出的路径。macOS 实机验收尚待运行时支持。

以下命令只预览测试选择。将 `main` 换成要验证的分支名、`refs/tags/...` 或已取得的完整 SHA。

```sh
cargo xtask ci manual --ref main --platforms linux-x64 --pipeline standard --stages smoke --suites model-io --reuse auto
cargo xtask ci manual --ref main --platforms windows-arm64 --pipeline standard --stages smoke --suites cli,extensions --reuse rebuild
cargo xtask ci manual --ref main --platforms windows-arm64 --pipeline standard --stages smoke --suites cli --reuse retest
```

部署后由维护者在默认分支运行 **CM 手动 Host 测试**，选择相同参数。多个平台用逗号分隔。先查看解析出的提交，再按固定提交派发。阶段选择会补齐之前的步骤，默认执行到 smoke。显式选择 package 只验证测试包。对照流水线使用 `mbx` 并选择重编模式。专项选择只产生手动测试结果，不能传入 PR 身份、修改自动路由、写缓存或发布。完整 PR 检查仍须覆盖全部必需项。

### PR 批次与证据

用 `git fetch --no-tags origin refs/pull/<编号>/merge` 取得当前模拟合并提交后，可以执行 `cargo xtask ci pr-plan <编号> <CM PR 快速检查运行号>`。预检只读。它检查快速检查所属仓库、来源提交、目标分支、基线、工作流和尝试号，按合并差异给出平台、必需套件、暂缓原因和入口提交。调度器还会核对目标分支当前的提交与快速检查当时使用的模拟合并 SHA。基线前移后，等 GitHub 更新模拟合并提交，再触发新的 PR 检查。发现模板漂移先看 `workers diff`，解决差异后重新预检。

受信任的调度任务使用 `cargo xtask ci schedule pr`，清理任务使用 `cargo xtask ci cancel-tests`。两者都限于默认分支的指定工作流。低权限的快速检查和构建库不持有 App 凭据。[GitHub 的 workflow_run 事件](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#workflow_run) 需要在默认分支上存在相应工作流。部署后，自动调度在快速检查进入运行状态时启动，`CM Acceptance` 只回传给本次来源提交。部署前的固定计划试跑保留独立记录。需要补充批准的 PR 在审阅后重跑快速检查，由调度器重新取得审阅与合并身份。

[GitHub App 安装令牌](https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/generating-an-installation-access-token-for-a-github-app) 的有效期是一小时。调度器每 45 分钟交还等待控制权，从同一作业内保存的批次继续，并且重新核验身份。续期不增加派发次数或重试预算。

`target/ci-test-runs.json` 按批次保存预检结果和每次实际派发。排障时先看这些字段。

| 字段 | 含义 |
| --- | --- |
| `batch.candidate.source` | PR、目标分支、base、head 及本次模拟合并 SHA |
| `batch.dispatch`、`batch.quick` | 调度与快速检查各自的运行和尝试号 |
| `results[].plan.worker` | 构建库、固定路径、分支、提交和模板摘要 |
| `attempts[]` | 原运行、作业链接、每次结论与重试原因。只有确认的运行器失联、临时网络和服务中断允许额外一次派发 |
| `attempts[].seconds` | 排队、实际作业、总时长和逐步骤秒数，含下载、缓存恢复与上传 |
| `report.programs`、`report.compile_counts` | 每个程序的输入指纹、内容摘要、原始运行与实际编译次数。直接复用不进入热编译中位数 |
| `report.restore`、`report.cache_policy` | 缓存命中、只读策略和降级原因 |
| `report.steps`、`report.suites` | 各阶段耗时、独立测试结论与继承来源 |

报告或尝试号不一致时停止采信。清理按构建库、PR、调度运行和尝试号匹配实际作业，只处理未结束的测试。要核对重试，保留首次错误的链接，不能只看最后一次的绿色状态。

### 测试证据和程序复用

快速通道下载 `rust-tests-<平台>`，按范围查看 `result.json` 和 `junit.xml`。`commands.json` 单列选择参数和文档测试退出码。构建库保持原有的单文件报告协议。从 `cm-test-report-<运行>-<尝试>` 下载并解压 `cache-report.json`，用以下命令按调用提取原始 XML 并核对摘要。

```sh
python3 -c 'import hashlib,json,pathlib; rows=json.load(open("cache-report.json", encoding="utf-8"))["rust_tests"]; [pathlib.Path(r["uuid"]+".xml").write_bytes(r["junit"].encode()) for r in rows]; assert all(hashlib.sha256(r["junit"].encode()).hexdigest()==r["sha256"] for r in rows)'
```

作业摘要按平台和范围列出通过、失败、跳过、未执行、超时、异常退出及最慢十项。用例身份由包、目标和全名组成。seconds 为 nextest 的执行墙钟秒数，list_seconds 含清单准备，wall_seconds 含命令启动。peaks 根据 JUnit 的毫秒时间戳统计实际重叠，去掉末端一毫秒的舍入误差。文档测试看快速通道的独立退出码，Host 冒烟看 suites，历史来源看 programs。预热没有测试报告。

工件外层索引仍为 v1，测试程序新增独立的 nextest v1 记录及摘要。旧索引缺少它时仅补建相应测试。辅助程序 `aux-cargo-cm` 与作者测试一起验证和恢复。当前无需分发额外动态库，遇到未登记的动态库时拒绝执行。只调整分组或超时不改变编译指纹，每轮重新清点并运行用例。可在对应原生平台用 `cargo xtask ci verify-preparation windows-x64` 检查恢复矩阵，`cargo xtask ci verify-test-move windows-x64` 核对工作目录迁移。

### 独立运行 Host 套件

同一 checkout 先完成 `setup,compile` 和 `test`。compile 使用 nextest 生成二进制清单。test 先验证 `target/ci-programs.json` 和本轮 `ci-cargo.json`、`ci-binaries.json` 的摘要，然后将这两份元数据交给 nextest，在所属包目录运行并从预编译动态库导出 `target/host-fixtures/`。恢复或编译丢失的程序需回到准备阶段。冒烟不会调用 Cargo 编译 Host 或 mod。

在 Linux x64 上分别验证翻译和预算，也可以合并执行。在一次调用中，即使前一个套件失败，后面的套件仍会执行，最终进程返回失败。以下命令中的 `--cache` 要和同次准备保持一致。

```sh
cargo xtask ci linux-x64 --stage smoke --cache sccache --suites translation
cargo xtask ci linux-x64 --stage smoke --cache sccache --suites budget
cargo xtask ci linux-x64 --stage smoke --cache sccache --suites translation,budget
```

若最后一次冒烟有失败项，执行 `cargo xtask ci linux-x64 --stage smoke --cache sccache --suites failed` 仅复验失败项。单项调试不允许打包。需要打包时，先在相同 checkout 执行不带 `--suites` 的完整 smoke。派发任务只读取固定计划，不能用命令行覆盖它。

| 套件 | 检查及依赖 |
| --- | --- |
| `cli` | 使用 `host_smoke.py` 对照上游版本、帮助、诊断及 home 目录 |
| `extensions` | 扩展点、命令、工具及搜索替代，POSIX 上也使用共享 PTY |
| `model-io` | `resume` 和 `tools` 验证会话恢复及工具历史，POSIX 上另运行 `translation` 和 `budget` |
| `translation`、`budget` | 可分别验证翻译切换及预算耗尽后的恢复，均依赖共享 PTY |

检查 `target/cache-report.json` 的 `steps.smoke` 和 `suites`。每项的 `status`、`seconds`、`error` 标记结果、耗时与失败原因。用 `inputs` 比对当前脚本、共享函数、夹具、执行环境、目标参数和二进制 SHA-256。`action=executed` 表示本次执行，`reused` 可沿 `source.url`、`run`、`attempt`、`id` 和 `digest` 追溯到执行记录。

第三版用 `flow.reservations` 查协调记录，`flow.productions` 查原始生产和尝试，`results[].choice` 查当前选择和继承依据。只接受同一授权范围内与当前执行输入相符的原始记录，索引中的最近 8 项按执行范围分别核对。新失败、取消、缺页或未决的执行不能被旧通过覆盖。修改共享 PTY 会使所有依赖它的套件重新执行。使用 `retest` 时重新跑选中范围，复用合格程序。

### 编译单元和复用

`cargo xtask ci fingerprints windows-x64` 预览当前机器的输入清单。平台名应与实际机器相符。未准备上游时 Host 会标记为不可复用。`cargo xtask ci verify-preparation windows-x64` 在临时目录用小型 Cargo 工程实测各单元的编译次数，恢复并执行测试程序。它不承担真实 Codex Host 的平台验收。

| 编译单元 | 需要重新编译的输入举例 |
| --- | --- |
| Host | 上游固定提交、补丁内容与顺序、Host 及 cm-cli、cm-runtime、ABI 的源码和构建输入、上游锁文件 |
| 单个测试 mod | 自身源码、独立锁文件、SDK、ABI、mod 专用编译配置 |
| 工作区测试程序 | 所属包、测试与夹具、依赖闭包、工作区锁文件、编译时嵌入的文件 |

共同输入包括目标架构、运行环境、工具链、特性、编译参数、流水线及指纹版本。无法确认输入范围时重编。只改 Host 验收脚本里的 Python 断言不改变这些程序的编译输入，验收使用新脚本。测试用程序以本轮运行编号、尝试号和 `cm-units` 标识。清单中每项记录独立指纹与 SHA-256。调度端核对工作流分支、提交、PR、目标分支和产物来源后才允许使用。普通未命中、过期和服务暂时不可用时回退。权限错误、来源不符或摘要错误会终止恢复。

#### 怎样判断是否需要重编

| 改动 | 编译判定 | 验收判定 |
| --- | --- | --- |
| 独立的 Rust 断言或作者测试 | 补建该测试和必须同源的辅助程序。由测试条件独占且没有被其他代码读取的文件不进入 Host | 按新清单验证 |
| Linux x64 的 `cm-runtime` 测试专用断言或生产 Rust 函数 | 两者都不重跑构建脚本。仅后者重编库并改变 Host 输入 | 测试断言变更要重编并运行对应测试 |
| Windows x64 的 `windows-loader.c` 或 `windows-loader.h` | 重跑脚本、重建原生对象和静态库、重新链接使用方。保留 `cc` 的工具与环境监听 | 核对原生对象、静态库和最终程序 |
| `crates/cm-runtime/build.rs` | 重编并执行脚本。未审阅的摘要进入 `unknown`，拒绝沿用旧程序 | 复核脚本读取范围后才能更新 `approved_script` |
| Python 断言、共享夹具、nextest 分组、过滤或超时 | 编译输入不变时可以恢复 | 重新执行受影响的套件或 Rust 范围 |
| 生产源码、补丁顺序、锁文件、嵌入版本 | 逐目标沿依赖闭包失效。生产代码读取测试文件也要计入 | 核对程序摘要与选择范围 |
| 架构、工具链、链接参数或构建环境 | 当前编译配方和环境都相容时可恢复。存在不明宏或动态路径时补建对应单元 | 在实际执行环境重新核对 |
| 调度顺序、摘要格式或模板版本 | 汇总文案不影响 Host。模板仍须通过可信版本检查，来源不明时拒绝 | 独立核对本次计划、原始运行和尝试号 |

用 `cargo nextest run --locked -p xtask` 检查输入差异和中断计量。编译指纹 v2 按文件和字段排序。对照 `input_changes` 可定位旧记录不同的 `source/` 与 `input/` 字段，`unknown` 列出无法确认的输入。执行指纹另含实际测试二进制与配套文件、选择清单、忽略原因、执行器摘要、profile 和环境。运行号、尝试号与原始 JUnit 摘要随执行证据保留。

`compiler_runs` 在命令成功启动后落盘。每条记录可以生成多个单元，`compile_counts.host` 等于日志中 `CM compile unit=host` 的次数。中断时保留已启动的次数，恢复计零。用 `transfers` 查看解包和暂存字节，传输成本按实际工件的压缩字节另计。

生产成本按构建库、原始运行号和尝试号去重。排队时间包括等待分配作业的间隔，runner 占用按实际作业时长累加，共享等待只记入订阅者，用户等待按候选从提交检查到汇总的墙钟计算。并行时间会重叠，不能相加得到端到端耗时。缺少时长的尝试单列为 `unmeasured`。

| 模式 | 测试程序 | 编译缓存 | 依赖缓存 |
| --- | --- | --- | --- |
| `auto` | 复用已核验的同范围程序，按缺口验收 | 可恢复 | 可恢复 |
| `retest` | 复用已核验的同范围程序，选中范围重新执行 | 可恢复 | 可恢复 |
| `rebuild` | 重编 | 可恢复 | 可恢复 |
| `clean` | 重编 | 跳过 | 可恢复 |
| `cold` | 从空目录重编 | 跳过 | 跳过 |

旧版整体工件保留原始的 7 天上限。第三版各类工件的上限见下文。测试程序上传失败会失去复用资格，当前独立验收证据完整时仍按实际测试结论判定。反向演练可在手动入口选择 `artifact-probe` 和 `rebuild`，它在测试阶段故意失败。核对测试程序在测试前完成上传，报告中有 ID 和摘要，且没有正式包。正式推送包保留 14 天，缓存报告保留 90 天。维护线、标签、补发、macOS 与 mbx 仍走独立入口。标准库必交包上传失败或缺失时对应平台失败。

### 普通 main 推送与补包

例如维护者的 PR 在 Linux ARM64 已通过 Rust 及六项 Host 套件。合入后以实际提交重新计算必需输入和执行范围。只有原始运行、模板、程序、执行摘要、最近结论和有效期仍合格时，才能采信这七份记录。

- 缺程序时由构建库 `main` 补建，缺验收时只实跑缺项。PR 和普通推送共用同一套编译输入定义。只有与已核验模板配套的执行环境才能共享结论。
- 只缺正式包时，在该标准库查看 `delivery` 作业。计划只含 `package` 和 `report`，重新检查七份执行记录和一份 Host 原件，从实际提交读取许可证与 NOTICE，写出 `cm-linux-arm64.tar.gz`。报告的 Host 编译及测试启动次数应为零。严禁把 PR 的测试包当作正式交付物。
- 同一提交再次推送时，核验原包、原始运行和上游证据。包已过期则重新打包。摘要冲突时停止并保留审计记录。检查 `cm-cache-standard` 中的 `ci-main-results.json`，按 `flow.productions`、`flow.results`、`deliveries` 分辨原始生产、实跑或继承及实际交付。

### 检查和维护模板

在已登录且能读取组织仓库的环境运行以下只读命令。两种渲染命令只输出 YAML，`workers` 的三条命令使用同一套模板检查全部 24 个入口。

```sh
cargo xtask ci render-shell DS-Dev-Org/CM linux-x64 standard
cargo xtask ci render-shell DS-Dev-Org/CM linux-x64 standard --test
cargo xtask ci workers status
cargo xtask ci workers diff
cargo xtask ci workers check
```

每行显示仓库、分支、实际提交、文件路径、协议版本、预期版本、预期模板 SHA-256 和状态。未创建的分支标为 `missing-branch`，提交显示 `-`。`diff` 显示远端文件到本地模板的差异。分支或文件缺失、内容漂移或额外工作流都会让 `check` 返回非零。只在所有入口均为 `ok` 时视为部署一致。

维护者先审阅差异，再从可信的本地 checkout 用有工作流写权限的身份执行 `cargo xtask ci workers sync --test`。首次同步以匹配的正式模板提交为父提交，仅创建测试分支。正式模板维护单独执行 `cargo xtask ci workers sync --production`。普通 PR 和工作流不能运行同步。重复同步相同文件不会创建提交。同步后再运行 `workers check` 并核对另一分支的 SHA 保持不变。

### 切换前验证与回退

1. 保存 `workers status` 的 24 行基线，按上节同步测试入口。先向各测试库派发仅含 report 的 protocol 计划。检查路由中的源码、调度、工作流提交和只读标志。检查不应检出源码、恢复缓存或编译。
2. 在标准 linux-x64 用固定 PR 合并提交跑完整验收，按需显式检查 package。用手动 `artifact-probe` 单独验证上传后失败。对同一 PR 重跑时逐项检查复用来源与编译次数，再验证 linux-arm64、windows-x64、windows-arm64。检查标准库与 mbx 的缓存写入均被禁止。只按核对过的运行号取消当前演练，保留失败和取消记录。
3. 用 `cargo xtask lint --host-ci` 列出主仓库工作流通向直接编译的路径。常规 `cargo xtask lint` 也执行这项检查。切换时同时移除旧调用、启用调度、清理和合入检查，复查主仓库直接编译次数与每平台派发次数。
4. 若模板或入口提交变化，暂停受影响的派发。比对 `workers diff` 与保存的提交，从已审阅的兼容版本恢复调度和测试模板。只同步 `--test`，重新核对正式分支头、协议检查及原 PR 范围。没有可用的兼容版本时保留未通过状态和诊断，不在主仓库补编 Host。

#### 第三版协议演练

切换前保留实际部署版本。核对 `cargo xtask ci workers status`、`diff` 和 `check` 列出的 12 个库、分支、固定 `build.yml` 与模板摘要。在维护窗口单独更新获准的入口，先在 `ci-test` 检查新旧计划和回退，再核对正式入口。出现模板漂移时停止该库的派发。PR 无同步或清理权限。

- 升级普通推送前核对维护差异。仅四个 Linux 与 Windows 标准库的正式入口变为 `1+3`。确认旧批次退出后同步选定的生产模板，复查其余分支与原提交一致，再切换 CM 默认分支。回退时先停止新派发，恢复对应调度和已核对的模板并复查。未完成的摘要核验不能作为回退后的通过结论。
- 协调作业按受信任的工件写入时间选择快照。分页缺失、时间冲突或身份不符时停止。首次读取旧版可能分叉的记录时只保存审计引用。单次协调请求可排队 30 分钟，启动后另留 6 分钟核对。超时先查原请求、运行编号和订阅，不能直接重复派发。
- 生产使用 `produce`，验收使用 `accept`。检查计划中请求编号、代次、目标、信任范围，以及每份程序的来源。两种运行各有独立 GitHub 地址。派发响应丢失时按请求编号查询原作业，无法确认唯一运行时保留待查状态。
- 发生替换、取消或快速检查失败时，在 `cm-coordinate.yml` 的受信任快照中检查退订事件。终止过期验收，保留还有订阅者的生产。最后退订满 300 秒，由独立清理任务复核代次、在用关系和真实运行状态，再撤销发布资格并取消。维护者强制停止时先按请求编号、代次和运行链接核对，再在 GitHub 取消该生产运行，保留审计记录。手动取消不重试。
- 六端按[实际环境输入](docs/ci-environment.md)逐项核验。独立程序可来自不同镜像，同一测试单元的配套文件须同源。仅日期变化不补编。确认实际工具冲突后先补缺项，仍有冲突时每平台每批最多整批生产一次。
- Linux 单独运行 CLI 且有可核对的 Rust 通过记录时，不需要下载夹具。此时归档可以省略空目录。扩展和模型输入输出套件仍需要实际夹具，不能用空目录代替。
- 长时间无进度时查询具体作业、尝试号、步骤与 GitHub 失败注释。确认基础设施故障并撤销旧发布资格后才能接管，生产和验收共享每平台一次的重试预算。确认旧代次没有覆盖本次发布。发现重复生产、漏测或权限异常时停用共享，恢复已核对的调度和模板版本。拒绝有问题的工件，使用独立请求重新验收。
- 生产记录按原始工件计费，Host 最长 30 天，测试程序及配套文件、测试 mod 最长 14 天，临时传输 1 天，结构化报告 30 天。引用不延长保留期。先处理过期项和闲置临时传输，保护活跃订阅与高价值 Host。正式推送包继续保留 14 天，正式缓存报告和发行审计另行管理。
- Rust 程序按作者及辅助程序、作者工具与 xtask、核心库、运行时、扩展、状态和 SDK 七组保存。Host 与各测试 mod 单独存放。新增 mod 时登记上传组，逐组核对新目录中的清单、文件长度、摘要和关联的原始上传。新格式缺少清单属于完整性错误。

### 正式构建与缓存维护

主仓库的 main、`release/*` 和 `v*` tag 触发六个标准库，main 同时运行 mbx。每次派发前核对构建库模板，构建库读取同一份派发计划。main 与配置的最新维护分支仍需逐库授权、预留和编译核验才可写缓存。标准构建产物保留 14 天，缓存报告保留 90 天。

在 Actions 里从 main 手动运行 **CM 六平台构建** 即可预热，也可以执行 `gh workflow run cm-build.yml --ref main`。预热只准备环境和编译。工作流每周一和周四 UTC 03:13 自动预热。

主仓库运行的 **summary** 作业按平台并排列出两条流水线的编译耗时、命中、恢复和保存结果及构建库用量，并分别列出作业结论、工作区测试和 Host 冒烟。mbx 对照可能在冒烟失败后仍返回作业成功，对照统计会把这次验收计为失败。超过 9 GB 的库会显示提示。每个构建库也上传自己的 `cache-report.json`。

用包含 Actions 权限的组织 App 安装令牌运行以下命令。设置 `GITHUB_REPOSITORY` 和 `GH_TOKEN` 的方法与手动派发相同。

```sh
cargo xtask ci cache list --platform linux-x64
cargo xtask ci cache usage
cargo xtask ci cache prune --platform linux-x64 --generation g1
cargo xtask ci cache compare --last 10
```

`prune` 默认只读。手动删除还需对应库的开关、可信维护作业、有效的 `--preview` 编号与 `--yes`。构建库仅报告旧快照，主仓按引用与预算重新核对。mbx 保留读取，关闭无法复核的后置保存。详见[存储维护](docs/ci-storage.md)。对照命令只统计 main push，预热不会计入热构建中位数。

升级 sccache 时更新 xtask 平台表中的版本和各归档的 SHA-256。升级 mbx 时改同一平台表读取的 `xtask/src/ci/mbx-version.txt`。构建库模板从派发计划读取这些版本。

环境探测、复用判定和历史故障回放见[CI 环境维护](docs/ci-environment.md)。

## 更新 Codex 集成

在仓库根目录运行 `cargo xtask upstream sync`。它在 `target/upstream/codex` 建立 `upstream.toml` 指定的分支。Codex workspace 通过相对路径引用 CM crates，修改 CM 源码后可直接重建。

在集成分支编辑和提交钩子。从 CM 仓库根目录运行 `cargo xtask upstream export` 生成补丁，再用 `cargo xtask upstream check` 检查应用顺序、导出结果和钩子。无法写成钩子的上游改动在 `integration/codex/EXCEPTIONS.md` 登记原因。
