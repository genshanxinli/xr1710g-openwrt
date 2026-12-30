/* Surgical RV32IMC hot-path microkernels for AN7581 8-Hart NPU (TCB).
 * Hard constraints: < 150 LOC, RV32A=0, div/rem=0, 0 stack spills (0 sp touches).
 * ENTRY-POINT CONTRACT (W1-m3): `npu_hw_mutex_lock`, `npu_hw_mutex_try_lock`, and
 * `npu_hw_mutex_unlock` are internal TCB primitives whose SOLE legal callers are
 * the Rust HAL wrappers in `src/lib.rs` pre-validated by `hw_mutex_id_valid(id)`
 * (`id < 32 && id != 30`). External or raw assembly calls are strictly forbidden
 * to prevent slot-30 aliasing (`id & 31`). */
    .section .text.hot.asm, "ax", @progbits
    .align 2
    .globl npu_hw_mutex_lock
    .type  npu_hw_mutex_lock, @function
/* u32 npu_hw_mutex_lock(u32 hart_id, u32 mutex_id)
 * Bounded spin (65536 iters) with 0xFFFF_FFFF bus-fault fast exit.
 * Returns (saved_mstatus & 8) on success; restores mstatus.MIE and returns
 * 0x8000_0000 (timeout) or 0x8000_0001 (bus fault) on failure.
 * Preserves a2 and t3 for npu_hw_mutex_try_lock fast reuse. */
npu_hw_mutex_lock:
    lui     a4, 16
.Lhw_mutex_spin:
    csrrci  t5, mstatus, 8
    andi    a0, a0, 7
    andi    a1, a1, 31
    slli    a1, a1, 2
    lui     t0, 0x1EC03
    add     t1, t0, a1
    andi    t2, a0, 3
    slli    t2, t2, 10
    add     t2, t1, t2
    slli    t4, a0, 8
    ori     t4, t4, 0x40
    ori     a3, a0, 0x100
    li      a5, -1
1:  sw      t4, 0x180(t1)
    lw      t6, 0(t2)
    beq     t6, a5, 2f
    srli    t6, t6, 8
    andi    t6, t6, 0x1FF
    beq     t6, a3, 3f
    addi    a4, a4, -1
    bnez    a4, 1b
2:  andi    t5, t5, 8
    csrs    mstatus, t5
    lui     a0, 0x80000
    snez    t0, a4
    or      a0, a0, t0
    ret
3:  fence   iorw, iorw
    andi    a0, t5, 8
    ret
    .size npu_hw_mutex_lock, . - npu_hw_mutex_lock

    .align 2
    .globl npu_hw_mutex_unlock
    .type  npu_hw_mutex_unlock, @function
/* void npu_hw_mutex_unlock(u32 hart_id, u32 mutex_id, u32 saved_irq) */
npu_hw_mutex_unlock:
    fence   iorw, iorw
    andi    a0, a0, 7
    andi    a1, a1, 31
    slli    a1, a1, 2
    lui     t0, 0x1EC03
    add     t0, t0, a1
    andi    t1, a0, 3
    slli    t1, t1, 10
    add     t0, t0, t1
    slli    t2, a0, 8
    sw      t2, 0x200(t0)
    andi    a2, a2, 8
    csrs    mstatus, a2
    ret
    .size npu_hw_mutex_unlock, . - npu_hw_mutex_unlock

    .section .text.asm, "ax", @progbits
    .align 2
    .globl npu_hw_mutex_try_lock
    .type  npu_hw_mutex_try_lock, @function
/* u32 npu_hw_mutex_try_lock(u32 hart_id, u32 mutex_id, u32 *saved_irq_out) -> 1/0 */
npu_hw_mutex_try_lock:
    li      t0, 32
    bgeu    a1, t0, 2f
    mv      t3, ra
    li      a4, 1
    jal     ra, .Lhw_mutex_spin
    mv      ra, t3
    bltz    a0, 2f
    sw      a0, 0(a2)
    li      a0, 1
    ret
2:  li      a0, 0
    ret
    .size npu_hw_mutex_try_lock, . - npu_hw_mutex_try_lock

    .align 2
    .globl npu_dcache_inv_range_0xfc2
    .type  npu_dcache_inv_range_0xfc2, @function
/* void npu_dcache_inv_range_0xfc2(u32 addr, u32 len) */
npu_dcache_inv_range_0xfc2:
    beqz    a1, 4f
    add     t0, a0, a1
    sltu    t1, t0, a0
    beqz    t1, 3f
    li      t0, -1
3:  andi    a0, a0, -64
1:  .insn i 0x73, 0, x0, a0, -62
    addi    t2, a0, 64
    bltu    t2, a0, 2f
    mv      a0, t2
    bltu    a0, t0, 1b
2:  fence   iorw, iorw
4:  ret
    .size npu_dcache_inv_range_0xfc2, . - npu_dcache_inv_range_0xfc2

    .align 2
    .globl npu_dcache_wb_inv_range_0xfc0
    .type  npu_dcache_wb_inv_range_0xfc0, @function
/* void npu_dcache_wb_inv_range_0xfc0(u32 addr, u32 len) */
npu_dcache_wb_inv_range_0xfc0:
    beqz    a1, 4f
    add     t0, a0, a1
    sltu    t1, t0, a0
    beqz    t1, 3f
    li      t0, -1
3:  andi    a0, a0, -64
1:  .insn i 0x73, 0, x0, a0, -64
    addi    t2, a0, 64
    bltu    t2, a0, 2f
    mv      a0, t2
    bltu    a0, t0, 1b
2:  fence   iorw, iorw
4:  ret
    .size npu_dcache_wb_inv_range_0xfc0, . - npu_dcache_wb_inv_range_0xfc0

    .align 2
    .globl npu_desc_copy_8w
    .type  npu_desc_copy_8w, @function
/* void npu_desc_copy_8w(u32 *dst, const u32 *src) — pipelined 32B copy, 0 spills */
npu_desc_copy_8w:
    lw      t0,  0(a1); lw t1,  4(a1); lw t2,  8(a1); lw t3, 12(a1)
    lw      t4, 16(a1); lw t5, 20(a1); lw t6, 24(a1); lw a2, 28(a1)
    sw      t0,  0(a0); sw t1,  4(a0); sw t2,  8(a0); sw t3, 12(a0)
    sw      t4, 16(a0); sw t5, 20(a0); sw t6, 24(a0); sw a2, 28(a0)
    ret
    .size npu_desc_copy_8w, . - npu_desc_copy_8w

    .align 2
    .globl npu_desc_zero_8w
    .type  npu_desc_zero_8w, @function
/* void npu_desc_zero_8w(u32 *dst) — 8 posted zero stores (32B), 0 spills */
npu_desc_zero_8w:
    sw      zero,  0(a0); sw zero,  4(a0); sw zero,  8(a0); sw zero, 12(a0)
    sw      zero, 16(a0); sw zero, 20(a0); sw zero, 24(a0); sw zero, 28(a0)
    ret
    .size npu_desc_zero_8w, . - npu_desc_zero_8w
