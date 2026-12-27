# 用一次 UE 联机突进任务评估 CodeSearch MCP

2026-12-26 · 实测对象为本次会话的 `search_source` · 建议先做按行读取，再改分页与检索提示

**最值得先解决的问题是找到函数之后，如何把它读完。** 搜 `UAbilityTask_PlayMontageAndWait::Activate(` 一次就能定位到第 124 行。但最大上下文只带出函数本身的前 4 行，连播放调用都没看到。为了核对 124–188 行的全部分支，已知关键词的读法用了 9 页，宽词读法用了 18 页。这 65 行按一个简单的连续文本响应试算只需 3,178 字节，现有 4 KiB 上限有望保留。

| 优先级 | 给维护者的决定 | 本次证据 | 建议验收线 |
| --- | --- | --- | --- |
| P0 | 在同一索引快照上增加 `read_source`，支持行区间和长行续读 | 第 160 行的网络条件和头文件第 68 行的末尾默认值都容易漏掉 | 已知区间时一页读全样例 65 行，长行能无损拼回 |
| P1 | 在一次响应内填充多轮命中，增加可选的合并上下文 | 同一组 12 个 RPC 命中用了 4 页，调大 `perFile` 后一页装下。另一组上下文 30 行中只有 15 行不同 | 保持现有命中顺序、无漏行，RPC 样例压到一页，重叠上下文只发一次 |
| P1 | 区分“路径未收录”和“文件中没有该词” | 正确文件搜空、拼错路径和插件描述文件搜空，返回结构相同 | 精确路径有独立状态，未收录时不猜测磁盘文件是否存在 |
| P2 | 支持多关键词 OR 检索 | 追踪一个 RPC 要分别查原名、实现名和校验名 | 一组 `queries` 覆盖各词的命中并集，同一行只计一次并标明命中了哪些词 |
| P3 | 在 MCP 工具说明中提示 UE RPC 和跨行函数签名的查法 | 整词检索漏掉 `_Implementation`，限定名末尾多一个括号也能从 1 条变成 0 条 | 在 `tools/list` 中说明后缀和括号的影响，保留原有字面量和整词语义 |

## 1. 实验范围和计数

模拟一个联机动作游戏的开发任务。玩家按键后立即播放带 Root Motion 的突进蒙太奇，服务器复核体力和冷却，旁观者看到动作与位移。要求能解释服务器拒绝、技能主动取消、另一段动画打断、重复输入以及播放失败后的行为。交付边界是**能据此开始实现和设计联机测试的源码调查**。不含打击判定、伤害、目标选择、动画资产制作或完整游戏。

- 引擎根为 `UnrealEngine-Angelscript`，Git HEAD 为 `f62dffb7861dfc70d27e4ab1441fae3a3dd8a173`。`Engine/Source/Runtime/Launch/Resources/Version.h` 第 59–61 行标记为 5.9.0。这里仅描述这份工作树。
- CodeSearch 对照仓库 HEAD 为 `1443536a4973cfa02ca28a5aa448e924b9cb7285`，Cargo 版本为 `0.1.0`。运行中的 MCP 没有返回构建提交号，以下把**实际响应**与**对照仓库实现**分开说明。
- UE 源码正文只通过 CodeSearch MCP 读取。脚本按 `generation + root + path + line` 整理命中及邻行，检查断点并追加查询。Git 用于核对版本及文件是否受跟踪。CodeSearch 自身未列为该 MCP 的搜索根，其 Rust 源码和测试在目标仓库本地核对。
- 共发出 **695 次**工具调用，包含探索、补行、复核和特意重复的对照。启动探查 2 次，源码调查及交叉核对 570 次，固定对照及参数实验 123 次。692 次正常响应，含 48 次零命中。另有两次 `contextLines=4` 参数错误和一次刻意改参数的游标错误。正常响应均为 `generation=1`，没有出现 `updating:true` 或非零 `coverage`。命中涉及 27 个不同文件，含对照和旁支。无超时。
- 570 次调查请求里，552 次指定了 `file`，74 次带游标。多数请求发生在已经知道路径之后。这是本次脚本策略的工作量，不能作最低调用次数、模型交互轮数或服务耗时使用。未测冷启动、吞吐、P95 或其他版本。
- 这次用静态源码还原控制流，未编译引擎，未运行 PIE、专服或抓包。下文标为“建议”“风险”“待验证”的内容均未作运行时证明。

## 2. 复现实验

### 2.1 同一个函数，用多少页才能看全

以下是 `tools/call` 中 `name = search_source` 对应的 `arguments`。只配置上述一个根。除注明外，保持默认区分大小写，`wholeWord=false`，不指定 `perFile`。每个词从无游标开始，逐页回传原参数和 `nextCursor`，直到 `hasMore=false`。

~~~json
{
  "file": "Engine/Plugins/Runtime/GameplayAbilities/Source/GameplayAbilities/Private/Abilities/Tasks/AbilityTask_PlayMontageAndWait.cpp",
  "query": "UAbilityTask_PlayMontageAndWait::Activate(",
  "contextLines": 3,
  "limit": 50
}
~~~

| 更换 query，其余参数保持一致 | 返回页 | 命中行条数 | 展开行次 | 不同行号 | 目标区间覆盖 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 只查上面的限定名 | 1 | 1 | 7 | 7 | 4/65 |
| `UAbilityTask_PlayMontageAndWait::` | 2 | 14 | 98 | 85 | 21/65 |
| `Montage` | 9 | 52 | 363 | 213 | 58/65 |
| `Montage`、`Ability` | 17 | 108 | 755 | 261 | 63/65 |
| 上一组再加 `OnCancelled.Broadcast()` | 18 | 110 | 769 | 263 | 65/65 |
| 下列 8 个已知词 | 9 | 35 | 245 | 149 | 65/65 |

~~~json
["::Activate()", "bPlayedMontage", "ActorInfo", "ShouldBroadcastAbilityTaskDelegates()", ".BindUObject", "Character", "ABILITY_LOG", "SetWaitingOnAvatar()"]
~~~

“展开行次”把每条命中的 `before + text + after` 全部计入，包含空行和重复行。“不同行号”对整组查询按位置去重，“目标区间覆盖”再限定 124–188 行。只计位置无法保证整行完整，另核对该函数的 65 行均未出现裁剪省略号。每一组独立统计，不能把各行页数相加当成一次阅读成本。8 个词是读完后选取的对照，实际首次探索时尚不知道这些词。

最有价值的缺口在 `Montage` 的结果里。9 页后仍缺 135、143、160、161、184、185、186。**第 160 行恰好写明自主代理还需要满足 `LocalPredicted` 策略才能改位移缩放。** 若只看第 159 行和第 162 行，很容易误判适用角色。加搜 `Ability` 后只缺 185、186，其中包括闭合括号和空行。即使剩余行看起来无关，也需要可验证的办法确定函数已读完。

### 2.2 分页有两种独立成本

- **按命中附带上下文容易重复。** 在 `AbilitySystemComponent_Abilities.cpp` 精确文件内查 `DenyClientActivation`，`contextLines=2, limit=10`。命中 1484、1485、1486、1487、2059、2061 共 6 行，展开 30 行次，实为 1482–1489 和 2057–2063 两段共 15 行。合并可省一半行次，实际节省字节应另测。
- **文件轮次也会导致短页。** 以下请求完整返回 12 条，分成 `6 / 2 / 2 / 2` 四页。只增加 `"perFile":50`，相同的 12 个位置一页返回。后一种设置会改变多文件排序，适合作为已知范围的临时用法。`limit` 只决定上限，不能保证页填满。

~~~json
{
  "filePattern": "Engine/Plugins/Runtime/GameplayAbilities/Source/GameplayAbilities/**",
  "query": "ServerTryActivateAbility",
  "wholeWord": true,
  "contextLines": 0,
  "limit": 50
}
~~~

**对照仓库中的原因**　[src/search/mod.rs](src/search/mod.rs) 的 `run` 按轮次分配每文件配额，跨文件默认每轮 2 条。扫描走到末尾时，只要有 `overflow` 就返回下一轮游标，当前页即使还有空间也会结束。续页还会根据 `round × per_file + within` 再跳过此前命中。后者是代码中可见的重复工作，本次未单独测量这部分延迟。

### 2.3 四种容易作出错误判断的检索

| 复现方式 | 实际响应 | 对阅读的影响与当前可行做法 |
| --- | --- | --- |
| 在 `Engine/Source/Runtime/Engine/Private/Components/CharacterMovementComponent.cpp` 搜 `UCharacterMovementComponent::MoveAutonomous(`，再去掉末尾 `(`，上下文取 3 | 0 条变成 1 条。10684 行为方法名，10685 行才是左括号 | 字面量跨不了行。先查不带括号的限定名，再看邻行 |
| 用 2.2 的整词请求查 RPC，再将词改为 `ServerTryActivateAbility_Implementation` | 前者 12 条，缺实现。后者 2 条，分别是 2017 行定义和 4199 行批处理调用 | 下划线属于标识符。头文件 `UFUNCTION(Server, reliable, WithValidation)` 的方法，要另找 `_Implementation` 和 `_Validate` |
| 同一 glob 查 `PlayMontage` 整词，再查 `PlayMontage(` 和 `UAbilitySystemComponent::PlayMontage(`，后两次关闭整词 | 9 条中 5 条来自日志或控制台变量字符串。带左括号得到 4 条，含 1 处声明、1 处定义和 2 处调用。限定名缩至 1 条 | 整词仍包含字符串。函数定义优先查限定名，调用点需要核对接收对象和上下文 |
| 将 2.1 的文件改为对应 `Public/Abilities/Tasks/AbilityTask_PlayMontageAndWait.h`，查 `CreatePlayMontageAndWaitProxy`，上下文取 1 | 第 67 行命中，邻行 68 在 `bool bA…` 截断。另搜 `bool bAllowInterruptAfterBlendOut =` 才看到 `false`，此时文本左端又被裁掉 | 默认参数会影响中断分支。当前只有省略号，无法依靠结构化字段请求缺失部分 |

还有一类零命中与源码语义无关。用 2.1 的精确路径搜不存在的 `NoSuchAbility_4755XYZ`，把文件名改成 `AbilityTask_PlayMontageAndWaIt_TYPO.cpp` 再搜，或在 `Engine/Plugins/Runtime/GameplayAbilities/GameplayAbilities.uplugin` 搜 `FileVersion`，均得到下面的响应。拼错路径改搜真实的 `UAbilityTask_PlayMontageAndWait::Activate(` 也相同。

~~~json
{"generation":1,"returnedMatches":0,"hasMore":false,"files":[]}
~~~

> **2026-12-27 修复复测**　上面保留的是原始响应。用本机 `UnrealEngine-Angelscript` 的同一份新快照复测，正确路径搜空返回 `scopeStatus: "indexed"`，拼错路径和默认未收录的 `.uplugin` 均返回 `"not_in_index"`。原查询仍命中第 124 行。多文件同名时返回 `"ambiguous"`，详见[精确路径的收录状态](README.md#精确路径的收录状态)。

Git 能确认该 `.uplugin` 受跟踪。对照仓库 [src/config.rs](src/config.rs) 默认扩展名不含 `uplugin`、`uproject`、`ini`，含 `cs`。同次检索在模块 `GameplayAbilities.Build.cs` 中查 `GameplayAbilities` 有 2 条。仅凭零命中无法反推出运行服务的配置。`coverage` 也不列出所有因规则排除的路径。应允许核对当前生效的扩展名和跳过规则。若要覆盖 UE 描述文件，可以做显式可选的 UE 预设，保留已有扩展名。当前 `--extensions` 是替换列表。

**已有效的边界检查**　`contextLines=4` 返回 `invalid_arguments` 并给出 `0..3`。取 2.1 中类名前缀的第一页游标，把上下文从 3 改成 2，得到 `invalid_cursor`。恢复原参数再带原游标，正常取得剩余 6 条。建议保留这种严格绑定。本次未改动索引或重启服务来测试失效场景。

## 3. 建议的实现与验收

### P0　让搜索结果能直接接续到源码

新增只读 `read_source`，继续使用现有 `search_source` 做发现。下面是**设计草案**，当前服务没有这个接口。

~~~json
{
  "root": "UnrealEngine-Angelscript",
  "file": "Engine/Plugins/Runtime/GameplayAbilities/Source/GameplayAbilities/Private/Abilities/Tasks/AbilityTask_PlayMontageAndWait.cpp",
  "startLine": 124,
  "endLine": 188,
  "expectedGeneration": 1
}
~~~

- 行号从 1 开始，闭区间。返回 `generation, root, path, startLine, endLine, text, hasMore`，行号表示实际返回范围，以一个字符串保存连续文本，换行统一为 LF。到文件末尾显式给 `eof`。末行无换行、空行和 BOM 要有固定测试。
- 优先按整行装页。装不下下一行且本页已有内容时留给下一页。若单行就超限，沿 UTF-8 字符边界拆分，返回行内起止字节、`partialLine` 和 `nextCursor`。续读不得悄悄丢字符或插入省略号。普通搜索继续裁剪，但对命中和邻行分别返回裁剪方向、原行字节数、片段起始字节，便于按原始列号高亮。
- 由服务端核对根与精确相对路径，只允许获取已收录文档。复用快照、超时、取消、`updating` 和覆盖提示。游标绑定操作类型、范围、文档、进程和代次。代次不符返回 `stale_generation`，提示重新定位。若需跨服务重启严格一致，可把搜索返回的文档句柄也绑定实例，单独的代次数字可能重复。
- 先用路径定位文档，再按换行符取范围。可先按段查已排序文档并测量常用文件的随机读取开销，需要时加路径表、惰性稀疏行偏移。路径表的大小写、斜杠规则应与现有 `file` 一致，歧义需显式报错。避免每次读取都重新扫描全索引，避免在请求路径上访问磁盘。

**字节估算可复核。** 用上述 8 词取得的 65 行按行号排序，用 LF 连接，不附加末尾换行，得到 2,404 字节。以同一根名、完整相对路径、`generation=1`、`startLine=124`、`endLine=188`、`hasMore=false` 和 `text` 做紧凑 JSON，得到 2,853 字节。把该 JSON 作为 MCP 文本块，按下面的传统响应封装，连换行计 3,178 字节。未计现代协议元数据、长请求 ID 及可选字段。它说明样例有装入一页的空间，仍需用真实协议测试验收。

~~~js
// text 是按行拼接的函数内容。root 和 path 与上例的 root 和 file 相同。
const page = { generation: 1, root, path, startLine: 124, endLine: 188, hasMore: false, text }
const content = [{ type: "text", text: JSON.stringify(page) }]
const reply = { jsonrpc: "2.0", id: 1, result: { content, isError: false } }
const bytes = new TextEncoder().encode(JSON.stringify(reply) + "\n").length
~~~

| 落点 | 第一版要改的地方 |
| --- | --- |
| [src/source.rs](src/source.rs) 与 [src/index.rs](src/index.rs) | `Document.text` 已保留解码后的正文，`Snapshot → Segment.docs` 可复用。补上精确路径查找能力并处理多根同名 |
| [src/service/mod.rs](src/service/mod.rs) | 从 `search_until` 抽出获取快照、核对版本和发布状态的公共步骤，读与搜共享超时和取消 |
| [src/search/page.rs](src/search/page.rs) 与 [src/search/cursor.rs](src/search/cursor.rs) | 现有片段目标为 220 字节，内部文本预算为 3500，游标预留 144。复用双重转义后的预算算法，为连续读取单独定义续读位置 |
| [src/mcp/protocol.rs](src/mcp/protocol.rs) 与 [src/mcp/mod.rs](src/mcp/mod.rs) | `definition`、`tools/list`、`dispatch`、`Call.request` 和 `Action::Search` 目前按单工具处理。扩展请求枚举，沿用有界队列与完整响应 4096 字节复核 |
| [tests/stdio.rs](tests/stdio.rs) 与 [desktop/src/probe.rs](desktop/src/probe.rs) | 传统协议测试有 `listed.len() == 1` 的断言，桌面探针直接构造 `search_source` 请求。按名称检查新旧工具，桌面搜索可增加“从命中行展开”操作 |

### P1　把有限预算用在不同的代码上

1. **一页可以跨轮。** 在 `run` 的一轮结束后，如果有溢出且尚有空间，在同一个 `PageBuilder` 上继续下一轮。沿用原有每文件公平顺序，直到达到条数、字节或截止时间边界。游标指向首个尚未输出的命中。先测 2.2 的 RPC 样例，再测试超多文件的短词。不要为填满一页牺牲首次响应或使一次有效检索超时。
2. **上下文分块。** 保留默认返回格式，另提供 `format="blocks"`。同页同文件的相邻或重叠行区间只存一份文本，另列 `hits[{line,column,…}]` 和命中顺序。`returnedMatches` 仍计匹配行。跨页允许重复边缘上下文，不能重复或遗漏匹配行。`DenyClientActivation` 应得到 2 块、15 行、6 条可定位命中。
3. **精确路径先确定范围。** [src/search/mod.rs](src/search/mod.rs) 当前先筛字面量候选再调用 `includes_path`。不能仅靠候选判断文件存在。复用 P0 的路径查找，在精确文件请求上返回 `scopeStatus=indexed | not_in_index | ambiguous`，必要时报告已知的规则排除原因。通配符查询保持惰性，避免只为诊断零命中遍历全部文件。

### P2　一次提交多个关键词，查找任意一项

**2026-12-27 实现与复测**　在 2.2 的请求中，将 `query` 替换成下列数组，保留原来的 glob、`wholeWord=true` 和 `limit=50`。完整请求见 [README](README.md#多词搜索和-ue-源码定位)。

~~~json
{"queries":["ServerTryActivateAbility","ServerTryActivateAbility_Implementation","ServerTryActivateAbility_Validate"]}
~~~

各词先独立筛选候选文件，再取并集，声明和实现可以分散在不同文件。每行只计一次，`queryIds` 记录所有命中词的编号，从 1 开始。各词共享同一次请求的快照、字节和时间预算。

用本地 Release 版通过 MCP stdio 复测同一 UE 提交。三个词分别命中 12、2、1 行。批量查询的 `matches` 和 `blocks` 均用 2 页返回 15 行，路径、行号、首列和编号与独立查询的并集一致。其中 `AbilitySystemComponent_Abilities.cpp` 第 2017、4199 行的编号为 `[2]`，第 2022 行为 `[3]`。一次提交多个关键词后仍要检查 `hasMore`。

### P3　在工具说明中告诉 AI 怎样避免漏搜

`tools/list` 中的 `search_source` 说明给出两条建议。服务仍按传入的字面量检索，不自动改写查询或推断 C++ 调用关系。

- 搜 C++ 定义时先用 `类名::函数名`，配合邻行或 `read_source` 确认签名。复测 `UCharacterMovementComponent::MoveAutonomous(` 得到 0 条，去掉末尾括号后命中第 10684 行，左括号在下一行。
- 查 UE RPC 时，整词匹配会把下划线视为标识符的一部分。用 P2 的数组同时查原名和 `_Implementation`，声明带 `WithValidation` 时加上 `_Validate`。

## 4. 这次任务还原出的 UE 架构

**模拟设计选择**　用复制移动的 `ACharacter`，角色上挂复制的 `UAbilitySystemComponent`（ASC），Owner 和 Avatar 均为该角色。采用默认角色移动组件（CMC）的打包移动 RPC，使用主动画实例、非循环单段蒙太奇和 `RootMotionFromMontagesOnly`。技能选 `LocalPredicted`、`InstancedPerActor`、关闭活动期间重触发。用常规非叠层 Gameplay Effect（GE）扣体力和施加冷却。由服务端和拥有端各运行自己的技能实例，旁观端只接收表现与移动数据。以下按这个选型追踪。

~~~mermaid
sequenceDiagram
    participant O as 拥有端 ASC / 技能
    participant M as 拥有端动画与 CMC
    participant S as 服务端 ASC / 技能
    participant C as 服务端动画与 CMC
    participant R as 旁观端
    O->>M: PrePredictionActivation 刷出待发送移动
    O->>S: ServerTryActivateAbility(Handle, Key)
    O->>O: 本地预测激活与 CommitAbility
    O->>M: PlayMontageAndWait 启动蒙太奇
    M->>C: 上报移动，保留本地 SavedMove
    alt 服务端通过激活检查
        S-->>O: ClientActivateAbilitySucceed 确认实例
        S->>S: CallActivateAbility 再执行技能提交逻辑
        S->>C: 服务端自己播放并模拟
        S-->>O: ReplicatedPredictionKeyMap 确认预测进度
        S-->>R: RepAnimMontageInfo 同步播放
        C-->>R: RepRootMotion 同步移动基准
    else 服务端拒绝激活
        S-->>O: ClientActivateAbilityFailed(Handle, Key)
        O->>M: 拒绝委托尝试淡出预测蒙太奇
        O->>O: 匹配实例标为 Rejected 并请求结束
    end
    opt 服务端移动校验发现偏差且需要纠正
        C-->>M: 移动纠正，可能附带蒙太奇轨道位置
        M->>M: 应用校正并重演未确认移动
    end
~~~

图示为依赖关系。不同对象的属性复制、RPC、动画回调和移动包没有图中所画的全局到达顺序。特别要区分 `FPredictionKey`（预测动作）、`PlayInstanceId`（蒙太奇播放次数标识）与移动时间戳（确认和重演移动）。排查时三个值都要记录。

### 4.1 从授予技能到服务端裁决

下文行号均为上述 UE 工作树的 1 基行号。`AbilitySystemComponent_Abilities.cpp` 负责激活、主要 RPC 与蒙太奇逻辑，`AbilitySystemComponent.cpp` 负责这里用到的复制注册和 GE 应用。两者属于同一个类。

| 阶段 | 调用、状态与分支 | 关键源码位置 |
| --- | --- | --- |
| 初始化 | `InitAbilityActorInfo` 连接 Owner、Avatar、ASC，`InitFromActor` 在 Avatar 上查网格和移动组件。`GetAnimInstance` 可按标签取链接图实例。本例选主实例，避免与角色取根运动实例的入口不一致 | `AbilitySystemComponent_Abilities.cpp` 162–220，`GameplayAbilityTypes.cpp` 24–105，`Character.cpp` 1780–1782 |
| 授予与输入 | 服务端 `GiveAbility` 建立 Spec，按所选策略创建实例并标脏。`ActivatableAbilities` 使用 `COND_ReplayOrOwner`。内置输入入口 `AbilityLocalInputPressed` 对未活动的 Spec 调 `TryActivateAbility`。模拟代理会被拒绝 | `AbilitySystemComponent_Abilities.cpp` 293–332、2794–2840、1605–1683，`AbilitySystemComponent.cpp` 2029–2030 |
| 激活门槛 | `InternalTryActivateAbility` 查 Spec、执行策略和 `CanActivateAbility`，后者检查冷却、消耗、标签等。活动中的每角色实例在禁用重触发时返回失败 | `AbilitySystemComponent_Abilities.cpp` 1705–1859，`GameplayAbility.cpp` 458–530 |
| 客户端预测 | `PrePredictionActivation` 在本例先调用 `FlushServerMoves`。进入 `FScopedPredictionWindow`，`SetPredicting`，经 `CallServerTryActivateAbility` 发请求，随后本地 `CallActivateAbility`。默认不批处理，批处理入口也会走同一 RPC 实现 | `AbilitySystemComponent_Abilities.cpp` 1926–1967、1997–2014、4195–4204、4255–4277，`AbilitySystemComponent.h` 1305、1725–1726，`GameplayPrediction.cpp` 409–437 |
| 服务端 | `ServerTryActivateAbility_Implementation` 转 `InternalServerTryActivateAbility`，核对 Spec、安全策略等，再带入客户端的键调用 `InternalTryActivateAbility`。校验通过后给远程拥有端发成功 RPC，再走服务端 `CallActivateAbility`。检查失败时发失败 RPC | `AbilitySystemComponent_Abilities.cpp` 1873–1924、2017–2025、2055–2124 |
| 技能提交 | `CallActivateAbility` 先 `PreActivate` 再进 `ActivateAbility`。本例由项目在 `ActivateAbility` 显式调用 `CommitAbility`，再次检查后由 `CommitExecute` 先施加冷却再扣消耗。`CheckCooldown` 查标签，`CheckCost` 检查属性修改能否应用 | `GameplayAbility.cpp` 593–607、649–690、941–1025、1065–1144 |

**设计后果**　服务端发出的“激活成功”可以早于项目代码里的 `CommitAbility`。所以要区分“拒绝激活”“激活后提交失败”和“已提交但动画没播起来”。建议先校验蒙太奇、网格与动画实例可用，再提交，然后立即在原预测窗口内启动任务。提交失败直接结束并按策略通知远端。提交后播失败是否退体力、撤冷却由项目定义，不能指望 `EndAbility` 自动撤掉已生效的权威 GE。

### 4.2 预测键如何联系技能、动画与消耗

1. **成功确认。** `ClientActivateAbilitySucceedWithEventData_Implementation` 对本地预测技能按键匹配已有实例，执行 `ConfirmActivateSucceed`，避免在拥有端重新播放一次。`GameplayAbilityTypes.cpp` 177–187 区分 `Confirmed` 和 `Rejected`，确认还会打开远端结束标志。参见 `AbilitySystemComponent_Abilities.cpp` 2363–2431、`GameplayAbility.cpp` 1032–1036。
2. **权威状态追上预测。** 服务端预测窗口按条件把键写入 `ReplicatedPredictionKeyMap`，该属性只发给拥有端。快速数组新增或变更进入 `FReplicatedPredictionKeyItem::OnRep`，对适用的客户端键执行 `CatchUpTo`。这是清理临时预测效果的另一条路径。参见 `GameplayPrediction.cpp` 388–405、485–540、595–615，`GameplayPrediction.h` 585–586，`AbilitySystemComponent.cpp` 2036–2038。
3. **消耗与冷却。** `ApplyGameplayEffectToOwner` 使用 `GetPredictionKeyForNewAction`。客户端有本地预测键时，瞬时 GE 先作为可移除的活动效果处理。对非叠层预测效果，按配置分别绑定拒绝与追上回调，或注册合并回调，最终移除预测副本。此机制不涵盖随意修改的项目变量。参见 `GameplayAbility.cpp` 2041–2070，`AbilitySystemComponent.cpp` 1233–1249、1439–1453，`GameplayEffect.cpp` 4455–4483。
4. **服务器拒绝。** `ClientActivateAbilityFailed_Implementation` 先对正键广播 `BroadcastRejectedDelegate`，再查 Spec 和键相符的实例，设置拒绝状态并调用 `K2_EndAbility`。后者传入 `bWasCancelled=false`。蒙太奇只有取到可继续预测的键时才绑定 `OnPredictiveMontageRejected`，回调检查该资产是否仍在播，再请求用 0.25 秒淡出。不能依赖它一定触发某个任务完成回调。参见 `AbilitySystemComponent_Abilities.cpp` 2280–2332、3130–3135、3258–3270，`AbilitySystemComponent.h` 281–284，`GameplayPrediction.cpp` 300–308，`GameplayAbility.cpp` 1453–1459。

**待验证风险**　`OnPredictiveMontageRejected` 绑定的是蒙太奇资产，所见分支只检查 `Montage_IsPlaying`，没有比较 `PlayInstanceId`。手动提前结束后立刻重放同一资产、旧拒绝迟到时，值得检查是否可能影响新播放。这里只提出复现条件，不断言一定发生。

### 4.3 从任务到根运动

- `CreatePlayMontageAndWaitProxy` 通过 `NewAbilityTask` 创建并初始化。C++ 调用者先绑定结果委托，再 `ReadyForActivation`。无需资源调度时 `PerformActivation` 直接调用 `Activate`，若任务尚未结束才通知组件，能力通过 `OnGameplayTaskActivated` 跟踪任务。参见 `AbilityTask.h` 141–148，`GameplayTask.cpp` 57–72、276–296，`GameplayTasksComponent.cpp` 81–108，`GameplayAbility.cpp` 1559–1584。
- `AbilityTask_PlayMontageAndWait.cpp` 106–188 先调 ASC 的 `PlayMontage`。成功后会再检查技能是否仍活动，因为播放过程可能同步触发其他回调。随后才绑定取消、混入、混出、结束委托并设置缩放。`AbilityTask.cpp` 249–258 的广播门槛是存在能力且能力仍活动。
- `AbilitySystemComponent_Abilities.cpp` 3036–3140 的 `PlayMontageInternal` 调 `UAnimInstance::Montage_Play`，成功后保存本地动画、驱动技能与 `PlayInstanceId`，设置技能当前蒙太奇，可跳到指定 Section。`AnimInstance.cpp` 2917–3004 检查长度、Slot、骨架等，按参数停止同组旧播放，创建并记录实例。起播本身就可能触发旧任务的中断。
- `CharacterMovementComponent.cpp` 2791、2940–2954、12047–12085 的 `PerformMovement → TickCharacterPose` 在姿势推进前缓存位移缩放。`SkeletalMeshComponent.cpp` 1938–1961、1696–1779 进入动画更新。`AnimInstance.cpp` 635–652、743–849、2431–2468 推进蒙太奇。`AnimMontage.cpp` 2650–2664 从轨道区间提取并累积根运动。
- `SkeletalMeshComponent.cpp` 4499–4546 消费已提取的根运动，CMC 缩放平移、累加、转世界空间，计算和约束速度，再进入 `StartNewPhysics`（`CharacterMovementComponent.cpp` 2981–2988、3053）。`SkeletalMeshComponent.cpp` 4771–4779 的网络蒙太奇检查要求 `RootMotionFromMontagesOnly`、存在根运动实例且未禁用根运动。项目不应再施加一份相同的手工位移。

### 4.4 拥有端和旁观端如何收敛

| 谁在处理 | 同步内容及判定 | 定位方法 |
| --- | --- | --- |
| 旁观端 ASC | 权威端更新 `RepAnimMontageInfo`，`TickComponent` 持续刷新播放速率、位置、混合与停止状态等。复制注册处使用 `COND_None`。`OnRep_ReplicatedAnimMontage` 在动画实例未就绪时置 `bPendingMontageRep`，初始化入口有重试。接收端按 `!IsLocallyControlled()` 决定是否应用播放逻辑 | `AbilitySystemComponent.cpp` 2020–2025、2288–2297，`AbilitySystemComponent.h` 1777–1779，`AbilitySystemComponent_Abilities.cpp` 140–147、212–220、3087–3126、3159–3255、3280–3305 |
| 旁观端动画 | 资产或 `PlayInstanceId` 改变、或满足受开关控制的重启条件时走 `PlayMontageSimulated`。接着处理速率、停止和分段。允许位置修正、同段且在播时，非回放分支的阈值为 0.1 秒。跨段有其他处理 | `AbilitySystemComponent_Abilities.cpp` 3143–3156、3291–3293、3323–3341、3373–3448，`GameplayAbilityRepAnimMontage.cpp` 24–54、83、104–112 |
| 旁观端角色 | `ACharacter::PreReplication` 在复制移动且有网络根运动时填充 `RepRootMotion`。该属性及位移缩放是 `COND_SimulatedOnly`。`OnRep_RootMotion` 缓存移动。`SimulatedTick` 先推进动画并模拟，再尝试 `SimulatedRootMotionPositionFixup`。要求缓冲记录足够新（≤0.5 秒）、动画一致、同段、未判为绕环且服务器未超前。可用时恢复基准并按轨道差重演 | `Character.cpp` 1794–1820、1829–1935、2036–2081、2153–2160，`CharacterMovementComponent.cpp` 1890–1946、2116–2147 |
| 拥有端与服务端 CMC | 自主端 `ReplicateMoveToServer` 本地执行并保存移动。`FSavedMove_Character::PostUpdate` 记录蒙太奇、轨道位置和根运动量。服务端 `ServerMove_PerformMovement` 调 `MoveAutonomous` 再检查移动误差，符合条件时产生 `PendingAdjustment` | `CharacterMovementComponent.cpp` 6478–6481、8926、9040–9047、9105、12937–12946、9947–9986、10073–10084、10421–10483、10543–10560、10684–10712 |
| 拥有端纠正 | 按服务器当时是否在播网络根运动蒙太奇等条件选择纠正类型。只考虑本例的动画根运动时，可能收到普通位置纠正，也可能附带轨道时间。后者先应用普通位置纠正，再核对被确认的时间戳，必要时跳轨道并设置重模拟标志。后续 `ClientUpdatePositionAfterServerUpdate` 重演未确认移动，`PrepMoveFor` 在条件满足且资产一致时重算根运动 | `CharacterMovementComponent.cpp` 10893–10917、10993–11046、11075–11122、11352–11405、11496–11541、8625–8707、13322–13345 |

**诊断顺序**　服务器拒绝突进后，先看预测键是否被拒绝、任务是否停播，再看服务端是否产生移动纠正、拥有哪些未确认移动。拒绝回调本身没有把角色传送回按键前位置。如果服务器从未播放该蒙太奇，普通位置纠正就可能是正确路径。旁观者脚滑则分别核对 ASC 播放位置、角色根运动基准和所用动画实例。0.1 秒是蒙太奇时间误差，0.5 秒是缓冲移动年龄，二者都不是世界坐标容差。

### 4.5 谁来收尾

`AbilityTask_PlayMontageAndWait.h` 67–68 的默认值为 `bStopWhenAbilityEnds=true`、`AnimRootMotionTranslationScale=1.f`、`bAllowInterruptAfterBlendOut=false`。表内任务行号指 `AbilityTask_PlayMontageAndWait.cpp`。广播受技能活动状态等条件限制。

| 情况 | 源码实际分支 | 对项目的要求 |
| --- | --- | --- |
| 正常混出、完成 | 19–58 混出时可广播 `OnBlendOut`，86–104 未中断的结束才广播 `OnCompleted` 并结束任务 | 若要求等动作完成，避免混出时提前结束技能 |
| 被同组蒙太奇打断 | 混出中断可广播 `OnInterrupted`。允许混出后打断时还要看 95–100 的补发条件和 13–17 的开关 | 终结逻辑幂等，避免重复结算 |
| 技能主动取消 | `GameplayAbility.cpp` 742–768 先按条件复制取消，再广播能力取消委托并结束。任务 68–84 尝试停播，满足条件时广播 `OnInterrupted` | 区分技能取消和任务外部取消，防止取消回调递归再次发起取消 |
| 播放失败或任务被外部取消 | 124–129 能力为空直接返回。一般播放失败在 178–187 广播 `OnCancelled` 后仍会到 `SetWaitingOnAvatar`。190–196 外部取消也走 `OnCancelled`，父类 `GameplayTask.cpp` 198–205 调 `EndTask` | 失败时显式收尾，不能等待永远不会到达的 `OnCompleted` |
| 技能先结束 | `GameplayAbility.cpp` 803–895 结束活动任务、移除激活标签、清理缓存、通知 ASC。`TaskOwnerEnded` 走 `OnDestroy(true)`，普通 `EndTask` 走 `OnDestroy(false)`。任务 199–260 解绑能力取消委托，按选项和当前归属决定是否停播 | `EndTask` 不能代替 `EndAbility`。由技能统一管理项目状态，清理前核对当前播放归属 |

跨端结束还要看 `ReplicateEndOrCancelAbility → RemoteEndOrCancelAbility` 的策略、键匹配和 `bCanBeEndedByOtherInstance`。服务端从 `bServerRespectsRemoteAbilityCancellation` 设置该标志，远端取消与结束的处理不同。参见 `AbilitySystemComponent_Abilities.cpp` 1908、2128–2220、1226–1251，`GameplayTask.cpp` 145–176。动画层的停止与最终结束也分开，混出事件可能立即触发或进队列，见 `AnimMontage.cpp` 1559–1601、1744–1783、2785–2790 和 `AnimInstance.cpp` 2611–2639、2725、2753–2755。

**缩放风险**　正常混出会在归属和角色条件满足时将缩放恢复到 1。`StopPlayingMontage` 可能先解除混入、混出、结束委托再停播。仅凭正常混出路径无法保证所有取消路径都恢复了缩放。建议本例先用 1.0，额外用 1.5 做取消测试。若项目管理非默认缩放，清理时要核对本次播放仍持有该设置，防止旧任务重置新动作。

## 5. 可执行的验收清单

### UE 行为验证计划（未运行）

用一个开发版专服、一个拥有端和一个旁观端。每次记录角色、Spec Handle、激活预测键、`PlayInstanceId`、动画轨道位置、移动时间戳、缩放、体力、冷却标签和终止原因。至少比较低延迟与有延迟两组。

| 场景 | 操作和观察点 |
| --- | --- |
| 成功及重按 | 突进中再次按键。核对拥有端只起播一次，权威消耗一次，冷却存在。技能结束后活动计数归位，旁观端无须执行技能 |
| 服务器拒绝 | 在隔离测试服设置 `AbilitySystem.DenyClientActivations 1`，让下一次客户端技能请求恰好是本技能。开关及分支在 `AbilitySystemComponent_Abilities.cpp` 1483–1489、2055–2065，拒绝分支排除 Shipping 和 Test。核对拒绝键、预测 GE 移除、停播、技能结束和移动是否最终收敛 |
| 提交后播放失败 | 在测试技能中令播放返回失败。检查 `OnCancelled`、技能活动状态、体力和冷却是否符合项目约定。另做提交前资源不足的对照 |
| 打断与取消 | 分别发起技能取消、同组动画抢占、正常混出后打断，并用非默认缩放重复。检查事件顺序、终止次数和下一段动画的缩放 |
| 延迟和重放 | 延迟条件下提前结束并重放同一资产。记录旧拒绝是否影响新播放。旁观端对照 `PlayInstanceId` 与 `RepRootMotion`，拥有端对照移动纠正及未确认移动重演 |
| 网格延迟就绪 | 让旁观端首次接收时动画实例暂不可用，核对 `bPendingMontageRep` 以及后续初始化是否触发重试，避免假定会每帧自动重试 |

### CodeSearch 回归计划

- 固定 2.1 的 65 行和 2.2 的两个查询，每次记录页数、匹配位置集合、上下文重复行次、完整工具响应字节和未覆盖行号。运行时须固定根和快照。跨代次中止该组数据，不能静默拼接。
- 在 [tests/search.rs](tests/search.rs) 增加首末行、空行、CRLF、无末尾换行、中文、超长行、同名多根、拼错路径与未收录文件。读取只用快照，磁盘改动不应直接改变已取得的版本。
- 在 [tests/oracle.rs](tests/oracle.rs) 比较启用跨轮填页前后的完整命中序列。构造一份长文件和多份短文件，改变 `limit`、`perFile` 和上下文，检查无遗漏、无重复、顺序相同、游标必前进。
- 在 [tests/updates.rs](tests/updates.rs) 覆盖原子保存、重命名与旧游标。在 [tests/stdio.rs](tests/stdio.rs) 覆盖新旧握手、最大请求 ID、重转义、取消与超大单行。每一帧含换行均不得超过 4096 字节。
- 用自行编写的最小 C++ 样例做仓库内自动化测试。UE 工作树只作为本地端到端复测数据，避免把引擎源码复制进 CodeSearch 测试夹具。

### 源码目录速查

下列路径均相对 `UnrealEngine-Angelscript`。复查时可直接组合成 `file` 参数。

| 目录 | 关键文件 |
| --- | --- |
| `Engine/Plugins/Runtime/GameplayAbilities/Source/GameplayAbilities/` | `GameplayAbilities.Build.cs`。下三行相对于此目录 |
| `Private/` | `AbilitySystemComponent_Abilities.cpp`、`AbilitySystemComponent.cpp`、`GameplayAbilityTypes.cpp`、`GameplayPrediction.cpp`、`GameplayEffect.cpp`、`GameplayAbilityRepAnimMontage.cpp` |
| `Private/Abilities/` | `GameplayAbility.cpp`、`Tasks/AbilityTask.cpp`、`Tasks/AbilityTask_PlayMontageAndWait.cpp` |
| `Public/` | `AbilitySystemComponent.h`、`GameplayPrediction.h`、`Abilities/GameplayAbility.h`、`Abilities/Tasks/AbilityTask.h`、`Abilities/Tasks/AbilityTask_PlayMontageAndWait.h` |
| `Engine/Source/Runtime/GameplayTasks/Private/` | `GameplayTask.cpp`、`GameplayTasksComponent.cpp` |
| `Engine/Source/Runtime/Engine/Private/` | `Character.cpp`、`Components/CharacterMovementComponent.cpp`、`Components/SkeletalMeshComponent.cpp`、`Animation/AnimInstance.cpp`、`Animation/AnimMontage.cpp` |

第一轮改进建议只交付连续读取与精确路径状态。用同一个函数检验“搜到入口，读全区间，复核条件”能否缩短到一次定位加一次读取，再用 RPC 和密集命中样例优化分页。这样可以独立衡量每项改动的收益。
