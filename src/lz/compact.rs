//! 紧凑 4B/8B 代际位置表匹配器（Fast / DoubleFast / Lazy）：
//! 采用无界检原始指针、16B 安全 wildcopy、AVX2 32B 匹配扩展与单次 8B 装载双位置 5-gram 探测。
use crate::enc::Seq;
use crate::hw::mlen_ptr;

use super::{
    FastCfg, MIN, Position, apply_rep, copy_lits_fast, h_4, h_long, h_short, match_first_ptr,
    match_score, mlen, probe_reps, rd, rd_ptr, rd4_ptr,
};

pub(crate) struct Compact<P> {
    long: Vec<P>,
    short: Vec<P>,
    max_bits: u32,
    active_bits: u32,
    base: usize,
    next_base: usize,
    window_limit: usize,
}

impl<P: Position> Compact<P> {
    pub fn new(dual: bool, bits: u32) -> Self {
        let bits = bits.max(1);
        Self {
            long: vec![P::EMPTY; if dual { 1 << bits } else { 0 }],
            short: vec![P::EMPTY; 1 << bits],
            max_bits: bits,
            active_bits: bits,
            base: 0,
            next_base: 0,
            window_limit: (u32::MAX - 3) as usize,
        }
    }

    pub fn prepare(&mut self, data_len: usize, active_bits: u32, dual: bool, window_limit: usize) {
        let want_bits = active_bits.max(1);
        if want_bits > self.max_bits {
            self.max_bits = want_bits;
            self.short.resize(1 << want_bits, P::EMPTY);
            if dual {
                self.long.resize(1 << want_bits, P::EMPTY);
            }
            self.short.fill(P::EMPTY);
            self.long.fill(P::EMPTY);
            self.base = 0;
            self.next_base = data_len + 1;
        } else if dual && self.long.len() < (1 << self.max_bits) {
            self.long.resize(1 << self.max_bits, P::EMPTY);
            self.long.fill(P::EMPTY);
            self.short.fill(P::EMPTY);
            self.base = 0;
            self.next_base = data_len + 1;
        } else {
            let overflow = if P::WIDE {
                self.next_base.checked_add(data_len + 2).is_none()
            } else {
                self.next_base
                    .checked_add(data_len + 2)
                    .is_none_or(|n| n > u32::MAX as usize)
            };
            if overflow {
                self.short.fill(P::EMPTY);
                self.long.fill(P::EMPTY);
                self.base = 0;
                self.next_base = data_len + 1;
            } else {
                self.base = self.next_base;
                self.next_base += data_len + 1;
            }
        }
        self.active_bits = want_bits.min(self.max_bits);
        self.window_limit = window_limit.min((u32::MAX - 3) as usize);
    }

    #[inline(always)]
    fn put<const DUAL: bool>(&mut self, d: &[u8], p: usize) {
        if p + 8 <= d.len() {
            let v = rd(d, p);
            let raw = P::from_raw(self.base + p + 1);
            let mask = (1usize << self.active_bits) - 1;
            // SAFETY: `self.short`（及 `DUAL` 时的 `self.long`）长度至少 `1 << self.active_bits`。
            unsafe {
                *self
                    .short
                    .as_mut_ptr()
                    .add(h_short(v, self.active_bits) & mask) = raw;
                if DUAL {
                    *self
                        .long
                        .as_mut_ptr()
                        .add(h_long(v, self.active_bits) & mask) = raw;
                }
            }
        }
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn best<const DUAL: bool>(
        &mut self,
        d: &[u8],
        i: usize,
        end: usize,
        anchor: usize,
        rep: &[usize; 3],
        cfg: FastCfg,
        try_rep: bool,
    ) -> (isize, usize, usize) {
        let v = rd(d, i);
        let mask = (1usize << self.active_bits) - 1;
        let hs = h_short(v, self.active_bits) & mask;
        let pv = P::from_raw(self.base + i + 1);
        // SAFETY: `hs`/`hl` 均按 `mask` 约束在表容量内。
        let (cs, cl) = unsafe {
            let sp = self.short.as_mut_ptr();
            let cs = (*sp.add(hs)).to_raw();
            *sp.add(hs) = pv;
            let cl = if DUAL {
                let hl = h_long(v, self.active_bits) & mask;
                let lp = self.long.as_mut_ptr();
                let cl = (*lp.add(hl)).to_raw();
                *lp.add(hl) = pv;
                cl
            } else {
                0
            };
            (cs, cl)
        };
        let mut best = if try_rep {
            probe_reps(
                d,
                i,
                end,
                v as u32,
                i > anchor,
                self.window_limit,
                rep,
                cfg.all_reps,
            )
        } else {
            (isize::MIN, 0, 0, 0)
        };
        let base = self.base;
        let win = self.window_limit;
        if DUAL && cl > base {
            let c = cl - base - 1;
            if c < i {
                let off = i - c;
                if off <= win {
                    let len = mlen(d, c, i, end);
                    if len >= MIN {
                        let s = match_score(len, off, 0);
                        if s > best.0 {
                            best = (s, off, len, 0);
                        }
                    }
                }
            }
        }
        if (!DUAL || best.2 < 24) && cs > base {
            let c = cs - base - 1;
            if c < i {
                let off = i - c;
                if off <= win {
                    let len = mlen(d, c, i, end);
                    if len >= cfg.min_match {
                        let s = match_score(len, off, 0);
                        if s > best.0 {
                            best = (s, off, len, 0);
                        }
                    }
                }
            }
        }
        (best.0, best.1, best.2)
    }

    pub fn parse(
        &mut self,
        d: &[u8],
        (start, end): (usize, usize),
        cfg: FastCfg,
        rep: &mut [usize; 3],
        seqs: &mut Vec<Seq>,
        lits: &mut Vec<u8>,
    ) -> usize {
        if !cfg.dual && !cfg.all_reps && cfg.lazy_limit == 0 && cfg.min_match == 5 {
            self.parse_fast_l1(d, (start, end), cfg, rep, seqs, lits)
        } else if cfg.dual && cfg.lazy_limit == 0 && !self.long.is_empty() {
            if cfg.min_match >= 5 {
                self.parse_dfast::<true>(d, (start, end), cfg, rep, seqs, lits)
            } else {
                self.parse_dfast::<false>(d, (start, end), cfg, rep, seqs, lits)
            }
        } else if cfg.dual && !self.long.is_empty() {
            self.parse_inner::<true>(d, (start, end), cfg, rep, seqs, lits)
        } else {
            self.parse_inner::<false>(d, (start, end), cfg, rep, seqs, lits)
        }
    }

    #[inline(never)]
    fn parse_fast_l1(
        &mut self,
        d: &[u8],
        (start, end): (usize, usize),
        _cfg: FastCfg,
        rep: &mut [usize; 3],
        seqs: &mut Vec<Seq>,
        lits: &mut Vec<u8>,
    ) -> usize {
        if end > d.len() || end.saturating_sub(start) < 8 {
            return start;
        }
        let span = end - start;
        lits.reserve(span + 32);
        seqs.reserve(span / 4 + 16);

        let d_ptr = d.as_ptr();
        let base = self.base;
        let win = self.window_limit;
        let bits = self.active_bits;
        let mask = (1usize << bits) - 1;
        debug_assert!(self.short.len() > mask);
        let short_ptr = self.short.as_mut_ptr();
        let lits_base = lits.as_mut_ptr();
        let seqs_base = seqs.as_mut_ptr();
        let mut lit_wp = unsafe { lits_base.add(lits.len()) };
        let mut seq_wp = unsafe { seqs_base.add(seqs.len()) };
        let (mut i, mut anchor) = (start, start);

        // SAFETY: 所有 `d_ptr` 读均满足 `p + 8 <= end <= d.len()` 或 `p + 4 <= end` 或 `0 <= p < end`；
        // `short_ptr` 索引均经 `& mask` 约束；`lits`/`seqs` 预留余量覆盖单块全部输出及 16B wildcopy。
        unsafe {
            while i + 8 <= end {
                let mut off = 0usize;
                let mut len = 0usize;
                let mut is_rep_next = false;

                let r0 = rep[0];
                if r0 >= 1
                    && r0 <= i + 1
                    && r0 <= win
                    && rd4_ptr(d_ptr, i + 1 - r0) == rd4_ptr(d_ptr, i + 1)
                {
                    off = r0;
                    len = 4 + mlen_ptr(d_ptr, i + 5 - r0, i + 5, end);
                    is_rep_next = true;
                }

                if len == 0 {
                    // 阶段 1（密集 32B 窗口）：单次 8B 装载零访存同时探测 `i` 与 `i + 1` 两个 5-gram
                    let dense_end = (anchor + 32).min(end.saturating_sub(8));
                    while i < dense_end {
                        let v = rd_ptr(d_ptr, i);
                        let hs0 = h_short(v, bits) & mask;
                        let raw0 = (*short_ptr.add(hs0)).to_raw();
                        *short_ptr.add(hs0) = P::from_raw(base + i + 1);
                        if raw0 > base {
                            let c = raw0 - base - 1;
                            if c < i && i - c <= win {
                                let diff = rd_ptr(d_ptr, c) ^ v;
                                if (diff & 0x00FF_FFFF_FFFF) == 0 {
                                    off = i - c;
                                    let tail = ((diff >> 40) as u32).trailing_zeros() >> 3;
                                    len = if tail < 3 {
                                        5 + tail as usize
                                    } else {
                                        8 + mlen_ptr(d_ptr, c + 8, i + 8, end)
                                    };
                                    break;
                                }
                            }
                        }

                        let v1 = v >> 8;
                        let hs1 = h_short(v1, bits) & mask;
                        let raw1 = (*short_ptr.add(hs1)).to_raw();
                        *short_ptr.add(hs1) = P::from_raw(base + i + 2);
                        if raw1 > base {
                            let c1 = raw1 - base - 1;
                            let i1 = i + 1;
                            if c1 < i1 && i1 - c1 <= win {
                                let v1_full = rd_ptr(d_ptr, i1);
                                let diff = rd_ptr(d_ptr, c1) ^ v1_full;
                                if (diff & 0x00FF_FFFF_FFFF) == 0 {
                                    i = i1;
                                    off = i1 - c1;
                                    let tail = ((diff >> 40) as u32).trailing_zeros() >> 3;
                                    len = if tail < 3 {
                                        5 + tail as usize
                                    } else {
                                        8 + mlen_ptr(d_ptr, c1 + 8, i1 + 8, end)
                                    };
                                    break;
                                }
                            }
                        }
                        i += 2;
                    }

                    // 阶段 2（加速步进窗口）：按 `step = 1 + ((i - anchor) >> 5)` 跳过高熵区
                    if len == 0 {
                        while i + 8 <= end {
                            let v = rd_ptr(d_ptr, i);
                            let hs = h_short(v, bits) & mask;
                            let raw = (*short_ptr.add(hs)).to_raw();
                            *short_ptr.add(hs) = P::from_raw(base + i + 1);
                            if raw > base {
                                let c = raw - base - 1;
                                if c < i && i - c <= win {
                                    let diff = rd_ptr(d_ptr, c) ^ v;
                                    if (diff & 0x00FF_FFFF_FFFF) == 0 {
                                        off = i - c;
                                        let tail = ((diff >> 40) as u32).trailing_zeros() >> 3;
                                        len = if tail < 3 {
                                            5 + tail as usize
                                        } else {
                                            8 + mlen_ptr(d_ptr, c + 8, i + 8, end)
                                        };
                                        break;
                                    }
                                }
                            }
                            i += 1 + ((i - anchor) >> 5);
                        }
                    }
                    if len == 0 {
                        break;
                    }
                }

                if is_rep_next {
                    i += 1;
                    while i > anchor + 1 && off < i && *d_ptr.add(i - 1) == *d_ptr.add(i - off - 1)
                    {
                        i -= 1;
                        len += 1;
                    }
                } else {
                    while i > anchor && off < i && *d_ptr.add(i - 1) == *d_ptr.add(i - off - 1) {
                        i -= 1;
                        len += 1;
                    }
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

                let next_i = i + len;
                if len >= 12 && i + 10 <= end {
                    let v2 = rd_ptr(d_ptr, i + 2);
                    *short_ptr.add(h_short(v2, bits) & mask) = P::from_raw(base + i + 3);
                }
                if len > 4 && next_i >= 2 && next_i + 6 <= end {
                    let vp = rd_ptr(d_ptr, next_i - 2);
                    *short_ptr.add(h_short(vp, bits) & mask) = P::from_raw(base + next_i - 1);
                }
                i = next_i;
                anchor = i;
                while i + 8 <= end {
                    let r1 = rep[1];
                    if r1 >= 1
                        && r1 <= i
                        && r1 <= win
                        && rd4_ptr(d_ptr, i - r1) == rd4_ptr(d_ptr, i)
                    {
                        let rlen = 4 + mlen_ptr(d_ptr, i + 4 - r1, i + 4, end);
                        let rcode = apply_rep(rep, 0, r1);
                        *seq_wp = Seq {
                            ll: 0,
                            ml: rlen as u32,
                            off: r1 as u32,
                            rep_code: rcode,
                        };
                        seq_wp = seq_wp.add(1);
                        let ni = i + rlen;
                        if ni >= 2 && ni + 6 <= end {
                            let vp = rd_ptr(d_ptr, ni - 2);
                            *short_ptr.add(h_short(vp, bits) & mask) = P::from_raw(base + ni - 1);
                        }
                        i = ni;
                        anchor = i;
                    } else {
                        break;
                    }
                }
            }
            lits.set_len(lit_wp.offset_from(lits_base) as usize);
            seqs.set_len(seq_wp.offset_from(seqs_base) as usize);
        }
        anchor
    }

    #[inline(never)]
    fn parse_dfast<const SHORT5: bool>(
        &mut self,
        d: &[u8],
        (start, end): (usize, usize),
        _cfg: FastCfg,
        rep: &mut [usize; 3],
        seqs: &mut Vec<Seq>,
        lits: &mut Vec<u8>,
    ) -> usize {
        if end > d.len() || end.saturating_sub(start) < 8 {
            return start;
        }
        let span = end - start;
        lits.reserve(span + 32);
        seqs.reserve(span / 4 + 16);

        let d_ptr = d.as_ptr();
        let base = self.base;
        let win = self.window_limit;
        let bits = self.active_bits;
        let mask = (1usize << bits) - 1;
        debug_assert!(self.short.len() > mask && self.long.len() > mask);
        let short_ptr = self.short.as_mut_ptr();
        let long_ptr = self.long.as_mut_ptr();
        let lits_base = lits.as_mut_ptr();
        let seqs_base = seqs.as_mut_ptr();
        let mut lit_wp = unsafe { lits_base.add(lits.len()) };
        let mut seq_wp = unsafe { seqs_base.add(seqs.len()) };
        let (mut i, mut anchor) = (start, start);

        // SAFETY: 所有指针访问均有显式 `end <= d.len()` 与 `& mask` 约束；输出预留充足。
        unsafe {
            while i + 8 <= end {
                let mut off = 0usize;
                let mut len = 0usize;
                let mut is_rep_next = false;

                let r0 = rep[0];
                if r0 >= 1
                    && r0 <= i + 1
                    && r0 <= win
                    && rd4_ptr(d_ptr, i + 1 - r0) == rd4_ptr(d_ptr, i + 1)
                {
                    off = r0;
                    len = 4 + mlen_ptr(d_ptr, i + 5 - r0, i + 5, end);
                    is_rep_next = true;
                }

                if len == 0 {
                    while i + 8 <= end {
                        let v = rd_ptr(d_ptr, i);
                        let v4 = v as u32;
                        let hl = h_long(v, bits) & mask;
                        let hs = if SHORT5 {
                            h_short(v, bits) & mask
                        } else {
                            h_4(v4, bits) & mask
                        };
                        let cl = (*long_ptr.add(hl)).to_raw();
                        let cs = (*short_ptr.add(hs)).to_raw();
                        let pv = P::from_raw(base + i + 1);
                        *long_ptr.add(hl) = pv;
                        *short_ptr.add(hs) = pv;

                        if cl > base {
                            let c = cl - base - 1;
                            if c < i && i - c <= win {
                                let l = match_first_ptr(d_ptr, c, i, end, v);
                                if l >= MIN {
                                    off = i - c;
                                    len = l;
                                    break;
                                }
                            }
                        }

                        if cs > base {
                            let c = cs - base - 1;
                            if c < i && i - c <= win {
                                let l = match_first_ptr(d_ptr, c, i, end, v);
                                let o = i - c;
                                let ok = if SHORT5 {
                                    l >= 5
                                } else {
                                    l >= 5 || (l == 4 && o < (1 << 17))
                                };
                                if ok {
                                    off = o;
                                    len = l;
                                    if i + 9 <= end {
                                        let v_nx = rd_ptr(d_ptr, i + 1);
                                        let hl2 = h_long(v_nx, bits) & mask;
                                        let cl2 = (*long_ptr.add(hl2)).to_raw();
                                        let p2 = P::from_raw(base + i + 2);
                                        *long_ptr.add(hl2) = p2;
                                        let mut take_nx = false;
                                        if cl2 > base {
                                            let c2 = cl2 - base - 1;
                                            if c2 <= i && (i + 1 - c2) <= win {
                                                let l2 =
                                                    match_first_ptr(d_ptr, c2, i + 1, end, v_nx);
                                                let o2 = i + 1 - c2;
                                                if l2 > len + 1
                                                    || (l2 == len + 1 && o2 < off.saturating_mul(8))
                                                    || (l2 == len && o2.saturating_mul(16) < off)
                                                {
                                                    i += 1;
                                                    off = o2;
                                                    len = l2;
                                                    take_nx = true;
                                                }
                                            }
                                        }
                                        if !take_nx && len <= 5 {
                                            let hs2 = if SHORT5 {
                                                h_short(v_nx, bits) & mask
                                            } else {
                                                h_4(v_nx as u32, bits) & mask
                                            };
                                            let cs2 = (*short_ptr.add(hs2)).to_raw();
                                            *short_ptr.add(hs2) = p2;
                                            if cs2 > base {
                                                let c2 = cs2 - base - 1;
                                                if c2 <= i && (i + 1 - c2) <= win {
                                                    let l2 = match_first_ptr(
                                                        d_ptr,
                                                        c2,
                                                        i + 1,
                                                        end,
                                                        v_nx,
                                                    );
                                                    let o2 = i + 1 - c2;
                                                    if l2 > len + 1
                                                        || (l2 == len + 1
                                                            && o2 < off.saturating_mul(8))
                                                        || (l2 == len
                                                            && o2.saturating_mul(16) < off)
                                                    {
                                                        i += 1;
                                                        off = o2;
                                                        len = l2;
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    break;
                                }
                            }
                        }

                        // 零源访存探测 `i + 1` 的主重复偏移 `rep[0]`（复用已加载寄存器 `v >> 8`）
                        let step = 1 + ((i - anchor) >> 6);
                        if step == 1
                            && r0 >= 1
                            && r0 <= i + 1
                            && r0 <= win
                            && rd4_ptr(d_ptr, i + 1 - r0) == ((v >> 8) as u32)
                        {
                            off = r0;
                            len = 4 + mlen_ptr(d_ptr, i + 5 - r0, i + 5, end);
                            is_rep_next = true;
                            break;
                        }
                        i += step;
                    }
                    if len == 0 {
                        break;
                    }
                }

                if is_rep_next {
                    i += 1;
                    while i > anchor + 1 && off < i && *d_ptr.add(i - 1) == *d_ptr.add(i - off - 1)
                    {
                        i -= 1;
                        len += 1;
                    }
                } else {
                    while i > anchor && off < i && *d_ptr.add(i - 1) == *d_ptr.add(i - off - 1) {
                        i -= 1;
                        len += 1;
                    }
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

                let next_i = i + len;
                if i + 9 <= end {
                    let v1 = rd_ptr(d_ptr, i + 1);
                    let p1 = P::from_raw(base + i + 2);
                    let hs1 = if SHORT5 {
                        h_short(v1, bits) & mask
                    } else {
                        h_4(v1 as u32, bits) & mask
                    };
                    *short_ptr.add(hs1) = p1;
                    *long_ptr.add(h_long(v1, bits) & mask) = p1;
                }
                if len > 4 && next_i >= 2 && next_i + 6 <= end {
                    let vp = rd_ptr(d_ptr, next_i - 2);
                    let pp = P::from_raw(base + next_i - 1);
                    let hsp = if SHORT5 {
                        h_short(vp, bits) & mask
                    } else {
                        h_4(vp as u32, bits) & mask
                    };
                    *short_ptr.add(hsp) = pp;
                    *long_ptr.add(h_long(vp, bits) & mask) = pp;
                }
                i = next_i;
                anchor = i;
                while i + 8 <= end {
                    let r1 = rep[1];
                    if r1 >= 1
                        && r1 <= i
                        && r1 <= win
                        && rd4_ptr(d_ptr, i - r1) == rd4_ptr(d_ptr, i)
                    {
                        let rlen = 4 + mlen_ptr(d_ptr, i + 4 - r1, i + 4, end);
                        let rcode = apply_rep(rep, 0, r1);
                        *seq_wp = Seq {
                            ll: 0,
                            ml: rlen as u32,
                            off: r1 as u32,
                            rep_code: rcode,
                        };
                        seq_wp = seq_wp.add(1);
                        let ni = i + rlen;
                        if ni >= 2 && ni + 6 <= end {
                            let vp = rd_ptr(d_ptr, ni - 2);
                            let pp = P::from_raw(base + ni - 1);
                            let hsp = if SHORT5 {
                                h_short(vp, bits) & mask
                            } else {
                                h_4(vp as u32, bits) & mask
                            };
                            *short_ptr.add(hsp) = pp;
                            *long_ptr.add(h_long(vp, bits) & mask) = pp;
                        }
                        i = ni;
                        anchor = i;
                    } else {
                        break;
                    }
                }
            }
            lits.set_len(lit_wp.offset_from(lits_base) as usize);
            seqs.set_len(seq_wp.offset_from(seqs_base) as usize);
        }
        anchor
    }

    #[inline(never)]
    fn parse_inner<const DUAL: bool>(
        &mut self,
        d: &[u8],
        (start, end): (usize, usize),
        cfg: FastCfg,
        rep: &mut [usize; 3],
        seqs: &mut Vec<Seq>,
        lits: &mut Vec<u8>,
    ) -> usize {
        if end > d.len() || end.saturating_sub(start) < 8 {
            return start;
        }
        let span = end - start;
        lits.reserve(span + 32);
        seqs.reserve(span / 4 + 16);

        let d = &d[..end];
        let d_ptr = d.as_ptr();
        let lits_base = lits.as_mut_ptr();
        let seqs_base = seqs.as_mut_ptr();
        let mut lit_wp = unsafe { lits_base.add(lits.len()) };
        let mut seq_wp = unsafe { seqs_base.add(seqs.len()) };
        let (mut i, mut anchor, mut miss) = (start, start, 0);
        while i + 8 <= end {
            let mut cur = self.best::<DUAL>(d, i, end, anchor, rep, cfg, miss <= 1);
            if cur.2 < MIN {
                i += 1 + (miss >> cfg.miss_shift);
                miss += 1;
                continue;
            }
            miss = 0;
            let mut did_lazy = false;
            if DUAL && cur.2 < cfg.lazy_limit && i + 9 <= end {
                let next = self.best::<DUAL>(d, i + 1, end, anchor, rep, cfg, true);
                if next.0 > cur.0 + 6 {
                    i += 1;
                    cur = next;
                }
                did_lazy = true;
            }
            let (_, off, mut len) = cur;
            // SAFETY: `i > anchor >= 0` 且 `off < i < end <= d.len()`；`lits`/`seqs` 预留充足。
            unsafe {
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
            }
            if !did_lazy && cfg.extra_puts >= 2 {
                self.put::<DUAL>(d, i + 1);
            }
            if len > 4 {
                self.put::<DUAL>(d, i + len - 2);
                if cfg.extra_puts >= 3 {
                    self.put::<DUAL>(d, i + len - 1);
                }
            }
            i += len;
            anchor = i;
        }
        // SAFETY: `lit_wp`/`seq_wp` 精确推进了本次块内写入的元素数量。
        unsafe {
            lits.set_len(lit_wp.offset_from(lits_base) as usize);
            seqs.set_len(seq_wp.offset_from(seqs_base) as usize);
        }
        anchor
    }
}
