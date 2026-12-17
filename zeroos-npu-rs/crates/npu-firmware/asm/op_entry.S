/*
 * AN7581 Hart 6 AOT operator sandbox entry, abort return, and trap vector.
 *
 * Byte-aligned with ClankerNPU npu_op_entry.S (.option norvc, 4-byte aligned):
 * Isolated layout: OP_SAVE and OP_TRAP_STACK sit strictly below OP_CTX_ADDR (a0):
 *   OP_SAVE_BASE      = 0x3E904000 (256 bytes, ends 0x3E904100)
 *   OP_TRAP_STACK_TOP = 0x3E904800 (grows down toward 0x3E904100)
 *   (guard gap)         0x3E904800..0x3E904900
 *   OP_CTX_ADDR       = 0x3E904900
 *   OP_SANDBOX_STACK  = 0x3E905C00
 */

    .equ OP_SAVE_BASE,      0x3E904000
    .equ OP_TRAP_STACK_TOP, 0x3E904800
    .equ OP_CTX_ADDR,       0x3E904900
    .equ OP_SANDBOX_STACK,  0x3E905C00
    .equ OP_SLOT_LO,        0x84180000
    .equ OP_SLOT_HI,        0x841A0000
    .equ OP_PRIV_LO,        0x841D0000
    .equ OP_PRIV_HI,        0x841F0000

    .equ SAVE_SP,           0x00
    .equ SAVE_RA,           0x04
    .equ SAVE_S0,           0x08
    .equ SAVE_S1,           0x0C
    .equ SAVE_S2,           0x10
    .equ SAVE_S3,           0x14
    .equ SAVE_S4,           0x18
    .equ SAVE_S5,           0x1C
    .equ SAVE_S6,           0x20
    .equ SAVE_S7,           0x24
    .equ SAVE_S8,           0x28
    .equ SAVE_S9,           0x2C
    .equ SAVE_S10,          0x30
    .equ SAVE_S11,          0x34
    .equ SAVE_GP,           0x38
    .equ SAVE_TP,           0x3C
    .equ SAVE_ENTRY,        0x40
    .equ SAVE_START,        0x44
    .equ SAVE_END,          0x48
    .equ SAVE_ACTIVE,       0x4C
    .equ SAVE_RET,          0x50
    .equ SAVE_ABORTED,      0x54
    .equ SAVE_CAUSE,        0x58
    .equ SAVE_MEPC,         0x5C
    .equ SAVE_MTVAL,        0x60

    .section .text.op_entry, "ax", @progbits
    .option push
    .option norvc

/* u32 op_enter(u32 entry) */
    .align 2
    .globl op_enter
    .type  op_enter, @function
op_enter:
    /* Entry bounds guard: 4-byte aligned, strictly in OP_EXEC_PRIVATE */
    andi    t0, a0, 3
    bnez    t0, .Lop_bad_entry
    li      t0, OP_PRIV_LO
    bltu    a0, t0, .Lop_bad_entry
    li      t0, OP_PRIV_HI
    bgeu    a0, t0, .Lop_bad_entry
.Lop_entry_ok:
    csrci   mstatus, 8

    li      t0, OP_SAVE_BASE
    sw      sp, SAVE_SP(t0)
    sw      ra, SAVE_RA(t0)
    sw      s0, SAVE_S0(t0)
    sw      s1, SAVE_S1(t0)
    sw      s2, SAVE_S2(t0)
    sw      s3, SAVE_S3(t0)
    sw      s4, SAVE_S4(t0)
    sw      s5, SAVE_S5(t0)
    sw      s6, SAVE_S6(t0)
    sw      s7, SAVE_S7(t0)
    sw      s8, SAVE_S8(t0)
    sw      s9, SAVE_S9(t0)
    sw      s10, SAVE_S10(t0)
    sw      s11, SAVE_S11(t0)
    sw      gp, SAVE_GP(t0)
    sw      tp, SAVE_TP(t0)
    sw      a0, SAVE_ENTRY(t0)

    csrr    t1, mcycle
    sw      t1, SAVE_START(t0)
    sw      zero, SAVE_END(t0)
    sw      zero, SAVE_RET(t0)
    sw      zero, SAVE_ABORTED(t0)
    sw      zero, SAVE_CAUSE(t0)
    sw      zero, SAVE_MEPC(t0)
    sw      zero, SAVE_MTVAL(t0)
    li      t2, 1
    sw      t2, SAVE_ACTIVE(t0)

    /* Sandbox ABI: a0 = OP_CTX, a1 = sp = OP_SANDBOX_STACK. */
    mv      t3, a0
    li      a0, OP_CTX_ADDR
    li      a1, OP_SANDBOX_STACK
    mv      sp, a1
    csrsi   mstatus, 8
    jalr    ra, 0(t3)

    /* Normal return: mask IRQs before touching OP_SAVE. */
    csrci   mstatus, 8
    li      t0, OP_SAVE_BASE
    sw      a0, SAVE_RET(t0)
    csrr    t1, mcycle
    sw      t1, SAVE_END(t0)
    sw      zero, SAVE_ACTIVE(t0)

    lw      a0, SAVE_RET(t0)
    lw      ra, SAVE_RA(t0)
    lw      s0, SAVE_S0(t0)
    lw      s1, SAVE_S1(t0)
    lw      s2, SAVE_S2(t0)
    lw      s3, SAVE_S3(t0)
    lw      s4, SAVE_S4(t0)
    lw      s5, SAVE_S5(t0)
    lw      s6, SAVE_S6(t0)
    lw      s7, SAVE_S7(t0)
    lw      s8, SAVE_S8(t0)
    lw      s9, SAVE_S9(t0)
    lw      s10, SAVE_S10(t0)
    lw      s11, SAVE_S11(t0)
    lw      gp, SAVE_GP(t0)
    lw      tp, SAVE_TP(t0)
    lw      sp, SAVE_SP(t0)
    ret
.Lop_bad_entry:
    li      a0, 0xF0000002
    ret
    .size op_enter, . - op_enter

/* Trap/fault/timeout recovery return. */
    .align 2
    .globl op_abort_leave
    .type  op_abort_leave, @function
op_abort_leave:
    csrci   mstatus, 8
    li      t0, OP_SAVE_BASE
    csrr    t1, mcycle
    sw      t1, SAVE_END(t0)
    sw      zero, SAVE_ACTIVE(t0)
    li      t1, 1
    sw      t1, SAVE_ABORTED(t0)
    lw      a0, SAVE_RET(t0)
    lw      ra, SAVE_RA(t0)
    lw      s0, SAVE_S0(t0)
    lw      s1, SAVE_S1(t0)
    lw      s2, SAVE_S2(t0)
    lw      s3, SAVE_S3(t0)
    lw      s4, SAVE_S4(t0)
    lw      s5, SAVE_S5(t0)
    lw      s6, SAVE_S6(t0)
    lw      s7, SAVE_S7(t0)
    lw      s8, SAVE_S8(t0)
    lw      s9, SAVE_S9(t0)
    lw      s10, SAVE_S10(t0)
    lw      s11, SAVE_S11(t0)
    lw      gp, SAVE_GP(t0)
    lw      tp, SAVE_TP(t0)
    lw      sp, SAVE_SP(t0)
    ret
    .size op_abort_leave, . - op_abort_leave

/* Dedicated Hart 6 trap vector using mscratch -> OP_TRAP_STACK_TOP (0x3E904800). */
    .align 2
    .globl op_trap_vector
    .type  op_trap_vector, @function
op_trap_vector:
    csrrw   sp, mscratch, sp
    addi    sp, sp, -128

    sw      x1,   4(sp)
    sw      x3,  12(sp)
    sw      x4,  16(sp)
    sw      x5,  20(sp)
    sw      x6,  24(sp)
    sw      x7,  28(sp)
    sw      x8,  32(sp)
    sw      x9,  36(sp)
    sw      x10, 40(sp)
    sw      x11, 44(sp)
    sw      x12, 48(sp)
    sw      x13, 52(sp)
    sw      x14, 56(sp)
    sw      x15, 60(sp)
    sw      x16, 64(sp)
    sw      x17, 68(sp)
    sw      x18, 72(sp)
    sw      x19, 76(sp)
    sw      x20, 80(sp)
    sw      x21, 84(sp)
    sw      x22, 88(sp)
    sw      x23, 92(sp)
    sw      x24, 96(sp)
    sw      x25, 100(sp)
    sw      x26, 104(sp)
    sw      x27, 108(sp)
    sw      x28, 112(sp)
    sw      x29, 116(sp)
    sw      x30, 120(sp)
    sw      x31, 124(sp)

    csrr    t0, mscratch
    sw      t0,   8(sp)

    li      t0, OP_SAVE_BASE
    lw      t1, SAVE_ACTIVE(t0)
    beqz    t1, .Ltrap_gp_ok
    lw      gp, SAVE_GP(t0)
.Ltrap_gp_ok:
    csrr    a0, mcause
    csrr    a1, mepc
    csrr    a2, mtval
    mv      a3, sp
    call    op_trap_dispatch

    csrw    mepc, a0
    /* Clear mstatus.MPIE (bit 7 = 0x80) on abort path so mret enters op_abort_leave
     * with MIE=0, eliminating the 1-instruction IRQ re-entry window before csrci. */
    la      t0, op_abort_leave
    bne     a0, t0, .Ltrap_keep_mpie
    li      t0, 0x80
    csrc    mstatus, t0
.Ltrap_keep_mpie:
    li      t0, OP_TRAP_STACK_TOP
    csrw    mscratch, t0

    lw      x1,   4(sp)
    lw      x3,  12(sp)
    lw      x4,  16(sp)
    lw      x5,  20(sp)
    lw      x6,  24(sp)
    lw      x7,  28(sp)
    lw      x8,  32(sp)
    lw      x9,  36(sp)
    lw      x10, 40(sp)
    lw      x11, 44(sp)
    lw      x12, 48(sp)
    lw      x13, 52(sp)
    lw      x14, 56(sp)
    lw      x15, 60(sp)
    lw      x16, 64(sp)
    lw      x17, 68(sp)
    lw      x18, 72(sp)
    lw      x19, 76(sp)
    lw      x20, 80(sp)
    lw      x21, 84(sp)
    lw      x22, 88(sp)
    lw      x23, 92(sp)
    lw      x24, 96(sp)
    lw      x25, 100(sp)
    lw      x26, 104(sp)
    lw      x27, 108(sp)
    lw      x28, 112(sp)
    lw      x29, 116(sp)
    lw      x30, 120(sp)
    lw      x31, 124(sp)
    lw      sp,   8(sp)
    mret
    .size op_trap_vector, . - op_trap_vector

    .option pop
