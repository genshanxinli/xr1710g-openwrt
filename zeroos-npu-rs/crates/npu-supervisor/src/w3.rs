//! Hart 0 W3 50ms Self-Heal Monitor & ABI v2 Q8 Event Aggregation.
//!
//! Reference: `ClankerNPU/npu_w3.h` & `npu_w3.c`.
//! - `.sram_priv` window: `0x3E907800..0x3E908000` (`W3_SIZE = 0x800`).
//! - `MIB15` (`W3_SELFHEAL_CTL`, magic `0x5733`) & `MIB16` (`W3_SELFHEAL_STATUS`).
//! - ABI v2 Q8 aggregation: flushes when `pending >= 64` OR `elapsed >= 10 ms`,
//!   with optional `abi_v2_q8_coalesce` flag preserving ABI v1 immediate posting.

use npu_hal_iface::{regs, CacheOps, CycleCounter, MmioOps};

pub const W3_MAGIC: u32 = 0x5733_4831; // "W3H1" (Linux airoha_npu.c NPU_W3_MAGIC)
pub const W3_VERSION: u32 = 1;
pub const W3_MIB_MAGIC: u32 = 0x5733;
pub const W3_NOTIFY_MAGIC: u32 = 0x5733_4E4F; // "W3NO"
pub const W3_NOTIFY_REC_LEN: u32 = 64;
pub const W3_TICK_MS: u32 = 50;

// ABI v2 Q8 aggregation thresholds (master blueprint §3.4)
pub const W3_Q8_COALESCE_COUNT: u32 = 64;
pub const W3_Q8_COALESCE_MS: u32 = 10;
pub const W3_EVENT_RING_CAP: usize = 64;

// MIB15 control flags
pub const W3_MIB_FLAG_ARM: u32 = 1 << 0;
pub const W3_MIB_FLAG_CLEAR_EVENTS: u32 = 1 << 1;
pub const W3_MIB_FLAG_STRICT_LOSSLESS: u32 = 1 << 2;
pub const W3_MIB_FLAG_ARM_INJECT: u32 = 1 << 3;
/// Optional ABI v2 flag to enable Q8 aggregation (`>= 64` or `>= 10 ms`).
pub const W3_MIB_FLAG_Q8_COALESCE_V2: u32 = 1 << 4;

// Header flags (low byte reflected in MIB16)
pub const W3_F_ENABLED: u32 = 1 << 0;
pub const W3_F_SELFHEAL: u32 = 1 << 1;
pub const W3_F_P1: u32 = 1 << 2;
pub const W3_F_INJECT: u32 = 1 << 3;
pub const W3_F_STRICT_LOSSLESS: u32 = 1 << 4;
pub const W3_F_GUARD_FAULT: u32 = 1 << 5;
pub const W3_F_Q8_COALESCE_V2: u32 = 1 << 6;

// Event types
pub const W3_EVT_HART: u32 = 0;
pub const W3_EVT_EMLSR: u32 = 1;
pub const W3_EVT_CLEAR: u32 = 2;

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
#[repr(u32)]
pub enum W3HartState {
    Absent = 0,
    Alive = 1,
    Suspect = 2,
    Stalled = 3,
    Quiesce = 4,
    Bypass = 5,
    NonBypassable = 6,
    BeforeLoop = 7,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct W3HartMonitor {
    pub state: W3HartState,
    pub last_beat: u32,
    pub miss: u32,
    pub safe_point: bool,
    pub bypass_seq: u32,
}

impl W3HartMonitor {
    pub const INIT: Self = Self {
        state: W3HartState::BeforeLoop,
        last_beat: 0,
        miss: 0,
        safe_point: false,
        bypass_seq: 0,
    };
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct W3Event {
    pub evt_type: u32,
    pub seq: u32,
    pub tick: u32,
    pub hart: u32,
    pub flags: u32,
}

impl W3Event {
    pub const EMPTY: Self = Self {
        evt_type: 0,
        seq: 0,
        tick: 0,
        hart: 0,
        flags: 0,
    };
}

/// Hart 0 W3 50ms Self-Heal Supervisor with ABI v1/v2 Q8 Event Aggregation.
pub struct W3Supervisor {
    pub flags: u32,
    pub wd_beat: u32,
    pub next_tick_cycle: u32,
    pub bypass_mask: u32,
    pub stall_mask: u32,
    pub prod_seq: u32,
    pub harts: [W3HartMonitor; 8],
    pub abi_v2_q8_coalesce: bool,

    // Q8 event aggregation ring & counters
    ring: [W3Event; W3_EVENT_RING_CAP],
    ring_head: usize,
    pending_q8: u32,
    first_pending_cycle: u32,
    pub q8_posts: u32,
    pub q8_coalesced_batches: u32,
    pub q8_events_flushed: u32,
    pub q8_drops: u32,
    pub guard_faults: u32,
}

impl W3Supervisor {
    pub const fn new(abi_v2_q8_coalesce: bool) -> Self {
        Self {
            flags: if abi_v2_q8_coalesce {
                W3_F_ENABLED | W3_F_SELFHEAL | W3_F_Q8_COALESCE_V2
            } else {
                W3_F_ENABLED | W3_F_SELFHEAL
            },
            wd_beat: 0,
            next_tick_cycle: 0,
            bypass_mask: 0,
            stall_mask: 0,
            prod_seq: 0,
            harts: [W3HartMonitor::INIT; 8],
            abi_v2_q8_coalesce,
            ring: [W3Event::EMPTY; W3_EVENT_RING_CAP],
            ring_head: 0,
            pending_q8: 0,
            first_pending_cycle: 0,
            q8_posts: 0,
            q8_coalesced_batches: 0,
            q8_events_flushed: 0,
            q8_drops: 0,
            guard_faults: 0,
        }
    }

    /// Initialize `.sram_priv` header (`0x3E907800`), SRAM guard canaries (`0x3E906000`), and `MIB16`.
    pub fn init<H: MmioOps + CacheOps + CycleCounter>(&mut self, hal: &H) {
        // Fill Data SRAM guard window with 0xA5A5A5A5 canaries
        let mut off = 0u32;
        while off < regs::SRAM_GUARD1_SIZE {
            hal.write32(regs::SRAM_GUARD1_BASE + off, regs::SRAM_GUARD_CANARY);
            off += 4;
        }
        // Clear stale W3 window before writing header (0x3E907800..0x3E908000)
        let mut woff = 0u32;
        while woff < regs::W3_SIZE {
            hal.write32(regs::W3_BASE + woff, 0);
            woff += 4;
        }
        // Write W3 header into .sram_priv (0x3E907800)
        hal.write32(regs::W3_BASE + 0x00, W3_MAGIC);
        hal.write32(regs::W3_BASE + 0x04, W3_VERSION);
        hal.write32(regs::W3_BASE + 0x08, regs::W3_SIZE);
        hal.write32(regs::W3_BASE + 0x0C, self.flags);
        hal.write32(regs::W3_BASE + 0x10, W3_TICK_MS);

        let now = hal.mcycle();
        self.next_tick_cycle = now.wrapping_add(self.tick_cycles(hal));
        self.update_mib16(hal);
        hal.fence_rw();
    }

    #[inline]
    pub fn pending_q8(&self) -> u32 {
        self.pending_q8
    }

    /// Record a heartbeat from hart `h` (0..7) and whether it is currently at a safe point.
    pub fn record_hart_beat(&mut self, hart: u8, beat: u32, safe_point: bool) {
        if let Some(m) = self.harts.get_mut(hart as usize) {
            if beat != m.last_beat {
                m.last_beat = beat;
                m.miss = 0;
                if m.state != W3HartState::Bypass {
                    m.state = W3HartState::Alive;
                }
            }
            m.safe_point = safe_point;
        }
    }

    /// Enqueue a W3 event.
    /// - In ABI v1 mode (`!abi_v2_q8_coalesce`): posts immediately to Q8.
    /// - In ABI v2 mode (`abi_v2_q8_coalesce`): buffers and flushes once `pending >= 64`
    ///   (or when `poll()` sees `elapsed >= 10 ms`).
    pub fn enqueue_event<H: MmioOps + CacheOps + CycleCounter>(
        &mut self,
        hal: &H,
        evt_type: u32,
        hart: u32,
        flags: u32,
    ) -> bool {
        let now = hal.mcycle();
        if self.pending_q8 >= W3_EVENT_RING_CAP as u32 {
            // If v2 coalesce hit 64, flush first before accepting new event
            if self.abi_v2_q8_coalesce {
                self.flush_q8_batch(hal);
            } else {
                self.q8_drops = self.q8_drops.wrapping_add(1);
                return false;
            }
        }

        self.prod_seq = self.prod_seq.wrapping_add(1);
        let idx = self.ring_head & (W3_EVENT_RING_CAP - 1);
        self.ring[idx] = W3Event {
            evt_type,
            seq: self.prod_seq,
            tick: self.wd_beat,
            hart,
            flags,
        };
        self.ring_head = (self.ring_head + 1) & (W3_EVENT_RING_CAP - 1);
        if self.pending_q8 == 0 {
            self.first_pending_cycle = now;
        }
        self.pending_q8 = self.pending_q8.wrapping_add(1);

        if !self.abi_v2_q8_coalesce {
            self.flush_q8_batch(hal);
        } else if self.pending_q8 >= W3_Q8_COALESCE_COUNT {
            self.flush_q8_batch(hal);
        }
        true
    }

    /// Hart 0 periodic poll: processes MIB15, checks ABI v2 10ms Q8 flush timer,
    /// and runs the 50ms watchdog tick (guard canary check + 8-hart liveness & Hart6 BYPASS).
    /// Returns `true` if a 50ms watchdog tick fired.
    pub fn hart0_poll<H: MmioOps + CacheOps + CycleCounter>(
        &mut self,
        hal: &H,
        live_beats: &[u32; 8],
        safe_points: &[bool; 8],
    ) -> bool {
        self.handle_mib15(hal);

        let now = hal.mcycle();

        // Check ABI v2 Q8 10ms coalescing timeout
        if self.abi_v2_q8_coalesce && self.pending_q8 > 0 {
            let coalesce_cycles = self.coalesce_timeout_cycles(hal);
            if now.wrapping_sub(self.first_pending_cycle) >= coalesce_cycles {
                self.flush_q8_batch(hal);
            }
        }

        // Check 50ms watchdog tick
        if (now.wrapping_sub(self.next_tick_cycle) as i32) < 0 {
            return false;
        }

        let tc = self.tick_cycles(hal);
        self.next_tick_cycle = now.wrapping_add(tc);
        self.wd_beat = self.wd_beat.wrapping_add(1);

        // 1. Check Data SRAM guard canaries
        if !self.check_sram_guard(hal) {
            self.flags |= W3_F_GUARD_FAULT;
            self.guard_faults = self.guard_faults.wrapping_add(1);
        }

        // 2. Scan Harts 1..7 liveness
        let mut h = 1usize;
        while h < 8 {
            let beat = live_beats[h];
            let safe = safe_points[h];
            let prev_state = self.harts[h].state;
            self.harts[h].safe_point = safe;

            if prev_state == W3HartState::Bypass {
                h += 1;
                continue;
            }

            if beat != self.harts[h].last_beat {
                self.harts[h].last_beat = beat;
                self.harts[h].miss = 0;
                self.harts[h].state = W3HartState::Alive;
            } else {
                self.harts[h].miss = self.harts[h].miss.saturating_add(1);
                let miss = self.harts[h].miss;
                // AN7581 BYPASS whitelist is Hart 6 only (whitepaper C11)
                let is_bypass_candidate = h == 6;
                let threshold = if is_bypass_candidate { 2 } else { 3 };

                if miss < threshold {
                    self.harts[h].state = W3HartState::Suspect;
                } else if is_bypass_candidate && safe && prev_state != W3HartState::NonBypassable {
                    self.harts[h].state = W3HartState::Bypass;
                    self.harts[h].bypass_seq = self.harts[h].bypass_seq.wrapping_add(1);
                    self.bypass_mask |= 1u32 << h;
                    self.stall_mask |= 1u32 << h;
                    self.enqueue_event(hal, W3_EVT_HART, h as u32, 0x28);
                } else {
                    self.harts[h].state = W3HartState::NonBypassable;
                    self.stall_mask |= 1u32 << h;
                    if prev_state != W3HartState::NonBypassable {
                        self.enqueue_event(hal, W3_EVT_HART, h as u32, 0x24);
                    }
                }
            }
            h += 1;
        }

        // Mirror updated header state to .sram_priv and MIB16
        hal.write32(regs::W3_BASE + 0x0C, self.flags);
        hal.write32(regs::W3_BASE + 0x18, self.bypass_mask);
        hal.write32(regs::W3_BASE + 0x1C, self.stall_mask);
        hal.write32(regs::W3_BASE + 0x20, self.wd_beat);
        self.update_mib16(hal);
        hal.fence_rw();
        true
    }

    /// Flush all pending events as a single Q8 notification post (doorbell on `MBQ_NOTIFY`).
    pub fn flush_q8_batch<H: MmioOps + CacheOps>(&mut self, hal: &H) -> u32 {
        let count = self.pending_q8;
        if count == 0 {
            return 0;
        }
        let ctrl0 = (W3_MIB_MAGIC << 16) | ((if self.abi_v2_q8_coalesce { 1u32 } else { 0u32 }) << 8);
        let ctrl1 = ((count & 0xFFFF) << 16) | (W3_NOTIFY_REC_LEN & 0xFFFF);
        let ctrl3 = ((regs::MFUNC_NOTIFY & 0xF) << 11) | (1u32 << 10);

        hal.write32(regs::mbq_ctrl0(regs::MBQ_NOTIFY), ctrl0);
        hal.write32(regs::mbq_ctrl1(regs::MBQ_NOTIFY), ctrl1);
        hal.write32(regs::mbq_ctrl3(regs::MBQ_NOTIFY), ctrl3);
        hal.fence_rw();
        let next_db = hal.read32(regs::mbq_ctrl2(regs::MBQ_NOTIFY)).wrapping_add(1);
        hal.write32(regs::mbq_ctrl2(regs::MBQ_NOTIFY), next_db);
        hal.fence_rw();

        self.q8_posts = self.q8_posts.wrapping_add(1);
        self.q8_events_flushed = self.q8_events_flushed.wrapping_add(count);
        if self.abi_v2_q8_coalesce && count > 1 {
            self.q8_coalesced_batches = self.q8_coalesced_batches.wrapping_add(1);
        }
        self.pending_q8 = 0;
        count
    }

    fn handle_mib15<H: MmioOps + CacheOps>(&mut self, hal: &H) {
        let val = hal.read32(regs::NPU_MIB_W3_SELFHEAL_CTL);
        if (val >> 16) != W3_MIB_MAGIC {
            return;
        }
        let flags = val & 0xFFFF;
        if (flags & W3_MIB_FLAG_ARM) != 0 {
            self.flags |= W3_F_ENABLED | W3_F_SELFHEAL;
        }
        if (flags & W3_MIB_FLAG_ARM_INJECT) != 0 {
            self.flags |= W3_F_ENABLED | W3_F_SELFHEAL | W3_F_INJECT;
        }
        if (flags & W3_MIB_FLAG_STRICT_LOSSLESS) != 0 {
            self.flags |= W3_F_STRICT_LOSSLESS;
        }
        if (flags & W3_MIB_FLAG_Q8_COALESCE_V2) != 0 {
            self.abi_v2_q8_coalesce = true;
            self.flags |= W3_F_Q8_COALESCE_V2;
        }
        if (flags & W3_MIB_FLAG_CLEAR_EVENTS) != 0 {
            self.pending_q8 = 0;
            self.ring_head = 0;
        }
        hal.write32(regs::NPU_MIB_W3_SELFHEAL_CTL, 0);
        self.update_mib16(hal);
        hal.fence_rw();
    }

    fn check_sram_guard<H: MmioOps>(&self, hal: &H) -> bool {
        let mut off = 0u32;
        while off < regs::SRAM_GUARD1_SIZE {
            if hal.read32(regs::SRAM_GUARD1_BASE + off) != regs::SRAM_GUARD_CANARY {
                return false;
            }
            off += 4;
        }
        true
    }

    fn update_mib16<H: MmioOps>(&self, hal: &H) {
        let st = (self.bypass_mask & 0xFF)
            | ((self.flags & 0xFF) << 8)
            | (W3_VERSION << 16);
        hal.write32(regs::NPU_MIB_W3_SELFHEAL_STATUS, st);
    }

    #[inline]
    fn tick_cycles<H: CycleCounter>(&self, hal: &H) -> u32 {
        let mhz = hal.cpu_clock_mhz();
        let tc = W3_TICK_MS.saturating_mul(mhz).saturating_mul(1000);
        if tc == 0 { 1 } else { tc }
    }

    #[inline]
    fn coalesce_timeout_cycles<H: CycleCounter>(&self, hal: &H) -> u32 {
        let mhz = hal.cpu_clock_mhz();
        let tc = W3_Q8_COALESCE_MS.saturating_mul(mhz).saturating_mul(1000);
        if tc == 0 { 1 } else { tc }
    }
}
