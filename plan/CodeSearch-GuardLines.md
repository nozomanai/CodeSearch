# CodeSearch · 搜索命中的条件编译提示 `guardLines`

**设计草案 v0.1 · 2026-12-27 · 尚未实现**　｜　[问题来源](UE-WorldPartition-CodeSearch-MCP.md#L45) · [搜索接口](README.md#搜索接口) · [查询与分页](docs/architecture.md#为什么不会把候选误报成结果)

**首版提议**　在 C/C++ 的 `search_source` 命中上自动附加疑似外围条件的行号。例如第 206 行命中带有 `"guardLines":[88]`，AI 就知道判断运行时行为之前还要读第 88 行。CodeSearch 提供位置，AI 通过现有的 `read_source` 或 `read_ranges` 核对原文和目标构建。

**字段缺失不能证明代码会参与编译。** 提示只覆盖当前文件中疑似包裹命中行的预处理分支，可能误报或漏报。

## 1. 要避免的误判

[World Partition 实测](UE-WorldPartition-CodeSearch-MCP.md#L58)中，搜索 `UWorldPartitionLevelStreamingDynamic::RequestLevel` 命中了第 206 行的定义和第 333 行的日志。两行都在第 88 行的 `#if WITH_EDITOR` 与第 629 行的 `#endif` 之间。即使读完函数体，也可能看不到这对指令。

如果目标构建的 `WITH_EDITOR` 为 0，这个重写就不参与编译。AI 应核对头文件中的声明，并继续查找继承链中适用的实现。仅凭搜索预览，很容易把编辑器专用逻辑写进打包游戏的分析结论。

| 提示方式 | AI 还需要做什么 | 取舍 |
| --- | --- | --- |
| 文件级 `hasGuards: true` | 从整个文件找出哪些指令与命中有关 | 报告直接链接的 40 个 C++ 源文件和头文件中，39 个有疑似条件指令，区分度低 |
| 命中级 `possibleGuard: true` | 在同一文件再次搜索、配对指令 | 能提示风险，但丢掉了扫描时已经找到的位置 |
| 命中级 `guardLines: [88]` | 按行号直接读取条件 | **首版选择**，复用现有读取工具 |
| 读取时返回完整条件栈和切换点 | 核对条件与目标构建 | [原报告的备选方案](UE-WorldPartition-CodeSearch-MCP.md#L60)，留待验证搜索提示是否足够 |

首版不增加请求参数，不改读取接口、倒排索引、建库或文件监听。不展开宏、不解析函数、不推断宏值，也不按条件过滤命中。宏生成的函数、跨文件包含条件和模块构建规则在本次范围之外。

## 2. 响应约定

| 项目 | 草案约定 |
| --- | --- |
| 位置 | `files[].matches[].guardLines` 或 `files[].blocks[].hits[].guardLines`，每条命中独立持有 |
| 格式 | 可选的非空正整数数组。同一文件、同一快照的物理行号，从 1 开始，按源码顺序升序去重 |
| 含义 | 建议回读的候选指令位置。包含各层开头，以及到当前分支为止的同级 `#elif`、`#else`，不含已闭合的条件块 |
| 省略 | 未发现候选、文件类型未启用或无法提供提示时省略。调用方不能据此断言没有条件 |
| 兼容 | 保持字面量命中、排序、列号、`queryIds` 和页内 `order` 语义。命中注释、字符串或日志时同样保留结果 |

以下为拟议的 `matches[]` 单条结果。查询使用限定名，命中从第 6 列开始。

~~~json
{
  "line": 206,
  "column": 6,
  "text": "bool UWorldPartitionLevelStreamingDynamic::RequestLevel(UWorld* InPersistentWorld, bool bInAllowLevelLoadRequests, EReqLevelBlock InBlockPolicy)",
  "guardLines": [88]
}
~~~

同一个 `blocks[]` 可能跨分支。下面的合成样例查询 `Tick`，设置 `contextLines: 1`。第 2 行与第 4 行共用上下文，但第 4 行还要核对第 3 行的 `#else`。

~~~json
{
  "startLine": 1,
  "endLine": 5,
  "text": "#if WITH_EDITOR\nTick();\n#else\nTick();\n#endif",
  "hits": [
    {"line": 2, "column": 1, "order": 1, "guardLines": [1]},
    {"line": 4, "column": 1, "order": 2, "guardLines": [1, 3]}
  ]
}
~~~

## 3. AI 如何核对

1. 搜索得到命中后，按 `root`、`path` 汇总并去重提示行。定义与日志都指向第 88 行时，只需读一次。
2. 将搜索响应的 `generation` 传给 `expectedGeneration`，用 [`read_ranges`](README.md#批量读取多个区间) 一次读取条件和命中正文。示例中的 `1` 仅代表报告当时的快照。
3. 若遇到续行，读到条件表达式结束。若遇到 `#elif` 或 `#else`，核对前序分支。出现 `stale_generation` 时重新搜索，避免将旧行号套到新源码。
4. 根据目标构建核对宏值。缺少构建信息时，保留条件式结论。即使没有提示，对影响运行时路径的关键重写仍应核对声明与实现。

~~~json
{
  "root": "UnrealEngine-Angelscript",
  "expectedGeneration": 1,
  "ranges": [
    {"file": "Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionLevelStreamingDynamic.cpp", "startLine": 86, "endLine": 92},
    {"file": "Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionLevelStreamingDynamic.cpp", "startLine": 206, "endLine": 210},
    {"file": "Engine/Source/Runtime/Engine/Public/WorldPartition/WorldPartitionLevelStreamingDynamic.h", "startLine": 54, "endLine": 57}
  ]
}
~~~

建议在 [MCP 工具描述](src/mcp/protocol.rs#L37) 中增加以下说明，确保模型知道提示的局限。

> For C/C++ hits, guardLines lists possible enclosing preprocessor directives by line number. Check these lines with read_source or read_ranges before drawing build-specific conclusions. Missing guardLines does not establish unconditional compilation.

## 4. 最小实现思路

从命中行的上一行开始，在快照原文中向上扫描。首版可按物理行识别指令，允许行首缩进和 `#` 后的空白，按完整指令名匹配。保留一个配对深度和一组候选行号。

| 反向遇到的指令 | 处理 |
| --- | --- |
| `#endif` | 深度加一，开始跳过一个已经闭合的条件块 |
| `#if`、`#ifdef`、`#ifndef` | 深度大于零时减一。否则记录这层的起始行，继续寻找更外层条件 |
| `#elif`、`#else` | 仅在深度为零时记录，继续查找同级前序分支与起始行 |
| 其他行 | 跳过。结束后将候选行号恢复为源码顺序 |

例如外层从 L88 开始，内层 L120–140 已闭合，命中在 L206，预期只返回 `[88]`。若命中改到内层 L135 的 `#elif` 之后、L140 之前，预期返回 `[88, 120, 135]`。只找最近的 `#if` 会漏掉外围条件或读反分支。

**已知局限**　注释或原始字符串中的伪 `#endif` 可能抵消真正的 `#if`，造成漏报。续行、宏体、未配对指令也可能干扰扫描。先用反例记录误报和漏报，再决定是否改为从文件头正向扫描并维护词法状态。直接调用读取工具绕过搜索时，首版没有提示。

### 接入位置和成本

- [`Hit`](src/search/lines.rs#L29) 已有快照全文、行号和行首字节偏移。建议在 [`PageBuilder::push`](src/search/page.rs#L261) 通过页满检查后、计算响应体积前扫描。去掉邻行重试时复用结果。跳过游标之前的旧命中时不做分析。
- [`Line` 和 `BlockHit`](src/search/page.rs#L96) 同步增加可选字段，[`Block::with_hit`](src/search/page.rs#L194) 合并上下文时逐条传递。沿用 [`Scan::round`](src/search/mod.rs#L420) 的时间预算和取消机制，避免扫描大文件时阻塞取消。
- 提示参与 [双层 JSON 转义和分页计费](docs/architecture.md#L39)。搜索整帧含换行仍须 ≤ 4096 字节。当前页放不下就把整条命中留给下一页。若空页单条去掉邻行后仍因提示超限，建议整组省略提示并重试，避免返回残缺分支链或丢掉命中。
- 反向查全外层条件最坏要扫到文件头，同一文件多个命中可能重复扫描。先测实际代价，再决定是否按请求为同文件复用一次正向扫描。暂不新增常驻缓存。

## 5. 回归样例与验收

本机 UE 样例沿用[原报告的引擎版本](UE-WorldPartition-CodeSearch-MCP.md#L22)。以下为预期值，尚未运行新增功能。常规 CI 使用合成源码，不依赖引擎工作树。

| 文件与命中行 | 预期 `guardLines` | 防止的错误 |
| --- | --- | --- |
| `WorldPartitionLevelStreamingDynamic.cpp` L206，`RequestLevel` 定义 | `[88]` | 看不到远处的 `#if WITH_EDITOR` |
| 同文件 L333，同名日志 | `[88]` | 将提示误当成函数定义识别 |
| 同文件 L666，`Activate` | 省略 | 把 L629 已结束的分支带入后续函数 |
| 同文件 L71，`OuterWorldPartition` 赋值 | `[64, 70]` | 漏掉 `#else`，读反条件 |
| 同文件 L776，`PostLoad` | `[775]` | 忽略 `#if !WITH_EDITOR` 中的取反 |
| `WorldPartitionLevelStreamingDynamic.h` L56，重写声明 | `[54]` | 只核对实现，遗漏声明条件 |

- [ ] 在 [搜索测试](tests/search.rs) 中覆盖嵌套、已闭合内层、多重 `#elif`、`#else`、缩进、CRLF、同一行多词和跨分支合并。单独记录伪指令和续行反例。
- [ ] 用 [独立匹配对照](tests/oracle.rs) 比较两种格式的全量分页结果。允许分页边界变化，拼接后原始命中、顺序和词编号应一致，无遗漏、无重复。
- [ ] 在 [stdio 测试](tests/stdio.rs) 验证工具说明、整帧上限、超长条件链降级、续页和同代次回读。
- [ ] 按 [现有基准](research/README.md#L5) 对比改动前后中位数、P95、最大响应字节和总页数。补测大文件尾部无外围条件、同文件密集命中、多文件常见词。文件大小不能代替耗时数据。

## 6. 下一轮待定

| 决策 | 当前倾向 | 需要的证据 |
| --- | --- | --- |
| 哪些扩展名默认启用 | 先验证 UE 的 `.cpp`、`.h`，再确定其他 C/C++ 后缀范围 | 对照[现有扩展名](src/config.rs#L100)和项目使用情况 |
| 是否区分未检查与未发现 | 首版统一省略。若模型经常将缺失理解为无条件，考虑显式标记不确定 | 观察 AI 对缺字段、超限和伪指令样例的判断 |
| 是否限制扫描量或增加复用 | 先保留远距离条件，避免固定回看行数 | 对比重复反向扫描与单请求正向扫描的延迟、漏报率 |
| 是否扩展到读取工具 | 先仅在搜索命中上提示 | 统计直接按行读取时仍然发生的误判 |
