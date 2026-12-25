//! `xr-box profile` (symlink: `xr-profile`) — pure-Rust zero-`fork` 5-step
//! atomic Profile state machine (`S3-04 §1`), tmpfs transaction log, idempotent
//! reverse rollback, `SIGKILL` orphan recovery, and cgroup v2 `memory.events`
//! `epoll(EPOLLPRI)` zero-polling monitor.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use xr_sys::{monotonic_ns, FileLock, MemoryEventsWatcher};

pub const DEFAULT_RUN_DIR: &str = "/run/xr-box";
pub const LOCK_FILENAME: &str = "xr-profile.lock";
pub const TXN_FILENAME: &str = "xr-profile.txn";

// S3-04 §1.3 deterministic timeout budget (ms).
pub const T_QUIESCE_MS: u64 = 3_000;
pub const T_ZERO_MS: u64 = 200;
pub const T_ASSIGN_MS: u64 = 2_000;
pub const T_VERIFY_MS: u64 = 1_000;
pub const T_ARM_MS: u64 = 500;
pub const T_TOTAL_MS: u64 = T_QUIESCE_MS + T_ZERO_MS + T_ASSIGN_MS + T_VERIFY_MS + T_ARM_MS;
pub const ROLLBACK_BACKOFF_MS: [u64; 3] = [200, 500, 1_000];
pub const T_ROLLBACK_BACKOFF_MS: u64 = 200 + 500 + 1_000;
pub const T_WORST_MS: u64 = T_TOTAL_MS + T_ROLLBACK_BACKOFF_MS;

const _: () = assert!(T_TOTAL_MS == 6_700 && T_WORST_MS < 28_000);

// S3-04 §4.2 + GRILL-04 B exact slice byte budgets.
pub const MAINLINE_EDGE_HIGH_BYTES: u64 = 335_544_320; // 320 MiB
pub const MAINLINE_EDGE_MAX_BYTES: u64 = 402_653_184; // 384 MiB
pub const VPN_EDGE_HIGH_BYTES: u64 = 436_207_616; // 416 MiB
pub const VPN_EDGE_MAX_BYTES: u64 = 536_870_912; // 512 MiB
pub const EDGE_CHILD_MAX_CAP_BYTES: u64 = 167_772_160; // 160 MiB (IDEA-EDGE-17)

pub const DP_ARENA_S2_S3_BYTES: usize = 262_144; // 256 KiB (0x80000..0xBFFFF)
pub const DP_ARENA_S5_BYTES: usize = 131_072; // 128 KiB (0xE0000..0xFFFFF)

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    Mainline24x7,
    UltraIdle,
    VpnEdge,
    LabBench,
}

impl Profile {
    pub fn as_str(self) -> &'static str {
        match self {
            Profile::Mainline24x7 => "MAINLINE-24X7",
            Profile::UltraIdle => "ULTRA-IDLE",
            Profile::VpnEdge => "VPN-EDGE",
            Profile::LabBench => "LAB-BENCH",
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_uppercase().as_str() {
            "MAINLINE-24X7" | "MAINLINE" => Ok(Profile::Mainline24x7),
            "ULTRA-IDLE" | "IDLE" => Ok(Profile::UltraIdle),
            "VPN-EDGE" | "VPN" => Ok(Profile::VpnEdge),
            "LAB-BENCH" | "LAB" => Ok(Profile::LabBench),
            other => Err(format!(
                "unknown profile '{other}' (expected MAINLINE-24X7 | ULTRA-IDLE | VPN-EDGE | LAB-BENCH)"
            )),
        }
    }

    /// Return `(memory.high, memory.max)` bytes for `app.slice` (`edge.slice`).
    pub fn edge_slice_budget(self) -> (u64, u64) {
        match self {
            Profile::VpnEdge => (VPN_EDGE_HIGH_BYTES, VPN_EDGE_MAX_BYTES),
            Profile::Mainline24x7 | Profile::UltraIdle | Profile::LabBench => {
                (MAINLINE_EDGE_HIGH_BYTES, MAINLINE_EDGE_MAX_BYTES)
            }
        }
    }
}

/// Star-topology transition check centered on `MAINLINE-24X7` (6 legal edges).
pub fn is_legal_transition(from: Profile, to: Profile) -> bool {
    if from == to {
        return true;
    }
    matches!(
        (from, to),
        (Profile::Mainline24x7, Profile::UltraIdle)
            | (Profile::UltraIdle, Profile::Mainline24x7)
            | (Profile::Mainline24x7, Profile::VpnEdge)
            | (Profile::VpnEdge, Profile::Mainline24x7)
            | (Profile::Mainline24x7, Profile::LabBench)
            | (Profile::LabBench, Profile::Mainline24x7)
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxnState {
    Begin,
    Committed,
    RollingBack,
    RolledBack,
}

impl TxnState {
    pub fn as_str(self) -> &'static str {
        match self {
            TxnState::Begin => "BEGIN",
            TxnState::Committed => "COMMITTED",
            TxnState::RollingBack => "ROLLING_BACK",
            TxnState::RolledBack => "ROLLED_BACK",
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim() {
            "BEGIN" => Ok(TxnState::Begin),
            "COMMITTED" => Ok(TxnState::Committed),
            "ROLLING_BACK" => Ok(TxnState::RollingBack),
            "ROLLED_BACK" => Ok(TxnState::RolledBack),
            other => Err(format!("invalid txn state '{other}'")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxnRecord {
    pub txn_id: u64,
    pub owner_pid: u32,
    pub from: Profile,
    pub to: Profile,
    pub step: u8,
    pub state: TxnState,
    pub ts_ms: u64,
}

impl TxnRecord {
    pub fn format_kv(&self) -> String {
        format!(
            "txn_id={} owner_pid={} from={} to={} step={} state={} ts_ms={}\n",
            self.txn_id,
            self.owner_pid,
            self.from.as_str(),
            self.to.as_str(),
            self.step,
            self.state.as_str(),
            self.ts_ms
        )
    }

    pub fn parse_kv(text: &str) -> Result<Self, String> {
        let mut txn_id = None;
        let mut owner_pid = None;
        let mut from = None;
        let mut to = None;
        let mut step = None;
        let mut state = None;
        let mut ts_ms = None;

        for tok in text.split_whitespace() {
            let (k, v) = tok
                .split_once('=')
                .ok_or_else(|| format!("malformed txn token '{tok}'"))?;
            match k {
                "txn_id" => txn_id = Some(v.parse::<u64>().map_err(|e| format!("txn_id: {e}"))?),
                "owner_pid" => {
                    owner_pid = Some(v.parse::<u32>().map_err(|e| format!("owner_pid: {e}"))?)
                }
                "from" => from = Some(Profile::parse(v)?),
                "to" => to = Some(Profile::parse(v)?),
                "step" => step = Some(v.parse::<u8>().map_err(|e| format!("step: {e}"))?),
                "state" => state = Some(TxnState::parse(v)?),
                "ts_ms" => ts_ms = Some(v.parse::<u64>().map_err(|e| format!("ts_ms: {e}"))?),
                other => return Err(format!("unknown txn field '{other}'")),
            }
        }

        let step = step.ok_or("missing txn field 'step'")?;
        if step > 5 {
            return Err(format!("invalid txn step {step} (expected 0..=5)"));
        }

        Ok(Self {
            txn_id: txn_id.ok_or("missing txn field 'txn_id'")?,
            owner_pid: owner_pid.ok_or("missing txn field 'owner_pid'")?,
            from: from.ok_or("missing txn field 'from'")?,
            to: to.ok_or("missing txn field 'to'")?,
            step,
            state: state.ok_or("missing txn field 'state'")?,
            ts_ms: ts_ms.ok_or("missing txn field 'ts_ms'")?,
        })
    }
}

fn now_ms() -> u64 {
    monotonic_ns().map(|ns| ns / 1_000_000).unwrap_or(0)
}

fn lock_path(run_dir: &Path) -> PathBuf {
    run_dir.join(LOCK_FILENAME)
}

fn txn_path(run_dir: &Path) -> PathBuf {
    run_dir.join(TXN_FILENAME)
}

pub fn read_txn(run_dir: &Path) -> Result<Option<TxnRecord>, String> {
    let p = txn_path(run_dir);
    match fs::read_to_string(&p) {
        Ok(content) => TxnRecord::parse_kv(&content).map(Some),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("read {}: {e}", p.display())),
    }
}

/// Atomically quarantine a corrupt/truncated `<run_dir>/xr-profile.txn` by renaming it out of the way.
pub fn quarantine_corrupt_txn(run_dir: &Path) -> Result<Option<PathBuf>, String> {
    static CORRUPT_SEQ: AtomicU64 = AtomicU64::new(0);
    let src = txn_path(run_dir);
    if !src.exists() {
        return Ok(None);
    }
    let seq = CORRUPT_SEQ.fetch_add(1, Ordering::Relaxed);
    let dst = run_dir.join(format!("{TXN_FILENAME}.corrupt.{}.{seq}", std::process::id()));
    match fs::rename(&src, &dst) {
        Ok(()) => Ok(Some(dst)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!(
            "quarantine corrupt txn {} -> {}: {e}",
            src.display(),
            dst.display()
        )),
    }
}

/// Atomically persist `record` to `<run_dir>/xr-profile.txn` via tmp + `sync_all` + `rename`.
pub fn write_txn_atomic(run_dir: &Path, record: &TxnRecord) -> Result<(), String> {
    fs::create_dir_all(run_dir).map_err(|e| format!("mkdir {}: {e}", run_dir.display()))?;
    let target = txn_path(run_dir);
    let tmp = run_dir.join(format!("{TXN_FILENAME}.tmp.{}", std::process::id()));
    let body = record.format_kv();
    let mut f = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&tmp)
        .map_err(|e| format!("open {}: {e}", tmp.display()))?;
    f.write_all(body.as_bytes())
        .and_then(|()| f.sync_all())
        .map_err(|e| format!("write/sync {}: {e}", tmp.display()))?;
    drop(f);
    fs::rename(&tmp, &target).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("rename {} -> {}: {e}", tmp.display(), target.display())
    })
}

fn acquire_profile_lock(run_dir: &Path) -> Result<FileLock, String> {
    fs::create_dir_all(run_dir).map_err(|e| format!("mkdir {}: {e}", run_dir.display()))?;
    let lp = lock_path(run_dir);
    let s = lp
        .to_str()
        .ok_or_else(|| format!("non-UTF8 lock path {}", lp.display()))?;
    match FileLock::try_lock_exclusive(s) {
        Ok(lock) => Ok(lock),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => Err(format!(
            "EBUSY: profile lock {} is already held by another switch",
            lp.display()
        )),
        Err(e) => Err(format!("lock {}: {e}", lp.display())),
    }
}

/// Abstract hardware/sysfs backend for the 5-step atomic switch engine (zero `fork`).
pub trait ProfileBackend {
    fn current_profile(&self) -> Result<Profile, String>;
    fn quiesce(&mut self, timeout_ms: u64) -> Result<(), String>;
    fn release_quiesce(&mut self) -> Result<(), String>;
    fn zero_dp_arena_s2_s3(&mut self, timeout_ms: u64) -> Result<(), String>;
    fn verify_s5_zero(&self) -> Result<(), String>;
    fn apply_profile_limits(&mut self, target: Profile, timeout_ms: u64) -> Result<(), String>;
    fn verify_invariants(&self, target: Profile, timeout_ms: u64) -> Result<(), String>;
    fn arm_watchdog(&mut self, target: Profile, timeout_ms: u64) -> Result<(), String>;
    fn restore_mainline_watchdog(&mut self) -> Result<(), String>;
    /// Release orphan HW_MUTEX slots matching `owner_pid` (MUST never touch slot 30 or 0..7).
    fn release_orphan_hw_mutex(&mut self, owner_pid: u32) -> Result<(), String>;
    fn set_active_profile(&mut self, target: Profile) -> Result<(), String>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchOutcome {
    NoOp(Profile),
    Committed {
        txn_id: u64,
        from: Profile,
        to: Profile,
    },
}

/// Execute idempotent reverse-order rollback back to `MAINLINE-24X7` (`S3-04 §1.4`).
pub fn rollback_to_mainline<F>(
    run_dir: &Path,
    backend: &mut dyn ProfileBackend,
    txn: &mut TxnRecord,
    failed_step: u8,
    mut sleep_fn: F,
) -> Result<(), String>
where
    F: FnMut(Duration),
{
    // Step 1: Idempotent fast-exit if already rolled back to MAINLINE-24X7.
    if txn.state == TxnState::RolledBack
        && backend.current_profile() == Ok(Profile::Mainline24x7)
    {
        let _ = backend.release_quiesce();
        return Ok(());
    }

    // Step 2: Persist ROLLING_BACK state while preserving `failed_step` for forensics.
    txn.state = TxnState::RollingBack;
    txn.step = failed_step;
    txn.ts_ms = now_ms();
    let _ = write_txn_atomic(run_dir, txn);

    // Steps 3 & 4: Reverse undo with bounded 3-attempt exponential backoff (200/500/1000 ms).
    let mut last_err = None;
    for attempt in 0..=ROLLBACK_BACKOFF_MS.len() {
        let mut errs = Vec::new();
        if failed_step >= 5 {
            if let Err(e) = backend.restore_mainline_watchdog() {
                errs.push(format!("restore_watchdog: {e}"));
            }
        }
        if failed_step >= 3 {
            if let Err(e) = backend.apply_profile_limits(Profile::Mainline24x7, T_ASSIGN_MS) {
                errs.push(format!("restore_limits: {e}"));
            }
        }
        if failed_step >= 2 {
            if let Err(e) = backend.zero_dp_arena_s2_s3(T_ZERO_MS) {
                errs.push(format!("zero_s2_s3: {e}"));
            }
            if let Err(e) = backend.verify_s5_zero() {
                errs.push(format!("verify_s5: {e}"));
            }
        }
        if failed_step >= 1 {
            if let Err(e) = backend.release_orphan_hw_mutex(txn.owner_pid) {
                errs.push(format!("release_hw_mutex: {e}"));
            }
        }
        if errs.is_empty() {
            if let Err(e) = backend.verify_invariants(Profile::Mainline24x7, T_VERIFY_MS) {
                errs.push(format!("verify_invariants: {e}"));
            }
        }
        if errs.is_empty() {
            if let Err(e) = backend.set_active_profile(Profile::Mainline24x7) {
                errs.push(format!("set_active_profile: {e}"));
            }
        }

        if errs.is_empty() {
            last_err = None;
            break;
        }
        last_err = Some(errs.join("; "));
        if attempt < ROLLBACK_BACKOFF_MS.len() {
            sleep_fn(Duration::from_millis(ROLLBACK_BACKOFF_MS[attempt]));
        }
    }

    // Step 6 (try-finally): Always release QUIESCE gate idempotently.
    let _ = backend.release_quiesce();

    if let Some(err) = last_err {
        return Err(format!(
            "rollback_to_mainline failed after retries (txn_id={}, step={failed_step}): {err}",
            txn.txn_id
        ));
    }

    // Step 5: Persist ROLLED_BACK terminal state.
    txn.state = TxnState::RolledBack;
    txn.ts_ms = now_ms();
    write_txn_atomic(run_dir, txn)?;
    Ok(())
}

/// Recover an interrupted `BEGIN` or `ROLLING_BACK` orphan transaction (e.g. after `SIGKILL`),
/// or quarantine a corrupt/truncated transaction file and roll back safely to `MAINLINE-24X7`.
pub fn recover_orphan_txn<F>(
    run_dir: &Path,
    backend: &mut dyn ProfileBackend,
    sleep_fn: F,
) -> Result<bool, String>
where
    F: FnMut(Duration),
{
    let mut txn = match read_txn(run_dir) {
        Ok(Some(t)) => t,
        Ok(None) => return Ok(false),
        Err(parse_err) => {
            let quarantined = quarantine_corrupt_txn(run_dir)?;
            let q_desc = quarantined
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "missing".to_string());
            eprintln!(
                "xr-profile: quarantined corrupt txn ({parse_err}) -> {q_desc}; rolling back to MAINLINE-24X7"
            );
            let mut synth = TxnRecord {
                txn_id: 0,
                owner_pid: 0,
                from: Profile::Mainline24x7,
                to: Profile::Mainline24x7,
                step: 5,
                state: TxnState::RollingBack,
                ts_ms: now_ms(),
            };
            rollback_to_mainline(run_dir, backend, &mut synth, 5, sleep_fn)?;
            return Ok(true);
        }
    };
    if matches!(txn.state, TxnState::Begin | TxnState::RollingBack) {
        let failed_step = txn.step;
        rollback_to_mainline(run_dir, backend, &mut txn, failed_step, sleep_fn)?;
        return Ok(true);
    }
    Ok(false)
}

fn finish_commit(
    run_dir: &Path,
    backend: &mut dyn ProfileBackend,
    txn: &mut TxnRecord,
) -> Result<(), String> {
    txn.state = TxnState::Committed;
    txn.ts_ms = now_ms();
    let write_res = write_txn_atomic(run_dir, txn);
    let _ = backend.release_quiesce();
    write_res
}

/// Execute the full 5-step atomic Profile switch with exclusive tmpfs lock & orphan recovery.
pub fn switch_profile(
    run_dir: &Path,
    backend: &mut dyn ProfileBackend,
    target: Profile,
) -> Result<SwitchOutcome, String> {
    switch_profile_with_sleeper(run_dir, backend, target, |d| thread::sleep(d))
}

pub fn switch_profile_with_sleeper<F>(
    run_dir: &Path,
    backend: &mut dyn ProfileBackend,
    target: Profile,
    mut sleep_fn: F,
) -> Result<SwitchOutcome, String>
where
    F: FnMut(Duration),
{
    let _lock = acquire_profile_lock(run_dir)?;

    // Recover any orphan transaction left by a previous SIGKILL before accepting new work.
    let _ = recover_orphan_txn(run_dir, backend, &mut sleep_fn)?;

    let prev_txn_id = read_txn(run_dir)?.map(|t| t.txn_id).unwrap_or(0);
    let from = backend.current_profile()?;

    if from == target {
        return Ok(SwitchOutcome::NoOp(from));
    }
    if !is_legal_transition(from, target) {
        return Err(format!(
            "EINVAL: illegal direct transition {} -> {} (must route via MAINLINE-24X7)",
            from.as_str(),
            target.as_str()
        ));
    }

    let mut txn = TxnRecord {
        txn_id: prev_txn_id.saturating_add(1),
        owner_pid: std::process::id(),
        from,
        to: target,
        step: 1,
        state: TxnState::Begin,
        ts_ms: now_ms(),
    };
    write_txn_atomic(run_dir, &txn)?;

    // Step 1: Quiesce (timeout MUST reject with ETIMEDOUT and preserve `from`).
    if let Err(e) = backend.quiesce(T_QUIESCE_MS) {
        let _ = backend.release_quiesce();
        txn.state = TxnState::RolledBack;
        txn.ts_ms = now_ms();
        let _ = write_txn_atomic(run_dir, &txn);
        return Err(format!("ETIMEDOUT: step 1 quiesce failed: {e}"));
    }

    // Step 2: Zero DP_Arena S2/S3 (256 KiB) and verify S5 guard band (128 KiB == 0 B).
    txn.step = 2;
    txn.ts_ms = now_ms();
    if let Err(e) = write_txn_atomic(run_dir, &txn)
        .and_then(|()| backend.zero_dp_arena_s2_s3(T_ZERO_MS))
        .and_then(|()| backend.verify_s5_zero())
    {
        let rb = rollback_to_mainline(run_dir, backend, &mut txn, 2, &mut sleep_fn);
        return Err(match rb {
            Ok(()) => format!("step 2 zero-out failed (rolled back to MAINLINE-24X7): {e}"),
            Err(rbe) => format!("step 2 zero-out failed: {e}; {rbe}"),
        });
    }

    // Step 3: Re-assign cgroup2 slice caps / CPUFreq / CPU3 affinity / Bank A/B / oom_score_adj.
    txn.step = 3;
    txn.ts_ms = now_ms();
    if let Err(e) = write_txn_atomic(run_dir, &txn)
        .and_then(|()| backend.apply_profile_limits(target, T_ASSIGN_MS))
    {
        let rb = rollback_to_mainline(run_dir, backend, &mut txn, 3, &mut sleep_fn);
        return Err(match rb {
            Ok(()) => format!("step 3 re-assign failed (rolled back to MAINLINE-24X7): {e}"),
            Err(rbe) => format!("step 3 re-assign failed: {e}; {rbe}"),
        });
    }

    // Step 4: Readback verify invariants (pwm1_enable==2, ID 5/28 clear, S5==0, caps, NAND 0).
    txn.step = 4;
    txn.ts_ms = now_ms();
    if let Err(e) = write_txn_atomic(run_dir, &txn)
        .and_then(|()| backend.verify_invariants(target, T_VERIFY_MS))
    {
        let rb = rollback_to_mainline(run_dir, backend, &mut txn, 4, &mut sleep_fn);
        return Err(match rb {
            Ok(()) => format!("step 4 verify failed (rolled back to MAINLINE-24X7): {e}"),
            Err(rbe) => format!("step 4 verify failed: {e}; {rbe}"),
        });
    }

    // Step 5: Arm watchdog & thermal retreat hooks.
    txn.step = 5;
    txn.ts_ms = now_ms();
    if let Err(e) = write_txn_atomic(run_dir, &txn)
        .and_then(|()| backend.arm_watchdog(target, T_ARM_MS))
        .and_then(|()| backend.set_active_profile(target))
    {
        let rb = rollback_to_mainline(run_dir, backend, &mut txn, 5, &mut sleep_fn);
        return Err(match rb {
            Ok(()) => format!("step 5 arm watchdog failed (rolled back to MAINLINE-24X7): {e}"),
            Err(rbe) => format!("step 5 arm watchdog failed: {e}; {rbe}"),
        });
    }

    // Commit and ALWAYS release QUIESCE gate even if txn write fails; `_lock` drops automatically.
    finish_commit(run_dir, backend, &mut txn)?;
    Ok(SwitchOutcome::Committed {
        txn_id: txn.txn_id,
        from,
        to: target,
    })
}

/// Parsed cgroup v2 `memory.events` counters (no PSI/Swap required).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct MemoryEvents {
    pub low: u64,
    pub high: u64,
    pub max: u64,
    pub oom: u64,
    pub oom_kill: u64,
}

pub fn parse_memory_events(text: &str) -> MemoryEvents {
    let mut ev = MemoryEvents::default();
    for line in text.lines() {
        let mut it = line.split_whitespace();
        let (Some(k), Some(v_str)) = (it.next(), it.next()) else {
            continue;
        };
        let Ok(v) = v_str.parse::<u64>() else {
            continue;
        };
        match k {
            "low" => ev.low = v,
            "high" => ev.high = v,
            "max" => ev.max = v,
            "oom" => ev.oom = v,
            "oom_kill" => ev.oom_kill = v,
            _ => {}
        }
    }
    ev
}

/// Zero-polling wait for cgroup v2 `memory.events` notification via `epoll(EPOLLPRI)`.
pub fn wait_memory_events(path: &Path, timeout_ms: i32) -> Result<bool, String> {
    let s = path
        .to_str()
        .ok_or_else(|| format!("non-UTF8 memory.events path {}", path.display()))?;
    let watcher = MemoryEventsWatcher::open(s).map_err(|e| format!("watch {s}: {e}"))?;
    watcher
        .wait_event(timeout_ms)
        .map_err(|e| format!("epoll_wait {s}: {e}"))
}

pub fn run(args: &[String]) -> Result<(), String> {
    let mut run_dir = PathBuf::from(DEFAULT_RUN_DIR);
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--run-dir" => {
                i += 1;
                run_dir = PathBuf::from(
                    args.get(i)
                        .ok_or_else(|| "--run-dir requires a path".to_string())?,
                );
            }
            "-h" | "--help" => {
                println!(
                    "Usage: xr-box profile [--run-dir DIR] <status | plan TARGET | watch-events PATH [TIMEOUT_MS]>"
                );
                return Ok(());
            }
            _ => break,
        }
        i += 1;
    }

    let rest = &args[i..];
    let cmd = rest.first().map(|s| s.as_str()).unwrap_or("status");
    match cmd {
        "status" => match read_txn(&run_dir) {
            Ok(Some(txn)) => {
                print!("{}", txn.format_kv());
                Ok(())
            }
            Ok(None) => {
                println!("profile=MAINLINE-24X7 state=IDLE run_dir={}", run_dir.display());
                Ok(())
            }
            Err(e) => {
                println!(
                    "profile=MAINLINE-24X7 state=CORRUPT_TXN run_dir={} detail={}",
                    run_dir.display(),
                    e
                );
                Ok(())
            }
        },
        "plan" => {
            let target = Profile::parse(rest.get(1).ok_or("plan requires <TARGET>")?)?;
            let (high, max) = target.edge_slice_budget();
            println!(
                "profile={} edge_high={} edge_max={} child_cap={} t_total_ms={} t_worst_ms={}",
                target.as_str(),
                high,
                max,
                EDGE_CHILD_MAX_CAP_BYTES,
                T_TOTAL_MS,
                T_WORST_MS
            );
            Ok(())
        }
        "watch-events" => {
            let path = Path::new(rest.get(1).ok_or("watch-events requires <PATH>")?);
            let timeout_ms: i32 = match rest.get(2) {
                Some(s) => s
                    .parse::<i32>()
                    .map_err(|_| format!("invalid timeout_ms '{s}'"))?,
                None => 1_000,
            };
            let triggered = wait_memory_events(path, timeout_ms)?;
            let ev = fs::read_to_string(path)
                .map(|t| parse_memory_events(&t))
                .unwrap_or_default();
            println!(
                "triggered={triggered} low={} high={} max={} oom={} oom_kill={}",
                ev.low, ev.high, ev.max, ev.oom, ev.oom_kill
            );
            Ok(())
        }
        other => Err(format!("unknown profile command: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn unique_dir(prefix: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()))
    }

    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Default)]
    struct MockBackend {
        active: Profile,
        fail_step: Option<u8>,
        rollback_failures_remaining: usize,
        ops: Vec<String>,
        quiesce_held: bool,
        s2s3_zeroed: bool,
        s5_clean: bool,
        hw_mutex_released: Vec<u32>,
    }

    impl Default for Profile {
        fn default() -> Self {
            Profile::Mainline24x7
        }
    }

    impl ProfileBackend for MockBackend {
        fn current_profile(&self) -> Result<Profile, String> {
            Ok(self.active)
        }
        fn quiesce(&mut self, _timeout_ms: u64) -> Result<(), String> {
            self.ops.push("quiesce".into());
            if self.fail_step == Some(1) {
                return Err("in-flight MIB13 queue busy".into());
            }
            self.quiesce_held = true;
            Ok(())
        }
        fn release_quiesce(&mut self) -> Result<(), String> {
            self.ops.push("release_quiesce".into());
            self.quiesce_held = false;
            Ok(())
        }
        fn zero_dp_arena_s2_s3(&mut self, _timeout_ms: u64) -> Result<(), String> {
            self.ops.push("zero_s2_s3".into());
            if self.fail_step == Some(2) {
                return Err("S2/S3 write fault".into());
            }
            self.s2s3_zeroed = true;
            Ok(())
        }
        fn verify_s5_zero(&self) -> Result<(), String> {
            if !self.s5_clean {
                return Err("S5 guard band non-zero".into());
            }
            Ok(())
        }
        fn apply_profile_limits(&mut self, target: Profile, _timeout_ms: u64) -> Result<(), String> {
            self.ops.push(format!("apply:{}", target.as_str()));
            if target == Profile::Mainline24x7 && self.rollback_failures_remaining > 0 {
                self.rollback_failures_remaining -= 1;
                return Err("transient sysfs EBUSY during rollback".into());
            }
            if target != Profile::Mainline24x7 && self.fail_step == Some(3) {
                return Err("memory.max rejected".into());
            }
            Ok(())
        }
        fn verify_invariants(&self, _target: Profile, _timeout_ms: u64) -> Result<(), String> {
            if self.fail_step == Some(4) && _target != Profile::Mainline24x7 {
                return Err("pwm1_enable != 2".into());
            }
            Ok(())
        }
        fn arm_watchdog(&mut self, target: Profile, _timeout_ms: u64) -> Result<(), String> {
            self.ops.push(format!("arm:{}", target.as_str()));
            if self.fail_step == Some(5) {
                return Err("WDT timer3 arm failed".into());
            }
            Ok(())
        }
        fn restore_mainline_watchdog(&mut self) -> Result<(), String> {
            self.ops.push("restore_watchdog".into());
            Ok(())
        }
        fn release_orphan_hw_mutex(&mut self, owner_pid: u32) -> Result<(), String> {
            self.ops.push(format!("release_hw_mutex:{owner_pid}"));
            self.hw_mutex_released.push(owner_pid);
            Ok(())
        }
        fn set_active_profile(&mut self, target: Profile) -> Result<(), String> {
            self.ops.push(format!("active:{}", target.as_str()));
            self.active = target;
            Ok(())
        }
    }

    #[test]
    fn star_topology_and_timeout_budget() {
        assert_eq!(T_TOTAL_MS, 6_700);
        assert!(T_WORST_MS < 28_000);
        assert_eq!(DP_ARENA_S2_S3_BYTES, 262_144);
        assert_eq!(DP_ARENA_S5_BYTES, 131_072);
        assert!(is_legal_transition(Profile::Mainline24x7, Profile::UltraIdle));
        assert!(is_legal_transition(Profile::UltraIdle, Profile::Mainline24x7));
        assert!(is_legal_transition(Profile::Mainline24x7, Profile::VpnEdge));
        assert!(is_legal_transition(Profile::VpnEdge, Profile::Mainline24x7));
        assert!(is_legal_transition(Profile::Mainline24x7, Profile::LabBench));
        assert!(is_legal_transition(Profile::LabBench, Profile::Mainline24x7));
        assert!(!is_legal_transition(Profile::VpnEdge, Profile::LabBench));
        assert!(!is_legal_transition(Profile::UltraIdle, Profile::VpnEdge));
        assert_eq!(Profile::Mainline24x7.edge_slice_budget(), (335_544_320, 402_653_184));
        assert_eq!(Profile::VpnEdge.edge_slice_budget(), (436_207_616, 536_870_912));
    }

    #[test]
    fn five_step_commit_and_noop() {
        let dir = TempDir(unique_dir("xr-prof-ok"));
        let mut be = MockBackend {
            s5_clean: true,
            ..Default::default()
        };
        let out = switch_profile(&dir.0, &mut be, Profile::VpnEdge).unwrap();
        assert_eq!(
            out,
            SwitchOutcome::Committed {
                txn_id: 1,
                from: Profile::Mainline24x7,
                to: Profile::VpnEdge
            }
        );
        assert_eq!(be.active, Profile::VpnEdge);
        assert!(!be.quiesce_held);
        let txn = read_txn(&dir.0).unwrap().unwrap();
        assert_eq!(txn.state, TxnState::Committed);
        assert_eq!(txn.step, 5);

        let noop = switch_profile(&dir.0, &mut be, Profile::VpnEdge).unwrap();
        assert_eq!(noop, SwitchOutcome::NoOp(Profile::VpnEdge));
    }

    #[test]
    fn step1_quiesce_timeout_returns_etimedout_and_keeps_origin() {
        let dir = TempDir(unique_dir("xr-prof-qto"));
        let mut be = MockBackend {
            active: Profile::Mainline24x7,
            fail_step: Some(1),
            s5_clean: true,
            ..Default::default()
        };
        let err = switch_profile(&dir.0, &mut be, Profile::UltraIdle).unwrap_err();
        assert!(err.contains("ETIMEDOUT"), "got: {err}");
        assert_eq!(be.active, Profile::Mainline24x7);
        assert!(!be.quiesce_held);
        assert!(!be.s2s3_zeroed);
    }

    #[test]
    fn step3_and_step5_failures_rollback_in_reverse_with_backoff() {
        let dir = TempDir(unique_dir("xr-prof-rb3"));
        let mut be = MockBackend {
            active: Profile::Mainline24x7,
            fail_step: Some(3),
            rollback_failures_remaining: 2,
            s5_clean: true,
            ..Default::default()
        };
        let mut sleeps = Vec::new();
        let err = switch_profile_with_sleeper(&dir.0, &mut be, Profile::VpnEdge, |d| {
            sleeps.push(d.as_millis() as u64);
        })
        .unwrap_err();
        assert!(err.contains("rolled back"), "got: {err}");
        assert_eq!(sleeps, vec![200, 500]);
        assert_eq!(be.active, Profile::Mainline24x7);
        assert!(!be.quiesce_held);
        assert_eq!(read_txn(&dir.0).unwrap().unwrap().state, TxnState::RolledBack);

        let mut be5 = MockBackend {
            active: Profile::Mainline24x7,
            fail_step: Some(5),
            s5_clean: true,
            ..Default::default()
        };
        let err5 = switch_profile_with_sleeper(&dir.0, &mut be5, Profile::LabBench, |_| {})
            .unwrap_err();
        assert!(err5.contains("step 5"), "got: {err5}");
        assert!(be5.ops.contains(&"restore_watchdog".to_string()));
        assert_eq!(be5.active, Profile::Mainline24x7);
    }

    #[test]
    fn orphan_txn_after_sigkill_recovers_before_next_switch() {
        let dir = TempDir(unique_dir("xr-prof-orphan"));
        let orphan = TxnRecord {
            txn_id: 9,
            owner_pid: 4242,
            from: Profile::Mainline24x7,
            to: Profile::LabBench,
            step: 3,
            state: TxnState::Begin,
            ts_ms: 12345,
        };
        write_txn_atomic(&dir.0, &orphan).unwrap();
        let mut be = MockBackend {
            active: Profile::LabBench,
            s5_clean: true,
            ..Default::default()
        };
        let out = switch_profile_with_sleeper(&dir.0, &mut be, Profile::VpnEdge, |_| {}).unwrap();
        assert_eq!(
            out,
            SwitchOutcome::Committed {
                txn_id: 10,
                from: Profile::Mainline24x7,
                to: Profile::VpnEdge
            }
        );
        assert!(be.hw_mutex_released.contains(&4242));
    }

    #[test]
    fn lock_conflict_returns_ebusy() {
        let dir = TempDir(unique_dir("xr-prof-busy"));
        fs::create_dir_all(&dir.0).unwrap();
        let _held = FileLock::try_lock_exclusive(lock_path(&dir.0).to_str().unwrap()).unwrap();
        let mut be = MockBackend {
            s5_clean: true,
            ..Default::default()
        };
        let err = switch_profile(&dir.0, &mut be, Profile::VpnEdge).unwrap_err();
        assert!(err.contains("EBUSY"), "got: {err}");
    }

    #[test]
    fn parse_memory_events_counts() {
        let raw = "low 1\nhigh 4\nmax 2\noom 0\noom_kill 0\nunknown 99\n";
        let ev = parse_memory_events(raw);
        assert_eq!(
            ev,
            MemoryEvents {
                low: 1,
                high: 4,
                max: 2,
                oom: 0,
                oom_kill: 0
            }
        );
    }

    #[test]
    fn step5_commit_write_failure_still_releases_quiesce() {
        let dir = TempDir(unique_dir("xr-prof-commit-fail"));
        fs::create_dir_all(&dir.0).unwrap();
        // Force `write_txn_atomic`'s rename onto target to fail by placing a directory at txn path.
        fs::create_dir_all(txn_path(&dir.0)).unwrap();

        let mut be = MockBackend {
            active: Profile::VpnEdge,
            quiesce_held: true,
            s5_clean: true,
            ..Default::default()
        };
        let mut txn = TxnRecord {
            txn_id: 1,
            owner_pid: std::process::id(),
            from: Profile::Mainline24x7,
            to: Profile::VpnEdge,
            step: 5,
            state: TxnState::Begin,
            ts_ms: 100,
        };
        let err = finish_commit(&dir.0, &mut be, &mut txn).unwrap_err();
        assert!(err.contains("rename"), "expected rename error, got: {err}");
        assert!(!be.quiesce_held, "QUIESCE gate MUST be released on commit write error");
        assert!(be.ops.contains(&"release_quiesce".to_string()));
    }

    #[test]
    fn corrupt_txn_is_quarantined_and_recovers_before_next_switch() {
        let dir = TempDir(unique_dir("xr-prof-corrupt"));
        fs::create_dir_all(&dir.0).unwrap();
        fs::write(txn_path(&dir.0), "txn_id=12 owner_pid=99 from=MAINLINE").unwrap();

        let mut be = MockBackend {
            active: Profile::LabBench,
            quiesce_held: true,
            s5_clean: true,
            ..Default::default()
        };
        let out = switch_profile_with_sleeper(&dir.0, &mut be, Profile::VpnEdge, |_| {}).unwrap();
        assert_eq!(
            out,
            SwitchOutcome::Committed {
                txn_id: 1,
                from: Profile::Mainline24x7,
                to: Profile::VpnEdge
            }
        );
        assert!(!be.quiesce_held);
        assert!(be.ops.contains(&"restore_watchdog".to_string()));

        let quarantined_count = fs::read_dir(&dir.0)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("xr-profile.txn.corrupt."))
            .count();
        assert_eq!(quarantined_count, 1, "expected exactly 1 quarantined corrupt txn file");
    }

    #[test]
    fn status_subcommand_handles_corrupt_txn_gracefully() {
        let dir = TempDir(unique_dir("xr-prof-status-corrupt"));
        fs::create_dir_all(&dir.0).unwrap();
        fs::write(txn_path(&dir.0), "truncated=garbage").unwrap();
        let args = vec![
            "--run-dir".to_string(),
            dir.0.to_string_lossy().into_owned(),
            "status".to_string(),
        ];
        assert!(run(&args).is_ok());
    }
}
