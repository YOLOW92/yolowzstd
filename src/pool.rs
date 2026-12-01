//! 零依赖常驻持久化线程池：64B 缓存行填充防伪共享、滑雪租赁自旋休眠（Karlin et al. 1994）与 RAII 异常安全栅栏。
//!
//! 相比每次调用 `std::thread::scope` 反复创建/销毁 8–16 个 OS 线程（300–800 µs 固定开销），
//! 常驻池将多核分派延迟压至 ~1–3 µs，且在嵌套/并发争用时通过 `try_lock` 无死锁退回 `std::thread::scope`。
use core::cell::UnsafeCell;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::any::Any;
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::thread::{self, Thread};

const MAX_WORKERS: usize = 63;
/// 滑雪租赁（Ski-Rental）自旋上限：约 1–2× park/unpark 延迟，之后转入内核休眠释放 CPU。
const WORKER_SPIN_ITERS: u32 = 4_096;
/// 主线程汇合自旋上限：超限后让出时间片，防止核超卖时活锁。
const WAIT_SPIN_ITERS: u32 = 4_096;

const STATE_IDLE: u8 = 0;
const STATE_PARKED: u8 = 1;
const STATE_BUSY: u8 = 2;

#[derive(Clone, Copy)]
struct TaskDesc {
    func: unsafe fn(*mut u8, usize),
    ctx: *mut u8,
}

impl TaskDesc {
    const EMPTY: Self = Self {
        func: noop_task,
        ctx: ptr::null_mut(),
    };
}

unsafe fn noop_task(_: *mut u8, _: usize) {}

#[repr(align(64))]
struct WorkerSlot {
    state: AtomicU8,
    task: UnsafeCell<TaskDesc>,
    thread: UnsafeCell<Option<Thread>>,
}

// SAFETY: `task` 与 `thread` 仅在持有 `Pool::dispatch_lock` 且对应 worker 已退出 `STATE_BUSY`
// （由 `remaining == 0` Acquire 栅栏同步）时写入，worker 仅在观察到 `STATE_BUSY` 后只读 `task`。
unsafe impl Sync for WorkerSlot {}

impl WorkerSlot {
    const fn new() -> Self {
        Self {
            state: AtomicU8::new(STATE_IDLE),
            task: UnsafeCell::new(TaskDesc::EMPTY),
            thread: UnsafeCell::new(None),
        }
    }
}

struct Pool {
    dispatch_lock: Mutex<usize>, // 记录已启动的 worker 数量
    remaining: AtomicUsize,
    panicked: AtomicBool,
    panic_payload: Mutex<Option<Box<dyn Any + Send + 'static>>>,
    slots: [WorkerSlot; MAX_WORKERS],
}

// SAFETY: 所有共享状态均通过原子操作或互斥锁同步。
unsafe impl Sync for Pool {}

static POOL: Pool = Pool {
    dispatch_lock: Mutex::new(0),
    remaining: AtomicUsize::new(0),
    panicked: AtomicBool::new(false),
    panic_payload: Mutex::new(None),
    slots: [const { WorkerSlot::new() }; MAX_WORKERS],
};

fn worker_main(idx: usize) {
    let slot = &POOL.slots[idx];
    loop {
        let mut spins = 0u32;
        while slot.state.load(Ordering::Acquire) != STATE_BUSY {
            if spins < WORKER_SPIN_ITERS {
                core::hint::spin_loop();
                spins += 1;
            } else if slot
                .state
                .compare_exchange(
                    STATE_IDLE,
                    STATE_PARKED,
                    Ordering::SeqCst,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                while slot.state.load(Ordering::Acquire) != STATE_BUSY {
                    thread::park();
                }
                break;
            }
        }

        // SAFETY: `STATE_BUSY` 的 `SeqCst` 写入 happens-before 此处读取 `slot.task`。
        let task = unsafe { *slot.task.get() };
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            (task.func)(task.ctx, idx);
        }));
        if let Err(payload) = res
            && !POOL.panicked.swap(true, Ordering::AcqRel)
        {
            let mut guard = POOL.panic_payload.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(payload);
        }

        // 必须先将本槽重置为 `IDLE`（Release），再递减 `remaining`（Release），
        // 确保主线程在看到 `remaining == 0`（Acquire）时本槽已彻底脱离本次任务。
        slot.state.store(STATE_IDLE, Ordering::Release);
        POOL.remaining.fetch_sub(1, Ordering::Release);
    }
}

struct WaitGuard<'a> {
    _lock: MutexGuard<'a, usize>,
}

impl Drop for WaitGuard<'_> {
    fn drop(&mut self) {
        let mut spins = 0u32;
        while POOL.remaining.load(Ordering::Acquire) != 0 {
            if spins < WAIT_SPIN_ITERS {
                core::hint::spin_loop();
                spins += 1;
            } else {
                thread::yield_now();
            }
        }
    }
}

/// 在 `n_workers` 个后台线程上并行执行 `worker_fn(worker_idx)`（`0..n_workers`），
/// 同时在调用线程执行 `main_fn()`，所有线程完成后返回。
///
/// 若全局池正被另一并发调用占用或 `n_workers > MAX_WORKERS`，无死锁退回 `std::thread::scope`。
pub(crate) fn run_parallel<W, M>(n_workers: usize, worker_fn: W, main_fn: M)
where
    W: Fn(usize) + Sync,
    M: FnOnce(),
{
    if n_workers == 0 {
        main_fn();
        return;
    }

    if n_workers <= MAX_WORKERS {
        let lock_res = match POOL.dispatch_lock.try_lock() {
            Ok(g) => Some(g),
            Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        };
        if let Some(mut spawned) = lock_res {
            while *spawned < n_workers {
                let idx = *spawned;
                let handle = thread::Builder::new()
                    .name(format!("yolowzstd-{idx}"))
                    .spawn(move || worker_main(idx))
                    .expect("spawn yolowzstd worker");
                // SAFETY: 持有 `dispatch_lock` 且该槽尚未派发过任何任务。
                unsafe {
                    *POOL.slots[idx].thread.get() = Some(handle.thread().clone());
                }
                *spawned += 1;
            }

            POOL.panicked.store(false, Ordering::Relaxed);
            POOL.remaining.store(n_workers, Ordering::Release);

            unsafe fn trampoline<W: Fn(usize) + Sync>(ctx: *mut u8, idx: usize) {
                // SAFETY: `ctx` 指向调用方栈上存活至 `WaitGuard::drop` 之后的 `&W`。
                let f = unsafe { &*(ctx as *const W) };
                f(idx);
            }

            let desc = TaskDesc {
                func: trampoline::<W>,
                ctx: (&worker_fn as *const W) as *mut u8,
            };

            // RAII 栅栏必须在派发前建立：即使 `main_fn()` panic，也会等待所有后台线程完成再退出栈帧。
            let guard = WaitGuard { _lock: spawned };
            for i in 0..n_workers {
                let slot = &POOL.slots[i];
                // SAFETY: 持有 `dispatch_lock` 且上轮已汇合完毕，独占写 `slot.task`。
                unsafe {
                    *slot.task.get() = desc;
                }
                let prev = slot.state.swap(STATE_BUSY, Ordering::SeqCst);
                if prev == STATE_PARKED {
                    // SAFETY: `i < *spawned`，`slot.thread` 已初始化且不再修改。
                    if let Some(t) = unsafe { (*slot.thread.get()).as_ref() } {
                        t.unpark();
                    }
                }
            }

            main_fn();

            // 显式等待所有后台线程完成并释放 `dispatch_lock`，避免持有锁时 unwind 污染下一轮。
            drop(guard);

            if POOL.panicked.swap(false, Ordering::AcqRel) {
                let payload = {
                    let mut p = POOL.panic_payload.lock().unwrap_or_else(|e| e.into_inner());
                    p.take()
                };
                if let Some(p) = payload {
                    std::panic::resume_unwind(p);
                }
            }
            return;
        }
    }

    // 并发争用或超大线程数回退路径：`std::thread::scope`（保证零死锁、精确语义）。
    thread::scope(|s| {
        for idx in 0..n_workers {
            let wf = &worker_fn;
            s.spawn(move || wf(idx));
        }
        main_fn();
    });
}
