//! Huffman 字面量：零分配权重解析、11 位单/12 位双符号展开解码表、x86-64 BMI2 与标量 4 路/单路解码。
use crate::bits::{RevBits, RevCursor};
use crate::fse;
use crate::{Error, Result};

#[derive(Clone)]
pub(crate) struct HuffTable {
    pub entries: [u16; 2048],
    /// 2 符号 12 位展开表（16 KiB，按需延迟构建；每次 64 位装载 4 查表 = 4..=8 字节）：
    /// `bits 0..8 = sym0`, `bits 8..16 = sym1`, `bits 16..20 = total_nb (1..=12)`, `bits 24..26 = count (1 or 2)`。
    pub pair_entries: [u32; 4096],
    pub pair_ready: bool,
    /// 按树结构精确计算的 P(l0+l1 <= 12) 收益判定。
    pub pair_worth: bool,
}

impl Default for HuffTable {
    fn default() -> Self {
        Self {
            entries: [0; 2048],
            pair_entries: [0; 4096],
            pair_ready: false,
            pair_worth: false,
        }
    }
}

impl HuffTable {
    /// 按需构造 12 位 2 符号查找表（每棵新树最多构造一次，Repeat 块零重建）。
    /// 按 11 位基表步进（2048 次外循环），将 `entries` 访存减半并消除所有边界检查。
    #[inline(never)]
    fn ensure_pair_table(&mut self) {
        if self.pair_ready {
            return;
        }
        let entries = self.entries.as_ptr();
        let pair = self.pair_entries.as_mut_ptr();
        // SAFETY: `entries` 长度 2048，`pair` 长度 4096；`k < 2048` 时 `2*k + 1 < 4096` 且 `((idx << l0) & 4095) >> 1 < 2048`。
        unsafe {
            for k in 0..2048usize {
                let e0 = *entries.add(k);
                let s0 = (e0 >> 8) as u32;
                let l0 = (e0 & 15) as u32;
                let idx0 = k << 1;
                let idx1 = idx0 | 1;

                let e1_0 = *entries.add(((idx0 << l0) & 4095) >> 1);
                let l1_0 = (e1_0 & 15) as u32;
                let sum0 = l0 + l1_0;
                *pair.add(idx0) = if sum0 <= 12 {
                    s0 | (((e1_0 >> 8) as u32) << 8) | (sum0 << 16) | (2 << 24)
                } else {
                    s0 | (l0 << 16) | (1 << 24)
                };

                let e1_1 = *entries.add(((idx1 << l0) & 4095) >> 1);
                let l1_1 = (e1_1 & 15) as u32;
                let sum1 = l0 + l1_1;
                *pair.add(idx1) = if sum1 <= 12 {
                    s0 | (((e1_1 >> 8) as u32) << 8) | (sum1 << 16) | (2 << 24)
                } else {
                    s0 | (l0 << 16) | (1 << 24)
                };
            }
        }
        self.pair_ready = true;
    }
}

/// 解析权重及隐含的最后一个符号，写入栈数组，返回（符号总数，最大码长，消耗字节）。
fn read_weights_into(data: &[u8], weights: &mut [u8; 256]) -> Result<(usize, u32, usize)> {
    let hb = *data.first().ok_or(Error::Corrupt("empty huffman header"))? as usize;
    let mut n = 0usize;
    let used = if hb >= 128 {
        n = hb - 127;
        let bytes = n.div_ceil(2);
        let body = data
            .get(1..1 + bytes)
            .ok_or(Error::Corrupt("huffman weights truncated"))?;
        for i in 0..n {
            let b = body[i >> 1];
            weights[i] = if i & 1 == 0 { b >> 4 } else { b & 15 };
        }
        1 + bytes
    } else {
        let body = data
            .get(1..1 + hb)
            .ok_or(Error::Corrupt("huffman fse truncated"))?;
        let mut probs = [0i16; 16];
        let (plen, al, off) = fse::read_dist_into(body, 15, 6, &mut probs)?;
        let mut cells = [fse::Cell::default(); 64];
        fse::build_weights_into(&probs[..plen], al, &mut cells)?;
        let mut r = RevBits::new(body.get(off..).ok_or(Error::Corrupt("huffman fse"))?)?;
        let mut s1 = r.read(al) as usize;
        let mut s2 = r.read(al) as usize;
        // 快速路径：权重 FSE `al <= 6`，每对状态最多读 12 位，一次 `refill_wide` 可连续解 4 对（最多 48 位 <= 56 位）。
        while r.remaining() >= 48 && n + 8 <= 255 {
            r.refill_wide();
            for _ in 0..4 {
                // SAFETY: `s1 & 63 < 64`、`s2 & 63 < 64` 且 `n + 2 <= 255`。
                unsafe {
                    let c1 = *cells.get_unchecked(s1 & 63);
                    *weights.get_unchecked_mut(n) = c1.sym;
                    n += 1;
                    s1 = c1.base as usize + r.read_wide(c1.nb as u32) as usize;

                    let c2 = *cells.get_unchecked(s2 & 63);
                    *weights.get_unchecked_mut(n) = c2.sym;
                    n += 1;
                    s2 = c2.base as usize + r.read_wide(c2.nb as u32) as usize;
                }
            }
        }
        loop {
            if n > 255 {
                return Err(Error::Corrupt("too many huffman weights"));
            }
            let c = cells[s1 & 63];
            weights[n] = c.sym;
            n += 1;
            s1 = c.base as usize + r.read(c.nb as u32) as usize;
            if r.overflow() {
                if n > 255 {
                    return Err(Error::Corrupt("too many huffman weights"));
                }
                weights[n] = cells[s2 & 63].sym;
                n += 1;
                break;
            }
            if n > 255 {
                return Err(Error::Corrupt("too many huffman weights"));
            }
            let c = cells[s2 & 63];
            weights[n] = c.sym;
            n += 1;
            s2 = c.base as usize + r.read(c.nb as u32) as usize;
            if r.overflow() {
                if n > 255 {
                    return Err(Error::Corrupt("too many huffman weights"));
                }
                weights[n] = cells[s1 & 63].sym;
                n += 1;
                break;
            }
        }
        1 + hb
    };
    if n > 255 {
        return Err(Error::Corrupt("too many huffman weights"));
    }
    let mut sum: u32 = 0;
    for &w in &weights[..n] {
        if w > 11 {
            return Err(Error::Corrupt("huffman weight too large"));
        }
        if w > 0 {
            sum += 1 << (w - 1);
        }
    }
    if sum == 0 {
        return Err(Error::Corrupt("empty huffman tree"));
    }
    let max_bits = 32 - sum.leading_zeros();
    if max_bits > 11 {
        return Err(Error::Corrupt("huffman depth"));
    }
    let rest = (1u32 << max_bits) - sum;
    if rest == 0 || !rest.is_power_of_two() {
        return Err(Error::Corrupt("huffman weights do not complete"));
    }
    weights[n] = (rest.trailing_zeros() + 1) as u8;
    n += 1;
    Ok((n, max_bits, used))
}

#[cfg(test)]
pub(crate) fn check_tree(data: &[u8]) -> Result<(u32, usize)> {
    let mut weights = [0u8; 256];
    read_weights_into(data, &mut weights).map(|(_, bits, used)| (bits, used))
}

/// 解析权重点并直接展开填充到 `table.entries`（2048 项 = 4 KiB），零堆分配。
pub(crate) fn read_tree_into(data: &[u8], table: &mut HuffTable) -> Result<usize> {
    let mut weights = [0u8; 256];
    let (n, max_bits, used) = read_weights_into(data, &mut weights)?;

    let mut counts = [0usize; 12];
    for &w in &weights[..n] {
        counts[w as usize] += 1;
    }

    let mut rank_pos = [0usize; 12];
    let mut pos = 0usize;
    let shift = 11 - max_bits as usize;
    for (w, &cnt) in counts.iter().enumerate().skip(1).take(max_bits as usize) {
        rank_pos[w] = pos;
        pos += cnt << (w - 1 + shift);
    }

    let entries = &mut table.entries;
    let mut len_mass = [0u64; 12];
    for (sym, &w) in weights[..n].iter().enumerate() {
        if w > 0 {
            let wu = w as usize;
            let nb = (max_bits as u16) + 1 - (wu as u16);
            let val = ((sym as u16) << 8) | nb;
            let len = 1usize << (11 - nb as usize);
            len_mass[nb as usize] += len as u64;
            let p = rank_pos[wu];
            // SAFETY: Kraft 和经 `read_weights_into` 严格验证为 `1 << max_bits`，因此 `p + len <= 2048`。
            unsafe {
                let dst = entries.as_mut_ptr().add(p);
                for k in 0..len {
                    *dst.add(k) = val;
                }
            }
            rank_pos[wu] = p + len;
        }
    }
    let mut cum = [0u64; 12];
    let mut acc = 0u64;
    for l in 1..=11 {
        acc += len_mass[l];
        cum[l] = acc;
    }
    let mut pair_hit_num = 0u64;
    for (l1, &m1) in len_mass.iter().enumerate().skip(1) {
        let max_l2 = (12 - l1).min(11);
        pair_hit_num += m1 * cum[max_l2];
    }
    table.pair_ready = false;
    // 精确双符号命中率 P(l1 + l2 <= 12) >= 42% 时启用 12 位双符号表。
    table.pair_worth = pair_hit_num >= ((2048u64 * 2048 * 42) / 100);
    Ok(used)
}

/// 完成单路流尾部解码，写入 `out_ptr..out_ptr + tail_len`（允许目标未初始化）。
///
/// # Safety
/// `out_ptr` 指向至少 `tail_len` 字节的可写内存。
#[inline(always)]
unsafe fn finish_stream_ptr(
    entries: &[u16; 2048],
    r: &mut RevBits<'_>,
    out_ptr: *mut u8,
    tail_len: usize,
) -> Result<()> {
    let tbl = entries.as_ptr();
    // SAFETY: `r.peek(11) & 2047 < 2048` 且 `i < tail_len`。
    unsafe {
        for i in 0..tail_len {
            let e = *tbl.add((r.peek(11) as usize) & 2047);
            r.skip((e & 15) as u32);
            *out_ptr.add(i) = (e >> 8) as u8;
        }
    }
    if r.remaining() != 0 {
        return Err(Error::Corrupt("huffman stream length"));
    }
    Ok(())
}

/// # Safety
/// `out_ptr` 指向至少 `out_len` 字节的可写内存。
unsafe fn decode_single_stream_ptr(
    entries: &[u16; 2048],
    data: &[u8],
    out_ptr: *mut u8,
    out_len: usize,
) -> Result<()> {
    let mut cur = RevCursor::new(data)?;
    let data = &data[..cur.cur.min(data.len())];
    #[cfg(target_arch = "x86_64")]
    if crate::hw::has_bmi2() {
        // SAFETY: 已检测 `bmi2` 且 `out_ptr` 有 `out_len` 字节可写。
        let (done, rem_cur, rem_bo) = unsafe {
            crate::huff_bmi2::decode_1x1_bmi2(entries, data, cur.cur, cur.bit_off, out_ptr, out_len)
        };
        let mut r = RevCursor {
            cur: rem_cur,
            bit_off: rem_bo,
        }
        .into_rev(data);
        return unsafe { finish_stream_ptr(entries, &mut r, out_ptr.add(done), out_len - done) };
    }
    let chunks = out_len / 5;
    let mut done_chunks = 0usize;
    let tbl = entries.as_ptr();
    // SAFETY: `cur.cur >= 8` 且 `done_chunks * 5 + 5 <= out_len`。
    unsafe {
        while done_chunks < chunks && cur.cur >= 8 {
            let mut b = cur.load_msb(data);
            let e0 = *tbl.add((b >> 53) as usize);
            let l0 = (e0 & 15) as u32;
            b <<= l0;
            let e1 = *tbl.add((b >> 53) as usize);
            let l1 = (e1 & 15) as u32;
            b <<= l1;
            let e2 = *tbl.add((b >> 53) as usize);
            let l2 = (e2 & 15) as u32;
            b <<= l2;
            let e3 = *tbl.add((b >> 53) as usize);
            let l3 = (e3 & 15) as u32;
            b <<= l3;
            let e4 = *tbl.add((b >> 53) as usize);
            let l4 = (e4 & 15) as u32;
            cur.advance(l0 + l1 + l2 + l3 + l4);
            let op = out_ptr.add(done_chunks * 5);
            *op = (e0 >> 8) as u8;
            *op.add(1) = (e1 >> 8) as u8;
            *op.add(2) = (e2 >> 8) as u8;
            *op.add(3) = (e3 >> 8) as u8;
            *op.add(4) = (e4 >> 8) as u8;
            done_chunks += 1;
        }
    }
    let done = done_chunks * 5;
    let mut r = cur.into_rev(data);
    // SAFETY: `done <= out_len`。
    unsafe { finish_stream_ptr(entries, &mut r, out_ptr.add(done), out_len - done) }
}

fn stream_parts(data: &[u8], n: usize) -> Result<([&[u8]; 4], usize)> {
    let jt = data.get(..6).ok_or(Error::Corrupt("huffman jump table"))?;
    let s1 = u16::from_le_bytes([jt[0], jt[1]]) as usize;
    let s2 = u16::from_le_bytes([jt[2], jt[3]]) as usize;
    let s3 = u16::from_le_bytes([jt[4], jt[5]]) as usize;
    let body = &data[6..];
    if s1 + s2 + s3 > body.len() {
        return Err(Error::Corrupt("huffman stream sizes"));
    }
    let seg = n.div_ceil(4);
    if seg * 3 > n {
        return Err(Error::Corrupt("huffman 4-stream size"));
    }
    let parts = [
        &body[..s1],
        &body[s1..s1 + s2],
        &body[s1 + s2..s1 + s2 + s3],
        &body[s1 + s2 + s3..],
    ];
    Ok((parts, seg))
}

/// 标量 4 路 12 位双符号回退内核（无 BMI2 架构使用）。
///
/// # Safety
/// `out_ptr` 指向至少 `out_len` 字节的可写内存；`seg * 3 <= out_len`。
#[inline(never)]
unsafe fn decode_4x2_scalar_ptr(
    pair: &[u32; 4096],
    entries: &[u16; 2048],
    parts: [&[u8]; 4],
    seg: usize,
    out_ptr: *mut u8,
    out_len: usize,
) -> Result<()> {
    let (ca, cb, cc, cd) = (
        RevCursor::new(parts[0])?,
        RevCursor::new(parts[1])?,
        RevCursor::new(parts[2])?,
        RevCursor::new(parts[3])?,
    );
    let mut curs = [
        ca.cur.min(parts[0].len()),
        cb.cur.min(parts[1].len()),
        cc.cur.min(parts[2].len()),
        cd.cur.min(parts[3].len()),
    ];
    let mut bos = [
        ca.bit_off & 7,
        cb.bit_off & 7,
        cc.bit_off & 7,
        cd.bit_off & 7,
    ];
    let od_len = out_len - seg * 3;
    // SAFETY: `seg * 3 + od_len == out_len`，4 段输出指针互不重叠。
    let out_ptrs = unsafe {
        [
            out_ptr,
            out_ptr.add(seg),
            out_ptr.add(seg * 2),
            out_ptr.add(seg * 3),
        ]
    };
    let out_lens = [seg, seg, seg, od_len];

    let mut written = [0usize; 4];
    let tbl = pair.as_ptr();
    // SAFETY: 循环确保每路至少 8 字节输入与 8 字节输出余量。
    unsafe {
        while curs[0] >= 8
            && curs[1] >= 8
            && curs[2] >= 8
            && curs[3] >= 8
            && out_lens[0] - written[0] >= 8
            && out_lens[1] - written[1] >= 8
            && out_lens[2] - written[2] >= 8
            && out_lens[3] - written[3] >= 8
        {
            let mut ba = (parts[0].as_ptr().add(curs[0] - 8) as *const u64)
                .read_unaligned()
                .to_le()
                << bos[0];
            let mut bb = (parts[1].as_ptr().add(curs[1] - 8) as *const u64)
                .read_unaligned()
                .to_le()
                << bos[1];
            let mut bc = (parts[2].as_ptr().add(curs[2] - 8) as *const u64)
                .read_unaligned()
                .to_le()
                << bos[2];
            let mut bd = (parts[3].as_ptr().add(curs[3] - 8) as *const u64)
                .read_unaligned()
                .to_le()
                << bos[3];
            let (mut ta, mut tb, mut tc, mut td) = (bos[0], bos[1], bos[2], bos[3]);
            let (mut oa, mut ob, mut oc, mut od) = (
                out_ptrs[0].add(written[0]),
                out_ptrs[1].add(written[1]),
                out_ptrs[2].add(written[2]),
                out_ptrs[3].add(written[3]),
            );

            for step in 0..4 {
                let ea = *tbl.add((ba >> 52) as usize);
                let eb = *tbl.add((bb >> 52) as usize);
                let ec = *tbl.add((bc >> 52) as usize);
                let ed = *tbl.add((bd >> 52) as usize);
                (oa as *mut u16).write_unaligned((ea as u16).to_le());
                (ob as *mut u16).write_unaligned((eb as u16).to_le());
                (oc as *mut u16).write_unaligned((ec as u16).to_le());
                (od as *mut u16).write_unaligned((ed as u16).to_le());
                let ma = ea >> 16;
                let mb = eb >> 16;
                let mc = ec >> 16;
                let md = ed >> 16;
                if step < 3 {
                    ba <<= ma & 15;
                    bb <<= mb & 15;
                    bc <<= mc & 15;
                    bd <<= md & 15;
                }
                ta = ta.wrapping_add(ma);
                tb = tb.wrapping_add(mb);
                tc = tc.wrapping_add(mc);
                td = td.wrapping_add(md);
                oa = oa.add((ma >> 8) as usize);
                ob = ob.add((mb >> 8) as usize);
                oc = oc.add((mc >> 8) as usize);
                od = od.add((md >> 8) as usize);
            }
            written[0] = oa as usize - out_ptrs[0] as usize;
            written[1] = ob as usize - out_ptrs[1] as usize;
            written[2] = oc as usize - out_ptrs[2] as usize;
            written[3] = od as usize - out_ptrs[3] as usize;
            let tota = ta & 63;
            let totb = tb & 63;
            let totc = tc & 63;
            let totd = td & 63;
            curs[0] -= (tota >> 3) as usize;
            curs[1] -= (totb >> 3) as usize;
            curs[2] -= (totc >> 3) as usize;
            curs[3] -= (totd >> 3) as usize;
            bos = [tota & 7, totb & 7, totc & 7, totd & 7];
        }
    }

    for k in 0..4 {
        let mut r = RevCursor {
            cur: curs[k],
            bit_off: bos[k],
        }
        .into_rev(&parts[k][..curs[k]]);
        // SAFETY: `written[k] <= out_lens[k]`。
        unsafe {
            finish_stream_ptr(
                entries,
                &mut r,
                out_ptrs[k].add(written[k]),
                out_lens[k] - written[k],
            )?;
        }
    }
    Ok(())
}

/// 解码 Huffman 字面量直接写入未初始化输出指针 `out_ptr[..out_len]`。
///
/// # Safety
/// `out_ptr` 指向至少 `out_len` 字节的可写内存；返回 `Ok(())` 后 `[out_ptr, out_ptr + out_len)` 已全部初始化。
pub(crate) unsafe fn decode_into_ptr(
    t: &mut HuffTable,
    data: &[u8],
    four: bool,
    out_ptr: *mut u8,
    out_len: usize,
) -> Result<()> {
    if !four {
        // SAFETY: 调用方保证 `out_ptr..out_ptr + out_len` 可写。
        return unsafe { decode_single_stream_ptr(&t.entries, data, out_ptr, out_len) };
    }
    let (parts, seg) = stream_parts(data, out_len)?;
    let od_len = out_len - seg * 3;
    let use_pair = t.pair_worth && (out_len >= 2048 || t.pair_ready);

    #[cfg(target_arch = "x86_64")]
    if crate::hw::has_bmi2() {
        let (ca, cb, cc, cd) = (
            RevCursor::new(parts[0])?,
            RevCursor::new(parts[1])?,
            RevCursor::new(parts[2])?,
            RevCursor::new(parts[3])?,
        );
        let curs = [
            ca.cur.min(parts[0].len()),
            cb.cur.min(parts[1].len()),
            cc.cur.min(parts[2].len()),
            cd.cur.min(parts[3].len()),
        ];
        let bos = [
            ca.bit_off & 7,
            cb.bit_off & 7,
            cc.bit_off & 7,
            cd.bit_off & 7,
        ];
        // SAFETY: `seg * 3 + od_len == out_len`，四段互不重叠。
        let out_ptrs = unsafe {
            [
                out_ptr,
                out_ptr.add(seg),
                out_ptr.add(seg * 2),
                out_ptr.add(seg * 3),
            ]
        };
        let out_lens = [seg, seg, seg, od_len];
        if use_pair {
            t.ensure_pair_table();
            // SAFETY: 已检测 `bmi2`，`pair_entries` 已构造且四段输出互不重叠。
            let (written, rem_curs, rem_bos) = unsafe {
                crate::huff_bmi2::decode_4x2_bmi2(
                    &t.pair_entries,
                    parts,
                    curs,
                    bos,
                    out_ptrs,
                    out_lens,
                )
            };
            for k in 0..4 {
                let mut r = RevCursor {
                    cur: rem_curs[k],
                    bit_off: rem_bos[k],
                }
                .into_rev(&parts[k][..rem_curs[k]]);
                // SAFETY: `written[k] <= out_lens[k]`。
                unsafe {
                    finish_stream_ptr(
                        &t.entries,
                        &mut r,
                        out_ptrs[k].add(written[k]),
                        out_lens[k] - written[k],
                    )?;
                }
            }
            return Ok(());
        } else {
            // SAFETY: 已检测 `bmi2` 且 `out_ptr..out_ptr + out_len` 可写。
            let (done_bytes, rem_curs, rem_bos) = unsafe {
                crate::huff_bmi2::decode_4x1_bmi2(
                    &t.entries, parts, curs, bos, out_ptr, seg, od_len,
                )
            };
            for k in 0..4 {
                let mut r = RevCursor {
                    cur: rem_curs[k],
                    bit_off: rem_bos[k],
                }
                .into_rev(&parts[k][..rem_curs[k]]);
                // SAFETY: `done_bytes <= od_len <= out_lens[k]`。
                unsafe {
                    finish_stream_ptr(
                        &t.entries,
                        &mut r,
                        out_ptrs[k].add(done_bytes),
                        out_lens[k] - done_bytes,
                    )?;
                }
            }
            return Ok(());
        }
    }

    if use_pair {
        t.ensure_pair_table();
        // SAFETY: `out_ptr..out_ptr + out_len` 可写且 `seg * 3 <= out_len`。
        return unsafe {
            decode_4x2_scalar_ptr(&t.pair_entries, &t.entries, parts, seg, out_ptr, out_len)
        };
    }

    // 标量 4 路 11 位回退内核
    let entries = &t.entries;
    let (ca, cb, cc, cd) = (
        RevCursor::new(parts[0])?,
        RevCursor::new(parts[1])?,
        RevCursor::new(parts[2])?,
        RevCursor::new(parts[3])?,
    );
    let mut curs = [
        ca.cur.min(parts[0].len()),
        cb.cur.min(parts[1].len()),
        cc.cur.min(parts[2].len()),
        cd.cur.min(parts[3].len()),
    ];
    let mut bos = [
        ca.bit_off & 7,
        cb.bit_off & 7,
        cc.bit_off & 7,
        cd.bit_off & 7,
    ];
    // SAFETY: 四段互不重叠。
    let out_ptrs = unsafe {
        [
            out_ptr,
            out_ptr.add(seg),
            out_ptr.add(seg * 2),
            out_ptr.add(seg * 3),
        ]
    };
    let out_lens = [seg, seg, seg, od_len];
    let chunks = od_len / 5;
    let mut done_chunks = 0usize;
    let tbl = entries.as_ptr();
    // SAFETY: 每轮确认 4 路输入各剩余 >= 8 字节且输出各剩余 >= 5 字节。
    unsafe {
        while done_chunks < chunks && curs[0] >= 8 && curs[1] >= 8 && curs[2] >= 8 && curs[3] >= 8 {
            let mut ba = (parts[0].as_ptr().add(curs[0] - 8) as *const u64)
                .read_unaligned()
                .to_le()
                << bos[0];
            let mut bb = (parts[1].as_ptr().add(curs[1] - 8) as *const u64)
                .read_unaligned()
                .to_le()
                << bos[1];
            let mut bc = (parts[2].as_ptr().add(curs[2] - 8) as *const u64)
                .read_unaligned()
                .to_le()
                << bos[2];
            let mut bd = (parts[3].as_ptr().add(curs[3] - 8) as *const u64)
                .read_unaligned()
                .to_le()
                << bos[3];
            let (mut ta, mut tb, mut tc, mut td) = (bos[0], bos[1], bos[2], bos[3]);
            let off_b = done_chunks * 5;
            for k in 0..5 {
                let ea = *tbl.add((ba >> 53) as usize) as u32;
                let eb = *tbl.add((bb >> 53) as usize) as u32;
                let ec = *tbl.add((bc >> 53) as usize) as u32;
                let ed = *tbl.add((bd >> 53) as usize) as u32;
                *out_ptrs[0].add(off_b + k) = (ea >> 8) as u8;
                *out_ptrs[1].add(off_b + k) = (eb >> 8) as u8;
                *out_ptrs[2].add(off_b + k) = (ec >> 8) as u8;
                *out_ptrs[3].add(off_b + k) = (ed >> 8) as u8;
                if k < 4 {
                    ba <<= ea & 15;
                    bb <<= eb & 15;
                    bc <<= ec & 15;
                    bd <<= ed & 15;
                }
                ta = ta.wrapping_add(ea);
                tb = tb.wrapping_add(eb);
                tc = tc.wrapping_add(ec);
                td = td.wrapping_add(ed);
            }
            let tota = ta & 63;
            let totb = tb & 63;
            let totc = tc & 63;
            let totd = td & 63;
            curs[0] -= (tota >> 3) as usize;
            curs[1] -= (totb >> 3) as usize;
            curs[2] -= (totc >> 3) as usize;
            curs[3] -= (totd >> 3) as usize;
            bos = [tota & 7, totb & 7, totc & 7, totd & 7];
            done_chunks += 1;
        }
    }
    let done_bytes = done_chunks * 5;
    for k in 0..4 {
        let mut r = RevCursor {
            cur: curs[k],
            bit_off: bos[k],
        }
        .into_rev(&parts[k][..curs[k]]);
        // SAFETY: `done_bytes <= out_lens[k]`。
        unsafe {
            finish_stream_ptr(
                entries,
                &mut r,
                out_ptrs[k].add(done_bytes),
                out_lens[k] - done_bytes,
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn decode_into(
    t: &mut HuffTable,
    data: &[u8],
    four: bool,
    out: &mut [u8],
) -> Result<()> {
    // SAFETY: `out` 为有效可写切片。
    unsafe { decode_into_ptr(t, data, four, out.as_mut_ptr(), out.len()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_huff_handles_stream_tails() {
        let mut checked = 0;
        let mut table = HuffTable::default();
        for n in [
            32, 33, 34, 35, 63, 64, 65, 127, 128, 129, 255, 256, 257, 258, 259, 260, 511, 512, 513,
            1023, 1024, 1025, 2047, 2048, 2049, 4095, 4096, 4097,
        ] {
            for seed in 1..=3 {
                let mut state = seed * 0x123456789u64;
                let data: Vec<u8> = (0..n)
                    .map(|_| {
                        state ^= state << 13;
                        state ^= state >> 7;
                        state ^= state << 17;
                        let x = (state >> 32) as u32 & 4095;
                        match seed {
                            1 => (x % 5) as u8,
                            2 => ((x * x / 4096) / 16) as u8,
                            _ => ((x % 31).min(7)) as u8,
                        }
                    })
                    .collect();
                let Some(encoded) = crate::henc::encode_literals(&data) else {
                    continue;
                };
                let sf = (encoded[0] >> 2) & 3;
                let header = match sf {
                    0 | 1 => 3,
                    2 => 4,
                    _ => 5,
                };
                let used = read_tree_into(&encoded[header..], &mut table).unwrap();
                let mut output = vec![0; n];
                decode_into(&mut table, &encoded[header + used..], sf != 0, &mut output).unwrap();
                assert_eq!(output, data, "n={n} seed={seed}");
                // 也强制验证 4x2 标量路径与默认（BMI2/4x1/4x2）路径位一致
                if sf != 0 {
                    table.ensure_pair_table();
                    let (parts, seg) = stream_parts(&encoded[header + used..], n).unwrap();
                    let mut out_sc = vec![0u8; n];
                    unsafe {
                        decode_4x2_scalar_ptr(
                            &table.pair_entries,
                            &table.entries,
                            parts,
                            seg,
                            out_sc.as_mut_ptr(),
                            n,
                        )
                        .unwrap();
                    }
                    assert_eq!(out_sc, data, "scalar 4x2 mismatch n={n} seed={seed}");
                }
                checked += 1;
            }
        }
        assert!(checked > 30);
    }
}
