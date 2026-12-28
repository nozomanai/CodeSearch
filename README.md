# CodeSearch

Rust 编写的本地代码搜索服务。指定项目和引擎目录后，进程自动建库、监听改动。通过 MCP 的 `search_source` 查关键词，或用 [`list_indexed_files` 按路径查文件](#按路径查文件)，再用 [`read_source` 按行读取源码](#按行读取源码)或用 [`read_ranges` 批量读取多个区间](#批量读取多个区间)。**索引和源码都以未压缩形式常驻内存，查询期间无需打开源码文件。** 默认启用 [C++ 条件编译提示](#条件编译提示)，无需编译数据库、C++ 编译器、旧项目索引、Python 或数据库服务。客户端使用 stdio，无需开放端口。

[架构与测试](docs/architecture.md) · [服务实测](research/mcp-results.json) · [早期方案调研](RESEARCH.md)

## 本机实测

Windows、i7-13700、Release，Lyra 加 UE 共 123,352 个文件，启用文件监听。系统文件缓存已热。进程启动到握手 17.5 毫秒，到首次建库完成 4.36 秒。就绪时工作集约 1.78 GiB，包含约 1.18 GiB 的解码源码。该次测量使用旧版解码器，有 14 个文件使用了替换字符。

| 常驻后逐个发起的 MCP 请求 | 总耗时 | 中位数 | P95 | 最慢 |
| --- | ---: | ---: | ---: | ---: |
| 直连，300 次连续换词 | 157.05 ms | 0.21 ms | 1.81 ms | 10.12 ms |
| 直连，其中 99 次零命中 | 55.43 ms | 0.23 ms | 3.84 ms | 5.87 ms |
| 共享，300 次连续换词 | 157.76 ms | 0.21 ms | 2.17 ms | 8.93 ms |
| 共享，其中 99 次零命中 | 56.60 ms | 0.23 ms | 2.77 ms | 8.93 ms |

从写入 stdio 到收到整条响应计时，不含模型推理。查询 `AActor::BeginPlay(` 的 9 次中位数为 0.99 毫秒。大范围短词、大小写不符的常见词、复杂路径筛选和深翻页可能更慢。样本最慢值不代表所有查询的上限。[测量方法和复现步骤](research/README.md)

## 在 Windows 上使用

窗口标题栏和系统托盘图标的悬停提示都会显示当前面板的版本号。运行 `bin\codesearch.exe --version` 可查看命令行版本。两者共用根目录 [Cargo.toml](Cargo.toml) 中 `[workspace.package]` 下的 `version`。

### 在面板中编辑文件后缀

打开 `bin\CodeSearchPanel.exe`，在「索引管理」的目录列表上方查看当前文件后缀和数量。点击「编辑」可增删后缀，使用逗号、空格或换行分隔。允许带前导点，忽略 ASCII 大小写并自动去重。例如 `.CPP, h, ini` 会只收录这三种后缀。至少保留一种后缀。

点击「保存并应用」（`Ctrl+Enter`）后，全部项目和引擎目录共用新列表，运行中的索引自动重建，已停止的索引保持停止。点击「恢复默认」再保存即可恢复[默认列表](#收录范围)。点击「取消」或按 Esc 放弃本次修改。

自定义列表随目录配置保存在 `%LOCALAPPDATA%\CodeSearch\panel.json`。未自定义的面板（包括旧版配置）自动采用新版默认值。单独启动的命令行服务通过 `--extensions` 设置自己的收录范围。

### 在面板中编辑忽略规则

打开「索引管理」，点击「忽略规则」旁的「编辑」。两栏显示正在使用的完整列表，可以直接删除默认项。例如要搜索第三方源码，只需在「忽略目录名」中删除 `ThirdParty`，保留其他规则。

| 输入栏 | 填写方式 | 示例 |
| --- | --- | --- |
| 忽略目录名 | 用逗号或换行分隔。按完整目录名匹配根目录下的任意层级，匹配后跳过整棵子目录 | `Content, ThirdParty, Local Cache` |
| 忽略路径 | 每行一条相对路径或 glob。以每个项目或引擎根目录为起点，两种斜杠均可，`*` 可跨目录 | `Source/Legacy` 跳过指定目录，`**/Tests` 跳过任意层级的 Tests 目录，`*.generated.h` 跳过生成的头文件 |

点击「保存并应用」（`Ctrl+Enter`）后，所有项目和引擎共用这些规则。运行中的索引会自动重建，已停止的索引保持停止。首次遍历、定期核对和文件监听使用同一套过滤规则。点击「取消」或按 Esc 放弃修改。

自定义规则保存在 `%LOCALAPPDATA%\CodeSearch\panel.json` 的 `ignore_rules` 中。清空两栏并保存会保留空列表。旧配置和点击「恢复默认」后保存的配置会跟随[默认规则](#收录范围)更新。单独启动的命令行服务使用自己的参数。

### 桌面面板手动测试 MCP

打开 `bin\CodeSearchPanel.exe`，在「索引管理」中添加或拖入源码目录。进入「搜索测试」（`Ctrl+4`），输入关键词后按 Enter。测试通过面板的本机 MCP 管道发起，复用当前索引，每次调用临时占用一个连接。无需另起服务或配置 AI 客户端。

- 例如搜索 `Tick`，勾选「整词匹配」，在「通配路径」填 `Source/**/*.cpp`，上下文填 `1`。点击「通配路径」可切换为「指定文件」，填写相对根目录的文件路径。留空表示不限制路径。
- 勾选「多词 OR」后用 `|` 分隔关键词，例如 `Tick | BeginPlay`。面板会去掉每项两端的空白，命中行旁的 `[1, 2]` 表示两项都匹配。关闭此选项时，竖线和首尾空格按原文搜索。
- 勾选「合并上下文」可将同一页、同一文件内相邻或重叠的片段合为连续代码块。命令行对应 `search Tick -C 2 --format blocks`。
- 「结果」按文件首次出现的顺序分组，文件名前显示本页命中行数。蓝色 `› 行号:列号` 标记命中行，列号从 1 开始，按原行的 UTF-8 字节计。黄色高亮标出代码片段中匹配的关键词，灰色行显示上下文。
- C++ 命中旁的绿色「待核对条件行 [64, 70]」对应响应里的 `guardLines`。它列出同一文件中建议回读的条件指令行号，与多词搜索的词编号分开显示。
- 右下角箭头可翻页，游标自动填写，也可手动粘贴。修改搜索条件会清空旧游标。索引更新后若游标失效，清空游标从头查。
- 「请求 JSON」和「响应 JSON」默认展示完整 JSON-RPC 消息，按值类型高亮，并显示格式化后的行数和大小。勾选「仅看内层 JSON」可查看 `result.content[0].text` 里的搜索数据或错误详情，取消勾选可回到完整响应。点击「复制」可复制当前视图的纯文本。参数错误、未就绪和超时会单独提示。
- 右上角「MCP 协议测试」可以单独调用 `initialize`、`server/discover`、`ping`、`tools/list`、`resources/list`、`resources/templates/list` 和 `prompts/list`。没有索引时也能测试这些请求。可用 `tools/list` 核对搜索参数和根目录名称。

关闭窗口通常会将服务留在系统托盘。更新程序时，请先通过服务菜单或托盘菜单「退出 CodeSearch」，再打开新版本。

### Codex 连接桌面面板

在面板的「MCP 连接」页选择「Codex TOML」，点击「复制配置」，将条目合入 Codex 配置。已配置 `connect desktop` 的客户端可以沿用原参数。以下路径是示例，请使用实际安装位置。

~~~toml
[mcp_servers.codesearch]
command = "D:/PROJECT/Rust/CodeSearch/bin/CodeSearchPanel.exe"
args = ["connect", "desktop"]
~~~

**Codex 和面板可以按任意顺序启动。** 面板未运行时，桥接进程仍能完成 MCP 握手并列出工具，不会自动打开面板或另建索引。此时调用工具会返回 `unavailable`。打开面板后，在原会话中再次调用工具即可。遇到 `indexing` 时，按返回的 `retryAfterMs` 等待后再试。

从托盘退出面板后，桥接进程仍会保留。重新打开面板，下次列出工具或调用工具时会自动重连。中断的查询需要重新发起。若旧版桥接已经退出或仍在运行，更新后需要让客户端重新启动一次该 MCP 进程，才能使用新行为。

### 直接连接命令行服务

当前工作区的可执行文件是 `bin\codesearch.exe`。示例使用本机的 Lyra 和 UE 源码目录，换项目时只需改根目录。单个客户端可直接使用下面的配置。

~~~json
{
  "mcpServers": {
    "codesearch": {
      "command": "D:/PROJECT/CodeSearch/bin/codesearch.exe",
      "args": [
        "--project-root", "D:/PROJECT/UE/LyraStarterGame",
        "--engine-root", "D:/PROJECT/ue_index",
        "--transport", "stdio"
      ]
    }
  }
}
~~~

| 需求 | JSON 客户端 | Codex TOML |
| --- | --- | --- |
| 客户端自行启动服务，退出时释放内存 | [mcp.json](examples/mcp.json) | [codex.toml](examples/codex.toml) |
| 多个会话共用一份常驻索引 | [mcp-shared.json](examples/mcp-shared.json) | [codex-shared.toml](examples/codex-shared.toml) |

把所选示例的 `codesearch` 条目合入客户端已有配置，保留其他服务。两种方式选一种。**直接连接时不必先运行 `index`**，每个由客户端启动的服务进程都会自己建一份索引。建库时可握手，过早搜索会返回 `indexing` 和重试时间。

### 多个 AI 会话共享索引

如果使用命令行管理共享索引，在 Windows PowerShell 中从项目根目录运行以下命令，保持窗口开启。

~~~powershell
.\bin\codesearch.exe host ue --project-root D:\PROJECT\UE\LyraStarterGame --engine-root D:\PROJECT\ue_index
~~~

客户端使用共享配置，可执行文件相同，参数改为 `["connect", "ue"]`。`host` 可以晚于客户端启动，看到 `ready in` 后即可检索。每个客户端仍走 stdio，桥接进程通过本机 Windows 命名管道接入同一份索引。客户端关闭后索引保留，按 Ctrl+C 结束 `host` 才会释放。换项目需调整 `host` 的参数并重启。最多同时连接 8 个客户端。

本机[共享模式实测](research/mcp-shared-results.json)中，主进程建库 4.56 秒，就绪时工作集约 1.78 GiB。此时启动一个新桥接进程到完成 MCP 握手约 15.5 毫秒，该进程工作集约 11.2 MiB。工作集包含可共享内存，不能直接作为新增的物理内存占用。

共享模式拒绝远程管道连接，访问控制使用 [Windows 默认管道权限](https://learn.microsoft.com/en-us/windows/win32/ipc/named-pipe-security-and-access-rights)，没有额外的应用层认证。仅在可信本机上共享。需要隔离时选直接 stdio 模式。无论哪种模式，客户端都能分页读取已收录文件的全部内容，请只配置允许其访问的目录。

### 从源码构建或检查

**在 Windows 上双击项目根目录的 [build.cmd](build.cmd) 即可构建。** 需要 Rust 1.91+、Cargo 和对应的链接工具。脚本会编译 Release 版并更新 `bin\CodeSearchPanel.exe` 和 `bin\codesearch.exe`。看到 `Build complete` 后即可打开面板。窗口会等待按键，方便查看结果或错误。

如果旧程序正在运行，脚本会尝试将占用中的文件另存为带时间戳的 `.bak`，保留正在运行的进程。请在方便时退出托盘中的面板或停止旧服务，再重新启动以加载新版本。

~~~powershell
# 命令行调用时可用 -NoPause 跳过按键等待。依赖已缓存时可加 -Offline。
.\build.cmd -NoPause
.\build.cmd -Offline -NoPause

# 也可以直接运行底层 PowerShell 脚本
.\scripts\build.ps1

# 只打印当前目录的建库统计
.\bin\codesearch.exe index --project-root .

# 一次性查询并打印第一页，便于检查范围和匹配规则
.\bin\codesearch.exe search 'AActor::BeginPlay' --engine-root D:\PROJECT\ue_index -C 1

# 用 --or 添加可选关键词，-w 对全部关键词启用整词匹配
.\bin\codesearch.exe search Tick --or BeginPlay --or EndPlay -w
~~~

`cargo build --locked --release` 也可独立构建，产物位于 `target/release`。`index` 和 `search` 都会在退出时释放内存，`search` 不发放跨进程游标。**连续检索请复用 MCP 会话**，避免每条搜索都重新建库。

## 选择根别名

调用 `tools/list`，在任一工具的 `inputSchema.properties.root.enum` 中查看当前索引的别名。将选中的别名填入 `root`，例如 `Game-2`。别名通常取目录末级名称，按项目在前、引擎在后的配置顺序排列，同名时依次追加 `-2`、`-3`。只有 `search_source` 可以省略 `root` 搜索全部根。

如果客户端缓存了离线时的工具列表，或切换索引后仍使用旧别名，五个工具都能在遇到未知根时提示当前别名。例如误把完整目录路径传给 `index_info` 时，`result.content[0].text` 中的错误详情如下。

~~~json
{
  "error": "invalid_arguments",
  "message": "Unknown root. Retry with a configured root alias.",
  "availableRoots": ["Game", "Game-2", "引擎"],
  "rootsTruncated": false
}
~~~

从 `availableRoots` 选择别名即可重试，无需先搜到文件。错误只列别名，不回显绝对路径。整帧上限为 4 KiB，即使请求了更大的结果页也只返回放得下的完整别名。`rootsTruncated: true` 时，重新调用 `tools/list` 获取完整列表。共享服务离线或面板没有活动索引时，`root` 省略枚举，工具调用返回 `unavailable`，上线后可在原会话重试。

## 搜索接口

调用 `search_source` 时，可以从限定名开始，或者在特定目录按整词查找。以下分别是两次工具调用的 `arguments`。

~~~json
{"query":"AActor::BeginPlay","root":"ue_index","contextLines":1}
~~~

~~~json
{"query":"Tick","wholeWord":true,"root":"LyraStarterGame","filePattern":"Source/**/*.cpp","limit":5}
~~~

| 参数 | 含义 |
| --- | --- |
| `query` | 与 `queries` 必选其一。单行字面量，保留首尾空格，不接受纯空白或 NUL，最多 256 个 UTF-8 字节 |
| `queries` | 1–8 个字面量的数组，每项限制同 `query`。匹配任意一项即可，共用大小写、整词、路径及分页参数 |
| `caseSensitive` | 默认 `true`。设为 `false` 折叠 ASCII 大小写 |
| `wholeWord` | 默认 `false`。设为 `true` 要求匹配两侧都不是 `[a-zA-Z0-9_]`，可排除 `TickComponent` 中的 `Tick` |
| `root` | 默认搜索全部根。限定范围时使用[根别名](#选择根别名) |
| `file` / `filePattern` | 二选一。根目录下的精确相对路径或 glob，路径兼容两种斜杠，忽略 ASCII 大小写，`*` 可跨目录 |
| `startLine` / `endLine` | 可选的[文件内行区间](#在文件内限定行区间)。两端须同时提供，并指定 `root` 和 `file`。从 1 起算，包含首尾 |
| `expectedGeneration` | 可选的正整数，适用于所有搜索。与当前快照的 `generation` 不符时返回 `stale_generation` |
| `limit` | 每页最多 1–50 条命中，默认 10 条。达到字节预算时会提前分页 |
| `maxResponseBytes` | 每页完整响应的字节上限，含 JSON-RPC 外层、转义和末尾换行。只接受整数 `4096`（默认）、`8192` 或 `16384`，其他值返回 `invalid_arguments` |
| `perFile` | 每个文件每轮 1–50 行，默认 2 行，指定 `file` 时默认等于 `limit` |
| `contextLines` | 前后各带 0–3 行，默认 0。长行围绕命中裁剪，预算不足时可省略邻行 |
| `format` | 默认 `"matches"`，按命中返回邻行。设为 `"blocks"` 合并同页同文件内相邻或重叠的片段 |
| `cursor` | 翻页时填入上次的 `nextCursor`，其余参数保持一致 |

需要取完大量命中时，可同时提高条数和字节上限，例如 `{"query":"CustomDepth","limit":50,"maxResponseBytes":8192}`。命中密集且需要上下文时，可配合 `"format":"blocks"` 使用 16 KiB。单独提高字节上限仍默认每页最多 10 条。省略 `maxResponseBytes` 与显式传入 `4096` 等效。用原游标切换预算会返回 `invalid_cursor`，请去掉游标重新搜索。

命中按项目、项目插件、引擎、第三方的优先级排列，同一层按根目录配置顺序和相对路径排序。每个匹配行只返回第一个合格位置。每轮从各文件取至多 `perFile` 条，一页可容纳多轮。比如两个文件 A、B 各有 3 条命中，`perFile=2` 时先取 A1、A2、B1、B2，再取 A3、B3。条数、字节或时间预算都可能使本页提前结束。默认格式按顺序分组，同一文件可能在 `files` 中出现多次。

工具返回一个文本块，内容为 JSON。以下为只收录一个 UTF-8 文件时的示例。

~~~json
{
  "generation": 1,
  "returnedMatches": 1,
  "hasMore": false,
  "files": [{
    "root": "Game",
    "path": "Source/MyActor.cpp",
    "matches": [{"line": 42, "column": 6, "text": "void AMyActor::BeginPlay()"}]
  }]
}
~~~

- `line`、`column` 均从 1 开始，列号按解码后原行的 UTF-8 字节计算。换行支持 LF、CRLF。返回的代码保留原大小写，可能命中注释、字符串、同名方法或宏。v1 不提供正则、符号解析或定义与引用分类。
- `returnedMatches` 只统计本页。`hasMore: true` 时可用游标续查，通常优先缩小到具体路径。`invalid_cursor` 表示参数、索引版本或服务实例变化，去掉游标从头查。
- `updating: true` 表示已知存在待发布的改动或查询时快照已更换。保存后有短暂延迟，刚写入、通知还未送达时也可能查到旧版。`generation` 标识本次读取的快照。
- `coverage` 非零时列出全索引的 `unreadable`、`tooLarge`、`binary` 和 `lossy`。前三类未完整收录，最后一类使用了替换字符。零命中只针对当前已索引内容。
- `isError: true` 表示本次查询未成功。`indexing` 可按 `retryAfterMs` 重试。`timeout` 可通过限定根目录、文件或使用更具体的词重试。两者都不能当作搜空。

### 条件编译提示

C++ 搜索扩展会在 `files[].matches[]` 和 `files[].blocks[].hits[]` 的每条命中上按需返回 `guardLines`。例如同一代码块中的两个 `Tick` 分别位于 `#if` 和 `#else`，第二条命中需要同时核对前面的条件和分支切换点。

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

行号从 1 开始，按同一快照的源码顺序排列。提示覆盖命中行之前尚未闭合的各层 `#if`、`#ifdef`、`#ifndef` 和已经过的 `#elif`、`#elifdef`、`#elifndef`、`#else`。命中指令本身时只看该物理行之前的状态。注释、字符串和日志仍可匹配。

1. 按 `root` 和 `path` 汇总提示行，去重后将 `generation` 传给 `expectedGeneration`，用 [`read_ranges`](#批量读取多个区间) 一并读条件、命中正文和相关声明。条件有续行时读到表达式结束。收到 `stale_generation` 后重新搜索。
2. 核对先前分支、取反和目标构建的宏值。例见 [UE 实测](plan/CodeSearch-GuardLines-Results.md)，`RequestLevel` 的定义和同名日志都指向 L88 的 `#if WITH_EDITOR`。当该值为 0 时，应继续核对基类实现。

**缺少 `guardLines` 不能证明无条件编译。** 扩展只提醒当前文件中包围这条命中的指令，不展开宏，不决定分支是否生效。比如 `LAYOUT_FIELD_EDITORONLY` 的调用处可能没有提示，搜索其 `#define` 才能看到决定字段是否存在的 `WITH_EDITORONLY_DATA`。还要检查函数内部条件、包含文件和模块构建规则。读取工具本身不加提示。没有候选、扩展未启用或单条提示超出预算时省略字段，条件链不会截断。

`cpp-guards` 是默认开启的 Cargo 功能，按后缀选择 `cc cpp cppm cxx h hh hpp hxx inc inl ipp ixx tpp`，忽略 ASCII 大小写。`.h` 和 `.inc` 按可能的 C++ 头文件处理。其他后缀沿用普通搜索。`--extensions` 只设置收录范围。用 `cargo build --release --locked --workspace --bins --no-default-features` 可在 `target/release` 构建关闭扩展的命令行服务和面板。共享模式由持有索引的服务决定是否生成提示。

### 多词搜索和 UE 源码定位

查 C++ 定义时，先搜 `类名::函数名`，配合 `contextLines: 1` 确认参数列表。比如 `UCharacterMovementComponent::MoveAutonomous` 后的左括号可能独占下一行，带上 `(` 会漏掉这类定义。

查 UE RPC 时，下划线属于标识符，整词搜索原名不会匹配 `_Implementation`。可把原名和实现名放进同一组 `queries`。如果声明带有 `WithValidation`，再加上 `_Validate`。

~~~json
{
  "queries": [
    "ServerTryActivateAbility",
    "ServerTryActivateAbility_Implementation",
    "ServerTryActivateAbility_Validate"
  ],
  "wholeWord": true,
  "filePattern": "Engine/Plugins/Runtime/GameplayAbilities/Source/GameplayAbilities/**",
  "limit": 50
}
~~~

同一行只计一次。`matches[]` 和 `blocks[].hits[]` 中的 `queryIds` 按输入顺序列出这行命中的全部编号，从 1 开始。例如 `[2]` 表示只命中实现名，`[1, 3]` 表示原名和校验名都出现了。重复的输入项保留各自编号。`column` 指向该行最靠左的合格匹配。长行预览可能没有显示其余匹配，可用 `read_source` 查看完整行。

每页共享同一个索引快照、条数、字节和时间预算。`hasMore` 为真时，保持关键词顺序和其他参数不变，带上 `cursor` 继续。使用单个 `query` 时省略 `queryIds`。搜索服务按输入的字面量匹配，不自动添加后缀或跨行匹配。

### 精确路径的收录状态

指定 `file` 时，`search_source` 每页都会返回 `scopeStatus`。命令行的 `search --file` 和桌面面板的「指定文件」使用相同规则。状态只取决于当前快照和所选根目录，和关键词是否命中无关。

| `scopeStatus` | 含义 | 首次搜索返回零条匹配时 |
| --- | --- | --- |
| `indexed` | 该路径对应一个已收录文件 | 搜索范围内没有符合本次大小写、整词等条件的匹配行 |
| `not_in_index` | 当前快照中没有对应文件 | 核对根目录、相对路径和[收录规则](#收录范围)。无法据此判断磁盘文件是否存在 |
| `ambiguous` | 多个已收录文件符合该路径，未限定行区间时按原顺序搜索全部文件 | 这些文件中都没有匹配行。跨根同名时可指定 `root` 缩小范围 |

只指定 `root`、使用 `filePattern` 或不限制范围时省略此字段。即使 `filePattern` 中没有通配符，也按 glob 处理。

### 在文件内限定行区间

已知函数位于第 42–62 行时，可沿用上次搜索返回的 `root`、`path` 和 `generation`，只在这段源码中查找新词。

~~~json
{"root":"Game","file":"Source/MyActor.cpp","startLine":42,"endLine":62,"expectedGeneration":1,"query":"Tick","contextLines":2}
~~~

- 行区间要求 `1 ≤ startLine ≤ endLine`，不能与 `filePattern` 合用。文件为空或起点超过末行时返回 `invalid_arguments`，终点越界则搜到末行。
- 未收录时仍返回 `scopeStatus: "not_in_index"`。同一根内忽略 ASCII 大小写后匹配多个文件时，区间搜索返回 `ambiguous` 错误。
- 命中和上下文都限于区间内，行号沿用原文件行号。[条件编译提示](#条件编译提示)中的 `guardLines` 仍可指向起点之前的指令。
- 同一快照下，续页时改变区间、增删 `expectedGeneration` 都会使原游标失效（`invalid_cursor`）。换词时去掉游标。收到 `stale_generation` 时重新定位函数边界。重启服务或切换索引后代次编号可能重复，也应重新定位。

### 合并上下文

相近命中较多时，可传入 `{"query":"Tick","contextLines":1,"format":"blocks"}`。以下示例中，两处命中共享第 3 行上下文。

~~~json
{
  "generation": 1,
  "returnedMatches": 2,
  "hasMore": false,
  "files": [{
    "root": "Game",
    "path": "Source/Test.cpp",
    "blocks": [{
      "startLine": 1,
      "endLine": 5,
      "text": "void Run() {\n  Tick();\n  Update();\n  Tick();\n}",
      "hits": [
        {"line": 2, "column": 3, "order": 1},
        {"line": 4, "column": 3, "order": 2}
      ]
    }]
  }]
}
~~~

每个文件只出现一次，以 `blocks` 代替 `matches`。`startLine` 和 `endLine` 包含首尾行，`text` 用 LF 分隔各行，末行为空时保留该空行。按页内从 1 开始的 `order` 排序可恢复跨文件命中顺序。`returnedMatches` 统计匹配行数。跨页可能重复边缘上下文，命中只计一次。翻页时保持 `format` 不变。长行仍可能裁剪，完整内容可用 `read_source` 读取。

## 按路径查文件

只知道文件名，或想确认某个 glob 是否覆盖了已收录的文件时，用 `list_indexed_files`。它只匹配当前快照中的路径，无需关键词，不扫描源码正文或磁盘。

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

~~~json
{
  "generation": 1,
  "root": "UnrealEngine-Angelscript",
  "paths": ["Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionSubsystem.cpp"],
  "hasMore": false
}
~~~

- `root` 必填，使用 `tools/list` 中的一个根别名。省略 `filePattern` 时按搜索顺序列出该根的全部已收录路径。glob 与 `search_source` 相同，兼容两种斜杠，忽略 ASCII 大小写，`*` 可跨目录。只知道文件名时可用 `**/WorldPartitionSubsystem.cpp`。
- `limit` 为每页最多 1–50 条路径，默认 10。只想判断范围内是否有文件可设为 1。没有匹配文件时返回 `paths: []` 和 `hasMore: false`。`indexing` 和 `timeout` 表示查询未完成。
- 每页完整响应上限为 4 KiB，路径不会截断。`hasMore` 为真时保持其他参数不变，传入 `cursor=nextCursor`。参数、索引代次或服务实例变化后，旧游标会返回 `invalid_cursor`。
- 将 `paths` 中的原始相对路径填入 `read_source` 的 `file`，沿用返回的 `root`，并将 `generation` 填入 `expectedGeneration`。`updating: true` 表示快照可能已落后于最近的文件改动。

## 按行读取源码

将搜索结果中的 `root`、`path` 和 `generation` 分别填入 `read_source` 的 `root`、`file` 和 `expectedGeneration`。例如读取命中行及后续 20 行。

~~~json
{"root":"Game","file":"Source/MyActor.cpp","startLine":42,"endLine":62,"expectedGeneration":1,"maxResponseBytes":8192}
~~~

- `root`、`file`、`startLine`、`endLine` 必填。行号从 1 开始，包含首尾两行。起点越界或文件为空时返回 `invalid_arguments`，终点超出文件时读到末尾。
- 优先匹配搜索返回的原始路径，两种斜杠均可。没有完全匹配时忽略 ASCII 大小写重试，多个候选返回 `ambiguous`。`not_in_index` 表示当前快照没有该文档。读取不会访问磁盘或改变收录范围。
- 可选的 `expectedGeneration` 保护同一服务实例内的连续操作。代次已变返回 `stale_generation`，应重新搜索。重启服务或切换索引后也应重新搜索，代次编号可能重复。
- 返回的 `startLine` 和 `endLine` 为本页实际范围。`text` 保留原有换行并将 CRLF 转为 LF。`eof` 表示到达文件末尾，`hasMore` 表示请求区间尚未读完。续读时原参数不变，另加 `cursor` 为上页的 `nextCursor`，将各页 `text` 直接拼接。
- 可选的 `maxResponseBytes` 限制每页完整响应的字节数，包含 JSON-RPC 外层、转义和末尾换行。只接受整数 `4096`（默认）、`8192` 或 `16384`，其他值返回 `invalid_arguments`。续页时更改预算会返回 `invalid_cursor`。
- 优先按完整行分页，超长单行按 UTF-8 字符边界拆分。该行的各片段均标 `partialLine: true`，`startByte` 与 `endByte` 是行内从 0 开始、左闭右开的 UTF-8 字节区间，不计换行。

## 批量读取多个区间

已知多处行号时，调用 `read_ranges` 可在同一个根、同一份索引快照中读取 1–8 段源码。例如一次核对头文件里的声明和源文件里的实现。

~~~json
{
  "name": "read_ranges",
  "arguments": {
    "root": "Game",
    "expectedGeneration": 1,
    "maxResponseBytes": 8192,
    "ranges": [
      {"file": "Source/MyActor.h", "startLine": 18, "endLine": 23},
      {"file": "Source/MyActor.cpp", "startLine": 42, "endLine": 62}
    ]
  }
}
~~~

- `root` 和 `ranges` 必填。每段的 `file`、`startLine`、`endLine` 与 `read_source` 一致，行号从 1 开始，包含首尾行。建议将搜索返回的 `generation` 填入可选的 `expectedGeneration`。
- 响应包含 `root`、`generation`、`parts` 和 `hasMore`，按需附带 `coverage`、`updating` 和 `nextCursor`。`parts` 按输入顺序返回，`rangeId` 是从 1 开始的输入序号。重复区间各有自己的编号。成功的片段包含实际 `path`、`startLine`、`endLine` 和 `text`。
- 在 `ranges` 同级传入可选的 `maxResponseBytes`，同一页的所有区间共用预算。可选值与 `read_source` 一致，默认 4096 字节。
- `rangeComplete` 表示这一段已结束。整批是否需要翻页看 `hasMore`。续页时保留预算、区间顺序和其余参数，传入 `cursor=nextCursor`。按 `rangeId` 直接拼接各页的 `text`。超长行的 `partialLine`、`startByte` 和 `endByte` 与单段读取一致，整行省略这些字段。
- 路径未收录时，该段返回 `{"rangeId":2,"error":"not_in_index","rangeComplete":true}`，后续段继续读取。路径有歧义时返回 `ambiguous`，起点超过文件末尾或文件为空时返回 `out_of_range`。终点越界会截到文件末尾。
- 参数格式错误、指定代次过期或续页时更改区间会使整批失败，分别返回 `invalid_arguments`、`stale_generation` 或 `invalid_cursor`。

## 查看索引信息

搜不到某个文件时，先用 `index_info` 查看当前服务的收录规则。`root` 必填，使用 `tools/list` 列出的根别名。调用只读取内存中的配置和状态，不触发扫描或重建。

~~~json
{"name":"index_info","arguments":{"root":"UnrealEngine-Angelscript"}}
~~~

| 返回字段 | 如何解读 |
| --- | --- |
| `root`、`status` | 返回配置中的根别名。初次建库依次为 `scanning`、`reading`、`building`，发布快照后为 `ready`，索引服务失败时为 `failed` |
| `generation`、`updating` | 代次与同一快照的搜索结果一致。`updating: true` 表示仍有变更待处理，可继续查询已发布的快照 |
| `serverVersion`、`buildCommit` | CodeSearch 程序版本和构建提交号。编译时可用环境变量 `CODESEARCH_BUILD_COMMIT` 注入 7–64 位十六进制提交号。未设置或格式无效时返回 `null` |
| `extensions`、`excludedDirs`、`excludePatterns`、`maxFileMiB` | 实际生效的扩展名（去点、去重、按字典序排列）、忽略目录名、以 `/` 分隔的相对排除规则和单文件大小上限 |
| `rulesTruncated` | 响应限制为 4 KiB。超出预算或含绝对路径等无法公开的规则时，只返回可展示的完整条目并标记 `true`。此时不能据列表缺项判断收录范围 |
| `coverage`、`coverageScope` | `global` 表示所有根合计的 `unreadable`、`tooLarge`、`binary` 和 `lossy`，包括零值。没有可读快照时，`generation` 和 `coverage` 均为 `null` |

默认收录 `ini`、`uproject` 和 `uplugin`。例如，要核实 `Engine/Config/BaseEngine.ini` 是否已收录，可在 `search_source` 中指定相同的 `root` 和精确的 `file`，查看 [`scopeStatus`](#精确路径的收录状态)。未知根或额外参数返回 `invalid_arguments`，仅未知根附带[可用别名](#选择根别名)。

## 收录范围

`--project-root` 和 `--engine-root` 都可重复指定，根目录不可重叠。均未传入时取进程工作目录。默认递归搜索以下扩展名。

~~~text
as c cc cpp cppm cs cxx glsl h hh hlsl hlsli hpp hxx inc ini inl ipp ixx m mm rs tpp uplugin uproject usf ush
~~~

- `--extensions cpp,h,inl,ini` **替换**默认后缀列表。`--max-file-mib` 默认 32，接受 1–1024。
- 默认忽略 `Content`、`ThirdParty`、`Binaries`、`Intermediate`、`DerivedDataCache`、`Saved`、`node_modules`、`target`、`build`、`out`、`dist`、`__pycache__` 目录，以及匹配 `*.generated.h` 或 `**/generated.h` 的路径。后两条分别覆盖 `Actor.generated.h` 和单独名为 `generated.h` 的文件。忽略规则不区分 ASCII 大小写。
- 命令行使用 `--exclude-dir Cache` 追加目录名，使用 `--exclude "Source/Legacy"` 或 `--exclude "**/Tests"` 追加路径规则，两种参数均可重复。`--no-default-excludes` 清空默认的目录名和路径规则，再应用本次提供的参数。使用 `connect` 时在面板或 `host` 上设置规则。
- 始终跳过点号开头的文件和目录、树内符号链接、Windows 重解析点。没有额外应用 `.gitignore`。
- 优先读取 UTF-8，带 BOM 时按标记读取 UTF-8 或 UTF-16 LE/BE。无 BOM 且 UTF-8 校验失败时，索引器根据孤立的西文字符或连续汉字尝试 Windows-1252 或 GBK。自动识别有局限，无法判定时仍按 UTF-8 读入，用替换字符标记无效字节并计入 `lossy`。含 NUL 的内容作为二进制跳过。解码只影响内存索引，不改写源文件。
- `--jobs 4` 可调整建库线程数，默认最多 8。`--no-watch` 关闭监听，适合只读快照。服务日志只写 stderr，stdout 留给 MCP。
