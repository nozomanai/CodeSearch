# 从联机传送门追到可见性确认 · CodeSearch MCP 第二轮 UE 源码实测

2026-12-27　｜　UE 5.9.0 工作树　｜　[上一轮 GAS 报告](UE-GAS-CodeSearch-MCP.md) · [CodeSearch 架构](docs/architecture.md)

**建议下一轮先做两件事。** 查 C++ 时提供可选的外围条件编译信息，读长函数时允许客户端选择 8 KiB 或 16 KiB 的页预算。前者能避免把编辑器分支当成打包游戏逻辑，后者能减少必须拿到上一页游标才能发起的请求。保留现有默认行为，先用下面的样例做回归。

本轮以“同一张大世界地图中，玩家从 A 门传送至远处尚未加载的 B 门”为任务。用 MCP 追踪了源注册、运行时数据层、Cell 选择、异步加载、双端可见、传送、移动纠偏和取消回收。**最重要的业务结论是必须让服务器和拥有者客户端并行准备，并分别验证落点。** 只等客户端的 `IsStreamingCompleted()` 会同时遇到两种相反故障。源关闭时它可以立即成功。开启可见性事务后，如果服务器迟迟不加载目标关卡，它又可能一直无法成功。

**本轮建议新增的三个 MCP 工具 `read_ranges`、`list_indexed_files` 和 `index_info` 均已实现。** 第 2.7 节列出了调用示例、返回字段、错误处理和验收条件。现有工具的扩展参数与命令行选项也单独列出，便于拆分开发任务。

| 建议优先级 | 维护者可直接复现的现象 | 最小改动与验收目标 |
| --- | --- | --- |
| P1 · 读对分支 | `RequestLevel` 定义在 206 行，控制它的 `#if WITH_EDITOR` 在 88 行，结束在 629 行。另一个同名命中是日志 | 可选返回外围指令栈与来源行，206 行列出 88，666 行不带此条件 |
| P1 · 少翻页 | 144 个区间实读 224 页，其中 80 页为续页。8 个固定区间合计 21 页 | 允许按请求扩大读页，8 KiB 档固定集争取不超过 10 页，拼接内容完全一致 |
| P2 · 多文件短读 | 查一条完成判断的 6 个短分支需要 6 次调用，合并后的示例负载约 2.9 KB | 新增 `read_ranges` 批量读取，在同一快照一次返回 6 段，单段错误可定位 |
| P2 · 识别搜索范围 | 拼错 glob 与有效 glob 查空得到相同响应。`BaseEngine.ini` 受 Git 跟踪，但当前索引未收录 | 能区分范围为空与范围内查无此词，支持查看当前生效的收录规则 |
| P2 · 解释长行 | 264 字节签名命中两个词，预览只看到第一个，第二个位于第 249 列 | 可选返回每词首个匹配区间和预览覆盖范围，兼容 `blocks` |
| P3 · 引导检索 | 8 个整词 OR 共 104 行，第一页只覆盖 5 个词。工具适配层还可能丢掉参数细节 | 默认保持顺序，补充可见参数示例，按需给出每词首个候选和命中类型提示 |

**现在就能用的读法**　先搜不带左括号的限定名，保留重载。搜到疑似覆盖函数时，在同一文件查外围预处理指令并对照头文件。邻近命中用 `blocks`，跨文件零上下文先用 `matches`。对关键分支用 `read_source` 锁定代次读完整区间，遇到 `hasMore` 继续取页。最后对照至少一个反例，确认返回值的业务含义。

## 1. 证据范围和统计口径

- 引擎根为 `UnrealEngine-Angelscript`，Git HEAD 为 `f62dffb7861dfc70d27e4ab1441fae3a3dd8a173`。版本宏见 [Version.h L59–61](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Launch/Resources/Version.h#L59-L61)。用 Git 核对了按区间读取的 45 个文件，均受跟踪且未报告工作树改动。本文引擎链接按照当前两个仓库的相对位置生成，换机器后可按文件名和行号在同一提交上复查。
- CodeSearch 对照仓库 HEAD 为 `51359321ecf7c3faab42f9922a081aa00aa3e0c7`，Cargo 版本 `0.1.0`。本次可见的搜索和读取响应不带编译提交号。下文分别说明在线工具行为与本地 Rust 实现，不据此断言两份构建完全相同。
- **UE 源码正文全部经 `search_source` 和 `read_source` 取得。** JavaScript 批量调用、跟随游标、按路径与行号归并和校验。Git 只核对提交、跟踪与修改状态。CodeSearch 自身没有挂在本次 MCP 根下，直接核对了其 README、源码及测试。本次未编译引擎，未运行 PIE 或专服，也未加载地图和资产。以下风险来自控制流推演，测试表是待执行计划。
- 以一次 MCP 工具调用为一页，含探索、刻意重复、复读和反例。一次脚本可以连续发多次调用。数字反映这套调查方法的代价，不能用来推算模型轮数、最低请求数、服务吞吐量或耗时。`read_source` 取回的范围包含空行、注释、邻近代码和重复区间，分析聚焦任务所需分支。

| 计数项 | 搜索 | 按行读取 |
| --- | ---: | ---: |
| 实际调用 | 162 | 226 |
| 成功页 | 161 | 224 |
| 成功的独立请求序列，按各次无游标起点计 | 105 | 144 |
| 成功续页 | 56 | 80 |
| 覆盖的不同路径 | 命中 82 个 | 读取 45 个 |

共 **388 次调用**，其中源码探索和交叉核对 303 次，固定实验与参数对照 85 次。385 个正常响应均为 `generation=1`，没有 `updating:true`、非零 `coverage` 或超时。12 次正常搜索为零命中。其余 3 次是刻意触发的错误，传 `expectedGeneration=2` 得到 `stale_generation`，跨页把终点从 1227 改成 1228 得到 `invalid_cursor`，传 `contextLines=4` 得到 `invalid_arguments`。之后用正确代次重读成功。没有模拟真实文件变更或进程重启。

读取返回 9,556 行次，按路径和行号去重为 **8,267 行**。所有区间都读到指定终点或 EOF，续页首行与上页末行相邻，重叠行内容一致。没有出现 `partialLine:true`，超大单行续读仍需依靠已有测试。对照可定位到读取正文的 728 个 `matches` 行次，708 个逐字相同，20 个差异均含预览省略号。两种工具使用同一索引，这项检查只验证接口之间的一致性。

## 2. 复现实验和改进拆分

所有实测搜索均指定 `root="UnrealEngine-Angelscript"`。下列正常检索显式设 `limit=50`，默认区分大小写、`contextLines=0`、`format="matches"`，不传 `perFile`，有改动时单独说明。每次从无游标开始，保持其余参数不变，直到 `hasMore=false`。读取时使用搜索返回的原始路径和代次。示例里的 `1` 只适用于本次快照。

### 2.1 优先解决容易读错的条件编译

~~~json
{
  "root": "UnrealEngine-Angelscript",
  "file": "Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionLevelStreamingDynamic.cpp",
  "query": "UWorldPartitionLevelStreamingDynamic::RequestLevel",
  "wholeWord": true,
  "contextLines": 3,
  "limit": 50
}
~~~

实测 1 页 2 行。[WorldPartitionLevelStreamingDynamic.cpp L206–210](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionLevelStreamingDynamic.cpp#L206-L210) 是函数体开头，[WorldPartitionLevelStreamingDynamic.cpp L333](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionLevelStreamingDynamic.cpp#L333) 是日志字符串。命中附近能看到手工加载 Actor 的说明，却看不到 [WorldPartitionLevelStreamingDynamic.cpp L88](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionLevelStreamingDynamic.cpp#L88) 到 [WorldPartitionLevelStreamingDynamic.cpp L629](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionLevelStreamingDynamic.cpp#L629) 的 `#if WITH_EDITOR`。同文件改搜 `queries=["#if","#endif","#else","#elif"]` 得到 15 行，交叉核对 [WorldPartitionLevelStreamingDynamic.h L54–62](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Public/WorldPartition/WorldPartitionLevelStreamingDynamic.h#L54-L62) 才能确定打包版本的路径。若沿第一条结果直接分析游戏包，会把编辑器专用加载逻辑带进设计。

**建议**在 `read_source` 增加可选 `includeGuards`。第一版只返回区间首行所在的外围指令及区间内的切换点，例如 `{"line":88,"directive":"#if WITH_EDITOR"}`，保留原文、嵌套顺序和 `#elif/#else` 所属分支。复用快照中的文本，按需为单文件建立指令位置表。不知道编译宏取值时只给出条件。对续行、原始字符串、注释或配对不完整无法可靠判断时标记不确定。默认不开启。

- 改动入口可从 [读取结构](src/search/read.rs#L16)、[工具参数](src/mcp/protocol.rs#L58) 和 [源码文档](src/source.rs) 开始。把开关纳入游标绑定和字节预算。
- 回归样例应覆盖 206 行受保护、666 行在外部、头文件 56 行的覆盖声明、嵌套 `#else` 以及注释中伪指令。无法判断时保持可读的原文与行号。
- 另一组实测把表中 8 个限定名放进 `queries`，限定 `filePattern="Engine/Source/Runtime/Engine/Private/**.cpp"` 并开启整词。2 页 14 行里有 9 个定义，另有调用 2 行、注释 2 行、跟踪宏 1 行。可以在匹配后增加可选的候选分类，保留所有命中。两个重载都要显示，低置信度结果不应被静默过滤。

| 实测的限定名 | 人工核对的定义行 |
| --- | --- |
| `FWorldPartitionStreamingContext::ResolveDataLayerRuntimeState` | [WorldPartitionRuntimeHash.cpp L842](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionRuntimeHash.cpp#L842) |
| `AWorldDataLayers::ResolveEffectiveRuntimeState` | [WorldDataLayers.cpp L387](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/DataLayer/WorldDataLayers.cpp#L387) |
| `UWorldPartitionRuntimeCell::GetCellEffectiveWantedState` | [WorldPartitionRuntimeCell.cpp L157](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionRuntimeCell.cpp#L157) |
| `UWorldPartitionRuntimeHashSet::ForEachStreamingCellsSources` | [WorldPartitionRuntimeHashSet.cpp L662](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/RuntimeHashSet/WorldPartitionRuntimeHashSet.cpp#L662) |
| `UWorldPartitionStreamingPolicy::UpdateStreamingStateInternal` | [WorldPartitionStreamingPolicy.cpp L391](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionStreamingPolicy.cpp#L391)，另命中 386、393、776、812 行 |
| `UWorldPartitionLevelStreamingDynamic::Activate` | [WorldPartitionLevelStreamingDynamic.cpp L666](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionLevelStreamingDynamic.cpp#L666) |
| `UWorldPartitionRuntimeLevelStreamingCell::GetCurrentState` | [WorldPartitionRuntimeLevelStreamingCell.cpp L32](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionRuntimeLevelStreamingCell.cpp#L32) |
| `UWorldPartitionStreamingPolicy::IsStreamingCompleted` | [WorldPartitionStreamingPolicy.cpp L1086](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionStreamingPolicy.cpp#L1086) 和 [WorldPartitionStreamingPolicy.cpp L1160](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionStreamingPolicy.cpp#L1160) |

### 2.2 长区间读页预算

~~~json
{
  "root": "UnrealEngine-Angelscript",
  "file": "Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionStreamingPolicy.cpp",
  "startLine": 391,
  "endLine": 693,
  "expectedGeneration": 1
}
~~~

这 303 行分成 `391–457 / 458–525 / 526–598 / 599–658 / 659–693` 五页。只看第一页会漏掉服务器不做空间流送时的遍历、激活优先级和卸载等待条件。现有 `read_source` 已经解决连续读全的问题，剩余成本主要来自串行续页。

| 固定样本，含首尾行 | LF 正文字节 | 4 KiB 实测 | 8 KiB 估计 | 16 KiB 估计 |
| --- | ---: | ---: | ---: | ---: |
| [WorldPartitionStreamingPolicy.cpp L391–693](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionStreamingPolicy.cpp#L391-L693) | 11,329 | 5 | 2 | 1 |
| [WorldPartitionSubsystem.cpp L2005–2206](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionSubsystem.cpp#L2005-L2206) | 7,674 | 3 | 2 | 1 |
| [WorldPartitionStreamingPolicy.cpp L1086–1227](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionStreamingPolicy.cpp#L1086-L1227) | 5,989 | 3 | 1 | 1 |
| [WorldPartitionRuntimeHashSet.cpp L662–791](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/RuntimeHashSet/WorldPartitionRuntimeHashSet.cpp#L662-L791) | 4,964 | 3 | 1 | 1 |
| [WorldPartitionRuntimeHashSet.cpp L568–660](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/RuntimeHashSet/WorldPartitionRuntimeHashSet.cpp#L568-L660) | 3,122 | 2 | 1 | 1 |
| [WorldDataLayers.cpp L387–437](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/DataLayer/WorldDataLayers.cpp#L387-L437) | 2,363 | 1 | 1 | 1 |
| [WorldPartitionSubsystem.cpp L1625–1661](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionSubsystem.cpp#L1625-L1661) | 1,280 | 1 | 1 | 1 |
| [CharacterMovementComponent.cpp L11249–11408](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/Components/CharacterMovementComponent.cpp#L11249-L11408) | 6,007 | 3 | 1 | 1 |
| **合计** | **42,728** | **21** | **10** | **8** |

**估算方法。** 对实际返回的 LF 正文保留换行切成整行，按 UTF-8 计算 `wire(x) = bytes(JSON.stringify(JSON.stringify(x)))`。逐页从总预算扣除 596 字节外层余量、144 字节游标余量，以及空正文页的 `wire` 值。页对象取真实根、路径、当前首行、请求终点和代次，`updating=true`，`startByte=0`，用 `endByte=99999999` 预留文件大小，`partialLine/eof/hasMore=false`，省略空的可选项。每行扣 `wire(line) - wire("")`，放不下时换页。与 Rust 的 [双层转义](src/search/page.rs#L93) 和 [分页实现](src/search/read.rs#L204) 对齐。样本没有超长单行。

按此模型回放全部 144 组，4 KiB 档每组总页数与实测相同，138 组连分页位置也相同。8 KiB、16 KiB 分别估计为 **158、145 页**。其中 98 组本来一页就够，扩大预算只对另 46 组有帮助。模型没有运行修改后的服务，也没有测量加速倍数。

**实现与验收。** 在 `read_source` 试加 `maxResponseBytes`，默认 4096，允许客户端显式选择 8192 或 16384。一起处理 [MCP 最终响应检查](src/mcp/mod.rs#L22)、[内部 3500 字节限额](src/search/page.rs#L8)、[读取与前缀扫描](src/search/read.rs#L209) 和 [协议声明](src/mcp/protocol.rs#L58)。只改最外层常量无法增加正文。预算随请求参与游标绑定，避免扩大普通搜索的输出。用 [stdio 测试](tests/stdio.rs) 检查实际外层帧、长路径、CRLF、中文、引号、超长行、代次变化和中途换档。原 4 KiB 测试继续通过，较大档位按固定样本逐字节比对。

**实现后复测。** 用上表涉及的 5 个文件建立临时索引，保留原根名和相对路径，通过 Release 版 stdio 读取 8 个区间。依次设置 `maxResponseBytes` 为 4096、8192、16384，逐段调用 `read_source` 共用 **21、10、8 页**。按表中顺序合成一次 `read_ranges` 请求，共用 **18、8、4 页**。实测每帧含末尾换行均未超限。两种工具在三档下拼接的 42,728 字节正文均与统一为 LF 的源码逐字节一致。省略参数时，单段读取的分页位置与旧版相同。[调用示例](README.md#按行读取源码)

### 2.3 跨文件读取短分支

单次检查“完成查询为什么提前成功”用到 [WorldPartitionStreamingSourceComponent.cpp L110–117](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/Components/WorldPartitionStreamingSourceComponent.cpp#L110-L117)、[WorldPartitionStreamingSource.h L540–549](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Public/WorldPartition/WorldPartitionStreamingSource.h#L540-L549)、[WorldPartitionSubsystem.cpp L1631–1637](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionSubsystem.cpp#L1631-L1637)、[WorldPartition.cpp L2113–2121](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartition.cpp#L2113-L2121)、[WorldPartitionLevelStreamingPolicy.cpp L36–47](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionLevelStreamingPolicy.cpp#L36-L47)、[WorldPartitionStreamingPolicy.cpp L1091–1097](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionStreamingPolicy.cpp#L1091-L1097)。分别读取实测 6 次，每次都是 1 页。把这六段原文合成 `{generation,root,parts:[{path,startLine,endLine,text},…]}`，按上述 `wire` 计算为 **2,899 字节**。这是成功路径的离线样例，不含完整 RPC 外壳与错误字段。

建议另加 `read_ranges`，每次限定一个根和代次，先支持 1–8 段。按输入顺序给每段稳定编号，返回实际区间、缺失或越界错误。游标绑定完整请求、下一个段号和段内偏移，代次不符时整批失败。尽量复用 [精确路径定位](src/search/read.rs#L74) 和 [原文切页](src/search/read.rs#L236)。验收时先确认上述六段在默认预算下可一页读完，再测同文件多段、重复段、第二段缺失、最后一段跨页与取消。批读解决已知位置的往返，定位定义仍需搜索。

### 2.4 搜索范围、通配路径和 UE 配置

固定 `query="__WP_probe_0__"`。下表的路径均相对 `Engine/Source/Runtime/Engine/Private/WorldPartition/`，复现时需要补齐该前缀。

| 限定参数 | 实测结果 |
| --- | --- |
| `file="WorldPartitionSubsystem.cpp"` | 零行，`scopeStatus="indexed"` |
| `file="WorldPartitionSubSystemBad.cpp"` | 零行，`scopeStatus="not_in_index"` |
| `filePattern="**WorldPartitionSubsystem.cpp"` | 零行，无范围状态 |
| `filePattern="**WorldPartitionSubSystemBad.cpp"` | 零行，无范围状态，和上一条的返回文本完全一致 |

把词换成 `UpdateStreamingState`，正确 glob 得 23 行，错误 glob 得 0 行。另一个容易忽略的细节是 `*.cpp` 会跨目录。用 `IsStreamingCompleted` 整词检索，该目录下 `*.cpp` 与 `**.cpp` 均命中 18 行，包括子目录 [DataLayerManager.cpp L563](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/DataLayer/DataLayerManager.cpp#L563)。这符合 [现有 glob 配置](src/config.rs#L195)。建议在工具短描述里写清楚，无需更改历史语义。

用 `file="Engine/Config/BaseEngine.ini"` 查 `EnableServerStreaming` 得到 `not_in_index`。Git 确认路径受跟踪。当前 [默认扩展名](src/config.rs#L10) 不含 `ini`，`coverage` 没有告警也不能据此断定游戏使用 C++ 初始值。配置可能来自其他层级，本次没有推断具体项目的最终值。

**后续实现。** `search_source` 保留了[精确路径状态](src/search/mod.rs#L336)。对于 glob，可用 [`list_indexed_files`](README.md#按路径查文件) 和 `limit=1` 检查当前快照是否收录匹配路径。该判断独立于关键词，超时会明确报错。用 [`index_info`](README.md#查看索引信息) 可查看代次、根别名、构建版本、有效扩展名、排除规则和大小限制，复测结果见第 2.7 节。两个工具都只查询内存。UE 配置仍可考虑提供显式追加扩展名的选项，当前 `--extensions` 会替换整个列表。

### 2.5 多词长行预览

~~~json
{
  "root": "UnrealEngine-Angelscript",
  "file": "Engine/Source/Runtime/Engine/Private/WorldPartition/RuntimeHashSet/WorldPartitionRuntimeHashSet.cpp",
  "queries": ["ForEachStreamingCellsSources", "InContext"],
  "wholeWord": true,
  "limit": 50
}
~~~

`matches` 与 `blocks` 都是 3 行命中。[WorldPartitionRuntimeHashSet.cpp L662](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/RuntimeHashSet/WorldPartitionRuntimeHashSet.cpp#L662) 报告 `column=37`、`queryIds=[1,2]`，预览结束于 `FWorl…`。单独读该行确认正文为 264 字节，`InContext` 从第 249 列开始。这是 [220 字节附近的预览裁剪](src/search/page.rs#L100) 与最左匹配列共同产生的结果，检索找到了第二个词。只凭字符串中的省略号无法可靠判断裁剪，也不能直接拿原列号在裁剪文本内定位。

建议在 [匹配与掩码](src/search/lines.rs) 记录每词首个位置，在 [行与代码块输出](src/search/page.rs#L120) 提供可选的 `previewStartByte`、`previewEndByte`、`lineBytes` 和 `spans`。沿用读接口零基 UTF-8 半开区间，列号保留一基。样例中第二词应为 `[248,257)`。同时检查中文前缀、左侧裁剪、重复词、同一位置多个词、原样含省略号及 `blocks` 覆盖邻行。字段超预算时显式提示并保留按行补读的退路。

### 2.6 已生效的改进与仍有价值的提示

上一轮提出的按行读取、同页多轮、合并上下文、精确路径状态、多词 OR 和 UE 查询提示，在本轮可见接口或行为中都已有对应支持。下面的对照可保留为回归样例。

| 对照 | 实测 | 如何使用 |
| --- | --- | --- |
| 全根整词 `IsStreamingCompleted` → 限定 `UWorldPartitionStreamingPolicy::IsStreamingCompleted` | 33 行 3 页 → 2 行 1 页 | 已知类名时用限定名，两个重载都要读 |
| `UCharacterMovementComponent::ClientAdjustPosition_Implementation` 末尾是否带 `(`，限制到对应 cpp | 不带时命中 11243、11249，带时只有 11243 | [CharacterMovementComponent.cpp L11249–11252](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/Components/CharacterMovementComponent.cpp#L11249-L11252) 的左括号换行，保留现有工具提示 |
| `ServerUpdateLevelVisibility` 整词 → 增补 `_Implementation`、`_Validate`，限定 `Engine/Source/Runtime/Engine/**` | 17 行 → 21 行，两组各 2 页 | 新增 [PlayerController.cpp L459](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/PlayerController.cpp#L459)、[PlayerController.cpp L483](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/PlayerController.cpp#L483)、[PlayerController.cpp L512](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/PlayerController.cpp#L512)、[PlayerController.cpp L520](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/PlayerController.cpp#L520)，后两行是批量路径中的调用 |
| 四个复制字段，前后各 3 行，`matches` → `blocks` | 同一组 21 个命中，4 页 10,874 字节 → 2 页 5,830 字节 | 邻近字段适合合并。逐一核对了行号、列号与 `queryIds` |
| 八词跨文件，零上下文，逐词 → OR `matches` → OR `blocks` | 13 页 → 9 页 → 11 页，均覆盖同一组 104 行 | 零上下文且命中分散时，代码块元数据可能增加页数 |

上表字节统计为 `content[0].text` 的 UTF-8 长度之和，未计外层 RPC。四字段样本固定 `file="Engine/Source/Runtime/Engine/Private/WorldPartition/DataLayer/WorldDataLayers.cpp"`、`wholeWord=true`，按顺序传 `RepActiveDataLayerNames`、`RepLoadedDataLayerNames`、`RepEffectiveLoadedDataLayerNames`、`RepEffectiveActiveDataLayerNames`。八词实验的完整参数如下。

~~~json
{
  "root": "UnrealEngine-Angelscript",
  "filePattern": "Engine/Source/Runtime/Engine/**",
  "queries": [
    "IsStreamingCompleted", "GetStreamingSources", "ForEachStreamingCellsSources",
    "ServerUpdateLevelVisibility_Implementation", "AckNetVisibilityTransaction",
    "OnRep_EffectiveActiveDataLayerNames", "UpdateStreamingState",
    "IsStreamingSourceProviderRegistered"
  ],
  "wholeWord": true,
  "limit": 50
}
~~~

逐词命中数依次为 `29 / 21 / 6 / 2 / 4 / 3 / 37 / 2`，逐词合并的路径、行号和词编号与 OR 结果一致。默认格式首屏 14 行覆盖词号 `1,2,4,5,7`。第 2 页首次看到词号 3、6，第 3 页才看到词号 8。未读完时不能把缺少的词当成零命中。若要支持快速跳转，可另提供每词一个首例的概览模式，保留原 [轮转与分页](src/search/mod.rs#L399) 顺序。达到时间预算时标注尚未检查完的词。

另一个实际摩擦来自工具适配。本会话看到的 `search_source` 调用签名退化为两个任意键对象的联合，`read_source` 参数则完整可见。本地 [protocol.rs](src/mcp/protocol.rs#L22) 已有 `properties` 与 `oneOf`。需要在客户端转换前后核对 `tools/list`，目前无法将原因归于服务端。建议把 `file/filePattern`、`format`、`contextLines`、`limit` 的最短示例放进工具描述，在支持完整 schema 与只显示简介的客户端各验一次。保留互斥参数检查。

### 2.7 建议新增的 MCP 工具与参数

**以下保留本轮的接口草案及后续复测结果。** 本轮实测版本仅提供 `search_source` 和 `read_source`。后续已实现 [`read_ranges`](README.md#批量读取多个区间)、[`list_indexed_files`](README.md#按路径查文件) 和 [`index_info`](README.md#查看索引信息)。示例代次沿用本次快照。真实调用应以当前服务返回的 `generation` 为准。

| 建议新增工具 | 何时调用 | 第一版验收条件 |
| --- | --- | --- |
| `read_ranges` | 已经知道多处文件和行号，要一起核对调用链 | 第 2.3 节的 6 段可在同一快照一页读完，逐段拼接结果等于单独读取 |
| `list_indexed_files` | 只知道文件名或路径模式，想确认哪些文件被收录 | 无需关键词就能枚举路径，正确模式有结果，拼错模式返回空列表 |
| `index_info` | 搜不到配置或源码，需要知道当前索引的范围和版本 | 可解释 `.ini` 是否在有效扩展名内，能区分索引代次、程序版本和构建提交 |

#### 新工具 1 · `read_ranges` 批量读取源码

按第 2.3 节的真实调用链构造一次 `tools/call` 请求。客户端拿到搜索结果后，可以把多个 `path` 原样填入各段的 `file`。

~~~json
{
  "name": "read_ranges",
  "arguments": {
    "root": "UnrealEngine-Angelscript",
    "expectedGeneration": 1,
    "ranges": [
      {"file":"Engine/Source/Runtime/Engine/Private/Components/WorldPartitionStreamingSourceComponent.cpp", "startLine":110, "endLine":117},
      {"file":"Engine/Source/Runtime/Engine/Public/WorldPartition/WorldPartitionStreamingSource.h", "startLine":540, "endLine":549},
      {"file":"Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionSubsystem.cpp", "startLine":1631, "endLine":1637},
      {"file":"Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartition.cpp", "startLine":2113, "endLine":2121},
      {"file":"Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionLevelStreamingPolicy.cpp", "startLine":36, "endLine":47},
      {"file":"Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionStreamingPolicy.cpp", "startLine":1091, "endLine":1097}
    ]
  }
}
~~~

建议响应顶层包含 `generation`、`root`、`parts`、`hasMore`，按需返回 `nextCursor`、`coverage` 和 `updating`。下面只展示 `parts` 的第 3 项，正文来自本轮原始读取结果。

~~~json
{
  "rangeId": 3,
  "path": "Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionSubsystem.cpp",
  "startLine": 1631,
  "endLine": 1637,
  "text": "\tif (InStreamingSourceProvider)\n\t{\n\t\tif (!InStreamingSourceProvider->GetStreamingSources(WorldStreamingSources))\n\t\t{\n\t\t\treturn true;\n\t\t}\n\t}\n",
  "rangeComplete": true
}
~~~

- **输入和顺序。** 单根、同一代次、1–8 个闭区间，`rangeId` 为输入位置，从 1 开始。即使两段内容完全相同，也保留各自的编号。首版默认 4 KiB，若已支持 `maxResponseBytes` 则沿用读取接口的预算。
- **跨页拼接。** 以 `rangeId` 归组，按响应顺序直接拼接 `text`。`rangeComplete` 只表示当前段已经结束，`hasMore` 表示整批是否需要续取。长行沿用 `partialLine`、`startByte`、`endByte`。游标绑定根、代次、全部区间及顺序、预算和段内位置。
- **错误处理。** 参数格式不合法或代次已改变，整批返回 `invalid_arguments` 或 `stale_generation`。路径未收录时返回 `{"rangeId":2,"error":"not_in_index","rangeComplete":true}`，后续有效段继续。起点越界按段报告，终点超过 EOF 则返回实际终点，与单读一致。翻页期间变更区间顺序应触发 `invalid_cursor`。
- **体积和正确性。** 对 6 个真实片段加上示例中的 `rangeId`、`rangeComplete` 和顶层 `hasMore=false`，按第 2.2 节的 `wire` 复算为 **3,139 字节**。第 2.3 节的 2,899 字节只计精简字段。两者均为离线估算。实现后应测实际 JSON-RPC 帧，并把批读各段与同代次 `read_source` 逐字节比较。

#### 新工具 2 · `list_indexed_files` 按路径查文件（已实现）

~~~json
{
  "name": "list_indexed_files",
  "arguments": {
    "root": "UnrealEngine-Angelscript",
    "filePattern": "Engine/Source/Runtime/Engine/Private/WorldPartition/**WorldPartitionSubsystem.cpp",
    "limit": 10
  }
}
~~~

工具只匹配指定根的快照路径，沿用搜索的 glob 规则和稳定排序。将返回的相对路径作为 `read_source` 的 `file`，同时传入 `root` 和对应的 `expectedGeneration`。以下为实测响应。

~~~json
{
  "generation": 1,
  "root": "UnrealEngine-Angelscript",
  "paths": ["Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionSubsystem.cpp"],
  "hasMore": false
}
~~~

`root` 必填。省略 `filePattern` 时枚举该根的全部已收录路径，不扫描正文。`limit` 默认为 10，范围 1–50，只需判断范围内是否有文件时可设为 1。每页完整响应上限 4 KiB。`hasMore=true` 时保持其余参数不变，传入 `cursor=nextCursor` 续查。超时返回 `timeout`，不可当作空列表。

**实现后复测。** 用 Release 版 stdio 和默认扩展名对完整的 `UnrealEngine-Angelscript` 根建库，关闭监听，共收录 179,860 个文件。上例只返回一个路径，用同一代次成功读回第 1631–1637 行。改用第 2.4 节的错误拼写 `**WorldPartitionSubSystemBad.cpp` 后得到 `paths=[]` 且 `hasMore=false`。在同一目录下分别使用 `*.cpp` 和 `**.cpp`，设 `limit=50`，两次均分 5 页返回相同的 153 个路径，顺序一致、无重复，包含子目录中的 `DataLayer/DataLayerManager.cpp`。

#### 新工具 3 · `index_info` 查看索引范围（已实现）

~~~json
{
  "name": "index_info",
  "arguments": {"root": "UnrealEngine-Angelscript"}
}
~~~

`root` 必填，取自 `tools/list`。工具读取当前配置和服务状态，无需等待建库、触发重建或重新遍历磁盘。

| 返回字段 | 含义与验收 |
| --- | --- |
| `root`、`status`、`generation`、`updating` | 返回根别名和建库状态。就绪时返回可读代次及待更新标记。没有可读快照时，`generation` 和 `coverage` 均为 `null` |
| `serverVersion`、`buildCommit` | 分开报告程序版本与编译提交，构建时未注入提交号则返回 `null` |
| `extensions`、`excludedDirs`、`excludePatterns`、`maxFileMiB` | 返回实际生效值，均以索引配置为准。能解释为什么配置文件可能不在索引中 |
| `coverage`、`coverageScope` | `global` 表示跳过与有损解码统计合计了所有根，即使本次只指定一个根 |
| `rulesTruncated` | 只公开相对规则。过滤了非相对规则或完整响应会超过 4 KiB 时标记为 `true`，列表可能不完整 |

**实现后复测。** 用 Release 版 stdio 对完整的 `UnrealEngine-Angelscript` 根启动两次独立服务，均关闭监听。两次都能在 `scanning`、`reading`、`building` 阶段查询规则，直到 `ready` 才出现有效代次。用第 2.4 节的精确路径 `Engine/Config/BaseEngine.ini` 搜索 `EnableServerStreaming`，得到以下结果。

| 启动配置 | 建库文件数 | `index_info.extensions` | `search_source.scopeStatus` | 命中行数 |
| --- | ---: | --- | --- | ---: |
| 默认扩展名 | 178,091 | 24 项，不含 `ini` | `not_in_index` | 0 |
| `--extensions ini` | 719 | 仅 `ini` | `indexed` | 0 |

两次都是零命中。第一次文件未被收录，第二次文件已收录但没有匹配行。要确认具体路径，请用 `search_source` 的 `file` 核对 `scopeStatus`。两个进程各自的搜索和索引信息均报告 `generation=1`，程序版本为 `0.1.0`，本次构建未注入提交号，`buildCommit=null`。

#### 现有接口扩展与配置项

| 建议修改位置 | 提议用法 | 预期结果与验收 |
| --- | --- | --- |
| `read_source` | `"includeGuards":true` | 返回 `guards` 和 `guardChanges`。第 2.1 节第 206 行包含第 88 行的条件，第 666 行不包含它 |
| `read_source`、`read_ranges` | `"maxResponseBytes":8192` | 默认 4096，允许 8192、16384。第 2.2 节固定集在 8 KiB 档目标为 10 页以内 |
| `search_source` | `"includeScopeStatus":true` | 使用 glob 时返回 `scopeHasFiles`，有效范围内搜空为 `true`，无文件为 `false`，未判定为 `null`。保留精确路径的 `scopeStatus` |
| `search_source` | `"includeSpans":true` | `matches` 和 `blocks[].hits` 都能给出每词首个匹配区间及预览边界。第 2.5 节第 2 词应为 `[248,257)` |
| `search_source` | `"includeMatchKind":true` | 为命中提供 `definition_candidate`、`declaration_candidate`、`call_candidate`、`comment`、`string` 或 `unknown` 提示。保留原始行及顺序，不隐藏重载 |
| `search_source` | `"mode":"firstPerQuery"` | 每词给一个首例及 `found / no_match / pending` 状态。第 2.6 节的 8 个词均有命中，预算不足时返回 `pending` 并允许续查。默认模式保留全部 104 行 |
| CLI 和桌面配置 | `--add-extensions ini,uproject,uplugin` | 在有效列表上追加，保留 `cpp`、`h`、`as` 等原有扩展名。维持 `--extensions` 的替换语义，并用 `index_info` 核对结果 |

建议在 [MCP 协议层](src/mcp/protocol.rs#L22) 注册工具、参数及只读标记，在 [stdio 集成测试](tests/stdio.rs) 同时覆盖 `tools/list`、成功调用、无效参数、游标和旧客户端请求。所有新选项默认关闭或使用旧值，已部署的调用方无需同步修改。

## 3. 源码还原 · 传送门怎样才能可靠落地

### 3.1 场景、边界与组件关系

模拟一个普通 `ACharacter` 通过同地图的单向传送门。目标区域属于共享的运行时 Data Layer，地面与阻挡物是应在两端加载的空间内容。选用 `RuntimeHashSet`、`UWorldPartitionLevelStreamingPolicy` 和普通关卡 Cell。服务器决定目标和传送，拥有者客户端显示加载遮罩。另一名玩家可以同时使用同一出口。要求处理遮挡、层级限制、取消、超时、断线、重复请求和移交常规玩家流送源。空间哈希的其他实现、跨地图旅行、动态地板、独立玩家世界相位与自定义移动协议不在这次模拟范围。

生成阶段见 [WorldPartition.cpp L404–416](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartition.cpp#L404-L416) 和 [WorldPartitionStreamingGeneration.cpp L2562–2575](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionStreamingGeneration.cpp#L2562-L2575)。默认策略类指向 LevelStreaming 策略，生成时按配置创建策略并把它交给运行时哈希生成流送数据。本文选定 HashSet 分支，未假设所有地图都使用它。

~~~mermaid
flowchart TD
  Portal["业务层 · 服务器签发传送请求"] --> DL["DataLayerManager → WorldDataLayers"]
  Portal --> Source["服务端与拥有者客户端各自持有目标源"]
  DL -->|复制有效层集合| Context["各自世界的 StreamingContext"]
  Source --> Sub["WorldPartitionSubsystem 收集源"]
  PC["PlayerController 常规源"] --> Sub
  Sub --> Policy["每个 WorldPartition 的 StreamingPolicy"]
  Policy --> Hash["RuntimeHashSet 选取 Cell"]
  Context --> Hash
  Hash -->|目标集合| Apply["子系统排序与预算 → 策略提交"]
  Apply --> Cell["RuntimeLevelStreamingCell → LevelStreamingDynamic"]
  Cell --> Level["LevelStreaming → AddToWorld → LoadedVisible"]
  Level -->|读取实际状态| Query["完成查询与目标内容校验"]
  Context --> Query
  Query --> Ready["业务层 · 双端就绪和服务器落点复核"]
  Ready --> Move["TeleportTo → 移动校正 → 常规源接管"]
~~~

图中服务端和客户端分别运行自己的流送过程。业务消息、就绪条件和回收机制是后文的设计建议。以下为源码已经提供的行为。

### 3.2 流送源从哪里来

1. [WorldPartitionStreamingSourceComponent.h L16–45](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Classes/Components/WorldPartitionStreamingSourceComponent.h#L16-L45) 表明组件继承 `UActorComponent`，实现 `IWorldPartitionStreamingSourceProvider`。[WorldPartitionStreamingSourceComponent.cpp L12–60](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/Components/WorldPartitionStreamingSourceComponent.cpp#L12-L60) 默认启用，目标为 `Activated`，注册和注销由组件生命周期触发。`EnableStreamingSource` 与 `DisableStreamingSource` 只切换标志。[WorldPartitionStreamingSourceComponent.cpp L82–108](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/Components/WorldPartitionStreamingSourceComponent.cpp#L82-L108) 从 **Owner** 取名称、位置和旋转，复制形状、格网、目标状态和优先级。把组件挂在仍位于 A 点的角色上就会选错中心，应使用位于 B 的独立宿主，或实现自定义 Provider。
2. [WorldPartitionStreamingSource.h L533–549](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Public/WorldPartition/WorldPartitionStreamingSource.h#L533-L549) 将单源包装为数组。[WorldPartitionSubsystem.cpp L1529–1559](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionSubsystem.cpp#L1529-L1559) 维护注册集合，并在取出副本时应用过滤委托。`IsStreamingSourceProviderRegistered` 只查注册集合。实际收集还可能过滤源。两个独立请求使用同名源也值得检查，[WorldPartitionSubsystem.cpp L1843–1858](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionSubsystem.cpp#L1843-L1858) 按名称维护速度记录。
3. [PlayerController.cpp L3693–3764](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/PlayerController.cpp#L3693-L3764) 说明普通玩家源由控制器在加入列表时注册，本地控制器或服务器端满足启用条件时输出。位置可来自视图目标眼点或玩家视点，目标由 `StreamingSourceShouldActivate` 决定，参见 [PlayerController.h L784](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Classes/GameFramework/PlayerController.h#L784) 和 [L792](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Classes/GameFramework/PlayerController.h#L792)。控制器实现的是复数接口，单数入口有 `checkNoEntry()`。传送后若相机仍在门口，不能仅凭 Pawn 坐标就撤掉临时源。
4. [LevelTick.cpp L1862–1869](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/LevelTick.cpp#L1862-L1869) 在允许回调、未暂停的游戏世界触发 `InternalUpdateStreamingState`，[World.cpp L4895–4898](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/World.cpp#L4895-L4898) 分派子系统接口，[WorldPartitionSubsystem.cpp L1935–1939](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionSubsystem.cpp#L1935-L1939) 进入更新。[WorldPartitionSubsystem.cpp L1755–1905](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionSubsystem.cpp#L1755-L1905) 处理回放、服务器分支、Provider 过滤、服务器额外半径和速度哈希，按分区实例逆变换转为局部坐标。`OnStreamingStateUpdated` 在作用域退出时广播，增量更新也可能提前返回，见 [WorldPartitionSubsystem.cpp L2023–2085](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionSubsystem.cpp#L2023-L2085)。收到广播不能直接宣布加载完成。

### 3.3 数据层的请求值、有效值和 Cell 目标值

- [DataLayerManager.h L84–107](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Public/WorldPartition/DataLayer/DataLayerManager.h#L84-L107) 和 [DataLayerManager.cpp L307–356](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/DataLayer/DataLayerManager.cpp#L307-L356) 给出入口。`SetDataLayerRuntimeState` 先把资产解析为当前世界实例，经实例转交所属 `AWorldDataLayers`。[WorldDataLayers.cpp L85–129](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/DataLayer/WorldDataLayers.cpp#L85-L129) 拒绝非运行时层、客户端修改普通权威层等非法组合。Client-Only、Server-Only 各有独立路径。本例只使用服务器管理的普通层。
- [WorldDataLayers.cpp L209–301](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/DataLayer/WorldDataLayers.cpp#L209-L301) 更新目标集合。请求状态相同也可成功返回，递归对子层的调用没有把每个返回值汇总给调用方。[WorldDataLayers.cpp L387–437](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/DataLayer/WorldDataLayers.cpp#L387-L437) 沿运行时父链取较低状态，更新有效集合并向子层传播。父层为 `Loaded` 时，子层请求 `Activated` 仍可能只达到 `Loaded`。递归设置子层也不会自动提升祖先。
- [WorldDataLayers.cpp L55–83](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/DataLayer/WorldDataLayers.cpp#L55-L83) 和 [WorldDataLayers.h L289–306](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Public/WorldPartition/DataLayer/WorldDataLayers.h#L289-L306) 显示普通层的请求、有效状态通过四个名称数组复制。[WorldDataLayers.cpp L312–364](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/DataLayer/WorldDataLayers.cpp#L312-L364) 与 [WorldDataLayers.cpp L1505–1541](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/DataLayer/WorldDataLayers.cpp#L1505-L1541) 重建客户端集合并推进版本。另有 [WorldDataLayers.h L171–172](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Public/WorldPartition/DataLayer/WorldDataLayers.h#L171-L172) 的可靠多播和 [WorldDataLayers.cpp L304–309](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/DataLayer/WorldDataLayers.cpp#L304-L309) 的广播。事件回调与本地数组更新各有入口，回调只能触发复查，不能据此假定 Cell 已显示。共享层的变更会影响其他玩家，不能将它当作某个玩家私有的传送开关。
- [WorldPartitionRuntimeCell.cpp L157–179](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionRuntimeCell.cpp#L157-L179) 对没有数据层的 Cell 返回 `Activated`，其余依据有效状态版本缓存。[WorldPartitionRuntimeHash.cpp L842–893](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionRuntimeHash.cpp#L842-L893) 先受外部层上限约束，再按项目的 OR 或 AND 组合普通层。[DataLayerManager.cpp L412–434](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/DataLayer/DataLayerManager.cpp#L412-L434) 说明 AND 的“全部至少 Loaded”允许成员已经 Activated。目标层已生效仍不保证某个多层 Cell 满足条件。

### 3.4 从选中 Cell 到提交加载

- [WorldPartitionStreamingPolicy.cpp L272–389](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionStreamingPolicy.cpp#L272-L389) 先合并前次异步结果，再决定本次能否跳过、同步计算或排队异步任务。此处异步策略计算排除了专服。[WorldPartition.cpp L1178](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartition.cpp#L1178)、[WorldPartition.cpp L1255–1260](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartition.cpp#L1255-L1260) 与 [WorldPartitionStreamingPolicy.cpp L772–815](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionStreamingPolicy.cpp#L772-L815) 说明 Pending 任务在更新通知时复制状态并启动。异步策略计算和关卡包异步加载是两个阶段。
- [WorldPartition.cpp L130–148](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartition.cpp#L130-L148)、[WorldPartition.cpp L1410–1489](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartition.cpp#L1410-L1489) 表明 `ProjectDefault` 下服务器空间流送受开关、PIE 和主分区影响，还有独立的流出设置。[WorldPartitionStreamingPolicy.cpp L416–520](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionStreamingPolicy.cpp#L416-L520) 中，正常启用流送时按源选 Cell。服务器关闭空间流送时遍历哈希中的 Cell，根据数据层等规则决定目标。允许流入却不允许流出时还会重新考虑原有 Cell。不要把“服务器没有收集临时源”解读为“服务器没有目标内容”。
- [WorldPartitionRuntimeHashSet.cpp L662–791](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/RuntimeHashSet/WorldPartitionRuntimeHashSet.cpp#L662-L791) 先处理非空间内容，再按 Include/Exclude、格网、形状、相关性与有效层状态遍历空间索引。空 Include 集合覆盖全部格网，空 Shapes 默认使用格网加载半径，见 [WorldPartitionStreamingSource.h L168–193](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Public/WorldPartition/WorldPartitionStreamingSource.h#L168-L193) 和 [WorldPartitionStreamingSource.h L457–469](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Public/WorldPartition/WorldPartitionStreamingSource.h#L457-L469)。专服等情形会过滤仅客户端可见内容，见 [WorldPartitionRuntimeHash.cpp L608–623](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionRuntimeHash.cpp#L608-L623)。单个空间源下，目标层为 Unloaded 则跳过，层或源中任一方只要求 Loaded 就先取 Loaded，其他情况才取 Activated。多源冲突时 [WorldPartitionStreamingPolicy.cpp L555–557](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionStreamingPolicy.cpp#L555-L557) 从加载集合剔除激活集合中的 Cell。
- [WorldPartitionStreamingPolicy.cpp L523–644](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionStreamingPolicy.cpp#L523-L644) 和 [WorldPartitionStreamingPolicy.cpp L695–744](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionStreamingPolicy.cpp#L695-L744) 处理卸载、降级与服务器等待。[WorldPartitionSubsystem.cpp L1731–1752](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionSubsystem.cpp#L1731-L1752) 合并连接的已可见及正在变为可见的包名，可能延迟服务端回收。关闭临时源只撤销一个需求。
- [WorldPartitionSubsystem.cpp L2089–2150](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionSubsystem.cpp#L2089-L2150) 汇总并排序，先提交激活，再提交仅加载，部分客户端路径有并发上限。[WorldPartitionStreamingPolicy.cpp L982–1059](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionStreamingPolicy.cpp#L982-L1059) 中 `ActivatedCells.Add` 发生在 `InCell->Activate()` 之前。这里记录的是已提交的目标，实际是否可见还要看下游。

### 3.5 关卡可见和两种不同的确认

[WorldPartitionRuntimeLevelStreamingCell.cpp L679–746](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionRuntimeLevelStreamingCell.cpp#L679-L746) 在编辑器中可创建流送对象，非编辑器运行时会准备预创建的对象，另有常驻 Cell 等例外。[WorldPartitionLevelStreamingDynamic.cpp L634–694](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionLevelStreamingDynamic.cpp#L634-L694) 中 `Load` 请求加载但隐藏，`Activate` 同时请求加载和显示，`Deactivate` 撤销显示，`Unload` 请求卸载及移除。[GameEngine.cpp L1956–1959](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/GameEngine.cpp#L1956-L1959)、[GameEngine.cpp L2075–2082](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/GameEngine.cpp#L2075-L2082) 和 [UnrealEngine.cpp L11682–11689](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/UnrealEngine.cpp#L11682-L11689) 展示不同预算路径调用 `UpdateLevelStreaming`。[World.cpp L5125–5155](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/World.cpp#L5125-L5155) 才逐个推进状态机。

| 时点 | 源码依据 | 对传送的意义 |
| --- | --- | --- |
| 从 Unloaded 发起加载 | [LevelStreaming.cpp L697–765](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/LevelStreaming.cpp#L697-L765)、[LevelStreaming.cpp L1033–1056](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/LevelStreaming.cpp#L1033-L1056)、[LevelStreaming.cpp L1171–1208](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/LevelStreaming.cpp#L1171-L1208) | 先以 LoadedNotVisible 为目标，之后才能进入 MakingVisible |
| 异步回调 | [LevelStreaming.cpp L1812–1852](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/LevelStreaming.cpp#L1812-L1852)、[LevelStreaming.cpp L1487–1516](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/LevelStreaming.cpp#L1487-L1516)、[LevelStreaming.cpp L1438](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/LevelStreaming.cpp#L1438)、[LevelStreaming.cpp L1938–1960](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/LevelStreaming.cpp#L1938-L1960) | 标准包加载可进入 LoadedNotVisible，取消可回 Unloaded，失败可进 FailedToLoad。编辑器覆盖路径还可经 [WorldPartitionLevelStreamingDynamic.cpp L324](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionLevelStreamingDynamic.cpp#L324)、[WorldPartitionLevelStreamingDynamic.cpp L483–492](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionLevelStreamingDynamic.cpp#L483-L492)、[WorldPartitionLevelStreamingDynamic.cpp L567–570](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionLevelStreamingDynamic.cpp#L567-L570) 加载 Actor |
| 可见性许可 | [LevelStreaming.cpp L917–953](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/LevelStreaming.cpp#L917-L953)、[WorldPartitionLevelStreamingDynamic.cpp L703–743](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionLevelStreamingDynamic.cpp#L703-L743)、[HLODRuntimeSubsystem.cpp L842–887](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/HLOD/HLODRuntimeSubsystem.cpp#L842-L887) | 可能受网络确认、分区初始化、HLOD 预热等条件限制 |
| 加入世界 | [LevelStreaming.cpp L1083–1111](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/LevelStreaming.cpp#L1083-L1111)、[World.cpp L4001–4045](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/World.cpp#L4001-L4045)、[LevelStreaming.cpp L2080–2101](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/LevelStreaming.cpp#L2080-L2101) | `AddToWorld` 内先广播显示事件。普通流程返回且确认 Level 可见后，才把流送状态设为 LoadedVisible。事件回调内立即查询可能仍在过渡态 |
| 反向移除 | [LevelStreaming.cpp L1247–1255](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/LevelStreaming.cpp#L1247-L1255)、[LevelStreaming.cpp L1117–1163](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/LevelStreaming.cpp#L1117-L1163)、[LevelStreaming.cpp L1210–1216](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/LevelStreaming.cpp#L1210-L1216) | 先 MakingInvisible，移出世界后回到 LoadedNotVisible，再按目标清理 |

**可见性事务是条件路径。** [World.cpp L3479–3490](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/World.cpp#L3479-L3490) 将默认选项与分区选项组合。[LevelStreaming.cpp L78–85](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/LevelStreaming.cpp#L78-L85)、[WorldPartition.cpp L146–148](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartition.cpp#L146-L148) 的 C++ 初值均为关。[WorldPartitionLevelStreamingDynamic.cpp L763–782](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionLevelStreamingDynamic.cpp#L763-L782) 在禁用服务端流送且 Cell 无数据层时还会跳过相应请求。客户端还需满足 [LevelStreaming.cpp L801–817](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/LevelStreaming.cpp#L801-L817) 中连接正常、非仅客户端关卡等条件。

当双端开启该机制、目标 Cell 适用且客户端要显示时，关键顺序如下。

1. [LevelStreaming.cpp L996–1006](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/LevelStreaming.cpp#L996-L1006) 和 [LevelStreaming.cpp L842–871](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/LevelStreaming.cpp#L842-L871) 发起带事务编号的 `bTryMakeVisible` 请求。[PlayerController.h L1541–1542](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Classes/GameFramework/PlayerController.h#L1541-L1542) 声明 RPC，[PlayerController.cpp L459–497](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/PlayerController.cpp#L459-L497) 校验包名、重映射并交给连接。
2. [NetConnection.cpp L1981–1993](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/NetConnection.cpp#L1981-L1993) 检查服务器可见表中的关卡是否仍应显示且状态为 `LoadedVisible`，满足才加入 `ClientMakingVisibleLevelNames`。表由 [World.cpp L6157–6162](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/World.cpp#L6157-L6162) 建立，经 [ServerStreamingLevelsVisibility.cpp L49–70](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/Streaming/ServerStreamingLevelsVisibility.cpp#L49-L70) 维护。
3. [PlayerController.cpp L474–478](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/PlayerController.cpp#L474-L478) 返回许可，[PlayerController.cpp L434–445](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/PlayerController.cpp#L434-L445) 和 [LevelStreaming.cpp L1008–1021](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/LevelStreaming.cpp#L1008-L1021) 处理编号。若未获许可，[LevelStreaming.cpp L943–949](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/LevelStreaming.cpp#L943-L949) 会重新请求。客户端真正显示时再上报可见，[NetConnection.cpp L1879–1894](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/NetConnection.cpp#L1879-L1894) 将包移入 `ClientVisibleLevelNames`。
4. **循环等待反例**。服务端开启空间流送，B 区无人覆盖，服务端计划等客户端 Ready 后才创建 B 源。客户端需要服务端先显示 B 才能完成自己的显示。双方的前置条件互相依赖。解决方案是在请求获准后立刻让服务器准备 B，并行通知客户端准备，应用层就绪消息另带请求编号和超时。引擎的包级许可不代表角色已经可以落地。

### 3.6 为何完成查询可能过早返回，也可能多等

| 查询位置 | 实际判断 | 业务侧应补的检查 |
| --- | --- | --- |
| [WorldPartitionStreamingSourceComponent.cpp L110–117](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/Components/WorldPartitionStreamingSourceComponent.cpp#L110-L117)、[WorldPartitionStreamingSource.h L540–549](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Public/WorldPartition/WorldPartitionStreamingSource.h#L540-L549)、[WorldPartitionSubsystem.cpp L1625–1661](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionSubsystem.cpp#L1625-L1661) | 无子系统、Provider 没输出或没有注册分区可遍历，都有返回 true 的路径。指定 Provider 时直接取它的源 | 核对当前世界、分区初始化、源启用、注册与过滤结果，验证源确实位于 B |
| [WorldPartition.cpp L2113–2131](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartition.cpp#L2113-L2131)、[WorldPartitionStreamingPolicy.cpp L160–188](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionStreamingPolicy.cpp#L160-L188) | 非游戏世界或无策略时返回 true。正常查询还会递增 `StreamingStateEpoch`，参与更新哈希 | 以受控频率复查，对同一请求合并重复查询。高频轮询的代价需另测 |
| [WorldPartitionLevelStreamingPolicy.cpp L36–60](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionLevelStreamingPolicy.cpp#L36-L60)、[WorldPartitionSubsystem.cpp L1620–1623](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionSubsystem.cpp#L1620-L1623) | 不指定源时派生策略还检查已加载分区关卡的待处理活动 | 不用全局完成代替出口就绪，其他区域卸载可能拖慢全局条件 |
| [WorldPartitionStreamingPolicy.cpp L1086–1158](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionStreamingPolicy.cpp#L1086-L1158) | 即使指定源也先检查非空间内容。空间查询依据本地有效层集合，Activated 目标不会把仅 Loaded 的层追加进去 | 先确认本地必需层的有效状态。未收到复制时，真正目标可能根本没进入本次查询 |
| [WorldPartitionRuntimeHashSet.cpp L568–660](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/RuntimeHashSet/WorldPartitionRuntimeHashSet.cpp#L568-L660)、[WorldPartitionStreamingPolicy.cpp L1160–1227](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionStreamingPolicy.cpp#L1160-L1227) | 初值为 true，遍历对不满足的 Cell 才置 false。还会跳过特定 HLOD 和由其他层限制的 Cell | 错格网或空候选可能成功。应有正向的目标存在证据。显式查询使用 `bExactState=true` 也无法证明至少有一个命中 |
| [LevelStreaming.h L111–120](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Classes/Engine/LevelStreaming.h#L111-L120)、[WorldPartitionRuntimeLevelStreamingCell.cpp L32–48](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionRuntimeLevelStreamingCell.cpp#L32-L48) | 普通流送对象只有 LoadedVisible 映射为 Activated。LoadedNotVisible、MakingVisible、MakingInvisible 均映射为 Loaded。兜底还有常驻 Cell 的例外 | 源查询采用非精确比较，已激活可满足 Loaded。需要可站立地面时选择 Activated 并另测地面 |

**补一个正向证据。** 对选定的主分区构造局部坐标查询，设置目标格网和层实例名，使用 `bSpatialQuery=true`、`bDataLayersOnly=true`。要用自定义半径须关闭 `bUseGridLoadingRange`，参见 [WorldPartitionStreamingSource.h L245–265](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Public/WorldPartition/WorldPartitionStreamingSource.h#L245-L265)、[WorldPartitionStreamingSource.h L306–312](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Public/WorldPartition/WorldPartitionStreamingSource.h#L306-L312)。[WorldPartition.cpp L2092–2099](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartition.cpp#L2092-L2099) 和 [WorldPartitionStreamingPolicy.cpp L199–241](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionStreamingPolicy.cpp#L199-L241) 表明 `GetIntersectingCells` 成功返回也允许数组为空。检查实际候选、预期层、内容边界和出口对应的标记或地板，接口见 [WorldPartitionRuntimeCellInterface.h L23–49](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Public/WorldPartition/WorldPartitionRuntimeCellInterface.h#L23-L49)。查询还可能包括非空间 Cell，单看数组长度不够。各分区实例坐标变换可对照 [WorldPartitionSubsystem.cpp L1663–1682](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionSubsystem.cpp#L1663-L1682)。

另外两个现成调用者 [DataLayerManager.cpp L557–563](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/DataLayer/DataLayerManager.cpp#L557-L563) 与 [MovieSceneDataLayerSystem.cpp L298–323](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/MovieSceneTracks/Private/Systems/MovieSceneDataLayerSystem.cpp#L298-L323) 均明确关闭空间查询，不能照搬为落点区域检查。引擎测试 [WorldPartitionStreamingGenerationSimulationTests.cpp L46–62](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/Tests/WorldPartition/WorldPartitionStreamingGenerationSimulationTests.cpp#L46-L62) 通过模拟烹饪会话调用该接口，适合扩展一个“错格网必须缺少指定出口”的断言。

### 3.7 传送、运动状态与拥有者同步

- [Actor.cpp L946–1015](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/Actor.cpp#L946-L1015) 中 `TeleportTo` 可能因根组件、静态性或碰撞失败，普通角色路径可经 `FindTeleportSpot` 调整位置。[LevelActor.cpp L1143–1159](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/LevelActor.cpp#L1143-L1159) 显示无阻挡便能返回成功，[LevelActor.cpp L1199–1279](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/LevelActor.cpp#L1199-L1279) 还可能改写候选位置。未被阻挡不保证脚下有地面。特别注意 `bIsATest=true` 的分支仍可能写入变换，不适合当作无副作用的预检。
- 建议先在坐标副本上检查空间余量、出口允许范围和实时地面。[CharacterMovementComponent.h L2102–2119](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Classes/GameFramework/CharacterMovementComponent.h#L2102-L2119) 暴露 `FindFloor`，[CharacterMovementComponent.cpp L7228–7258](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/Components/CharacterMovementComponent.cpp#L7228-L7258) 允许关闭缓存做新探测，[CharacterMovementComponent.cpp L7002–7042](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/Components/CharacterMovementComponent.cpp#L7002-L7042) 处理可行走坡度。检查命中对象属于指定出口、地面可走、距离合适。服务器正式调用 `TeleportTo(..., false, false)`，检查返回值并核验最终位置。成功后若实际位置越界或地面失效，应进入补救流程。
- [Pawn.cpp L1190–1201](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/Pawn.cpp#L1190-L1201) 通知移动组件，[CharacterMovementComponent.cpp L6553–6611](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/Components/CharacterMovementComponent.cpp#L6553-L6611) 置 `bJustTeleported` 并处理基底、地面与运动模式。缺少地面时可进入 Falling。`UpdateFloorFromAdjustment` 也有清空地面的分支，见 [CharacterMovementComponent.cpp L10756–10774](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/Components/CharacterMovementComponent.cpp#L10756-L10774)。
- 普通拥有者的移动纠偏需结合客户端移动与服务器检查。[CharacterMovementComponent.cpp L10420–10484](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/Components/CharacterMovementComponent.cpp#L10420-L10484) 可生成位置校正，[CharacterMovementComponent.cpp L11075–11124](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/Components/CharacterMovementComponent.cpp#L11075-L11124) 发送响应，[CharacterMovementComponent.cpp L11039–11048](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/Components/CharacterMovementComponent.cpp#L11039-L11048) 和 [CharacterMovementComponent.cpp L11305–11405](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/Components/CharacterMovementComponent.cpp#L11305-L11405) 应用位置及移动模式，随后 [CharacterMovementComponent.cpp L8625–8705](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/Components/CharacterMovementComponent.cpp#L8625-L8705) 可能重放保存的移动。非相对基底的模拟代理由 [ActorReplication.cpp L255–271](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/ActorReplication.cpp#L255-L271) 和 [Character.cpp L2012–2032](../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/Character.cpp#L2012-L2032) 进入平滑校正。服务器传送成功这一刻不能证明客户端已经到达。若游戏使用单独的拥有者定位消息，需连同移动预测验证，避免重复位移。

## 4. 可据此实现的业务方案

以下命名仅用于说明项目逻辑。引擎没有替这个传送门实现请求队列、超时和资源所有权管理。

| 阶段 | 服务器 | 拥有者客户端与退出条件 |
| --- | --- | --- |
| 受理 | 用门 ID 查权威目的地，校验角色、距离和权限。创建本次请求编号，保存安全返回点，防止重复提交 | 请求与当前世界、Pawn 和编号绑定。过期响应作废，保持原区域可用 |
| 并行准备 | 确认共享层策略，必要时取得使用权并请求激活。按流送配置建立 B 源，同时发出 Prepare | 在 B 建立本地临时源，使用 Activated。遮罩期间仍让世界正常推进，避免暂停导致更新停滞 |
| 双端就绪 | 服务器独立检查有效层、区域、出口地面与净空，收到匹配请求的 Ready 后再复核 | 等本地层生效、预期内容存在、对应源完成和本地碰撞可用。若地面本身依赖许可，先等关卡显示。Ready 只代表本地检查通过 |
| 提交 | 对仍有效的请求只执行一次传送，回传实际落点。失败则取消，已移动后异常走安全点补救 | 等自身角色与权威位置在容差内收敛，确认相机和普通玩家源已经覆盖 B，重新验证出口 |
| 回收 | 解除此次请求的源和共享层使用权。常驻游戏需求、占用 B 的角色及其他传送请求要继续持有对应资源 | 提交前取消、超时、换 Pawn、离开世界均幂等清理。提交后丢失确认先向服务器核对状态，避免客户端自行回滚 |

共享层若本就由关卡逻辑管理，优先只检查其状态。若确实由传送系统管理，按区域记录原状态、占用者与未完成请求，最后一个消费者离开后再决定是否恢复。不要由失败的一次请求直接把整个共享层设为 Unloaded。

### 待运行的联机验收

每条记录请求编号、世界与网络角色、目标/实际位置、层的请求值与有效值、源坐标及启用状态、匹配的出口内容、关卡状态、可见性事务编号、地面命中、传送结果、超时原因和回收后的引用数。以下是建议的运行验证，未在本次执行。

| 场景 | 预期可观察结果 |
| --- | --- |
| 双客户端专服，B 区冷启动，服务端流送关与开各测一次，再测打包客户端 | 两端都先满足自己的条件，服务器只提交一次。区分编辑器手工加载与打包路径 |
| 服务端流送开，可见性事务开，故意延后服务端目标源 | 客户端可能停在 MakingVisible 并重试。恢复服务端准备后可推进。全程受超时保护 |
| 父层仅 Loaded、延迟有效数组、配置错误格网、禁用或过滤临时源 | 即使完成函数返回 true 也不提交，能分别报告层未生效、内容缺失、源不可用 |
| 激活了错误楼层、落点悬空、被占、调整后超出出口、包加载失败 | 服务器拒绝或走安全点补救，客户端不会凭 Ready 越过复核 |
| 两人共享出口，一人取消或断线，另一个人重复触发 | 迟到的 Ready 不会引发二次传送，另一人的源和共享层继续有效 |
| 高延迟、移动纠偏、镜头滞留 A、原区域卸载变慢 | B 的临时源保留到常规源接管。客户端与服务器最终位置一致，旧区域允许延迟回收 |

## 5. 建议的落地顺序

1. 先把第 2 节的条件编译、读页、长行、OR 并集和范围样例放进独立的 UE 本机基准。常规 CI 在 [tests/search.rs](tests/search.rs) 和 [tests/stdio.rs](tests/stdio.rs) 用自造短样本复现行为，避免依赖引擎源码副本。
2. 分两个独立改动实现可选预算与条件指令栈。记录真实响应字节、续页数、丢行或重行、错误码和峰值内存。沿用 [已有基准方法](research/README.md) 单独测服务延迟。
3. 再根据短区间分布决定批读优先级。范围诊断和长行定位可各自独立交付。多词首例与候选分类保留为可选增强，继续保障现有字面量检索、游标与路径优先级。
