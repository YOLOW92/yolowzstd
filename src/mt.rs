//! 零依赖多核并行分帧压缩与多帧并行解压调度（常驻线程池 + 零清零未初始化直写 + 无锁工作窃取）。
//!
//! - 编码端：将大输入切分为对齐块大小的独立切片，通过常驻线程池与原子计数器无锁分发，
//!   每核复用 [`EncCore`] 与预分配槽位，输出合法串联 Zstd 帧。
//! - 解码端：先按块头线性扫描出帧边界（零解压开销），当存在多帧且输出受 `max_out` 约束时，
//!   在 `out` 预留的未初始化空间内切分互不重叠指针段并并发解码，全部成功后一次性 `set_len`，
//!   彻底消除主线程 200+ MB 单线程 `memset(0)` 与每帧 `Mutex` 开销。
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::dec::{
    DecompressOptions, State, decompress_frame_into_ptr, decompress_with_state, parse_frame_header,
};
use crate::enc::{BLOCK, CompressOptions, EncCore};
use crate::pool;
use crate::resources::{resolve_dec_threads, resolve_enc_threads};
use crate::{Error, Result};

const MAX_RETAINED_SLOTS: usize = 32;
const MAX_RETAINED_SLOT_CAP: usize = 4 << 20;
const MAX_RETAINED_SLOTS_BYTES: usize = 32 << 20;

struct SyncMutPtr<T>(*mut T);

impl<T> SyncMutPtr<T> {
    #[inline(always)]
    fn as_ptr(&self) -> *mut T {
        self.0
    }
}

// SAFETY: 由调用方保证各并发线程严格访问互不重叠的索引/地址区间。
unsafe impl<T> Send for SyncMutPtr<T> {}
unsafe impl<T> Sync for SyncMutPtr<T> {}

struct SyncSlotVec(Vec<UnsafeCell<Vec<u8>>>);

impl SyncSlotVec {
    #[inline(always)]
    fn slot_ptr(&self, idx: usize) -> *mut Vec<u8> {
        self.0[idx].get()
    }
}

// SAFETY: 每个槽位 `idx` 仅被全局单调原子计数器 `next.fetch_add(1)` 唯一分派给一个线程。
unsafe impl Sync for SyncSlotVec {}

#[inline]
fn retain_slots(mt_slots: &mut Vec<Vec<u8>>, buf: Vec<u8>, retained_bytes: &mut usize) {
    let cap = buf.capacity();
    if mt_slots.len() < MAX_RETAINED_SLOTS
        && cap <= MAX_RETAINED_SLOT_CAP
        && retained_bytes.saturating_add(cap) <= MAX_RETAINED_SLOTS_BYTES
    {
        *retained_bytes += cap;
        let mut b = buf;
        b.clear();
        mt_slots.push(b);
    }
}

#[inline]
fn tick_idle_states<T>(workers: &mut Vec<T>, mt_idle: &mut u8) {
    if !workers.is_empty() {
        *mt_idle = mt_idle.saturating_add(1);
        if *mt_idle >= 8 {
            workers.clear();
            workers.shrink_to_fit();
            *mt_idle = 0;
        }
    }
}

#[inline]
fn tick_idle_vec<T>(workers: &mut Vec<T>, slots: &mut Vec<Vec<u8>>, mt_idle: &mut u8) {
    if !workers.is_empty() || !slots.is_empty() {
        *mt_idle = mt_idle.saturating_add(1);
        if *mt_idle >= 8 {
            workers.clear();
            workers.shrink_to_fit();
            slots.clear();
            slots.shrink_to_fit();
            *mt_idle = 0;
        }
    }
}

struct FrameSpan {
    start: usize,
    end: usize,
    uncomp_len: Option<u64>,
}

fn enc_chunk_ranges(len: usize, level: i32, workers: usize) -> Option<Vec<(usize, usize)>> {
    if workers <= 1 {
        return None;
    }
    let (min_total, min_chunk, max_chunk) = if level <= 0 {
        (4 << 20, 2 << 20, 4 << 20)
    } else if level >= 16 {
        (512 << 10, 256 << 10, 2 << 20)
    } else if level >= 5 {
        (768 << 10, 384 << 10, 2 << 20)
    } else {
        (1 << 20, 512 << 10, 2 << 20)
    };
    if len < min_total {
        return None;
    }
    let mult = if level >= 16 { 2 } else { 3 };
    let target_chunks = workers.saturating_mul(mult).max(2);
    let raw = len.div_ceil(target_chunks);
    let aligned = raw.div_ceil(BLOCK).saturating_mul(BLOCK);
    let chunk = aligned.clamp(min_chunk, max_chunk);
    let mut ranges = Vec::with_capacity(len.div_ceil(chunk));
    let mut pos = 0usize;
    while pos < len {
        let mut end = (pos + chunk).min(len);
        if len - end < BLOCK {
            end = len;
        }
        ranges.push((pos, end));
        pos = end;
    }
    if ranges.len() < 2 {
        return None;
    }
    Some(ranges)
}

pub(crate) fn compress_parallel(
    core: &mut EncCore,
    mt_workers: &mut Vec<EncCore>,
    mt_slots: &mut Vec<Vec<u8>>,
    mt_idle: &mut u8,
    data: &[u8],
    out: &mut Vec<u8>,
    opts: &CompressOptions,
) {
    let workers = resolve_enc_threads(opts.threads, opts.level);
    let Some(ranges) = enc_chunk_ranges(data.len(), opts.level, workers) else {
        tick_idle_vec(mt_workers, mt_slots, mt_idle);
        core.compress_single_frame(data, out, opts);
        return;
    };
    let nchunks = ranges.len();
    let active = workers.min(nchunks);
    if active <= 1 {
        tick_idle_vec(mt_workers, mt_slots, mt_idle);
        core.compress_single_frame(data, out, opts);
        return;
    }
    *mt_idle = 0;

    let bg_workers = active - 1;
    if mt_workers.len() < bg_workers {
        mt_workers.resize_with(bg_workers, EncCore::new);
    }
    let slots = SyncSlotVec(
        (0..nchunks)
            .map(|_| {
                let mut b = mt_slots.pop().unwrap_or_default();
                b.clear();
                UnsafeCell::new(b)
            })
            .collect(),
    );

    let next = AtomicUsize::new(0);
    let mut chunk_opts = *opts;
    chunk_opts.threads = 1;
    let workers_ptr = SyncMutPtr(mt_workers.as_mut_ptr());

    let run_engine = |engine: &mut EncCore| loop {
        let idx = next.fetch_add(1, Ordering::Relaxed);
        if idx >= nchunks {
            break;
        }
        // SAFETY: 每个 `idx` 仅由原子 `fetch_add(1)` 唯一分发给单个线程，无并发冲突。
        let slot_buf = unsafe { &mut *slots.slot_ptr(idx) };
        slot_buf.clear();
        let (a, b) = ranges[idx];
        engine.compress_single_frame(&data[a..b], slot_buf, &chunk_opts);
    };

    pool::run_parallel(
        bg_workers,
        |widx| {
            // SAFETY: `widx < bg_workers <= mt_workers.len()`，各后台线程独占各自 `EncCore`。
            let engine = unsafe { &mut *workers_ptr.as_ptr().add(widx) };
            run_engine(engine);
        },
        || run_engine(core),
    );

    let total_comp: usize = slots
        .0
        .iter()
        // SAFETY: 所有后台线程已汇合完毕，主线程独占全部槽位。
        .map(|cell| unsafe { (*cell.get()).len() })
        .sum();
    out.reserve(total_comp);
    let mut retained_bytes: usize = mt_slots.iter().map(Vec::capacity).sum();
    for cell in slots.0 {
        let buf = cell.into_inner();
        out.extend_from_slice(&buf);
        retain_slots(mt_slots, buf, &mut retained_bytes);
    }
}

/// 仅扫描帧头与 3 字节块头定位所有帧边界，不做熵解码，耗时远小于微秒级/帧。
fn scan_frames(data: &[u8]) -> Result<Vec<FrameSpan>> {
    if data.is_empty() {
        return Err(Error::Corrupt("empty input"));
    }
    let mut spans = Vec::new();
    let mut pos = 0usize;
    while pos < data.len() {
        let frame_start = pos;
        let magic = data
            .get(pos..pos + 4)
            .ok_or(Error::Corrupt("truncated magic"))?;
        let m = u32::from_le_bytes([magic[0], magic[1], magic[2], magic[3]]);
        pos += 4;
        if (0x184D2A50..=0x184D2A5F).contains(&m) {
            let sz = data
                .get(pos..pos + 4)
                .ok_or(Error::Corrupt("truncated skip frame"))?;
            let n = u32::from_le_bytes([sz[0], sz[1], sz[2], sz[3]]) as usize;
            pos = pos
                .checked_add(4)
                .and_then(|p| p.checked_add(n))
                .filter(|&p| p <= data.len())
                .ok_or(Error::Corrupt("skip frame size"))?;
            continue;
        }
        if m != 0xFD2FB528 {
            return Err(Error::Corrupt("bad magic"));
        }
        let d = &data[pos..];
        let fh = parse_frame_header(d)?;
        let block_max = fh.block_max();
        let mut p = fh.header_len;
        let mut min_out = 0u64;
        let mut max_out_bound = 0u64;
        loop {
            let h = d
                .get(p..p + 3)
                .ok_or(Error::Corrupt("truncated block header"))?;
            let v = h[0] as usize | (h[1] as usize) << 8 | (h[2] as usize) << 16;
            p += 3;
            let last = v & 1 != 0;
            let size = v >> 3;
            match (v >> 1) & 3 {
                0 => {
                    if size > block_max {
                        return Err(Error::Corrupt("raw block too large"));
                    }
                    p = p
                        .checked_add(size)
                        .filter(|&np| np <= d.len())
                        .ok_or(Error::Corrupt("truncated raw block"))?;
                    min_out = min_out.saturating_add(size as u64);
                    max_out_bound = max_out_bound.saturating_add(size as u64);
                }
                1 => {
                    if size > block_max {
                        return Err(Error::Corrupt("rle block too large"));
                    }
                    p = p
                        .checked_add(1)
                        .filter(|&np| np <= d.len())
                        .ok_or(Error::Corrupt("truncated rle block"))?;
                    min_out = min_out.saturating_add(size as u64);
                    max_out_bound = max_out_bound.saturating_add(size as u64);
                }
                2 => {
                    if size < 2 || size > block_max {
                        return Err(Error::Corrupt("block too large"));
                    }
                    p = p
                        .checked_add(size)
                        .filter(|&np| np <= d.len())
                        .ok_or(Error::Corrupt("truncated block"))?;
                    max_out_bound = max_out_bound.saturating_add(block_max as u64);
                }
                _ => return Err(Error::Corrupt("reserved block type")),
            }
            if last {
                break;
            }
        }
        if let Some(u) = fh.uncomp_len
            && (u < min_out || u > max_out_bound)
        {
            return Err(Error::Corrupt("frame content size mismatch"));
        }
        if fh.checksum {
            p = p
                .checked_add(4)
                .filter(|&np| np <= d.len())
                .ok_or(Error::Corrupt("truncated checksum"))?;
        }
        pos += p;
        spans.push(FrameSpan {
            start: frame_start,
            end: pos,
            uncomp_len: fh.uncomp_len,
        });
    }
    Ok(spans)
}

pub(crate) fn decompress_parallel(
    state: &mut State,
    mt_states: &mut Vec<Box<State>>,
    mt_idle: &mut u8,
    data: &[u8],
    out: &mut Vec<u8>,
    opts: &DecompressOptions,
    max_out: usize,
) -> Result<()> {
    let workers = resolve_dec_threads(opts.threads);
    if workers <= 1 {
        tick_idle_states(mt_states, mt_idle);
        return decompress_with_state(state, data, out, max_out);
    }
    let Ok(spans) = scan_frames(data) else {
        // 出错回退给单线程以保持前缀已解码块及精确错误码。
        tick_idle_states(mt_states, mt_idle);
        return decompress_with_state(state, data, out, max_out);
    };
    if spans.len() < 2 {
        tick_idle_states(mt_states, mt_idle);
        return decompress_with_state(state, data, out, max_out);
    }

    let mut known_total = Some(0usize);
    for sp in &spans {
        known_total = match (known_total, sp.uncomp_len) {
            (Some(acc), Some(v)) => usize::try_from(v).ok().and_then(|u| acc.checked_add(u)),
            _ => None,
        };
    }
    let avail = max_out.saturating_sub(out.len());
    let Some(total) = known_total else {
        // 含未声明 Frame_Content_Size 的帧时无法提前分配全局预算，直接回退单线程以确保 <= max_out。
        tick_idle_states(mt_states, mt_idle);
        return decompress_with_state(state, data, out, max_out);
    };
    // 防伪造头 OOM：总声明解压尺寸超过输入 256 倍且 > 32 MiB 时退回单线程按块流式校验。
    let safe_cap = data.len().saturating_mul(256).max(32 << 20);
    if total > avail || total < 256 * 1024 || total > safe_cap {
        tick_idle_states(mt_states, mt_idle);
        return decompress_with_state(state, data, out, max_out);
    }
    *mt_idle = 0;

    let nframes = spans.len();
    let active = workers.min(nframes);
    let bg_workers = active - 1;
    if mt_states.len() < bg_workers {
        mt_states.resize_with(bg_workers, || Box::new(State::new()));
    }

    // 零清零未初始化预留：消除主线程 200+ MB 单线程 memset(0) 串行瓶颈（Amdahl 定律），
    // 各线程独占写入互不重叠的 `[dst_base + off .. dst_base + off + frame_len)`，
    // 全部成功后统一 `set_len(orig_len + total)`；任意帧失败时 `out.len()` 仍为 `orig_len`。
    let orig_len = out.len();
    out.reserve(total);
    // SAFETY: `out.capacity() >= orig_len + total`。
    let dst_base = SyncMutPtr(unsafe { out.as_mut_ptr().add(orig_len) });

    let mut offsets = Vec::with_capacity(nframes);
    let mut acc = 0usize;
    for sp in &spans {
        let frame_len = sp.uncomp_len.expect("checked known") as usize;
        offsets.push((acc, frame_len));
        acc += frame_len;
    }
    debug_assert_eq!(acc, total);

    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let states_ptr = SyncMutPtr(mt_states.as_mut_ptr());

    let run_dec = |st: &mut State| loop {
        if failed.load(Ordering::Relaxed) {
            break;
        }
        let idx = next.fetch_add(1, Ordering::Relaxed);
        if idx >= nframes {
            break;
        }
        let sp = &spans[idx];
        let (off, frame_len) = offsets[idx];
        // SAFETY: 各帧 `(off, frame_len)` 互不重叠且总和等于 `total`；
        // `decompress_frame_into_ptr` 末尾 32B 采用精确拷贝，绝不越过 `dst_ptr + frame_len`。
        let res = unsafe {
            decompress_frame_into_ptr(
                st,
                &data[sp.start..sp.end],
                dst_base.as_ptr().add(off),
                frame_len,
            )
        };
        if res.is_err() {
            failed.store(true, Ordering::Release);
        }
    };

    pool::run_parallel(
        bg_workers,
        |widx| {
            // SAFETY: `widx < bg_workers <= mt_states.len()`，各后台线程独占各自 `Box<State>`。
            let worker_st = unsafe { &mut *states_ptr.as_ptr().add(widx) };
            run_dec(worker_st);
        },
        || run_dec(state),
    );

    if failed.load(Ordering::Acquire) {
        // `out.len()` 从未被推进，直接退回单线程以保持前缀完整块与精确错误码。
        return decompress_with_state(state, data, out, max_out);
    }

    // SAFETY: 全部 `nframes` 帧均返回 `Ok(())` 且覆盖 `[orig_len .. orig_len + total)` 每一字节。
    unsafe {
        out.set_len(orig_len + total);
    }
    Ok(())
}
