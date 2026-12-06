<div align="center">

# yolowzstd

**纯 Rust 硬件加速 Zstandard（[RFC 8878](https://datatracker.ietf.org/doc/html/rfc8878)）编解码库 —— 零运行时依赖，内置多核并行帧引擎。**

[**English**](../README.md) · [**简体中文**](README.zh-CN.md) · [**性能评测**](../benchmarks/README.md) · [**更新日志**](../CHANGELOG.md)

[![Crates.io](https://img.shields.io/crates/v/yolowzstd.svg)](https://crates.io/crates/yolowzstd)
[![Docs.rs](https://docs.rs/yolowzstd/badge.svg)](https://docs.rs/yolowzstd)
[![CI](https://github.com/YOLOW92/yolowzstd/actions/workflows/ci.yml/badge.svg)](https://github.com/YOLOW92/yolowzstd/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](../LICENSE)
[![Rust: 1.89+](https://img.shields.io/badge/rust-1.89%2B-orange.svg)](../Cargo.toml)

</div>

<p align="center">
  <img src="figures/hero-zstd-bench.svg" alt="yolowzstd 0.3.1 纯 Rust Zstandard 基准评测总览" width="100%">
</p>

大多数压缩库要么通过 FFI 包装 C 版 `libzstd`，要么只提供单线程解码器在小包场景卡在上下文清零上，要么分配超大哈希表在并发时把 L1/L2 缓存踩穿。**`yolowzstd`** 从协议本质、跨学科算法与现代 CPU 微架构出发，以纯 Rust（仅 `std`，`edition = "2024"`，MSRV `1.89`）构建：

- **零依赖与受审计硬件加速**：纯 `std` 供应链（无第三方运行时依赖、无需 C 工具链）；在 `#![deny(unsafe_op_in_unsafe_fn)]` 约束下将受审计的 `unsafe` 限定于 SIMD/BMI2 与热点循环内部，运行时动态探测 x86-64 AVX2 / BMI1 / BMI2（x86-64 SSE2 与 AArch64 NEON 按目标架构基线编译期启用），提供位一致可移植标量回退，并附带 Linux `PROT_NONE` 护卫页防越界读测试。
- **零依赖常驻多核并行（`with_threads(0)`）**：64 B 缓存行对齐常驻线程池（Karlin et al. 1994 滑雪租赁自旋休眠 + 争用无死锁 `std::thread::scope` 回退）产出标准合法串联 Zstd 帧，配合零清零直写并发多帧解压——Silesia 多核 L1 编码达 **2.03 GB/s**（反超 C `libzstd` 8t/16t），L3/L9 多核编码领先 C `libzstd` **2.7×–3.0×**，多帧并发解压达 **5.48–6.78 GB/s**（**5.0×–5.7×** 单核 C `libzstd`）。
- **低延迟小包吞吐**：代际戳记哈希表（`base`/`next_base` 纪元计数，无需每次 `memset` 清表）、短 Raw 块零状态快路径与可复用上下文，在 **64 B** 短载荷上单核解码达 **18,354.8 MB/s**、L3 编码达 **242.0 MB/s**，分别是 C 版 `libzstd` 的 **7.74×** 与 **3.77×**。
- **跨学科算法与微架构深度结合**：13-GPR 零溢出 BMI2 内联汇编 4 路 Huffman 解码内核（`src/huff_bmi2.rs`）、SWAR + BMI2 序列批解码与 32 B AVX2 执行引擎（`src/dec/seq.rs`）、64 B/128 B 缓存行共址 SIMD RowHash + `PREFETCHT0`（`src/row.rs`）、带子节点软预取的精确 BT4 后缀树（`src/chain.rs`、`src/opt/bt.rs`）、L1d 驻留 SoA Q3 熵引导最优解析（`src/opt/mod.rs`）与 MDL / 最小 KL 散度 KKT FSE 归一化（`src/entropy.rs`）。

---

## 快速开始

在 `Cargo.toml` 中添加：

```toml
[dependencies]
yolowzstd = "0.3"
```

### 基础一次性调用（One-shot API）

```rust
use yolowzstd::{compress, decompress};

fn main() -> Result<(), yolowzstd::Error> {
    let data = b"hello yolowzstd! ".repeat(256);
    let compressed = compress(&data, 3);
    let restored = decompress(&compressed, data.len())?;
    assert_eq!(restored, data);
    Ok(())
}
```

### 上下文复用与多核并行

复用 `Compressor` 与 `Decompressor` 可消除重复分配开销，并可通过 `.with_threads(0)`（自动探测）或指定工作线程数启用多核压缩与多帧并行解压：

```rust
use yolowzstd::{CompressOptions, Compressor, DecompressOptions, Decompressor};

fn main() -> Result<(), yolowzstd::Error> {
    let payload = b"{\"ok\":true,\"codec\":\"zstd\",\"zero_deps\":true}\n".repeat(100_000);

    let mut comp = Compressor::new();
    let copts = CompressOptions::new(3).with_threads(0); // 自动探测多核并行编码
    let z = comp.compress_with(&payload, &copts);

    let mut dec = Decompressor::new();
    let dopts = DecompressOptions::new().with_threads(0); // 多帧自动并行解码
    let out = dec.decompress_with(&z, &dopts, payload.len())?;
    assert_eq!(out, payload);
    Ok(())
}
```

---

## 架构与核心算法

<p align="center">
  <img src="figures/architecture.svg" alt="yolowzstd 0.3.1 五阶段架构图" width="100%">
</p>

- **RFC 8878 解码器（`src/dec/`，无字典支持）**：
  - 支持多帧、跳过帧、Raw / RLE / Compressed 块（含字典帧明确返回 `Error::Unsupported`），输出缓冲采用零清零指针直写。
  - 完整支持 Predefined / RLE / Custom / Repeat FSE 序列表，采用 SWAR 打包 `SCell` 元数据、无分支 BMI2（`_bzhi_u64`/`shlx`/`shrx`）64 序列批解码，以及由 AVX2+BMI2 门控的统一 32 B AVX2 `vmovdqu` + `vpshufb` 短偏移执行内核（不支持 AVX2+BMI2 的 x86-64 CPU 走标量回退，`src/dec/seq.rs`）。
  - 支持 1 流 / 4 流 Huffman（`src/huff.rs`、`src/huff_bmi2.rs`）与跨块树复用，内置 13-GPR 零栈溢出 BMI2 内联汇编解码器（11-bit 单符号 `decode_4x1_bmi2`，5 符号/次装载；12-bit 双符号 `decode_4x2_bmi2`，4 次查表/次装载，Moffat & Turpin 1997）并按树结构精确 `P(l0 + l1 <= 12)` 收益自动启停，辅以 4 对批 FSE 权重解码。
  - 2× 展开 64 B XXH64 帧尾校验（`src/xxh.rs`）、多线程并行路径中的块上下界 `Frame_Content_Size` 预扫描校验与单线程路径中的有界容量预留 + 解码后严格 `Frame_Content_Size` 校验（防伪造 FCS 巨额预分配 DoS），以及严格的 `max_out` 逻辑输出上限保护（零 panic）。
- **自适应多档编码器（`level <= 0` 至 `22`，`src/enc/`）**：
  - `level <= 0`：AVX2/NEON `is_all_byte_fast` 加速的 Raw / RLE 直通快路径。
  - `1..=4`：无清零代际 Fast / DoubleFast 哈希表（`src/lz/`，对 `> 4 GiB` 输入另有宽索引路径），融合原始指针安全 16 B 字面量 wildcopy、AVX2 32 B `mlen_ptr`、L1 单装载双位置 5-gram 探测、L3 零源访存 `rep[0]` 探测与 SPRT 思想高熵跳步（Wald 1945）。
  - `5..=11`：**缓存行共址 SIMD 行哈希（`src/row.rs`）**——64 B 单缓存行 `Row12`（SSE2/NEON 12 路）与 128 B 双缓存行 `Row24`（AVX2 24 路 `vpcmpeqb`/`vpmovmskb`，支持 SSE2/NEON/SWAR 回退）+ `PREFETCHT0` 软预取（Kulukundis 2017 SwissTable / Collet & Terrell 2021 Zstd 1.5 RowHash / Warren *Hacker's Delight* §6-1 SWAR 回退）+ 128 KiB 零误报带标签 4B 近距表 + 3B 重复偏移 + 率失真 Lazy/Lazy2 前瞻。
  - `12..=15`：精确 **BT4 后缀二叉搜索树**（`src/chain.rs`）带子节点 `PREFETCHT0` 预取 + 率失真前瞻，并对 `> 4 GiB` 输入自动切换 `usize` 宽索引（`Chain<usize>`）回退（同时覆盖 `5..=11` 与 `16..=22`；`1..=4` 另有宽索引路径）。
  - `16..=22`：**L1d 驻留 SoA 熵引导最优解析器（`src/opt/`）**——带子节点预取的精确 BT4 后缀树（`src/opt/bt.rs`）+ 1/8 bit Q3 定点在线贝叶斯平滑/EMA 熵代价模型（`src/opt/stats.rs`，Zopfli / Zstd `btultra`）+ SoA 片段 DP（`dp_cost: Vec<u32>`，4,610 项 ≈ 18.0 KiB 锁定于 L1d，清空流量降 8×）、望远镜 `LL` 势能函数与帕累托支配单次弛豫。
  - **零拷贝信息论熵编码后端（`src/entropy.rs`、`src/henc.rs`、`src/enc/seq_enc.rs`）**：4 路分体 8 B 字节直方图、Shannon 经验熵原文快跳、KL 散度 Repeat 树快判、Rissanen MDL 自适应 FSE 精度、活跃正概率 KKT 凸最小 KL 散度归一化（Gross 1956 / Duda 2013 ANS）、Moffat & Katajainen 1995 `O(n)` Kraft 截断限长 Huffman 编码、BMI2 位流直写与原位块头回填。
  - **常驻多核并行引擎（`src/pool.rs`、`src/mt.rs`）**：64 B 缓存行对齐常驻线程池（Karlin et al. 1994 滑雪租赁自旋休眠）、无锁原子槽派发与零清零直写多帧并行解压（对含 `>= 2` 个通过校验的 `Frame_Content_Size` 独立帧并行解码，否则安全回退单线程）。

---

## 基准评测（Silesia 语料库，12 个文件共 211.9 MB）

测试平台：**Intel Core i7-10700 @ 2.90 GHz**（8 核 16 线程，15 GiB 内存，Ubuntu Linux 7.0，`rustc 1.99.0`，`lto = "fat"`，`codegen-units = 1`），对比 C 版 `libzstd` `1.5.7`（`zstd` crate `0.14.4` + `zstdmt`）、Rust 封装/移植库与纯 Rust Zstd 实现。其中表 2 为 `v0.3.1` 实测，表 1 与表 3 为 `v0.3.0` 实测基线（与 `benchmarks/results/` 存档完全对应）；详细分文件数据及复现方法见 [benchmarks/README.md](../benchmarks/README.md)。

### 1. 全机多核吞吐（`auto` / `8t` / `16t`，不绑核，Silesia 211.9 MB，`v0.3.0`）

<p align="center">
  <img src="figures/multicore-bench.svg" alt="yolowzstd 多核编码与多帧并行解码基准评测" width="100%">
</p>

速度（`MB/s ↑`）和压缩率（`↑`）均越高越好。

| 等级 | `yolowzstd` auto 编码 | `yolowzstd` 8t / 16t 编码 | `yolowzstd` 压缩率 | `c_libzstd` 8t / 16t 编码 | `c_libzstd` 压缩率 | `yolowzstd` 并发解码 (`auto` / `16t`) | `c_libzstd` 解码 (1t) |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **L1** | **1,954.6 MB/s** | 1,703.1 / **2,033.7 MB/s** | 2.87x | 1,754.2 / 1,425.1 MB/s | **2.89x** | **6,440.9 / 6,529.8 MB/s** | 1,271.5 MB/s |
| **L3** | **960.3 MB/s** | **1,069.1** / 714.2 MB/s | 3.10x | 393.9 / 392.7 MB/s | **3.20x** | **5,482.9 / 5,394.7 MB/s** | 1,099.6 MB/s |
| **L9** | **263.1 MB/s** | 259.2 / **267.4 MB/s** | 3.38x | 88.4 / 88.0 MB/s | **3.58x** | **6,779.2 / 6,440.2 MB/s** | 1,192.3 MB/s |

> 说明：本多核对比中，`c_libzstd` 通过单线程 `zstd::bulk::Decompressor`（1 线程）顺序解压串联多帧流；`yolowzstd` 多核压缩写出完全兼容 RFC 8878 的串联多帧，当输入包含 `>= 2` 个独立帧且均声明了通过块边界预校验的 `Frame_Content_Size` 时，经块头预扫描定位帧边界并以零清零直写方式在帧级并发解压（否则安全回退单线程）。

### 2. 短载荷延迟吞吐（`dickens` 前缀，单核 `taskset -c 4`，`MB/s ↑`，`v0.3.1`）

<p align="center">
  <img src="figures/singlecore-short-bench.svg" alt="yolowzstd 64 B 短载荷与单核 Silesia L3 基准评测" width="100%">
</p>

| 载荷大小 | `yolowzstd` 解码 | `c_libzstd` 解码 | `rust-zstd` 解码 | `structured-zstd` 解码 | `yolowzstd` L3 编码 | `c_libzstd` L3 编码 | `rust-zstd` L3 编码 | `structured-zstd` L3 编码 |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **64 B** | **18,354.8** | 2,369.9 | 1,852.2 | 13.8 | **242.0** | 64.2 | 51.7 | 30.7 |
| **1 KiB** | 515.9 | **610.8** | 548.5 | 149.9 | 117.8 | **178.5** | 154.6 | 145.7 |
| **4 KiB** | 665.0 | **777.3** | 689.0 | 355.5 | 121.2 | **235.1** | 214.5 | 182.9 |
| **64 KiB** | 833.7 | **1,144.4** | 993.5 | 811.5 | 127.3 | **202.4** | 187.6 | 185.2 |

### 3. 单核绑核 Silesia 全集对比（`taskset -c 4`，`v0.3.0`）

| 评测项（`MB/s ↑` / 压缩率 `↑`） | `yolowzstd` | `c_libzstd` | `rust-zstd` | `zstd-pure-rs` | `structured-zstd` | `zstd-rs` | `oxiarc-zstd` | `ruzstd` |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **解码 L3 流** | **1,110.7** | 1,356.0 | 1,204.2 | 1,038.7 | 1,003.8 | 684.2 | 368.2 | 305.1 |
| **解码 L19 流** | **1,068.3** | 1,216.9 | 1,093.1 | 1,026.7 | 914.0 | 636.3 | 359.9 | 319.5 |
| **编码 L1** | 312.1 (**2.92x**) | 479.9 (`2.89x`) | 440.7 (`2.89x`) | 395.6 (`2.89x`) | 460.4 (`2.89x`) | 107.4 (`2.87x`) | 55.7 (`2.71x`) | — |
| **编码 L3** | 218.4 (`3.15x`) | 255.2 (`3.20x`) | 238.2 (`3.20x`) | 195.0 (`3.20x`) | 236.2 (`3.19x`) | 91.3 (`3.18x`) | 46.1 (`2.88x`) | — |
| **编码 L9** | 52.6 (`3.52x`) | 63.7 (`3.59x`) | 63.9 (`3.59x`) | 49.6 (`3.59x`) | 66.2 (`3.57x`) | 19.8 (`3.52x`) | 30.1 (`2.89x`) | — |

### 客观边界说明

- 单核 L3/L19 解码（`1,110.7` / `1,068.3 MB/s`）领先 `zstd-pure-rs`、`structured-zstd`、`zstd-rs`、`oxiarc-zstd` 与 `ruzstd`，达 C `libzstd` 的 **81.9% / 87.8%**（L19 距 `rust-zstd` 仅 2.3%）；在单核长流与 1–64 KiB 短包上 C `libzstd` 仍有领先。
- 当前解码器完整实现无字典 RFC 8878 核心规范（检测到非零 `Dictionary_ID`（`Dictionary_ID != 0`）将明确返回 `Error::Unsupported`）；`max_out` 严格限制解压后的逻辑输出字节总数（及并行各帧预算之和），而非进程级绝对物理 RSS 硬上限。
- 多核压缩将输入切分为独立串联帧，以解锁 **5.48–6.78 GB/s** 并发多帧解码及相对 C 版 `libzstd` **1.16×–3.02×** 的峰值多核编码吞吐优势（peak-vs-peak：L1 `1.16×` [16t vs 8t]、L3 `2.71×` [8t vs 8t]、L9 `3.02×` [16t vs 8t] / `3.04×` [16t vs 16t]），代价是跨块窗口略微影响压缩率（L3 `3.10x` vs `3.20x`，L9 `3.38x` vs `3.58x`）。

---

## `yolow*` 生态组件

全部 `yolow*` crate 均为独立维护、**MIT 许可**的纯 Rust 库（Rust 1.89+，无需原生 C 工具链），既是 [PageSift](https://github.com/YOLOW92/pagesift) 的核心依赖，也可单独集成使用：

- [`yolow64`](https://github.com/YOLOW92/yolow64) — 硬件加速 Base64 编解码库（AVX-512 / AVX2 / NEON，支持流式与多核并行）
- [`yolowzstd`](https://github.com/YOLOW92/yolowzstd) — 硬件加速 Zstandard（RFC 8878）编解码库，内置零依赖多核并行帧引擎 *（当前库）*
- [`yolowhtml`](https://github.com/YOLOW92/yolowhtml) — 零拷贝 Arena HTML5 解析器、两阶段网页正文提取与 Markdown 渲染引擎
- [`yolowpdf`](https://github.com/YOLOW92/yolowpdf) — SIMD PDF 转 Markdown 解析库与纯 Rust CUDA/CPU OCR 引擎
- [`yolowdoc`](https://github.com/YOLOW92/yolowdoc) — 纯 Rust 办公文档、电子书、压缩包、邮件与数据库转 Markdown 解析库
- [`yolowsyntax`](https://github.com/YOLOW92/yolowsyntax) — 硬件加速 tree-sitter 解析运行时与 41 种语言代码大纲提取器

---

## 许可证

采用 [MIT 许可证](../LICENSE)。
