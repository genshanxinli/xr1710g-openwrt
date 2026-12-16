/*
 * AN7581 8-Hart RV32IMC boot & unified machine-mode trap vector.
 *
 * Aligned with ClankerNPU crt0.S + npu_main.c:
 * - Reset vector at 0x84000000 (.text.init) with 8x NOP sled + fence.i/fence
 * - GP set to __global_pointer$ (.option norelax)
 * - 8-core stack allocation: sp = __stack0 + mhartid * 0x4000 (halt if mhartid >= 8)
 * - .data is pre-loaded into SRAM by host npu_data.bin (never overwritten by crt0;
 *   sanity-checked: 0x3E900000 <= __data_start <= __data_end <= __bss_start <= __bss_end <= 0x3E904000)
 * - NPU_BSS_READY lives in .data initialized to 0x0000BEEF (loaded fresh by host npu_data.bin),
 *   eliminating any cold-boot stale-SRAM race with NOLOAD .bss
 * - Hart 0 clears __bss_start..__bss_end on cold boot (NPU_MIB0 != -1) and publishes
 *   NPU_BSS_READY = 0xB007D00E; non-zero harts spin on barrier
 * - Every hart sets mtvec to 4-byte aligned unified trap vector (.option norvc)
 */

    .section .text.init, "ax", @progbits
    .option push
    .option norvc
    .align 2
    .globl _start
    .type  _start, @function
_start:
    .rept 8
    nop
    .endr

    fence.i
    fence

    .option push
    .option norelax
    la      gp, __global_pointer$
    .option pop

    /* Mask machine interrupts during early bring-up */
    csrrci  t0, mstatus, 8

    /* Reject invalid hart IDs (>= 8) instead of aliasing to Hart 0 */
    csrr    t0, mhartid
    li      t1, 8
    bgeu    t0, t1, .L_halt

    /* Per-hart stack: __stack0 + mhartid * 0x4000 */
    slli    t1, t0, 14
    la      sp, __stack0
    add     sp, sp, t1

    /* Non-zero harts wait for Hart 0 BSS clear + barrier */
    bnez    t0, .L_wait_bss

    /* Warm-boot check: NPU_MIB0 (0x1EC0C140) == 0xFFFFFFFF skips BSS clear */
    lui     t0, 0x1EC0C
    addi    t0, t0, 0x140
    lw      t1, 0(t0)
    li      t2, -1
    beq     t1, t2, .L_bss_done

    /* .data read-only & .bss SRAM window sanity check:
     * 0x3E900000 <= __data_start <= __data_end <= __bss_start <= __bss_end <= 0x3E904000
     */
    li      t3, 0x3E900000
    la      t0, __data_start
    bltu    t0, t3, .L_halt
    la      t1, __data_end
    bltu    t1, t0, .L_halt
    la      t2, __bss_start
    bltu    t2, t1, .L_halt
    la      t0, __bss_end
    bltu    t0, t2, .L_halt
    li      t3, 0x3E904000
    bltu    t3, t0, .L_halt

    /* Zero __bss_start..__bss_end (4-byte words) */
    mv      t1, t0
    mv      t0, t2
    bgeu    t0, t1, .L_bss_done
.L_bss_zero:
    sw      zero, 0(t0)
    addi    t0, t0, 4
    bltu    t0, t1, .L_bss_zero

.L_bss_done:
    fence   w, w
    la      t0, NPU_BSS_READY
    li      t1, 0xB007D00E
    sw      t1, 0(t0)
    fence   rw, rw
    j       .L_setup_mtvec

.L_wait_bss:
    la      t0, NPU_BSS_READY
    li      t2, 0xB007D00E
.L_spin_bss:
    lw      t1, 0(t0)
    bne     t1, t2, .L_spin_bss
    fence   r, r

.L_setup_mtvec:
    /* Point mtvec (direct mode, 4-byte aligned) at unified machine trap vector */
    la      t0, npu_trap_vector
    csrw    mtvec, t0

    /* 16-byte aligned call frame into Rust entry */
    auipc   ra, 0
    addi    sp, sp, -16
    sw      ra, 8(sp)
    call    rust_npu_main

.L_halt:
    j       .L_halt
    .size _start, . - _start

/*
 * Unified machine-mode trap vector (.option norvc, 4-byte aligned).
 * Matches ClankerNPU npu_main.c:trap_vector (128-byte frame).
 */
    .section .text.trap, "ax", @progbits
    .align 2
    .globl npu_trap_vector
    .type  npu_trap_vector, @function
npu_trap_vector:
    addi    sp, sp, -128
    sw      ra,   0(sp)
    sw      t0,   4(sp)
    sw      t1,   8(sp)
    sw      t2,  12(sp)
    sw      a0,  16(sp)
    sw      a1,  20(sp)
    sw      a2,  24(sp)
    sw      a3,  28(sp)
    sw      a4,  32(sp)
    sw      a5,  36(sp)
    sw      a6,  40(sp)
    sw      a7,  44(sp)
    sw      t3,  48(sp)
    sw      t4,  52(sp)
    sw      t5,  56(sp)
    sw      t6,  60(sp)
    sw      s0,  64(sp)
    sw      s1,  68(sp)
    sw      s2,  72(sp)
    sw      s3,  76(sp)
    sw      s4,  80(sp)
    sw      s5,  84(sp)
    sw      s6,  88(sp)
    sw      s7,  92(sp)
    sw      s8,  96(sp)
    sw      s9, 100(sp)
    sw      s10, 104(sp)
    sw      s11, 108(sp)

    csrr    a0, mcause
    csrr    a1, mepc
    mv      a2, sp
    mv      a3, ra
    call    npu_trap_dispatch

    csrw    mepc, a0
    li      t0, 0x1800
    csrs    mstatus, t0

    lw      ra,   0(sp)
    lw      t0,   4(sp)
    lw      t1,   8(sp)
    lw      t2,  12(sp)
    lw      a0,  16(sp)
    lw      a1,  20(sp)
    lw      a2,  24(sp)
    lw      a3,  28(sp)
    lw      a4,  32(sp)
    lw      a5,  36(sp)
    lw      a6,  40(sp)
    lw      a7,  44(sp)
    lw      t3,  48(sp)
    lw      t4,  52(sp)
    lw      t5,  56(sp)
    lw      t6,  60(sp)
    lw      s0,  64(sp)
    lw      s1,  68(sp)
    lw      s2,  72(sp)
    lw      s3,  76(sp)
    lw      s4,  80(sp)
    lw      s5,  84(sp)
    lw      s6,  88(sp)
    lw      s7,  92(sp)
    lw      s8,  96(sp)
    lw      s9, 100(sp)
    lw      s10, 104(sp)
    lw      s11, 108(sp)
    addi    sp, sp, 128
    mret
    .size npu_trap_vector, . - npu_trap_vector

    .option pop
