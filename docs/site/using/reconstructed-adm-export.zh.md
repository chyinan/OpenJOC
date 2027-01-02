!!! note "翻译说明"
    中文文档是持续维护中的翻译版本，可能会略滞后于英文文档；如有技术差异，以英文版为准。

# 导出可互操作的重建 ADM BWF

OpenJOC 提供一种基于公开标准的重建方式导出，方便与其他工具互操作；同时支持在明确限制内处理压缩媒体流：

```sh
openjoc export-adm INPUT.ec3 -o OUTPUT.wav
openjoc validate-adm OUTPUT.wav
```

## 查看器只需要音频和位置时

```sh
openjoc export-reconstruction movie.ec3 -o rows.wav --positions positions.jsonl --normalize-peak=-1
```

这条命令读取原始 E-AC-3，写出普通 PCM24 RIFF/RF64 WAVE、`rows.reconstruction-report.json`，以及可选的原始位置 JSONL（或 `--positions-format csv`）。不会生成 AXML、CHNA、DBMD 或原工程的 ADM 身份。与 `export-adm` 使用相同源与衰减参数时，重建音频的 `data` 字节及时间轴相同；位置文件与 `export-positions` 相同。解码、源文件两遍一致性检查和全片峰值衰减不变；不必切成一分钟的小段。未指定衰减时仍会拒绝越界采样，不会偷偷削波。

报告中的索引从 0 起。存在独立 Base LFE 时，WAVE 通道 3 是真实 LFE，0、1、2、4、5 是静音占位，重建行从 6 开始；否则重建行从 0 开始。每个源区间分配独立的传输行，区间外用静音填充。在 `source_reconstruction_epochs` 中按源 AU/样点区间定位，再查 `epoch_carrier_bindings` 的 `wave_channel` 和 `object_index`；这是当前区间内经过解码器验证的载体关系，不是创作工程的对象编号。未解析的区间不提供映射，不能假定「通道 N 就是对象 N」。位置流自己的 `topology_epoch` 不代替音频区间索引。文件作为一组发布，已有文件默认不会覆盖。单个 WAVE 仍有固定通道数和传输布局上限；这不是无限制的 ADM 导出。

## 这个文件到底代表什么

对于明确受支持的 JOC 配置组合，OpenJOC 可以把解码后的 JOC 对象音频信号，与同一个 JOC 节目中解码得到的运动元数据对应起来。因此，生成的 ADM 对象可以带有运动轨迹。这里重建的是 JOC 数据中实际保留下来的对象场，不是原始 Atmos 创作母版。

导出时生成的名称、编号和 UID 都属于 OpenJOC；它们不是原始 DAW/Logic 工程中的轨道身份、创作对象编号、ADM 对象 UID，也不是源分轨 PCM。JOC 是有损编码，解码后的运动信息可能与源工程中的自动化轨迹不同。不支持的配置组合在尽力模式下会保持中性，严格模式则会明确拒绝导出。

## 结构正确性不等于渲染器等价

OpenJOC 重建的是解码后 JOC 对象场的 ADM 表示，目的是实现互操作。它不会恢复原始创作的 Dolby Atmos 母版，也不保证通用 ADM 渲染器与原生 JOC 最终渲染器会做出听感上完全相同的定位选择。

验证覆盖解码数据和 ADM 结构边界：对象 PCM、JOC 数据内部的对象绑定、坐标、时序、受支持的增益/状态元数据、轨道身份、容器结构以及 ADM 关系。这些检查能够证明解码场景和文件结构符合当前范围，但不能证明与原生渲染器的听感定位一致。

在至少一个真实世界的验证节目中，重建 ADM 通过适用的技术检查后仍观察到残余定位差异。这个结果与具体素材有关，不能推广到所有节目。需要与原生渲染器保持一致时，仍应以原生 JOC 播放为参考。这是重建 ADM 互操作性的已知限制，并不表示解码对象场或导出结构无效。

## 重建的动态对象

对于明确受支持的 decoded-JOC/OAMD 配置组合，OpenJOC 会按 JOC 数据内部的序号，把每个解码 JOC 对象信号与对应的解码 OAMD 运动元数据绑定：

```text
joc_ordinal = j
oamd_dynamic_ordinal = j
oamd_total_index = j + 1
```

`+1` 只是因为完整 OAMD 列表开头有一个 Base LFE；它不是对创作 ID 的查询，也不是根据 PCM 猜出来的对应关系。`ResolvedWithinCarrier` 只能说明“解码 JOC PCM ↔ 解码 OAMD”这条关系在限定范围内通过了检查；更不能据此认为原始创作对象的身份已经找回。

导出的动态对象可以保留有意义的解码后运动，但它仍是 OpenJOC 生成的对象，而不是恢复出来的源对象。JOC 可能量化元数据、重新组织对象表示、改变编号或丢弃创作信息，因此轨迹可能与 DAW 工程中的自动化轨迹不同。

## 源时间轴与节目段切换

压缩媒体采用两次有界原生解码：第一次逐 AU 验证源拓扑、对象关系、完整时间轴及实际重建数据，第二次按固定轨道计划逐段写入；发布前核对源 AU 摘要和完整计划。不会在内存保存整部影片的 PCM，不增加额外选项或为特定素材设置回退路径。

直接导出在源采样时钟上移除因果 QMF 延迟，并用真实解码尾部补足 EOF 或显式 JOC sequence-zero splice 前一段的末端。独立 Base LFE 不做 QMF 平移。新生成的连续固定拓扑诊断场景另存真实尾部及滤波器延迟，允许高精度 capture 重导时使用同一对齐逻辑；旧 capture 或不具备连续时序记录的 capture 仍原样导出提供的采样，报告为 `provided_capture_samples_unverified_alignment`，不会猜测或补造尾部。变化拓扑的完整诊断场景捕获仍不支持；直接使用压缩源 `export-adm`。

显式 splice 划分独立的源重建段。每段已验证的动态对象获得独立 ADM 运输身份，只在该段保留对应 PCM/轨迹；其它时段为精确零 PCM。首末位置仅延伸到静音运输区以满足 ADM 全程对象结构，不代表跨段对象活动或身份继承。默认尽力模式下，若标准床层段的全部非 LFE 重建及其真实尾部经实际解码证明确为零，则不为该段分配额外对象轨，仍完整保留独立 Base LFE。报告 `source_reconstruction_epochs` 明确各段源采样范围、AU 数、绑定状态、对象数量、配置及运输轨道范围；不宣称节目范围内存在统一对象身份。严格模式依旧拒绝未证明的绑定，包括零重建床层段。

无显式标记的序列间断、不支持的非零床层/ISF、非法拓扑、采样率或 LFE 存在性变化及超过原有 118 对象/128 轨限制仍明确报错。至少须有一条重建对象运输轨。已知兼容载体继续由原有逐 AU 配置判断自动选择。

## 坐标转换

OAMD 的房间坐标与 ADM 的笛卡尔坐标属于不同的公开坐标域。受支持的室内配置使用 OAMD 坐标：X 从左墙 `0` 到右墙 `1`，Y 从前墙 `0` 到后墙 `1`，Z 从地面 `-1` 到天花板 `1`。ADM 使用以中心为原点的归一化立方体：X 向右为正，Y 向前为正，Z 向上为正。

```text
ADM X = 2 × OAMD X - 1
ADM Y = 1 - 2 × OAMD Y
ADM Z = OAMD Z
```

桥接层会检查有限值以及支持的归一化输入/输出范围；不支持的坐标会被拒绝，不会被静默截断。

## 输出文件与覆盖

音频文件或相邻的 `.adm-report.json` 报告只要有一个已存在，就必须显式传入 `--overwrite`。文件名主体相同、扩展名分别为 `.wav` 和 `.bw64` 的输出会共用同一个报告路径。

未指定 `--overwrite` 时，发布过程不会替换已有目标文件。不支持硬链接的文件系统会采用独占创建目标文件后复制数据的方式；复制期间，该文件可能已经可见。

## 不支持的配置组合与两种策略

带床层、带 ISF、alternate-LFE、数量或顺序不匹配、无法识别的兼容性偏差、缺少完整 Base LFE，以及其他未经验证的配置组合，都不能进行动态绑定。尽力模式会保留中性/静态位置，并记录 `unsupported_binding_reason`；严格模式会拒绝导出。

```sh
openjoc export-adm INPUT.ec3 -o OUTPUT.wav --adm-policy best-effort
openjoc export-adm INPUT.ec3 -o OUTPUT.wav --adm-policy strict
```

ADM 中不会凭空补出声场范围、增益、发散度、声道锁定、区域，以及当前不支持的激活/停用过渡等语义。默认模式下，若 PCM24 数据超出范围，或包含 NaN、无穷大等非有限值，写入器会在有符号 24 位量化边界处拒绝写入并明确报错；它不会擅自裁剪、饱和、归一化、限幅，也不会悄悄降低音量。详见 [PCM24 余量](../compatibility/pcm24-headroom.md)。

## 显式保留超出满幅的重建轨

```sh
openjoc export-adm INPUT.ec3 -o OUTPUT.wav --normalize-peak 0
```

参数是采样峰值上限（−120 至 0 dBFS），不是响度或真峰值。它按全部重建轨和真实 Base LFE 的最大绝对采样值计算统一增益，只衰减、不放大。上限也适用于实际写入的 PCM24：若舍入会超标，就选目标以下可表示的最大幅度作为共同上限；不会逐轨归一化、削波、修改空间元数据或时间轴。非有限采样仍然报错。压缩输入在已有的完整解码预检中测峰，不增加解码遍历，也不缓存全片 PCM；显式场景使用原有内存模型。报告中可选的 `peak_attenuation` 记录目标 dBFS、PCM24 可表示的上限、输入采样峰值和线性增益；`pcm_headroom_census` 记录衰减前的运输轨采样水平：包含跨段补足的精确零，不包含经证明为零且未分配运输轨的床层重建行。

对于原始 E-AC-3 输入，也可以在同一条命令中导出源位置事件：

```sh
openjoc export-adm INPUT.ec3 -o OUTPUT.wav --normalize-peak -1 --positions positions.jsonl
```

通过 `--positions-format csv` 选择 CSV（默认 JSONL）。位置文件与单独执行
`export-positions` 的结果等价，并不表示原始对象槽位与重建 ADM 音轨之间的绑定。
该文件在现有 ADM 预检读取时生成；规划与写入所需的两次音频重建保持不变。
三个目标文件均先暂存，覆盖现有文件仍需 `--overwrite`。普通发布错误会尽力回滚，
不保证三文件崩溃原子性。授权覆盖会先备份现有目标，再以独占方式发布新文件。
不支持硬链接的文件系统（如 FAT/exFAT）需要额外整文件复制，可能占用更多时间和临时
磁盘空间。联合模式暂不支持场景或容器输入。

## 5.1 床层与工具互操作

如果存在已知的 Base LFE PCM，导出器会把它放入一个生成的、最小合法 5.1 DirectSpeakers 床层的 LFE 位置。L、R、C、Ls、Rs 是为了补齐合法传输结构而生成的静音占位声道，不是额外的创作对象内容。

生成的 ADM 可以由 Logic Pro 导入；维护者验证过的、由 Logic 创作工程重新导出的文件，也可以被 Dolby Encoding Engine 接受。但这不会让 OpenJOC 生成的文件获得 Dolby 制作来源，直接送入 DEE 仍不受支持，项目也不作此声明。完整的字段、报告和容器边界请参阅[英文原版页面](reconstructed-adm-export.md)。
