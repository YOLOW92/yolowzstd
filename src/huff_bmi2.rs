//! x86-64 BMI2 零溢出寄存器锁定内联汇编 Huffman 解码内核（4 路 11 位单符号、4 路 12 位双符号、单路 11 位）。
//!
//! 微架构与寄存器分配设计（13 个通用寄存器满载、零栈溢出、兼容 Linux/Windows/macOS x86-64）：
//! 1. **4 路单符号（`decode_4x1_bmi2`）**：
//!    - `r8..r11` = 4 路 64 位位缓冲；`r12..r15` = 4 路累计消费位（并入初始 `bit_off`，5 步 ≤ 62 ≤ 63）；
//!    - `rdi` = 4 KiB 查找表基址；`rsi` = `op0`；`rcx` = `seg`（用 x86 SIB 寻址 `[rsi+k]`/`[rsi+rcx+k]`/`[rsi+rcx*2+k]`）；
//!    - `rax`/`rdx` = 双路交替暂存，直接 `mov [dst], ah/dh` 零移位写回；`xmm0` 暂存外循环状态指针。
//! 2. **4 路双符号（`decode_4x2_bmi2`）**：
//!    - `r8..r11` = 4 路位缓冲；`r12..r15` = 4 路可变步进输出指针 `oa..od`；`rdi` = 16 KiB 双符号表基址；
//!    - `rcx` = 双 32 位打包 `t0 | (t2 << 32)`，`rsi` = `t1 | (t3 << 32)`（4 步每路 ≤ 55，永不跨 32 位进位）；
//!    - 每步 2 字节非对齐写回 `mov [op], ax/dx`，BMI2 `shlx` 硬件自动 `& 63` 免掩码，零栈溢出。

#[cfg(target_arch = "x86_64")]
use core::arch::asm;

#[cfg(target_arch = "x86_64")]
#[repr(C)]
struct State4x1 {
    ip: [*const u8; 4],
    lim: [*const u8; 4],
    chunks: usize,
}

#[cfg(target_arch = "x86_64")]
#[repr(C)]
struct State4x2 {
    ip: [*const u8; 4],
    lim: [*const u8; 4],
    ol: [*mut u8; 4],
}

/// 4 路 11 位单符号零溢出 BMI2 汇编内核：每轮每路 1 次 64 位装载解码 5 符号（20 字节/轮）。
///
/// # Safety
/// - 需在支持 `bmi2` 的 x86-64 CPU 上调用；
/// - `entries` 长度为 2048，每项打包为 `(sym << 8) | nb`（`nb ∈ 1..=11`，bit 4..7 恒为 0）；
/// - `out_ptr` 指向连续 `>= 3 * seg + od_len` 字节可写缓冲（`od_len <= seg`）。
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "bmi2")]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn decode_4x1_bmi2(
    entries: &[u16; 2048],
    parts: [&[u8]; 4],
    mut curs: [usize; 4],
    mut bos: [u32; 4],
    out_ptr: *mut u8,
    seg: usize,
    od_len: usize,
) -> (usize, [usize; 4], [u32; 4]) {
    let chunks = od_len / 5;
    if chunks == 0 || curs[0] < 8 || curs[1] < 8 || curs[2] < 8 || curs[3] < 8 {
        return (0, curs, bos);
    }

    let pa0 = parts[0].as_ptr();
    let pb0 = parts[1].as_ptr();
    let pc0 = parts[2].as_ptr();
    let pd0 = parts[3].as_ptr();

    // SAFETY: 已确认 `8 <= curs[k] <= parts[k].len()`，所有指针算术严格 inbounds。
    let mut state = unsafe {
        State4x1 {
            ip: [
                pa0.add(curs[0]),
                pb0.add(curs[1]),
                pc0.add(curs[2]),
                pd0.add(curs[3]),
            ],
            lim: [pa0.add(8), pb0.add(8), pc0.add(8), pd0.add(8)],
            chunks,
        }
    };

    let mut op0 = out_ptr;
    let mut t0 = (bos[0] & 7) as u64;
    let mut t1 = (bos[1] & 7) as u64;
    let mut t2 = (bos[2] & 7) as u64;
    let mut t3 = (bos[3] & 7) as u64;

    macro_rules! asm_step1 {
        ($off:literal, $shift:literal) => {
            concat!(
                "mov rax, r8\n",
                "shr rax, 53\n",
                "movzx eax, word ptr [rdi + rax*2]\n",
                "mov rdx, r9\n",
                "shr rdx, 53\n",
                "movzx edx, word ptr [rdi + rdx*2]\n",
                "mov byte ptr [rsi + ",
                $off,
                "], ah\n",
                "mov byte ptr [rsi + rcx + ",
                $off,
                "], dh\n",
                $shift,
                "add r12d, eax\n",
                "add r13d, edx\n",
                "mov rax, r10\n",
                "shr rax, 53\n",
                "movzx eax, word ptr [rdi + rax*2]\n",
                "mov rdx, r11\n",
                "shr rdx, 53\n",
                "movzx edx, word ptr [rdi + rdx*2]\n",
                "mov byte ptr [rsi + rcx*2 + ",
                $off,
                "], ah\n",
            )
        };
    }

    // SAFETY:
    // - 进入循环前已验证 `chunks > 0` 与 `ip[k] >= lim[k]`（每路至少 8B 输入与 5B 输出余量）；
    // - 每次迭代尾直接把更新后的 `ip0..ip3` 留于 `r8..r11` 并跳转至 `shlx`，彻底消除写后读（store-to-load forwarding）停顿；
    // - 5 步最多消费 55 位，`t_k <= 7 + 55 = 62`，故字节回退 `<= 7 <= 8`，永不越过 `pk0`。
    unsafe {
        asm!(
            "movq xmm0, rax",
            "mov r8, qword ptr [rax + 0]",
            "mov r9, qword ptr [rax + 8]",
            "mov r10, qword ptr [rax + 16]",
            "mov r11, qword ptr [rax + 24]",
            "2:",
            "shlx r8, qword ptr [r8 - 8], r12",
            "shlx r9, qword ptr [r9 - 8], r13",
            "shlx r10, qword ptr [r10 - 8], r14",
            "shlx r11, qword ptr [r11 - 8], r15",

            // Step 0
            asm_step1!("0", "shlx r8, r8, rax\nshlx r9, r9, rdx\n"),
            "shlx r10, r10, rax",
            "add r14d, eax",
            "lea rax, [rsi + rcx*2]",
            "mov byte ptr [rax + rcx + 0], dh",
            "shlx r11, r11, rdx",
            "add r15d, edx",

            // Step 1
            asm_step1!("1", "shlx r8, r8, rax\nshlx r9, r9, rdx\n"),
            "shlx r10, r10, rax",
            "add r14d, eax",
            "lea rax, [rsi + rcx*2]",
            "mov byte ptr [rax + rcx + 1], dh",
            "shlx r11, r11, rdx",
            "add r15d, edx",

            // Step 2
            asm_step1!("2", "shlx r8, r8, rax\nshlx r9, r9, rdx\n"),
            "shlx r10, r10, rax",
            "add r14d, eax",
            "lea rax, [rsi + rcx*2]",
            "mov byte ptr [rax + rcx + 2], dh",
            "shlx r11, r11, rdx",
            "add r15d, edx",

            // Step 3
            asm_step1!("3", "shlx r8, r8, rax\nshlx r9, r9, rdx\n"),
            "shlx r10, r10, rax",
            "add r14d, eax",
            "lea rax, [rsi + rcx*2]",
            "mov byte ptr [rax + rcx + 3], dh",
            "shlx r11, r11, rdx",
            "add r15d, edx",

            // Step 4 (final step: skip shlx on r8..r11)
            asm_step1!("4", ""),
            "add r14d, eax",
            "lea rax, [rsi + rcx*2]",
            "mov byte ptr [rax + rcx + 4], dh",
            "add r15d, edx",

            // Update ip[0..4] in r8..r11 directly and keep live across back-edge (zero STF stall)
            "movq rax, xmm0",
            "add rsi, 5",

            "mov r8, qword ptr [rax + 0]",
            "and r12d, 63",
            "mov edx, r12d",
            "shr edx, 3",
            "sub r8, rdx",
            "mov qword ptr [rax + 0], r8",
            "and r12d, 7",

            "mov r9, qword ptr [rax + 8]",
            "and r13d, 63",
            "mov edx, r13d",
            "shr edx, 3",
            "sub r9, rdx",
            "mov qword ptr [rax + 8], r9",
            "and r13d, 7",

            "mov r10, qword ptr [rax + 16]",
            "and r14d, 63",
            "mov edx, r14d",
            "shr edx, 3",
            "sub r10, rdx",
            "mov qword ptr [rax + 16], r10",
            "and r14d, 7",

            "mov r11, qword ptr [rax + 24]",
            "and r15d, 63",
            "mov edx, r15d",
            "shr edx, 3",
            "sub r11, rdx",
            "mov qword ptr [rax + 24], r11",
            "and r15d, 7",

            "mov rdx, qword ptr [rax + 64]",
            "dec rdx",
            "mov qword ptr [rax + 64], rdx",
            "jz 3f",
            "cmp r8, qword ptr [rax + 32]",
            "jb 3f",
            "cmp r9, qword ptr [rax + 40]",
            "jb 3f",
            "cmp r10, qword ptr [rax + 48]",
            "jb 3f",
            "cmp r11, qword ptr [rax + 56]",
            "jae 2b",
            "3:",
            in("rax") &mut state as *mut State4x1,
            in("rdi") entries.as_ptr(),
            inout("rsi") op0,
            in("rcx") seg,
            inout("r12") t0,
            inout("r13") t1,
            inout("r14") t2,
            inout("r15") t3,
            lateout("rax") _,
            lateout("rdx") _,
            lateout("r8") _,
            lateout("r9") _,
            lateout("r10") _,
            lateout("r11") _,
            lateout("xmm0") _,
            options(nostack),
        );
    }

    let done_bytes = op0 as usize - out_ptr as usize;
    curs[0] = state.ip[0] as usize - pa0 as usize;
    curs[1] = state.ip[1] as usize - pb0 as usize;
    curs[2] = state.ip[2] as usize - pc0 as usize;
    curs[3] = state.ip[3] as usize - pd0 as usize;
    bos = [t0 as u32, t1 as u32, t2 as u32, t3 as u32];
    (done_bytes, curs, bos)
}

/// 4 路 12 位双符号零溢出 BMI2 汇编内核：每轮每路 1 次 64 位装载查表 4 次输出 4..=8 字节（16..=32 字节/轮）。
///
/// # Safety
/// - 需在支持 `bmi2` 的 x86-64 CPU 上调用；
/// - `pair` 长度为 4096，每项打包为 `sym0 | (sym1 << 8) | (total_nb << 16) | (count << 24)`；
/// - `out_ptrs[k]..out_ptrs[k] + out_lens[k]` 互不重叠且全部可写。
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "bmi2")]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn decode_4x2_bmi2(
    pair: &[u32; 4096],
    parts: [&[u8]; 4],
    mut curs: [usize; 4],
    mut bos: [u32; 4],
    out_ptrs: [*mut u8; 4],
    out_lens: [usize; 4],
) -> ([usize; 4], [usize; 4], [u32; 4]) {
    if curs[0] < 8
        || curs[1] < 8
        || curs[2] < 8
        || curs[3] < 8
        || out_lens[0] < 8
        || out_lens[1] < 8
        || out_lens[2] < 8
        || out_lens[3] < 8
    {
        return ([0; 4], curs, bos);
    }

    let pa0 = parts[0].as_ptr();
    let pb0 = parts[1].as_ptr();
    let pc0 = parts[2].as_ptr();
    let pd0 = parts[3].as_ptr();

    // SAFETY: 已确认所有流输入 `>= 8` 且输出 `>= 8`，指针加减均严格 inbounds。
    let mut state = unsafe {
        State4x2 {
            ip: [
                pa0.add(curs[0]),
                pb0.add(curs[1]),
                pc0.add(curs[2]),
                pd0.add(curs[3]),
            ],
            lim: [pa0.add(8), pb0.add(8), pc0.add(8), pd0.add(8)],
            ol: [
                out_ptrs[0].add(out_lens[0] - 8),
                out_ptrs[1].add(out_lens[1] - 8),
                out_ptrs[2].add(out_lens[2] - 8),
                out_ptrs[3].add(out_lens[3] - 8),
            ],
        }
    };

    let mut oa = out_ptrs[0];
    let mut ob = out_ptrs[1];
    let mut oc = out_ptrs[2];
    let mut od = out_ptrs[3];
    // 双 32 位打包：`t02 = bo0 | (bo2 << 32)`，`t13 = bo1 | (bo3 << 32)`。
    let mut t02 = ((bos[0] & 7) as u64) | (((bos[2] & 7) as u64) << 32);
    let mut t13 = ((bos[1] & 7) as u64) | (((bos[3] & 7) as u64) << 32);

    macro_rules! asm_step2 {
        ($sh01:literal, $sh23:literal) => {
            concat!(
                "mov rax, r8\n",
                "shr rax, 52\n",
                "mov eax, dword ptr [rdi + rax*4]\n",
                "mov rdx, r9\n",
                "shr rdx, 52\n",
                "mov edx, dword ptr [rdi + rdx*4]\n",
                "mov word ptr [r12], ax\n",
                "mov word ptr [r13], dx\n",
                "shr eax, 16\n",
                "shr edx, 16\n",
                $sh01,
                "add rcx, rax\n",
                "add rsi, rdx\n",
                "shr eax, 8\n",
                "shr edx, 8\n",
                "add r12, rax\n",
                "add r13, rdx\n",
                "mov rax, r10\n",
                "shr rax, 52\n",
                "mov eax, dword ptr [rdi + rax*4]\n",
                "mov rdx, r11\n",
                "shr rdx, 52\n",
                "mov edx, dword ptr [rdi + rdx*4]\n",
                "mov word ptr [r14], ax\n",
                "mov word ptr [r15], dx\n",
                "shr eax, 16\n",
                "shr edx, 16\n",
                $sh23,
                "shl rax, 32\n",
                "shl rdx, 32\n",
                "add rcx, rax\n",
                "add rsi, rdx\n",
                "shr rax, 40\n",
                "shr rdx, 40\n",
                "add r14, rax\n",
                "add r15, rdx\n",
            )
        };
    }

    // SAFETY:
    // - 进入循环前已验证 `ok <= ol[k]` 与 `ip[k] >= lim[k]`（至少 8B 输入与 8B 输出余量）；
    // - 迭代尾直接将更新后的 `ip0..ip3` 留于 `r8..r11` 并回跳 `2:`，消除写后读（STF）停顿；
    // - 4 步最多消费 48 位，`t <= 7 + 48 = 55 <= 63`，回退 `<= 6 <= 8` 字节，且低/高 32 位永不互相进位。
    unsafe {
        asm!(
            "movq xmm0, rax",
            "mov r8, qword ptr [rax + 0]",
            "mov r9, qword ptr [rax + 8]",
            "mov r10, qword ptr [rax + 16]",
            "mov r11, qword ptr [rax + 24]",
            "2:",
            "shlx r8, qword ptr [r8 - 8], rcx",
            "shlx r9, qword ptr [r9 - 8], rsi",
            "mov rdx, rcx",
            "shr rdx, 32",
            "shlx r10, qword ptr [r10 - 8], rdx",
            "mov rdx, rsi",
            "shr rdx, 32",
            "shlx r11, qword ptr [r11 - 8], rdx",

            asm_step2!("shlx r8, r8, rax\nshlx r9, r9, rdx\n", "shlx r10, r10, rax\nshlx r11, r11, rdx\n"),
            asm_step2!("shlx r8, r8, rax\nshlx r9, r9, rdx\n", "shlx r10, r10, rax\nshlx r11, r11, rdx\n"),
            asm_step2!("shlx r8, r8, rax\nshlx r9, r9, rdx\n", "shlx r10, r10, rax\nshlx r11, r11, rdx\n"),
            asm_step2!("", ""),

            "movq rax, xmm0",
            "mov r8, qword ptr [rax + 0]",
            "mov edx, ecx",
            "and edx, 63",
            "mov r9d, edx",
            "shr r9d, 3",
            "sub r8, r9",
            "mov qword ptr [rax + 0], r8",

            "mov r10, qword ptr [rax + 16]",
            "shr rcx, 32",
            "and ecx, 63",
            "mov r9d, ecx",
            "shr r9d, 3",
            "sub r10, r9",
            "mov qword ptr [rax + 16], r10",
            "and ecx, 7",
            "shl rcx, 32",
            "and edx, 7",
            "or rcx, rdx",

            "mov r9, qword ptr [rax + 8]",
            "mov edx, esi",
            "and edx, 63",
            "mov r11d, edx",
            "shr r11d, 3",
            "sub r9, r11",
            "mov qword ptr [rax + 8], r9",
            "and edx, 7",

            "shr rsi, 32",
            "and esi, 63",
            "mov r11d, esi",
            "and r11d, 7",
            "shl r11, 32",
            "or rdx, r11",
            "shr esi, 3",
            "mov r11, qword ptr [rax + 24]",
            "sub r11, rsi",
            "mov qword ptr [rax + 24], r11",
            "mov rsi, rdx",

            "cmp r12, qword ptr [rax + 64]",
            "ja 3f",
            "cmp r13, qword ptr [rax + 72]",
            "ja 3f",
            "cmp r14, qword ptr [rax + 80]",
            "ja 3f",
            "cmp r15, qword ptr [rax + 88]",
            "ja 3f",
            "cmp r8, qword ptr [rax + 32]",
            "jb 3f",
            "cmp r9, qword ptr [rax + 40]",
            "jb 3f",
            "cmp r10, qword ptr [rax + 48]",
            "jb 3f",
            "cmp r11, qword ptr [rax + 56]",
            "jae 2b",
            "3:",
            in("rax") &mut state as *mut State4x2,
            in("rdi") pair.as_ptr(),
            inout("rcx") t02,
            inout("rsi") t13,
            inout("r12") oa,
            inout("r13") ob,
            inout("r14") oc,
            inout("r15") od,
            lateout("rax") _,
            lateout("rdx") _,
            lateout("r8") _,
            lateout("r9") _,
            lateout("r10") _,
            lateout("r11") _,
            lateout("xmm0") _,
            options(nostack),
        );
    }

    let written = [
        oa as usize - out_ptrs[0] as usize,
        ob as usize - out_ptrs[1] as usize,
        oc as usize - out_ptrs[2] as usize,
        od as usize - out_ptrs[3] as usize,
    ];
    curs[0] = state.ip[0] as usize - pa0 as usize;
    curs[1] = state.ip[1] as usize - pb0 as usize;
    curs[2] = state.ip[2] as usize - pc0 as usize;
    curs[3] = state.ip[3] as usize - pd0 as usize;
    bos = [
        (t02 & 7) as u32,
        (t13 & 7) as u32,
        ((t02 >> 32) & 7) as u32,
        ((t13 >> 32) & 7) as u32,
    ];
    (written, curs, bos)
}

/// 单路 11 位单符号 BMI2 内核（加速 `< 256 B` 短块与单流 Huffman 块）。
///
/// # Safety
/// - 需在支持 `bmi2` 的 x86-64 CPU 上调用；
/// - `entries` 长度为 2048，每项低 8 位为 `nb ∈ 1..=11`。
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "bmi2")]
pub(crate) unsafe fn decode_1x1_bmi2(
    entries: &[u16; 2048],
    data: &[u8],
    cur_init: usize,
    bo_init: u32,
    out: *mut u8,
    out_len: usize,
) -> (usize, usize, u32) {
    let chunks = out_len / 5;
    if chunks == 0 || cur_init < 8 {
        return (0, cur_init, bo_init & 7);
    }
    let tbl = entries.as_ptr();
    let p0 = data.as_ptr();
    // SAFETY: 已确认 `8 <= cur_init <= data.len()`。
    let mut p = unsafe { p0.add(cur_init) };
    let lim = unsafe { p0.add(8) };
    let mut op = out;
    let mut bo = bo_init & 7;
    let mut done = 0usize;

    // SAFETY: 每轮 `p >= p0 + 8` 且 `done < chunks`（至少 5 字节输出空间）。
    unsafe {
        while done < chunks && p >= lim {
            let mut b = (p.sub(8) as *const u64).read_unaligned().to_le() << (bo & 63);
            let mut t = bo;
            let e0 = *tbl.add((b >> 53) as usize) as u32;
            *op = (e0 >> 8) as u8;
            b <<= e0 & 63;
            t = t.wrapping_add(e0);

            let e1 = *tbl.add((b >> 53) as usize) as u32;
            *op.add(1) = (e1 >> 8) as u8;
            b <<= e1 & 63;
            t = t.wrapping_add(e1);

            let e2 = *tbl.add((b >> 53) as usize) as u32;
            *op.add(2) = (e2 >> 8) as u8;
            b <<= e2 & 63;
            t = t.wrapping_add(e2);

            let e3 = *tbl.add((b >> 53) as usize) as u32;
            *op.add(3) = (e3 >> 8) as u8;
            b <<= e3 & 63;
            t = t.wrapping_add(e3);

            let e4 = *tbl.add((b >> 53) as usize) as u32;
            *op.add(4) = (e4 >> 8) as u8;
            t = t.wrapping_add(e4);

            let tot = t & 63;
            p = p.sub((tot >> 3) as usize);
            bo = tot & 7;
            op = op.add(5);
            done += 1;
        }
    }
    (done * 5, p as usize - p0 as usize, bo)
}
