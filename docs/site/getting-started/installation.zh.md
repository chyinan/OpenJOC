!!! note "翻译说明"
    中文文档是持续维护中的翻译版本，可能会略滞后于英文文档；如有技术差异，以英文版为准。

# 安装

你可以从 crates.io 安装，也可以使用发行版压缩包，或者从仓库源代码构建 CLI。crates.io 这种方式需要 Cargo 和 Rust 1.89 或更新版本，这是工作区声明的最低支持版本。

Python 应用应使用独立的原生 wheel，而不是 CLI 或 C SDK 压缩包。

## Python 包

所需版本在 [PyPI](https://pypi.org/project/openjoc/) 发布后，使用 `python -m pip install openjoc` 安装，也可以安装项目提供的兼容 wheel。Python 包要求 Python 3.10+ 和 NumPy，内置原生解码库与两套 HRTF。PyPI 与 GitHub Release 分别发布，安装前请核对版本是否可用。平台、示例与限制详见 [Python API](../reference/python-api.md)。

## crates.io

CLI 与库 crate 使用相同的发布版本号。GitHub Release 可能早于 crate 上架，可安装版本请以 [crates.io](https://crates.io/crates/openjoc-cli) 为准。

### 安装 CLI

```sh
cargo install openjoc-cli --locked
openjoc --version
```

crates.io 上的包名是 `openjoc-cli`，安装后的命令是 `openjoc`。`openjoc --version` 输出已安装的版本号。

默认安装包含 SADIE II 的 D1/KU100 和 D2/KEMAR 两套 HRTF，双耳渲染不需要再下载 HRTF。`--locked` 使用发布包里附带的 `Cargo.lock`，也就是这个版本验证时用的依赖集合。

安装已发布的指定版本（以 0.21.1 为例），或者覆盖已有的旧版本：

```sh
cargo install openjoc-cli --version 0.21.1 --locked
cargo install openjoc-cli --locked --force
```

### 不安装内置 HRTF

```sh
cargo install openjoc-cli --locked --no-default-features
```

只有在构建需要排除这两份资源时，才关闭 `embedded-builtin-hrtf` feature。这样构建出的程序做双耳渲染时会报告缺少内置资源，必须用 `--sofa FILE` 指定本地 SimpleFreeFieldHRIR 文件；扬声器渲染不受影响。

### 添加库 crate

```sh
cargo add openjoc-api
```

`openjoc-api` 是无头会话接口，说明见 [Rust API](../reference/rust-api.md) 和 [docs.rs](https://docs.rs/openjoc-api)。它有两个可选 feature：`orientation-profile` 提供 opt-in 的 3DoF 控制路径；`allocation-profile` 打开仓库探针里的分配计时，不引入额外依赖。

CLI 依赖下列库 crate：

| crate | 用途 |
| --- | --- |
| `openjoc-api` | 无头流式会话 |
| `openjoc-eac3`、`openjoc-emdf`、`openjoc-joc`、`openjoc-oamd` | E-AC-3 语法、EMDF、JOC 载荷、OAMD 元数据 |
| `openjoc-qmf` | QMF 分析与综合 |
| `openjoc-scene`、`openjoc-render`、`openjoc-render-scene` | 场景组装、扬声器渲染器、显式 render-scene |
| `openjoc-sofa`、`openjoc-hrtf-distribution`、`openjoc-hrtf-sadie-ii-d1-ku100`、`openjoc-hrtf-sadie-ii-d2-kemar` | SOFA 读取与内置 HRTF 载荷 |
| `openjoc-container`、`openjoc-ffmpeg` | 原始 E-AC-3 与 ISO BMFF 输入、FFmpeg 桥接 |
| `openjoc-wave`、`openjoc-adm`、`openjoc-inspect`、`openjoc-bitio` | WAV 输出、ADM 导出、检查、位读取 |

工作区里并非每个成员都发布到 crates.io。`openjoc-capi`（C ABI）、`openjoc-wasm`（WebAssembly 桥接）、`gst-plugin-openjoc`（GStreamer 插件）和 `import-etsi-tables` 工具只留在仓库里，需要从源码构建：

```sh
cargo build -p openjoc-capi --release
```

如果 `cargo install` 执行成功，但 shell 找不到 `openjoc`，把 `$HOME/.cargo/bin`（Windows 上是 `%USERPROFILE%\.cargo\bin`）加入 `PATH`。

## 发行版压缩包

从 [OpenJOC 发行版页面](https://github.com/chyinan/OpenJOC/releases)下载与你的平台匹配的软件包。把它解压到自己有权限管理的目录，然后将 CLI 加入 `PATH`，或者直接使用完整路径调用。

发布工作流的目标平台是 macOS arm64、Windows x86_64 和 GNU/Linux x86_64。
普通 `openjoc-<版本>-<目标平台>` 压缩包包含 CLI 可执行文件（保留两套内置 HRTF）、文档和许可声明。
从 v0.23.0 之后的版本开始，普通包不再重复附带 C ABI 库和头文件。若要进行原生集成，
请单独下载匹配版本的 `openjoc-sdk-<版本>-<平台>` 压缩包，参见 [C ABI](../reference/c-abi.zh.md)。
既有 CLI 调用及按需使用 FFmpeg/ffprobe 的要求不变。其他生态软件包拥有各自的运行时及许可要求，请参考各包附带的快速开始说明。

## 从源代码构建

Rust 工作区使用的版本、仓库地址和最低支持 Rust 版本，都在根目录的 `Cargo.toml` 中声明。请从一份干净的代码副本开始：

```sh
cargo build -p openjoc-cli --release --locked
./target/release/openjoc --version
```

在 Windows 上运行 `target\\release\\openjoc.exe`。

要安装到指定目录：

```sh
cargo install --path crates/openjoc-cli --locked --root /path/to/prefix
```

## 容器输入所需工具

原始 E-AC-3 由 OpenJOC 的受限读取器处理。支持随机访问的普通 MP4/M4A 由仓库的容器处理流程负责，可能需要 `ffprobe` 或 `ffmpeg`。不支持随机访问的 MP4，以及分片 MP4，不属于文档规定的流式处理路径。

## Windows LAV 软件包

通过 DirectShow 播放 Windows 媒体是一个独立的可选软件包。它会在原有的 LAV 旁边安装 OpenJOC 自有筛选器，不会自动修改 PotPlayer。解压软件包后，按照 [Windows LAV / PotPlayer](../using/windows-lav-potplayer.md) 操作。

## 检查安装

```sh
openjoc --help
openjoc self-test
```

ADM 检查使用 CLI 内置的小型场景，可在任意目录运行。CLI 不链接也不测试 C ABI，所以 `C_ABI` 显示为 `NOT_APPLICABLE`。如果没有提供可选的公开 JOC 样例，依赖它的检查也会显示为 `NOT_APPLICABLE`，不代表已通过。
