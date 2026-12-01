//! 位读取器：寄存器缓冲正向读取器（FSE 表头）与无界检反向位流游标（块内数据，从末尾哨兵位往前读）。
use core::marker::PhantomData;

use crate::{Error, Result};

/// 64 位寄存器缓冲正向位读取器：消除逐符号 8 字节重装载与切片越界检查。
pub(crate) struct FwdBits<'a> {
    ptr: *const u8,
    end: *const u8,
    total_len: usize,
    pos: usize,
    buf: u64,
    have: u32,
    _marker: PhantomData<&'a [u8]>,
}

impl<'a> FwdBits<'a> {
    #[inline(always)]
    pub fn new(data: &'a [u8]) -> Self {
        let ptr = data.as_ptr();
        // SAFETY: `end` 为 `data` 尾指针。
        let end = unsafe { ptr.add(data.len()) };
        Self {
            ptr,
            end,
            total_len: data.len(),
            pos: 0,
            buf: 0,
            have: 0,
            _marker: PhantomData,
        }
    }

    #[inline(always)]
    fn refill(&mut self) {
        // 不变量：`self.buf` 中所有 `>= self.have` 的高位恒为 0。
        if self.have <= 32 {
            let rem = self.end as usize - self.ptr as usize;
            if rem >= 4 {
                // SAFETY: `rem >= 4`，4 字节非对齐读取合法；`u32 as u64` 高 32 位恒为 0，不污染 `>= have + 32`。
                let w = unsafe { (self.ptr as *const u32).read_unaligned().to_le() as u64 };
                self.buf |= w << self.have;
                // SAFETY: `rem >= 4`。
                self.ptr = unsafe { self.ptr.add(4) };
                self.have += 32;
            } else if rem > 0 {
                // SAFETY: 循环保证 `self.ptr < self.end`。
                unsafe {
                    while self.have <= 56 && self.ptr < self.end {
                        self.buf |= (*self.ptr as u64) << self.have;
                        self.ptr = self.ptr.add(1);
                        self.have += 8;
                    }
                }
            }
        }
    }

    #[inline(always)]
    pub fn peek(&mut self, n: u32) -> u32 {
        debug_assert!(n <= 32);
        self.refill();
        (self.buf & ((1u64 << n) - 1)) as u32
    }

    #[inline(always)]
    pub fn skip(&mut self, n: u32) {
        debug_assert!(n <= 32);
        self.pos += n as usize;
        self.buf >>= n;
        self.have = self.have.saturating_sub(n);
    }

    #[inline(always)]
    pub fn read(&mut self, n: u32) -> u32 {
        let v = self.peek(n);
        self.skip(n);
        v
    }

    /// 已消耗的字节数（向上取整）；读过头则报错。
    #[inline(always)]
    pub fn bytes_used(&self) -> Result<usize> {
        let b = self.pos.div_ceil(8);
        if b > self.total_len {
            return Err(Error::Corrupt("fse header truncated"));
        }
        Ok(b)
    }
}

/// 反向位读取器：从末尾哨兵位往前读，64 位缓冲高位对齐，读空后补 0 并记为越界。
pub(crate) struct RevBits<'a> {
    data: &'a [u8],
    /// 还没装进缓冲的字节数(`data[..idx]`)。
    idx: usize,
    buf: u64,
    have: u32,
    /// 剩余有效位数；读过头会变负。
    rem: i64,
}

impl<'a> RevBits<'a> {
    #[inline(always)]
    pub fn new(data: &'a [u8]) -> Result<Self> {
        let last = *data.last().ok_or(Error::Corrupt("empty bitstream"))?;
        if last == 0 {
            return Err(Error::Corrupt("bitstream without end mark"));
        }
        let lz = last.leading_zeros();
        let have = 7 - lz;
        let idx = data.len() - 1;
        Ok(Self {
            data,
            idx,
            buf: ((last as u64) << 56) << (lz + 1),
            have,
            rem: have as i64 + 8 * idx as i64,
        })
    }

    #[inline(always)]
    fn refill(&mut self) {
        if self.have < 32 {
            if self.idx >= 4 {
                // SAFETY: `self.idx <= self.data.len()` 且 `self.idx >= 4`。
                let w = unsafe {
                    (self.data.as_ptr().add(self.idx - 4) as *const u32)
                        .read_unaligned()
                        .to_le()
                };
                self.buf |= (w as u64) << (32 - self.have);
                self.have += 32;
                self.idx -= 4;
            } else {
                while self.have <= 56 && self.idx > 0 {
                    self.idx -= 1;
                    // SAFETY: `self.idx < self.data.len()`。
                    let b = unsafe { *self.data.get_unchecked(self.idx) };
                    self.buf |= (b as u64) << (56 - self.have);
                    self.have += 8;
                }
            }
        }
    }

    /// 补到至少 56 位（数据够时）。
    #[inline(always)]
    pub fn refill_wide(&mut self) {
        if self.have < 56 {
            if self.idx >= 8 {
                // SAFETY: `self.idx <= self.data.len()` 且 `self.idx >= 8`。
                let w = unsafe {
                    (self.data.as_ptr().add(self.idx - 8) as *const u64)
                        .read_unaligned()
                        .to_le()
                };
                let k = (63 - self.have) >> 3; // 1..=7 字节
                self.buf |= (w >> (64 - 8 * k)) << (64 - self.have - 8 * k);
                self.have += 8 * k;
                self.idx -= k as usize;
            } else {
                while self.have <= 56 && self.idx > 0 {
                    self.idx -= 1;
                    // SAFETY: `self.idx < self.data.len()`。
                    let b = unsafe { *self.data.get_unchecked(self.idx) };
                    self.buf |= (b as u64) << (56 - self.have);
                    self.have += 8;
                }
            }
        }
    }

    /// 一次读 `n` 位(n ≤ 56)，先读到的在高位。调用方保证刚 `refill_wide` 过。
    #[inline(always)]
    pub fn read_wide(&mut self, n: u32) -> u64 {
        let v = (self.buf >> 8) >> (56 - n);
        self.skip(n);
        v
    }

    #[inline(always)]
    pub fn read(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        let v = self.peek(n);
        self.skip(n);
        v
    }

    #[inline(always)]
    pub fn peek(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        self.refill();
        (self.buf >> (64 - n)) as u32
    }

    #[inline(always)]
    pub fn skip(&mut self, n: u32) {
        self.buf <<= n;
        self.have = self.have.saturating_sub(n);
        self.rem -= n as i64;
    }

    #[inline(always)]
    pub fn overflow(&self) -> bool {
        self.rem < 0
    }

    #[inline(always)]
    pub fn remaining(&self) -> i64 {
        self.rem
    }
}

/// 反向位流快速游标：`data[..cur]` 为未消费区，其中最高字节 `data[cur - 1]` 已消费顶部 `bit_off`（0..8）位。
/// 在 `cur >= 8` 时可零分支读取至少 57 位并前进。
#[derive(Clone, Copy)]
pub(crate) struct RevCursor {
    pub cur: usize,
    pub bit_off: u32,
}

impl RevCursor {
    #[inline(always)]
    pub fn new(data: &[u8]) -> Result<Self> {
        let last = *data.last().ok_or(Error::Corrupt("empty bitstream"))?;
        if last == 0 {
            return Err(Error::Corrupt("bitstream without end mark"));
        }
        let lz = last.leading_zeros();
        if lz == 7 {
            Ok(Self {
                cur: data.len() - 1,
                bit_off: 0,
            })
        } else {
            Ok(Self {
                cur: data.len(),
                bit_off: lz + 1,
            })
        }
    }

    /// 要求 `8 <= self.cur <= data.len()`：返回高位对齐的 64 位窗，至少前 57 位有效。
    #[inline(always)]
    pub fn load_msb(self, data: &[u8]) -> u64 {
        debug_assert!(self.cur >= 8 && self.cur <= data.len());
        // SAFETY: 调试断言与调用方不变量保证 `8 <= self.cur <= data.len()`。
        let w = unsafe {
            (data.as_ptr().add(self.cur - 8) as *const u64)
                .read_unaligned()
                .to_le()
        };
        w << self.bit_off
    }

    /// 要求 `self.cur >= 8` 且 `bits <= 56`：推进 `bits` 位，保证不越界。
    #[inline(always)]
    pub fn advance(&mut self, bits: u32) {
        let total = self.bit_off + bits;
        self.cur -= (total >> 3) as usize;
        self.bit_off = total & 7;
    }

    #[inline(always)]
    pub fn into_rev(self, data: &[u8]) -> RevBits<'_> {
        if self.bit_off == 0 {
            RevBits {
                data,
                idx: self.cur,
                buf: 0,
                have: 0,
                rem: 8 * self.cur as i64,
            }
        } else {
            let idx = self.cur - 1;
            let have = 8 - self.bit_off;
            let b = data[idx];
            RevBits {
                data,
                idx,
                buf: ((b as u64) << 56) << self.bit_off,
                have,
                rem: have as i64 + 8 * idx as i64,
            }
        }
    }
}
