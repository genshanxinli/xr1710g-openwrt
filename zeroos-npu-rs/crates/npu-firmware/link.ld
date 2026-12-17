/*
 * ZeroOS-NPU-rs Wave 2 full 8-Hart linker script for AN7581 (XR1710G)
 * Enforces all DRAM & Data SRAM hardware window invariants at link time:
 *   - .text.hot <= 8,192 B (I-Cache budget)
 *   - __image_end <= 0x84040000 and __stack7 <= 0x84040000 (DP_Arena guard)
 *   - __bss_end < 0x3E904000 and __bss_end + 0x1000 <= 0x3E907800 (Data SRAM guard)
 *   - .data non-empty and 4-byte aligned (en7581_MT7996_npu_data.bin)
 */

OUTPUT_ARCH(riscv)
ENTRY(_start)

MEMORY
{
    DRAM (rwx)  : ORIGIN = 0x84000000, LENGTH = 2M
    /* AN7581 Data SRAM: 0x3E908000..0x3E90FFFF aliases the low 32 KiB */
    SRAM (rw)   : ORIGIN = 0x3E900000, LENGTH = 32K
}

SECTIONS
{
    .text : ALIGN(4) {
        KEEP(*(.text.init))
        . = ALIGN(4);
        __text_hot_start = .;
        KEEP(*(.text.hot.asm))
        *(.text.hot .text.hot.*)
        __text_hot_end = .;
        . = ALIGN(64);
        *(.text.hart3 .text.hart3.*)
        *(.text.asm .text.asm.*)
        *(.text .text.*)
    } > DRAM

    .rodata : ALIGN(4) {
        *(.rodata .rodata.*)
        *(.srodata .srodata.*)
    } > DRAM

    __image_end = .;

    .data : ALIGN(4) {
        __data_start = .;
        KEEP(*(.data.npu_boot))
        *(.data .data.*)
        *(.sdata .sdata.*)
        . = ALIGN(4);
        __data_end = .;
    } > SRAM

    __global_pointer$ = __data_start + 0x800;

    .bss (NOLOAD) : ALIGN(4) {
        __bss_start = .;
        *(.bss .bss.*)
        *(.sbss .sbss.*)
        *(COMMON)
        . = ALIGN(4);
        __bss_end = .;
    } > SRAM

    ASSERT(__data_end > __data_start, ".data must be non-empty for npu_data.bin")
    ASSERT(((__data_end - __data_start) & 3) == 0, ".data must be 4-byte aligned")
    ASSERT(__bss_end < 0x3E904000, "globals overlap operator scratch")
    ASSERT(__bss_end + 0x1000 <= 0x3E907800,
           "data+bss+NDBG exceeds the Data SRAM upper window")

    .op_scratch 0x3E904000 (NOLOAD) : {
        __op_scratch_start = .;
        . += 0x2000;
        __op_scratch_end = .;
    } > SRAM
    ASSERT(__op_scratch_start == 0x3E904000, "op scratch base changed")
    ASSERT(__op_scratch_end == 0x3E906000, "op scratch end changed")
    ASSERT(__bss_end <= __op_scratch_start, "bss overlaps op scratch")

    .sram_guard1 0x3E906000 (NOLOAD) : {
        __sram_guard1_start = .;
        . += 0x0800;
        __sram_guard1_end = .;
    } > SRAM
    ASSERT(__sram_guard1_start == 0x3E906000, "SRAM guard1 canary base changed")
    ASSERT(__sram_guard1_end == 0x3E906800, "SRAM guard1 canary end changed")
    ASSERT(__op_scratch_end == __sram_guard1_start, "op scratch overlaps SRAM guard1")

    .ndbg_win 0x3E906800 (NOLOAD) : {
        __ndbg_base = .;
        . += 0x1000;
        __ndbg_end = .;
    } > SRAM
    ASSERT(__ndbg_base == 0x3E906800, "NDBG base changed")
    ASSERT(__ndbg_end == 0x3E907800, "NDBG end changed")
    ASSERT(__sram_guard1_end == __ndbg_base, "SRAM guard1 overlaps NDBG")

    .sram_priv 0x3E907800 (NOLOAD) : {
        __sram_priv_start = .;
        . += 0x800;
        __sram_priv_end = .;
    } > SRAM
    ASSERT(__sram_priv_start == 0x3E907800, "W3 window must follow NDBG")
    ASSERT(__ndbg_end == __sram_priv_start, "NDBG overlaps W3 window")
    ASSERT(__sram_priv_end == 0x3E908000, "W3 window must end at 32K usable SRAM end")

    .stack (NOLOAD) : ALIGN(16) {
        __stack_base = .;
        . += 0x20000;
        __stack_end = .;
    } > DRAM

    /* Private NPU runtime state in DRAM tail after __shared_end (0x841ACA00),
     * strictly outside DP_Arena (0x84040000..0x84140000), host-writable
     * FT_CMD_WIN (0x84140000..0x84180000), AOT slots, TLM, TR-471, and Shared. */
    .dram_bss 0x841B0000 (NOLOAD) : ALIGN(16) {
        __dram_bss_start = .;
        *(.dram_bss .dram_bss.*)
        . = ALIGN(16);
        __dram_bss_end = .;
    } > DRAM

    /DISCARD/ : {
        *(.eh_frame)
        *(.eh_frame_hdr)
        *(.comment)
        *(.note.*)
    }
}

__STACK_SIZE = 0x4000;
__stack0 = __stack_base + 1 * __STACK_SIZE;
__stack1 = __stack_base + 2 * __STACK_SIZE;
__stack2 = __stack_base + 3 * __STACK_SIZE;
__stack3 = __stack_base + 4 * __STACK_SIZE;
__stack4 = __stack_base + 5 * __STACK_SIZE;
__stack5 = __stack_base + 6 * __STACK_SIZE;
__stack6 = __stack_base + 7 * __STACK_SIZE;
__stack7 = __stack_base + 8 * __STACK_SIZE;

/* Fixed DRAM windows (DP_Arena + FT_CMD_WIN + AOT slots + TLM + TR-471 + Shared) */
__dp_arena_base   = 0x84040000;
__dp_arena_end    = 0x84140000;
__ft_cmd_win_base = 0x84140000;
__ft_cmd_win_end  = 0x84180000;
__op_slot_base    = 0x84180000;
__op_slot_size    = 0x8000;
__op_slot_count   = 4;
__op_slot_end     = __op_slot_base + __op_slot_count * __op_slot_size;
__tlm_ring_base   = 0x841A0000;
__tlm_ring_end    = __tlm_ring_base + 0x4000;
__tr471_base      = 0x841A4000;
__tr471_end       = __tr471_base + 0x1000;
__shared_base           = 0x841A5000;
__shared_end            = __shared_base + 0x7A00;
__op_exec_private_base  = 0x841D0000;
__op_exec_private_size  = 0x8000;
__op_exec_private_count = 4;
__op_exec_private_end   = __op_exec_private_base + __op_exec_private_count * __op_exec_private_size;

ASSERT(__text_hot_end > __text_hot_start, ".text.hot must be non-empty")
ASSERT(__text_hot_end - __text_hot_start <= 6144, ".text.hot exceeds 6 KiB Wave 3 I-Cache budget")
ASSERT(__image_end <= __stack_base, "image overlaps per-hart stacks")
ASSERT(__stack7 <= __dp_arena_base, "stacks overlap DP_Arena (0x84040000)")
ASSERT(__image_end <= __dp_arena_base, "image overlaps DP_Arena (0x84040000)")
ASSERT(__dp_arena_end == __ft_cmd_win_base, "DP_Arena overlaps FT_CMD_WIN")
ASSERT(__ft_cmd_win_end == __op_slot_base, "FT_CMD_WIN overlaps AOT operator slots")
ASSERT(__dram_bss_start >= __shared_end, "dram_bss overlaps shared window")
ASSERT(__dram_bss_start >= __ft_cmd_win_end, "dram_bss overlaps FT_CMD_WIN (0x84140000..0x84180000)")
ASSERT(__dram_bss_start == 0x841B0000, "dram_bss must start at private DRAM tail 0x841B0000")
ASSERT(__stack_end == __stack7, ".stack size must match 8 * __STACK_SIZE (0x20000)")
ASSERT(__dram_bss_end <= __op_exec_private_base, "dram_bss overlaps OP_EXEC_PRIVATE (0x841D0000)")
ASSERT(__op_exec_private_end == 0x841F0000, "OP_EXEC_PRIVATE window end must be 0x841F0000")
ASSERT(__dram_bss_end <= 0x84200000, "dram_bss exceeds 2 MiB DRAM window")
ASSERT(__op_slot_end == 0x841A0000, "AOT operator slot window changed")
ASSERT(__op_slot_end == __tlm_ring_base, "TLM ring must follow AOT slots")
ASSERT(__tlm_ring_end == __tr471_base, "TR-471 must follow TLM ring")
ASSERT(__tr471_end <= 0x84200000, "TR-471 page exceeds DRAM window")
ASSERT(__tr471_end == __shared_base, "shared window must follow TR-471")
ASSERT(__shared_end <= 0x84200000, "shared window exceeds DRAM window")
