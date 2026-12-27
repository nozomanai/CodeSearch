# CodeSearch · C++ 条件编译提示实测

2026-12-27　[功能设计](CodeSearch-GuardLines.md) · [搜索接口](../README.md#条件编译提示) · [复测命令](../research/README.md#条件编译提示复测) · [原始统计](../research/guardlines-results.json)

**建议默认开启。** 原报告中的 `RequestLevel` 定义和同名日志分别离 `#if WITH_EDITOR` 有 118 行和 245 行。新版在两条命中上都给出了条件行号，核对相同证据少用一次工具调用。**判断某段代码是否会出现在特定构建里，仍需核对宏定义与构建设置。** 本次还找到了 77 处受宏展开控制、调用位置没有任何外围条件提示的实例。

## 1. 原来的判断会怎样改变

在 [WorldPartitionLevelStreamingDynamic.cpp](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionLevelStreamingDynamic.cpp#L206) 搜索 `UWorldPartitionLevelStreamingDynamic::RequestLevel`，看到的定义和日志都带 `"guardLines":[88]`。回读 L88 确认是 `#if WITH_EDITOR`，L629 闭合。在[同名头文件](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Public/WorldPartition/WorldPartitionLevelStreamingDynamic.h#L54)搜索声明也能找到 L54 的同一条件。

**当 `WITH_EDITOR=0` 时，派生类的这条重写和声明都消失。** 沿头文件 L26 的继承关系看，[ULevelStreamingDynamic](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Classes/Engine/LevelStreamingDynamic.h#L21) 没有重写该方法。应继续核对 [ULevelStreaming 的声明](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Classes/Engine/LevelStreaming.h#L709)与[实现](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/LevelStreaming.cpp#L1589)，避免用编辑器实现解释打包游戏。

| 文件与命中 | 两种格式的 `guardLines` | 读到的证据 |
| --- | --- | --- |
| .cpp L206 第 6 列 | `[88]` | `RequestLevel` 定义受 `WITH_EDITOR` 控制 |
| .cpp L333 第 39 列 | `[88]` | 同名日志，不能当成第二个定义 |
| .cpp L666 | 省略 | `Activate` 已经离开 L88–629 的条件块 |
| .cpp L71 | `[64, 70]` | `#if WITH_EDITOR` 的 `#else` 分支 |
| .cpp L776 | `[775]` | `PostLoad` 在 `#if !WITH_EDITOR` 内 |
| .h L56 | `[54]` | 重写声明同样受限 |

用实际 stdio MCP 对比两条查证路径。两版都知道声明所在的文件和范围，先搜索限定名并带三行上下文，最后以 `expectedGeneration` 一次回读 .cpp L86–92、L206–210 和 .h L54–57。旧版多搜了一次本文件内的指令，共 15 条。新版从两条命中去重得到 L88。

| 完成同一次核对 | 旧版 | 新版 |
| --- | ---: | ---: |
| MCP 调用次数 | 3 | 2 |
| 响应合计，包含 JSON-RPC 与换行 | 4,080 B | 2,737 B |

这条路径少收 1,343 B，约 32.9%。它衡量查证成本，没有测量不同模型的误判率。

## 2. 哪些情况仍会误导 AI

### 条件藏在宏定义里

在 `Engine/Source` 和 `Engine/Plugins` 中选了四种编辑器相关的包装宏。以宏名做大小写敏感、完整词搜索，限定到受跟踪的 C++ 文件，排除定义和说明注释。提取原始定义和实际调用片段，用 Clang `-E -P` 切换 `WITH_EDITOR` 与 `WITH_EDITORONLY_DATA` 的四组 0/1 值，逐处比较展开文本。

| 宏 | 调用数 | 需要核对的定义 | 实际影响 |
| --- | ---: | --- | --- |
| `UE_EXPAND_IF_WITH_EDITOR` | 5 | [PaperRenderSceneProxy.h L25–31](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Plugins/2D/Paper2D/Source/Paper2D/Private/PaperRenderSceneProxy.h#L25) | `WITH_EDITOR=0` 时，成员、形参或实参可以消失 |
| `IF_WITH_EDITORONLY_DATA` | 5 | [UObjectGlobals.h L4123–4127](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/CoreUObject/Public/UObject/UObjectGlobals.h#L4123) | 根据 `WITH_EDITORONLY_DATA` 选择两个表达式之一 |
| `LAYOUT_FIELD_EDITORONLY` | 63 | [MemoryLayout.h L485–493](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Core/Public/Serialization/MemoryLayout.h#L485) | 数据开关关闭时，字段声明消失 |
| `LAYOUT_ARRAY_EDITORONLY` | 4 | 同上 | 数据开关关闭时，数组声明消失 |

**8 个文件的 77 处调用都随相应开关改变，调用位置均无 `guardLines`。** 例如 [Niagara L119–122](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Plugins/FX/Niagara/Source/Niagara/Private/NiagaraDataInterfaceRigidMeshCollisionQuery.cpp#L119) 的 L120 命中文案，上一行才有宏名。应扩大上下文，搜索该宏的 `#define`。两份定义分别返回 `[4123]`、`[4123, 4125]`，回读后才知道哪个参数会保留。不能只查 `WITH_EDITOR` 就推断 `WITH_EDITORONLY_DATA` 的值。

这是特意挑选的风险样本，不能据此估算整个引擎的漏报率。四种组合用于分离依赖关系，具体目标配置由项目决定。

### 命中位置只代表这一行

- **还有更早的分支。** [Actor.cpp L2371](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/Actor.cpp#L2354) 返回 `[2354, 2368]`。L2368 的 `#elif !(UE_BUILD_SHIPPING || UE_BUILD_TEST)` 还要求 L2354 的 `WITH_EDITOR` 为假。对实际片段做了六组预处理检查，覆盖两种编辑器开关和普通、Shipping、Test 三种组合。
- **函数里面还会切换条件。** `ULevelStreaming::RequestLevel` 的定义 L1589 无提示，内部 L1724 返回 `[1716]`，L1775 返回 `[1774]`。前者排除 Shipping 和 Test，后者要求 `WITH_EDITOR`。头文件里的 `RuntimeLevel` L87 则同时需要检查 `[54, 85]` 两层。
- **调用本身也可能受控制。** `Activate` 内的 `UE_LOGF`、`check` 分别要追到 [LogMacros.h L185](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Core/Public/Logging/LogMacros.h#L185) 的 `NO_LOGGING` 和 [AssertionMacros.h L222](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Core/Public/Misc/AssertionMacros.h#L222) 的 `DO_CHECK`。`checkSlow` 还涉及 `DO_GUARD_SLOW`。
- **跨文件条件需要另查。** 头文件可能只在某个 `#include` 分支中出现，模块也可能被 `Build.cs` 或 Target 排除。直接按行读取、未启用的后缀、单条提示超过预算时同样可能看不到字段。遇到 `stale_generation` 必须重新搜索。

## 3. 真实代码的覆盖与盲点

### 原报告的 40 个文件

[World Partition 报告](UE-WorldPartition-CodeSearch-MCP.md)直接链接的 40 个文件共 4,009,356 字节，其中 39 个含条件指令。对每个文件搜 `::`、`(`、`)`、`;`、`{`、`}`、`#`、`//`，取 `limit=50`、`contextLines=0`，用两种格式遍历全部页。逐条比较旧版、新版的行列、词编号和顺序，并按 Clang 的条件指令区间独立推算每条命中之前的条件链。

- 每种格式均有 87,383 条命中，顺序、行列和词编号一致。1,885 条条件指令构成 980 个需要回读的起点或分支切换点，逐条比对没有差异。
- 85,498 条非条件指令命中中，22,991 条带提示。其中 **20,828 条（90.59%）连最近的条件行也在前三行之外**，21,081 条至少有一条条件行在三行之外。146 条涉及前序 `#elif` 或 `#else`。这些命中也包含注释、字符串和其他预处理行。
- 按每条非条件指令命中的提示行统计，12,292 条涉及 `WITH_EDITOR`，7,631 条涉及 `UE_BUILD_SHIPPING`，771 条涉及 `UE_BUILD_TEST`，757 条涉及 `UE_WITH_REMOTE_OBJECT_HANDLE`，315 条涉及 `WITH_EDITORONLY_DATA`。计数可以重叠，包含取反和先前分支。识别条件指令无需维护宏名清单。

### 引擎与插件中的条件指令

默认排除规则下，`Engine/Source` 与 `Engine/Plugins` 有 91,740 个受 Git 跟踪且适用扩展的文件。在有 `#` 或 `%:` 的 91,669 个文件上用 Clang 19.1.5 的 `-dump-raw-tokens` 获取原始词法单元，保留未选中分支。分批处理时核对每个文件边界和物理行号，没有词法输出解析失败。再对全部 91,740 个文件逐一调用新版 MCP，检查每条含 `#` 或 `%:` 的搜索命中。

| 检查项 | 结果 |
| --- | ---: |
| 含条件指令的文件 | 24,804 |
| 条件指令总行数 | 207,057 |
| `#if` / `#ifdef` / `#ifndef` | 88,051 / 4,613 / 3,976 |
| `#elif` / `#else` / `#endif` | 1,483 / 12,298 / 96,636 |
| 实际提示过的起点与分支切换点 | 110,421 / 110,421 |
| 条件链有差异的标记行命中 | 0 / 985,328 |
| 最长提示链 / 超过 8 行的命中 | 11 / 97 |

**不要把 0 条差异外推为任意 C++ 输入零漏报。** 这里全量核对的是含标记的行。普通命中另在上面的 40 个文件中验证。四份 USD 的 `usd/resources/codegenTemplates/schemaClass.h` 模板将收尾的 `#endif` 留给生成器，已按当前文本对照。另用普通行首正则初筛时，有 30 个文件与扩展结果不一致，按 Clang 的词法结果复核后均与扩展一致。注释中的伪 `#endif` 会影响简单的指令配对。

最长的实例如 [WireInterfaceImpl.cpp L148](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Plugins/Enterprise/DatasmithCADImporter/Source/WireInterface/Private/WireInterfaceImpl.cpp#L148)，提示为 `[8, 111, 115, 119, 123, 127, 131, 135, 139, 143, 147]`。`read_ranges` 一次最多接收 8 个区间，将邻近行合并成 L8 和 L111–148 两段，实测一次就能读完。

## 4. 延迟与分页代价

Windows x64，Rust 1.92.0 Release，直连 stdio MCP，关闭监听。两版索引均为 103,677 个文件、960,002,122 字节，覆盖异常计数全为零。旧版来自改动前的 `ce0d2be`，引擎为 `UnrealEngine-Angelscript` 的 `f62dffb`。本机没有旧基准的 Lyra 和历史清单，本次从 41,996 个受跟踪的 `.cpp` 按原抽样算法取同一批 300 个词进行前后对照。

表中数值均为旧版 → 新版。时间从写入请求到读完整帧，单位为毫秒，最大响应含 JSON-RPC 封装和换行。前四行按单页计时，后三行使用 `matches`，按一次读完全部页计时，各重复 31 次。热查询为首轮之后连续五轮。

| 负载 | P50 ms | P95 ms | 最大响应 B | 页数 |
| --- | ---: | ---: | ---: | ---: |
| 300 个搜索词，首轮 | 0.261 → 0.261 | 1.527 → 1.546 | 3,451 → 3,451 | 300 → 300 |
| 同一批词，热查询 | 0.245 → 0.283 | 1.476 → 1.448 | 3,452 → 3,452 | 1,500 → 1,500 |
| 40 文件全页 `matches` | 0.429 → 0.503 | 1.832 → 2.099 | 3,461 → 3,459 | 3,115 → 3,291 |
| 40 文件全页 `blocks` | 0.507 → 0.590 | 1.844 → 2.191 | 3,477 → 3,477 | 3,531 → 3,713 |
| 约 4 MiB，无外围条件，末尾 1 条 | 0.179 → 0.360 | 0.507 → 0.529 | 304 → 304 | 1 → 1 |
| 约 4 MiB，末尾密集 81 条 | 0.434 → 0.815 | 1.296 → 1.634 | 3,046 → 3,405 | 2 → 2 |
| 64 文件常见词共 192 条 | 0.605 → 0.635 | 1.336 → 1.618 | 3,429 → 3,383 | 6 → 8 |

密集翻页的成本更明显，`matches` 和 `blocks` 总页数分别增加 5.65% 和 5.15%，累计请求时间分别增加 20.45% 和 21.31%。每页会重建必要的扫描状态，适合查证少量关键命中，大范围逐页导出会多付出时间。

按文档命令独立复跑一次，命中、条件链、页数和原案例的响应总量一致。热查询 P50 为 0.238 → 0.264 ms，P95 为 1.311 → 1.300 ms。两种格式密集翻页的累计时间分别增加 25.10% 和 24.92%。两轮统计均为本机观察值，复跑计时见 [`repeatTimings`](../research/guardlines-results.json)。

## 5. 验证边界

- [扩展实现](../src/search/extensions/cpp.rs)在命中前按需扫描快照。编译期 `cpp-guards` 默认启用，按后缀限定范围，`.h`、`.inc` 按可能的 C++ 头文件处理。不会修改收录范围或保存新的常驻索引。
- [搜索测试](../tests/search.rs)、[分页对照](../tests/oracle.rs)和 [stdio 测试](../tests/stdio.rs)还覆盖 CRLF、注释、原始字符串、续行、`#elifdef`、`#elifndef`、同页多轮、取消、共享更新与代次失效。搜索整帧仍限 4,096 字节。单条过长时先去邻行，再整组去提示，保留原始命中。
- Clang 只用于独立复核。片段预处理验证了分支选择与宏展开，未编译整个 UE，未运行 PIE、专服或打包游戏，也未对不同模型进行盲测。
