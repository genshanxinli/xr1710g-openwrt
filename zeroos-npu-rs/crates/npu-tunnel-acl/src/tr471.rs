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
        tmpl_addr: 0x8410_0000,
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
        }
    }

    /// Initialize TR-471 control page header at `TR471_BASE` (Hart 7 only).
    pub fn init_page<H: MmioOps + CacheOps + HartInfo>(&mut self, hal: &H) -> bool {
        if hal.hart_id() != 7 {
            return false;
        }
        let base = regs::TR471_BASE - regs::NPU_ADDR_MASK; // uncached alias 0x441A4000
        hal.write32(base + 0x004, TR471_VERSION);
        hal.write32(base + 0x008, TR471_PAGE_SIZE);
        hal.write32(base + 0x00C, Tr471State::Idle as u32);
        hal.write32(base + 0x010, 0);
        hal.write32(base + 0x018, 0);
        hal.write32(base + 0x01C, 0);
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
        if cfg.tmpl_addr == 0
            || (cfg.tmpl_addr & 3) != 0
            || cfg.tmpl_len < cfg.frame_len
            || cfg.tmpl_len > TR471_MAX_TMPL_LEN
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
        self.cmd_error = err;
        hal.fence_rw();
        self.ack_gen = gen;
        self.sync_status_to_page(hal);
        err
    }

    /// Hart 7 periodic poll (`npu_tr471_poll()`): paced TX submission + drain timeout check.
    /// Returns number of frames submitted in this poll pass.
    pub fn poll<H: MmioOps + CacheOps + CycleCounter + HartInfo>(&mut self, hal: &H) -> u32 {
        if hal.hart_id() != 7 {
            return 0;
        }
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
                if sent > 0 {
                    self.sync_status_to_page(hal);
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
            self.results.rx_errors = self.results.rx_errors.wrapping_add(1);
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
        self.result_epoch = self.result_epoch.wrapping_add(1);
        hal.fence_rw();
    }

    fn pub_end<H: MmioOps + CacheOps>(&mut self, hal: &H) {
        hal.fence_rw();
        self.result_epoch = self.result_epoch.wrapping_add(1);
        self.sync_status_to_page(hal);
    }

    fn sync_status_to_page<H: MmioOps>(&self, hal: &H) {
        let base = regs::TR471_BASE - regs::NPU_ADDR_MASK;
        hal.write32(base + 0x00C, self.state as u32);
        hal.write32(base + 0x010, self.error as u32);
        hal.write32(base + 0x018, self.ack_gen);
        hal.write32(base + 0x01C, self.result_epoch);
        hal.write32(base + 0x024, self.cmd_error as u32);
        hal.write32(base + 0x118, self.results.frame_loss_ppm);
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
