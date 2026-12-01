//! 硬件特性动态探测与跨架构 SIMD/BMI2 内存原语（x86-64 AVX2/BMI2/SSSE3、AArch64 NEON 与标量回退）。
//!
//! 统一封装所有底层硬件加速原语，保持零第三方依赖与 MSRV 1.89 兼容，
//! 并为每条 SIMD 路径提供位一致的标量回退与单元测试校验。

#[cfg(target_arch = "x86_64")]
use core::arch::x86_64::*;

#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub(crate) fn has_avx2_bmi2() -> bool {
    std::is_x86_feature_detected!("avx2")
        && std::is_x86_feature_detected!("bmi1")
        && std::is_x86_feature_detected!("bmi2")
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub(crate) fn has_bmi2() -> bool {
    std::is_x86_feature_detected!("bmi1") && std::is_x86_feature_detected!("bmi2")
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub(crate) fn has_avx2() -> bool {
    std::is_x86_feature_detected!("avx2")
}

#[cfg(all(test, target_arch = "x86_64"))]
#[inline(always)]
pub(crate) fn has_ssse3() -> bool {
    std::is_x86_feature_detected!("ssse3")
}

/// 软预取到 L1d 缓存（隐藏远距 LZ77 匹配与哈希表 L3 延迟）。
#[inline(always)]
pub(crate) fn prefetch_t0(ptr: *const u8) {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: `_mm_prefetch` 为架构提示指令，对任意地址无故障、无内存写副作用。
    unsafe {
        _mm_prefetch::<_MM_HINT_T0>(ptr as *const i8);
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = ptr;
    }
}

/// 生成 SSSE3 `pshufb` 16 字节短偏移（1..=15）周期展开掩码：
/// 输入向量为 `*(dst - 16)`（100% 已初始化），第 `off` 行将 `dst[-off..0]` 周期铺满 16 字节。
#[cfg(target_arch = "x86_64")]
pub(crate) const OVERLAP_SHUF: [[u8; 16]; 16] = {
    let mut tab = [[0u8; 16]; 16];
    let mut off = 1usize;
    while off < 16 {
        let mut k = 0usize;
        while k < 16 {
            tab[off][k] = (16 - off + (k % off)) as u8;
            k += 1;
        }
        off += 1;
    }
    tab
};

/// 最小 >= 16 的 `off` 倍数，保证 `dst + 16 - STEP16[off] >= dst - 14 >= dst - 16`（全已初始化且零重叠）。
#[cfg(target_arch = "x86_64")]
pub(crate) const STEP16: [usize; 16] = [
    0, 16, 16, 18, 16, 20, 18, 21, 16, 18, 20, 22, 24, 26, 28, 30,
];

/// 短偏移（`1 <= off < 16`）高吞吐重叠拷贝（支持 wildcopy 写至 `dst + mlen` 向上 16B 对齐，要求 `dst` 后至少有 `mlen + 16` 可写空间）。
///
/// # Safety
/// - `dst_base <= dst.sub(off)` 且 `[dst_base, dst)` 已全部初始化；
/// - `[dst, dst.add(mlen.max(16) + 16))` 处于同一可写分配内（wildcopy 不会越界）。
#[cfg(all(test, target_arch = "x86_64"))]
#[target_feature(enable = "ssse3")]
#[inline]
pub(crate) unsafe fn overlap_copy_ssse3(
    dst_base: *const u8,
    mut dst: *mut u8,
    off: usize,
    mlen: usize,
) {
    debug_assert!((1..16).contains(&off));
    if off == 1 {
        // SAFETY: `dst >= dst_base + 1`，`dst.sub(1)` 已初始化。
        let b = unsafe { *dst.sub(1) };
        if mlen <= 16 {
            let v = _mm_set1_epi8(b as i8);
            // SAFETY: 调用方保证至少 16 字节可写。
            unsafe { _mm_storeu_si128(dst as *mut __m128i, v) };
            return;
        }
        // SAFETY: 调用方保证至少 `mlen` 字节可写。
        unsafe { core::ptr::write_bytes(dst, b, mlen) };
        return;
    }

    let prefix_len = dst as usize - dst_base as usize;
    if prefix_len >= 16 {
        // SAFETY: `[dst - 16, dst)` 已全部初始化；`OVERLAP_SHUF[off]` 仅索引 `16 - off .. 16`。
        unsafe {
            let prev16 = _mm_loadu_si128(dst.sub(16) as *const __m128i);
            let shuf = _mm_loadu_si128(OVERLAP_SHUF.as_ptr().add(off) as *const __m128i);
            let expanded = _mm_shuffle_epi8(prev16, shuf);
            _mm_storeu_si128(dst as *mut __m128i, expanded);
            if mlen <= 16 {
                return;
            }
            if matches!(off, 2 | 4 | 8) {
                let mut d = 16usize;
                while d < mlen {
                    _mm_storeu_si128(dst.add(d) as *mut __m128i, expanded);
                    d += 16;
                }
            } else {
                let step = *STEP16.get_unchecked(off);
                let mut d = 16usize;
                while d < mlen {
                    let v = _mm_loadu_si128(dst.add(d).sub(step) as *const __m128i);
                    _mm_storeu_si128(dst.add(d) as *mut __m128i, v);
                    d += 16;
                }
            }
        }
        return;
    }

    // 极罕见路径：帧最前 15 字节内发生短偏移重叠，逐字节写至满足 16 字节初始化后切 16B 拷贝。
    // SAFETY: `off >= 2` 且 `dst - off >= dst_base`；前段逐字节拷贝保证每字节读前已写。
    unsafe {
        let mut rem = mlen;
        while rem > 0 && (dst as usize - dst_base as usize) < 16 {
            *dst = *dst.sub(off);
            dst = dst.add(1);
            rem -= 1;
        }
        if rem > 0 {
            let prev16 = _mm_loadu_si128(dst.sub(16) as *const __m128i);
            let shuf = _mm_loadu_si128(OVERLAP_SHUF.as_ptr().add(off) as *const __m128i);
            let expanded = _mm_shuffle_epi8(prev16, shuf);
            _mm_storeu_si128(dst as *mut __m128i, expanded);
            if rem > 16 {
                let step = *STEP16.get_unchecked(off);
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

/// 标量短偏移重叠拷贝（用于无 SSSE3 或非 x86-64 架构，要求 `[dst, dst + mlen + 16)` 可写）。
///
/// # Safety
/// 同 `overlap_copy_ssse3`。
#[inline]
pub(crate) unsafe fn overlap_copy_scalar(
    dst_base: *const u8,
    dst: *mut u8,
    off: usize,
    mlen: usize,
) {
    debug_assert!((1..16).contains(&off));
    if off == 1 {
        // SAFETY: 调用方保证 `dst.sub(1) >= dst_base` 已初始化且 `mlen` 字节可写。
        unsafe {
            let b = *dst.sub(1);
            core::ptr::write_bytes(dst, b, mlen);
        }
        return;
    }
    // SAFETY: 先确保至少 16 字节已初始化且不越界，再用 `STEP16[off]` 无重叠 16B wildcopy。
    unsafe {
        let mut d = 0usize;
        let init_need = mlen.min(16);
        while d < init_need {
            *dst.add(d) = *dst.add(d).sub(off);
            d += 1;
        }
        if mlen > 16 {
            let step = *STEP16.get_unchecked(off);
            if (dst as usize - dst_base as usize) + 16 < step {
                while d < mlen {
                    *dst.add(d) = *dst.add(d).sub(off);
                    d += 1;
                }
            } else {
                while d < mlen {
                    core::ptr::copy_nonoverlapping(dst.add(d).sub(step), dst.add(d), 16);
                    d += 16;
                }
            }
        }
    }
}

/// 快速公共前缀长度比较（先 8B XOR + `tzcnt`，>=8B 时在 AVX2 下 32B/步推进）。
///
/// # Safety
/// - `a < b <= end` 且 `[base, base + end)` 均有效可读。
#[inline(always)]
pub(crate) unsafe fn mlen_ptr_scalar(base: *const u8, a: usize, b: usize, end: usize) -> usize {
    let mut l = 0usize;
    let max_l = end - b;
    // SAFETY: `a + l + 8 < b + l + 8 <= end`。
    unsafe {
        while l + 8 <= max_l {
            let va = (base.add(a + l) as *const u64).read_unaligned().to_le();
            let vb = (base.add(b + l) as *const u64).read_unaligned().to_le();
            let diff = va ^ vb;
            if diff != 0 {
                return l + (diff.trailing_zeros() >> 3) as usize;
            }
            l += 8;
        }
        while l < max_l && *base.add(a + l) == *base.add(b + l) {
            l += 1;
        }
    }
    l
}

/// AVX2 32 字节/步长匹配尾部比较（用于 >= 8 字节匹配扩展）。
///
/// # Safety
/// - 需在支持 `avx2` + `bmi1` 的 CPU 上调用；
/// - `a < b <= end` 且 `[base, base + end)` 均有效可读。
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,bmi1")]
#[inline]
pub(crate) unsafe fn mlen_tail_avx2(base: *const u8, a: usize, b: usize, end: usize) -> usize {
    let max_l = end - b;
    let mut l = 0usize;
    // SAFETY: 所有指针访问都在 `[base, base + end)` 范围内。
    unsafe {
        while l + 32 <= max_l {
            let va = _mm256_loadu_si256(base.add(a + l) as *const __m256i);
            let vb = _mm256_loadu_si256(base.add(b + l) as *const __m256i);
            let eq = _mm256_movemask_epi8(_mm256_cmpeq_epi8(va, vb)) as u32;
            let neq = !eq;
            if neq != 0 {
                return l + neq.trailing_zeros() as usize;
            }
            l += 32;
        }
        while l + 8 <= max_l {
            let va = (base.add(a + l) as *const u64).read_unaligned().to_le();
            let vb = (base.add(b + l) as *const u64).read_unaligned().to_le();
            let diff = va ^ vb;
            if diff != 0 {
                return l + (diff.trailing_zeros() >> 3) as usize;
            }
            l += 8;
        }
        while l < max_l && *base.add(a + l) == *base.add(b + l) {
            l += 1;
        }
    }
    l
}

/// 内联快速首 8 字节 + 尾部长匹配比较（无界检，自动利用 AVX2 加速长匹配）。
///
/// # Safety
/// - `a < b <= end` 且 `[base, base + end)` 均有效可读。
#[inline(always)]
pub(crate) unsafe fn mlen_ptr(base: *const u8, a: usize, b: usize, end: usize) -> usize {
    if b + 8 <= end {
        // SAFETY: `a + 8 < b + 8 <= end`。
        let diff = unsafe {
            let va = (base.add(a) as *const u64).read_unaligned().to_le();
            let vb = (base.add(b) as *const u64).read_unaligned().to_le();
            va ^ vb
        };
        if diff != 0 {
            return (diff.trailing_zeros() >> 3) as usize;
        }
        #[cfg(target_arch = "x86_64")]
        if b + 40 <= end && has_avx2_bmi2() {
            // SAFETY: 已检查 `has_avx2_bmi2()` 且 `a + 8 < b + 8 <= end`。
            return 8 + unsafe { mlen_tail_avx2(base, a + 8, b + 8, end) };
        }
        // SAFETY: `a + 8 < b + 8 <= end`。
        return 8 + unsafe { mlen_ptr_scalar(base, a + 8, b + 8, end) };
    }
    // SAFETY: `a < b <= end`。
    unsafe { mlen_ptr_scalar(base, a, b, end) }
}

/// 判定整块是否全为同一字节（AVX2 32B/cycle 加速 RLE 块检测，非 RLE 块在首个字节即 1 ns 退出）。
#[inline]
pub(crate) fn is_all_byte_fast(b: &[u8]) -> Option<u8> {
    let first = *b.first()?;
    if b.len() <= 1 {
        return Some(first);
    }
    // 绝大多数非 RLE 块在第 1 字节即刻失败，零 SIMD 启动开销。
    if b[1] != first {
        return None;
    }
    #[cfg(target_arch = "x86_64")]
    if b.len() >= 32 && has_avx2() {
        // SAFETY: 已检测 `avx2`。
        return unsafe { is_all_byte_avx2(b, first) };
    }
    #[cfg(target_arch = "aarch64")]
    if b.len() >= 16 {
        // SAFETY: AArch64 平台必然具备 NEON。
        return unsafe { is_all_byte_neon(b, first) };
    }
    is_all_byte_scalar(b, first)
}

#[inline]
fn is_all_byte_scalar(b: &[u8], first: u8) -> Option<u8> {
    let splat = (first as u64).wrapping_mul(0x0101_0101_0101_0101);
    let mut i = 0usize;
    let len = b.len();
    let ptr = b.as_ptr();
    // SAFETY: `i + 8 <= len`。
    unsafe {
        while i + 8 <= len {
            if (ptr.add(i) as *const u64).read_unaligned() != splat {
                return None;
            }
            i += 8;
        }
        while i < len {
            if *ptr.add(i) != first {
                return None;
            }
            i += 1;
        }
    }
    Some(first)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn is_all_byte_avx2(b: &[u8], first: u8) -> Option<u8> {
    let v = _mm256_set1_epi8(first as i8);
    let len = b.len();
    let ptr = b.as_ptr();
    let mut i = 0usize;
    // SAFETY: 所有 32B 读取均在 `[ptr, ptr + len)` 内。
    unsafe {
        while i + 128 <= len {
            let c0 = _mm256_cmpeq_epi8(_mm256_loadu_si256(ptr.add(i) as *const __m256i), v);
            let c1 = _mm256_cmpeq_epi8(_mm256_loadu_si256(ptr.add(i + 32) as *const __m256i), v);
            let c2 = _mm256_cmpeq_epi8(_mm256_loadu_si256(ptr.add(i + 64) as *const __m256i), v);
            let c3 = _mm256_cmpeq_epi8(_mm256_loadu_si256(ptr.add(i + 96) as *const __m256i), v);
            let all = _mm256_and_si256(_mm256_and_si256(c0, c1), _mm256_and_si256(c2, c3));
            if _mm256_movemask_epi8(all) != -1i32 {
                return None;
            }
            i += 128;
        }
        while i + 32 <= len {
            let c = _mm256_cmpeq_epi8(_mm256_loadu_si256(ptr.add(i) as *const __m256i), v);
            if _mm256_movemask_epi8(c) != -1i32 {
                return None;
            }
            i += 32;
        }
        if i < len {
            let c = _mm256_cmpeq_epi8(_mm256_loadu_si256(ptr.add(len - 32) as *const __m256i), v);
            if _mm256_movemask_epi8(c) != -1i32 {
                return None;
            }
        }
    }
    Some(first)
}

#[cfg(target_arch = "aarch64")]
unsafe fn is_all_byte_neon(b: &[u8], first: u8) -> Option<u8> {
    use core::arch::aarch64::*;
    let len = b.len();
    let ptr = b.as_ptr();
    let mut i = 0usize;
    // SAFETY: 所有 16B 加载均在 `[ptr, ptr + len)` 内；AArch64 基线标配 NEON。
    unsafe {
        let v = vdupq_n_u8(first);
        while i + 16 <= len {
            let c = vceqq_u8(vld1q_u8(ptr.add(i)), v);
            if vminvq_u8(c) != 0xFF {
                return None;
            }
            i += 16;
        }
        if i < len {
            let c = vceqq_u8(vld1q_u8(ptr.add(len - 16)), v);
            if vminvq_u8(c) != 0xFF {
                return None;
            }
        }
    }
    Some(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlap_copy_matches_reference_all_offsets_and_prefix_positions() {
        for off in 1..=15usize {
            for prefix in [off, off + 1, 15, 16, 17, 32] {
                for mlen in [1usize, 2, 3, 4, 7, 8, 15, 16, 17, 31, 32, 33, 64, 130] {
                    let total = prefix + mlen;
                    let mut expected = vec![0xAAu8; total + 32];
                    for (i, slot) in expected.iter_mut().enumerate().take(prefix) {
                        *slot = (i.wrapping_mul(37) ^ 0x5A) as u8;
                    }
                    for d in 0..mlen {
                        expected[prefix + d] = expected[prefix + d - off];
                    }

                    let mut got_scalar = vec![0xCCu8; total + 32];
                    got_scalar[..prefix].copy_from_slice(&expected[..prefix]);
                    unsafe {
                        overlap_copy_scalar(
                            got_scalar.as_ptr(),
                            got_scalar.as_mut_ptr().add(prefix),
                            off,
                            mlen,
                        );
                    }
                    assert_eq!(
                        &got_scalar[..total],
                        &expected[..total],
                        "scalar off={off} prefix={prefix} mlen={mlen}"
                    );

                    #[cfg(target_arch = "x86_64")]
                    if has_ssse3() {
                        let mut got_simd = vec![0xDDu8; total + 32];
                        got_simd[..prefix].copy_from_slice(&expected[..prefix]);
                        unsafe {
                            overlap_copy_ssse3(
                                got_simd.as_ptr(),
                                got_simd.as_mut_ptr().add(prefix),
                                off,
                                mlen,
                            );
                        }
                        assert_eq!(
                            &got_simd[..total],
                            &expected[..total],
                            "ssse3 off={off} prefix={prefix} mlen={mlen}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn mlen_and_is_all_byte_simd_match_scalar() {
        let mut buf = vec![b'X'; 512];
        assert_eq!(is_all_byte_fast(&buf), Some(b'X'));
        for pos in [0, 1, 7, 15, 16, 31, 32, 127, 128, 255, 511] {
            buf[pos] = b'Y';
            assert_eq!(is_all_byte_fast(&buf), None, "pos={pos}");
            buf[pos] = b'X';
        }
        assert_eq!(is_all_byte_fast(&[]), None);
        assert_eq!(is_all_byte_fast(&[7]), Some(7));

        let mut data = vec![0u8; 300];
        for (i, b) in data.iter_mut().enumerate() {
            *b = (i % 13) as u8;
        }
        for diff_at in [0usize, 1, 3, 7, 8, 9, 15, 16, 31, 32, 39, 40, 71, 72, 110] {
            let mut d = data.clone();
            d[120 + diff_at] ^= 0xFF;
            let end = 260;
            let got = unsafe { mlen_ptr(d.as_ptr(), 0, 120, end) };
            let want = unsafe { mlen_ptr_scalar(d.as_ptr(), 0, 120, end) };
            assert_eq!(got, want, "diff_at={diff_at}");
            // 0 和 120 满足 (120 % 13 == 3)，所以改构造全等切片再校验精确位置
            let mut eq = vec![b'A'; 300];
            eq[120 + diff_at] = b'B';
            assert_eq!(
                unsafe { mlen_ptr(eq.as_ptr(), 0, 120, end) },
                diff_at,
                "exact diff_at={diff_at}"
            );
        }
    }
}
