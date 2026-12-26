//! AN7581 Field Debug Block (`NDBG_BASE_FIXED = 0x3E90_6800`, 4 KiB).
//! Aligned with `ClankerNPU/npu_dbg.c` and K2 `RoWindow::NdbgRo`.

use core::mem::{offset_of, size_of};

use npu_abi_spec::ctl::RoWindow;
use npu_hal_iface::{regs, CacheOps, HwMutexOps, MmioOps};
use npu_sram::{NDBG_BASE, NDBG_END, NDBG_SIZE};

pub const NDBG_BASE_FIXED: u32 = regs::NDBG_BASE_FIXED;
pub const NDBG_WINDOW_SIZE: u32 = NDBG_SIZE;
pub const NDBG_WORDS: usize = (NDBG_SIZE / 4) as usize;
pub const NDBG_LAYOUT: u32 = 1;
pub const NDBG_MAX_HARTS: usize = 8;
pub const NDBG_MAX_SYMS: usize = 16;
pub const NDBG_MAX_COUNTERS: usize = 96;
pub const NDBG_TRACE_DEPTH: usize = 16;
pub const NDBG_BUF_WORDS: usize = 256;

#[inline(always)]
pub const fn ndbg_tag(a: u8, b: u8, c: u8, d: u8) -> u32 {
    ((a as u32) << 24) | ((b as u32) << 16) | ((c as u32) << 8) | (d as u32)
}

pub const NDBG_MAGIC: u32 = ndbg_tag(b'N', b'D', b'B', b'G');
pub mod loop_tag {
    use super::ndbg_tag;

    pub const TUNL: u32 = ndbg_tag(b'T', b'U', b'N', b'L');
    pub const ERXD: u32 = ndbg_tag(b'E', b'R', b'X', b'D');
    pub const ETXF: u32 = ndbg_tag(b'E', b'T', b'X', b'F');
    pub const ETX1: u32 = ndbg_tag(b'E', b'T', b'X', b'1');
    pub const EC3L: u32 = ndbg_tag(b'E', b'C', b'3', b'L');
    pub const ERFL: u32 = ndbg_tag(b'E', b'R', b'F', b'L');
    pub const DBA5: u32 = ndbg_tag(b'D', b'B', b'A', b'5');
    pub const IDLE: u32 = ndbg_tag(b'I', b'D', b'L', b'E');
}

#[repr(u32)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum NdbgSubsys {
    Mbox = 0,
    Wifi = 1,
    Tdma = 2,
    Tunnel = 3,
    L4s = 4,
    Ppe = 5,
    Dba = 6,
    Sram = 7,
    Trap = 8,
    Stats = 15,
}

impl NdbgSubsys {
    #[inline(always)]
    pub const fn mask_bit(self) -> u32 {
        1u32 << (self as u32)
    }
}

#[repr(usize)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum NdbgCounter {
    TunPkts = 0,
    TunVxlanEnc = 1,
    TunVxlanDec = 2,
    TunSrv6Enc = 3,
    TunSrv6End = 4,
    TunMap = 5,
    TunFrag = 6,
    TunReasm = 7,
    TunDrop = 8,
    TunInvalid = 9,
    BridgeEgressFail = 10,
    L4sPkts = 12,
    L4sMarks = 13,
    L4sQlen = 14,
    PpeMails = 16,
    PpeLast = 17,
    DbaMails = 20,
    DbaFrames = 21,
    TdmaTxFull = 24,
    SramAllocs = 32,
    SramUsed = 33,
    WifiRxPkts = 40,
    WifiTxPkts = 41,
    WifiErrs = 42,
    LanRxPkts = 44,
    LanTxPkts = 45,
    LanErrs = 46,
    MboxErrs = 48,
    SramErrs = 49,
    TrapErrs = 50,
    // Hart 6 AOT status counters (slots 52..59)
    AotLoadedMask = 52,
    AotExecCount = 53,
    AotLastCycles = 54,
    AotLastRet = 55,
    AotFaultCount = 56,
    AotLastSlotGen = 57,
    AotLastFault = 58,
    AotBypassState = 59,
    // Lock-free per-hart PMU counters (slots 60..71, disjoint per hart)
    H2WorkCycles = 60,
    H2WorkFrames = 61,
    H1WorkCycles = 62,
    H1WorkFrames = 63,
    H1BusyCycles = 64,
    H1TotalCycles = 65,
    H2BusyCycles = 66,
    H2TotalCycles = 67,
    H3BusyCycles = 68,
    H3TotalCycles = 69,
    H4BusyCycles = 70,
    H4TotalCycles = 71,
    // Wave 9 M4 single-writer per-hart counters (slots 72..78)
    H5WorkCycles = 72,
    H5WorkFrames = 73,
    H5BusyCycles = 74,
    H5TotalCycles = 75,
    H1PpeTxEnq = 76,
    H1PpeTxKicks = 77,
    H1PpeFallbackTxq = 78,
    // Wave 2 W2-T03 (CANON-074 + CANON-070): control-plane per-hart cycle counters & boot PLL clock (slots 79..85)
    H0BusyCycles = 79,
    H0TotalCycles = 80,
    H6BusyCycles = 81,
    H6TotalCycles = 82,
    H7BusyCycles = 83,
    H7TotalCycles = 84,
    BootCpuClkMhz = 85,
}
#[repr(u32)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum NdbgCmd {
    None = 0,
    Ping = 1,
    Read = 2,
    Write = 3,
    Copy = 4,
    Hexdump = 5,
    Status = 6,
    Clear = 7,
    Trace = 8,
    Bridge = 9,
    Sram = 10,
    Csr = 11,
    Prof = 12,
}

#[repr(u32)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum NdbgStatus {
    Ok = 0,
    Unknown = 1,
    BadArg = 2,
    NotSup = 3,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct NdbgHart {
    pub loop_tag: u32,
    pub beat: u32,
    pub in_isr: u32,
    pub trace_wr: u32,
    pub mails: u32,
    pub last_mail: u32,
    pub trap_cnt: u32,
    pub mcause: u32,
    pub mepc: u32,
    pub mtval: u32,
    pub ra: u32,
    pub sp: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct NdbgSym {
    pub tag: u32,
    pub addr: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct NdbgTrace {
    pub tick: u32,
    pub id: u32,
    pub a: u32,
    pub b: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NdbgBlock {
    pub magic: u32,
    pub layout: u32,
    pub size: u32,
    pub harts: u32,
    pub version: [u32; 12],
    pub trace_mask: u32,
    pub print_mask: u32,
    pub cmd_hart: u32,
    pub cmd: u32,
    pub arg: [u32; 3],
    pub ret: [u32; 2],
    pub done: u32,
    pub status: u32,
    pub rsv: [u32; 5],
    pub hart: [NdbgHart; NDBG_MAX_HARTS],
    pub sym: [NdbgSym; NDBG_MAX_SYMS],
    pub cnt: [u32; NDBG_MAX_COUNTERS],
    pub trace: [[NdbgTrace; NDBG_TRACE_DEPTH]; NDBG_MAX_HARTS],
    pub buf: [u32; NDBG_BUF_WORDS],
}
pub mod off {
    use super::*;

    pub const MAGIC: u32 = offset_of!(NdbgBlock, magic) as u32;
    pub const LAYOUT: u32 = offset_of!(NdbgBlock, layout) as u32;
    pub const SIZE: u32 = offset_of!(NdbgBlock, size) as u32;
    pub const HARTS: u32 = offset_of!(NdbgBlock, harts) as u32;
    pub const VERSION: u32 = offset_of!(NdbgBlock, version) as u32;
    pub const TRACE_MASK: u32 = offset_of!(NdbgBlock, trace_mask) as u32;
    pub const PRINT_MASK: u32 = offset_of!(NdbgBlock, print_mask) as u32;
    pub const CMD_HART: u32 = offset_of!(NdbgBlock, cmd_hart) as u32;
    pub const CMD: u32 = offset_of!(NdbgBlock, cmd) as u32;
    pub const ARG: u32 = offset_of!(NdbgBlock, arg) as u32;
    pub const RET: u32 = offset_of!(NdbgBlock, ret) as u32;
    pub const DONE: u32 = offset_of!(NdbgBlock, done) as u32;
    pub const STATUS: u32 = offset_of!(NdbgBlock, status) as u32;
    pub const HART_BASE: u32 = offset_of!(NdbgBlock, hart) as u32;
    pub const HART_STRIDE: u32 = size_of::<NdbgHart>() as u32;
    pub const SYM_BASE: u32 = offset_of!(NdbgBlock, sym) as u32;
    pub const SYM_STRIDE: u32 = size_of::<NdbgSym>() as u32;
    pub const CNT_BASE: u32 = offset_of!(NdbgBlock, cnt) as u32;
    pub const TRACE_BASE: u32 = offset_of!(NdbgBlock, trace) as u32;
    pub const TRACE_STRIDE: u32 = size_of::<NdbgTrace>() as u32;
    pub const BUF_BASE: u32 = offset_of!(NdbgBlock, buf) as u32;

    pub const HART_LOOP: u32 = offset_of!(NdbgHart, loop_tag) as u32;
    pub const HART_BEAT: u32 = offset_of!(NdbgHart, beat) as u32;
    pub const HART_IN_ISR: u32 = offset_of!(NdbgHart, in_isr) as u32;
    pub const HART_TRACE_WR: u32 = offset_of!(NdbgHart, trace_wr) as u32;
    pub const HART_MAILS: u32 = offset_of!(NdbgHart, mails) as u32;
    pub const HART_LAST_MAIL: u32 = offset_of!(NdbgHart, last_mail) as u32;
    pub const HART_TRAP_CNT: u32 = offset_of!(NdbgHart, trap_cnt) as u32;
    pub const HART_MCAUSE: u32 = offset_of!(NdbgHart, mcause) as u32;
    pub const HART_MEPC: u32 = offset_of!(NdbgHart, mepc) as u32;
    pub const HART_MTVAL: u32 = offset_of!(NdbgHart, mtval) as u32;
    pub const HART_RA: u32 = offset_of!(NdbgHart, ra) as u32;
    pub const HART_SP: u32 = offset_of!(NdbgHart, sp) as u32;
}
const _: () = {
    let (ro_base, ro_size) = RoWindow::NdbgRo.bounds();
    assert!(ro_base == NDBG_BASE_FIXED);
    assert!(ro_size == NDBG_WINDOW_SIZE);
    assert!(NDBG_BASE == NDBG_BASE_FIXED);
    assert!(NDBG_END == NDBG_BASE_FIXED + NDBG_WINDOW_SIZE);
    assert!(size_of::<NdbgHart>() == 0x30);
    assert!(size_of::<NdbgSym>() == 0x08);
    assert!(size_of::<NdbgTrace>() == 0x10);
    assert!(size_of::<NdbgBlock>() == 0x1000);
    assert!(off::MAGIC == 0x000);
    assert!(off::LAYOUT == 0x004);
    assert!(off::SIZE == 0x008);
    assert!(off::HARTS == 0x00C);
    assert!(off::VERSION == 0x010);
    assert!(off::TRACE_MASK == 0x040);
    assert!(off::PRINT_MASK == 0x044);
    assert!(off::CMD_HART == 0x048);
    assert!(off::CMD == 0x04C);
    assert!(off::ARG == 0x050);
    assert!(off::RET == 0x05C);
    assert!(off::DONE == 0x064);
    assert!(off::STATUS == 0x068);
    assert!(off::HART_BASE == 0x080);
    assert!(off::SYM_BASE == 0x200);
    assert!(off::CNT_BASE == 0x280);
    assert!(off::TRACE_BASE == 0x400);
    assert!(off::BUF_BASE == 0xC00);
    assert!(off::HART_LOOP == 0x00);
    assert!(off::HART_BEAT == 0x04);
    assert!(off::HART_IN_ISR == 0x08);
    assert!(off::HART_TRACE_WR == 0x0C);
    assert!(off::HART_MAILS == 0x10);
    assert!(off::HART_LAST_MAIL == 0x14);
    assert!(off::HART_TRAP_CNT == 0x18);
    assert!(off::HART_MCAUSE == 0x1C);
    assert!(off::HART_MEPC == 0x20);
    assert!(off::HART_MTVAL == 0x24);
    assert!(off::HART_RA == 0x28);
    assert!(off::HART_SP == 0x2C);
    // Wave 2 W2-T03 (CANON-074 + CANON-070): compile-time bounds & H1..H5 orthogonality guards
    assert!(size_of::<NdbgBlock>() <= NDBG_WINDOW_SIZE as usize);
    assert!((NdbgCounter::H1PpeFallbackTxq as usize) == 78);
    assert!((NdbgCounter::H0BusyCycles as usize) == 79);
    assert!((NdbgCounter::H0TotalCycles as usize) == 80);
    assert!((NdbgCounter::H6BusyCycles as usize) == 81);
    assert!((NdbgCounter::H6TotalCycles as usize) == 82);
    assert!((NdbgCounter::H7BusyCycles as usize) == 83);
    assert!((NdbgCounter::H7TotalCycles as usize) == 84);
    assert!((NdbgCounter::BootCpuClkMhz as usize) == 85);
    assert!((NdbgCounter::BootCpuClkMhz as usize) < NDBG_MAX_COUNTERS);
    assert!((NdbgCounter::H5TotalCycles as usize) < (NdbgCounter::H0BusyCycles as usize));
    assert!(off::CNT_BASE + ((NdbgCounter::BootCpuClkMhz as u32) << 2) + 4 <= off::TRACE_BASE);
};
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NdbgHeader {
    pub magic: u32,
    pub layout: u32,
    pub size: u32,
    pub harts: u32,
}

#[derive(Copy, Clone, Debug)]
pub struct NdbgWindow {
    base: u32,
}

impl Default for NdbgWindow {
    fn default() -> Self {
        Self::new()
    }
}

impl NdbgWindow {
    #[inline(always)]
    pub const fn new() -> Self {
        Self { base: NDBG_BASE_FIXED }
    }

    #[inline(always)]
    pub const fn at_base(base: u32) -> Self {
        Self { base }
    }

    #[inline(always)]
    pub const fn base(&self) -> u32 {
        self.base
    }

    #[inline(always)]
    const fn hart_base(&self, hart: u8) -> Option<u32> {
        if (hart as usize) >= NDBG_MAX_HARTS {
            return None;
        }
        Some(self.base + off::HART_BASE + (hart as u32) * off::HART_STRIDE)
    }

    pub fn init<H: MmioOps + CacheOps>(&self, hal: &H, version: &[u8]) {
        let mut i = 0u32;
        while (i as usize) < NDBG_WORDS {
            hal.write32(self.base + (i << 2), 0);
            i += 1;
        }
        let mut ver_words = [0u32; 12];
        let mut idx = 0usize;
        while idx < 47 {
            let b = match version.get(idx) {
                Some(&c) if c != 0 => c,
                _ => break,
            };
            let w = idx >> 2;
            let shift = 24u32.saturating_sub(((idx & 3) as u32) << 3);
            if let Some(slot) = ver_words.get_mut(w) {
                *slot |= (b as u32) << shift;
            }
            idx += 1;
        }
        let mut w = 0usize;
        while w < ver_words.len() {
            if let Some(&word) = ver_words.get(w) {
                hal.write32(self.base + off::VERSION + ((w as u32) << 2), word);
            }
            w += 1;
        }
        hal.write32(self.base + off::LAYOUT, NDBG_LAYOUT);
        hal.write32(self.base + off::SIZE, NDBG_WINDOW_SIZE);
        hal.write32(self.base + off::HARTS, NDBG_MAX_HARTS as u32);
        hal.wmb();
        hal.write32(self.base + off::MAGIC, NDBG_MAGIC);
        hal.wmb();
    }
    pub fn read_header<H: MmioOps>(&self, hal: &H) -> NdbgHeader {
        NdbgHeader {
            magic: hal.read32(self.base + off::MAGIC),
            layout: hal.read32(self.base + off::LAYOUT),
            size: hal.read32(self.base + off::SIZE),
            harts: hal.read32(self.base + off::HARTS),
        }
    }

    pub fn set_sym<H: MmioOps>(&self, hal: &H, idx: usize, tag: u32, addr: u32) -> bool {
        if idx >= NDBG_MAX_SYMS {
            return false;
        }
        let entry = self.base + off::SYM_BASE + (idx as u32) * off::SYM_STRIDE;
        hal.write32(entry, tag);
        hal.write32(entry + 4, addr);
        true
    }

    pub fn read_sym<H: MmioOps>(&self, hal: &H, idx: usize) -> Option<NdbgSym> {
        if idx >= NDBG_MAX_SYMS {
            return None;
        }
        let entry = self.base + off::SYM_BASE + (idx as u32) * off::SYM_STRIDE;
        Some(NdbgSym {
            tag: hal.read32(entry),
            addr: hal.read32(entry + 4),
        })
    }

    #[inline(always)]
    pub fn set_trace_mask<H: MmioOps>(&self, hal: &H, mask: u32) {
        hal.write32(self.base + off::TRACE_MASK, mask);
    }

    #[inline(always)]
    pub fn set_print_mask<H: MmioOps>(&self, hal: &H, mask: u32) {
        hal.write32(self.base + off::PRINT_MASK, mask);
    }

    pub fn set_hart_loop<H: MmioOps>(&self, hal: &H, hart: u8, tag: u32) -> bool {
        let Some(hb) = self.hart_base(hart) else {
            return false;
        };
        hal.write32(hb + off::HART_LOOP, tag);
        true
    }

    pub fn beat<H: MmioOps>(&self, hal: &H, hart: u8) -> Option<u32> {
        let hb = self.hart_base(hart)?;
        let next = hal.read32(hb + off::HART_BEAT).wrapping_add(1);
        hal.write32(hb + off::HART_BEAT, next);
        Some(next)
    }

    pub fn set_in_isr<H: MmioOps>(&self, hal: &H, hart: u8, in_isr: bool) -> bool {
        let Some(hb) = self.hart_base(hart) else {
            return false;
        };
        hal.write32(hb + off::HART_IN_ISR, if in_isr { 1 } else { 0 });
        true
    }
    pub fn record_mail<H: MmioOps>(
        &self,
        hal: &H,
        hart: u8,
        func_idx: u32,
        base_ptr: u32,
        ret: u32,
    ) -> bool {
        let Some(hb) = self.hart_base(hart) else {
            return false;
        };
        let mails = hal.read32(hb + off::HART_MAILS).wrapping_add(1);
        let last = ((func_idx & 0xFF) << 24) | ((base_ptr & 0xFFFF) << 8) | (ret & 0xFF);
        hal.write32(hb + off::HART_MAILS, mails);
        hal.write32(hb + off::HART_LAST_MAIL, last);
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_trap<H: MmioOps>(
        &self,
        hal: &H,
        hart: u8,
        mcause: u32,
        mepc: u32,
        mtval: u32,
        ra: u32,
        sp: u32,
    ) -> bool {
        let Some(hb) = self.hart_base(hart) else {
            return false;
        };
        let traps = hal.read32(hb + off::HART_TRAP_CNT).wrapping_add(1);
        hal.write32(hb + off::HART_TRAP_CNT, traps);
        hal.write32(hb + off::HART_MCAUSE, mcause);
        hal.write32(hb + off::HART_MEPC, mepc);
        hal.write32(hb + off::HART_MTVAL, mtval);
        hal.write32(hb + off::HART_RA, ra);
        hal.write32(hb + off::HART_SP, sp);
        self.inc_counter(hal, NdbgCounter::TrapErrs);
        true
    }

    pub fn read_hart<H: MmioOps>(&self, hal: &H, hart: u8) -> Option<NdbgHart> {
        let hb = self.hart_base(hart)?;
        Some(NdbgHart {
            loop_tag: hal.read32(hb + off::HART_LOOP),
            beat: hal.read32(hb + off::HART_BEAT),
            in_isr: hal.read32(hb + off::HART_IN_ISR),
            trace_wr: hal.read32(hb + off::HART_TRACE_WR),
            mails: hal.read32(hb + off::HART_MAILS),
            last_mail: hal.read32(hb + off::HART_LAST_MAIL),
            trap_cnt: hal.read32(hb + off::HART_TRAP_CNT),
            mcause: hal.read32(hb + off::HART_MCAUSE),
            mepc: hal.read32(hb + off::HART_MEPC),
            mtval: hal.read32(hb + off::HART_MTVAL),
            ra: hal.read32(hb + off::HART_RA),
            sp: hal.read32(hb + off::HART_SP),
        })
    }
    #[inline(always)]
    const fn counter_addr(&self, counter: NdbgCounter) -> u32 {
        self.base + off::CNT_BASE + ((counter as u32) << 2)
    }

    /// Non-atomic best-effort counter increment for single-writer hart counters.
    ///
    /// Note: AN7581 Andes N25F has `RV32A = 0` (no hardware atomic RMW instructions).
    /// For counters shared across multiple harts, use [`Self::inc_counter_locked`] /
    /// [`Self::add_counter_locked`] guarded by a hardware mutex slot.
    #[inline(always)]
    pub fn inc_counter<H: MmioOps>(&self, hal: &H, counter: NdbgCounter) -> u32 {
        self.add_counter(hal, counter, 1)
    }

    /// Non-atomic best-effort counter add for single-writer hart counters (`RV32A = 0`).
    /// For multi-hart shared counters, use [`Self::add_counter_locked`].
    #[inline(always)]
    pub fn add_counter<H: MmioOps>(&self, hal: &H, counter: NdbgCounter, delta: u32) -> u32 {
        let addr = self.counter_addr(counter);
        let next = hal.read32(addr).wrapping_add(delta);
        hal.write32(addr, next);
        next
    }

    /// Hardware-mutex-serialized counter add for multi-hart shared NDBG counters
    /// on AN7581 (`RV32A = 0`). Returns `Some(new_val)` if `mutex_slot` was acquired
    /// within `max_spins`, or `None` on lock contention timeout (never hangs).
    #[inline]
    pub fn add_counter_locked<H: MmioOps + CacheOps + HwMutexOps>(
        &self,
        hal: &H,
        mutex_slot: u8,
        max_spins: u32,
        counter: NdbgCounter,
        delta: u32,
    ) -> Option<u32> {
        let mut spins = 0u32;
        let _guard = loop {
            if let Some(g) = hal.try_lock(mutex_slot) {
                break g;
            }
            spins = spins.wrapping_add(1);
            if spins >= max_spins {
                return None;
            }
        };
        hal.rmb();
        let addr = self.counter_addr(counter);
        let next = hal.read32(addr).wrapping_add(delta);
        hal.write32(addr, next);
        hal.wmb();
        drop(_guard);
        Some(next)
    }

    /// Hardware-mutex-serialized `+1` increment for multi-hart shared NDBG counters.
    #[inline]
    pub fn inc_counter_locked<H: MmioOps + CacheOps + HwMutexOps>(
        &self,
        hal: &H,
        mutex_slot: u8,
        max_spins: u32,
        counter: NdbgCounter,
    ) -> Option<u32> {
        self.add_counter_locked(hal, mutex_slot, max_spins, counter, 1)
    }

    #[inline(always)]
    pub fn set_counter<H: MmioOps>(&self, hal: &H, counter: NdbgCounter, val: u32) {
        hal.write32(self.counter_addr(counter), val);
    }

    #[inline(always)]
    pub fn read_counter<H: MmioOps>(&self, hal: &H, counter: NdbgCounter) -> u32 {
        hal.read32(self.counter_addr(counter))
    }

    /// Appends one 16-byte trace record for `hart`.
    /// Publishes payload words (`tick, id, a, b`) FIRST, issues `hal.wmb()`,
    /// and updates `HART_TRACE_WR` strictly LAST so the ARM host never reads a
    /// half-written trace slot.
    pub fn trace<H: MmioOps + CacheOps>(
        &self,
        hal: &H,
        hart: u8,
        sub: NdbgSubsys,
        ev: u32,
        a: u32,
        b: u32,
        tick: u32,
    ) -> bool {
        let Some(hb) = self.hart_base(hart) else {
            return false;
        };
        if (hal.read32(self.base + off::TRACE_MASK) & sub.mask_bit()) == 0 {
            return false;
        }
        let wr = hal.read32(hb + off::HART_TRACE_WR);
        let slot = wr & ((NDBG_TRACE_DEPTH as u32) - 1);
        let entry_addr = self.base
            + off::TRACE_BASE
            + ((hart as u32) * (NDBG_TRACE_DEPTH as u32) + slot) * off::TRACE_STRIDE;
        let id = ((hart as u32) << 28) | (((sub as u32) & 0xFF) << 20) | (ev & 0xF_FFFF);
        hal.write32(entry_addr, tick);
        hal.write32(entry_addr + 4, id);
        hal.write32(entry_addr + 8, a);
        hal.write32(entry_addr + 12, b);
        hal.wmb();
        hal.write32(hb + off::HART_TRACE_WR, wr.wrapping_add(1));
        true
    }
    pub fn read_trace<H: MmioOps>(&self, hal: &H, hart: u8, slot: usize) -> Option<NdbgTrace> {
        if (hart as usize) >= NDBG_MAX_HARTS || slot >= NDBG_TRACE_DEPTH {
            return None;
        }
        let entry_addr = self.base
            + off::TRACE_BASE
            + ((hart as u32) * (NDBG_TRACE_DEPTH as u32) + (slot as u32)) * off::TRACE_STRIDE;
        Some(NdbgTrace {
            tick: hal.read32(entry_addr),
            id: hal.read32(entry_addr + 4),
            a: hal.read32(entry_addr + 8),
            b: hal.read32(entry_addr + 12),
        })
    }

    pub fn clear_counters_and_traces<H: MmioOps>(&self, hal: &H) {
        let mut i = 0u32;
        while (i as usize) < NDBG_MAX_COUNTERS {
            hal.write32(self.base + off::CNT_BASE + (i << 2), 0);
            i += 1;
        }
        let mut h = 0u8;
        while (h as usize) < NDBG_MAX_HARTS {
            if let Some(hb) = self.hart_base(h) {
                hal.write32(hb + off::HART_TRACE_WR, 0);
            }
            h += 1;
        }
    }

    pub fn poll_and_service<H: MmioOps + CacheOps>(
        &self,
        hal: &H,
        hart: u8,
        mcycle: u32,
    ) -> Option<NdbgStatus> {
        self.beat(hal, hart)?;
        let cmd = hal.read32(self.base + off::CMD);
        if cmd == 0 || hal.read32(self.base + off::CMD_HART) != (hart as u32) {
            return None;
        }
        let status = match cmd {
            x if x == NdbgCmd::Ping as u32 => {
                hal.write32(self.base + off::RET, hart as u32);
                hal.write32(self.base + off::RET + 4, mcycle);
                NdbgStatus::Ok
            }
            x if x == NdbgCmd::Clear as u32 => {
                self.clear_counters_and_traces(hal);
                NdbgStatus::Ok
            }
            x if x <= NdbgCmd::Prof as u32 => NdbgStatus::NotSup,
            _ => NdbgStatus::Unknown,
        };
        hal.write32(self.base + off::STATUS, status as u32);
        let done = hal.read32(self.base + off::DONE).wrapping_add(1);
        hal.write32(self.base + off::DONE, done);
        hal.wmb();
        hal.write32(self.base + off::CMD, 0);
        hal.wmb();
        Some(status)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::RefCell;

    struct MockNdbgHal {
        mem: RefCell<[u32; NDBG_WORDS]>,
        fences: RefCell<u32>,
    }

    impl MockNdbgHal {
        fn new() -> Self {
            Self {
                mem: RefCell::new([0xDEAD_BEEF; NDBG_WORDS]),
                fences: RefCell::new(0),
            }
        }
        fn word_at_off(&self, byte_off: u32) -> u32 {
            assert_eq!(byte_off & 3, 0);
            self.mem.borrow()[(byte_off >> 2) as usize]
        }
    }

    impl MmioOps for MockNdbgHal {
        fn read32(&self, addr: u32) -> u32 {
            assert!(addr >= NDBG_BASE_FIXED && addr + 4 <= NDBG_BASE_FIXED + NDBG_WINDOW_SIZE);
            assert_eq!(addr & 3, 0);
            self.mem.borrow()[((addr - NDBG_BASE_FIXED) >> 2) as usize]
        }
        fn write32(&self, addr: u32, val: u32) {
            assert!(addr >= NDBG_BASE_FIXED && addr + 4 <= NDBG_BASE_FIXED + NDBG_WINDOW_SIZE);
            assert_eq!(addr & 3, 0);
            self.mem.borrow_mut()[((addr - NDBG_BASE_FIXED) >> 2) as usize] = val;
        }
    }

    impl CacheOps for MockNdbgHal {
        fn fence_rw(&self) {
            *self.fences.borrow_mut() += 1;
        }
        fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
    }
    #[test]
    fn ndbg_layout_matches_k2_ro_window_and_clankernpu_offsets() {
        assert_eq!(RoWindow::NdbgRo.bounds(), (0x3E90_6800, 0x1000));
        assert!(RoWindow::NdbgRo.check_range(0, 0x1000));
        assert!(!RoWindow::NdbgRo.check_range(0, 0x1004));
        assert_eq!(size_of::<NdbgBlock>(), 4096);
        assert_eq!(off::HART_BASE, 0x080);
        assert_eq!(off::HART_STRIDE, 0x30);
        assert_eq!(off::SYM_BASE, 0x200);
        assert_eq!(off::CNT_BASE, 0x280);
        assert_eq!(off::TRACE_BASE, 0x400);
        assert_eq!(off::BUF_BASE, 0xC00);
    }

    #[test]
    fn ndbg_init_version_packing_and_magic_last() {
        let hal = MockNdbgHal::new();
        let ndbg = NdbgWindow::new();
        ndbg.init(&hal, b"ZEROOS-NPU-RS-v2");
        let hdr = ndbg.read_header(&hal);
        assert_eq!(hdr.magic, 0x4E44_4247);
        assert_eq!(hdr.layout, 1);
        assert_eq!(hdr.size, 0x1000);
        assert_eq!(hdr.harts, 8);
        assert_eq!(hal.word_at_off(0x010), ndbg_tag(b'Z', b'E', b'R', b'O'));
        assert_eq!(hal.word_at_off(0x014), ndbg_tag(b'O', b'S', b'-', b'N'));
        assert!(*hal.fences.borrow() >= 2);
        assert_eq!(hal.word_at_off(0xFFC), 0);
    }
    #[test]
    fn ndbg_all_8_harts_heartbeat_counters_traps_and_cmd_service() {
        let hal = MockNdbgHal::new();
        let ndbg = NdbgWindow::new();
        ndbg.init(&hal, b"v2");
        ndbg.set_trace_mask(&hal, NdbgSubsys::Mbox.mask_bit() | NdbgSubsys::Wifi.mask_bit());

        for h in 0..8u8 {
            assert!(ndbg.set_hart_loop(&hal, h, loop_tag::ETXF));
            assert_eq!(ndbg.beat(&hal, h), Some(1));
            assert_eq!(ndbg.beat(&hal, h), Some(2));
            assert!(ndbg.set_in_isr(&hal, h, true));
            assert!(ndbg.record_mail(&hal, h, h as u32, 0x441A_1234, 1));
            assert!(ndbg.trace(&hal, h, NdbgSubsys::Mbox, 0x100 + h as u32, 0xAA, 0xBB, 999));

            let rec = ndbg.read_hart(&hal, h).unwrap();
            assert_eq!(rec.loop_tag, loop_tag::ETXF);
            assert_eq!(rec.beat, 2);
            assert_eq!(rec.in_isr, 1);
            assert_eq!(rec.mails, 1);
            assert_eq!(rec.last_mail, ((h as u32) << 24) | (0x1234 << 8) | 1);
            assert_eq!(rec.trace_wr, 1);

            let tr = ndbg.read_trace(&hal, h, 0).unwrap();
            assert_eq!(tr.tick, 999);
            assert_eq!(tr.id, ((h as u32) << 28) | (0x100 + h as u32));
            assert_eq!(tr.a, 0xAA);
            assert_eq!(tr.b, 0xBB);
        }

        assert!(!ndbg.set_hart_loop(&hal, 8, loop_tag::IDLE));
        assert_eq!(ndbg.beat(&hal, 8), None);
        assert_eq!(ndbg.read_hart(&hal, 8), None);
        assert_eq!(ndbg.add_counter(&hal, NdbgCounter::WifiTxPkts, 128), 128);
        assert_eq!(ndbg.add_counter(&hal, NdbgCounter::LanRxPkts, 64), 64);
        assert_eq!(ndbg.inc_counter(&hal, NdbgCounter::WifiErrs), 1);
        assert_eq!(ndbg.inc_counter(&hal, NdbgCounter::LanErrs), 1);
        assert_eq!(ndbg.inc_counter(&hal, NdbgCounter::MboxErrs), 1);
        assert!(ndbg.record_trap(&hal, 6, 2, 0x8418_0010, 0, 0x8400_1234, 0x3E90_5000));
        assert_eq!(ndbg.read_counter(&hal, NdbgCounter::TrapErrs), 1);
        assert_eq!(ndbg.read_hart(&hal, 6).unwrap().trap_cnt, 1);
        assert_eq!(ndbg.read_hart(&hal, 6).unwrap().mepc, 0x8418_0010);

        hal.write32(NDBG_BASE_FIXED + off::CMD_HART, 3);
        hal.write32(NDBG_BASE_FIXED + off::CMD, NdbgCmd::Ping as u32);
        assert_eq!(ndbg.poll_and_service(&hal, 3, 0x1234_5678), Some(NdbgStatus::Ok));
        assert_eq!(hal.word_at_off(off::CMD), 0);
        assert_eq!(hal.word_at_off(off::DONE), 1);
        assert_eq!(hal.word_at_off(off::RET), 3);
        assert_eq!(hal.word_at_off(off::RET + 4), 0x1234_5678);

        hal.write32(NDBG_BASE_FIXED + off::CMD_HART, 3);
        hal.write32(NDBG_BASE_FIXED + off::CMD, NdbgCmd::Clear as u32);
        assert_eq!(ndbg.poll_and_service(&hal, 3, 0), Some(NdbgStatus::Ok));
        assert_eq!(ndbg.read_counter(&hal, NdbgCounter::WifiTxPkts), 0);
        assert_eq!(ndbg.read_hart(&hal, 0).unwrap().trace_wr, 0);
    }

    #[test]
    fn ndbg_trace_writes_payload_before_wr_with_wmb_and_locked_counter() {
        extern crate std;
        use std::vec::Vec;

        #[derive(Copy, Clone, Eq, PartialEq, Debug)]
        enum Ev {
            Write(u32, u32),
            Wmb,
            Lock(u32),
            Unlock(u32),
        }

        struct OrderedHal {
            mem: RefCell<[u32; NDBG_WORDS]>,
            log: RefCell<Vec<Ev>>,
            locked: RefCell<bool>,
        }
        impl OrderedHal {
            fn new() -> Self {
                Self {
                    mem: RefCell::new([0; NDBG_WORDS]),
                    log: RefCell::new(Vec::new()),
                    locked: RefCell::new(false),
                }
            }
        }
        impl MmioOps for OrderedHal {
            fn read32(&self, addr: u32) -> u32 {
                self.mem.borrow()[((addr - NDBG_BASE_FIXED) >> 2) as usize]
            }
            fn write32(&self, addr: u32, val: u32) {
                self.mem.borrow_mut()[((addr - NDBG_BASE_FIXED) >> 2) as usize] = val;
                self.log.borrow_mut().push(Ev::Write(addr, val));
            }
        }
        impl CacheOps for OrderedHal {
            fn fence_rw(&self) {}
            fn wmb(&self) {
                self.log.borrow_mut().push(Ev::Wmb);
            }
            fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
        }
        struct OrderedGuard<'a> {
            hal: &'a OrderedHal,
            slot: u8,
        }
        impl<'a> Drop for OrderedGuard<'a> {
            fn drop(&mut self) {
                *self.hal.locked.borrow_mut() = false;
                self.hal.log.borrow_mut().push(Ev::Unlock(self.slot as u32));
            }
        }
        impl<'a> npu_hal_iface::HwMutexGuard for OrderedGuard<'a> {
            fn mutex_id(&self) -> u8 {
                self.slot
            }
        }
        impl HwMutexOps for OrderedHal {
            type Guard<'a> = OrderedGuard<'a>;
            fn try_lock(&self, slot: u8) -> Option<Self::Guard<'_>> {
                let mut l = self.locked.borrow_mut();
                if *l {
                    None
                } else {
                    *l = true;
                    self.log.borrow_mut().push(Ev::Lock(slot as u32));
                    Some(OrderedGuard { hal: self, slot })
                }
            }
        }

        let hal = OrderedHal::new();
        let ndbg = NdbgWindow::new();
        ndbg.init(&hal, b"v2");
        ndbg.set_trace_mask(&hal, NdbgSubsys::Mbox.mask_bit());
        hal.log.borrow_mut().clear();

        assert!(ndbg.trace(&hal, 2, NdbgSubsys::Mbox, 0x42, 0x11, 0x22, 1234));
        let entry_addr = NDBG_BASE_FIXED + off::TRACE_BASE + (2 * NDBG_TRACE_DEPTH as u32) * off::TRACE_STRIDE;
        let wr_addr = NDBG_BASE_FIXED + off::HART_BASE + 2 * off::HART_STRIDE + off::HART_TRACE_WR;
        let log = hal.log.borrow();
        let wmb_pos = log.iter().position(|&e| e == Ev::Wmb).expect("trace must issue wmb()");
        let wr_pos = log.iter().position(|&e| e == Ev::Write(wr_addr, 1)).expect("trace must publish wr");
        let payload_last = log
            .iter()
            .rposition(|&e| matches!(e, Ev::Write(a, _) if a >= entry_addr && a <= entry_addr + 12))
            .expect("trace must write payload");
        assert!(payload_last < wmb_pos && wmb_pos < wr_pos);
        drop(log);

        // Verify locked counter acquires/releases mutex and returns None on contention timeout.
        hal.log.borrow_mut().clear();
        assert_eq!(ndbg.add_counter_locked(&hal, 3, 8, NdbgCounter::MboxErrs, 5), Some(5));
        assert_eq!(ndbg.inc_counter_locked(&hal, 3, 8, NdbgCounter::MboxErrs), Some(6));
        *hal.locked.borrow_mut() = true;
        assert_eq!(ndbg.inc_counter_locked(&hal, 3, 4, NdbgCounter::MboxErrs), None);
    }

    #[test]
    fn ndbg_w2_t03_ctrl_hart_cycle_counters_and_boot_clk_slot_disjoint() {
        let hal = MockNdbgHal::new();
        let ndbg = NdbgWindow::new();
        ndbg.init(&hal, b"W2-T03");

        // Seed existing H1..H5 slots to ensure new slots 79..85 never alias or clobber them.
        ndbg.set_counter(&hal, NdbgCounter::H1BusyCycles, 0x1111_0001);
        ndbg.set_counter(&hal, NdbgCounter::H5TotalCycles, 0x5555_0002);
        ndbg.set_counter(&hal, NdbgCounter::H1PpeFallbackTxq, 0x7878_0003);

        // Write and accumulate all 7 newly allocated slots (79..85).
        assert_eq!(ndbg.add_counter(&hal, NdbgCounter::H0BusyCycles, 1_200), 1_200);
        assert_eq!(ndbg.add_counter(&hal, NdbgCounter::H0TotalCycles, 10_000), 10_000);
        assert_eq!(ndbg.add_counter(&hal, NdbgCounter::H6BusyCycles, 2_400), 2_400);
        assert_eq!(ndbg.add_counter(&hal, NdbgCounter::H6TotalCycles, 20_000), 20_000);
        assert_eq!(ndbg.add_counter(&hal, NdbgCounter::H7BusyCycles, 3_600), 3_600);
        assert_eq!(ndbg.add_counter(&hal, NdbgCounter::H7TotalCycles, 30_000), 30_000);
        ndbg.set_counter(&hal, NdbgCounter::BootCpuClkMhz, 800);

        // Verify exact readback and SRAM byte offsets (CNT_BASE = 0x280 + slot * 4).
        assert_eq!(ndbg.read_counter(&hal, NdbgCounter::H0BusyCycles), 1_200);
        assert_eq!(ndbg.read_counter(&hal, NdbgCounter::H0TotalCycles), 10_000);
        assert_eq!(ndbg.read_counter(&hal, NdbgCounter::H6BusyCycles), 2_400);
        assert_eq!(ndbg.read_counter(&hal, NdbgCounter::H6TotalCycles), 20_000);
        assert_eq!(ndbg.read_counter(&hal, NdbgCounter::H7BusyCycles), 3_600);
        assert_eq!(ndbg.read_counter(&hal, NdbgCounter::H7TotalCycles), 30_000);
        assert_eq!(ndbg.read_counter(&hal, NdbgCounter::BootCpuClkMhz), 800);
        assert_eq!(hal.word_at_off(off::CNT_BASE + 79 * 4), 1_200);
        assert_eq!(hal.word_at_off(off::CNT_BASE + 85 * 4), 800);

        // Verify H1..H5 slots are completely untouched.
        assert_eq!(ndbg.read_counter(&hal, NdbgCounter::H1BusyCycles), 0x1111_0001);
        assert_eq!(ndbg.read_counter(&hal, NdbgCounter::H5TotalCycles), 0x5555_0002);
        assert_eq!(ndbg.read_counter(&hal, NdbgCounter::H1PpeFallbackTxq), 0x7878_0003);

        // Verify Clear command zeroes all 96 counter slots including 79..85.
        ndbg.clear_counters_and_traces(&hal);
        for c in [
            NdbgCounter::H0BusyCycles,
            NdbgCounter::H0TotalCycles,
            NdbgCounter::H6BusyCycles,
            NdbgCounter::H6TotalCycles,
            NdbgCounter::H7BusyCycles,
            NdbgCounter::H7TotalCycles,
            NdbgCounter::BootCpuClkMhz,
        ] {
            assert_eq!(ndbg.read_counter(&hal, c), 0);
        }
    }
}
