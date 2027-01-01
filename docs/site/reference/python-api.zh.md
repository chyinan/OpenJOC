# OpenJOC Python API

Python wheel 内置 OpenJOC 原生 C ABI 库，不需要 Cargo、独立 SDK、外部程序、FFmpeg 或编译器。NumPy 是唯一的 Python 运行时依赖。

## 安装

Python 包要求 Python 3.10 或更新版本。wheel 在 Windows x86-64、macOS Apple Silicon 与 Intel，以及基于 glibc 的 Linux x86-64（manylinux_2_28）上构建并测试。没有逐一运行测试较旧的操作系统版本；pip 会选择与操作系统及 Python 版本兼容的 wheel。

正式版本在 [PyPI](https://pypi.org/project/openjoc/) 发布后，可通过以下命令安装：

```sh
python -m pip install openjoc
```

如果使用项目提供的兼容测试 wheel，可以直接通过实际文件名安装。例如：

```sh
python -m pip install ./openjoc-0.24.1.dev0-py3-none-win_amd64.whl
```

## 快速开始

```python
import openjoc
track = openjoc.decode_file("input.ec3", layout="7.1.4")
print(track.pcm.shape, track.sample_rate, track.channel_labels)
# 对于长文件，逐帧处理，避免把完整音轨载入内存。
for frame in openjoc.iter_file("input.ec3", mode="binaural", hrtf="D2"):
    consume(frame.pcm)
```

`Decoder().feed(bytes)` 接收原始 E-AC-3 JOC 码流的任意分片，返回零个或多个帧。建议使用适中的分片（如 32 KiB），以限制调用方内存占用。文件结束时，通过 `finish()` 取出**全部**剩余帧，包括 DSP 尾部。使用上下文管理器或 `close()` 释放资源。`flush()` 则用于丢弃缓冲、待输出数据和时间戳；跳转至有效的独立帧后可以使用它重新开始。原生错误（如 NOT_JOC 和不受支持的格式）会抛出 `DecodeError`。

流式帧持有自己的 PCM 字节副本，在后续调用、重置或关闭之后仍有效；流式数组为只读。单个解码器的原生操作是串行的，调用方仍须按码流顺序提交数据。

PCM 数组使用本机字节序的 IEEE float32，形状为 `(samples_per_channel, channels)`，声道排列与返回的语义标签一致。`pts_samples` 为源采样点时间戳或 None，原始 EC3 不携带电影容器的起始偏移。对已解封装、AU 边界时间戳已知的数据，可在首个有时间戳的数据包中传入 `feed(data, pts_samples=...)`（单位为 1/48000 秒）。后续未提供时间锚点时，由原生解码器延续时间线。未标记时间的片段不能在不 flush 的情况下补加后来的时间戳。不进行重采样或降低精度。

默认配置沿用原生 SDK；示例主动选用具体扬声器布局或 D1/D2 双耳 HRTF。

## Python API

| API | 用途 |
|---|---|
| `decode_file(path, **options)` | 将完整的原始 EC3 文件解码为一个 `PcmFrame`。 |
| `iter_file(path, **options)` | 逐个返回有独立数据所有权的 `PcmFrame`。 |
| `Decoder(**options)` | 创建流式解码器，支持上下文管理器。 |
| `feed(data, *, pts_samples=None)` | 提交压缩码流，返回可用的帧。 |
| `finish()` | 结束输入，排出延迟输出。 |
| `flush()` | 丢弃待处理输入和输出，重置时间线，保留配置。 |
| `close()` | 释放原生句柄。 |
| `config_descriptor` | 读取 `Decoder` 当前的有效原生配置。 |
| `inspect()` | 返回原生实时检查快照。 |
| `classify_file(path)` | 不渲染 PCM，探测原始压缩码流。 |

`PcmFrame` 包含 `pcm`、`sample_rate`、`pts_samples`、`layout` 和
`channel_labels`。`DecodeError.status` 保存原生错误状态。

## 解码器选项与高级用法

`Decoder`、`decode_file` 和 `iter_file` 使用相同的关键字参数。未指定的设置沿用 C ABI 默认值；Python 绑定不会改变原生动态范围、混合或 HRTF 算法。

| 参数 | 可选值及默认值 |
|---|---|
| `mode` | `speaker`（默认）、`stereo`（物理双声道缩混）、`binaural` |
| `layout` | 原生预设布局名，如 5.1、7.1.4、9.1.6、22.2，默认 5.1。物理双声道模式输出布局固定为 2.0。 |
| `downmix` | `auto`（默认）、`loro`、`ltrt`，原生缩混策略 |
| `drc` | `line`（默认）、`disabled`、`rf`、`custom` |
| `drc_boost_percent`、`drc_cut_percent` | 仅在 `drc="custom"` 时使用，默认各为 100；原生 uint8 百分比范围为 0..255（0–100 通常用于衰减编码的 DRC 效果）。 |
| `dialnorm` | `default`（默认）、`digital`、`analog`，独立于 DRC |
| `validation_profile` | `auto`（默认）、`etsi_strict`、`observed_vendor_compat`，验证可能拒绝不兼容的码流。 |
| `hrtf` | 仅双耳模式：内置 `D1`/KU100（默认）或 `D2`/KEMAR |
| `virtual_layout` | 仅双耳模式：虚拟扬声器预设布局，默认沿用 `layout`。 |
| `lfe_policy` | 仅双耳模式：`exclude`（默认）、`equal_power_dual_mono` |
| `sofa` | 仅双耳模式：明确提供的非空 SOFA 文件路径或支持缓冲区协议的字节数据，执行严格原生验证。与明确指定的内置 `hrtf` 互斥。 |
| `speakers` | 仅扬声器模式：自定义 `layout` 名称及按输出顺序排列的 `Speaker` 对象序列。 |

```python
# 自定义 DRC 和严格标准验证。
pcm = openjoc.decode_file("input.ec3", layout="7.1.4", drc="custom",
                          drc_boost_percent=40, drc_cut_percent=60,
                          dialnorm="digital", validation_profile="etsi_strict").pcm

# 用户提供 HRTF，使用原生严格 SOFA 解析器和重采样。
for frame in openjoc.iter_file("input.ec3", mode="binaural", sofa="head.sofa",
                               virtual_layout="5.1", lfe_policy="equal_power_dual_mono"):
    consume(frame.pcm)

# 自定义物理输出（正前方为 0°，向左、向上为正）。
studio = [openjoc.Speaker("FR", -30, 0), openjoc.Speaker("FL", 30, 0)]
frame = openjoc.decode_file("input.ec3", layout="studio", speakers=studio)
assert frame.channel_labels == ("FR", "FL")
```

扬声器方位角、仰角范围分别为 [-180,180] 与 [-90,90] 度。角色为 `full_range`（默认）或 `lfe`。原生几何验证要求至少两个全频扬声器、最多 64 个输出，以及互不重复且合法的位置和名称。流式 ABI 还要求**受支持的传输声道标签**，并非任意名称都有效。原生解码器在创建时复制几何和 SOFA 数据，因此调用方无需保留这些缓冲区。

```python
# 快速、有界的码流分类，不渲染音频，也不验证整个文件的完整性。
print(openjoc.classify_file("input.ec3"))
with openjoc.Decoder() as decoder:
    print(decoder.config_descriptor)
    with open("input.ec3", "rb") as stream:
        frames = decoder.feed(stream.read(32768))
        print(decoder.inspect())  # 原生 live_decode_snapshot，schema v1
        # 继续提交剩余数据，文件结束时排出所有剩余帧。
```

`classify_file` 使用原生有界探测，在首次得到明确结果时停止，返回
`unknown`、`confirmed_joc`、`confirmed_non_joc` 或
`invalid_or_unsupported`，原生失败会抛出 `DecodeError`。实时检查是解码器当前的观测快照，并不证明完整元数据正确。

## 限制

本绑定不支持 MP4/M4A/MKV 自动解封装、普通 AC-3 或已解码 PCM 输入、离线完整对象轨迹或 ADM 导出，也不提供显式参考屏幕几何配置。头部追踪与四元数更新需要另行处理原生的版本化 preparer/pull 生命周期，当前未提供 Python 接口。离线 `inspect`、`export-positions`、`export-adm`、容器等高级工作流仍可使用原生 CLI。
