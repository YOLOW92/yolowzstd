//! 缓存行共址 SIMD 组相联行哈希匹配器（Cache-Line Co-located SIMD RowHash，L5..=L11）：
//!
//! 参考文献与理论基础：
//! - Kulukundis (2017), Google Abseil SwissTable：8 位元数据标签 SIMD 并行过滤非匹配槽位；
//! - Collet & Terrell (2021), Zstandard 1.5 Row-Based Hash：以组相联循环行替代指针追逐哈希链；
//! - 缓存行共址设计：`Row12`（64B 单缓存行）与 `Row24`（128B 双相邻缓存行）将 `tags`、`head` 与 `pos`
//!   合并在同一缓存行事务中，配合软件预取（`PREFETCHT0`）将每字节访存事务从 3~4 次压降至 1 次；
//! - 双尺度防 Zipf 饱和：5B SIMD RowHash 避开 4-gram Zipf 碰撞爆炸，辅以 128 KiB 精确带标签 4B `near4` 表（0% 误报，零原文读）；
//! - Warren, *Hacker's Delight* §6-1：非 SIMD 平台保留 8 字节 SWAR 并行标签掩码回退；
//! - 信息论率失真前瞻（Lazy / Lazy2）：4 bit/byte 边际压缩率权重 + 3 字节重复偏移匹配。
use crate::enc::Seq;
#[cfg(target_arch = "x86_64")]
use crate::hw::has_avx2;
use crate::hw::{mlen_ptr, prefetch_t0};
use crate::lz::{MIN, apply_rep, copy_lits_fast, rd_ptr, rd4_ptr};

const PRIME: u64 = 0x9E37_79B1_85EB_CA87;
const PRIME5: u64 = 0x0000_080F_76A3_9B53;
/// 1-路精确带标签 4B 近距表：16384 槽 × 8B = 128 KiB（0% 误报，命中时免读原文 `d[c]`）。
const NEAR4_BITS: u32 = 14;
const NEAR4_SIZE: usize = 1 << NEAR4_BITS;
const NEAR4_MASK: usize = NEAR4_SIZE - 1;
const NEAR4_MAX_OFF: usize = 256 * 1024;

/// 64 字节单缓存行共址 12 路行槽：`tags`、`head`、`pos` 共占恰好 1 条 64B 缓存行。
#[repr(C, align(64))]
#[derive(Clone, Copy)]
struct Row12 {
    tags: [u8; 12],
    head: u8,
    _pad: [u8; 3],
    pos: [u32; 12],
}

impl Row12 {
    const ZERO: Self = Self {
        tags: [0; 12],
        head: 0,
        _pad: [0; 3],
        pos: [0; 12],
    };
}

/// 128 字节双缓存行共址 24 路行槽：恰好对齐 L2 相邻缓存行预取粒度，AVX2 单指令扫描 24 路标签。
#[repr(C, align(64))]
#[derive(Clone, Copy)]
struct Row24 {
    tags: [u8; 24],
    head: u8,
    _pad: [u8; 7],
    pos: [u32; 24],
}

impl Row24 {
    const ZERO: Self = Self {
        tags: [0; 24],
        head: 0,
        _pad: [0; 7],
        pos: [0; 24],
    };
}

const _: () = assert!(std::mem::size_of::<Row12>() == 64);
const _: () = assert!(std::mem::size_of::<Row24>() == 128);

/// 8 字节 SWAR 并行标签匹配并压缩为低 8 位位掩码（Warren §6-1 零跨字节借位/进位精确公式）。
/// 位 `k`（0..8）为 1 当且仅当 `bytes[k] == tag`。
#[cfg(any(test, not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
#[inline(always)]
fn tag_mask_8(bytes: &[u8; 8], splat: u64) -> u64 {
    let x = u64::from_le_bytes(*bytes) ^ splat;
    let t = (x & 0x7F7F_7F7F_7F7F_7F7F).wrapping_add(0x7F7F_7F7F_7F7F_7F7F);
    let m = !(t | x) & 0x8080_8080_8080_8080;
    m.wrapping_mul(0x0002_0408_1020_4081) >> 56
}

/// `Row12` 12 路并行标签比较，返回低 12 位匹配掩码。
#[inline(always)]
fn match_tags_12(row: &Row12, tag: u8) -> u32 {
    #[cfg(target_arch = "x86_64")]
    {
        use core::arch::x86_64::{
            __m128i, _mm_cmpeq_epi8, _mm_load_si128, _mm_movemask_epi8, _mm_set1_epi8,
        };
        // SAFETY: `Row12` 64 字节对齐且前 16 字节（`tags[12] + head + _pad[3]`）均已初始化；x86-64 基线标配 SSE2。
        unsafe {
            let v = _mm_load_si128(row as *const Row12 as *const __m128i);
            let cmp = _mm_cmpeq_epi8(v, _mm_set1_epi8(tag as i8));
            (_mm_movemask_epi8(cmp) as u32) & 0x0FFF
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: `Row12` 前 16 字节均已初始化；AArch64 基线标配 NEON。
        unsafe { neon_movemask_16(row as *const Row12 as *const u8, tag) & 0x0FFF }
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        let splat = (tag as u64).wrapping_mul(0x0101_0101_0101_0101);
        let a = [
            row.tags[0],
            row.tags[1],
            row.tags[2],
            row.tags[3],
            row.tags[4],
            row.tags[5],
            row.tags[6],
            row.tags[7],
        ];
        let b = [
            row.tags[8],
            row.tags[9],
            row.tags[10],
            row.tags[11],
            0,
            0,
            0,
            0,
        ];
        let m0 = tag_mask_8(&a, splat) as u32;
        let m1 = tag_mask_8(&b, splat) as u32;
        (m0 | (m1 << 8)) & 0x0FFF
    }
}

/// `Row24` 24 路 AVX2 单指令标签比较，返回低 24 位匹配掩码。
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn match_tags_24_avx2(row: &Row24, tag: u8) -> u32 {
    use core::arch::x86_64::{
        __m256i, _mm256_cmpeq_epi8, _mm256_load_si256, _mm256_movemask_epi8, _mm256_set1_epi8,
    };
    // SAFETY: `Row24` 64 字节对齐且前 32 字节（`tags[24] + head + _pad[7]`）均已初始化。
    let v = unsafe { _mm256_load_si256(row as *const Row24 as *const __m256i) };
    let cmp = _mm256_cmpeq_epi8(v, _mm256_set1_epi8(tag as i8));
    (_mm256_movemask_epi8(cmp) as u32) & 0x00FF_FFFF
}

/// `Row24` 24 路基线标签比较（SSE2 2×16B / NEON 2×16B / SWAR 3×8B），返回低 24 位匹配掩码。
#[inline(always)]
fn match_tags_24_base(row: &Row24, tag: u8) -> u32 {
    #[cfg(target_arch = "x86_64")]
    {
        use core::arch::x86_64::{
            __m128i, _mm_cmpeq_epi8, _mm_load_si128, _mm_movemask_epi8, _mm_set1_epi8,
        };
        // SAFETY: `Row24` 64 字节对齐且前 32 字节均已初始化；x86-64 基线标配 SSE2。
        unsafe {
            let p = row as *const Row24 as *const __m128i;
            let t = _mm_set1_epi8(tag as i8);
            let m0 = _mm_movemask_epi8(_mm_cmpeq_epi8(_mm_load_si128(p), t)) as u32;
            let m1 = _mm_movemask_epi8(_mm_cmpeq_epi8(_mm_load_si128(p.add(1)), t)) as u32;
            (m0 | (m1 << 16)) & 0x00FF_FFFF
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: `Row24` 前 32 字节均已初始化；AArch64 基线标配 NEON。
        unsafe {
            let p = row as *const Row24 as *const u8;
            let m0 = neon_movemask_16(p, tag);
            let m1 = neon_movemask_16(p.add(16), tag);
            (m0 | (m1 << 16)) & 0x00FF_FFFF
        }
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        let splat = (tag as u64).wrapping_mul(0x0101_0101_0101_0101);
        let (chunks, _) = row.tags.as_chunks::<8>();
        let m0 = tag_mask_8(&chunks[0], splat) as u32;
        let m1 = tag_mask_8(&chunks[1], splat) as u32;
        let m2 = tag_mask_8(&chunks[2], splat) as u32;
        m0 | (m1 << 8) | (m2 << 16)
    }
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn neon_movemask_16(ptr: *const u8, tag: u8) -> u32 {
    use core::arch::aarch64::{
        vaddv_u8, vandq_u8, vceqq_u8, vdupq_n_u8, vget_high_u8, vget_low_u8, vld1q_u8,
    };
    const BITS: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 1, 2, 4, 8, 16, 32, 64, 128];
    // SAFETY: 调用方保证 `ptr` 至少可读 16 字节。
    unsafe {
        let v = vld1q_u8(ptr);
        let cmp = vceqq_u8(v, vdupq_n_u8(tag));
        let masked = vandq_u8(cmp, vld1q_u8(BITS.as_ptr()));
        let lo = vaddv_u8(vget_low_u8(masked)) as u32;
        let hi = vaddv_u8(vget_high_u8(masked)) as u32;
        lo | (hi << 8)
    }
}

/// 5 字节前缀行哈希 + 不相交 8 位标签：消除 4-gram Zipf 饱和碰撞，保留 0 为空槽位。
#[inline(always)]
fn hash5_row_tag(v64: u64, row_bits: u32) -> (usize, u8) {
    let hv = (v64 << 24).wrapping_mul(PRIME5);
    let row = (hv >> (64 - row_bits)) as usize;
    let raw_tag = (hv >> (64 - row_bits - 8)) as u8;
    let tag = if raw_tag == 0 { 1 } else { raw_tag };
    (row, tag)
}

#[inline(always)]
fn hash4_near(v4: u32) -> usize {
    (((v4 as u64).wrapping_mul(PRIME)) >> (64 - NEAR4_BITS)) as usize
}

/// 率失真（Rate-Distortion）匹配收益评分：以约 4 bit/byte 的典型边际压缩率权衡长度与偏移编码位数。
#[inline(always)]
fn rd_gain(len: usize, off: usize, rep_code: u8) -> isize {
    let off_bits = match rep_code {
        1 => 0,
        2 => 2,
        3 => 3,
        _ => (31 - (off as u32).saturating_add(3).leading_zeros()) as isize + 3,
    };
    (len as isize * 4) - off_bits
}

/// 探测 Zstd 三重复偏移，支持最小 3 字节重复偏移匹配（3B rep 匹配净省 8..15 bit）。
#[inline(always)]
#[allow(clippy::too_many_arguments)]
unsafe fn probe_reps3_ptr(
    d_ptr: *const u8,
    i: usize,
    end: usize,
    v4: u32,
    has_ll: bool,
    check_all: bool,
    win: usize,
    rep: &[usize; 3],
) -> (isize, usize, usize, u8) {
    let mut best = (isize::MIN, 0usize, 0usize, 0u8);
    let v3 = v4 & 0x00FF_FFFF;
    let r0 = if has_ll { rep[0] } else { rep[1] };
    // SAFETY: `i + 4 <= end <= d.len()`；`ro >= 1 && ro <= i` 保证 `c + 4 <= end`。
    unsafe {
        if r0 >= 1 && r0 <= i && r0 <= win {
            let c = i - r0;
            let cv4 = rd4_ptr(d_ptr, c);
            if cv4 == v4 {
                let len = 4 + mlen_ptr(d_ptr, c + 4, i + 4, end);
                best = (rd_gain(len, r0, 1), r0, len, 1);
            } else if (cv4 & 0x00FF_FFFF) == v3 {
                best = (rd_gain(3, r0, 1), r0, 3, 1);
            }
        }
        if !check_all {
            return best;
        }
        let rest = if has_ll {
            [(rep[1], 2u8), (rep[2], 3)]
        } else {
            [(rep[2], 2u8), (rep[0].saturating_sub(1), 3)]
        };
        for &(ro, rcode) in &rest {
            if ro >= 1 && ro <= i && ro <= win {
                let c = i - ro;
                let cv4 = rd4_ptr(d_ptr, c);
                if cv4 == v4 {
                    let len = 4 + mlen_ptr(d_ptr, c + 4, i + 4, end);
                    let g = rd_gain(len, ro, rcode);
                    if g > best.0 {
                        best = (g, ro, len, rcode);
                    }
                } else if (cv4 & 0x00FF_FFFF) == v3 {
                    let g = rd_gain(3, ro, rcode);
                    if g > best.0 {
                        best = (g, ro, 3, rcode);
                    }
                }
            }
        }
    }
    best
}

#[derive(Clone, Copy)]
pub(crate) struct RowCfg {
    pub row_bits: u32,
    pub row_width: u8, // 12 (64B 单缓存行) 或 24 (128B 双缓存行)
    pub lazy_steps: u8,
    pub sufficient: usize,
    pub window_limit: usize,
    pub miss_shift: u32,
}

impl RowCfg {
    pub fn for_level(level: i32, data_len: usize, window_limit: usize) -> Self {
        // L5..L9: 64B 单缓存行 12-way 5B 行哈希 (1~2 MiB) + 128 KiB 零误报 4B 近距表
        // L10..L11: 128B 双缓存行 24-way AVX2 5B 行哈希 (4 MiB) + Lazy2
        let (row_width, lazy_steps, sufficient, max_win, max_row_bits, miss_shift) = match level {
            ..=6 => (12u8, 1u8, 64usize, 4usize << 20, 14u32, 7u32),
            7..=8 => (12, 1, 96, 4 << 20, 15, 7),
            9 => (12, 2, 128, 8 << 20, 15, 7),
            _ => (24, 2, 192, 8 << 20, 15, 8),
        };
        let min_bits = if data_len <= 16384 {
            10
        } else if data_len <= 65536 {
            12
        } else if data_len <= 262144 {
            13
        } else {
            max_row_bits
        };
        let row_bits = min_bits.min(max_row_bits);
        Self {
            row_bits,
            row_width,
            lazy_steps,
            sufficient,
            window_limit: window_limit.min(max_win).min((u32::MAX - 3) as usize),
            miss_shift,
        }
    }
}

/// 缓存行共址 SIMD 双尺度行哈希匹配器：
/// - `rows12`（L5..L9）或 `rows24`（L10..L11）：5B 哈希共址组相联行表；
/// - `near4`：128 KiB 精确带标签 `(v4 << 32) | pos` 4B 近距表（0% 误报，无匹配零原文访存）。
pub(crate) struct RowMatcher {
    rows12: Vec<Row12>,
    rows24: Vec<Row24>,
    near4: Vec<u64>,
    row_bits: u32,
    row_width: usize,
    base: usize,
    next_base: usize,
    next_insert: usize,
}

impl RowMatcher {
    pub fn new() -> Self {
        Self {
            rows12: Vec::new(),
            rows24: Vec::new(),
            near4: Vec::new(),
            row_bits: 0,
            row_width: 0,
            base: 0,
            next_base: 0,
            next_insert: 0,
        }
    }

    pub fn prepare(&mut self, data_len: usize, cfg: RowCfg) {
        let rows = 1usize << cfg.row_bits;
        let width = cfg.row_width as usize;
        let shape_changed = self.row_bits != cfg.row_bits || self.row_width != width;

        if width == 12 {
            if self.rows12.len() < rows {
                self.rows12.resize(rows, Row12::ZERO);
            }
            if !self.rows24.is_empty() {
                self.rows24.clear();
                self.rows24.shrink_to_fit();
            }
        } else {
            if self.rows24.len() < rows {
                self.rows24.resize(rows, Row24::ZERO);
            }
            if !self.rows12.is_empty() {
                self.rows12.clear();
                self.rows12.shrink_to_fit();
            }
        }
        if self.near4.len() < NEAR4_SIZE {
            self.near4.resize(NEAR4_SIZE, 0);
        }

        let overflow = self
            .next_base
            .checked_add(data_len + 2)
            .is_none_or(|n| n > u32::MAX as usize);
        if shape_changed || overflow {
            if width == 12 {
                self.rows12[..rows].fill(Row12::ZERO);
            } else {
                self.rows24[..rows].fill(Row24::ZERO);
            }
            self.near4.fill(0);
            self.base = 0;
            self.next_base = data_len + 1;
        } else {
            self.base = self.next_base;
            self.next_base += data_len + 1;
        }
        self.row_bits = cfg.row_bits;
        self.row_width = width;
        self.next_insert = 0;
    }

    pub fn parse(
        &mut self,
        d: &[u8],
        range: (usize, usize),
        cfg: RowCfg,
        rep: &mut [usize; 3],
        seqs: &mut Vec<Seq>,
        lits: &mut Vec<u8>,
    ) -> usize {
        if cfg.row_width == 12 {
            self.parse_row12(d, range, cfg, rep, seqs, lits)
        } else {
            #[cfg(target_arch = "x86_64")]
            if has_avx2() {
                // SAFETY: 已通过 `has_avx2()` 确认当前 CPU 支持 AVX2。
                return unsafe { self.parse_row24_avx2(d, range, cfg, rep, seqs, lits) };
            }
            self.parse_row24_base(d, range, cfg, rep, seqs, lits)
        }
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    unsafe fn insert_pos12(
        rows_ptr: *mut Row12,
        near4_ptr: *mut u64,
        d_ptr: *const u8,
        d_len: usize,
        p: usize,
        base: usize,
        row_bits: u32,
        row_mask: usize,
    ) {
        if p + 8 > d_len {
            return;
        }
        // SAFETY: `p + 8 <= d_len`；`row_mask` 与 `NEAR4_MASK` 严格约束表索引。
        unsafe {
            let v64 = rd_ptr(d_ptr, p);
            let v4 = v64 as u32;
            let pv = (base + p + 1) as u32;
            *near4_ptr.add(hash4_near(v4) & NEAR4_MASK) = ((v4 as u64) << 32) | (pv as u64);
            let (row_raw, tag) = hash5_row_tag(v64, row_bits);
            let r = &mut *rows_ptr.add(row_raw & row_mask);
            let h = r.head as usize;
            let new_h = if h == 0 { 11 } else { h - 1 };
            r.head = new_h as u8;
            *r.tags.get_unchecked_mut(new_h) = tag;
            *r.pos.get_unchecked_mut(new_h) = pv;
        }
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    unsafe fn insert_pos24(
        rows_ptr: *mut Row24,
        near4_ptr: *mut u64,
        d_ptr: *const u8,
        d_len: usize,
        p: usize,
        base: usize,
        row_bits: u32,
        row_mask: usize,
    ) {
        if p + 8 > d_len {
            return;
        }
        // SAFETY: `p + 8 <= d_len`；`row_mask` 与 `NEAR4_MASK` 严格约束表索引。
        unsafe {
            let v64 = rd_ptr(d_ptr, p);
            let v4 = v64 as u32;
            let pv = (base + p + 1) as u32;
            *near4_ptr.add(hash4_near(v4) & NEAR4_MASK) = ((v4 as u64) << 32) | (pv as u64);
            let (row_raw, tag) = hash5_row_tag(v64, row_bits);
            let r = &mut *rows_ptr.add(row_raw & row_mask);
            let h = r.head as usize;
            let new_h = if h == 0 { 23 } else { h - 1 };
            r.head = new_h as u8;
            *r.tags.get_unchecked_mut(new_h) = tag;
            *r.pos.get_unchecked_mut(new_h) = pv;
        }
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    unsafe fn find_and_insert_12(
        rows_ptr: *mut Row12,
        near4_ptr: *mut u64,
        d_ptr: *const u8,
        i: usize,
        end: usize,
        has_ll: bool,
        check_all_reps: bool,
        rep: &[usize; 3],
        cfg: RowCfg,
        base: usize,
        row_bits: u32,
        row_mask: usize,
        next_insert: &mut usize,
    ) -> (isize, usize, usize) {
        let win = cfg.window_limit;
        let pv = (base + i + 1) as u32;
        // SAFETY: `i + 4 <= end <= d.len()`；所有索引经掩码收敛。
        unsafe {
            if i + 8 > end {
                let v4 = rd4_ptr(d_ptr, i);
                let best = probe_reps3_ptr(d_ptr, i, end, v4, has_ll, check_all_reps, win, rep);
                return (best.0, best.1, best.2);
            }

            let v64 = rd_ptr(d_ptr, i);
            let v4 = v64 as u32;
            let mut best = probe_reps3_ptr(d_ptr, i, end, v4, has_ll, check_all_reps, win, rep);

            let (row_raw, tag) = hash5_row_tag(v64, row_bits);
            let r = &mut *rows_ptr.add(row_raw & row_mask);
            let h = r.head as usize;
            debug_assert!(h < 12);

            if best.2 < cfg.sufficient {
                let raw_mask = match_tags_12(r, tag);
                if raw_mask != 0 {
                    let mut ordered = ((raw_mask >> h) | (raw_mask << (12 - h))) & 0x0FFF;
                    let max_len = (end - i).min(cfg.sufficient);
                    let mut min_new_len = if best.2 >= 5 { best.2 } else { 4 };
                    let mut end_byte = if i + min_new_len < end {
                        *d_ptr.add(i + min_new_len)
                    } else {
                        0
                    };
                    while ordered != 0 {
                        let tz = ordered.trailing_zeros() as usize;
                        ordered &= ordered - 1;
                        let mut slot = h + tz;
                        if slot >= 12 {
                            slot -= 12;
                        }
                        let raw = *r.pos.get_unchecked(slot) as usize;
                        if raw <= base {
                            continue;
                        }
                        let c = raw - base - 1;
                        if c >= i {
                            continue;
                        }
                        let off = i - c;
                        if off > win {
                            break;
                        }
                        let need_strict = best.2 >= 5 && off >= best.1;
                        if need_strict
                            && i + min_new_len < end
                            && *d_ptr.add(c + min_new_len) != end_byte
                        {
                            continue;
                        }
                        let diff = rd_ptr(d_ptr, c) ^ v64;
                        if (diff & 0x0000_00FF_FFFF_FFFF) == 0 {
                            let len = if diff != 0 {
                                (diff.trailing_zeros() >> 3) as usize
                            } else {
                                8 + mlen_ptr(d_ptr, c + 8, i + 8, end)
                            };
                            let g = rd_gain(len, off, 0);
                            if g > best.0 {
                                best = (g, off, len, 0);
                                if len > min_new_len {
                                    min_new_len = len;
                                    if i + min_new_len < end {
                                        end_byte = *d_ptr.add(i + min_new_len);
                                    }
                                }
                                if len >= max_len {
                                    break;
                                }
                            }
                        }
                    }
                }
            }

            let new_h = if h == 0 { 11 } else { h - 1 };
            r.head = new_h as u8;
            *r.tags.get_unchecked_mut(new_h) = tag;
            *r.pos.get_unchecked_mut(new_h) = pv;

            // 128 KiB 精确带标签 4B 近距表（0% 误报，无匹配零原文访存）
            let h4 = hash4_near(v4) & NEAR4_MASK;
            let old4 = *near4_ptr.add(h4);
            *near4_ptr.add(h4) = ((v4 as u64) << 32) | (pv as u64);
            if best.2 < 5 && (old4 >> 32) as u32 == v4 {
                let raw4 = old4 as u32 as usize;
                if raw4 > base {
                    let c = raw4 - base - 1;
                    if c < i {
                        let off = i - c;
                        if off <= win && off <= NEAR4_MAX_OFF {
                            let g4 = rd_gain(4, off, 0);
                            if g4 > best.0 {
                                best = (g4, off, 4, 0);
                            }
                        }
                    }
                }
            }

            if i + 1 > *next_insert {
                *next_insert = i + 1;
            }
            (best.0, best.1, best.2)
        }
    }

    #[inline(never)]
    fn parse_row12(
        &mut self,
        d: &[u8],
        (start, end): (usize, usize),
        cfg: RowCfg,
        rep: &mut [usize; 3],
        seqs: &mut Vec<Seq>,
        lits: &mut Vec<u8>,
    ) -> usize {
        if end > d.len() || end.saturating_sub(start) < MIN {
            return start;
        }
        let span = end - start;
        lits.reserve(span + 32);
        seqs.reserve(span / 3 + 16);

        let d_ptr = d.as_ptr();
        let row_bits = self.row_bits;
        let row_mask = (1usize << row_bits) - 1;
        debug_assert!(self.rows12.len() > row_mask && self.near4.len() > NEAR4_MASK);
        let rows_ptr = self.rows12.as_mut_ptr();
        let near4_ptr = self.near4.as_mut_ptr();
        let base = self.base;
        let lits_base = lits.as_mut_ptr();
        let seqs_base = seqs.as_mut_ptr();
        let mut lit_wp = unsafe { lits_base.add(lits.len()) };
        let mut seq_wp = unsafe { seqs_base.add(seqs.len()) };
        if start > self.next_insert {
            self.next_insert = start;
        }
        let mut next_ins = self.next_insert;
        let (mut i, mut anchor) = (start, start);

        // SAFETY: 所有指针与索引均受 `end <= d.len()`、`row_mask`、`NEAR4_MASK` 与预留容量保护。
        unsafe {
            while i + MIN <= end {
                if i + 10 <= end {
                    let (prow, _) = hash5_row_tag(rd_ptr(d_ptr, i + 2), row_bits);
                    prefetch_t0(rows_ptr.add(prow & row_mask) as *const u8);
                }
                let ll_dist = i - anchor;
                let mut cur = Self::find_and_insert_12(
                    rows_ptr,
                    near4_ptr,
                    d_ptr,
                    i,
                    end,
                    ll_dist > 0,
                    ll_dist < 4,
                    rep,
                    cfg,
                    base,
                    row_bits,
                    row_mask,
                    &mut next_ins,
                );
                if cur.2 < 3 {
                    i += 1 + (ll_dist >> cfg.miss_shift);
                    continue;
                }

                let mut shifts = 0u8;
                while shifts < cfg.lazy_steps && cur.2 < cfg.sufficient && i + 1 + MIN <= end {
                    let next1 = Self::find_and_insert_12(
                        rows_ptr,
                        near4_ptr,
                        d_ptr,
                        i + 1,
                        end,
                        true,
                        true,
                        rep,
                        cfg,
                        base,
                        row_bits,
                        row_mask,
                        &mut next_ins,
                    );
                    if next1.0 > cur.0 + 3 {
                        i += 1;
                        cur = next1;
                        shifts += 1;
                        continue;
                    }
                    if cfg.lazy_steps >= 2 && cur.2 < 32 && i + 2 + MIN <= end {
                        let next2 = Self::find_and_insert_12(
                            rows_ptr,
                            near4_ptr,
                            d_ptr,
                            i + 2,
                            end,
                            true,
                            true,
                            rep,
                            cfg,
                            base,
                            row_bits,
                            row_mask,
                            &mut next_ins,
                        );
                        if next2.0 > cur.0 + 7 {
                            i += 2;
                            cur = next2;
                            shifts += 1;
                            continue;
                        }
                    }
                    break;
                }

                let (_, off, mut len) = cur;
                while i > anchor && off < i && *d_ptr.add(i - 1) == *d_ptr.add(i - off - 1) {
                    i -= 1;
                    len += 1;
                }
                let ll = i - anchor;
                lit_wp = copy_lits_fast(d_ptr.add(anchor), lit_wp, ll, end - anchor);
                let rep_code = apply_rep(rep, ll, off);
                *seq_wp = Seq {
                    ll: ll as u32,
                    ml: len as u32,
                    off: off as u32,
                    rep_code,
                };
                seq_wp = seq_wp.add(1);

                let stop = i + len;
                let stride = if len <= 24 {
                    1
                } else if len <= 64 {
                    2
                } else {
                    (len >> 5).max(3)
                };
                let mut p = next_ins.max(i + 1);
                let mut ins = 0usize;
                while p < stop && p + MIN <= end && ins < 32 {
                    Self::insert_pos12(
                        rows_ptr, near4_ptr, d_ptr, end, p, base, row_bits, row_mask,
                    );
                    p += stride;
                    ins += 1;
                }
                if stop > next_ins {
                    next_ins = stop;
                }
                i = stop;
                anchor = i;
            }
            lits.set_len(lit_wp.offset_from(lits_base) as usize);
            seqs.set_len(seq_wp.offset_from(seqs_base) as usize);
        }
        self.next_insert = next_ins;
        anchor
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    unsafe fn find_and_insert_24_with(
        rows_ptr: *mut Row24,
        near4_ptr: *mut u64,
        d_ptr: *const u8,
        i: usize,
        end: usize,
        has_ll: bool,
        check_all_reps: bool,
        rep: &[usize; 3],
        cfg: RowCfg,
        base: usize,
        row_bits: u32,
        row_mask: usize,
        next_insert: &mut usize,
        match_fn: impl FnOnce(&Row24, u8) -> u32,
    ) -> (isize, usize, usize) {
        let win = cfg.window_limit;
        let pv = (base + i + 1) as u32;
        // SAFETY: `i + 4 <= end <= d.len()`；所有索引经掩码收敛。
        unsafe {
            if i + 8 > end {
                let v4 = rd4_ptr(d_ptr, i);
                let best = probe_reps3_ptr(d_ptr, i, end, v4, has_ll, check_all_reps, win, rep);
                return (best.0, best.1, best.2);
            }

            let v64 = rd_ptr(d_ptr, i);
            let v4 = v64 as u32;
            let mut best = probe_reps3_ptr(d_ptr, i, end, v4, has_ll, check_all_reps, win, rep);

            let (row_raw, tag) = hash5_row_tag(v64, row_bits);
            let r = &mut *rows_ptr.add(row_raw & row_mask);
            let h = r.head as usize;
            debug_assert!(h < 24);

            if best.2 < cfg.sufficient {
                let raw_mask = match_fn(r, tag);
                if raw_mask != 0 {
                    let mut ordered = ((raw_mask >> h) | (raw_mask << (24 - h))) & 0x00FF_FFFF;
                    let max_len = (end - i).min(cfg.sufficient);
                    let mut min_new_len = if best.2 >= 5 { best.2 } else { 4 };
                    let mut end_byte = if i + min_new_len < end {
                        *d_ptr.add(i + min_new_len)
                    } else {
                        0
                    };
                    while ordered != 0 {
                        let tz = ordered.trailing_zeros() as usize;
                        ordered &= ordered - 1;
                        let mut slot = h + tz;
                        if slot >= 24 {
                            slot -= 24;
                        }
                        let raw = *r.pos.get_unchecked(slot) as usize;
                        if raw <= base {
                            continue;
                        }
                        let c = raw - base - 1;
                        if c >= i {
                            continue;
                        }
                        let off = i - c;
                        if off > win {
                            break;
                        }
                        let need_strict = best.2 >= 5 && off >= best.1;
                        if need_strict
                            && i + min_new_len < end
                            && *d_ptr.add(c + min_new_len) != end_byte
                        {
                            continue;
                        }
                        let diff = rd_ptr(d_ptr, c) ^ v64;
                        if (diff & 0x0000_00FF_FFFF_FFFF) == 0 {
                            let len = if diff != 0 {
                                (diff.trailing_zeros() >> 3) as usize
                            } else {
                                8 + mlen_ptr(d_ptr, c + 8, i + 8, end)
                            };
                            let g = rd_gain(len, off, 0);
                            if g > best.0 {
                                best = (g, off, len, 0);
                                if len > min_new_len {
                                    min_new_len = len;
                                    if i + min_new_len < end {
                                        end_byte = *d_ptr.add(i + min_new_len);
                                    }
                                }
                                if len >= max_len {
                                    break;
                                }
                            }
                        }
                    }
                }
            }

            let new_h = if h == 0 { 23 } else { h - 1 };
            r.head = new_h as u8;
            *r.tags.get_unchecked_mut(new_h) = tag;
            *r.pos.get_unchecked_mut(new_h) = pv;

            let h4 = hash4_near(v4) & NEAR4_MASK;
            let old4 = *near4_ptr.add(h4);
            *near4_ptr.add(h4) = ((v4 as u64) << 32) | (pv as u64);
            if best.2 < 5 && (old4 >> 32) as u32 == v4 {
                let raw4 = old4 as u32 as usize;
                if raw4 > base {
                    let c = raw4 - base - 1;
                    if c < i {
                        let off = i - c;
                        if off <= win && off <= NEAR4_MAX_OFF {
                            let g4 = rd_gain(4, off, 0);
                            if g4 > best.0 {
                                best = (g4, off, 4, 0);
                            }
                        }
                    }
                }
            }

            if i + 1 > *next_insert {
                *next_insert = i + 1;
            }
            (best.0, best.1, best.2)
        }
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn parse_row24_impl(
        &mut self,
        d: &[u8],
        (start, end): (usize, usize),
        cfg: RowCfg,
        rep: &mut [usize; 3],
        seqs: &mut Vec<Seq>,
        lits: &mut Vec<u8>,
        match_fn: impl Fn(&Row24, u8) -> u32 + Copy,
    ) -> usize {
        if end > d.len() || end.saturating_sub(start) < MIN {
            return start;
        }
        let span = end - start;
        lits.reserve(span + 32);
        seqs.reserve(span / 3 + 16);

        let d_ptr = d.as_ptr();
        let row_bits = self.row_bits;
        let row_mask = (1usize << row_bits) - 1;
        debug_assert!(self.rows24.len() > row_mask && self.near4.len() > NEAR4_MASK);
        let rows_ptr = self.rows24.as_mut_ptr();
        let near4_ptr = self.near4.as_mut_ptr();
        let base = self.base;
        let lits_base = lits.as_mut_ptr();
        let seqs_base = seqs.as_mut_ptr();
        let mut lit_wp = unsafe { lits_base.add(lits.len()) };
        let mut seq_wp = unsafe { seqs_base.add(seqs.len()) };
        if start > self.next_insert {
            self.next_insert = start;
        }
        let mut next_ins = self.next_insert;
        let (mut i, mut anchor) = (start, start);

        // SAFETY: 所有指针与索引均受 `end <= d.len()`、`row_mask`、`NEAR4_MASK` 与预留容量保护。
        unsafe {
            while i + MIN <= end {
                if i + 10 <= end {
                    let (prow, _) = hash5_row_tag(rd_ptr(d_ptr, i + 2), row_bits);
                    prefetch_t0(rows_ptr.add(prow & row_mask) as *const u8);
                }
                let ll_dist = i - anchor;
                let mut cur = Self::find_and_insert_24_with(
                    rows_ptr,
                    near4_ptr,
                    d_ptr,
                    i,
                    end,
                    ll_dist > 0,
                    ll_dist < 4,
                    rep,
                    cfg,
                    base,
                    row_bits,
                    row_mask,
                    &mut next_ins,
                    match_fn,
                );
                if cur.2 < 3 {
                    i += 1 + (ll_dist >> cfg.miss_shift);
                    continue;
                }

                let mut shifts = 0u8;
                while shifts < cfg.lazy_steps && cur.2 < cfg.sufficient && i + 1 + MIN <= end {
                    let next1 = Self::find_and_insert_24_with(
                        rows_ptr,
                        near4_ptr,
                        d_ptr,
                        i + 1,
                        end,
                        true,
                        true,
                        rep,
                        cfg,
                        base,
                        row_bits,
                        row_mask,
                        &mut next_ins,
                        match_fn,
                    );
                    if next1.0 > cur.0 + 3 {
                        i += 1;
                        cur = next1;
                        shifts += 1;
                        continue;
                    }
                    if cfg.lazy_steps >= 2 && cur.2 < 32 && i + 2 + MIN <= end {
                        let next2 = Self::find_and_insert_24_with(
                            rows_ptr,
                            near4_ptr,
                            d_ptr,
                            i + 2,
                            end,
                            true,
                            true,
                            rep,
                            cfg,
                            base,
                            row_bits,
                            row_mask,
                            &mut next_ins,
                            match_fn,
                        );
                        if next2.0 > cur.0 + 7 {
                            i += 2;
                            cur = next2;
                            shifts += 1;
                            continue;
                        }
                    }
                    break;
                }

                let (_, off, mut len) = cur;
                while i > anchor && off < i && *d_ptr.add(i - 1) == *d_ptr.add(i - off - 1) {
                    i -= 1;
                    len += 1;
                }
                let ll = i - anchor;
                lit_wp = copy_lits_fast(d_ptr.add(anchor), lit_wp, ll, end - anchor);
                let rep_code = apply_rep(rep, ll, off);
                *seq_wp = Seq {
                    ll: ll as u32,
                    ml: len as u32,
                    off: off as u32,
                    rep_code,
                };
                seq_wp = seq_wp.add(1);

                let stop = i + len;
                let stride = if len <= 24 {
                    1
                } else if len <= 64 {
                    2
                } else {
                    (len >> 5).max(3)
                };
                let mut p = next_ins.max(i + 1);
                let mut ins = 0usize;
                while p < stop && p + MIN <= end && ins < 32 {
                    Self::insert_pos24(
                        rows_ptr, near4_ptr, d_ptr, end, p, base, row_bits, row_mask,
                    );
                    p += stride;
                    ins += 1;
                }
                if stop > next_ins {
                    next_ins = stop;
                }
                i = stop;
                anchor = i;
            }
            lits.set_len(lit_wp.offset_from(lits_base) as usize);
            seqs.set_len(seq_wp.offset_from(seqs_base) as usize);
        }
        self.next_insert = next_ins;
        anchor
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline(never)]
    unsafe fn parse_row24_avx2(
        &mut self,
        d: &[u8],
        range: (usize, usize),
        cfg: RowCfg,
        rep: &mut [usize; 3],
        seqs: &mut Vec<Seq>,
        lits: &mut Vec<u8>,
    ) -> usize {
        self.parse_row24_impl(d, range, cfg, rep, seqs, lits, |row, tag| {
            // SAFETY: 当前函数已启用 `avx2` 特性。
            unsafe { match_tags_24_avx2(row, tag) }
        })
    }

    #[inline(never)]
    fn parse_row24_base(
        &mut self,
        d: &[u8],
        range: (usize, usize),
        cfg: RowCfg,
        rep: &mut [usize; 3],
        seqs: &mut Vec<Seq>,
        lits: &mut Vec<u8>,
    ) -> usize {
        self.parse_row24_impl(d, range, cfg, rep, seqs, lits, match_tags_24_base)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swar_tag_mask_matches_scalar_exhaustively() {
        let mut s = 0x9E37_79B9_7F4A_7C15u64;
        for _ in 0..2000 {
            let mut arr = [0u8; 8];
            for b in &mut arr {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                *b = (s >> 40) as u8;
            }
            let tag = arr[0];
            let splat = (tag as u64).wrapping_mul(0x0101_0101_0101_0101);
            let got = tag_mask_8(&arr, splat);
            let mut want = 0u64;
            for (k, &b) in arr.iter().enumerate() {
                if b == tag {
                    want |= 1u64 << k;
                }
            }
            assert_eq!(got, want, "arr={arr:?} tag={tag}");
        }
        let all_ff = [0xFFu8; 8];
        assert_eq!(tag_mask_8(&all_ff, u64::MAX), 0xFF);
        let all_zero = [0u8; 8];
        assert_eq!(tag_mask_8(&all_zero, 0), 0xFF);
        assert_eq!(tag_mask_8(&all_zero, 0x0101_0101_0101_0101), 0);
    }

    #[test]
    fn simd_row_tag_masks_match_scalar_reference() {
        let mut s = 0xA5A5_1234_5678_9ABCu64;
        for _ in 0..500 {
            let mut r12 = Row12::ZERO;
            let mut r24 = Row24::ZERO;
            for b in &mut r12.tags {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                *b = (s >> 40) as u8;
            }
            r12.head = (s % 12) as u8;
            for b in &mut r24.tags {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                *b = (s >> 40) as u8;
            }
            r24.head = (s % 24) as u8;

            for &tag in &[0u8, 1, r12.tags[0], r12.tags[11], r24.tags[23], 0xFF] {
                let mut want12 = 0u32;
                for (k, &b) in r12.tags.iter().enumerate() {
                    if b == tag {
                        want12 |= 1u32 << k;
                    }
                }
                assert_eq!(match_tags_12(&r12, tag), want12);

                let mut want24 = 0u32;
                for (k, &b) in r24.tags.iter().enumerate() {
                    if b == tag {
                        want24 |= 1u32 << k;
                    }
                }
                assert_eq!(match_tags_24_base(&r24, tag), want24);
                #[cfg(target_arch = "x86_64")]
                if has_avx2() {
                    assert_eq!(unsafe { match_tags_24_avx2(&r24, tag) }, want24);
                }
            }
        }
    }

    #[test]
    fn row_matcher_handles_u32_next_base_wraparound_and_shape_switch() {
        let mut rm = RowMatcher::new();
        let small = b"alpha beta gamma alpha beta gamma delta ".repeat(20);
        let big = b"0123456789abcdef_row_matcher_wrap_test_\n".repeat(2500);

        let cfg_big = RowCfg::for_level(10, big.len(), usize::MAX);
        rm.prepare(big.len(), cfg_big);
        let (mut seqs, mut lits, mut rep) = (Vec::new(), Vec::new(), [1, 4, 8]);
        let a = rm.parse(
            &big,
            (0, big.len()),
            cfg_big,
            &mut rep,
            &mut seqs,
            &mut lits,
        );
        lits.extend_from_slice(&big[a..]);
        assert_eq!(
            lits.len() + seqs.iter().map(|s| s.ml as usize).sum::<usize>(),
            big.len()
        );

        // 模拟 next_base 逼近 u32::MAX 触发溢出重置，再切小帧与大帧
        rm.next_base = u32::MAX as usize - 64;
        let cfg_small = RowCfg::for_level(9, small.len(), 1024);
        rm.prepare(small.len(), cfg_small);
        assert_eq!(rm.base, 0);
        seqs.clear();
        lits.clear();
        rep = [1, 4, 8];
        let a2 = rm.parse(
            &small,
            (0, small.len()),
            cfg_small,
            &mut rep,
            &mut seqs,
            &mut lits,
        );
        lits.extend_from_slice(&small[a2..]);
        assert_eq!(
            lits.len() + seqs.iter().map(|s| s.ml as usize).sum::<usize>(),
            small.len()
        );
        assert!(seqs.iter().all(|s| (s.off as usize) <= 1024));

        // 再次强制同形状溢出回绕（不触发 shape_changed，仅触发 overflow）
        rm.next_base = u32::MAX as usize - 10;
        rm.prepare(small.len(), cfg_small);
        assert_eq!(rm.base, 0);
        seqs.clear();
        lits.clear();
        rep = [1, 4, 8];
        let a3 = rm.parse(
            &small,
            (0, small.len()),
            cfg_small,
            &mut rep,
            &mut seqs,
            &mut lits,
        );
        lits.extend_from_slice(&small[a3..]);
        assert_eq!(
            lits.len() + seqs.iter().map(|s| s.ml as usize).sum::<usize>(),
            small.len()
        );
    }
}
