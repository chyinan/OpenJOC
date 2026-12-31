!!! note "翻译说明"
    中文文档是持续维护中的翻译版本，可能会略滞后于英文文档；如有技术差异，以英文版为准。

# 无界面 Rust 流式 API

`openjoc-api` 提供当前的高级嵌入式接口。它仍是实验性的，解码器和渲染器的语义受当前能力矩阵与限制约定约束。

需要原始 EC-3 流式解码与 NumPy PCM 的 Python 应用可使用 [Python API](python-api.md)；它调用受限的 C 流式解码器，而非 Rust 的完整 AU 数据包接口。

## 生命周期

```rust
use openjoc_api::{OpenJocConfig, OpenJocPacket, OpenJocSession};

let mut session = OpenJocSession::new(OpenJocConfig::default())?;
let status = session.push_packet(OpenJocPacket {
    data: complete_access_unit,
    pts_samples: Some(0),
    discontinuity: false,
    preroll: false,
})?;
while let Some(frame) = session.receive_frame() {
    consume_interleaved_f32(frame.interleaved_f32, frame.sample_rate);
}
let _ = session.drain()?;
while let Some(frame) = session.receive_frame() {
    consume_interleaved_f32(frame.interleaved_f32, frame.sample_rate);
}
# Ok::<(), Box<dyn std::error::Error>>(())
```

一个会话只能由一个调用方串行访问。不同会话彼此独立，可以并发运行。不可变配置会被复制进会话；不存在进程全局的解码器、布局、SOFA 对象或错误缓冲区。

## 输入约定

`OpenJocPacket` 只在 `push_packet` 调用期间借用。`data` 必须是一个完整的 E-AC-3 JOC 访问单元：独立子流 0 加可选的从属子流 0。这是 JOC 元数据、Base/RB 对齐和 E-AC-3 继承机制所需的最小可靠单元。会话不会保留压缩输入缓冲区。

任意字节拆分、文件路径、MP4/Matroska 解复用，以及一次调用传入多个访问单元，有意排除在这第一版约定之外。

## 输出与布局

canonical 格式是交错的 IEEE-754 `f32`。每个 `OpenJocPcmFrame` 都拥有自己的向量，Rust 调用方可以保留它。帧会报告采样率、采样点数量、采样域 PTS、渲染模式、布局名称和有序语义声道标签。扬声器布局使用仓库的 canonical 公共预设：2.0 是 `FL, FR`，5.1 是 `FL, FR, FC, LFE, Ls, Rs`，22.2 是 canonical 的 24 声道 `FL, FR, FC, LFE1, ... , BtFR` 顺序；即使虚拟布局是多声道，双耳输出仍报告 `Left Ear, Right Ear`。

物理扬声器会话也可以使用 `SpeakerLayout::custom(...)` 和 `OpenJocConfig::with_speaker_layout(...)`。自定义布局保留调用方扬声器数组的顺序，作为 PCM/声道顺序；它会校验有限的球面几何，并把 LFE 声道排除在空间投影器之外。JSON/CLI 形式记录在[自定义扬声器布局](../using/custom-speaker-layouts.md)中；这是高级功能，不会扩大下游主机/设备的声道布局支持。

对于双耳会话，`BinauralConfig::builtin_generic("7.1.4")` 会选择默认的离线 SADIE II D1/KU100 HRTF。可以使用 `BinauralConfig::builtin(BuiltinHrtf::SadieD2Kemar, "7.1.4")` 选择 SADIE II D2/KEMAR；显式使用用户 SOFA 时，请使用 `BinauralConfig::from_sofa_bytes(...)`。严格 SOFA 校验和超出覆盖范围时拒绝的行为不变。

`output_info()` 可以在第一个数据包之前调用。直到第一个访问单元确定流格式之前，采样率都是 `None`。

## 时间、延迟、排空与跳转

PTS 使用解码后的采样域。如果第一个数据包的 PTS 是 `P`，逻辑采样点 `n` 的输出会报告 `P + n`；滤波器组或最终联动增益的延迟不会悄悄移动 PTS。如果开头的数据包没有 PTS，随后第一个提供 PTS 的数据包会通过减去已解码的输入采样点数量，确定当前片段的时间原点。此前已返回的帧仍不带时间戳；此后返回的帧（包括先前数据包的延迟 PCM）使用推导出的原点。后续提供的 PTS 必须与采样点数量的连续推进一致；省略 PTS 不会清除已有的时间锚点。原点或预期数据包 PTS 超出有符号 64 位范围时，会在解码该数据包之前拒绝输入。输出帧 PTS 无法表示时（包括排空期间），返回渲染错误，不会回绕或钳位。reset、flush 或 discontinuity 会开始新的片段。此完整 AU API 允许后补时间锚点；FFmpeg 数据包流封装仍保留更严格的[无时间戳片段约定](https://github.com/chyinan/OpenJOC/blob/master/docs/integration/FFMPEG.md#timestamps)。

扬声器输出报告 609 个采样点的延迟：577 个采样点的 QMF/Base-RB 延迟，加上受支持的 32 采样点因果扬声器阶段块延迟。

双耳输出不使用扬声器 FinalLinkedGain 阶段。使用内置 HRIR 或 48 kHz 自定义 SOFA 时，`latency_samples` 报告 577 个采样点；其他采样率的自定义 SOFA 会再加上转换滤波器的公共因果延迟。源文件的 `Data.Delay` 保留在 HRIR 中，不计入报告值。这些是公开的同步约定；Dialnorm 和离线静态归一化不会增加音频采样延迟。这样可以明确暴露可用性延迟，而不必让调用方从帧数反向推断。

- `drain()` 会刷新 QMF/重建状态以及直接 SOFA FIR 尾部；
- `flush()` 会丢弃等待中的 PCM，并重置流派生状态，但保留配置和准备好的 SOFA 数据；
- `reset()` 具有相同的可复用会话语义，是跳转或不连续边界的推荐用法；
- `discontinuity = true` 的数据包会在解码前执行流重置；
- `preroll = true` 可以用于预热解码器状态；第一版 ABI 不会自动隐藏这次预热产生的延迟帧。

输出队列有大小上限。调用方必须先接收等待中的 PCM，才能继续推送下一个数据包；否则会返回 `OpenJocStatus::OutputPending`。

## 可寻址 WAV 输出

`openjoc_wave::WaveWriter` 从底层文件或 `Cursor` 的当前字节位置开始写入，支持非零起始位置。基本格式和扩展格式的写入器均相对该起点回填大小，并在实际音频数据末尾添加所需的奇数字节填充。`finish()` 返回的底层对象定位在 WAV 末尾（包括填充）。

调用方必须拥有写入区域：区域内已有字节会被覆盖，不会插入或移动后续内容。前缀以及完整 WAV 之后已有的后缀保持不变；写入器不会截断底层对象。头部、数据写入和最终完成前都会检查偏移运算是否溢出。

## 复用静态双耳 HRTF 准备结果

当多个独立音轨使用完全相同的静态双耳配置时，Rust 调用方可以显式保留 `StaticBinauralPreparer`。它只需解析一次所选虚拟扬声器布局的 HRIR 对，之后每个会话仍拥有独立的解码器、卷积历史和时间线。普通构造函数行为不变，不会保留共享缓存。如果仅在同一音轨、同一会话内跳转或处理不连续，请使用 `reset()`。实验性的动态听音者姿态路径继续使用 `ListenerOrientationPreparer`，而非此静态准备接口。新增构造函数沿用参考屏幕默认 `None`；没有新增同时传入参考屏幕与 HRTF 准备结果的组合构造函数。

```rust
use openjoc_api::{
    BinauralConfig, OpenJocConfig, OpenJocSession, RenderMode,
    SofaLoadLimits, StaticBinauralPreparer,
};

let binaural = BinauralConfig::builtin_generic("7.1.4");
let limits = SofaLoadLimits::default();
// 由应用选择保留双耳 f64 滤波器系数的字节预算。
let prepared = StaticBinauralPreparer::new(&binaural, limits, 1024 * 1024)?;
let mut config = OpenJocConfig::default();
config.render_mode = RenderMode::Binaural;
config.binaural = Some(binaural);
let first = OpenJocSession::new_with_static_binaural_preparer(
    config.clone(), prepared.clone(), limits,
)?;
let second = OpenJocSession::new_with_static_binaural_preparer(
    config, prepared.clone(), limits,
)?;
```

克隆句柄仅共享不可变的选定布局，不共享会话 FIR 状态。调用方决定保留多少准备结果及何时释放，不存在全局缓存。使用自定义 SOFA 时，通过 `BinauralConfig::from_sofa_bytes(...)` 提供文件，并在每个会话中传入相同的已验证文件字节和完全相同的 `SofaLoadLimits`。实际内容 SHA-256、字节长度、虚拟布局、LFE 策略及目标采样率必须匹配；不匹配会明确报错，不会回退或依据路径、修改时间命中缓存。单独提供内置 `.ojhrtf` 资源时，可使用 `StaticBinauralPreparer::new_with_hrtf_asset`，仍须通过现有注册表的大小和哈希校验。

传入的字节预算与 `tap_payload_bytes()` 统计的是逻辑上的保留 f64 滤波器系数大小，不包括原始文件、源数据解析与重采样内存、当前单个 HRIR 对查询或插值的临时空间、元数据、分配器开销以及各会话的独立渲染缓冲区。预算会在保留每个选中 HRIR 对之前检查；源数据加载仍然验证全部测量并执行已有资源限制。准备本身需要 CPU 和内存：复用减少的是重复初始化开销，并非每帧 FIR 运算成本。

Rust 数据包桥接也提供 `FfmpegDecoder::with_static_binaural_preparer`，接收相同的句柄和限制。这只是新增 Rust API；C、Python、浏览器/WASM 导出及 FFmpeg 原生解码器封装均未增加自动缓存或新接口。

## 实验性听音者姿态

支持 canonical 22.2：24 声道布局中的 22 个非 LFE 虚拟声源。方向读取共用的 scene topology（包括 FL/FR 的 ±52.5°）；LFE1/LFE2 均不参与 HRIR 准备。内置 D1/D2 的 identity HRIR 与 PCM 精确匹配静态路径。已测姿态覆盖不代表任意姿态或设备延迟保证。


`OpenJocSession::new_with_listener_orientation_pull(config, pull_samples)` 显式启用设备无关的 3DoF 双耳姿态路径；默认构造函数仍是固定姿态。`pull_samples` 限定在 `1..=256`。可克隆的 `ListenerOrientationPreparer` 可放到工作线程，它为所有非 LFE 虚拟扬声器准备完整 HRIR 更新，随后在渲染调用之间提交：

```rust
use openjoc_api::{BinauralConfig, ListenerOrientation, OpenJocConfig, OpenJocSession, RenderMode};

let mut config = OpenJocConfig::default();
config.render_mode = RenderMode::Binaural;
config.binaural = Some(BinauralConfig::builtin_generic("7.1.4"));
let mut session = OpenJocSession::new_with_listener_orientation_pull(config, 128)?;
let preparer = session.listener_orientation_preparer().expect("已启用");
let epoch = session.listener_orientation_stream_epoch().expect("已启用");
let pose = ListenerOrientation::new(0.0, 0.0, 0.0, 1.0)?;
let update = preparer.prepare(pose, epoch, 1)?;
let receipt = session.apply_prepared_listener_orientation(update)
    .map_err(|failure| failure.error)?;
drop(receipt.retired_kernels); // 在实时回调之外释放或回收旧缓冲区
```

四元数是有限、尺度归一化的 `(x, y, z, w)`，表示从听音者局部坐标到场景坐标的主动旋转；坐标轴为 `+Y` 前方、`+X` 右方、`+Z` 上方。实现对固定世界声源方向应用逆旋转后查询 HRIR。序号必须在同一 stream epoch 内递增；reset 会推进 epoch，旧更新会被拒绝且保留原句柄。提交回执包含实际接受和被替代的序号以及待回收 FIR 缓冲区。

拉取模式在双耳化前最多保留一个 1,536 采样点投影 AU，每次 `receive_binaural_frame()` 最多输出配置的采样数；`pending_binaural_input_samples()` 可查询剩余队列。在两次拉取之间接受的新目标会等待尚未渲染的 PCM；若已有 240 采样点过渡正在进行，新过渡会等它结束，且最多保留一个等待目标。排空后的重建/FIR 尾部也按块输出。虚拟扬声器投影、增益、通道顺序和 FIR 系数不变；identity 姿态 PCM 精确匹配静态路径。方向覆盖不足或 HRIR 对超过资源派生上限（最高 8,192 taps）时，整次更新失败，不会截断 taps。该接口不读取传感器或控制设备，也不保证硬实时、主观听感或端到端延迟。

### 可选的参考姿态校准

独立的 Rust 辅助模块 `openjoc_api::listener_reference::ListenerReferenceController` 可以使用首个有效姿态建立参考、手动回中，或显式开启自适应回中。它不采集姿态、不持有或修改解码会话；输出的姿态仍交给上述同一 HRIR 准备、提交接口。

```rust
use openjoc_api::{
    ListenerOrientation,
    listener_reference::{
        ListenerReferenceController, ListenerReferenceMode, RecenterScope,
    },
};
use std::time::Duration;

// 示例参数，不是库/会话的默认值，也不针对任何特定设备。
let mut reference = ListenerReferenceController::new(
    ListenerReferenceMode::Adaptive {
        scope: RecenterScope::Heading,
        dwell: Duration::from_secs(3),
        time_constant: Duration::from_secs(4),
        stillness_angle: 1.0_f64.to_radians(),
    },
    Duration::from_millis(250),
)?;
let now = Duration::from_millis(100); // 使用宿主的同一单调时基
reference.set_playout_active(true, now)?;
let orientation = reference.observe(ListenerOrientation::IDENTITY, now, now)?;
// 实际播放时提供已经完成坐标映射的姿态、采集时间及当前时间。
// 将 orientation 交给现有准备接口，并附当前会话的 epoch 和序号。
```

首个接受的观测姿态被当作参考中心，不会推断真实屏幕方向。使用 `WorldLocked` 时只保持参考，不自动回中；固定姿态也可以直接使用 `ListenerOrientation`，无需经过辅助模块。手动 `request_recenter(requested_at, now)` 等待请求时刻之后匹配的新采样，拒绝陈旧或乱序采样。`orientation_at(now)` 是只读查询，校准未完成、回中待匹配或采样过期时返回 `None`，轮询不会推进回中。

姿态采集时间和观察时间必须来自宿主的同一个单调时基，不是源音频采样点、媒体时间戳或解码提前量。最大有效时长也限制稳定判断允许的采样间隔。只有实际播放活动期间，连续新鲜姿态相对稳定锚的完整三维角距离才决定自适应是否开始；Heading 仅绕场景 +Z 轴调整参考、保留参考的俯仰和侧倾，接近垂直难以确定水平航向时保持原参考；Full 沿最短弧调整完整三维参考。所有参数由调用方明确提供。运行期间可以通过 `set_mode` 显式改变策略，保留已校准参考并重新开始稳定判断。

暂停/恢复使用 `set_playout_active`。跳转或播放中断时调用 `playout_discontinuity`，并独立重置渲染会话：保留参考、等待新的有效姿态并显式恢复播放。明确更换参考或时基时，`clear_reference` 清除校准和观测。调用方负责在这些边界及手动回中时隔离旧数据和旧准备结果，仍遵守现有 epoch、序号、资源身份和释放缓冲区的契约。辅助模块不会启动工作线程、提交更新、改变 PCM 渲染或保证实时延迟，本次不新增 C ABI 或 WASM 策略接口；默认静态路径不变。

## 策略

`DrcPolicy` 直接映射到已有的 E-AC-3 `InternalBasePolicy`，支持 disabled、line、RF 和自定义 boost/cut。DRC 改变节目动态，不是最终音量或响度控制。`DownmixPolicy` 为立体声输出支持 auto、Lo/Ro 和 Lt/Rt。公共库类型不会复用 CLI 枚举。

`OpenJocConfig::dialnorm` 选择解码器/节目校准策略：`DialnormMode::Default`（校准后的默认行为）是默认值，推荐用于普通播放/解码。`Digital` 明确选择编码后的数字节目级校准。`Analog` 使用单位 Dialnorm 因子，是高级兼容/诊断策略；它不是推荐的增大音量方式，也不是母带制作模式。Dialnorm 与 `DrcPolicy` 分开；DRC 仍然处理编码的动态范围元数据。

选定的 Dialnorm 节目缩放系数，会在扬声器投影、FinalLinkedGain 或 SOFA 卷积之前，对完整解码节目只应用一次。FinalLinkedGain 是内部渲染器余量处理，不是用户的母带制作控制。`OpenJocSession` 永远不会执行文件导出峰值归一化或其他面向文件的输出变换；应用可以在收到 PCM 后自行应用最终增益策略。CLI 的 `--normalize-peak` 是独立的离线便利功能：它会在渲染器处理后应用一次静态采样峰值增益，不是 DRC、Dialnorm、限幅、压缩、LUFS 或真峰值归一化。流式 API 不会执行文件导出峰值归一化，也不会为了文件级变换暂存完整节目。

`BinauralConfig` 接受完整的内存中 SimpleFreeFieldHRIR SOFA 缓冲区、虚拟扬声器布局和明确的 LFE 策略。会话不会保留文件系统路径。公共 API 当前使用直接卷积；分区卷积留待之后的 ABI 扩展。

如果需要审计不同前端的配置是否一致，`OpenJocConfig::effective_config_descriptor()` 和 `effective_config_fingerprint()` 会公开经过归一化的会话边界字段。`trace_access_units()` 会记录每组访问单元的精确字节长度、SHA-256、采样域 PTS、采样率，以及独立/从属帧数量。

自定义布局的描述包含按输出顺序排列的声道角色，以及按标识排序的 Fixed/Named 路由向量。路由标识使用长度定界，增益使用精确的 IEEE-754 位表示。因此已有自定义布局的指纹会有意改变；普通预设配置的描述和指纹保持不变。

## 错误与状态

状态码是数值型的非错误生命周期结果：`NeedMoreInput`、`FrameAvailable`、`OutputPending` 和 `EndOfStream`。Rust 错误是带类型的 `OpenJocError` 值。C 适配器会把它们映射为数值状态码和归属于当前实例的诊断消息。

格式错误的数据包、格式变化、时间戳不连续、配置变化和渲染失败，都不会被悄悄转换成不匹配的 PCM。

## 自定义布局的传输边界 {#custom-layout-transport-boundary}

直接 Rust 会话保留任意经过验证的自定义扬声器名称和几何。FFmpeg 桥接和 C `openjoc_stream_decoder` 则要求每个名称都具有现有的 OpenJOC 到 AVChannel 映射。例如 `Ls`/`SiL` 映射为 `SL`，`Rs`/`SiR` 映射为 `SR`；不会自动接受 FFmpeg 的所有拼写。映射后的标识必须唯一，而且明确指定的 LFE/全频角色必须与对应声道一致。不支持的名称、别名冲突或角色不一致会在构造时、提交音频前被拒绝（Rust 为 `InvalidConfig`，C 流式 API 为 `OPENJOC_STATUS_INVALID_ARGUMENT`）。

可表示的自定义定义优先于预设字符串，并使用保持原顺序的 FFmpeg CUSTOM 声道，即使自定义名称与预设相同或声道数不同也是如此。PCM 顺序不变；桥接不会宣称使用预定义布局，也不会传输自定义扬声器角度。直接 C `openjoc_decoder` 仍支持 Rust 会话所允许的更通用布局。
