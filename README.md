<div align="center">

# yolowzstd

**Pure-Rust, hardware-accelerated Zstandard ([RFC 8878](https://datatracker.ietf.org/doc/html/rfc8878)) codec — zero runtime dependencies and built-in multi-core parallelism.**

[**English**](README.md) · [**简体中文**](docs/README.zh-CN.md) · [**Benchmarks**](benchmarks/README.md) · [**Changelog**](CHANGELOG.md)

[![Crates.io](https://img.shields.io/crates/v/yolowzstd.svg)](https://crates.io/crates/yolowzstd)
[![Docs.rs](https://docs.rs/yolowzstd/badge.svg)](https://docs.rs/yolowzstd)
[![CI](https://github.com/YOLOW92/yolowzstd/actions/workflows/ci.yml/badge.svg)](https://github.com/YOLOW92/yolowzstd/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Rust: 1.89+](https://img.shields.io/badge/rust-1.89%2B-orange.svg)](Cargo.toml)

</div>

<p align="center">
  <img src="docs/figures/hero-zstd-bench.svg" alt="yolowzstd 0.3.1 Pure-Rust Zstandard Benchmark" width="100%">
</p>

Most compression libraries either wrap C `libzstd` through FFI, ship single-threaded decoders that stall on small messages, or hardcode oversized lookup tables that thrash CPU L1/L2 caches under concurrency. **`yolowzstd`** is built from first principles in pure Rust (`std` only, `edition = "2024"`, MSRV `1.89`):

- **Zero dependencies & audited hardware acceleration**: pure `std` supply chain (no C toolchain required), audited `unsafe` confined to SIMD/BMI2/hot-loop internals under `#![deny(unsafe_op_in_unsafe_fn)]`, runtime x86-64 AVX2 / BMI1 / BMI2 feature detection (with baseline compile-time x86-64 SSE2 and AArch64 NEON paths), bit-exact portable scalar fallbacks, and Linux `PROT_NONE` guard-page zero-overread tests.
- **Zero-dependency multi-core (`with_threads(0)`)**: persistent 64 B cache-line-aligned thread pool (Karlin et al. 1994 ski-rental spin-then-park + deadlock-free `std::thread::scope` contention fallback) producing valid concatenated Zstd frames **plus** zero-zeroing direct-write parallel multi-frame decompression — reaching **2.03 GB/s** on L1 encode (beating C `libzstd` 8t/16t), **2.7×–3.0×** faster than C `libzstd` on L3/L9 multi-core encode, and **5.48–6.78 GB/s** on parallel multi-frame decode (**5.0×–5.7×** single-thread C `libzstd`).
- **Low-latency small-payload throughput**: generational hash tables (`base`/`next_base` epoch counters, zero per-call `memset`), a zero-state short raw-block fast path, and pooled reusable contexts achieve **18,354.8 MB/s** decode and **242.0 MB/s** L3 encode on 64 B payloads (**7.74×** and **3.77×** faster than C `libzstd`).
- **Cross-disciplinary algorithmic & microarchitectural design**: register-locked 13-GPR BMI2 inline-asm 4-way Huffman decoders (`src/huff_bmi2.rs`), SWAR + BMI2 batch sequence decode & 32 B AVX2 execution (`src/dec/seq.rs`), cache-line co-located `Row12`/`Row24` SIMD RowHash + `PREFETCHT0` (`src/row.rs`), exact BT4 suffix trees with child prefetch (`src/chain.rs`, `src/opt/bt.rs`), L1d-resident SoA Q3 entropy-guided DP (`src/opt/mod.rs`), and MDL / convex minimum-KL KKT FSE normalization (`src/entropy.rs`).

---

## Quick Start

Add to your `Cargo.toml`:

```toml
[dependencies]
yolowzstd = "0.3"
```

### Simple one-shot API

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

### Reusable Contexts & Multi-Core Execution

Reuse `Compressor` and `Decompressor` to eliminate allocation overhead, and enable multi-core compression / multi-frame parallel decompression with `.with_threads(0)` (auto-detect) or an explicit worker count:

```rust
use yolowzstd::{CompressOptions, Compressor, DecompressOptions, Decompressor};

fn main() -> Result<(), yolowzstd::Error> {
    let payload = b"{\"ok\":true,\"codec\":\"zstd\",\"zero_deps\":true}\n".repeat(100_000);

    let mut comp = Compressor::new();
    let copts = CompressOptions::new(3).with_threads(0); // auto multi-core
    let z = comp.compress_with(&payload, &copts);

    let mut dec = Decompressor::new();
    let dopts = DecompressOptions::new().with_threads(0); // auto parallel multi-frame decode
    let out = dec.decompress_with(&z, &dopts, payload.len())?;
    assert_eq!(out, payload);
    Ok(())
}
```

---

## Architecture & Capabilities

<p align="center">
  <img src="docs/figures/architecture.svg" alt="yolowzstd 0.3.1 5-Stage Architecture" width="100%">
</p>

- **RFC 8878 Decoder (`src/dec/`, no dictionary support)**:
  - Multi-frame & skippable-frame streams, Raw / RLE / Compressed blocks (returns `Error::Unsupported` on frames requiring a dictionary), zero-zeroing direct output writes into reserved capacity.
  - Predefined, RLE, Custom, and Repeat FSE sequence tables with SWAR-packed `SCell` metadata, branchless BMI2 (`_bzhi_u64`/`shlx`/`shrx`) 64-sequence batch decoding, and unified 32 B AVX2 `vmovdqu` + `vpshufb` short-offset execution gated on AVX2+BMI2 (x86-64 CPUs without AVX2+BMI2 use the scalar fallback, `src/dec/seq.rs`).
  - 1-stream & 4-stream Huffman literals (`src/huff.rs`, `src/huff_bmi2.rs`) with zero-spill 13-GPR inline-asm BMI2 kernels (`decode_4x1_bmi2` 11-bit 5 sym/load and `decode_4x2_bmi2` 12-bit dual-symbol 4 lookups/load, Moffat & Turpin 1997) automatically gated by exact `P(l0 + l1 <= 12)` profitability, plus 4-pair batch FSE weight decoding.
  - 2× unrolled 64 B XXH64 checksum verification (`src/xxh.rs`), block-bound `Frame_Content_Size` pre-validation in the multi-threaded parallel path and bounded capacity reservation + strict post-decode `Frame_Content_Size` verification in the single-thread path (blocking forged-FCS allocation DoS), plus strict logical output-size bounds (`max_out`, no panics).
- **Adaptive Multi-Tier Encoder (`level <= 0` through `22`, `src/enc/`)**:
  - `level <= 0`: AVX2/NEON `is_all_byte_fast` Raw / RLE fast path.
  - `1..=4`: Generation-stamped Fast / DoubleFast hash tables (`src/lz/`, with a dedicated wide-index path for `> 4 GiB` inputs) with raw-pointer safe 16 B literal wildcopy, AVX2 32 B `mlen_ptr`, single-load dual-position 5-gram probing at L1, zero-source-load `rep[0]` probing at L3, and SPRT-style high-entropy step skipping (Wald 1945).
  - `5..=11`: **Cache-line co-located SIMD RowHash** (`src/row.rs`) — 64 B `Row12` (SSE2/NEON 12-way) and 128 B `Row24` (AVX2 24-way `vpcmpeqb`/`vpmovmskb`, with SSE2/NEON/SWAR fallback) + `PREFETCHT0` software prefetching (Kulukundis 2017 SwissTable / Collet & Terrell 2021 Zstd 1.5 RowHash / Warren *Hacker's Delight* §6-1 SWAR fallback), paired with a 128 KiB zero-false-positive exact-tagged 4 B near-offset cache, 3 B repeat-offset probing, and rate-distortion Lazy/Lazy2 lookahead.
  - `12..=15`: Exact **BT4 suffix binary search tree** (`src/chain.rs`) with BST child-slot `PREFETCHT0` + rate-distortion lazy matching, plus automatic wide `usize` (`Chain<usize>`) fallback for `> 4 GiB` inputs (also covering `5..=11` and `16..=22`; `1..=4` has its own wide-index path).
  - `16..=22`: **L1d-resident SoA entropy-guided optimal parser** (`src/opt/`) — exact BT4 suffix tree with node prefetch (`src/opt/bt.rs`) + 1/8-bit Q3 fixed-point online Bayesian/EMA entropy model (`src/opt/stats.rs`, Zopfli / Zstd `btultra`) + SoA chunked DP (`dp_cost: Vec<u32>`, 4,610 entries ≈ 18.0 KiB locked in L1d, 8× lower DP clear bandwidth) with telescoping literal-length potential and Pareto-dominance single-pass relaxation.
  - **Zero-copy information-theoretic entropy backend (`src/entropy.rs`, `src/henc.rs`, `src/enc/seq_enc.rs`)**: 4-way split 8 B byte histogram, Shannon empirical entropy raw-skip lower bound, KL-divergence Repeat-tree decision, Rissanen MDL adaptive FSE accuracy, active-symbol convex minimum-KL KKT normalization (Gross 1956 / Duda 2013 ANS), `O(n)` Kraft-truncated length-limited Huffman coding (Moffat & Katajainen 1995), BMI2 bitstream emitters, and in-place block header backpatching.
  - **Persistent multi-core engine (`src/pool.rs`, `src/mt.rs`)**: 64 B cache-line-aligned persistent worker pool with ski-rental spin-then-park scheduling (Karlin et al. 1994), lock-free atomic slot distribution, and zero-zeroing direct-write parallel multi-frame decompression (`>= 2` independent frames with validated `Frame_Content_Size`, falling back cleanly to single-thread otherwise).

---

## Benchmarks (Silesia Corpus, 211.9 MB / 12 files)

Measured on **Intel Core i7-10700 @ 2.90 GHz** (8 cores / 16 threads, 15 GiB RAM, Ubuntu Linux 7.0, `rustc 1.99.0`, `lto = "fat"`, `codegen-units = 1`), compared against C `libzstd` `1.5.7` (`zstd` crate `0.14.4` with `zstdmt`), Rust wrappers/ports, and pure-Rust Zstd crates. Table 2 is measured on `v0.3.1`; Tables 1 and 3 reflect the `v0.3.0` baseline (matching the archived outputs under `benchmarks/results/`). Full per-file tables and reproduction commands are in [benchmarks/README.md](benchmarks/README.md).

### 1. Multi-Core Throughput (`auto` / `8t` / `16t`, whole-machine, Silesia 211.9 MB, `v0.3.0`)

<p align="center">
  <img src="docs/figures/multicore-bench.svg" alt="yolowzstd Multi-Core Encode & Parallel Multi-Frame Decode Benchmark" width="100%">
</p>

Higher is better for speed (`MB/s ↑`) and ratio (`↑`).

| Level | `yolowzstd` auto Encode | `yolowzstd` 8t / 16t Encode | `yolowzstd` Ratio | `c_libzstd` 8t / 16t Encode | `c_libzstd` Ratio | `yolowzstd` Parallel Decode (`auto` / `16t`) | `c_libzstd` Decode (1t) |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **L1** | **1,954.6 MB/s** | 1,703.1 / **2,033.7 MB/s** | 2.87x | 1,754.2 / 1,425.1 MB/s | **2.89x** | **6,440.9 / 6,529.8 MB/s** | 1,271.5 MB/s |
| **L3** | **960.3 MB/s** | **1,069.1** / 714.2 MB/s | 3.10x | 393.9 / 392.7 MB/s | **3.20x** | **5,482.9 / 5,394.7 MB/s** | 1,099.6 MB/s |
| **L9** | **263.1 MB/s** | 259.2 / **267.4 MB/s** | 3.38x | 88.4 / 88.0 MB/s | **3.58x** | **6,779.2 / 6,440.2 MB/s** | 1,192.3 MB/s |

> In this multi-core benchmark, `c_libzstd` decodes the concatenated multi-frame stream sequentially on 1 thread via `zstd::bulk::Decompressor`, whereas `yolowzstd` pre-scans block headers to locate frame boundaries and decodes independent frames in parallel with zero-zeroing direct writes whenever an input has `>= 2` frames declaring validated `Frame_Content_Size` (falling back cleanly to single-thread otherwise).

### 2. Short Payloads (`dickens` prefixes, single-core pinned `taskset -c 4`, `MB/s ↑`, `v0.3.1`)

<p align="center">
  <img src="docs/figures/singlecore-short-bench.svg" alt="yolowzstd 64 B Short Payloads & Single-Core Silesia L3 Benchmark" width="100%">
</p>

| Payload Size | `yolowzstd` Dec | `c_libzstd` Dec | `rust-zstd` Dec | `structured-zstd` Dec | `yolowzstd` Enc (L3) | `c_libzstd` Enc (L3) | `rust-zstd` Enc (L3) | `structured-zstd` Enc (L3) |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **64 B** | **18,354.8** | 2,369.9 | 1,852.2 | 13.8 | **242.0** | 64.2 | 51.7 | 30.7 |
| **1 KiB** | 515.9 | **610.8** | 548.5 | 149.9 | 117.8 | **178.5** | 154.6 | 145.7 |
| **4 KiB** | 665.0 | **777.3** | 689.0 | 355.5 | 121.2 | **235.1** | 214.5 | 182.9 |
| **64 KiB** | 833.7 | **1,144.4** | 993.5 | 811.5 | 127.3 | **202.4** | 187.6 | 185.2 |

### 3. Single-Core Silesia Decode & Encode (`taskset -c 4`, `v0.3.0`)

| Workload (`MB/s ↑` / Ratio `↑`) | `yolowzstd` | `c_libzstd` | `rust-zstd` | `zstd-pure-rs` | `structured-zstd` | `zstd-rs` | `oxiarc-zstd` | `ruzstd` |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Decode L3 streams** | **1,110.7** | 1,356.0 | 1,204.2 | 1,038.7 | 1,003.8 | 684.2 | 368.2 | 305.1 |
| **Decode L19 streams** | **1,068.3** | 1,216.9 | 1,093.1 | 1,026.7 | 914.0 | 636.3 | 359.9 | 319.5 |
| **Encode L1** | 312.1 (**2.92x**) | 479.9 (`2.89x`) | 440.7 (`2.89x`) | 395.6 (`2.89x`) | 460.4 (`2.89x`) | 107.4 (`2.87x`) | 55.7 (`2.71x`) | — |
| **Encode L3** | 218.4 (`3.15x`) | 255.2 (`3.20x`) | 238.2 (`3.20x`) | 195.0 (`3.20x`) | 236.2 (`3.19x`) | 91.3 (`3.18x`) | 46.1 (`2.88x`) | — |
| **Encode L9** | 52.6 (`3.52x`) | 63.7 (`3.59x`) | 63.9 (`3.59x`) | 49.6 (`3.59x`) | 66.2 (`3.57x`) | 19.8 (`3.52x`) | 30.1 (`2.89x`) | — |

### Honest Tradeoffs

- Single-core L3/L19 decoding (`1,110.7` / `1,068.3 MB/s`) surpasses `zstd-pure-rs`, `structured-zstd`, `zstd-rs`, `oxiarc-zstd`, and `ruzstd` and reaches **81.9% / 87.8%** of C `libzstd` (within 2.3% of `rust-zstd` on L19), while C `libzstd` remains faster on single-core long streams and 1–64 KiB short payloads.
- Dictionary-compressed frames (`Dictionary_ID != 0`) are not supported yet and return `Error::Unsupported`. `max_out` enforces the logical decoded output byte ceiling (and combined multi-frame budgets), rather than capping process-wide physical RSS.
- Multi-core compression partitions inputs into independent concatenated frames to unlock parallel multi-frame decoding (**5.48–6.78 GB/s**) and **1.16×–3.02×** higher peak multi-core encode throughput over C `libzstd` (peak-vs-peak: L1 `1.16×` [16t vs 8t], L3 `2.71×` [8t vs 8t], L9 `3.02×` [16t vs 8t] / `3.04×` [16t vs 16t]), trading a modest cross-chunk window ratio gap (`3.10x` vs `3.20x` at L3, `3.38x` vs `3.58x` at L9).

---

## `yolow*` Ecosystem

All `yolow*` crates are independent, MIT-licensed pure-Rust libraries (Rust 1.89+, zero C toolchain dependencies) that power [PageSift](https://github.com/YOLOW92/pagesift) and can be used standalone:

- [`yolow64`](https://github.com/YOLOW92/yolow64) — SIMD/assembly Base64 codec (AVX-512 / AVX2 / NEON, streaming & parallel)
- [`yolowzstd`](https://github.com/YOLOW92/yolowzstd) — Hardware-accelerated Zstandard (RFC 8878) codec with multi-core parallel frames *(this crate)*
- [`yolowhtml`](https://github.com/YOLOW92/yolowhtml) — Zero-copy Arena HTML5 parser, two-stage main-content extractor & Markdown engine
- [`yolowpdf`](https://github.com/YOLOW92/yolowpdf) — SIMD PDF-to-Markdown library & pure-Rust CUDA/CPU OCR engine
- [`yolowdoc`](https://github.com/YOLOW92/yolowdoc) — Pure-Rust Office, e-book, archive, email & database document-to-Markdown parsers
- [`yolowsyntax`](https://github.com/YOLOW92/yolowsyntax) — Hardware-accelerated tree-sitter runtime & 41-language code outline extractor

---

## License

Licensed under the [MIT License](LICENSE).
