# 用 UE 双人分屏隔墙描边评估 CodeSearch MCP

2026-12-27 · UE 5.9.0 工作树 · 第三轮源码阅读实测 · [GAS](UE-GAS-CodeSearch-MCP.md) · [World Partition](UE-WorldPartition-CodeSearch-MCP.md) · [C++ 条件提示](CodeSearch-GuardLines-Results.md)

**先让调用方选对索引、按需扩大搜索页，再支持精确文件内的行区间。** 这次要反复区分桌面、调试和移动渲染路径。查文件前部的函数时，看到终点就停止翻页已经很有效。查文件后部的函数时，服务端跳过前面的命中更有价值。另一个独立问题是着色器在什么条件下才会编译，见[第 6 节的着色器原型](#guards)。

| 优先级 | 建议改动 | 判断依据 | 预计工时 |
| --- | --- | --- | ---: |
| P0 | [未知根返回可用别名](#roots) | 客户端只显示 `root: string`，误传工作目录后需要靠搜索命中猜根名。错误中给出别名即可重试 | 2～3 小时 |
| P0 | [搜索复用 4 / 8 / 16 KiB 预算](#search) | 6 组全文查询、`limit=50` 时，8 KiB 让 704 条命中从 38 页降到 19 页。默认 10 条时单独加预算没有收益 | 5～8 小时 |
| P1 | [报告构建来源和实际启用的条件提示](#build-info) | 服务返回 `buildCommit=null`。后缀被收录，也可能没有对应的条件扫描器 | 2～4 小时 |
| P1 | [限定 `root + file` 行区间，校验代次](#range) | 8 KiB 下，与已知终点就停止翻页相比，服务端限定区间预计让原 6 组从 13 页降到 12 页，文件后部的移动端 3 组从 11 页降到 4 页 | 8～14 小时 |
| P2 | [标明多词预览中的隐藏词](#navigation) | 两轮阅读都遇过编号正确、第二个词却在预览外的长行 | 3～5 小时 |
| P2 | [UE 虚拟路径未收录时提示如何查候选](#virtual-paths) | 7 条虚拟路径直接查均未收录，按文件名查均有唯一候选，现阶段无需自动解析映射 | 1～2 小时 |

**前四项约 17～29 小时，六项合计 21～36 小时，约 3～5 人日。** 包含实现、回归和文档。第 6 节的 `.ush`、`.usf` 条件提示保留为独立 P1，16 个业务位置中有 13 个带外围条件，原型全部找齐。新增着色器支持、桌面搜索表单改版和自动候选检索均未计入六项工时。详见[实施顺序与验收](#rollout)。

**对 UE 功能最重要的结论**　目标集合由世界管理，玩家开关跟随每个视图，描边从渲染器提供的模板 SRV 取值。第二个玩家的颜色输入可能从 `(0,0)` 起算，最终输出却有偏移。即使这一帧没有目标，回退也必须按正确的输出矩形交付画面。

[任务与证据](#scope) · [源码架构](#flow) · [描边与回退算法](#pixels) · [UE 验收](#ue-tests) · [现版检索方法](#today) · [分页实验](#search) · [着色器条件](#guards) · [根与版本](#discovery) · [预览与路径](#navigation) · [复测脚本](#replay) · [实施顺序](#rollout)

<a id="scope"></a>
## 1. 模拟任务与证据范围

假设要在游戏插件里做一台扫描器。两名本地玩家用同一台机器分屏，分别开关扫描器。所有可扫描物组成同一组。可见轮廓用青色，被不透明墙遮挡的轮廓用琥珀色。线宽按后处理输出像素计。不能污染另一半屏幕、SceneCapture 或另一个 PIE 世界。目标销毁、局部玩家退出和切图后能恢复原状态。

本轮选择 Windows、D3D12、PCD3D_SM6、桌面 Deferred、普通透视相机、SDR、TSR 和可变主渲染分辨率。验收涵盖普通不透明静态网格与开启 Nanite 的静态网格。限定为正常游戏视口、无镜头畸变、无额外二次缩放、无自定义替换色调映射。透明遮挡、每人任意不同目标集合、多层目标同时透视、HDR、VR 和移动端另行设计。选择这些边界是为了检验一套共享深度与模板能做到什么。

| 证据 | 本次记录 |
| --- | --- |
| 引擎 | `D:\PROGRAM\SOFT\UE\UnrealEngine-Angelscript`，Git HEAD `f62dffb7861d`，[版本宏 L59–61](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Launch/Resources/Version.h#L59)。下文引擎链接按本机两棵目录的相对位置生成 |
| 连接中的 CodeSearch | `index_info` 返回 `UnrealEngine-Angelscript`、`ready`、`generation=1`、`updating=false`、`serverVersion=0.1.0`、`buildCommit=null`。四项全局异常计数为 0。`ThirdParty`、`Intermediate`、`*.generated.h` 等仍受排除规则限制 |
| 引擎阅读 | 全程用 CodeSearch MCP 的 `index_info`、`list_indexed_files`、`search_source`、`read_source` 和 `read_ranges`。主线记录的 28 组定点回读共 195 个区间、35 页，覆盖 76 个文件，按路径和行号去重后返回 6,344 行。未把检索预览、整文件实验取样和复查计入该数 |
| 实验基线 | 本地 CodeSearch HEAD `adcd484dcf96`，从干净工作树复制到临时目录，用 Rust 1.92.0、Release、locked、offline 构建基线与实验版。11 个文件均通过 MCP 按代次读至 EOF，保留根别名、相对路径和行号，共 706,428 字节。两版只索引这组样本，关闭监听，独立 stdio 会话 |
| 补充复测 | 另用仓库 `bin/codesearch.exe`，从同一 UE 工作树复制上述 11 个原文件，保留根别名和相对路径，关闭监听。复现原 6 组基线，另测默认 `limit`、提前停止翻页和移动端函数。第 5.3 节注明哪些数字来自分页回放，未重新编译候选版 |
| 结论边界 | 跑过 MCP 请求、Rust 临时原型、Clang 词法参照和坐标算例。UE 部分是源码推导与实现方案，没有制作或运行插件，没有启动 PIE、Cook 或 GPU 抓帧。补测移动端函数只用于比较检索成本。正式仓库没有合入原型 |

**版本口径。** `generation` 是运行中索引的代次，Git HEAD 用于定位本地源码。服务未报告构建提交，因此只对比实际可见行为。6 组基线的命中内容、先后顺序与分页条数都和连接中的 MCP 对齐。下文标有“原型”的字段不能直接发给现版服务。

<a id="flow"></a>
## 2. 从组件开关还原到出图

这里有两条数据流。组件决定哪些像素写入 CustomDepth 和 CustomStencil。视图决定哪个玩家要消费这些像素。它们在每个视图的后处理回调汇合。

~~~mermaid
flowchart TD
    subgraph GT["游戏线程"]
        A["世界子系统持有目标和原状态"] --> B["PrimitiveComponent 标记与模板值"]
        B --> C["更新 SceneProxy 或重建渲染状态"]
        D["GameViewportClient.Draw"] --> E["GatherActiveExtensions + LocalPlayer.CalcSceneView"]
        E --> F["BeginRenderViewFamily 写入本帧各 ViewKey 的参数"]
        F --> G["创建 Deferred Renderer 并复制 ViewFamily"]
    end
    subgraph RT["渲染线程构建 RDG"]
        G --> H["ViewRelevance 与可见性"]
        C --> H
        H --> I["普通网格 CustomDepth MeshPass"]
        H --> J["Nanite 绘制与深度模板导出"]
        I --> K["SceneTextures 深度纹理与模板 SRV"]
        J --> K
        G --> L["每视图 AddPostProcessingPasses"]
        L --> M["订阅 Tonemap 回调，确定 OverrideOutput 归属"]
        M --> N["TSR 和 Tonemap 产生当前 SceneColor"]
        N --> O["按 ViewKey 合成或透传"]
        K --> O
        O --> P["交给后续 Pass 或写入最终分屏矩形"]
    end
    P --> Q["GraphBuilder.Execute 提交图中工作"]
~~~

图中箭头表示数据依赖和建图顺序。GPU 的实际调度由 RDG 和 RHI 决定。以下每节把引擎已有行为与建议的插件实现分开。

### 2.1 启动阶段与插件边界

1. **加载时机。** 参考 [CompositeCore 的 Runtime 模块 L20–22](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Plugins/Compositing/CompositeCore/CompositeCore.uplugin#L20)、[Build.cs 依赖 L15–32](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Plugins/Compositing/CompositeCore/Source/CompositeCore/CompositeCore.Build.cs#L15)和 [StartupModule L18–23](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Plugins/Compositing/CompositeCore/Source/CompositeCore/Private/CompositeCoreModule.cpp#L18)。在 `PostConfigInit` 注册插件着色器目录，使用 Core、CoreUObject、Engine、Projects、RenderCore、Renderer 和 RHI。业务类和渲染代码可以用私有实现隔离。不要把示例插件的其他依赖全部带入。
2. **确认顺序。** [PreInitPreStartupScreen 调用 AppInit L2792](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Launch/Private/LaunchEngineLoop.cpp#L2792)，后者在 [PostConfigInit L6980](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Launch/Private/LaunchEngineLoop.cpp#L6980) 加载模块。随后才到 [初始化 Shader 类型与全局 Shader Map L3308–3333](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Launch/Private/LaunchEngineLoop.cpp#L3308)。仅按文件行号排序会把 AppInit 内的调用放到错误的位置。
3. **注册和编译。** 可仿照 [FGlobalShader 注册 L18–32](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Plugins/Compositing/CompositeCore/Source/CompositeCore/Private/Passes/CompositeCorePassFXAAProxy.cpp#L18)，将 `/Plugin/ScanOutline/Private/ScanOutline.usf`、`MainPS` 和 `SF_Pixel` 绑定。在 `ShouldCompilePermutation` 和运行时订阅处执行一致的平台限制。[插件中的参数结构 L238–253](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Plugins/Experimental/ColorCorrectRegions/Source/ColorCorrectRegions/Private/ColorCorrectRegionsPostProcessMaterial.h#L238)展示了 View、SceneTextures 和输出槽如何一起绑定。[目录映射函数 L5123–5160](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/RenderCore/Private/ShaderCore.cpp#L5123)在要求 Cooked 数据或禁止编译时会返回。打包验收需要确认目标排列已进入 Cook 产物。
4. **生命周期。** 由每个游戏世界的子系统用 `FSceneViewExtensions::NewExtension` 创建并持有强引用，退出时停止新请求、还原组件并释放引用，参考 [现有子系统 L74–90](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Plugins/Compositing/CompositeCore/Source/CompositeCore/Private/CompositeCoreSubsystem.cpp#L74)。[注册接口 L335–358](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Public/SceneViewExtension.h#L335)存弱引用，[收集函数 L91–119](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/SceneViewExtension.cpp#L91)会 Pin、判断激活条件并按优先级降序排列。已经收集进 [ViewFamily 的强引用 L2540–2541](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Public/SceneView.h#L2540) 仍可能存活。回调只依赖已复制的参数，不能继续解引用已销毁的子系统。

建议插件仅依赖公开头文件 `SceneViewExtension.h`、`SceneView.h`、`PostProcess/PostProcessMaterialInputs.h`、`ScreenPass.h`、`SceneTexturesConfig.h` 和 RenderCore 的 RDG 接口。下文的 `FViewInfo`、`OverridePassSequence.h` 及渲染器 Private 路径用于解释引擎内部行为。

### 2.2 目标端，哪些像素能进入模板

**启用条件。** [项目设置 L784–792](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Classes/Engine/RendererSettings.h#L784)映射到 `r.CustomDepth` 和 `r.CustomDepthTemporalAAJitter`。[模式实现 L16–47](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/SceneUtils.cpp#L16)中 0 关闭，1、2 提供深度，只有 3 对应 `EnabledWithStencil`。改变模式会触发刷新渲染命令和全局组件重新注册。项目预先配置 3，运行时检查有效值。不要随玩家按键来回改全局 CVar。

| 操作 | 源码证据 | 对实现的约束 |
| --- | --- | --- |
| 开关与掩码改变 | [三个 setter L5170–5208](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/Components/PrimitiveComponent.cpp#L5170)，[MarkRenderStateDirty L2699–2708](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/Components/ActorComponent.cpp#L2699)，[安排帧末更新 L2784–2801](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/Components/ActorComponent.cpp#L2784) | 开关和掩码的实际变化会置脏，开关另有条件式 PSO 预缓存。只在状态变化时更新目标列表 |
| 仅改模板值 | [头文件注释 L2103–2105](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Classes/Components/PrimitiveComponent.h#L2103)，[函数体 L5186–5199](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/Components/PrimitiveComponent.cpp#L5186)，[代理更新 L1151–1179](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/PrimitiveSceneProxy.cpp#L1151) | 本版本会夹到 0–255。已有代理时排队到 RT，更新 Uniform Buffer 与 GPU Scene。只读头文件会误以为它也直接 `MarkRenderStateDirty` |
| 重建与初值 | [帧末分发 L1071–1115](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/LevelTick.cpp#L1071)，[脏状态处理 L2671–2676](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/Components/ActorComponent.cpp#L2671)，[销毁和重建 L2572–2595](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/Components/ActorComponent.cpp#L2572)，[代理描述 L123](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/PrimitiveSceneProxyDesc.cpp#L123)、[值和掩码 L175–176](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/PrimitiveSceneProxyDesc.cpp#L175)，[代理构造 L422–428](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/PrimitiveSceneProxy.cpp#L422) | 初始化和运行中修改必须都能走通。[提交视图前 L5406–5407](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/SceneRendering.cpp#L5406)还会要求世界发送帧末更新 |
| 进入普通网格绘制 | [全局开关与组件位 L141–144](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/PrimitiveSceneProxy.cpp#L141)，[静态网格遮挡与相关性 L2337–2355](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/StaticMeshSceneProxy.cpp#L2337)，[静态命令 L1893–1895](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/SceneVisibility.cpp#L1893)、[视图标志与 Nanite 实例 L2149–2164](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/SceneVisibility.cpp#L2149)、[动态命令 L2510–2513](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/SceneVisibility.cpp#L2510) | 普通静态网格的 `CanBeOccluded` 检查包含 `!ShouldRenderCustomDepth()`，有利于画出被墙挡住的对象。隐藏、距离、视锥、材质与视图过滤仍会生效 |
| 材质和深度状态 | [MeshPass 与状态表 L515–558](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/CustomDepthRendering.cpp#L515)，[材质筛选及 StencilRef L562–610](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/CustomDepthRendering.cpp#L562)，[模板参数顺序 L143–154](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/RenderCore/Public/RHIStaticStates.h#L143)，[写掩码枚举 L123–134](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Classes/Components/PrimitiveComponent.h#L123) | 选 `ERSM_Default`。默认项深度失败保留，成功替换。`ERSM_255` 连深度失败也会替换。半透明材质还需允许自定义深度写入 |

**业务约定。** 扫描系统独占一批组件，示例保留模板值 37，0 表示背景。首次接管时按弱组件引用记录原开关、原值、原掩码。首位玩家开启时写入所需状态，最后一位关闭时恢复。玩家 A 关闭不会清掉 B 的目标。目标中途销毁时丢弃无效引用，外部系统也要写这些字段时先约定统一的所有权。普通墙只写主深度。另一个写 CustomDepth 的物体若在目标前面，这个像素可能仅保留前者。单层共享缓冲无法还原已经被覆盖的目标。要求每人看到任意不同、多层重叠目标时，需要额外的每视图掩码或独立绘制。

### 2.3 渲染器端，为什么一定要用它给出的模板 SRV

[分配场景纹理 L546](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/SceneTextures.cpp#L546)调用 [FCustomDepthTextures::Create L89–132](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/CustomDepthRendering.cpp#L89)。`r.CustomDepth.Order=0` 走 Base Pass 前，1 走后，默认 2 取决于 DBuffer。Deferred 在 [前置点 L2777–2784](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/DeferredShadingRenderer.cpp#L2777)或 [后置点 L3270–3276](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/DeferredShadingRenderer.cpp#L3270)调用 `RenderCustomDepthPass`。返回成功才把 `CustomDepth` 合入 `SetupMode` 并重建场景纹理 Uniform Buffer。

- **有分配不代表有内容。** [入口检查 L217–288](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/CustomDepthRendering.cpp#L217)会排除无效资源和本帧无需渲染的视图，整个视图族都没有自定义深度图元时可直接返回 false。普通网格在 [每视图 Raster Pass L293–327](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/CustomDepthRendering.cpp#L293) 中使用 [GetLoadActionIfProduced L69–72](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/RenderCore/Public/RenderGraphUtils.h#L69)，已有内容时通常加载，避免后一个视图清掉前一个。可视化模式另有处理。
- **普通路径。** 本轮桌面路径没有 Nanite 实例参与时，从深度纹理创建 `PF_X24_G8` SRV，见 [模板视图创建 L437–456](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/CustomDepthRendering.cpp#L437)。
- **Nanite 路径。** 先查 [r.Nanite.CustomDepth L210–215](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/Rendering/NaniteResources.cpp#L210) 和 [代理相关性 L1292–1295](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/Rendering/NaniteResources.cpp#L1292)，再查 [可见结果 L319–322](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/Nanite/NaniteVisibility.cpp#L319)、[实例列表 L189–214](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/CustomDepthRendering.cpp#L189)、[独立栅格化 L331–416](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/CustomDepthRendering.cpp#L331)及 [导出和收尾 L419–433](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/CustomDepthRendering.cpp#L419)。[初始化 L531–602](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/Nanite/NaniteComposition.cpp#L531)与 [能力门槛 L608–610](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/Nanite/NaniteShared.cpp#L608)合看，计算导出需要相应设置、Depth UAV、显式 HTile 等条件。[RHI 默认能力 L258–268](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/RHI/Public/RHIGlobals.h#L258)均为 false，不能从 `SM6` 或 `r.Nanite.CustomDepth.ExportMethod=1` 单独推断 GPU 会走 CS。
- **两种存储。** [FinalizeCustomDepthStencil L733–759](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/Nanite/NaniteComposition.cpp#L733) 在 CS 路径可以从同一资源建 SRV，在 PS 路径可能另有 `CombinedCustomStencil`。[PS 掩码 L34–44](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Shaders/Private/Nanite/NaniteExportGBuffer.usf#L34)和 [CS 掩码 L152–162](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Shaders/Private/Nanite/NaniteDepthExport.usf#L152)都对非默认组合行为留有 TODO。[PS 合并 L188–220](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Shaders/Private/Nanite/NaniteExportGBuffer.usf#L188)比较的是 Nanite 深度与**已有自定义深度**，此处的局部变量 `SceneDepth` 取自 `CustomDepth[PixelPos]`，不能用来判断目标是否被主场景墙体遮挡。
- **传给插件。** [先填占位资源 L1143–1155](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/SceneTextures.cpp#L1143)，再在 [SetupMode 命中且深度已产出 L1220–1228](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/SceneTextures.cpp#L1220) 时换成真实的深度与模板。[构造 PostProcessingInputs L4247–4254](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/DeferredShadingRenderer.cpp#L4247) 同时传出深度指针、SceneTextures 和分离标志。[组装回调输入 L735–742](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessing.cpp#L735)将分离标志写入 `bManualStencilTest`。[桌面参数 L15–36](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Public/SceneTexturesConfig.h#L15)中模板是 `Texture2D<uint2>` 的 SRV，[绑定名称 L16–24](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/SceneTexturesConfig.cpp#L16)为 `SceneTexturesStruct`。

因此，先查 `GetCustomDepthMode() == ECustomDepthMode::EnabledWithStencil`、`HasBeenProduced(Inputs.CustomDepthTexture)`，再取 `Inputs.SceneTextures.SceneTextures.GetUniformBuffer()`，核对真实深度与模板 SRV。可对照 [提取 Uniform Buffer L994](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Plugins/Developer/UnrealCanvas/UnrealCanvasAnnotations/Source/UnrealCanvasAnnotationsCapture/Private/UnrealCanvasGBufferCapture.cpp#L994)、[提取 SRV L1622–1627](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Plugins/Developer/UnrealCanvas/UnrealCanvasAnnotations/Source/UnrealCanvasAnnotationsCapture/Private/UnrealCanvasGBufferCapture.cpp#L1622)。插件使用引擎给出的 `CustomStencilTexture`，避免从深度纹理自行猜模板平面。[产出标志 L323–328](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/RenderCore/Public/RenderGraphResources.h#L323)仅说明有写入，不能证明当前分屏区域一定有目标。最终由本视图像素的模板值决定。

### 2.4 视图端，玩家开关如何安全地跨线程

| 阶段 | 实际顺序与证据 | 插件动作 |
| --- | --- | --- |
| 创建视图族 | [游戏视口 L1582–1589](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/GameViewportClient.cpp#L1582)收集扩展并调用 `SetupViewFamily`。[FWorldSceneViewExtension L44–54](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/SceneViewExtension.cpp#L44)用 [上下文世界 L52–68](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Public/SceneViewExtensionContext.h#L52) 做匹配 | 用世界隔离 PIE，限制游戏世界和目标视口。激活函数如果显式返回结果，会先于内部世界判断生效，见 [IsActiveThisFrame L22–37](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/SceneViewExtension.cpp#L22) |
| 创建玩家视图 | [迭代 LocalPlayer L1771–1794](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/GameViewportClient.cpp#L1771) → [选择 ViewState 与 PlayerIndex L857–879](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/LocalPlayer.cpp#L857) → [添加视图 L937–944](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/LocalPlayer.cpp#L937) → [逐视图 SetupView L1010–1015](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/LocalPlayer.cpp#L1010) | `PlayerIndex` 取 [GetControllerId() L519–523](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Classes/Engine/LocalPlayer.h#L519)，而 [GetLocalPlayerIndex() L1731–1734](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/LocalPlayer.cpp#L1731) 返回实例中的序号。在 GT 以本帧控制器 ID 唯一匹配本地玩家，重复或失效时跳过，不用 `Views[0]` 代表所有人 |
| 生成本帧快照 | [bIsMainViewFamily 默认为 false L2486–2489](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Public/SceneView.h#L2486)。[游戏视口 L2063–2073](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/GameViewportClient.cpp#L2063)在创建玩家视图**之后**才设置它。[BeginRenderViewFamily L505–527](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/SceneRenderBuilder.cpp#L505) 在构建 Deferred / Mobile Renderer 之前执行 | 把主视图判断放在 Begin 阶段，不能在 SetupView 过早据此淘汰玩家。排除捕获、反射、非目标视口和非 SDR 输出。主视图标记也可用于编辑器主视口，仍须核对世界与玩家。逐视图保存 `ViewKey → 开关、颜色、宽度、模板值` |
| 跨线程移交 | [GetViewKey L1288–1295](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/SceneView.cpp#L1288) 无 State 返回 0，[正常读取 UniqueID L773–776](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/SceneViewState.h#L773)。[ISceneViewFamilyExtentionData L2262–2269](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Public/SceneView.h#L2262) 与 [GetOrCreateExtentionData L2663–2692](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Public/SceneView.h#L2663) 可携带本帧数据。[FViewFamilyInfo L2793–2800](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/SceneRendering.cpp#L2793) 通过 [默认拷贝 L3246–3248](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/SceneView.cpp#L3246)带入 [共享引用数组 L2761–2762](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Public/SceneView.h#L2761)，[FViewInfo 重新指向新 Family L2898–2902](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/SceneRendering.cpp#L2898) | 按引擎拼写使用 `Extention`。类型提供唯一 `GSubclassIdentifier`，见 [引擎示例 L142–146](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/MeshEdgesRendering.cpp#L142)。提交后不再修改数据，RT 仅读 `GetExtentionData`。跳过 0 或歧义键，帧间不缓存视图指针 |
| 执行 | [建立渲染节点 L5514–5564](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/SceneRendering.cpp#L5514) → [执行节点 L891–893](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/SceneRenderBuilder.cpp#L891) → [分流 HitProxy 和普通渲染 L5242–5256](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/SceneRendering.cpp#L5242) → [Deferred::Render L1725](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/DeferredShadingRenderer.cpp#L1725)。最后由 [图执行与清理 L911–919](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/SceneRenderBuilder.cpp#L911) 收尾 | 在 RT 根据传入的 `View.GetViewKey()` 查本帧快照。不把玩家或组件的 UObject 指针传给延迟执行的绘制逻辑。RDG 只持有图内纹理、参数和必要的值拷贝 |

### 2.5 回调订阅与输出归属

1. **选对入口。** [Deferred 后处理分派 L4240–4336](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/DeferredShadingRenderer.cpp#L4240)有 Debug View、校准材质和普通路径。普通路径的 [AddPostProcessingPasses L419](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessing.cpp#L419) 与 [移动端入口 L2795](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessing.cpp#L2795) 共处一个文件。[IsPostProcessingEnabled L280–295](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessing.cpp#L280) 还会检查 ShowFlags。桌面正常路径只在 [开启分支 L783](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessing.cpp#L783) 进入 [扩展订阅循环 L848–876](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessing.cpp#L848)。关闭分支里 [仍能搜到 AddAfterPass L1802](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessing.cpp#L1802)，不能由此推断它也建立了订阅。
2. **注册一次。** 使用 [带 const FSceneView& 的四参数重载 L224–228](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Public/SceneViewExtension.h#L224)，旧重载 [已弃用 L256–259](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Public/SceneViewExtension.h#L256)。只在 `Pass == Tonemap`、`bIsPassEnabled`、视图开关及平台条件都满足时加入 `FPostProcessingPassDelegate`。可参考 [CreateSP 绑定 L76–85](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Plugins/Media/MediaIOFramework/Source/MediaIOCore/Private/MediaCaptureSceneViewExtension.h#L76) 和 [新旧委托名称 L100–106](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Public/SceneViewExtension.h#L100)。`ReplacingTonemapper` 在 [替换路径 L1623–1633](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessing.cpp#L1623)仅选择最高优先级实现，会接管色调映射。
3. **看调用处而非枚举顺序。** [TSR 结果替换 SceneColorSlice L1174–1204](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessing.cpp#L1174) → [Tonemap 与 AddAfterPass L1637–1662](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessing.cpp#L1637) → [FXAA、SMAA 及色调映射后材质 L1664–1700](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessing.cpp#L1664) → 可能还有 [空间缩放 L2214–2255](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessing.cpp#L2214)。Tonemap 回调不保证在最后。[AddAfterPass L745–765](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessing.cpp#L745) 逐一把上一个回调的结果设为下一个输入。
4. **处理最终目标。** [Finalize L144–179](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Internal/OverridePassSequence.h#L144) 同时考虑启用的 Pass 和带回调的 Pass，甚至包括最后一个启用 Pass 之后的禁用项。[AcceptOverrideIfLastPass L117–141](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Internal/OverridePassSequence.h#L117) 还会检查当前是否最后一个回调。拿到有效 `OverrideOutput` 就必须写它。[CreateViewFamilyOutput L174–199](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/ScreenPass.cpp#L174) 一般使用未缩放矩形，后续分屏视图走 `ELoad`。用 [GetRenderTargetBinding() L165–168](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Public/ScreenPass.inl#L165) 保留给定加载动作。
5. **保持 RDG 依赖。** [取 SceneColor 切片 L77–85](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Public/PostProcess/PostProcessMaterialInputs.h#L77)，无指定目标时可 [CopyFromSlice L63–78](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/ScreenPass.cpp#L63) 再 [CreateFromInput L142–154](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/ScreenPass.cpp#L142) 创建独立输出。用 [AddDrawScreenPass L588–602](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Public/ScreenPass.h#L588)，它在 [底层 L516–531](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Public/ScreenPass.h#L516)声明 Raster Pass、清除未使用资源并设置参数。[RDG 合约 L204–222](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/RenderCore/Public/RenderGraphBuilder.h#L204)要求参数提交后保持不变。返回实际输出，让下游消费。不要同一张纹理边采样边写，也不要把本图纹理带到下一帧。

<a id="pixels"></a>
## 3. 实现时最容易出错的三个细节

### 3.1 颜色、深度、输出有三个不同的矩形

[TSR 路径选择 L1949](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/TemporalSuperResolution.cpp#L1949)、[输入及输出矩形 L2036–2065](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/TemporalSuperResolution.cpp#L2036)和 [FullRes L3902–3904](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/TemporalSuperResolution.cpp#L3902) 表明，主输入是 `View.ViewRect`，主上采样的输出从零开始，大小取 `GetSecondaryViewRectSize()`。[Tonemap L649–656](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessTonemap.cpp#L649) 在没有被指定最终目标时可 [沿用输入矩形 L703–706](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessTonemap.cpp#L703)。纹理的分配尺寸还可能包含对齐或额外空间。

为每个采样点分别换算坐标。`O` 为实际输出矩形，`C` 为回调内 SceneColor 的矩形，`D` 为主深度矩形。`D` 能从 [有效视图参数 L1466–1482](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/SceneRendering.cpp#L1466) 传到 [View.ViewRectMinAndSize L2652–2654](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/SceneView.cpp#L2652)。`p` 是已位于像素中心的 `SV_Position.xy`，`d` 是以输出像素计的邻域偏移。以下为算法草图。

~~~text
u        = (p + d - O.min) / O.size
colorUV  = clamp(C.min + u * C.size, C.min + 0.5, C.max - 0.5) / colorExtent
depthXY  = clamp(floor(D.min + u * D.size + J), D.min, D.max - 1)
depthUV  = (depthXY + 0.5) * View.BufferSizeAndInvSize.zw
~~~

- 混合底色使用中心 `d=(0,0)`。邻点在换算前增加偏移，每个点独立限位。`Max` 为开区间上界。输出坐标不用再次加半个像素。[ScreenPass 的 UV 限制 L202–233](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/ScreenPass.cpp#L202)与 [已有的变换示例 L59–76](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Plugins/Compositing/CompositeCore/Source/CompositeCore/Private/Passes/CompositeCorePassFXAAProxy.cpp#L59)可用作参照。
- 本案保留 `r.CustomDepthTemporalAAJitter=1`，让两种深度共用投影。用 [本帧像素抖动 L5504–5509](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/SceneVisibility.cpp#L5504) 对应的 [View.TemporalAAParams.zw L1903–1907](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/SceneRendering.cpp#L1903) 作 `J`，避免把裁剪空间偏移当像素。依据是 [InputJitter L2227](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/TemporalSuperResolution.cpp#L2227)、[ViewportUVToInputPPCo L3351–3355](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/TemporalSuperResolution.cpp#L3351) 和 [TSR 的取整与限位 L692–701](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Shaders/Private/TemporalSuperResolution/TSRUpdateHistory.usf#L692)。这只能对齐本帧采样，不能重建 TSR 历史。
- 若工程将该 CVar 设为 0，[自定义深度 L270–278](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/CustomDepthRendering.cpp#L270) 在 [TAA 和 TSR L58–61](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Public/SceneUtils.h#L58) 下会 [移除投影抖动 L141–150](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/CustomDepthRendering.cpp#L141)。此时分别计算自定义深度坐标和主深度坐标，前者 `J=0`，后者仍用本帧抖动。不要在运行时替整个项目切换该变量。
- **数值检查。** 在 1920×1080 上下分屏、主比例 2/3、无抖动的简化例子中，下屏输出左上角是 `(0,540)`，颜色输入左上角可为 `(0,0)`，深度左上角为 `(0,360)`。点 `(960.5,540.5)` 对应颜色像素 `(960,0)`、深度像素 `(640,360)`。向上取一个邻点若不限制，就会读到上屏的第 359 行。

独立算例使用 1920×1080、1921×1081，横向 / 纵向排列、两玩家、主比例 1/2、2/3、1，抖动 `(0,0)` 与 `±(7/16,-7/16)`，半径 1、2、4。奇数尺寸的首屏向下取整，余数留给第二屏，主矩形起点和尺寸也向下取整。每屏取左中右与上中下的 9 个像素中心，再枚举圆盘内整像素偏移。216 组共 43,416 个坐标，未限位有 5,688 次跨过内部分屏线，逐点限位后为 0。该检查验证公式边界，实际视图矩形由引擎提供。

### 3.2 一条描边要从哪个像素判断遮挡

[GetMaterialCustomDepthPolicy L80–105](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessMaterial.cpp#L80) 会因尺寸差异拒绝 After Tonemapping 材质的固定模板测试，[材质绘制路径 L766–786](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessMaterial.cpp#L766) 还区分硬件和手动测试。本方案在自定义全屏像素着色器里显式采样模板 SRV。不能把材质的 Stencil Test 选项当作这条路径的开关。

1. 中心属于模板 37 就保留底色，得到外轮廓。否则在输出像素半径内找距离最近的目标邻点。使用 [CalcSceneCustomStencil(uint2) L140–147](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Shaders/Private/SceneTexturesCommon.ush#L140) 或等价的整数 `Load` 加 `STENCIL_COMPONENT_SWIZZLE`，不要线性过滤 ID。多个候选用固定顺序打破平局，避免同一帧来源不确定。
2. 在**选中的目标邻点**取 [主深度 L108–117](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Shaders/Private/SceneTexturesCommon.ush#L108) 和 [自定义深度 L130–137](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Shaders/Private/SceneTexturesCommon.ush#L130)。只取中心的深度可能正在看背景。[Device Z 是反向深度 L288–292](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/RHI/Public/RHIDefinitions.h#L288)，可经 [ConvertFromDeviceZ L1092–1096](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Shaders/Private/Common.ush#L1092) 转为沿视轴的线性深度。`Zcustom > Zscene + ε` 判为被遮挡。主深度为远平面清除值时视为没有前景墙，模板不匹配或自定义深度无效时跳过。`ε` 按场景单位、距离和精度调试。
3. 选取与本次 SDR 输出编码匹配的颜色并按覆盖率混合，仅改 RGB。全屏每个像素都输出，保留输入 Alpha。[视口 HDR L501–505](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessing.cpp#L501)和 [Tonemap 输出判定 L804–806](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessing.cpp#L804)包含额外条件，不能从 `Tonemap` 这个名字断言一定是 SDR。大半径成本随邻点数增长，先测目标硬件，再决定是否分两遍膨胀。

### 3.3 无目标时，透传也可能写错半屏

**静态推导的风险，尚未在 GPU 上复现。** [ReturnUntouchedSceneColorForPostProcessing L1513–1528](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessMaterial.cpp#L1513) 在格式不同时走 Draw，其他情况调用 `CopyFromSlice`。[本版本的拷贝路径 L109–128](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/ScreenPass.cpp#L109) 把源位置和目的位置都设为输入切片的 `ViewRect.Min`，并以输入矩形构造返回值。若同格式、输入从零开始、后一个玩家的 `OverrideOutput` 从半屏开始，不能据这个辅助函数的名字保证目的偏移正确。

~~~text
订阅前    玩家关闭或本视图不适用 → 不添加回调
回调内    S = Inputs.GetInput(SceneColor)，O = Inputs.OverrideOutput
无效果    O 无效 → 返回原场景色，可用 ReturnUntouchedSceneColorForPostProcessing
          O 有效且与 S 为不同资源 → AddDrawTexturePass(GraphBuilder, View, S, O)，返回 O
          已是同一资源且矩形相同 → 直接返回 O
          同资源但要改变矩形 → 先用独立临时纹理解除读写冲突
有效果    O 无效 → 分配新目标
          O 与输入重叠 → 先合成到独立临时目标，再按目标矩形交付
          按 O 的矩形和加载动作写入，返回实际输出
~~~

上面的 Draw 明确指 [FScreenPassTextureSlice → FScreenPassRenderTarget 重载 L706–710](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Public/ScreenPass.h#L706)。[实现 L412–429](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/ScreenPass.cpp#L412)分别构造输入、输出 viewport 并沿用目标绑定。只传裸纹理或调用另一个重载会改变行为。源颜色有效是 Tonemap 回调的前提，缺失时应诊断上游输入。

<a id="ue-tests"></a>
### 3.4 待运行的 UE 验收

| 场景 | 观察点与通过条件 |
| --- | --- |
| 两个真实 LocalPlayer，A 开 B 关，再交换控制器或移除 A | 保持同一世界的目标注册。只有目标玩家有描边。记录 ControllerId、ViewKey 与三种矩形，无错屏或残留 |
| 第二屏作为最后回调，移走最后一个目标 | 选择同格式但不同起点，分别测试有无指定输出目标。第一屏用纯色哨兵，逐像素比对关闭效果时的两屏画面。再加另一个回调，检查输出传递 |
| 主比例 50% / 约 67% / 100%，连续变化，静止和运动相机 | 边界无跨屏读，输出线宽稳定。单独测试抖动开和关，检查细物体闪烁、接触面误判与运动拖影 |
| 普通网格、Nanite、混合、前方墙体、两个重叠目标 | 抓取主深度、CustomDepth、CustomStencil SRV 和最终输出。墙后换色，空背景不染色，重叠按单层约定。记录实际 PS / CS 路径，硬件不支持时不强行断言 CS 已覆盖 |
| `r.CustomDepth` 为 0、1、2、3，空场景，禁用后处理，SceneCapture，双 PIE，切图 | 配置不足时透传原图并限频告警，空帧无无效 RDG 读取。检查激活次数、资源生命周期和原状态恢复 |
| Development 与 Cooked 游戏，插件冷启动 | Shader Map 包含目标排列，无私有头依赖或丢失 Shader。分别记录空闲、单屏开启、双屏开启的 GPU 时间，排查目标开关造成的代理重建和首帧卡顿 |

<a id="today"></a>
## 4. 现版 MCP 能怎样读得更快

先用 `index_info` 确认根与代次。找调用链从区分度高的词开始。下例是**现版可用**的 `search_source` 参数。

~~~json
{
  "root": "UnrealEngine-Angelscript",
  "file": "Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessing.cpp",
  "queries": ["SubscribeToPostProcessingPass", "AddAfterPass(EPass::Tonemap", "AfterPassCallback.Execute"],
  "format": "blocks",
  "contextLines": 1,
  "limit": 50
}
~~~

一页得到 9 行。桌面路径是 L762、860、868、1660、1802，移动端是 L3017、3125、3135、3720。L1802 又处于关闭常规后处理的分支。先读调用者和外围条件，再看被调用函数。`blocks` 的 `order` 在每页内排序，跨页继续遵循游标顺序。

为了回答“什么时候必须写回最终目标”，在同一代次做一次 `read_ranges`，按下表顺序提供 8 个闭区间。

| 文件 | 各段按请求顺序排列 | 要确认什么 |
| --- | --- | --- |
| [PostProcessing.cpp L853](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessing.cpp#L853) | 853–876，745–765，1652–1665 | 订阅、执行和调用位置 |
| [OverridePassSequence.h L117](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Internal/OverridePassSequence.h#L117) | 117–142，156–180 | 分发最终目标的规则 |
| [PostProcessMaterial.cpp L1513](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessMaterial.cpp#L1513) | 1513–1528 | 透传入口 |
| [ScreenPass.cpp L109](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/ScreenPass.cpp#L109) | 109–129，412–429 | 拷贝坐标与按矩形绘制 |

实测 `maxResponseBytes` 分别设为 4096、8192、16384，依次用了 **3、2、1 页**。按 `rangeId` 拼接后 8 段原文完全一致。16 KiB 时一页的内层文本为 8,049 UTF-8 字节，协议还要计转义和外层信封。`read_ranges` 的页预算和搜索页预算是两件事。切换预算时从新请求开始，不复用旧游标。

还要留意三种容易走偏的命中。

- 搜 `SubscribeToPostProcessingPass` 在 [头文件 L228](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Public/SceneViewExtension.h#L228)会命中四参数版、L258 弃用提示和 L259 旧重载。`contextLines=2` 配合 `blocks` 能看到 L256 的提示。同样，查 `UWorld::SendAllEndOfFrameUpdates(` 会在材质文件的注释里命中。实际定义在 [LevelTick.cpp L1373–1378](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/LevelTick.cpp#L1373)。
- 在 `SceneView.h` 中，`GetOrCreateExtensionData` 返回 0 条，按源码拼写查 `GetOrCreateExtentionData` 返回 1 条。先搜短而稳定的 `GSubclassIdentifier`，可从 [模板实现 L2663–2692](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Public/SceneView.h#L2663) 追到 [示例类型 L142–146](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/MeshEdgesRendering.cpp#L142)。
- 代码行上的 `guardLines` 是编译指令定位。`if (bPostProcessingEnabled)` 与 `if (bWriteCustomStencil)` 是运行时条件，需要回读控制流。任何结果上的空数组或字段缺失都不能证明无条件编译。

<a id="search"></a>
## 5. 搜索页预算（P0）与精确文件内行区间（P1）

### 5.1 条数上限与字节预算如何共同决定页数

例子中同一份 `PostProcessing.cpp` 有 4,555 行。[常规桌面函数 L419–2341](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessing.cpp#L419)之后还有 [调试 L2343](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessing.cpp#L2343)、[校准 L2733](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessing.cpp#L2733)、[移动端 L2795](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessing.cpp#L2795) 和 [反射捕获 L4033](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessing.cpp#L4033) 等路径。按文件限定仍会读到其他路径。现版 `limit=50` 只是条数上限。实际向连接中的 `search_source` 分别传行范围、`maxResponseBytes=16384`、`expectedGeneration=1` 均返回 `invalid_arguments`。当前只有读取工具支持后两个参数。

对照使用 6 组实际阅读查询，逐页读完。固定精确 `root + file`、`limit=50`、区分大小写、子串匹配、`matches`、`contextLines=0`。下表中 4 / 8 / 16 表示 KiB。区间为 1 起算、首尾均包含。每组可以在[末尾脚本](#replay)找到有序词表。

| 组 | 文件、阅读目的与目标区间 | 全文命中 → 区间命中 | 全文 4 | 全文 8 | 全文 16 | 区间 4 | 区间 8 | 区间 16 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| A | PostProcessing.cpp，追订阅与材质输入，419–2341 | 241 → 122 | 13 | 6 | 5 | 7 | 3 | 3 |
| B | PostProcessing.cpp，追最终输出，419–2341 | 183 → 102 | 10 | 5 | 4 | 6 | 3 | 3 |
| C | CustomDepthRendering.cpp，追绘制，217–457 | 162 → 76 | 8 | 4 | 4 | 4 | 2 | 2 |
| D | NaniteComposition.cpp，追导出和收尾，531–760 | 84 → 65 | 4 | 2 | 2 | 3 | 2 | 2 |
| E | DeferredShadingRenderer.cpp，后处理输入块，4240–4349 | 24 → 13 | 2 | 1 | 1 | 1 | 1 | 1 |
| F | PostProcessing.cpp，精确入口与调用，419–2341 | 10 → 5 | 1 | 1 | 1 | 1 | 1 | 1 |
| **合计** | 每组单独分页，相同源码行可能被不同组再次命中 | **704 → 383** | **38** | **19** | **17** | **22** | **12** | **12** |

**公平比较。** 只加大页预算时，全量结果与旧版的 704 条逐条相同。限定范围时，以客户端从全文结果按行号筛出的 383 条为参照，路径、顺序、行、列、`queryIds`、`guardLines` 和命中预览全部对齐。排除的 321 条是区间外命中，服务原有匹配语义正确。F 是短查询对照，放大预算不会让一页变得更少。

**寻找边界也要付成本。** 已知下列符号时，每个文件用一组 `queries`，`format=blocks`、`contextLines=2`、`limit=50`，实测各一页。通过后一个入口前的结束括号确认边界。若 4 个区间全部要重新定位，8 KiB 区间方案为 **4 + 12 = 16 页**。这仍假设已知锚点名称，不等于从陌生需求开始总共只需 16 页。

| 文件组 | 起点词 | 后继词 | 命中行 |
| --- | --- | --- | --- |
| A / B / F | `void AddPostProcessingPasses(` | `void AddDebugViewPostProcessingPasses(` | 419，2343 |
| C | `bool FSceneRenderer::RenderCustomDepthPass(` | `class FCustomDepthPassMeshProcessor :` | 217，459 |
| D | `FCustomDepthContext InitCustomDepthStencilContext(` | `void MarkSceneStencilRects(` | 531，762 |
| E | `if (ViewFamily.bResolveScene && ViewFamilyTexture)` | `if (bUseVirtualTexturing)` | 4240，4351，4365。回读后取 4351 前的结束括号 |

### 5.2 预算、上下文与延迟的取舍

下表是隔离原型在每种配置下 6 组查询所需的**总页数**。使用 legacy `2025-11-25` 和带 `_meta` 的 `2026-07-28` 两种请求，两者页数一致。2 种协议 × 6 组 × 2 种格式 × 2 档上下文 × 3 档预算 × 2 个范围，共 **288 次结果集比对**，按顺序、位置、词编号和条件行核对。另检查区间邻行不越界。三档最大响应分别为 3,580 / 7,665 / 15,829 字节，均含 JSON-RPC 外层与换行。

| 返回方式 | 全文 4 / 8 / 16 | 限区间 4 / 8 / 16 |
| --- | ---: | ---: |
| `matches`，不带上下文 | 38 / 19 / 17 | 22 / 12 / 12 |
| `blocks`，不带上下文 | 50 / 23 / 17 | 27 / 13 / 12 |
| `matches`，前后各 3 行 | 124 / 52 / 25 | 68 / 31 / 16 |
| `blocks`，前后各 3 行 | 74 / 33 / 18 | 41 / 19 / 12 |

**建议保留 4 KiB 默认值。** 查少量入口用现版即可。宽词只取命中行时可选 8 KiB。密集命中带上下文时，`blocks` 配合 16 KiB 收益更大。`blocks` 有块结构开销，零上下文时反而可能多翻页。页数下降不代表文本量等比例下降。第一行的全文方案，4 KiB 至 8 KiB 的一轮 JSON-RPC 响应总量约从 121 KB 降到 114 KB，区间 8 KiB 则约 62 KB。

| 单机串行一轮 6 组 | 基线全文 4 | 全文 8 | 全文 16 | 区间 4 | 区间 8 | 区间 16 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 中位数，毫秒 | 11.05 | 7.74 | 6.78 | 5.69 | 3.96 | 4.02 |
| P95，毫秒 | 12.78 | 9.30 | 8.76 | 7.30 | 5.72 | 4.77 |

计时仅覆盖隔离的 11 文件小索引。两个常驻进程直连 stdio，轮换 6 种方案的执行顺序，各预热 6 轮后测 60 轮。Python 从构造首个分页请求计到解析末页，含本地编解码与串行往返，不含启动、建索引、定位边界、模型或桌面桥接。P95 取有序样本的第 57 项。延迟仅供复测参考，建议以页数、结果一致性和响应上限为验收指标。

<a id="range"></a>
### 5.3 已知终点时还值得限定区间吗？

先看条数限制。原 6 组使用 `matches`，不带上下文，省略 `limit` 后按默认 10 条返回，**现版实际需要 74 页**。将每组命中数分别除以 10 后向上取整，再求和，恰好也是 74 页。此时给每页更多字节也无法再省一次请求。

再看区间本身。对同一快照中唯一定位的文件，命中按行号递增。一旦看到行号达到或超过终点的命中，客户端就可以停止翻页。若始终未到终点，则取完所有页。这样能省掉文件尾部的请求，但仍要读过目标之前的所有匹配页。

为检验位置的影响，保留 A、B、F 的词表和文件，将目标改为 [AddMobilePostProcessingPasses L2795–4031](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessing.cpp#L2795)。三组合计 434 条命中，目标范围内 131 条，之前 286 条，之后 17 条。下表均为 `matches`，三列数字各按 **4 / 8 / 16 KiB** 排列。提前停翻与限定区间都假定已知边界，不含找边界的请求。

| 查询组 | `limit` | 每侧上下文 | 全文取完 | 已知终点提前停翻 | 服务端限定区间 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 原 A～F | 10 | 0 行 | 74 / 74 / 74 | 50 / 50 / 50 | 42 / 42 / 42 |
| 原 A～F | 50 | 0 行 | 38 / 19 / 17 | 26 / 13 / 13 | 22 / 12 / 12 |
| 原 A～F | 50 | 3 行 | 124 / 52 / 25 | 84 / 37 / 18 | 68 / 31 / 16 |
| 移动端 A、B、F | 50 | 0 行 | 24 / 12 / 10 | 24 / 11 / 10 | 8 / 4 / 4 |
| 移动端 A、B、F | 50 | 3 行 | 79 / 33 / 16 | 76 / 32 / 15 | 23 / 11 / 6 |

**数据口径。** 4 KiB 全文直接调用现版，提前停翻按实际页尾统计。其余列按现版命中做分页回放估算，原 A～F 在 `limit=50` 下的全文与区间页数另有第 5.2 节的原型实测相互验证。回放按 [PageBuilder](../src/search/page.rs#L241) 的规则，先扣 596 字节信封、144 字节游标和空页元数据，再按双层 JSON 转义后的文件组与后续命中大小装页。区间先筛行、裁邻行，再重新分页。4 KiB 全文的每页边界均与实测一致。这组估算只用于比较请求数，不能推算端到端延迟。

**怎么选。** 在 8 KiB、50 条、零上下文下，原 6 组提前停翻只比区间多 1 页，移动端 3 组却多 7 页。找一次文件前部的短函数可以直接停翻。需要反复搜索后部函数、平台分支或重载时，复用同一代次的边界更划算。

| 建议写入工具说明的用法 | 选择 |
| --- | --- |
| 初次探索，找几个入口 | 保留默认 10 条、4 KiB |
| 已定位文件，想取全引用 | `limit=50`、8 KiB，优先 `matches` |
| 命中密集且需要邻行 | `limit=50`、`format=blocks`、16 KiB |
| 已知函数范围，接下来要换词重复查 | 沿用 `root`、`file`、`startLine`、`endLine`、`expectedGeneration`，更换词表时去掉旧游标 |

### 5.4 接口与 Rust 实现建议

下面是**提议参数**，示例代次取自本次会话。原型用逐行过滤验证效果，仍从文件头扫描，没有实现随机跳行优化。

~~~json
{
  "root": "UnrealEngine-Angelscript",
  "file": "Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessing.cpp",
  "queries": ["SubscribeToPostProcessingPass", "AddAfterPass(EPass::Tonemap"],
  "startLine": 419,
  "endLine": 2341,
  "expectedGeneration": 1,
  "maxResponseBytes": 8192,
  "limit": 50
}
~~~

**接口约定。** [SearchRequest](../src/search/mod.rs#L55) 与 [MCP 输入 schema](../src/mcp/protocol.rs#L44) 同步增加可选字段。仅行区间要求唯一文件，页预算和代次校验对所有搜索模式开放。旧请求保持原来的匹配、排序、默认 10 条和 4 KiB 上限。

| 情形 | 建议行为 |
| --- | --- |
| 提供行区间 | 必须显式给出 `root + file` 和两端行号，禁止 `filePattern`，按 `1 ≤ startLine ≤ endLine` 校验，包含首尾 |
| 文件不存在或有歧义 | 未收录保留 `scopeStatus=not_in_index`。区间请求解析到多个文件时返回 `ambiguous`，不带区间的搜索仍按现有规则搜索全部歧义路径 |
| 空文件或起点越过 EOF | 与 `read_source` 一致，返回 `invalid_arguments`。终点越过 EOF 则截至末行。原型的起点越界仍返回空集，正式版要补齐 |
| `maxResponseBytes` | 只接受整数 `4096`、`8192`、`16384`。省略与显式 `4096` 等效，`limit` 上限仍为 50 |
| `expectedGeneration` | 提供时必须为正整数。参照[读取代次检查](../src/search/read.rs#L242)，快照不符返回 `stale_generation`。切换服务实例后重新定位，代次编号可能重复 |
| 续页 | 将规范化后的区间、实际预算、代次选项连同已有搜索条件纳入[游标绑定](../src/search/mod.rs#L566)。同一快照下改参复用游标返回 `invalid_cursor` |

**先改预算。** 复用 [ResponseBudget](../src/search/page.rs#L13)，把 [PageBuilder 的固定上限](../src/search/page.rs#L301)改为请求级预算，包括最后的断言。同步修改 [MCP 执行阶段的预算选择](../src/mcp/mod.rs#L110)，否则较大的结果会被[最终发送检查](../src/mcp/mod.rs#L41)拒绝。继续计入二次转义、游标、外层信封和换行。更新[测试客户端的帧上限](../tests/stdio.rs#L95)、[工具参数断言](../tests/stdio.rs#L459)和[原先拒绝搜索预算的用例](../tests/stdio.rs#L1394)。共享模式要联测桥接进程和索引持有端，两侧都解析请求。

**扩大预算前先保护条件链完整性。** [cpp.rs 的 MAX_LINES](../src/search/extensions/cpp.rs#L18) 取默认正文预算的一半，当前为 1,750。扫描器达到上限后只记额外嵌套深度，依赖 4 KiB 分页器把过长条件链整组省略。连续行号 1～1,750 的数组经双层 JSON 编码约 7.6 KB，1～2,000 约 8.9 KB。若只扩大分页器，16 KiB 页可能装下扫描器保留的前 1,750 个行号，使调用方误以为已拿到全部 2,000 个条件。

建议按请求预算计算保留上限，或显式追踪链是否溢出并在退出相应分支后恢复。任何预算下都只交付完整链，放不下时沿用先去邻行、再整组省略提示的规则。将[现有 2,000 层压力测试](../tests/stdio.rs#L548)扩到三档预算和两种格式，检查 16 KiB 能容纳时返回完整链，退出深层嵌套后仍能恢复外层条件。

**再加行区间。** 可以提取 [Position::first 的分块换行定位逻辑](../src/search/read.rs#L169)，先在已定位的文档中检查起点，再做内容候选过滤。否则一个连查询词都没有的文件可能绕过越界检查。按需确定匹配窗口，保留原文引用与绝对偏移，无需常驻行号表或修改倒排索引。

- [匹配器](../src/search/lines.rs#L160)只向[轮转和游标恢复逻辑](../src/search/mod.rs#L423)交付区间内命中。区间外命中不消耗 `perFile`、`limit` 或跳过额度。保留绝对行号和 UTF-8 字节列。
- [邻行截取](../src/search/page.rs#L165)先裁到区间内，`blocks` 再合并。条件扫描器仍需看到命中之前的完整文件前缀，`guardLines` 可以指向区间起点之前。
- 复用截止时间和取消检查。密集命中下 [Block::with_hit](../src/search/page.rs#L204) 会重建块并重新计量，16 KiB 档应单独检查合并耗时。先测量，再决定是否需要优化。

**回归依据。** 原型另跑过 6 个改参游标拒绝、8 个非法参数、1 个过期代次和 6 个单行窗口外层条件检查。正式版还应在[搜索测试](../tests/search.rs#L29)、[协议测试](../tests/stdio.rs#L228)和[对照测试](../tests/oracle.rs#L33)覆盖空文件、起点越界且无查询词、歧义路径、巨行、跨页合并、取消、共享桥接与面板。

<a id="guards"></a>
## 6. P1 · 让着色器也能提示外围编译条件

### 6.1 从一行模板采样看出缺口

现版可直接复现。

~~~json
{
  "root": "UnrealEngine-Angelscript",
  "file": "Engine/Shaders/Private/SceneTexturesCommon.ush",
  "query": "CustomStencilTexture.Load",
  "contextLines": 3
}
~~~

命中 [L145 L145](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Shaders/Private/SceneTexturesCommon.ush#L145)，无 `guardLines`。往前 3 行足以看到 L142 的 `#if SCENE_TEXTURES_DISABLED` 和 L144 的 `#else`，却看不到 [L16 的 SHADING_PATH_DEFERRED L16](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Shaders/Private/SceneTexturesCommon.ush#L16)。同一任务查 [ShaderCompiler.cpp L3591 L3591](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/ShaderCompiler/ShaderCompiler.cpp#L3591) 的 `SET_SHADER_DEFINE`，现版能给出 `[3110]`。回读 [L3110 L3110](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Engine/Private/ShaderCompiler/ShaderCompiler.cpp#L3110) 是 `WITH_EDITOR`，再看 L3589 的运行时判断才能理解编译环境如何选取渲染路径。这是编译器侧代码，不能由此断言 Cooked 游戏不支持该着色器。

**原因已定位。** 这些文件已被索引。[FileExtension L14–32](../src/search/extensions/mod.rs#L14) 按路径选择扩展，[cpp::supports L7–13](../src/search/extensions/cpp.rs#L7) 当前只接受一组 C++ 后缀。[现有测试 L29–59](../tests/search.rs#L29)甚至把 `usf`、`hlsl` 明确放在不提示的组里。因此这是已有功能的覆盖范围，补上它要同时更新契约和测试。

### 6.2 业务位置与对照结果

下表每个位置都取该行完整内容去掉首尾空白，作为 `query` 在精确文件内查找，`contextLines=3`、`limit=50`，同文多处出现时保留指定行。两种格式均核对过。现版这 16 个位置均无提示。仅在临时副本给已有扫描器加入 `usf`、`ush` 后，以下是实测结果。`[]` 表示未返回外围条件。

| 文件 | 命中行 → 期望提示 | 应避免的误读 |
| --- | --- | --- |
| [SceneTexturesCommon.ush L108–147](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Shaders/Private/SceneTexturesCommon.ush#L108) | 113 → [16,110,112]，136 → [16,133,135]，143 → [16,142]，145 → [16,142,144] | L143 返回 0 与 L145 真采样互斥 |
| [Platform.ush L410–468](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Shaders/Public/Platform.ush#L410) | 437 → [410,414,418,429,435]，441 → [410,414,418,429,435,439]，468 → [410,414,418,429,435,439,443,452,458,464]，515 → [514] | 不可把最先搜到的 `.x` 应用到所有平台。检查 [D3D 的 Profile L187–192](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Developer/Windows/ShaderFormatD3D/Private/ShaderFormatD3D.cpp#L187) 和 [默认 .g L514–516](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Shaders/Public/Platform.ush#L514)，着色器直接使用宏 |
| [NaniteExportGBuffer.usf L188–220](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Shaders/Private/Nanite/NaniteExportGBuffer.usf#L188) | 190 → []，212 → [207]，220 → [219] | C++ 侧 [FWriteCustomStencilDim L161](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/Nanite/NaniteComposition.cpp#L161) 在 [选排列 L695–697](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/Nanite/NaniteComposition.cpp#L695) 时设置 `WRITE_CUSTOM_STENCIL`。历史值和新值来自不同分支 |
| [NaniteDepthExport.usf L152–162](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Shaders/Private/Nanite/NaniteDepthExport.usf#L152) | 162 → [12] | 外层是 `PLATFORM_SUPPORTS_HTILE_LOOKUP`。L152 的 `if (bWriteCustomStencil)` 不属于预处理条件 |
| [TSRUpdateHistory.usf L665–701](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Shaders/Private/TemporalSuperResolution/TSRUpdateHistory.usf#L665) | 687 → [665]，695 → [] | L695 已跨过 `#endif`。还要阅读运行时畸变判断 |
| [Common.ush L1092–1096](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Shaders/Private/Common.ush#L1092) | 1095 → []，1361 → [1356,1359] | 深度换算与[立体视图的坐标分支 L1354–1362](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Shaders/Private/Common.ush#L1354)分开判断 |

### 6.3 扩大检查并量化代价

对下列 7 个文件逐个执行 `queries=["#","%:"]`、`limit=50`、`contextLines=0`。这里是**有意富集指令的压力样本**，包含注释、宏等普通文本命中。用仓库 [Clang 参照程序 L27](../research/guard_reference.py#L27) 和 Clang 19.1.5 的 C++23 raw tokens 枚举指令，按每个命中行**之前**的分支栈做比较。它不求值、不处理包含文件中的宏环境，也不能等同于实际 HLSL 编译。

| 文件 | 匹配行 | 存在外围条件 | 最长条件链 | `matches` 页数，当前 → 原型 |
| --- | ---: | ---: | ---: | ---: |
| SceneTexturesCommon.ush | 123 | 118 | 10 | 4 → 5 |
| Platform.ush | 867 | 599 | 13 | 27 → 32 |
| NaniteExportGBuffer.usf | 60 | 31 | 4 | 2 → 2 |
| NaniteDepthExport.usf | 28 | 20 | 4 | 1 → 1 |
| TSRUpdateHistory.usf | 258 | 172 | 5 | 8 → 9 |
| Common.ush | 292 | 170 | 4 | 9 → 10 |
| [PostProcessTonemap.usf L615](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Shaders/Private/PostProcessTonemap.usf#L615) | 121 | 81 | 5 | 4 → 4 |
| **合计** | **1,749** | **1,191** | **13** | **55 → 63** |

原型和基线命中行、列、词编号及顺序一致。原型在 `matches` 和 `blocks` 上均与参照完全一致。4 KiB 下 `blocks` 从 75 页到 83 页。已有提示会占空间，建议先做独立可开关的 `shader-guards`，仅覆盖验证过的两种 UE 后缀。在 `index_info` 标明支持的语言或后缀，工具说明同步更新。等扩大样本、测过开销再决定是否默认开启。先复用 [词法状态与分支链 L63–99](../src/search/extensions/cpp.rs#L63)，无需建第二份索引。

**容易遗漏的交互。** 有 27 个命中的条件链长度超过 8，而 [read_ranges L9](../src/search/read/ranges.rs#L9) 一次最多收 8 段。把 L468 的 10 个条件逐个当区间提交，现版实测报 `invalid_arguments`。改为一次 `read_source` 读取 `410–468`，59 行在默认 4 KiB 页内返回。建议先在工具提示里说明按距离合并，密集行合读、稀疏行分批。不能为了凑 8 段截断前序 `#elif`。[现有分页器 L270–298](../src/search/page.rs#L270) 在新页仍放不下时可能整组省略提示，未来可增加 `guardsOmitted`，区分省略与无条件。

<a id="discovery"></a>
## 7. 根名、构建来源与条件提示能力

<a id="roots"></a>
### 7.1 P0 · 根名错误后能直接重试

首次给 `index_info.root` 传完整 Windows 目录，返回 `invalid_arguments`，提示去看 `tools/list`。本次客户端展开的说明只有 `root: string`。后来省略 `search_source.root`，通过 `files[].root` 得到 `UnrealEngine-Angelscript`。这个补救方法依赖已有命中，多根项目中也看不到没有命中的根。

[服务端 schema](../src/mcp/protocol.rs#L25) 在有根时提供枚举。[共享桥接离线时](../src/mcp/shared/bridge.rs#L67)仍提供工具列表，根参数只有字符串类型。客户端若缓存了这份定义，索引上线后可能仍看不到根名。建议[根名查找](../src/search/mod.rs#L178)能区分未知根与普通参数错误，由 [MCP 错误映射](../src/mcp/protocol.rs#L192)保留 `invalid_arguments`，追加本次请求所用服务的可用别名。以下为多根场景的提议响应。

~~~json
{
  "error": "invalid_arguments",
  "message": "Unknown root. Retry with a configured root alias.",
  "availableRoots": ["LyraStarterGame", "UnrealEngine-Angelscript"],
  "rootsTruncated": false
}
~~~

仅列别名，沿用配置顺序及[同名根的 `-2`、`-3` 后缀](../src/config.rs#L122)，不回显绝对路径。按 4 KiB 整帧预算装入完整别名，放不下时标记 `rootsTruncated=true` 并引导重新获取 `tools/list`。离线或没有活动索引时保留 `unavailable`，不能把离线解释为零个根。测试覆盖离线启动、上线重连、切换根、同名根、零命中和超长别名列表。

如果调用方经常需要在没有任何关键词时主动枚举根，再增加 `list_roots`，只返回别名、服务就绪状态和代次。先观察错误提示能否消除第一次调用后的猜测。

<a id="build-info"></a>
### 7.2 P1 · 区分服务构建、索引代次与实际启用的能力

[buildCommit](../src/search/info.rs#L58) 已读取编译期 `CODESEARCH_BUILD_COMMIT`，[常用构建脚本](../scripts/build.ps1#L11)尚未主动设置，本次两个服务均未报告构建提交。面板或 `host` 可以在重新编译后继续运行旧版本，`index_info` 应报告实际执行查询、持有索引的进程信息。以下为搜索预算和区间上线后，默认 C++ 条件提示构建的**字段示例**，省略既有索引规则。

~~~json
{
  "serverVersion": "0.1.0",
  "buildCommit": "adcd484dcf96",
  "buildDirty": false,
  "capabilities": {
    "guardLines": {
      "extensions": ["cc", "cpp", "cppm", "cxx", "h", "hh", "hpp", "hxx", "inc", "inl", "ipp", "ixx", "tpp"]
    },
    "search": {
      "lineRange": true,
      "expectedGeneration": true,
      "responseBytes": [4096, 8192, 16384]
    }
  }
}
~~~

| 字段 | 来源与验收 |
| --- | --- |
| `buildCommit`、`buildDirty` | 构建脚本以 CodeSearch 仓库为工作目录，在调用 Cargo 前读取 Git 提交和本地修改状态，构建后恢复原环境。明确记录已暂存、未暂存和未跟踪文件的统计口径。无法判断的字段保持 `null`，无 Git 的源码包仍可构建 |
| `generation`、`updating` | 沿用同一份索引状态。代次用于同一服务实例内的连续操作。服务重启后可能重号，构建提交也不能标识正在索引的 UE 源码版本 |
| `extensions` | 保持原意，表示当前配置允许收录的文件后缀。默认可收录 `.ush`、`.usf`，当前版本不对它们返回条件提示 |
| `capabilities.guardLines.extensions` | 与[条件扫描器后缀定义](../src/search/extensions/cpp.rs#L7)和[实际特性开关](../src/search/extensions/mod.rs#L5)共用来源，列出已启用扫描器支持且当前配置允许收录的后缀。关闭所有条件提示时返回空数组。第 6 节的扩展启用后再加入对应后缀 |
| `capabilities.search` | 由当前服务实际支持的参数和预算生成，随功能分批更新。未上线的能力不能提前宣告。`index_info` 与 `list_indexed_files` 仍使用 4 KiB |

[索引信息分页计量](../src/search/info.rs#L73)先扣固定字段，再填入能容纳的完整规则，保持 `rulesTruncated` 与 `coverageScope=global` 的语义。全局四项错误计数为零也不能说明文件被收录。例如 `Engine/Build/Build.version` 在本次精确回读中为 `not_in_index`，实际规则排除了 `build` 且扩展名不含 `version`。取版本用 [Version.h L59–61](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Launch/Resources/Version.h#L59) 即可。

<a id="navigation"></a>
## 8. P2 · 多词预览与 UE 虚拟路径

### 8.1 两个词都命中，预览只看得到一个

在 `PostProcessing.cpp` 执行 `queries=["SetEnabled(EPass::PrimaryUpscale","GetSecondaryViewRectSize()"]`，`limit=50`。[第 706 行](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessing.cpp#L706) 的原行长 253 个 UTF-8 字节，两个词分别从第 15、225 列开始。两种格式均返回 `queryIds=[1,2]`、`column=15`，220 字节的窗口中完全看不到第二个词。回读该行才能核对主视口大小和次级视口大小的比较。

补测中，原 A～F 的 704 条命中有 60 条同时命中多个词，未发现隐藏词。上面单独的长行查询返回 11 条，其中 1 条隐藏了词 2。[上一轮 World Partition 阅读](UE-WorldPartition-CodeSearch-MCP.md#L134)也遇到过同类裁剪。样本支持按需提示，尚不足以估计所有多词搜索的发生率。

**建议只加 `hiddenQueryIds`。** [匹配器](../src/search/lines.rs#L173)继续汇总整行编号，[预览](../src/search/page.rs#L145)保留裁剪前后对应的原文字节区间。第 706 行应保留 `queryIds=[1,2]`，另返回 `hiddenQueryIds=[2]`。无隐藏词时省略新增字段。[面板](../desktop/src/probe/results.rs#L106)可在原编号后显示“预览未显示词 2，可回读第 706 行”。

- 仅在多词命中行被裁剪时，按原匹配规则检查可见窗口。一个编号对应的所有有效匹配都未完整显示时，才把它列为隐藏。同一词在窗口内完整出现过一次就算可见。
- 整词判定读取原文两侧的字符，保留 ASCII 大小写折叠及 UTF-8 边界。不要在带有人造省略号的预览上直接做字符串包含判断。
- `matches` 与 [`blocks` 的每条命中](../src/search/page.rs#L204)都返回相同提示，计入响应预算。回归覆盖重复词、重叠词、跨窗口、非 ASCII 前缀、正文自带省略号及块内邻行被命中预览替换。完整匹配区间与高亮坐标留待有明确需求时再扩展。

<a id="virtual-paths"></a>
### 8.2 从着色器注册跳到真实文件

[引擎映射 L2562–2571](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Launch/Private/LaunchEngineLoop.cpp#L2562) 的 `/Engine` 由 [ShaderDir L183–189](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Core/Private/GenericPlatform/GenericPlatformProcess.cpp#L183) 指向引擎 Shaders 目录。[CompositeCore L20](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Plugins/Compositing/CompositeCore/Source/CompositeCore/Private/CompositeCoreModule.cpp#L20) 使用 `/Plugin/CompositeCore`，而 [ColorCorrectRegions L20–23](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Plugins/Experimental/ColorCorrectRegions/Source/ColorCorrectRegions/Private/ColorCorrectRegionsModule.cpp#L20) 自定义 `/ColorCorrectRegionsShaders`。[ShaderCore L2385–2401](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/RenderCore/Private/ShaderCore.cpp#L2385) 从最深父路径向上查找映射。目录名不能靠字符串统一替换。

| 从源码拿到的虚拟路径 | 在索引中核对的真实文件和命中 |
| --- | --- |
| `/Engine/Private/Nanite/NaniteExportGBuffer.usf` | [注册 L195](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/Nanite/NaniteComposition.cpp#L195) → [EmitCustomDepthStencilPS L176](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Shaders/Private/Nanite/NaniteExportGBuffer.usf#L176) |
| `/Engine/Private/SceneTexturesCommon.ush` | [include L6](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Plugins/Experimental/ColorCorrectRegions/Shaders/Private/ColorCorrectRegionsStencilMerger.usf#L6) → [CalcSceneCustomStencil L140](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Shaders/Private/SceneTexturesCommon.ush#L140) |
| `/Engine/Private/Common.ush` | [include L4](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Plugins/Compositing/CompositeCore/Shaders/Private/CompositeCoreDisplayTransform.usf#L4) → [ConvertFromDeviceZ L1092](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Shaders/Private/Common.ush#L1092) |
| `/Engine/Private/PostProcessTonemap.usf` | [注册 L526](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessTonemap.cpp#L526) → [MainPS L615](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Shaders/Private/PostProcessTonemap.usf#L615) |
| `/Engine/Public/Platform.ush` | [include L10](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Shaders/Private/Common.ush#L10) → [STENCIL_COMPONENT_SWIZZLE 默认分支 L514–516](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Shaders/Public/Platform.ush#L514) |
| `/Plugin/CompositeCore/Private/CompositeCoreDisplayTransform.usf` | [注册 L32](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Plugins/Compositing/CompositeCore/Source/CompositeCore/Private/Passes/CompositeCorePassFXAAProxy.cpp#L32) → [MainPS L42](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Plugins/Compositing/CompositeCore/Shaders/Private/CompositeCoreDisplayTransform.usf#L42) |
| `/ColorCorrectRegionsShaders/Private/ColorCorrectRegionsStencilMerger.usf` | [注册 L19](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Plugins/Experimental/ColorCorrectRegions/Source/ColorCorrectRegions/Private/ColorCorrectRegionsPostProcessMaterial.cpp#L19) → [MainPS L16](../../../../PROGRAM/SOFT/UE/UnrealEngine-Angelscript/Engine/Plugins/Experimental/ColorCorrectRegions/Shaders/Private/ColorCorrectRegionsStencilMerger.usf#L16) |

7 条虚拟路径作为 `file` 查询都返回 `scopeStatus=not_in_index`，真实路径全部为 `indexed`。现版按 `list_indexed_files(filePattern="*/文件名")` 查这 7 个样例均有唯一候选。遍历本代次 `*.ush` 和 `*.usf` 共 41 页，分别 838 和 943 个文件。按 ASCII 忽略大小写比较末段，`LightmapCommon.ush` 在 GPULightmass 与引擎里同名，`MediaShaders.usf` 在 nDisplay 与引擎里同名。

**首版只提供下一步检索参数。** 当精确 `file` 以 `/` 开头、后缀为 `.ush` 或 `.usf` 且 `scopeStatus=not_in_index` 时，保留原有状态，追加提示。以下为 `/Engine/Private/Common.ush` 未收录时的提议响应片段。

~~~json
{
  "scopeStatus": "not_in_index",
  "returnedMatches": 0,
  "hasMore": false,
  "files": [],
  "hint": {
    "kind": "possible_ue_shader_virtual_path",
    "filePattern": "**/Common.ush",
    "mappingQuery": "AddShaderSourceDirectoryMapping"
  }
}
~~~

调用方沿用已选的 `root`，把 `filePattern` 交给 `list_indexed_files`。找到候选后核对路径和代次，必要时用 `mappingQuery` 查注册位置。生成提示时仅提取文件名并转义 glob 元字符，控制整帧大小，不主动遍历索引。已收录但关键词零命中、普通相对路径未收录时都不加提示。

**若以后直接返回候选。** [现有文件枚举](../src/search/files.rs#L73)只查路径，但确认候选是否唯一仍可能遍历整个根。建议仅在显式选根时查同一快照，限制时间和字节，最多给 3～5 条相对路径，注明文件名匹配或已核实的映射依据、歧义及是否截断。未遍历完时不能宣称唯一。即便只有一个候选，也保留原始 `scopeStatus`，由调用方确认后再读。动态注册、条件加载和最深父目录映射留给后续独立 UE 扩展评估。

<a id="replay"></a>
## 9. 维护者复测

下面的 Python 3 脚本只需要标准库。它通过 stdio 启动一个独立、关闭监听的 MCP 进程，不依赖桌面面板，也不会更新项目二进制。若指定整棵引擎，会额外建立一份内存索引。复现实验时也可以只提供上述 11 个文件，保留原目录结构和根名。更换引擎提交后先重新确认函数边界。

在 CodeSearch 仓库根目录执行以下 PowerShell 可直接运行文中唯一的 Python 代码块。先阅读脚本再运行。第一条调用适用于现版，附加 `--compare` 即可同时复算第 5.3 节。最后一行供实现了第 5 节字段的候选版本使用。本报告不附带任何实验二进制。

~~~powershell
$document = Get-Content -LiteralPath '.\plan\UE-SplitScreen-Outline-CodeSearch-MCP.md' -Encoding UTF8 -Raw
$probe = [regex]::Match($document, '(?ms)^~~~python\r?\n(.*?)^~~~\r?$').Groups[1].Value
$engine = 'D:\PROGRAM\SOFT\UE\UnrealEngine-Angelscript'
$probe | python -B - '.\bin\codesearch.exe' $engine
# $probe | python -B - '.\bin\codesearch.exe' $engine --compare
# $probe | python -B - 'C:\path\to\candidate\codesearch.exe' $engine --candidate
~~~

每组依次打印组名、全文命中数、区间命中数和 `limit=50`、4 KiB 时的全文页数。`--candidate` 另打印全文与区间各三档页数，按当前进程的默认全文结果逐项断言。最后七行分别打印着色器路径、匹配行数、有提示的行数和页数。原 A～F 六组基线合计应为 `704 / 383 / 38`，七文件合计为 `1749 / 0 / 55`。开启本次着色器扩展后为 `1749 / 1191 / 63`。

`--compare` 只依赖现版接口，额外打印原 6 组和移动端 3 组的页数。每行依次为组别、条数上限、每侧上下文、全文取完、提前停翻、限定区间。后三项各按 4 / 8 / 16 KiB 排列。脚本先校验 4 KiB 全文每页边界，再输出回放估算。模型按单文件、无 `coverage` 异常且单条命中可完整放入空页的样本计量，不模拟超长单条结果的降级。`--candidate` 另用候选服务实测 A～F 和移动端 3 组的零上下文区间，不依赖回放模型。

<details>
<summary>展开复测脚本、六组查询与移动端对照</summary>

~~~python
import json, subprocess, sys
from pathlib import Path

exe, engine = map(Path, sys.argv[1:3])
candidate = "--candidate" in sys.argv
root = engine.resolve().name
renderer = "Engine/Source/Runtime/Renderer/Private/"
pp = "PostProcess/PostProcessing.cpp"
tests = [
    ("A", pp, 419, 2341, ["SubscribeToPostProcessingPass", "AfterPass", "Tonemap",
                         "CustomDepthTexture", "AddPostProcessingPasses", "PostProcessMaterialInputs"]),
    ("B", pp, 419, 2341, ["CreateViewFamilyOutput(", "OverrideOutput", "ViewFamilyOutput"]),
    ("C", "CustomDepthRendering.cpp", 217, 457, ["CustomDepth", "CustomStencil", "Nanite"]),
    ("D", "Nanite/NaniteComposition.cpp", 531, 760,
     ["CustomDepth", "CustomStencil", "IMPLEMENT_GLOBAL_SHADER"]),
    ("E", "DeferredShadingRenderer.cpp", 4240, 4349,
     ["PostProcessingInputs.", "PostProcessingInputs;", "CustomDepth"]),
    ("F", pp, 419, 2341, ["void AddDebugViewPost", "void AddPostProcessingPasses",
                         "void AddMobilePostProcessingPasses", "AddAfterPass(EPass::Tonemap",
                         "SubscribeToPostProcessingPass"]),
]
shaders = [
    "Private/SceneTexturesCommon.ush", "Public/Platform.ush",
    "Private/Nanite/NaniteExportGBuffer.usf", "Private/Nanite/NaniteDepthExport.usf",
    "Private/TemporalSuperResolution/TSRUpdateHistory.usf", "Private/Common.ush",
    "Private/PostProcessTonemap.usf"
]
p = subprocess.Popen([str(exe.resolve()), "--no-watch", "--engine-root", str(engine.resolve())],
                     stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
seq = 0
def rpc(method, **params):
    global seq
    seq += 1
    req = dict(jsonrpc="2.0", id=seq, method=method, params=params)
    p.stdin.write(json.dumps(req).encode() + b"\n")
    p.stdin.flush()
    raw = p.stdout.readline()
    msg = json.loads(raw)
    assert msg["id"] == seq and "result" in msg, msg
    return msg["result"], len(raw)

def call(name, args):
    reply, size = rpc("tools/call", name=name, arguments=args)
    data = json.loads(reply["content"][0]["text"])
    assert not reply["isError"], data
    assert size <= args.get("maxResponseBytes", 4096)
    return data

def search(file, words, limit=50, **options):
    args = dict(root=root, file=file, queries=words, **options)
    if limit is not None:
        args["limit"] = limit
    hits, ends = [], []
    while True:
        data = call("search_source", args)
        assert data["generation"] == generation and not data.get("updating")
        assert data["scopeStatus"] == "indexed"
        for part in data["files"]:
            assert (part["root"], part["path"]) == (root, file)
            hits.extend(part["matches"])
        ends.append(len(hits))
        if not data["hasMore"]:
            return hits, ends
        assert data["nextCursor"] != args.get("cursor")
        args["cursor"] = data["nextCursor"]

mobile = [("mobile-" + tag, name, 2795, 4031, words)
          for tag, name, _, _, words in tests if name == pp]

def wire(item):
    def encode(value):
        return json.dumps(value, ensure_ascii=False, separators=(",", ":"))
    return len(encode(encode(item)).encode("utf-8"))

def pack(file, hits, limit, cap):
    base = 144 + wire(dict(generation=generation, updating=True, scopeStatus="indexed",
                           returnedMatches=0, hasMore=False, files=[]))
    ends = []
    for i, hit in enumerate(hits):
        if not ends or i - first >= limit or used + wire(hit) > cap - 596:
            first = i
            used = base + wire(dict(root=root, path=file, matches=[hit]))
            ends.append(i + 1)
        else:
            used += wire(hit)
            ends[-1] = i + 1
        assert used <= cap - 596, "single hit exceeds model budget"
    return ends or [0]

def clip(hit, start, end):
    h = hit.copy()
    for key, n in [("before", h["line"] - start), ("after", end - h["line"])]:
        if key in h and n < len(h[key]):
            if n == 0:
                del h[key]
            else:
                h[key] = h[key][-n:] if key == "before" else h[key][:n]
    return h

def compare(label, rows, limit, context):
    totals = [[0, 0, 0] for _ in range(3)]
    for tag, name, start, end, words in rows:
        file = renderer + name
        hits, actual = search(file, words, limit=None if limit == 10 else limit,
                              contextLines=context)
        subset = [clip(h, start, end) for h in hits if start <= h["line"] <= end]
        for j, cap in enumerate((4096, 8192, 16384)):
            ends = pack(file, hits, limit, cap)
            if cap == 4096:
                assert ends == actual, (tag, actual, ends)
            stop = next((i for i, n in enumerate(ends, 1)
                         if n and hits[n-1]["line"] >= end), len(ends))
            totals[0][j] += len(ends)
            totals[1][j] += stop
            totals[2][j] += len(pack(file, subset, limit, cap))
    print(label, limit, context, *totals)

try:
    for log in p.stderr:
        if log.startswith(b"codesearch: ready in "):
            break
    else:
        raise RuntimeError("index startup failed")
    rpc("initialize", protocolVersion="2025-11-25", capabilities={},
        clientInfo={"name": "outline-replay", "version": "1"})
    generation = call("index_info", {"root": root})["generation"]
    if "--compare" in sys.argv:
        compare("A-F", tests, 10, 0)
        for label, rows in [("A-F", tests), ("mobile", mobile)]:
            for context in (0, 3):
                compare(label, rows, 50, context)
    for tag, name, start, end, words in tests + (mobile if candidate else []):
        path = renderer + name
        all_hits, old_ends = search(path, words)
        subset = [h for h in all_hits if start <= h["line"] <= end]
        print(tag, len(all_hits), len(subset), len(old_ends), end=" ")
        if candidate:
            for bounds, want in [({}, all_hits), (dict(startLine=start, endLine=end), subset)]:
                for cap in (4096, 8192, 16384):
                    h, ends = search(path, words, **bounds, maxResponseBytes=cap,
                                     expectedGeneration=generation)
                    assert h == want, (tag, bounds, cap)
                    print(len(ends), end=" ")
        print()
    for name in shaders:
        hits, ends = search("Engine/Shaders/" + name, ["#", "%:"])
        print(name, len(hits), sum(bool(h.get("guardLines")) for h in hits), len(ends))
finally:
    p.stdin.close()
    p.wait(timeout=15)
~~~

</details>

**复测边界。** 上述脚本用于主表冒烟检查。正式回归还要将候选版的默认结果与独立基线比较，按第 5.2 节扩展格式、上下文与协议矩阵。第 6 节的独立词法检查可复用 [lex 与 check_all L74–80](../research/guard_reference.py#L74)，将脚本中的 7 个着色器实际相对路径传入。[已有 tracked 筛选 L84](../research/guardlines.py#L84)只枚举 C++，直接运行原列表不会覆盖这 7 个文件。

<a id="rollout"></a>
## 10. 实施顺序与验收

按一名熟悉本仓库的 Rust 开发者估算，包含代码、自动化回归、协议兼容和文档更新。工时用于安排工作，尚未在正式分支实现。建议分四次提交，每次都能独立验证。第 1 批把构建信息和根名一起交付，便于确认后续测试连接到了哪份程序。

| 批次 | 实现范围 | 工时 | 合入前重点验收 |
| --- | --- | ---: | --- |
| 1 | [根名错误提示与服务信息](#discovery) | 4～7 小时 | 离线重连、切换多根、同名后缀、无 Git 构建、旧进程仍运行、关闭默认 feature。错误只列别名，规则截断和全局统计保持原语义 |
| 2 | [搜索页预算](#search) | 5～8 小时 | 省略与显式 4 KiB 等效。三档整帧不超限，改预算续页被拒，完整条件链或整组省略。对照 A～F 全文 704 条及两种协议、输出格式，联测共享桥接 |
| 3 | [精确行区间与代次](#range) | 8～14 小时 | 原 6 组返回目标 383 条，移动端 3 组返回 131 条。与同代次全文按行号筛选的结果逐项对照，邻行不越界、外围条件不丢失，过期代次与非法范围有明确错误 |
| 4 | [预览隐藏词与 UE 路径引导](#navigation) | 4～7 小时 | 两种输出和面板都提示第 706 行的词 2，重复可见词不误报。7 条虚拟路径可按提示检索，重名样例不自动选文件 |
| **合计** | **六项推荐改动** | **21～36 小时** | **前三批 17～29 小时。保留字面量搜索、结果顺序和快照一致性，无需新增常驻行号表或修改倒排索引格式** |

**单独安排着色器提示。** [第 6 节](#guards)保留为独立 P1，建议在预算与能力报告可用后单独提交。对照 16 个业务位置和 7 文件压力样本，分别记录开关前后的页数和完整条件链，再决定默认值。该项另行估时。

**暂缓项与追加成本。** 以下均未计入上表，按实际使用反馈决定是否投入。

| 可选项 | 额外估算 | 何时值得追加 |
| --- | ---: | --- |
| 独立 `list_roots` | 3～5 小时 | 无关键词、无命中时仍经常需要主动枚举根，并且客户端无法可靠展示最新 schema |
| UE 自动返回真实路径候选 | 4～8 小时 | 路径引导上线后仍频繁需要手动枚举，且在大根上能限制路径遍历成本 |
| 桌面搜索表单增加区间与预算控件 | 4～8 小时 | 需要从面板直接发起新参数请求。包含紧凑布局、输入校验、焦点和翻页状态。第 4 批已有的隐藏词显示无需等待这次改版 |
| 解析 UE 动态虚拟目录注册 | 初步原型约 3～7 人日，完整支持另估 | 必须自动解释插件配置、动态拼接与条件加载时再单独设计。当前先保留精确路径语义 |
