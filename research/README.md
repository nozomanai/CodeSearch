# UE 文本搜索实验记录

[回到调研结论](../RESEARCH.md) · [使用 Rust MCP 服务](../README.md)

## 条件编译提示复测

[实测结论](../plan/CodeSearch-GuardLines-Results.md) · [汇总数据](guardlines-results.json) · [MCP 对照脚本](guardlines.py) · [Clang 词法对照与预处理](guard_reference.py)

从仓库根目录运行。脚本中的断言、原文片段与行号针对报告所用的 UnrealEngine-Angelscript 提交。需要 Python 3.10+、Git 和两版 Release 程序。以下例子使用本机的旧版备份。去掉 `--before` 可只验新版，去掉 `--clang` 则只测 MCP。正常使用 CodeSearch 无需 Clang。

~~~powershell
python -B research/guardlines.py `
    --engine D:/PROGRAM/SOFT/UE/UnrealEngine-Angelscript `
    --exe bin/codesearch.exe --before bin/codesearch.exe.before-guard-lines.bak `
    --clang D:/PROGRAM/VS/IDE/VC/Tools/Llvm/x64/bin/clang.exe
~~~

若没有历史构建，用 `cargo build --release --workspace --bins --locked --no-default-features` 编译关闭扩展的对照版，复制 `target/release/codesearch.exe` 到单独路径，再执行 `.\scripts\build.ps1` 生成启用扩展的版本。两种对照的含义不同，记录时注明使用哪一种。

- 两版分别以 `--no-watch --engine-root` 启动常驻服务。复用下文的抽样算法，在引擎 Git 跟踪的 C++ 文件中抽取 300 个查询，测一次首轮和五轮热查询。每个查询只取第一页。另对原报告引用的 40 个文件分别遍历两种格式的全部页，检查行列、词编号、顺序和每条条件链。合成负载各重复 31 次，按每次读完所有页的时间统计。
- 传入 `--clang` 时，以 C++23 模式读取原始词法单元，保留各分支并跳过注释与字符串中的伪指令。另用 `-E -P` 切换两个开关，核对真实的 World Partition 片段和四种指定包装宏的调用。脚本只打印汇总统计，每个构建一行 JSON。
- 加 `--full` 会在默认排除规则下遍历 `Engine/Source` 与 `Engine/Plugins` 中受 Git 跟踪的 C++ 文件。逐文件核对 MCP 搜索 `#` 或 `%:` 得到的每一条命中，包括没有条件指令的文件，并确认每个分支起点至少被提示一次。全量词法分析需要较长时间，复测期间应保持引擎工作树不变。

## v0.1.0 服务复测

在项目根目录构建 Release 后，执行下面的命令。计时从写入请求开始，到收到完整的 stdio 响应结束。每次都实际调用 search_source，不包含大模型生成时间。建库、握手和常驻内存另列。默认启用文件监听，最多 10 条、每文件每轮 2 条。热文件缓存，未主动清缓存。此复测独立于下面的调研程序。

~~~powershell
python -B research/mcp_bench.py --exe bin/codesearch.exe --game D:/PROJECT/UE/LyraStarterGame --engine D:/PROJECT/ue_index
python -B research/mcp_bench.py --exe bin/codesearch.exe --shared --game D:/PROJECT/UE/LyraStarterGame --engine D:/PROJECT/ue_index
~~~

[端到端脚本](mcp_bench.py) 仅为复现同一批 300 条测试词而使用旧 manifest。Rust 服务只接收两个源码根目录，按默认扩展名和目录规则自行发现文件。旧样本和当前默认索引范围有差别。固定词各跑 9 次，抽样项各跑 1 次。[直连](mcp-results.json) 和 [Windows 共享](mcp-shared-results.json) 的时间单位为毫秒、空间为字节，最大响应长度包含 JSON-RPC 封装与换行。两组各有一个客户端，分别测量，不用两组结果相减估算单次管道开销。

共享测试会启动独立命名的临时 host，直到就绪后才启动 connect。readyMs 计主进程启动到就绪，handshakeMs 计桥接进程启动到握手，memoryBytes 与 bridgeMemoryBytes 分别记录这两个进程。结束时关闭临时进程。直连测试在建库期间握手，readyMs 和 handshakeMs 都从启动同一服务进程起算。

## 实现前的调研

2026-12-26，Windows，i7-13700，Python 3.14.7，SQLite 3.50.4，ripgrep 15.2.0，Rust 1.99.1 Release。程序只读源码和旧索引清单，在进程内临时建索引。输出保留测试词、计时和统计，抽样源代码与完整路径不落盘。这里没有 MCP 服务、持久化、监听器或产品 CLI。

## 口径

- 主样本为 `D:\PROJECT\ue_index\.mcp-cpp-project-indexer\manifest.json` 中的 116,775 个文件。按清单顺序，包含 34,508 个路径带 `/ThirdParty/` 的文件。约 3,011 万行来自清单统计，字节数由本次读取得到。对照不对路径做重新排序。rg 由自身遍历，在计时前用集合相等断言校验范围。
- 混合样本在清单后追加本机 LyraStarterGame 的 Source 和 Plugins 下、路径含 Source 的同扩展名文件，排除 Intermediate、Binaries 和 Saved。新增 707 个文件、2,673,191 字节。它能验证跨工程检索，大型游戏项目的额外负载还需另测。
- 使用热文件缓存，未主动清空系统缓存。参考项目直接调用 `LoadedProjectIndex.search_source`，包含清单过滤，不含加载清单与 MCP 合批、序列化、传输。首轮另列。rg 每次启动新进程，使用 `-F -c` 统计全部命中行，包含遍历和进程开销。在稀有串与空结果上各方案都必须完成全部必要检查。参考项目与 rg 的慢查询各测 3 次取中位数。
- [Rust 实验](probe.rs)按原始字节和 LF 分行，去掉 CRLF 的 CR。每个匹配行只返回首次命中，包括文件序号、从 1 开始的行号与字节列号、整行字节。索引把 ASCII 字母统一小写，核对阶段按选项决定大小写。14 个文件含非法 UTF-8 字节，未按编码转换。原项目的 Python splitlines 和 Unicode 正则语义与此有差别。
- Rust 固定词每种策略先跑一次，之后取中位数。单线程内存扫描 5 次，内存原文和逐文件 LZ4 解压各 31 次，回读文件 9 次。均按顺序找 21 行，模拟返回前 20 行加是否截断。另测 8 线程内存全扫 9 次，它会收集全部命中行，只测大小写敏感且不超过 10,000 条结果的词。固定词先逐一断言索引与直接扫描的**完整命中行、位置、内容及顺序**相同，计时在断言之前结束。磁盘、压缩与常驻策略在同一进程中对照，实际同时持有多个副本。容量分项不等于进程峰值。
- [SQLite 实验](sqlite_probe.py)为内存 FTS5 表，每文件一行，只存索引。使用 `tokenize='trigram', content='', detail=none, columnsize=0`，将查询拆为独立加引号的三字符词项并用 AND 连接，再按 rowid 取原文逐行验证。固定词使用文件回读，热跑后取 9 次中位数。数据库活跃页大小为总页数减自由页数再乘页大小。构建耗时包含读取、解码和整理。没有测 SQLite 持久化写盘或冷启动。
- 300 条抽样项按固定种子打乱 .cpp 文件，取 100 对不同的 `限定名::方法(` 和方法名第 2 至 7 字节，限定名与方法名均为 ASCII 标识符形状。再把本条限定名和下一条方法名组合出 100 次猜测。没有识别语法或标注定义。它们模拟搜索，不代表用户真实请求分布。每种策略每条测一次并轮换执行顺序，返回到第 21 行为止。Rust 的四条路径逐项比较结果，SQLite 两条路径也逐项比较，跨语言比对查询组别、编号、长度、核对文件数和返回行数。P95 为从小到大第 ⌈0.95 × N⌉ 个值。

## 结果文件

| 文件 | 说明 |
| --- | --- |
| [reference.jsonl](reference.jsonl) · [ripgrep.jsonl](ripgrep.jsonl) · [sqlite.jsonl](sqlite.jsonl) | 毫秒，含分次结果。参考项目和 SQLite 的 result 分别为检查文件数和返回行数，rg 记命中行总数 |
| [ue.log](ue.log) · [ue.csv](ue.csv) · [checks.jsonl](checks.jsonl) | 主样本的建库、固定词与独立 rg 行数校验 |
| [combined.log](combined.log) · [combined.csv](combined.csv) | UE 加 Lyra。单独复测后，19 项的候选文件数、候选字节数、命中文件与行数、实际核对文件数均与首轮相同 |
| [sample.log](sample.log) · [sample.csv](sample.csv) · [sample_fts.log](sample_fts.log) · [sample_fts.csv](sample_fts.csv) | 混合样本的 300 次抽样和建库记录 |

CSV 的 `*_us` 为微秒，除以 1,000 得到毫秒。`first_posting` 是最短倒排表长度，`candidates` 为全部片段求交后文件数，`candidate_bytes` 为其字节总量，`checked_to_21` 才是收集第 21 行或读尽候选时核对的文件数。短于 3 字节的词直接扫描。`ram_8_full_us` 留空表示未测。

## 复现

在本机 PowerShell 7.4+ 的本目录运行。两个脚本支持从标准输入消费 UTF-8 路径清单。以下命令会更新本目录中的同名测量结果。离线构建依赖本机已有的 Cargo 缓存。

```powershell
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$game = 'D:\PROJECT\UE\LyraStarterGame'
cargo build --release --locked --offline
cargo test --release --locked --offline
python -B baseline.py ref > reference.jsonl
python -B baseline.py rg > ripgrep.jsonl
python -B baseline.py list | .\target\release\probe.exe > ue.csv 2> ue.log
python -B baseline.py check > checks.jsonl
python -B baseline.py list | python -B sqlite_probe.py > sqlite.jsonl
python -B baseline.py list --extra $game | .\target\release\probe.exe > combined.csv 2> combined.log
python -B baseline.py list --extra $game | .\target\release\probe.exe --sample > sample.csv 2> sample.log
python -B baseline.py list --extra $game | python -B sqlite_probe.py --sample > sample_fts.csv 2> sample_fts.log
python -B summary.py
```

[基准入口](baseline.py)接受 `--root` 与 `--ref` 更换引擎副本和参考项目位置。清单、源文件应在测试期间保持一致。若清单或排除规则有变化，先确认 rg 校验通过。
