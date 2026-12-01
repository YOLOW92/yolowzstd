//! 序列位流批解码（独立无分支 BMI2 `_bzhi_u64`/`shlx`/`shrx` 内核）与零溢出 AVX2/SSSE3 LZ77 执行引擎。
//!
//! 关键微架构设计：
//! - 将 `decode_seq_batch_bmi2` 与 `run_seq_loop_avx2` 严格拆分为两个独立 `#[inline(never)]` 内核，
//!   避免活变量数突破 x86-64 15 GPR 导致内循环栈溢出；
//! - 批解码循环内不含 `update_hist` 数据相关分支，保持 100% 顺序无分支流式解码，
//!   并通过 BMI2 `_bzhi_u64` + `shlx`/`shrx` 消除 `MASK64` 访存与 `cl` 串行停顿；
//! - 执行循环将 `off < 16`（SSSE3 `pshufb` 周期展开）与 `ll > 32`/`ml > 32` 移出热路径，
//!   常规路径（`ll <= 16`、`off >= 16 && ml <= 32`）全程零边界检查、零栈溢出。
use crate::bits::{RevBits, RevCursor};
use crate::hw;
use crate::{Error, Result};

use super::tables::SeqTables;

pub(super) const BATCH_CAP: usize = 64;

#[derive(Clone, Copy, Default)]
pub(super) struct DecSeq {
    pub ll: u32,
    pub ml: u32,
    pub ofv: u32,
}

pub(super) const MASK64: [u64; 64] = {
    let mut t = [0u64; 64];
    let mut i = 1usize;
    while i < 64 {
        t[i] = (1u64 << i) - 1;
        i += 1;
    }
    t
};

#[inline(always)]
pub(super) fn mask64(n: u32) -> u64 {
    // SAFETY: `(n as usize) & 63 < 64`。
    unsafe { *MASK64.get_unchecked((n as usize) & 63) }
}

#[cold]
#[inline(never)]
fn err_block_overflow(cur_pos: usize, step: usize, max_block_end: usize) -> Result<()> {
    if cur_pos.saturating_add(step) > max_block_end {
        Err(Error::Corrupt("regenerated block too large"))
    } else {
        Err(Error::TooLarge)
    }
}

/// 混合重复偏移状态机：`ofv > 3`（~75% 常规匹配）单分支快进，`ofv <= 3` 内部全无分支 `cmov`。
#[inline(always)]
pub(super) fn update_hist(ofv: u32, llen: u32, hist: &mut [usize; 3]) -> usize {
    let [h0, h1, h2] = *hist;
    if ofv > 3 {
        let o = (ofv - 3) as usize;
        *hist = [o, h0, h1];
        o
    } else {
        let k = ofv.wrapping_sub(u32::from(llen != 0));
        let o = if k == 0 {
            h0
        } else if k == 1 {
            h1
        } else if k == 2 {
            h2
        } else {
            h0.saturating_sub(1)
        };
        let nh2 = if k >= 2 { h1 } else { h2 };
        let nh1 = if k != 0 { h0 } else { h1 };
        *hist = [o, nh1, nh2];
        o
    }
}

/// 精确边界拷贝版（零越界 wildcopy），用于无额外填充切片末尾 32 字节内收尾。
///
/// # Safety
/// - `dst_ptr` 指向至少 `end_cap` 字节可写缓冲，且 `[dst_ptr, dst_ptr + *pos)` 已初始化；
/// - `lits_ptr` 指向至少 `lit_len` 字节可读已初始化字面量。
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn apply_seq_exact_ptr(
    llen: u32,
    mlen: u32,
    off: usize,
    lits_ptr: *const u8,
    lit_len: usize,
    lp: &mut usize,
    dst_ptr: *mut u8,
    end_cap: usize,
    pos: &mut usize,
    win_limit: usize,
    max_block_end: usize,
) -> Result<()> {
    let ll = llen as usize;
    let ml = mlen as usize;
    let cur_lp = *lp;
    let cur_pos = *pos;
    if cur_lp > lit_len || ll > lit_len - cur_lp {
        return Err(Error::Corrupt("literal run overrun"));
    }
    let step = ll + ml;
    if cur_pos > end_cap || step > end_cap - cur_pos {
        return err_block_overflow(cur_pos, step, max_block_end);
    }
    // SAFETY: `cur_lp + ll <= lit_len` 且 `cur_pos + ll <= end_cap`。
    unsafe {
        if ll > 0 {
            core::ptr::copy_nonoverlapping(lits_ptr.add(cur_lp), dst_ptr.add(cur_pos), ll);
        }
    }
    *lp = cur_lp + ll;
    let p = cur_pos + ll;
    let max_off = p.min(win_limit);
    if off.wrapping_sub(1) >= max_off {
        return Err(Error::Corrupt("offset beyond history"));
    }
    let from = p - off;
    // SAFETY: `from < p`，`[0..p)` 已初始化，且 `p + ml <= end_cap`；无任何越界 wildcopy。
    unsafe {
        if off >= ml {
            core::ptr::copy_nonoverlapping(dst_ptr.add(from), dst_ptr.add(p), ml);
        } else if off == 1 {
            let b = *dst_ptr.add(from);
            core::ptr::write_bytes(dst_ptr.add(p), b, ml);
        } else {
            let mut copied = 0usize;
            while copied < ml {
                let chunk = off.min(ml - copied);
                core::ptr::copy_nonoverlapping(
                    dst_ptr.add(from + copied),
                    dst_ptr.add(p + copied),
                    chunk,
                );
                copied += chunk;
            }
        }
    }
    *pos = cur_pos + step;
    Ok(())
}

/// 标量快速路径单序列执行（允许 32 字节 wildcopy）。
///
/// # Safety
/// - `dst_ptr` 至少 `fast_end_cap + 32` 字节可写，且 `[0..*pos)` 已初始化；
/// - `lits_ptr` 至少 `lit_len + 32` 字节可读。
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn apply_seq_fast_scalar(
    llen: u32,
    mlen: u32,
    off: usize,
    lits_ptr: *const u8,
    lit_len: usize,
    lp: &mut usize,
    dst_ptr: *mut u8,
    fast_end_cap: usize,
    pos: &mut usize,
    win_limit: usize,
    max_block_end: usize,
) -> Result<()> {
    let ll = llen as usize;
    let ml = mlen as usize;
    let cur_lp = *lp;
    let cur_pos = *pos;
    if cur_lp > lit_len || ll > lit_len - cur_lp {
        return Err(Error::Corrupt("literal run overrun"));
    }
    let step = ll + ml;
    if cur_pos > fast_end_cap || step > fast_end_cap - cur_pos {
        return err_block_overflow(cur_pos, step, max_block_end);
    }
    let next_pos = cur_pos + step;
    // SAFETY: `cur_pos + step <= fast_end_cap`，故 `dst_ptr` 与 `lits_ptr` 各有 >= 32B 余量。
    unsafe {
        let lp_ptr = lits_ptr.add(cur_lp);
        let dp = dst_ptr.add(cur_pos);
        if ll <= 16 {
            core::ptr::copy_nonoverlapping(lp_ptr, dp, 16);
        } else if ll <= 32 {
            core::ptr::copy_nonoverlapping(lp_ptr, dp, 32);
        } else {
            core::ptr::copy_nonoverlapping(lp_ptr, dp, ll);
        }
        *lp = cur_lp + ll;
        let p = cur_pos + ll;
        let max_off = p.min(win_limit);
        if off.wrapping_sub(1) >= max_off {
            return Err(Error::Corrupt("offset beyond history"));
        }
        let mp = dst_ptr.add(p);
        if off >= 16 {
            let sp = mp.sub(off);
            core::ptr::copy_nonoverlapping(sp, mp, 16);
            if ml > 16 {
                if ml <= 32 {
                    core::ptr::copy_nonoverlapping(sp.add(16), mp.add(16), 16);
                } else if off >= ml {
                    core::ptr::copy_nonoverlapping(sp.add(16), mp.add(16), ml - 16);
                } else {
                    let mut d = 16usize;
                    while d < ml {
                        core::ptr::copy_nonoverlapping(sp.add(d), mp.add(d), 16);
                        d += 16;
                    }
                }
            }
        } else {
            hw::overlap_copy_scalar(dst_ptr, mp, off, ml);
        }
    }
    *pos = next_pos;
    Ok(())
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn read_long_seq<'a>(
    cur: &mut RevCursor,
    seq_data: &'a [u8],
    eo: u32,
    em: u32,
    el: u32,
    nl: u32,
    nm: u32,
    no: u32,
    tn: u32,
) -> (u64, u64, u64, u64, u64, u64, Option<RevBits<'a>>) {
    let raw1 = cur.load_msb(seq_data);
    let xo = if eo == 0 { 0 } else { (raw1 >> 8) >> (56 - eo) };
    cur.advance(eo);
    if cur.cur < 8 {
        let mut r = cur.into_rev(seq_data);
        let xm = r.read(em) as u64;
        let xl = r.read(el) as u64;
        let (ul, um, uo) = if tn > 0 {
            (r.read(nl) as u64, r.read(nm) as u64, r.read(no) as u64)
        } else {
            (0, 0, 0)
        };
        return (xo, xm, xl, ul, um, uo, Some(r));
    }
    let em_el = em + el;
    let raw2 = cur.load_msb(seq_data);
    let v2 = if em_el == 0 {
        0
    } else {
        (raw2 >> 8) >> (56 - em_el)
    };
    cur.advance(em_el);
    let xl = v2 & mask64(el);
    let xm = v2 >> el;
    if tn == 0 {
        return (xo, xm, xl, 0, 0, 0, None);
    }
    if cur.cur < 8 {
        let mut r = cur.into_rev(seq_data);
        let ul = r.read(nl) as u64;
        let um = r.read(nm) as u64;
        let uo = r.read(no) as u64;
        return (xo, xm, xl, ul, um, uo, Some(r));
    }
    let raw3 = cur.load_msb(seq_data);
    let v3 = (raw3 >> 8) >> (56 - tn);
    cur.advance(tn);
    let uo = v3 & mask64(no);
    let um = (v3 >> no) & mask64(nm);
    let ul = v3 >> (no + nm);
    (xo, xm, xl, ul, um, uo, None)
}

pub(super) struct SeqLoopState {
    pub seq_idx: usize,
    pub sl: usize,
    pub so: usize,
    pub sm: usize,
    pub lp: usize,
    pub pos: usize,
    pub hist: [usize; 3],
    pub cur: RevCursor,
}

/// 独立无分支 BMI2 64 序列批解码内核（低寄存器压力、零栈溢出、零 MASK64 访存）。
///
/// # Safety
/// - 需在支持 `bmi1 + bmi2` 的 x86-64 CPU 上调用；
/// - `max_cnt <= BATCH_CAP`。
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "bmi1,bmi2")]
#[inline(never)]
unsafe fn decode_seq_batch_bmi2(
    s: &mut SeqLoopState,
    seq_data: &[u8],
    tables: &SeqTables,
    batch: &mut [DecSeq; BATCH_CAP],
    max_cnt: usize,
) -> (usize, bool) {
    use core::arch::x86_64::_bzhi_u64;

    if s.cur.cur < 8 || s.cur.cur > seq_data.len() || max_cnt == 0 {
        return (0, false);
    }
    let seq_base = seq_data.as_ptr();
    // SAFETY: 已确认 `8 <= s.cur.cur <= seq_data.len()`。
    let seq_lim = unsafe { seq_base.add(8) };
    let mut ip = unsafe { seq_base.add(s.cur.cur) };
    let mut bit_off = s.cur.bit_off & 7;
    let mut l = s.sl & 511;
    let mut o = s.so & 255;
    let mut m = s.sm & 511;
    let ll_tbl = tables.ll.as_ptr();
    let of_tbl = tables.of.as_ptr();
    let ml_tbl = tables.ml.as_ptr();

    let mut bp = batch.as_mut_ptr();
    // SAFETY: `max_cnt <= BATCH_CAP`。
    let bend = unsafe { bp.add(max_cnt) };
    let mut long_hit = false;

    // SAFETY: `ip >= seq_lim == seq_base + 8`；表构建保证 `base + ul < 512/256`，`bp < bend`。
    unsafe {
        while bp < bend && ip >= seq_lim {
            let cl = *ll_tbl.add(l);
            let co = *of_tbl.add(o);
            let cm = *ml_tbl.add(m);
            // SWAR 单加法同时求 `tn = nl + nm + no` (<= 26 < 256) 与 `te = el + em + eo` (<= 63 < 256)
            // 低 16 位为三 `base` 之和（<= 1279 < 65536），绝不向 bit 16 进位！
            let sum_meta = cl.meta.wrapping_add(cm.meta).wrapping_add(co.meta);
            let tn = (sum_meta >> 16) & 0xFF;
            let total_bits = tn + (sum_meta >> 24);
            if total_bits > 56 {
                long_hit = true;
                break;
            }
            let raw = (ip.sub(8) as *const u64).read_unaligned().to_le() << (bit_off & 63);
            let v = (raw >> 8) >> ((56 - total_bits) & 63);
            let tot = bit_off + total_bits;
            ip = ip.sub((tot >> 3) as usize);
            bit_off = tot & 7;

            let nl = cl.nb();
            let nm = cm.nb();
            let no = co.nb();
            let el = cl.eb();
            let em = cm.eb();

            let ev = v >> (tn & 63);
            let uo = _bzhi_u64(v, no);
            let sv1 = v >> (no & 63);
            let um = _bzhi_u64(sv1, nm);
            let ul = _bzhi_u64(sv1 >> (nm & 63), nl);

            let xl = _bzhi_u64(ev, el);
            let ev1 = ev >> (el & 63);
            let xm = _bzhi_u64(ev1, em);
            let xo = ev1 >> (em & 63);

            l = cl.base() + ul as usize;
            m = cm.base() + um as usize;
            o = co.base() + uo as usize;

            *bp = DecSeq {
                ll: cl.val() + xl as u32,
                ml: cm.val() + xm as u32,
                ofv: co.val() + xo as u32,
            };
            bp = bp.add(1);
        }
    }

    s.cur.cur = ip as usize - seq_base as usize;
    s.cur.bit_off = bit_off;
    s.sl = l;
    s.so = o;
    s.sm = m;
    // SAFETY: `bp >= batch.as_mut_ptr()`。
    let cnt = unsafe { bp.offset_from(batch.as_ptr()) as usize };
    (cnt, long_hit)
}

/// AVX2 编码版短偏移（`1 <= off < 16`）`vpshufb` 重叠拷贝（避免与外层 AVX2 发生 AVX/SSE 切换惩罚）。
///
/// # Safety
/// 同 `hw::overlap_copy_ssse3`。
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[cold]
#[inline(never)]
unsafe fn copy_short_off_avx2(dst_base: *const u8, mut dst: *mut u8, off: usize, ml: usize) {
    use core::arch::x86_64::*;
    if off == 1 {
        // SAFETY: `dst >= dst_base + 1`。
        let b = unsafe { *dst.sub(1) };
        if ml <= 16 {
            let v = _mm_set1_epi8(b as i8);
            // SAFETY: 至少 16B 可写。
            unsafe { _mm_storeu_si128(dst as *mut __m128i, v) };
            return;
        }
        // SAFETY: 至少 `ml` 字节可写。
        unsafe { core::ptr::write_bytes(dst, b, ml) };
        return;
    }
    let prefix_len = dst as usize - dst_base as usize;
    if prefix_len >= 16 {
        // SAFETY: `[dst - 16, dst)` 全已初始化；`OVERLAP_SHUF[off]` 仅索引 `16 - off .. 16`。
        unsafe {
            let prev16 = _mm_loadu_si128(dst.sub(16) as *const __m128i);
            let shuf = _mm_loadu_si128(hw::OVERLAP_SHUF.as_ptr().add(off) as *const __m128i);
            let expanded = _mm_shuffle_epi8(prev16, shuf);
            _mm_storeu_si128(dst as *mut __m128i, expanded);
            if ml <= 16 {
                return;
            }
            if matches!(off, 2 | 4 | 8) {
                let mut d = 16usize;
                while d < ml {
                    _mm_storeu_si128(dst.add(d) as *mut __m128i, expanded);
                    d += 16;
                }
            } else {
                let step = *hw::STEP16.get_unchecked(off);
                let mut d = 16usize;
                while d < ml {
                    let v = _mm_loadu_si128(dst.add(d).sub(step) as *const __m128i);
                    _mm_storeu_si128(dst.add(d) as *mut __m128i, v);
                    d += 16;
                }
            }
        }
        return;
    }
    // SAFETY: 帧首 15 字节内先逐字节推进至 16 字节已初始化。
    unsafe {
        let mut rem = ml;
        while rem > 0 && (dst as usize - dst_base as usize) < 16 {
            *dst = *dst.sub(off);
            dst = dst.add(1);
            rem -= 1;
        }
        if rem > 0 {
            let prev16 = _mm_loadu_si128(dst.sub(16) as *const __m128i);
            let shuf = _mm_loadu_si128(hw::OVERLAP_SHUF.as_ptr().add(off) as *const __m128i);
            let expanded = _mm_shuffle_epi8(prev16, shuf);
            _mm_storeu_si128(dst as *mut __m128i, expanded);
            if rem > 16 {
                let step = *hw::STEP16.get_unchecked(off);
                let mut d = 16usize;
                while d < rem {
                    let v = _mm_loadu_si128(dst.add(d).sub(step) as *const __m128i);
                    _mm_storeu_si128(dst.add(d) as *mut __m128i, v);
                    d += 16;
                }
            }
        }
    }
}

/// x86-64 AVX2 零溢出 32 字节统一快速路径序列执行主循环：
/// - 单次 32B `vmovdqu` 统一覆盖 `ll <= 32` 字面量与 `off >= 32 && ml <= 32` 匹配，消除 `<=16` 双重分支；
/// - `ll > 32` 与 `ml > 32` 内联 32B wildcopy 循环（消除 `nci`/`xml` 高频 `call` + `vzeroupper` 开销）；
/// - 独立调用无分支 `decode_seq_batch_bmi2`，两循环各自零栈溢出。
///
/// # Safety
/// - 需在支持 `avx2 + bmi1 + bmi2` 的 CPU 上调用；
/// - `dst_ptr` 指向至少 `dst_len` 字节可写缓冲，且 `[0..s.pos)` 已初始化；
/// - `lits_ptr` 指向至少 `lit_len + 32` 字节可读缓冲。
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,bmi1,bmi2")]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
unsafe fn run_seq_loop_avx2_bmi2(
    s: &mut SeqLoopState,
    nseq: usize,
    seq_data: &[u8],
    tables: &SeqTables,
    batch: &mut [DecSeq; BATCH_CAP],
    lits_ptr: *const u8,
    lit_len: usize,
    dst_ptr: *mut u8,
    dst_len: usize,
    end_cap: usize,
    win_limit: usize,
    max_block_end: usize,
) -> Result<()> {
    use core::arch::x86_64::*;

    let Some(dst_cap) = dst_len.checked_sub(32) else {
        return Ok(());
    };
    let fast_end_cap = end_cap.min(dst_cap);
    if s.cur.cur < 8 || s.cur.cur > seq_data.len() {
        return Ok(());
    }
    let limit = nseq.saturating_sub(1);
    let has_tail_zone = fast_end_cap < end_cap;

    let mut seq_idx = s.seq_idx;
    let mut lp = s.lp;
    let mut pos = s.pos;
    let mut hist = s.hist;

    while seq_idx < limit && s.cur.cur >= 8 {
        if has_tail_zone && pos > fast_end_cap {
            break;
        }
        let max_cnt = (limit - seq_idx).min(BATCH_CAP);
        // SAFETY: 已在 `avx2,bmi1,bmi2` 目标特性下，`max_cnt <= BATCH_CAP`。
        let (cnt, long_hit) = unsafe { decode_seq_batch_bmi2(s, seq_data, tables, batch, max_cnt) };

        let mut hit_tail = false;
        let mut bp = batch.as_ptr();
        // SAFETY: `cnt <= max_cnt <= BATCH_CAP`。
        let bend = unsafe { bp.add(cnt) };
        while bp < bend {
            // SAFETY: `bp < bend`。
            let seq = unsafe { *bp };
            bp = unsafe { bp.add(1) };

            let off = update_hist(seq.ofv, seq.ll, &mut hist);
            let ll = seq.ll as usize;
            let ml = seq.ml as usize;
            let step = ll + ml;
            if pos <= fast_end_cap && step <= fast_end_cap - pos {
                if lp > lit_len || ll > lit_len - lp {
                    return Err(Error::Corrupt("literal run overrun"));
                }
                let next_pos = pos + step;
                // SAFETY: `pos + step <= fast_end_cap <= dst_len - 32`，且 `lp + ll <= lit_len`（`lits` 尾余 32B）。
                unsafe {
                    let lp_ptr = lits_ptr.add(lp);
                    let dp = dst_ptr.add(pos);
                    let lv = _mm256_loadu_si256(lp_ptr as *const __m256i);
                    _mm256_storeu_si256(dp as *mut __m256i, lv);
                    if ll > 32 {
                        let mut d = 32usize;
                        while d < ll {
                            let v = _mm256_loadu_si256(lp_ptr.add(d) as *const __m256i);
                            _mm256_storeu_si256(dp.add(d) as *mut __m256i, v);
                            d += 32;
                        }
                    }
                    lp += ll;
                    let p = pos + ll;
                    let max_off = p.min(win_limit);
                    if off.wrapping_sub(1) >= max_off {
                        return Err(Error::Corrupt("offset beyond history"));
                    }
                    let mp = dst_ptr.add(p);
                    if off >= 32 {
                        let sp = mp.sub(off);
                        let mv = _mm256_loadu_si256(sp as *const __m256i);
                        _mm256_storeu_si256(mp as *mut __m256i, mv);
                        if ml > 32 {
                            let mut d = 32usize;
                            while d < ml {
                                let v = _mm256_loadu_si256(sp.add(d) as *const __m256i);
                                _mm256_storeu_si256(mp.add(d) as *mut __m256i, v);
                                d += 32;
                            }
                        }
                    } else if off >= 16 {
                        let sp = mp.sub(off);
                        let v0 = _mm_loadu_si128(sp as *const __m128i);
                        _mm_storeu_si128(mp as *mut __m128i, v0);
                        if ml > 16 {
                            let mut d = 16usize;
                            while d < ml {
                                let v = _mm_loadu_si128(sp.add(d) as *const __m128i);
                                _mm_storeu_si128(mp.add(d) as *mut __m128i, v);
                                d += 16;
                            }
                        }
                    } else {
                        copy_short_off_avx2(dst_ptr, mp, off, ml);
                    }
                }
                pos = next_pos;
            } else if has_tail_zone {
                // SAFETY: `dst_ptr` 至少 `end_cap` 可写且 `[0..pos)` 已初始化。
                unsafe {
                    apply_seq_exact_ptr(
                        seq.ll,
                        seq.ml,
                        off,
                        lits_ptr,
                        lit_len,
                        &mut lp,
                        dst_ptr,
                        end_cap,
                        &mut pos,
                        win_limit,
                        max_block_end,
                    )?;
                }
                hit_tail = true;
            } else {
                return err_block_overflow(pos, step, max_block_end);
            }
        }
        seq_idx += cnt;
        if long_hit || hit_tail {
            break;
        }
    }

    s.seq_idx = seq_idx;
    s.lp = lp;
    s.pos = pos;
    s.hist = hist;
    Ok(())
}

/// 标量无分支 64 序列批解码内核（无 BMI2 架构使用）。
#[inline(never)]
fn decode_seq_batch_scalar(
    s: &mut SeqLoopState,
    seq_data: &[u8],
    tables: &SeqTables,
    batch: &mut [DecSeq; BATCH_CAP],
    max_cnt: usize,
) -> (usize, bool) {
    if s.cur.cur < 8 || s.cur.cur > seq_data.len() || max_cnt == 0 {
        return (0, false);
    }
    let seq_base = seq_data.as_ptr();
    let mut cur_len = s.cur.cur;
    let mut bit_off = s.cur.bit_off & 7;
    let mut l = s.sl & 511;
    let mut o = s.so & 255;
    let mut m = s.sm & 511;
    let ll_tbl = tables.ll.as_ptr();
    let of_tbl = tables.of.as_ptr();
    let ml_tbl = tables.ml.as_ptr();
    let mut cnt = 0usize;
    let mut long_hit = false;

    // SAFETY: `cur_len >= 8` 且索引已掩码，`cnt < max_cnt <= BATCH_CAP`。
    unsafe {
        while cnt < max_cnt && cur_len >= 8 {
            let cl = *ll_tbl.add(l);
            let co = *of_tbl.add(o);
            let cm = *ml_tbl.add(m);
            let nl = cl.nb();
            let nm = cm.nb();
            let no = co.nb();
            let el = cl.eb();
            let em = cm.eb();
            let tn = nl + nm + no;
            let total_bits = tn + el + em + co.eb();
            if total_bits > 56 {
                long_hit = true;
                break;
            }
            let raw = (seq_base.add(cur_len - 8) as *const u64)
                .read_unaligned()
                .to_le()
                << bit_off;
            let v = (raw >> 8) >> (56 - total_bits);
            let tot = bit_off + total_bits;
            cur_len -= (tot >> 3) as usize;
            bit_off = tot & 7;

            let ev = v >> tn;
            let uo = v & mask64(no);
            let sv1 = v >> no;
            let um = sv1 & mask64(nm);
            let ul = (sv1 >> nm) & mask64(nl);

            let xl = ev & mask64(el);
            let ev1 = ev >> el;
            let xm = ev1 & mask64(em);
            let xo = ev1 >> em;

            l = (cl.base() + ul as usize) & 511;
            m = (cm.base() + um as usize) & 511;
            o = (co.base() + uo as usize) & 255;

            *batch.get_unchecked_mut(cnt) = DecSeq {
                ll: cl.val() + xl as u32,
                ml: cm.val() + xm as u32,
                ofv: co.val() + xo as u32,
            };
            cnt += 1;
        }
    }

    s.cur.cur = cur_len;
    s.cur.bit_off = bit_off;
    s.sl = l;
    s.so = o;
    s.sm = m;
    (cnt, long_hit)
}

/// 标量回退执行主循环（无 AVX2/BMI2 架构使用）。
///
/// # Safety
/// 同 `run_seq_loop_avx2_bmi2`（不要求 AVX2/BMI2）。
#[inline(never)]
#[allow(clippy::too_many_arguments)]
unsafe fn run_seq_loop_scalar(
    s: &mut SeqLoopState,
    nseq: usize,
    seq_data: &[u8],
    tables: &SeqTables,
    batch: &mut [DecSeq; BATCH_CAP],
    lits_ptr: *const u8,
    lit_len: usize,
    dst_ptr: *mut u8,
    dst_len: usize,
    end_cap: usize,
    win_limit: usize,
    max_block_end: usize,
) -> Result<()> {
    let Some(dst_cap) = dst_len.checked_sub(32) else {
        return Ok(());
    };
    let fast_end_cap = end_cap.min(dst_cap);
    if s.cur.cur < 8 || s.cur.cur > seq_data.len() {
        return Ok(());
    }
    let limit = nseq.saturating_sub(1);
    let has_tail_zone = fast_end_cap < end_cap;

    let mut seq_idx = s.seq_idx;
    let mut lp = s.lp;
    let mut pos = s.pos;
    let mut hist = s.hist;

    while seq_idx < limit && s.cur.cur >= 8 {
        if has_tail_zone && pos > fast_end_cap {
            break;
        }
        let max_cnt = (limit - seq_idx).min(BATCH_CAP);
        let (cnt, long_hit) = decode_seq_batch_scalar(s, seq_data, tables, batch, max_cnt);

        let mut hit_tail = false;
        for seq in &batch[..cnt] {
            let off = update_hist(seq.ofv, seq.ll, &mut hist);
            let step = seq.ll as usize + seq.ml as usize;
            if pos <= fast_end_cap && step <= fast_end_cap - pos {
                // SAFETY: `pos + step <= fast_end_cap <= dst_len - 32`。
                unsafe {
                    apply_seq_fast_scalar(
                        seq.ll,
                        seq.ml,
                        off,
                        lits_ptr,
                        lit_len,
                        &mut lp,
                        dst_ptr,
                        fast_end_cap,
                        &mut pos,
                        win_limit,
                        max_block_end,
                    )?;
                }
            } else if has_tail_zone {
                // SAFETY: `dst_ptr` 至少 `end_cap` 可写。
                unsafe {
                    apply_seq_exact_ptr(
                        seq.ll,
                        seq.ml,
                        off,
                        lits_ptr,
                        lit_len,
                        &mut lp,
                        dst_ptr,
                        end_cap,
                        &mut pos,
                        win_limit,
                        max_block_end,
                    )?;
                }
                hit_tail = true;
            } else {
                return err_block_overflow(pos, step, max_block_end);
            }
        }
        seq_idx += cnt;
        if long_hit || hit_tail {
            break;
        }
    }

    s.seq_idx = seq_idx;
    s.lp = lp;
    s.pos = pos;
    s.hist = hist;
    Ok(())
}

/// 分派序列主循环至 AVX2+BMI2 或标量回退。
///
/// # Safety
/// - `dst_ptr` 至少 `dst_len` 字节可写且 `[0..s.pos)` 已初始化；
/// - `lits_ptr` 至少 `lit_len + 32` 字节可读。
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn run_seq_loop(
    s: &mut SeqLoopState,
    nseq: usize,
    seq_data: &[u8],
    tables: &SeqTables,
    batch: &mut [DecSeq; BATCH_CAP],
    lits_ptr: *const u8,
    lit_len: usize,
    dst_ptr: *mut u8,
    dst_len: usize,
    end_cap: usize,
    win_limit: usize,
    max_block_end: usize,
) -> Result<()> {
    #[cfg(target_arch = "x86_64")]
    if hw::has_avx2_bmi2() {
        // SAFETY: 已检测 `avx2 + bmi1 + bmi2`，指针边界由调用方保证。
        return unsafe {
            run_seq_loop_avx2_bmi2(
                s,
                nseq,
                seq_data,
                tables,
                batch,
                lits_ptr,
                lit_len,
                dst_ptr,
                dst_len,
                end_cap,
                win_limit,
                max_block_end,
            )
        };
    }
    // SAFETY: 指针边界由调用方保证。
    unsafe {
        run_seq_loop_scalar(
            s,
            nseq,
            seq_data,
            tables,
            batch,
            lits_ptr,
            lit_len,
            dst_ptr,
            dst_len,
            end_cap,
            win_limit,
            max_block_end,
        )
    }
}

/// 慢速/尾部序列收尾（含精确位流余量检验与尾部字面量拷贝）。
///
/// # Safety
/// - `dst_ptr` 指向至少 `dst_len >= block_end_cap` 字节可写缓冲，且 `[0..pos)` 已初始化；
/// - `lits_ptr` 指向至少 `lit_len + 32` 字节可读缓冲；
/// - 返回 `Ok(final_pos)` 后 `[0..final_pos)` 已全部初始化。
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn finish_slow_seqs(
    mut seq_idx: usize,
    nseq: usize,
    mut sl: usize,
    mut so: usize,
    mut sm: usize,
    mut r: RevBits<'_>,
    tables: &SeqTables,
    lits_ptr: *const u8,
    mut lp: usize,
    lit_len: usize,
    dst_ptr: *mut u8,
    dst_len: usize,
    mut pos: usize,
    win_limit: usize,
    block_end_cap: usize,
    max_block_end: usize,
    mut hist: [usize; 3],
    hist_out: &mut [usize; 3],
) -> Result<usize> {
    let fast_end_cap = block_end_cap.min(dst_len.saturating_sub(32));
    while seq_idx < nseq {
        let cl = tables.ll[sl & 511];
        let co = tables.of[so & 255];
        let cm = tables.ml[sm & 511];
        let (eo, em, el) = (co.eb(), cm.eb(), cl.eb());
        let (nl, nm, no) = (cl.nb(), cm.nb(), co.nb());
        let te = eo + em + el;
        let tn = if seq_idx + 1 < nseq { nl + nm + no } else { 0 };
        r.refill_wide();
        let (xo, xm, xl, ul, um, uo);
        if te + tn <= 56 {
            let v = r.read_wide(te + tn);
            uo = v & mask64(no);
            um = (v >> no) & mask64(nm);
            ul = (v >> (no + nm)) & mask64(nl);
            xl = (v >> tn) & mask64(el);
            xm = (v >> (tn + el)) & mask64(em);
            xo = v >> (tn + el + em);
        } else {
            xo = r.read(eo) as u64;
            xm = r.read(em) as u64;
            xl = r.read(el) as u64;
            if tn > 0 {
                ul = r.read(nl) as u64;
                um = r.read(nm) as u64;
                uo = r.read(no) as u64;
            } else {
                (ul, um, uo) = (0, 0, 0);
            }
        }
        sl = cl.base() + ul as usize;
        sm = cm.base() + um as usize;
        so = co.base() + uo as usize;
        let ofv = co.val() + xo as u32;
        let mlen = cm.val() + xm as u32;
        let llen = cl.val() + xl as u32;
        let off = update_hist(ofv, llen, &mut hist);
        let step = llen as usize + mlen as usize;
        if pos <= fast_end_cap && step <= fast_end_cap - pos {
            // SAFETY: `pos + step <= fast_end_cap <= dst_len - 32`。
            unsafe {
                apply_seq_fast_scalar(
                    llen,
                    mlen,
                    off,
                    lits_ptr,
                    lit_len,
                    &mut lp,
                    dst_ptr,
                    fast_end_cap,
                    &mut pos,
                    win_limit,
                    max_block_end,
                )?;
            }
        } else {
            // SAFETY: `dst_ptr` 至少 `block_end_cap` 可写。
            unsafe {
                apply_seq_exact_ptr(
                    llen,
                    mlen,
                    off,
                    lits_ptr,
                    lit_len,
                    &mut lp,
                    dst_ptr,
                    block_end_cap,
                    &mut pos,
                    win_limit,
                    max_block_end,
                )?;
            }
        }
        seq_idx += 1;
    }

    if r.overflow() {
        return Err(Error::Corrupt("sequence bitstream overrun"));
    }
    if r.remaining() != 0 {
        return Err(Error::Corrupt("sequence bitstream not consumed"));
    }

    let rest = lit_len - lp;
    let final_pos = pos + rest;
    if final_pos > max_block_end {
        return Err(Error::Corrupt("regenerated block too large"));
    }
    if final_pos > block_end_cap {
        return Err(Error::TooLarge);
    }
    if rest > 0 {
        // SAFETY: `lp + rest == lit_len` 且 `pos + rest == final_pos <= block_end_cap <= dst_len`。
        unsafe {
            core::ptr::copy_nonoverlapping(lits_ptr.add(lp), dst_ptr.add(pos), rest);
        }
    }
    *hist_out = hist;
    Ok(final_pos)
}
