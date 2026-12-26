//! Hart 7 TR-471 / RFC2544 Test Engine.
//!
//! Reference: `ClankerNPU/npu_tr471.c` and `npu_main.c` (`core7_main()` polling `npu_tr471_poll()`).
//! - Strictly owned by Hart 7.
//! - Control page window: `0x841A4000..0x841A5000` (4 KiB, uncached alias `0x441A4000`).
//! - Never uses Bridge channel 7 (reserved for Hart 7 tunnel offload); valid channels are `0..6`.

use npu_hal_iface::{regs, CacheOps, CycleCounter, HartInfo, MmioOps};

pub const TR471_MAGIC: u32 = 0x5452_3731; // "TR71"
pub const TR471_VERSION: u32 = 1;
pub const TR471_PAGE_SIZE: u32 = regs::TR471_SIZE; // 0x1000

pub const TR471_MODE_RFC2544: u32 = 1;
pub const TR471_MODE_B2B: u32 = 2;

pub const TR471_MIN_FRAME: u32 = 64;
pub const TR471_MAX_FRAME: u32 = 1518;
pub const TR471_MAX_COUNT: u32 = 0x7FFF_FFFF;
pub const TR471_MAX_BURST: u32 = 32;
pub const TR471_MAX_CHANNEL: u32 = 7; // 0..6 valid; 7 is tunnel
pub const TR471_MAX_TMPL_LEN: u32 = 2048;
pub const TR471_MAX_TIMEOUT_MS: u32 = 2000;
pub const TR471_DEF_TIMEOUT_MS: u32 = 100;
pub const TR471_WINDOW: usize = 256;
pub const TR471_WINDOW_MASK: usize = TR471_WINDOW - 1;

pub const TR471_ETHERTYPE: u16 = 0x88B5;
pub const TR471_HDR_MAGIC: u16 = 0x5452; // "TR"

pub const TR471_SEG_FIRST: u32 = 0x8000_0000;
pub const TR471_SEG_LAST: u32 = 0x4000_0000;

/// Encodes a Bridge egress 16-bit big-endian patch word matching `ClankerNPU/npu_tr471.c:276`.
#[inline]
pub const fn tr471_patch_word(off: u32, val: u16) -> u32 {
    0xC000_0000 | ((off & 0x3FFF) << 16) | (val.swap_bytes() as u32)
}

/// Default TR-471 template DMA address inside `DP_Arena` slot `S2` (`0x840C_0000..0x840D_FFFF`).
pub const TR471_DEFAULT_TMPL_ADDR: u32 = 0x840C_0000;
/// `PROFILE-LAB-BENCH` transient `DP_Arena` slots (`S2 + S3 = 256 KiB`, offset `0x80000..0xBFFFF`).
/// Strictly excludes experimental `S4` (`0x8410_0000`) and permanent `0 B` guardband `S5` (`0x8412_0000`).
pub const TR471_BENCH_ARENA_S2_BASE: u32 = 0x840C_0000;
pub const TR471_BENCH_ARENA_S2_SIZE: u32 = 128 * 1024;
pub const TR471_BENCH_ARENA_S3_BASE: u32 = 0x840E_0000;
pub const TR471_BENCH_ARENA_S3_SIZE: u32 = 128 * 1024;
pub const TR471_BENCH_ARENA_TOTAL_SIZE: u32 = 256 * 1024;

/// Dual experimental sub-feature default-OFF gates (`CANON-022`):
/// - `IDEA-QOS-22` (`xr_exp.qos_tr471_aux=0`): auxiliary QoS queue injection disabled by default.
/// - `IDEA-NPU-21` (`xr_exp.npu_tr471_gdma=0`): GDMA offload disabled by default (never touches `ch0..3`).
pub const TR471_EXP_QOS_AUX_DEFAULT: bool = false;
pub const TR471_EXP_GDMA_DEFAULT: bool = false;

/// `DP_Arena` forbidden tail covering experimental `S4` (`0x0410_0000..0x0411_FFFF`)
/// and permanent `0 B` guardband `S5` (`0x0412_0000..0x0413_FFFF`).
pub const TR471_DP_ARENA_FORBIDDEN_OFF_START: u32 = 0x0410_0000;
pub const TR471_DP_ARENA_FORBIDDEN_OFF_END: u32 = 0x0414_0000;

const _: () = {
    assert!(TR471_BENCH_ARENA_S2_BASE == 0x840C_0000);
    assert!(TR471_BENCH_ARENA_S2_BASE + TR471_BENCH_ARENA_S2_SIZE == TR471_BENCH_ARENA_S3_BASE);
    assert!(TR471_BENCH_ARENA_S2_SIZE + TR471_BENCH_ARENA_S3_SIZE == TR471_BENCH_ARENA_TOTAL_SIZE);
    assert!(
        ((TR471_BENCH_ARENA_S3_BASE + TR471_BENCH_ARENA_S3_SIZE) & 0x1FFF_FFFF)
            == TR471_DP_ARENA_FORBIDDEN_OFF_START
    );
    assert!(!TR471_EXP_QOS_AUX_DEFAULT);
    assert!(!TR471_EXP_GDMA_DEFAULT);
};

/// NPU private DRAM low slice (firmware + 8x16 KiB stacks): offset `[0x0400_0000, 0x0404_0000)`.
pub const TR471_NPU_PRIV_DRAM_LO_START: u32 = 0x0400_0000;
pub const TR471_NPU_PRIV_DRAM_LO_END: u32 = 0x0404_0000;
/// NPU private DRAM high slice (`FT_CMD_WIN` `0x0414_0000..0x0418_0000` + AOT/control/BSS `0x0418_0000..0x0420_0000`).
pub const TR471_NPU_PRIV_DRAM_HI_START: u32 = crate::fasttab::FT_CMD_WIN_BASE & 0x3FFF_FFFF;
pub const TR471_NPU_PRIV_DRAM_HI_END: u32 = 0x0420_0000;

/// Validates TR-471 template DMA address and length:
/// - 4-byte aligned, non-zero, within hardware 29-bit DMA DRAM cached (`0x8000_0000..0xA000_0000`)
///   or uncached (`0x4000_0000..0x6000_0000`) aperture matching `build_tx_frame()` (`& 0x1FFF_FFFF`).
/// - Rejects overlap with NPU private DRAM slices and `DP_Arena` `S4/S5`:
///   - Firmware + 8x16 KiB stacks (`off 0x0400_0000..0x0404_0000`)
///   - `DP_Arena` experimental `S4` + permanent guardband `S5` (`off 0x0410_0000..0x0414_0000`)
///   - `FT_CMD_WIN` + AOT slots + control pages + `.dram_bss` (`off 0x0414_0000..0x0420_0000`).
#[inline]
pub const fn tr471_tmpl_addr_ok(addr: u32, len: u32) -> bool {
    if addr == 0 || (addr & 3) != 0 || len == 0 {
        return false;
    }
    let Some(end) = addr.checked_add(len) else {
        return false;
    };
    let in_uncached = addr >= 0x4000_0000 && end <= 0x6000_0000;
    let in_cached = addr >= 0x8000_0000 && end <= 0xA000_0000;
    if !in_uncached && !in_cached {
        return false;
    }
    // Match `build_tx_frame()` hardware Bridge egress DMA mask (`0x1FFF_FFFF`).
    let off = addr & 0x1FFF_FFFF;
    let off_end = off + len;
    // Reject NPU private firmware/stacks [0x0400_0000, 0x0404_0000)
    if off < TR471_NPU_PRIV_DRAM_LO_END && off_end > TR471_NPU_PRIV_DRAM_LO_START {
        return false;
    }
    // Reject DP_Arena S4 (SW_EXPERIMENTAL) + S5 (0 B guardband) [0x0410_0000, 0x0414_0000)
    if off < TR471_DP_ARENA_FORBIDDEN_OFF_END && off_end > TR471_DP_ARENA_FORBIDDEN_OFF_START {
        return false;
    }
    // Reject NPU private FT_CMD_WIN/AOT/control/BSS [0x0414_0000, 0x0420_0000)
    if off < TR471_NPU_PRIV_DRAM_HI_END && off_end > TR471_NPU_PRIV_DRAM_HI_START {
        return false;
    }
    true
}

/// 7-word Bridge egress descriptor produced by `Tr471Engine::build_tx_frame`.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct Tr471TxFrame {
    pub channel: u32,
    pub words: [u32; 7],
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
#[repr(u32)]
pub enum Tr471State {
    Idle = 0,
    Starting = 1,
    Running = 2,
    Stopping = 3,
    Done = 4,
    Error = 5,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
#[repr(u32)]
pub enum Tr471Cmd {
    None = 0,
    Start = 1,
    Stop = 2,
    Clear = 3,
    Abort = 4,
}

impl Tr471Cmd {
    pub const fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::None),
            1 => Some(Self::Start),
            2 => Some(Self::Stop),
            3 => Some(Self::Clear),
            4 => Some(Self::Abort),
            _ => None,
        }
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
#[repr(u32)]
pub enum Tr471Err {
    None = 0,
    BadState = 1,
    BadCmd = 2,
    ClearBusy = 3,
    BadMode = 0x10,
    BadLen = 0x11,
    BadCount = 0x12,
    BadBurst = 0x13,
    BadChannel = 0x14,
    BadId = 0x15,
    BadTemplate = 0x16,
    BadSeqOff = 0x17,
    BadPatch = 0x18,
    BadRate = 0x19,
    BadTimeout = 0x1A,
    ChBusy = 0x1B,
    BadClock = 0x1C,
    NonTest = 0x40,
    UserAbort = 0x41,
    ClockChanged = 0x42,
    DrainTimeout = 0x43,
    ExperimentalDisabled = 0x44,
    ZeroVerifyFailed = 0x45,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct Tr471Config {
    pub mode: u32,
    pub frame_len: u32,
    pub count: u32,
    pub rate_pps: u32,
    pub rate_bps: u32,
    pub burst: u32,
    pub test_id: u32,
    pub channel: u32,
    pub tmpl_addr: u32,
    pub tmpl_len: u32,
    pub seq_off: u32,
    pub patch_cnt: u32,
    pub patch_off0: u32,
    pub patch_val0: u32,
    pub patch_off1: u32,
    pub patch_val1: u32,
    pub timeout_ms: u32,
}

impl Tr471Config {
    pub const DEFAULT_RFC2544: Self = Self {
        mode: TR471_MODE_RFC2544,
        frame_len: 128,
        count: 64,
        rate_pps: 10_000,
        rate_bps: 0,
        burst: 4,
        test_id: 1,
        channel: 0,
        tmpl_addr: TR471_DEFAULT_TMPL_ADDR,
        tmpl_len: 256,
        seq_off: 20,
        patch_cnt: 0,
        patch_off0: 0,
        patch_val0: 0,
        patch_off1: 0,
        patch_val1: 0,
        timeout_ms: TR471_DEF_TIMEOUT_MS,
    };
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct Tr471Results {
    pub tx_submitted: u64,
    pub tx_backpressure: u64,
    pub window_stall: u64,
    pub rx_matched: u64,
    pub rx_gap: u64,
    pub rx_dup: u64,
    pub rx_late: u64,
    pub rx_ooo: u64,
    pub rx_errors: u64,
    pub tx_bytes: u64,
    pub rx_bytes: u64,
    pub min_rtt_us: u32,
    pub avg_rtt_us: u32,
    pub max_rtt_us: u32,
    pub jitter_max_us: u32,
    pub frame_loss_ppm: u32,
    pub hist_rtt: [u64; 16],
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
struct OutEntry {
    seq: u32,
    ts_cycle: u32,
}

impl OutEntry {
    const EMPTY: Self = Self {
        seq: 0,
        ts_cycle: 0,
    };
}

/// Hart 7 TR-471 / RFC2544 test engine state machine.
pub struct Tr471Engine {
    pub state: Tr471State,
    pub error: Tr471Err,
    pub cmd_error: Tr471Err,
    pub cmd_gen: u32,
    pub ack_gen: u32,
    pub result_epoch: u32,
    pub cfg: Tr471Config,
    pub results: Tr471Results,
    outstanding: [OutEntry; TR471_WINDOW],
    rt_seq_next: u32,
    rt_outstanding: u32,
    rt_rx_hi: u32,
    rt_gap_cursor: u32,
    rt_next_batch: u32,
    rt_burst_cycles: u32,
    rt_stop_deadline: u32,
    rt_timeout_cycles: u32,
    rt_clock_mhz: u32,
    rt_has_rtt: bool,
    rt_last_rtt_us: u32,
    rt_sum_us: u64,
    /// `IDEA-QOS-22` (`xr_exp.qos_tr471_aux=0`): auxiliary QoS injection gate (default OFF).
    exp_qos_aux_enabled: bool,
    /// `IDEA-NPU-21` (`xr_exp.npu_tr471_gdma=0`): GDMA offload gate (default OFF).
    exp_gdma_enabled: bool,
}

impl Tr471Engine {
    pub const fn new() -> Self {
        Self {
            state: Tr471State::Idle,
            error: Tr471Err::None,
            cmd_error: Tr471Err::None,
            cmd_gen: 0,
            ack_gen: 0,
            result_epoch: 0,
            cfg: Tr471Config::DEFAULT_RFC2544,
            results: Tr471Results {
                tx_submitted: 0,
                tx_backpressure: 0,
                window_stall: 0,
                rx_matched: 0,
                rx_gap: 0,
                rx_dup: 0,
                rx_late: 0,
                rx_ooo: 0,
                rx_errors: 0,
                tx_bytes: 0,
                rx_bytes: 0,
                min_rtt_us: 0,
                avg_rtt_us: 0,
                max_rtt_us: 0,
                jitter_max_us: 0,
                frame_loss_ppm: 0,
                hist_rtt: [0; 16],
            },
            outstanding: [OutEntry::EMPTY; TR471_WINDOW],
            rt_seq_next: 1,
            rt_outstanding: 0,
            rt_rx_hi: 0,
            rt_gap_cursor: 1,
            rt_next_batch: 0,
            rt_burst_cycles: 1,
            rt_stop_deadline: 0,
            rt_timeout_cycles: 1,
            rt_clock_mhz: 800,
            rt_has_rtt: false,
            rt_last_rtt_us: 0,
            rt_sum_us: 0,
            exp_qos_aux_enabled: TR471_EXP_QOS_AUX_DEFAULT,
            exp_gdma_enabled: TR471_EXP_GDMA_DEFAULT,
        }
    }

    /// Returns whether `IDEA-QOS-22` auxiliary QoS injection is opted-in (cold-boot default `false`).
    #[inline]
    pub const fn exp_qos_aux_enabled(&self) -> bool {
        self.exp_qos_aux_enabled
    }

    /// Returns whether `IDEA-NPU-21` GDMA offload is opted-in (cold-boot default `false`).
    #[inline]
    pub const fn exp_gdma_enabled(&self) -> bool {
        self.exp_gdma_enabled
    }

    /// Explicitly toggle `IDEA-QOS-22` auxiliary QoS injection opt-in gate.
    #[inline]
    pub fn set_exp_qos_aux_enabled(&mut self, enabled: bool) {
        self.exp_qos_aux_enabled = enabled;
    }

    /// Explicitly toggle `IDEA-NPU-21` GDMA offload opt-in gate.
    #[inline]
    pub fn set_exp_gdma_enabled(&mut self, enabled: bool) {
        self.exp_gdma_enabled = enabled;
    }

    /// Fail-closed gate for `IDEA-QOS-22` auxiliary QoS queue injection.
    /// Rejects with `ExperimentalDisabled` unless explicitly opted-in, preserving `MAINLINE` queues.
    #[inline]
    pub const fn request_qos_aux_inject(&self) -> Result<(), Tr471Err> {
        if self.exp_qos_aux_enabled {
            Ok(())
        } else {
            Err(Tr471Err::ExperimentalDisabled)
        }
    }

    /// Fail-closed gate for `IDEA-NPU-21` GDMA transfer offload.
    /// Rejects with `ExperimentalDisabled` unless explicitly opted-in, never touching `GDMA ch0..3`.
    #[inline]
    pub const fn request_gdma_offload(&self) -> Result<(), Tr471Err> {
        if self.exp_gdma_enabled {
            Ok(())
        } else {
            Err(Tr471Err::ExperimentalDisabled)
        }
    }

    /// `PROFILE-LAB-BENCH` 4-step exit & zeroing primitive (`CANON-022`, Hart 7 only):
    /// 1. Verify `hal.hart_id() == 7`, `state ∈ {Idle, Done, Error}`, and `rt_outstanding == 0`;
    /// 2. Reset engine state/results/experimental gates to `Idle` (seqlock `pub_begin`/`pub_end`),
    ///    clean+invalidate cached alias, and zero `S2` (`128 KiB`) [+ `S3` (`128 KiB`) if `zero_s3`]
    ///    via uncached DRAM alias (`phys - 0x4000_0000`), strictly excluding `S4`/`S5`;
    /// 3. Execute `hal.dcache_inv_range(phys, len)` and `hal.fence_rw()`;
    /// 4. Read back every word to verify all zeros; on any non-zero word, publish
    ///    `Tr471Err::ZeroVerifyFailed` / `Tr471State::Error` and return `Err`.
    pub fn exit_and_zero_bench<H: MmioOps + CacheOps + HartInfo>(
        &mut self,
        hal: &H,
        zero_s3: bool,
    ) -> Result<(), Tr471Err> {
        if hal.hart_id() != 7 {
            return Err(Tr471Err::BadState);
        }
        let can_exit = matches!(
            self.state,
            Tr471State::Idle | Tr471State::Done | Tr471State::Error
        ) && self.rt_outstanding == 0;
        if !can_exit {
            return Err(Tr471Err::ClearBusy);
        }

        // Step 2a: Reset local results and experimental gates (do NOT publish Idle until
        // hardware zeroing and full-word readback verification both succeed — zero TOCTOU).
        self.reset_results();
        self.exp_qos_aux_enabled = TR471_EXP_QOS_AUX_DEFAULT;
        self.exp_gdma_enabled = TR471_EXP_GDMA_DEFAULT;

        // Step 2b: Zero S2 (128 KiB) [and S3 (128 KiB) when zero_s3=true] via uncached alias.
        let phys = TR471_BENCH_ARENA_S2_BASE;
        let len = if zero_s3 {
            TR471_BENCH_ARENA_TOTAL_SIZE
        } else {
            TR471_BENCH_ARENA_S2_SIZE
        };
        let uncached = phys - regs::NPU_ADDR_MASK;

        hal.dcache_wb_inv_range(phys, len);
        hal.fence_rw();
        let mut off = 0u32;
        while off < len {
            hal.write32(uncached + off, 0);
            off += 4;
        }

        // Step 3: Invalidate D-cache over the zeroed physical range and fence.
        hal.dcache_inv_range(phys, len);
        hal.fence_rw();

        // Step 4: Full-word readback verification (fail-closed on any sticky non-zero word).
        off = 0;
        while off < len {
            if hal.read32(uncached + off) != 0 {
                self.pub_begin(hal);
                self.error = Tr471Err::ZeroVerifyFailed;
                self.state = Tr471State::Error;
                self.pub_end(hal);
                return Err(Tr471Err::ZeroVerifyFailed);
            }
            off += 4;
        }

        // Publish clean Idle state only after all 4 zeroing & verification steps have succeeded.
        self.pub_begin(hal);
        self.error = Tr471Err::None;
        self.state = Tr471State::Idle;
        self.pub_end(hal);

        Ok(())
    }

    /// Initialize TR-471 control page header at `TR471_BASE` (Hart 7 only).
    pub fn init_page<H: MmioOps + CacheOps + HartInfo>(&mut self, hal: &H) -> bool {
        if hal.hart_id() != 7 {
            return false;
        }
        let base = regs::TR471_BASE - regs::NPU_ADDR_MASK; // uncached alias 0x441A4000
        let mut off = 0u32;
        while off < TR471_PAGE_SIZE {
            hal.write32(base + off, 0);
            off += 4;
        }
        hal.write32(base + 0x004, TR471_VERSION);
        hal.write32(base + 0x008, TR471_PAGE_SIZE);
        hal.write32(base + 0x00C, Tr471State::Idle as u32);
        hal.fence_rw();
        hal.write32(base + 0x000, TR471_MAGIC);
        hal.fence_rw();
        true
    }

    /// Validate configuration parameters strictly matching `tr471_prepare_cfg`.
    pub fn validate_cfg(&self, cfg: &Tr471Config, clock_mhz: u32) -> Result<(u32, u32), Tr471Err> {
        if cfg.mode != TR471_MODE_RFC2544 && cfg.mode != TR471_MODE_B2B {
            return Err(Tr471Err::BadMode);
        }
        if cfg.frame_len < TR471_MIN_FRAME || cfg.frame_len > TR471_MAX_FRAME {
            return Err(Tr471Err::BadLen);
        }
        if cfg.count == 0 || cfg.count > TR471_MAX_COUNT {
            return Err(Tr471Err::BadCount);
        }
        if cfg.burst == 0 || cfg.burst > TR471_MAX_BURST {
            return Err(Tr471Err::BadBurst);
        }
        if cfg.channel >= TR471_MAX_CHANNEL {
            return Err(Tr471Err::BadChannel);
        }
        if cfg.test_id == 0 {
            return Err(Tr471Err::BadId);
        }
        if cfg.tmpl_len < cfg.frame_len
            || cfg.tmpl_len > TR471_MAX_TMPL_LEN
            || !tr471_tmpl_addr_ok(cfg.tmpl_addr, cfg.tmpl_len)
        {
            return Err(Tr471Err::BadTemplate);
        }
        if cfg.seq_off < 14 || cfg.seq_off > cfg.frame_len - 4 {
            return Err(Tr471Err::BadSeqOff);
        }
        if cfg.patch_cnt > 2 {
            return Err(Tr471Err::BadPatch);
        }
        if cfg.patch_cnt >= 1 {
            if cfg.patch_off0 > cfg.frame_len - 2
                || overlap(cfg.patch_off0, 2, cfg.seq_off, 4)
            {
                return Err(Tr471Err::BadPatch);
            }
        }
        if cfg.patch_cnt >= 2 {
            if cfg.patch_off1 > cfg.frame_len - 2
                || overlap(cfg.patch_off1, 2, cfg.seq_off, 4)
                || overlap(cfg.patch_off1, 2, cfg.patch_off0, 2)
            {
                return Err(Tr471Err::BadPatch);
            }
        }
        if clock_mhz == 0 || clock_mhz > 1000 {
            return Err(Tr471Err::BadClock);
        }
        let timeout_ms = if cfg.timeout_ms == 0 {
            TR471_DEF_TIMEOUT_MS
        } else {
            cfg.timeout_ms
        };
        if timeout_ms > TR471_MAX_TIMEOUT_MS {
            return Err(Tr471Err::BadTimeout);
        }
        let timeout_cycles = clock_mhz
            .saturating_mul(1000)
            .saturating_mul(timeout_ms);
        if timeout_cycles == 0 || timeout_cycles > 0x7FFF_FFFF {
            return Err(Tr471Err::BadTimeout);
        }

        let burst_cycles = if cfg.mode == TR471_MODE_RFC2544 {
            let pps = if cfg.rate_pps != 0 {
                cfg.rate_pps
            } else if cfg.rate_bps != 0 {
                let denom = cfg.frame_len.saturating_mul(8);
                if denom == 0 {
                    return Err(Tr471Err::BadRate);
                }
                let calc = cfg.rate_bps / denom;
                if calc == 0 { 1 } else { calc }
            } else {
                return Err(Tr471Err::BadRate);
            };
            let clock_hz = (clock_mhz as u64) * 1_000_000;
            let bcyc = ((cfg.burst as u64) * clock_hz) / (pps as u64);
            if bcyc > 0x7FFF_FFFF {
                return Err(Tr471Err::BadRate);
            }
            if bcyc == 0 { 1 } else { bcyc as u32 }
        } else {
            1
        };

        Ok((burst_cycles, timeout_cycles))
    }

    /// Process a host command (Start / Stop / Clear / Abort) with generation handshake.
    pub fn handle_command<H: MmioOps + CacheOps + CycleCounter + HartInfo>(
        &mut self,
        hal: &H,
        gen: u32,
        cmd: Tr471Cmd,
        cfg: Option<Tr471Config>,
    ) -> Tr471Err {
        if hal.hart_id() != 7 {
            return Tr471Err::BadState;
        }
        self.cmd_gen = gen;
        let err = match cmd {
            Tr471Cmd::Start => self.do_start(hal, cfg.unwrap_or(self.cfg)),
            Tr471Cmd::Stop => self.do_stop(hal),
            Tr471Cmd::Abort => self.do_abort(hal),
            Tr471Cmd::Clear => self.do_clear(hal),
            Tr471Cmd::None => Tr471Err::BadCmd,
        };
        self.pub_begin(hal);
        self.cmd_error = err;
        self.pub_end(hal);
        self.ack_gen = gen;
        hal.fence_rw();
        let base = regs::TR471_BASE - regs::NPU_ADDR_MASK;
        hal.write32(base + 0x018, self.ack_gen);
        err
    }

    /// Reads host-written `Tr471Config` from the shared TR-471 page (`0x040..=0x080`).
    fn read_cfg_from_page<H: MmioOps>(hal: &H, base: u32) -> Tr471Config {
        Tr471Config {
            mode: hal.read32(base + 0x040),
            frame_len: hal.read32(base + 0x044),
            count: hal.read32(base + 0x048),
            rate_pps: hal.read32(base + 0x04C),
            rate_bps: hal.read32(base + 0x050),
            burst: hal.read32(base + 0x054),
            test_id: hal.read32(base + 0x058),
            channel: hal.read32(base + 0x05C),
            tmpl_addr: hal.read32(base + 0x060),
            tmpl_len: hal.read32(base + 0x064),
            seq_off: hal.read32(base + 0x068),
            patch_cnt: hal.read32(base + 0x06C),
            patch_off0: hal.read32(base + 0x070),
            patch_val0: hal.read32(base + 0x074),
            patch_off1: hal.read32(base + 0x078),
            patch_val1: hal.read32(base + 0x07C),
            timeout_ms: hal.read32(base + 0x080),
        }
    }

    /// Polls the shared TR-471 control page for a new host command (`cmd_gen != ack_gen`),
    /// matching `ClankerNPU/npu_tr471.c:1011-1028`.
    pub fn poll_host_command<H: MmioOps + CacheOps + CycleCounter + HartInfo>(
        &mut self,
        hal: &H,
    ) -> bool {
        if hal.hart_id() != 7 {
            return false;
        }
        let base = regs::TR471_BASE - regs::NPU_ADDR_MASK;
        if hal.read32(base + 0x000) != TR471_MAGIC {
            return false;
        }
        let gen = hal.read32(base + 0x014);
        if gen == self.ack_gen {
            return false;
        }
        hal.rmb();
        let raw_cmd = hal.read32(base + 0x020);
        let cmd = Tr471Cmd::from_u32(raw_cmd).unwrap_or(Tr471Cmd::None);
        let cfg = if cmd == Tr471Cmd::Start {
            Some(Self::read_cfg_from_page(hal, base))
        } else {
            None
        };
        let _ = self.handle_command(hal, gen, cmd, cfg);
        true
    }

    /// Builds the 7-word Bridge egress descriptor for one TR-471 test frame,
    /// matching `ClankerNPU/npu_tr471.c:695-712` (`tr471_tx_one`).
    #[inline]
    pub const fn build_tx_frame(&self, seq: u32) -> Tr471TxFrame {
        let ch = self.cfg.channel & 7;
        let w0 = self.cfg.tmpl_addr & 0x1FFF_FFFF;
        let w1 = (self.cfg.frame_len & 0xFFFF) << 16;
        let w2 = TR471_SEG_FIRST | TR471_SEG_LAST | ch;
        let w3 = tr471_patch_word(self.cfg.seq_off, (seq >> 16) as u16);
        let w4 = tr471_patch_word(self.cfg.seq_off + 2, (seq & 0xFFFF) as u16);
        let w5 = if self.cfg.patch_cnt >= 1 {
            tr471_patch_word(self.cfg.patch_off0, self.cfg.patch_val0 as u16)
        } else {
            0
        };
        let w6 = if self.cfg.patch_cnt >= 2 {
            tr471_patch_word(self.cfg.patch_off1, self.cfg.patch_val1 as u16)
        } else {
            0
        };
        Tr471TxFrame {
            channel: ch,
            words: [w0, w1, w2, w3, w4, w5, w6],
        }
    }

    /// Hart 7 periodic poll with explicit egress submission callback (`tr471_tx_one`).
    /// First services any pending host command (`cmd_gen != ack_gen`), then paces TX bursts.
    /// If `egress` returns `false` (backpressure), increments `tx_backpressure` and stops the burst.
    pub fn poll_with_egress<H, F>(&mut self, hal: &H, mut egress: F) -> u32
    where
        H: MmioOps + CacheOps + CycleCounter + HartInfo,
        F: FnMut(Tr471TxFrame) -> bool,
    {
        if hal.hart_id() != 7 {
            return 0;
        }
        let _ = self.poll_host_command(hal);
        let now = hal.mcycle();
        match self.state {
            Tr471State::Running => {
                if self.results.tx_submitted >= self.cfg.count as u64 {
                    if self.rt_outstanding == 0 {
                        self.pub_begin(hal);
                        self.update_ppm();
                        self.state = Tr471State::Done;
                        self.pub_end(hal);
                    } else if self.rt_stop_deadline == 0 {
                        self.rt_stop_deadline = now.wrapping_add(self.rt_timeout_cycles);
                        if self.rt_stop_deadline == 0 {
                            self.rt_stop_deadline = 1;
                        }
                    } else if (now.wrapping_sub(self.rt_stop_deadline) as i32) >= 0 {
                        self.pub_begin(hal);
                        self.finalize_lost();
                        self.state = Tr471State::Done;
                        self.pub_end(hal);
                    }
                    return 0;
                }

                if (now.wrapping_sub(self.rt_next_batch) as i32) < 0 {
                    return 0;
                }

                let mut sent = 0u32;
                let mut bp_hit = false;
                let mut i = 0u32;
                while i < self.cfg.burst && self.results.tx_submitted < self.cfg.count as u64 {
                    if self.rt_outstanding >= TR471_WINDOW as u32 {
                        self.results.window_stall = self.results.window_stall.wrapping_add(1);
                        break;
                    }
                    let seq = self.rt_seq_next;
                    let idx = (seq as usize) & TR471_WINDOW_MASK;
                    if self.outstanding[idx].seq != 0 {
                        self.results.window_stall = self.results.window_stall.wrapping_add(1);
                        break;
                    }
                    let frame = self.build_tx_frame(seq);
                    if !egress(frame) {
                        self.results.tx_backpressure = self.results.tx_backpressure.wrapping_add(1);
                        bp_hit = true;
                        break;
                    }
                    self.outstanding[idx] = OutEntry { seq, ts_cycle: now };
                    self.rt_seq_next = self.rt_seq_next.wrapping_add(1);
                    self.rt_outstanding = self.rt_outstanding.wrapping_add(1);
                    self.results.tx_submitted = self.results.tx_submitted.wrapping_add(1);
                    self.results.tx_bytes = self
                        .results
                        .tx_bytes
                        .wrapping_add(self.cfg.frame_len as u64);
                    sent = sent.wrapping_add(1);
                    i += 1;
                }
                self.rt_next_batch = now.wrapping_add(self.rt_burst_cycles);
                if sent > 0 || bp_hit {
                    self.pub_begin(hal);
                    self.pub_end(hal);
                }
                sent
            }
            Tr471State::Stopping => {
                if self.rt_outstanding == 0
                    || (now.wrapping_sub(self.rt_stop_deadline) as i32) >= 0
                {
                    self.pub_begin(hal);
                    if self.rt_outstanding > 0 {
                        self.finalize_lost();
                    }
                    self.state = if self.error != Tr471Err::None {
                        Tr471State::Error
                    } else {
                        Tr471State::Done
                    };
                    self.pub_end(hal);
                }
                0
            }
            _ => 0,
        }
    }

    /// Hart 7 periodic poll submitting frames directly to the AN7581 Bridge egress MMIO
    /// (`BRIDGE_CH_CREDIT_BASE` / `BRIDGE_CH_EGRESS_BASE`).
    pub fn poll_bridge_egress<H: MmioOps + CacheOps + CycleCounter + HartInfo>(
        &mut self,
        hal: &H,
    ) -> u32 {
        self.poll_with_egress(hal, |frame| {
            let credit_reg = regs::BRIDGE_CH_CREDIT_BASE + frame.channel * 4;
            let raw_credit = hal.read32(credit_reg);
            if raw_credit == u32::MAX || (raw_credit & 0xFF00) == 0 {
                return false;
            }
            let base = regs::BRIDGE_CH_EGRESS_BASE + frame.channel * 32;
            hal.write32(base + 0x04, frame.words[1]);
            hal.write32(base + 0x08, frame.words[2]);
            hal.write32(base + 0x0C, frame.words[3]);
            hal.write32(base + 0x10, frame.words[4]);
            hal.write32(base + 0x14, frame.words[5]);
            hal.write32(base + 0x18, frame.words[6]);
            hal.fence_rw();
            hal.write32(base + 0x00, frame.words[0]);
            true
        })
    }

    /// Hart 7 periodic poll (`npu_tr471_poll()`): services host `cmd_gen != ack_gen` commands
    /// and advances paced TX / drain state (unconditional TX acceptance for simulation/unit tests).
    pub fn poll<H: MmioOps + CacheOps + CycleCounter + HartInfo>(&mut self, hal: &H) -> u32 {
        self.poll_with_egress(hal, |_| true)
    }

    /// Hart 7 RX hook (`npu_tr471_rx_hook()`):
    /// - Returns `true` if frame is a matching TR-471 test frame (consumed).
    /// - Returns `false` if frame is a production frame (aborts active test with `NonTest` so
    ///   production tunnel path continues safely).
    pub fn rx_hook<H: MmioOps + CacheOps + CycleCounter + HartInfo>(
        &mut self,
        hal: &H,
        is_test_frame: bool,
        test_id: u32,
        seq: u32,
        pkt_len: u32,
    ) -> bool {
        if hal.hart_id() != 7 {
            return false;
        }
        if self.state != Tr471State::Running && self.state != Tr471State::Stopping {
            return false;
        }
        if !is_test_frame {
            // Production frame arriving on Hart 7 aborts test cleanly
            self.pub_begin(hal);
            self.error = Tr471Err::NonTest;
            self.finalize_lost();
            self.state = Tr471State::Error;
            self.pub_end(hal);
            return false;
        }
        if test_id != self.cfg.test_id || seq == 0 {
            self.pub_begin(hal);
            self.results.rx_errors = self.results.rx_errors.wrapping_add(1);
            self.pub_end(hal);
            return true;
        }

        let now = hal.mcycle();
        let idx = (seq as usize) & TR471_WINDOW_MASK;
        self.pub_begin(hal);
        if self.outstanding[idx].seq == seq {
            let sent_ts = self.outstanding[idx].ts_cycle;
            self.outstanding[idx] = OutEntry::EMPTY;
            self.rt_outstanding = self.rt_outstanding.saturating_sub(1);

            let delta_cycles = now.wrapping_sub(sent_ts);
            let mhz = if self.rt_clock_mhz == 0 {
                1
            } else {
                self.rt_clock_mhz
            };
            let rtt_us = delta_cycles / mhz;

            if !self.rt_has_rtt {
                self.results.min_rtt_us = rtt_us;
                self.results.max_rtt_us = rtt_us;
                self.rt_has_rtt = true;
            } else {
                if rtt_us < self.results.min_rtt_us {
                    self.results.min_rtt_us = rtt_us;
                }
                if rtt_us > self.results.max_rtt_us {
                    self.results.max_rtt_us = rtt_us;
                }
                let jitter = if rtt_us >= self.rt_last_rtt_us {
                    rtt_us - self.rt_last_rtt_us
                } else {
                    self.rt_last_rtt_us - rtt_us
                };
                if jitter > self.results.jitter_max_us {
                    self.results.jitter_max_us = jitter;
                }
            }
            self.rt_last_rtt_us = rtt_us;
            self.rt_sum_us = self.rt_sum_us.wrapping_add(rtt_us as u64);
            self.results.rx_matched = self.results.rx_matched.wrapping_add(1);
            self.results.rx_bytes = self.results.rx_bytes.wrapping_add(pkt_len as u64);
            if self.results.rx_matched > 0 {
                self.results.avg_rtt_us = (self.rt_sum_us / self.results.rx_matched) as u32;
            }
            let bucket = bucket_us(rtt_us) & 15;
            self.results.hist_rtt[bucket] = self.results.hist_rtt[bucket].wrapping_add(1);

            if seq < self.rt_rx_hi {
                self.results.rx_ooo = self.results.rx_ooo.wrapping_add(1);
            } else {
                self.rt_rx_hi = seq;
            }
        } else if seq <= self.rt_rx_hi {
            self.results.rx_dup = self.results.rx_dup.wrapping_add(1);
        } else {
            self.results.rx_late = self.results.rx_late.wrapping_add(1);
        }
        self.update_ppm();
        self.pub_end(hal);
        true
    }

    fn do_start<H: MmioOps + CacheOps + CycleCounter>(
        &mut self,
        hal: &H,
        cfg: Tr471Config,
    ) -> Tr471Err {
        if self.state != Tr471State::Idle && self.state != Tr471State::Done {
            return Tr471Err::BadState;
        }
        let clock_mhz = hal.cpu_clock_mhz();
        let (burst_cycles, timeout_cycles) = match self.validate_cfg(&cfg, clock_mhz) {
            Ok(v) => v,
            Err(e) => return e,
        };
        let now = hal.mcycle();
        self.pub_begin(hal);
        self.state = Tr471State::Starting;
        self.reset_results();
        self.cfg = cfg;
        self.rt_clock_mhz = clock_mhz;
        self.rt_burst_cycles = burst_cycles;
        self.rt_timeout_cycles = timeout_cycles;
        self.rt_next_batch = now;
        self.error = Tr471Err::None;
        self.state = Tr471State::Running;
        self.pub_end(hal);
        Tr471Err::None
    }

    fn do_stop<H: MmioOps + CacheOps + CycleCounter>(&mut self, hal: &H) -> Tr471Err {
        if self.state == Tr471State::Running {
            let now = hal.mcycle();
            self.pub_begin(hal);
            self.state = Tr471State::Stopping;
            self.rt_stop_deadline = now.wrapping_add(self.rt_timeout_cycles);
            self.pub_end(hal);
        }
        Tr471Err::None
    }

    fn do_abort<H: MmioOps + CacheOps + CycleCounter>(&mut self, hal: &H) -> Tr471Err {
        if self.state == Tr471State::Running {
            let now = hal.mcycle();
            self.pub_begin(hal);
            if self.error == Tr471Err::None {
                self.error = Tr471Err::UserAbort;
            }
            self.state = Tr471State::Stopping;
            self.rt_stop_deadline = now.wrapping_add(self.rt_timeout_cycles);
            self.pub_end(hal);
        }
        Tr471Err::None
    }

    fn do_clear<H: MmioOps + CacheOps>(&mut self, hal: &H) -> Tr471Err {
        let can_clear = matches!(
            self.state,
            Tr471State::Idle | Tr471State::Done | Tr471State::Error
        ) && self.rt_outstanding == 0;
        if !can_clear {
            return Tr471Err::ClearBusy;
        }
        self.pub_begin(hal);
        self.reset_results();
        self.error = Tr471Err::None;
        self.state = Tr471State::Idle;
        self.pub_end(hal);
        Tr471Err::None
    }

    fn reset_results(&mut self) {
        self.results = Tr471Results::default();
        self.outstanding = [OutEntry::EMPTY; TR471_WINDOW];
        self.rt_seq_next = 1;
        self.rt_outstanding = 0;
        self.rt_rx_hi = 0;
        self.rt_gap_cursor = 1;
        self.rt_stop_deadline = 0;
        self.rt_has_rtt = false;
        self.rt_last_rtt_us = 0;
        self.rt_sum_us = 0;
    }

    fn finalize_lost(&mut self) {
        let mut lost = 0u64;
        let mut i = 0usize;
        while i < TR471_WINDOW {
            if self.outstanding[i].seq != 0 {
                self.outstanding[i] = OutEntry::EMPTY;
                lost = lost.wrapping_add(1);
            }
            i += 1;
        }
        self.results.rx_gap = self.results.rx_gap.wrapping_add(lost);
        self.rt_outstanding = 0;
        self.update_ppm();
    }

    fn update_ppm(&mut self) {
        if self.results.tx_submitted != 0 {
            self.results.frame_loss_ppm =
                ((self.results.rx_gap.saturating_mul(1_000_000)) / self.results.tx_submitted) as u32;
        } else {
            self.results.frame_loss_ppm = 0;
        }
    }

    fn pub_begin<H: MmioOps + CacheOps>(&mut self, hal: &H) {
        // Seqlock begin: publish odd epoch to shared TR-471 page before writing payload.
        let base = regs::TR471_BASE - regs::NPU_ADDR_MASK;
        self.result_epoch = self.result_epoch.wrapping_add(1) | 1;
        hal.write32(base + 0x01C, self.result_epoch);
        hal.fence_rw();
    }

    fn pub_end<H: MmioOps + CacheOps>(&mut self, hal: &H) {
        // Publish full config, 64-bit results, and RTT histogram before committing even epoch.
        self.sync_payload_to_page(hal);
        hal.fence_rw();
        self.result_epoch = self.result_epoch.wrapping_add(1) & !1;
        self.sync_status_to_page(hal);
        hal.fence_rw();
    }

    #[inline]
    fn write64<H: MmioOps>(hal: &H, addr: u32, val: u64) {
        hal.write32(addr, val as u32);
        hal.write32(addr + 4, (val >> 32) as u32);
    }

    fn sync_payload_to_page<H: MmioOps>(&self, hal: &H) {
        let base = regs::TR471_BASE - regs::NPU_ADDR_MASK;
        // Config block (0x040..0x084)
        hal.write32(base + 0x040, self.cfg.mode);
        hal.write32(base + 0x044, self.cfg.frame_len);
        hal.write32(base + 0x048, self.cfg.count);
        hal.write32(base + 0x04C, self.cfg.rate_pps);
        hal.write32(base + 0x050, self.cfg.rate_bps);
        hal.write32(base + 0x054, self.cfg.burst);
        hal.write32(base + 0x058, self.cfg.test_id);
        hal.write32(base + 0x05C, self.cfg.channel);
        hal.write32(base + 0x060, self.cfg.tmpl_addr);
        hal.write32(base + 0x064, self.cfg.tmpl_len);
        hal.write32(base + 0x068, self.cfg.seq_off);
        hal.write32(base + 0x06C, self.cfg.patch_cnt);
        hal.write32(base + 0x070, self.cfg.patch_off0);
        hal.write32(base + 0x074, self.cfg.patch_val0);
        hal.write32(base + 0x078, self.cfg.patch_off1);
        hal.write32(base + 0x07C, self.cfg.patch_val1);
        hal.write32(base + 0x080, self.cfg.timeout_ms);

        // 64-bit result counters (0x0C0..0x108, exact `ClankerNPU/npu_tr471.c` / kernel 992-50 layout)
        Self::write64(hal, base + 0x0C0, self.results.tx_submitted);
        Self::write64(hal, base + 0x0C8, self.results.tx_backpressure);
        Self::write64(hal, base + 0x0D0, self.results.window_stall);
        Self::write64(hal, base + 0x0D8, self.results.rx_matched);
        Self::write64(hal, base + 0x0E0, self.results.rx_gap);
        Self::write64(hal, base + 0x0E8, self.results.rx_dup);
        Self::write64(hal, base + 0x0F0, self.results.rx_late);
        Self::write64(hal, base + 0x0F8, self.results.rx_ooo);
        Self::write64(hal, base + 0x100, self.results.rx_errors);

        // Scalar RTT / loss / capability fields (0x108..0x120)
        hal.write32(base + 0x108, self.results.min_rtt_us);
        hal.write32(base + 0x10C, self.results.avg_rtt_us);
        hal.write32(base + 0x110, self.results.max_rtt_us);
        hal.write32(base + 0x114, self.results.jitter_max_us);
        hal.write32(base + 0x118, self.results.frame_loss_ppm);
        hal.write32(base + 0x11C, 0); // cap_hw_ts = 0 (software cycle counter)

        // Extension byte counters (0x120..0x130)
        Self::write64(hal, base + 0x120, self.results.tx_bytes);
        Self::write64(hal, base + 0x128, self.results.rx_bytes);

        // 16-bucket 64-bit RTT histogram (0x1C0..0x240)
        let mut b = 0usize;
        while b < 16 {
            Self::write64(hal, base + 0x1C0 + (b as u32) * 8, self.results.hist_rtt[b]);
            b += 1;
        }
    }

    fn sync_status_to_page<H: MmioOps + CacheOps>(&self, hal: &H) {
        let base = regs::TR471_BASE - regs::NPU_ADDR_MASK;
        hal.write32(base + 0x00C, self.state as u32);
        hal.write32(base + 0x010, self.error as u32);
        hal.write32(base + 0x024, self.cmd_error as u32);
        hal.write32(base + 0x118, self.results.frame_loss_ppm);
        // Seqlock release ordering: commit even `result_epoch` after payload/status, then `ack_gen`.
        hal.fence_rw();
        hal.write32(base + 0x01C, self.result_epoch);
        hal.fence_rw();
        hal.write32(base + 0x018, self.ack_gen);
    }
}

#[inline]
const fn overlap(a: u32, alen: u32, b: u32, blen: u32) -> bool {
    a < b.saturating_add(blen) && b < a.saturating_add(alen)
}

#[inline]
const fn bucket_us(us: u32) -> usize {
    let mut b = 0usize;
    while b < 15 && us >= (1u32 << b) {
        b += 1;
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tr471_tmpl_addr_ok_excludes_ft_cmd_win_and_npu_private_dram() {
        // Valid DRAM outside forbidden slices (DP_Arena S2 0x840C_0000, host DRAM 0x8420_0000 / 0x4500_0000).
        assert!(tr471_tmpl_addr_ok(TR471_DEFAULT_TMPL_ADDR, 256));
        assert!(tr471_tmpl_addr_ok(0x840F_FF00, 256)); // ends exactly at S4 start (0x8410_0000)
        assert!(tr471_tmpl_addr_ok(0x8420_0000, 256));
        assert!(tr471_tmpl_addr_ok(0x4500_0000, 256));

        // Reject firmware/stacks [0x0400_0000, 0x0404_0000), DP_Arena S4/S5 [0x0410_0000, 0x0414_0000),
        // FT_CMD_WIN..BSS [0x0414_0000, 0x0420_0000), and 29-bit upper-nibble aliases (0x64xx / 0xA4xx).
        for bad in [
            0x4400_0000u32,
            0x8400_0000,
            0x6400_0000, // 29-bit alias to firmware
            0xA400_0000, // 29-bit alias to firmware
            0x840F_FF80, // spills into S4 (0x8410_0000)
            0x8410_0000, // S4 cached
            0x4410_0000, // S4 uncached
            0x6410_0000, // 29-bit alias to S4
            0xA410_0000, // 29-bit alias to S4
            0x8411_FF00, // S4 upper end
            0x8412_0000, // S5 guardband cached
            0x6412_0000, // 29-bit alias to S5
            0xA412_0000, // 29-bit alias to S5
            0x8413_FF00, // S5 guardband upper end
            0x4413_FF80, // spills into FT_CMD_WIN (0x4414_0000)
            0x8413_FF80, // spills into FT_CMD_WIN (0x8414_0000)
            0x4414_0000, // FT_CMD_WIN uncached
            0x8414_0000, // FT_CMD_WIN cached
            0x6414_0000, // 29-bit alias to FT_CMD_WIN
            0xA414_0000, // 29-bit alias to FT_CMD_WIN
            0x8417_FF00, // FT_CMD_WIN upper end
            0x8418_0000, // AOT slots
            0x841F_FF00, // .dram_bss upper end
        ] {
            assert!(!tr471_tmpl_addr_ok(bad, 256), "must reject {bad:#010x}");
        }
    }

    #[test]
    fn canon022_experimental_gates_default_off_and_exit_four_step_zero_bench() {
        extern crate std;
        use core::cell::{Cell, RefCell};
        use std::collections::BTreeMap;

        struct BenchHal {
            hart: Cell<u8>,
            mem: RefCell<BTreeMap<u32, u32>>,
            inv_calls: Cell<u32>,
            fence_calls: Cell<u32>,
            stuck_addr: Cell<Option<u32>>,
        }

        impl BenchHal {
            fn new(hart: u8) -> Self {
                Self {
                    hart: Cell::new(hart),
                    mem: RefCell::new(BTreeMap::new()),
                    inv_calls: Cell::new(0),
                    fence_calls: Cell::new(0),
                    stuck_addr: Cell::new(None),
                }
            }
        }

        impl MmioOps for BenchHal {
            fn read32(&self, addr: u32) -> u32 {
                if self.stuck_addr.get() == Some(addr) {
                    return 0xBAD0_0001;
                }
                *self.mem.borrow().get(&addr).unwrap_or(&0)
            }
            fn write32(&self, addr: u32, val: u32) {
                self.mem.borrow_mut().insert(addr, val);
            }
        }

        impl CacheOps for BenchHal {
            fn fence_rw(&self) {
                self.fence_calls.set(self.fence_calls.get() + 1);
            }
            fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
            fn dcache_inv_range(&self, _addr: u32, _len: u32) {
                self.inv_calls.set(self.inv_calls.get() + 1);
            }
            fn dcache_wb_inv_range(&self, _addr: u32, _len: u32) {}
        }

        impl HartInfo for BenchHal {
            fn hart_id(&self) -> u8 {
                self.hart.get()
            }
        }

        let mut eng = Tr471Engine::new();
        // Dual experimental gates must default OFF (fail-closed)
        assert!(!eng.exp_qos_aux_enabled());
        assert!(!eng.exp_gdma_enabled());
        assert_eq!(eng.request_qos_aux_inject(), Err(Tr471Err::ExperimentalDisabled));
        assert_eq!(eng.request_gdma_offload(), Err(Tr471Err::ExperimentalDisabled));

        eng.set_exp_qos_aux_enabled(true);
        eng.set_exp_gdma_enabled(true);
        assert_eq!(eng.request_qos_aux_inject(), Ok(()));
        assert_eq!(eng.request_gdma_offload(), Ok(()));

        // Non-Hart 7 rejected with BadState
        let hal_h6 = BenchHal::new(6);
        assert_eq!(eng.exit_and_zero_bench(&hal_h6, true), Err(Tr471Err::BadState));

        // Running state or outstanding frames rejected with ClearBusy
        let hal_h7 = BenchHal::new(7);
        eng.state = Tr471State::Running;
        assert_eq!(eng.exit_and_zero_bench(&hal_h7, true), Err(Tr471Err::ClearBusy));
        eng.state = Tr471State::Done;
        eng.rt_outstanding = 1;
        assert_eq!(eng.exit_and_zero_bench(&hal_h7, true), Err(Tr471Err::ClearBusy));
        eng.rt_outstanding = 0;

        // Seed dirty words in S2, S3, and sentinel words in S4/S5 (must NEVER be touched!)
        let s2_uncached = TR471_BENCH_ARENA_S2_BASE - regs::NPU_ADDR_MASK;
        let s3_uncached = TR471_BENCH_ARENA_S3_BASE - regs::NPU_ADDR_MASK;
        let s4_uncached = 0x8410_0000u32 - regs::NPU_ADDR_MASK;
        let s5_uncached = 0x8412_0000u32 - regs::NPU_ADDR_MASK;
        hal_h7.write32(s2_uncached, 0xAAAA_5555);
        hal_h7.write32(s2_uncached + TR471_BENCH_ARENA_S2_SIZE - 4, 0x1234_5678);
        hal_h7.write32(s3_uncached, 0xCAFE_BABE);
        hal_h7.write32(s4_uncached, 0x5454_5454);
        hal_h7.write32(s5_uncached, 0x5555_5555);

        // S2-only exit zeroing: zeroes S2, leaves S3/S4/S5 untouched, resets experimental gates to OFF
        eng.exit_and_zero_bench(&hal_h7, false).unwrap();
        assert_eq!(eng.state, Tr471State::Idle);
        assert_eq!(eng.error, Tr471Err::None);
        assert!(!eng.exp_qos_aux_enabled());
        assert!(!eng.exp_gdma_enabled());
        assert_eq!(hal_h7.read32(s2_uncached), 0);
        assert_eq!(hal_h7.read32(s2_uncached + TR471_BENCH_ARENA_S2_SIZE - 4), 0);
        assert_eq!(hal_h7.read32(s3_uncached), 0xCAFE_BABE);
        assert_eq!(hal_h7.read32(s4_uncached), 0x5454_5454);
        assert_eq!(hal_h7.read32(s5_uncached), 0x5555_5555);
        assert!(hal_h7.inv_calls.get() >= 1);
        assert!(hal_h7.fence_calls.get() >= 2);

        // S2+S3 full bench exit zeroing: zeroes both S2 & S3, still never touches S4/S5
        hal_h7.write32(s2_uncached + 64, 0xDEAD_BEEF);
        hal_h7.write32(s3_uncached + TR471_BENCH_ARENA_S3_SIZE - 4, 0xFEED_FACE);
        eng.exit_and_zero_bench(&hal_h7, true).unwrap();
        assert_eq!(hal_h7.read32(s2_uncached + 64), 0);
        assert_eq!(hal_h7.read32(s3_uncached), 0);
        assert_eq!(hal_h7.read32(s3_uncached + TR471_BENCH_ARENA_S3_SIZE - 4), 0);
        assert_eq!(hal_h7.read32(s4_uncached), 0x5454_5454);
        assert_eq!(hal_h7.read32(s5_uncached), 0x5555_5555);

        // Readback non-zero fault detection -> returns ZeroVerifyFailed and transitions to Error
        hal_h7.stuck_addr.set(Some(s2_uncached + 128));
        assert_eq!(
            eng.exit_and_zero_bench(&hal_h7, false),
            Err(Tr471Err::ZeroVerifyFailed)
        );
        assert_eq!(eng.state, Tr471State::Error);
        assert_eq!(eng.error, Tr471Err::ZeroVerifyFailed);
    }
}
