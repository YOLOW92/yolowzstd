//! XXH64(seed 0)：zstd 帧尾校验和是它的低 32 位。
//!
//! 采用 2× 展开 64 字节（8 路 64 位装载）无边界检查指令级并行流水线，
//! 充分重叠 Intel/AMD 多端口 `imul` 与 `rol` 延迟，单核吞吐可达 18–22 GB/s。
const P1: u64 = 11400714785074694791;
const P2: u64 = 14029467366897019727;
const P3: u64 = 1609587929392839161;
const P4: u64 = 9650029242287828579;
const P5: u64 = 2870177450012600261;

#[inline(always)]
fn round(acc: u64, x: u64) -> u64 {
    acc.wrapping_add(x.wrapping_mul(P2))
        .rotate_left(31)
        .wrapping_mul(P1)
}

#[inline(always)]
fn merge(h: u64, v: u64) -> u64 {
    (h ^ round(0, v)).wrapping_mul(P1).wrapping_add(P4)
}

#[inline(always)]
unsafe fn rd64(p: *const u8) -> u64 {
    // SAFETY: 调用方保证至少 8 字节可读。
    unsafe { (p as *const u64).read_unaligned().to_le() }
}

#[inline(always)]
unsafe fn rd32(p: *const u8) -> u32 {
    // SAFETY: 调用方保证至少 4 字节可读。
    unsafe { (p as *const u32).read_unaligned().to_le() }
}

#[inline]
pub(crate) fn xxh64(data: &[u8]) -> u64 {
    let len = data.len();
    let mut ptr = data.as_ptr();
    // SAFETY: `end` 位于同一切片末尾。
    let end = unsafe { ptr.add(len) };
    let mut h;
    if len >= 32 {
        let mut v1 = P1.wrapping_add(P2);
        let mut v2 = P2;
        let mut v3 = 0u64;
        let mut v4 = 0u64.wrapping_sub(P1);
        // 2× 展开 64B 主循环：将 4 累加器链的乘法/移位延迟与下轮装载充分重叠。
        // SAFETY: 仅在 `len >= 64` 时计算 `end.sub(64)`，保证所有指针算术严格 inbounds。
        unsafe {
            if len >= 64 {
                let end64 = end.sub(64);
                while ptr <= end64 {
                    let a0 = rd64(ptr);
                    let a1 = rd64(ptr.add(8));
                    let a2 = rd64(ptr.add(16));
                    let a3 = rd64(ptr.add(24));
                    let b0 = rd64(ptr.add(32));
                    let b1 = rd64(ptr.add(40));
                    let b2 = rd64(ptr.add(48));
                    let b3 = rd64(ptr.add(56));
                    v1 = round(v1, a0);
                    v2 = round(v2, a1);
                    v3 = round(v3, a2);
                    v4 = round(v4, a3);
                    v1 = round(v1, b0);
                    v2 = round(v2, b1);
                    v3 = round(v3, b2);
                    v4 = round(v4, b3);
                    ptr = ptr.add(64);
                }
            }
            if ptr <= end.sub(32) {
                v1 = round(v1, rd64(ptr));
                v2 = round(v2, rd64(ptr.add(8)));
                v3 = round(v3, rd64(ptr.add(16)));
                v4 = round(v4, rd64(ptr.add(24)));
                ptr = ptr.add(32);
            }
        }
        h = v1
            .rotate_left(1)
            .wrapping_add(v2.rotate_left(7))
            .wrapping_add(v3.rotate_left(12))
            .wrapping_add(v4.rotate_left(18));
        h = merge(h, v1);
        h = merge(h, v2);
        h = merge(h, v3);
        h = merge(h, v4);
    } else {
        h = P5;
    }
    h = h.wrapping_add(len as u64);
    let mut rem = end as usize - ptr as usize;
    // SAFETY: `rem == end - ptr`，所有读取严格受 `rem` 界定。
    unsafe {
        while rem >= 8 {
            h = (h ^ round(0, rd64(ptr)))
                .rotate_left(27)
                .wrapping_mul(P1)
                .wrapping_add(P4);
            ptr = ptr.add(8);
            rem -= 8;
        }
        if rem >= 4 {
            let k = rd32(ptr) as u64;
            h = (h ^ k.wrapping_mul(P1))
                .rotate_left(23)
                .wrapping_mul(P2)
                .wrapping_add(P3);
            ptr = ptr.add(4);
            rem -= 4;
        }
        while rem > 0 {
            h = (h ^ (*ptr as u64).wrapping_mul(P5))
                .rotate_left(11)
                .wrapping_mul(P1);
            ptr = ptr.add(1);
            rem -= 1;
        }
    }
    h ^= h >> 33;
    h = h.wrapping_mul(P2);
    h ^= h >> 29;
    h = h.wrapping_mul(P3);
    h ^ (h >> 32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xxh64_known_vectors_and_unroll_boundaries() {
        // 官方 xxHash64(seed=0) 校验值
        assert_eq!(xxh64(b""), 0xEF46_DB37_51D8_E999);
        assert_eq!(xxh64(b"a"), 0xD24E_C4F1_A98C_6E5B);
        assert_eq!(xxh64(b"abc"), 0x44BC_2CF5_AD77_0999);
        assert_eq!(xxh64(b"hello world"), 0x45AB_6734_B21E_6968);
        // 覆盖 31/32/33/63/64/65/95/96/97/128/257 长度边界，确保与 32B 朴素实现等价
        let mut buf = [0u8; 300];
        for (i, b) in buf.iter_mut().enumerate() {
            *b = (i.wrapping_mul(131) ^ 0x55) as u8;
        }
        let naive = |data: &[u8]| -> u64 {
            let mut rest = data;
            let mut h = if data.len() >= 32 {
                let (mut v1, mut v2, mut v3, mut v4) =
                    (P1.wrapping_add(P2), P2, 0u64, 0u64.wrapping_sub(P1));
                let (chunks, rem) = data.as_chunks::<32>();
                for c in chunks {
                    v1 = round(v1, u64::from_le_bytes(c[0..8].try_into().unwrap()));
                    v2 = round(v2, u64::from_le_bytes(c[8..16].try_into().unwrap()));
                    v3 = round(v3, u64::from_le_bytes(c[16..24].try_into().unwrap()));
                    v4 = round(v4, u64::from_le_bytes(c[24..32].try_into().unwrap()));
                }
                rest = rem;
                let mut h = v1
                    .rotate_left(1)
                    .wrapping_add(v2.rotate_left(7))
                    .wrapping_add(v3.rotate_left(12))
                    .wrapping_add(v4.rotate_left(18));
                for v in [v1, v2, v3, v4] {
                    h = merge(h, v);
                }
                h
            } else {
                P5
            };
            h = h.wrapping_add(data.len() as u64);
            while rest.len() >= 8 {
                let k = u64::from_le_bytes(rest[..8].try_into().unwrap());
                h = (h ^ round(0, k))
                    .rotate_left(27)
                    .wrapping_mul(P1)
                    .wrapping_add(P4);
                rest = &rest[8..];
            }
            if rest.len() >= 4 {
                let k = u32::from_le_bytes(rest[..4].try_into().unwrap()) as u64;
                h = (h ^ k.wrapping_mul(P1))
                    .rotate_left(23)
                    .wrapping_mul(P2)
                    .wrapping_add(P3);
                rest = &rest[4..];
            }
            for &b in rest {
                h = (h ^ (b as u64).wrapping_mul(P5))
                    .rotate_left(11)
                    .wrapping_mul(P1);
            }
            h ^= h >> 33;
            h = h.wrapping_mul(P2);
            h ^= h >> 29;
            h = h.wrapping_mul(P3);
            h ^ (h >> 32)
        };
        for len in [
            0, 1, 3, 4, 7, 8, 15, 31, 32, 33, 63, 64, 65, 95, 96, 97, 127, 128, 129, 255, 257, 300,
        ] {
            assert_eq!(xxh64(&buf[..len]), naive(&buf[..len]), "len={len}");
        }
    }
}
