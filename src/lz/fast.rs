//! 带 4 字节前缀标签的代际哈希表匹配器（Fast / DoubleFast / Lazy，面向远超 LLC 的超大输入）。
//! 采用无界检原始指针、16B 安全 wildcopy、AVX2 32B 匹配扩展与双位置 5-gram 探测，逻辑与 [`super::Compact`] 严格同构。
use crate::enc::Seq;
use crate::hw::mlen_ptr;

use super::{
    FastCfg, MIN, Position, apply_rep, copy_lits_fast, h_4, h_long, h_short, match_first_ptr,
    match_score, probe_reps, rd, rd_ptr, rd4_ptr,
};

pub(crate) struct Fast<P: Position> {
    long: Vec<P::Candidate>,
    short: Vec<P::Candidate>,
    max_bits: u32,
    active_bits: u32,
    base: usize,
    next_base: usize,
    window_limit: usize,
}

impl<P: Position> Fast<P> {
    pub fn new(dual: bool, bits: u32) -> Self {
        let bits = bits.max(1);
        let empty = P::candidate(0, 0);
        Self {
            long: vec![empty; if dual { 1 << bits } else { 0 }],
            short: vec![empty; 1 << bits],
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
            self.short.resize(1 << want_bits, P::candidate(0, 0));
            if dual {
                self.long.resize(1 << want_bits, P::candidate(0, 0));
            }
            self.short.fill(P::candidate(0, 0));
            self.long.fill(P::candidate(0, 0));
            self.base = 0;
            self.next_base = data_len + 1;
        } else if dual && self.long.len() < (1 << self.max_bits) {
            self.long.resize(1 << self.max_bits, P::candidate(0, 0));
            self.long.fill(P::candidate(0, 0));
            self.short.fill(P::candidate(0, 0));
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
                self.short.fill(P::candidate(0, 0));
                self.long.fill(P::candidate(0, 0));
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
            let candidate = P::candidate(self.base + p + 1, v as u32);
            let mask = (1usize << self.active_bits) - 1;
            // SAFETY: `self.short`（及 `DUAL` 时的 `self.long`）长度至少 `1 << self.active_bits`。
            unsafe {
                *self
                    .short
                    .as_mut_ptr()
                    .add(h_short(v, self.active_bits) & mask) = candidate;
                if DUAL {
                    *self
                        .long
                        .as_mut_ptr()
                        .add(h_long(v, self.active_bits) & mask) = candidate;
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
        let v4 = v as u32;
        let mask = (1usize << self.active_bits) - 1;
        let hs = h_short(v, self.active_bits) & mask;
        let candidate = P::candidate(self.base + i + 1, v4);
        // SAFETY: `hs`/`hl` 均按 `mask` 约束在表容量内。
        let (cs, cl) = unsafe {
            let sp = self.short.as_mut_ptr();
            let cs = *sp.add(hs);
            *sp.add(hs) = candidate;
            let cl = if DUAL {
                let hl = h_long(v, self.active_bits) & mask;
                let lp = self.long.as_mut_ptr();
                let cl = *lp.add(hl);
                *lp.add(hl) = candidate;
                cl
            } else {
                P::candidate(0, 0)
            };
            (cs, cl)
        };
        let mut best = if try_rep {
            probe_reps(
                d,
                i,
                end,
                v4,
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
        let d_ptr = d.as_ptr();
        let mut c_long = usize::MAX;
        if DUAL {
            let (raw, first) = P::unpack(cl);
            if first == v4 && raw > base {
                let c = raw - base - 1;
                if c < i {
                    let off = i - c;
                    if off <= win {
                        c_long = c;
                        // SAFETY: `c < i` 且 `i + 8 <= end <= d.len()`。
                        let l = unsafe { match_first_ptr(d_ptr, c, i, end, v) };
                        if l >= MIN {
                            let s = match_score(l, off, 0);
                            if s > best.0 {
                                best = (s, off, l, 0);
                            }
                        }
                    }
                }
            }
        }
        if !DUAL || best.2 < 24 {
            let (raw, first) = P::unpack(cs);
            if first == v4 && raw > base {
                let c = raw - base - 1;
                if c < i && (!DUAL || c != c_long) {
                    let off = i - c;
                    if off <= win {
                        // SAFETY: `c < i` 且 `i + 8 <= end <= d.len()`。
                        let l = unsafe { match_first_ptr(d_ptr, c, i, end, v) };
                        if l >= cfg.min_match {
                            let s = match_score(l, off, 0);
                            if s > best.0 {
                                best = (s, off, l, 0);
                            }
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
                    let dense_end = (anchor + 32).min(end.saturating_sub(8));
                    while i < dense_end {
                        let v = rd_ptr(d_ptr, i);
                        let v4 = v as u32;
                        let hs0 = h_short(v, bits) & mask;
                        let cs0 = *short_ptr.add(hs0);
                        *short_ptr.add(hs0) = P::candidate(base + i + 1, v4);
                        let (raw0, first0) = P::unpack(cs0);
                        if first0 == v4 && raw0 > base {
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
                        let v1_4 = v1 as u32;
                        let hs1 = h_short(v1, bits) & mask;
                        let cs1 = *short_ptr.add(hs1);
                        *short_ptr.add(hs1) = P::candidate(base + i + 2, v1_4);
                        let (raw1, first1) = P::unpack(cs1);
                        if first1 == v1_4 && raw1 > base {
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

                    if len == 0 {
                        while i + 8 <= end {
                            let v = rd_ptr(d_ptr, i);
                            let v4 = v as u32;
                            let hs = h_short(v, bits) & mask;
                            let cs = *short_ptr.add(hs);
                            *short_ptr.add(hs) = P::candidate(base + i + 1, v4);
                            let (raw, first) = P::unpack(cs);
                            if first == v4 && raw > base {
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
                    *short_ptr.add(h_short(v2, bits) & mask) =
                        P::candidate(base + i + 3, v2 as u32);
                }
                if len > 4 && next_i >= 2 && next_i + 6 <= end {
                    let vp = rd_ptr(d_ptr, next_i - 2);
                    *short_ptr.add(h_short(vp, bits) & mask) =
                        P::candidate(base + next_i - 1, vp as u32);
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
                            *short_ptr.add(h_short(vp, bits) & mask) =
                                P::candidate(base + ni - 1, vp as u32);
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
                        let cl = *long_ptr.add(hl);
                        let cs = *short_ptr.add(hs);
                        let cand = P::candidate(base + i + 1, v4);
                        *long_ptr.add(hl) = cand;
                        *short_ptr.add(hs) = cand;

                        let (raw_l, first_l) = P::unpack(cl);
                        if first_l == v4 && raw_l > base {
                            let c = raw_l - base - 1;
                            if c < i && i - c <= win {
                                let l = match_first_ptr(d_ptr, c, i, end, v);
                                if l >= MIN {
                                    off = i - c;
                                    len = l;
                                    break;
                                }
                            }
                        }

                        let (raw_s, first_s) = P::unpack(cs);
                        if first_s == v4 && raw_s > base {
                            let c = raw_s - base - 1;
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
                                        let v4_nx = v_nx as u32;
                                        let hl2 = h_long(v_nx, bits) & mask;
                                        let cl2 = *long_ptr.add(hl2);
                                        let cand2 = P::candidate(base + i + 2, v4_nx);
                                        *long_ptr.add(hl2) = cand2;
                                        let mut take_nx = false;
                                        let (raw2, first2) = P::unpack(cl2);
                                        if first2 == v4_nx && raw2 > base {
                                            let c2 = raw2 - base - 1;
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
                                                h_4(v4_nx, bits) & mask
                                            };
                                            let cs2 = *short_ptr.add(hs2);
                                            *short_ptr.add(hs2) = cand2;
                                            let (raw2, first2) = P::unpack(cs2);
                                            if first2 == v4_nx && raw2 > base {
                                                let c2 = raw2 - base - 1;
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
                    let c1 = P::candidate(base + i + 2, v1 as u32);
                    let hs1 = if SHORT5 {
                        h_short(v1, bits) & mask
                    } else {
                        h_4(v1 as u32, bits) & mask
                    };
                    *short_ptr.add(hs1) = c1;
                    *long_ptr.add(h_long(v1, bits) & mask) = c1;
                }
                if len > 4 && next_i >= 2 && next_i + 6 <= end {
                    let vp = rd_ptr(d_ptr, next_i - 2);
                    let cp = P::candidate(base + next_i - 1, vp as u32);
                    let hsp = if SHORT5 {
                        h_short(vp, bits) & mask
                    } else {
                        h_4(vp as u32, bits) & mask
                    };
                    *short_ptr.add(hsp) = cp;
                    *long_ptr.add(h_long(vp, bits) & mask) = cp;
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
                            let cp = P::candidate(base + ni - 1, vp as u32);
                            let hsp = if SHORT5 {
                                h_short(vp, bits) & mask
                            } else {
                                h_4(vp as u32, bits) & mask
                            };
                            *short_ptr.add(hsp) = cp;
                            *long_ptr.add(h_long(vp, bits) & mask) = cp;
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
        let mut i = start;
        let mut anchor = start;
        let mut miss = 0usize;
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
                let nx = self.best::<DUAL>(d, i + 1, end, anchor, rep, cfg, true);
                if nx.0 > cur.0 + 6 {
                    i += 1;
                    cur = nx;
                }
                did_lazy = true;
            }
            let (_, off, mut l) = cur;
            // SAFETY: `i > anchor >= 0` 且 `off < i < end <= d.len()`；`lits`/`seqs` 预留充足。
            unsafe {
                while i > anchor && off < i && *d_ptr.add(i - 1) == *d_ptr.add(i - off - 1) {
                    i -= 1;
                    l += 1;
                }
                let ll = i - anchor;
                lit_wp = copy_lits_fast(d_ptr.add(anchor), lit_wp, ll, end - anchor);
                let rep_code = apply_rep(rep, ll, off);
                *seq_wp = Seq {
                    ll: ll as u32,
                    ml: l as u32,
                    off: off as u32,
                    rep_code,
                };
                seq_wp = seq_wp.add(1);
            }
            if !did_lazy && cfg.extra_puts >= 2 {
                self.put::<DUAL>(d, i + 1);
            }
            if l > 4 {
                self.put::<DUAL>(d, i + l - 2);
                if cfg.extra_puts >= 3 {
                    self.put::<DUAL>(d, i + l - 1);
                }
            }
            i += l;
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
