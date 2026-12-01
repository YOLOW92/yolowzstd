# yolowzstd

[![Crates.io](https://img.shields.io/crates/v/yolowzstd.svg)](https://crates.io/crates/yolowzstd)
[![Docs.rs](https://docs.rs/yolowzstd/badge.svg)](https://docs.rs/yolowzstd)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![CI](https://github.com/YOLOW92/yolowzstd/actions/workflows/ci.yml/badge.svg)](https://github.com/YOLOW92/yolowzstd/actions/workflows/ci.yml)

English | [简体中文](docs/README.zh-CN.md)

**Pure-Rust, hardware-accelerated Zstandard ([RFC 8878](https://datatracker.ietf.org/doc/html/rfc8878)) codec — zero runtime dependencies, audited `#![deny(unsafe_op_in_unsafe_fn)]` runtime SIMD/BMI2/NEON dispatch with portable scalar fallbacks, and built-in zero-dependency multi-core parallelism.**

Most compression libraries either wrap C `libzstd` through FFI, ship single-threaded decoders that stall on small messages, or hardcode oversized lookup tables that thrash CPU L1/L2 caches under concurrency. **`yolowzstd`** is built from first principles in pure Rust (`std` only, `edition = "2024"`, MSRV `1.89`):

- **Zero dependencies & audited hardware acceleration**: pure `std` supply chain (no C toolchain required), `#![deny(unsafe_op_in_unsafe_fn)]` with `// SAFETY:` invariants on every `unsafe` block, runtime CPU feature detection (x86-64 AVX2 / BMI1 / BMI2 / SSSE3 / SSE2 and AArch64 NEON), bit-exact portable scalar fallbacks, and Linux `PROT_NONE` guard-page zero-overread tests.
- **Zero-dependency multi-core (`with_threads(0)`)**: persistent 64 B cache-line-aligned thread pool (Karlin et al. 1994 ski-rental spin-then-park + deadlock-free `std::thread::scope` contention fallback) producing valid concatenated Zstd frames **plus** zero-zeroing direct-write parallel multi-frame decompression — reaching **2.03 GB/s** on L1 encode (beating C `libzstd` 8t/16t), **2.7×–3.0×** faster than C `libzstd` on L3/L9 multi-core encode, and **5.48–6.78 GB/s** on parallel multi-frame decode (**5.0×–5.7×** single-thread C `libzstd`).
- **Low-latency small-payload throughput**: generational hash tables (`base`/`next_base` epoch counters, zero per-call `memset`) and pooled reusable contexts achieve **3,031 MB/s** decode and **138 MB/s** encode on 64 B payloads (**1.55×** and **2.13×** faster than C `libzstd`).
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

Reuse [`Compressor`] and [`Decompressor`] to eliminate allocation overhead, and enable multi-core compression / multi-frame parallel decompression with `.with_threads(0)` (auto-detect) or an explicit worker count:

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

- **RFC 8878 Decoder (`src/dec/`, no dictionary support)**:
  - Multi-frame & skippable-frame streams, Raw / RLE / Compressed blocks (returns `Error::Unsupported` on frames requiring a dictionary), zero-zeroing direct output writes into reserved capacity.
  - Predefined, RLE, Custom, and Repeat FSE sequence tables with SWAR-packed `SCell` metadata, branchless BMI2 (`_bzhi_u64`/`shlx`/`shrx`) 64-sequence batch decoding, and unified 32 B AVX2 `vmovdqu` + SSSE3 `vpshufb` short-offset execution (`src/dec/seq.rs`).
  - 1-stream & 4-stream Huffman literals (`src/huff.rs`, `src/huff_bmi2.rs`) with zero-spill 13-GPR inline-asm BMI2 kernels (`decode_4x1_bmi2` 11-bit 5 sym/load and `decode_4x2_bmi2` 12-bit dual-symbol 4 lookups/load, Moffat & Turpin 1997) automatically gated by exact `P(l0 + l1 <= 12)` profitability, plus 4-pair batch FSE weight decoding.
  - 2× unrolled 64 B XXH64 checksum verification (`src/xxh.rs`), block-bound `Frame_Content_Size` pre-validation (blocking forged-FCS allocation DoS), and strict logical output-size bounds (`max_out`, no panics).
- **Adaptive Multi-Tier Encoder (`level <= 0` through `22`, `src/enc/`)**:
  - `level <= 0`: AVX2/NEON `is_all_byte_fast` Raw / RLE fast path.
  - `1..=4`: Generation-stamped Fast / DoubleFast hash tables (`src/lz/`) with raw-pointer safe 16 B literal wildcopy, AVX2 32 B `mlen_ptr`, single-load dual-position 5-gram probing at L1, zero-source-load `rep[0]` probing at L3, and SPRT-style high-entropy step skipping (Wald 1945).
  - `5..=11`: **Cache-line co-located SIMD RowHash** (`src/row.rs`) — 64 B `Row12` (SSE2/NEON 12-way) and 128 B `Row24` (AVX2 24-way `vpcmpeqb`/`vpmovmskb`) + `PREFETCHT0` software prefetching (Kulukundis 2017 SwissTable / Collet & Terrell 2021 Zstd 1.5 RowHash / Warren *Hacker's Delight* §6-1 SWAR fallback), paired with a 128 KiB zero-false-positive exact-tagged 4 B near-offset cache, 3 B repeat-offset probing, and rate-distortion Lazy/Lazy2 lookahead.
  - `12..=15`: Exact **BT4 suffix binary search tree** (`src/chain.rs`) with BST child-slot `PREFETCHT0` + rate-distortion lazy matching (with wide `usize` fallback for `> 4 GiB` inputs).
  - `16..=22`: **L1d-resident SoA entropy-guided optimal parser** (`src/opt/`) — exact BT4 suffix tree with node prefetch (`src/opt/bt.rs`) + 1/8-bit Q3 fixed-point online Bayesian/EMA entropy model (`src/opt/stats.rs`, Zopfli / Zstd `btultra`) + SoA chunked DP (`dp_cost: [u32; 4610]` ≈ 18.4 KiB locked in L1d, 8× lower DP clear bandwidth) with telescoping literal-length potential and Pareto-dominance single-pass relaxation.
  - **Zero-copy information-theoretic entropy backend (`src/entropy.rs`, `src/henc.rs`, `src/enc/seq_enc.rs`)**: 4-way split 8 B byte histogram, Shannon empirical entropy raw-skip lower bound, KL-divergence Repeat-tree decision, Rissanen MDL adaptive FSE accuracy, active-symbol convex minimum-KL KKT normalization (Gross 1956 / Duda 2013 ANS), `O(n)` Kraft-truncated length-limited Huffman coding (Moffat & Katajainen 1995), BMI2 bitstream emitters, and in-place block header backpatching.
  - **Persistent multi-core engine (`src/pool.rs`, `src/mt.rs`)**: 64 B cache-line-aligned persistent worker pool with ski-rental spin-then-park scheduling (Karlin et al. 1994), lock-free atomic slot distribution, and zero-zeroing direct-write parallel multi-frame decompression (`>= 2` independent frames with validated `Frame_Content_Size`, falling back cleanly to single-thread otherwise).

---

## Benchmarks (Silesia Corpus, 211.9 MB / 12 files)

Measured on **Intel Core i7-10700 @ 2.90 GHz** (8 cores / 16 threads, 15 GiB RAM, Ubuntu Linux 7.0, `rustc 1.99.0`, `lto = "fat"`, `codegen-units = 1`), compared against C `libzstd` `1.5.7` (`zstd` crate `0.14.4` with `zstdmt`), Rust wrappers/ports, and pure-Rust Zstd crates. Full per-file tables and reproduction commands are in [benchmarks/README.md](benchmarks/README.md).

### 1. Multi-Core Throughput (`auto` / `8t` / `16t`, whole-machine, Silesia 211.9 MB)

Higher is better for speed (`MB/s ↑`) and ratio (`↑`).

| Level | `yolowzstd` auto Encode | `yolowzstd` 8t / 16t Encode | `yolowzstd` Ratio | `c_libzstd` 8t / 16t Encode | `c_libzstd` Ratio | `yolowzstd` Parallel Decode (`auto` / `16t`) | `c_libzstd` Decode (1t) |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **L1** | **1,954.6 MB/s** | 1,703.1 / **2,033.7 MB/s** | 2.87x | 1,754.2 / 1,425.1 MB/s | **2.89x** | **6,440.9 / 6,529.8 MB/s** | 1,271.5 MB/s |
| **L3** | **960.3 MB/s** | **1,069.1** / 714.2 MB/s | 3.10x | 393.9 / 392.7 MB/s | **3.20x** | **5,482.9 / 5,394.7 MB/s** | 1,099.6 MB/s |
| **L9** | **263.1 MB/s** | 259.2 / **267.4 MB/s** | 3.38x | 88.4 / 88.0 MB/s | **3.58x** | **6,779.2 / 6,440.2 MB/s** | 1,192.3 MB/s |

> `c_libzstd` uses single-frame / streaming `ZSTD_decompress` (1 thread) because RFC 8878 single frames have sequential LZ77 dependencies; `yolowzstd` parallel encoding emits standard concatenated frames, allowing zero-zeroing parallel decoding when an input has `>= 2` independent frames that all declare validated `Frame_Content_Size` (otherwise falling back to single-thread).

### 2. Short Payloads (`dickens` prefixes, single-core pinned `taskset -c 4`, `MB/s ↑`)

| Payload Size | `yolowzstd` Dec | `c_libzstd` Dec | `rust-zstd` Dec | `structured` Dec | `yolowzstd` Enc (L3) | `c_libzstd` Enc (L3) | `rust-zstd` Enc (L3) | `structured` Enc (L3) |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **64 B** | **3,030.7** | 1,951.4 | 1,754.4 | 13.9 | **138.1** | 64.8 | 54.0 | 30.8 |
| **1 KiB** | 526.1 | **615.3** | 551.5 | 151.9 | 119.0 | **180.2** | 156.2 | 144.7 |
| **4 KiB** | 656.8 | **777.1** | 692.1 | 358.1 | 122.2 | **231.3** | 217.3 | 181.3 |
| **64 KiB** | 841.8 | **1,147.0** | 1,007.5 | 821.7 | 128.3 | **206.6** | 189.7 | 186.0 |

### 3. Single-Core Silesia Decode & Encode (`taskset -c 4`)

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
- Multi-core compression partitions inputs into independent concatenated frames to unlock parallel multi-frame decoding (**5.48–6.78 GB/s**) and **1.16×–3.04×** higher multi-core encode throughput over C `libzstd`, trading a modest cross-chunk window ratio gap (`3.10x` vs `3.20x` at L3, `3.38x` vs `3.58x` at L9).

---

## License

Licensed under the [MIT License](LICENSE).
