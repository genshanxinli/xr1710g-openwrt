#!/usr/bin/env python3
"""Resilient XR1710G RAM-only TFTP boot helper over USB-UART (ZERO Flash writes).

Improvements:
1. Dynamic USB-UART hotplug & re-enumeration recovery: automatically follows
   /dev/ttyUSB* changes (e.g. ttyUSB0 -> ttyUSB1 on power-cycle) via poll
   HUP/ERR, OSError, and stat(path) inode checks instead of hanging on a stale fd.
2. Strict Stage 1 (ECNT> / U-Boot 2014) vs Stage 2 (U-Boot 2026 OpenWrt) gating:
   never interrupts Stage 1 on generic "Hit any key to stop autoboot".
3. Auto-recovers if the board is sitting at Stage 1 `ECNT>` (sends `reset`) or
   already at Stage 2 `U-Boot>`.
"""
import glob
import os
import select
import sys
import termios
import time

LOG_PATH = sys.argv[1] if len(sys.argv) > 1 else "/tmp/xr1710g-hil-tftp/serial-boot.log"
TIMEOUT_SEC = int(sys.argv[2]) if len(sys.argv) > 2 else 300
EXPLICIT_DEV = sys.argv[3] if len(sys.argv) > 3 else None


def find_serial_dev() -> str | None:
    if EXPLICIT_DEV and os.path.exists(EXPLICIT_DEV):
        return EXPLICIT_DEV
    by_id = sorted(glob.glob("/dev/serial/by-id/*"))
    for p in by_id:
        if os.path.exists(p):
            return os.path.realpath(p)
    usb = sorted(glob.glob("/dev/ttyUSB*"))
    return usb[0] if usb else None


def open_serial(path: str) -> tuple[int, tuple[int, int]]:
    fd = os.open(path, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
    st = os.fstat(fd)
    attrs = termios.tcgetattr(fd)
    attrs[0] = 0
    attrs[1] = 0
    attrs[2] = termios.CS8 | termios.CREAD | termios.CLOCAL
    attrs[3] = 0
    attrs[4] = termios.B115200
    attrs[5] = termios.B115200
    attrs[6][termios.VMIN] = 0
    attrs[6][termios.VTIME] = 0
    termios.tcsetattr(fd, termios.TCSANOW, attrs)
    termios.tcflush(fd, termios.TCIOFLUSH)
    return fd, (st.st_dev, st.st_ino)


def safe_write(fd: int, data: bytes) -> bool:
    try:
        os.write(fd, data)
        return True
    except OSError:
        return False


def send_paced(fd: int, text: str, delay: float = 0.025) -> bool:
    for ch in text.encode("ascii"):
        if not safe_write(fd, bytes([ch])):
            return False
        time.sleep(delay)
    return True


def dev_still_valid(path: str | None, dev_id: tuple[int, int] | None) -> bool:
    if not path or not dev_id:
        return False
    try:
        st = os.stat(path)
        return (st.st_dev, st.st_ino) == dev_id
    except OSError:
        return False


def main() -> int:
    os.makedirs(os.path.dirname(os.path.abspath(LOG_PATH)), exist_ok=True)
    log = open(LOG_PATH, "wb", buffering=0)

    fd: int | None = None
    cur_dev: str | None = None
    cur_dev_id: tuple[int, int] | None = None
    last_stat_check = 0.0
    probed_initial = False
    ecnt_reset_sent_at = 0.0

    state = "WAIT_STAGE2"
    buf = bytearray()
    t_start = time.time()
    t_last_ctrlc = 0.0
    t_prompt_seen = 0.0
    t_tftp_sent = 0.0
    t_booting = 0.0
    t_init_done = 0.0
    retries = 0

    def close_cur() -> None:
        nonlocal fd, cur_dev, cur_dev_id
        if fd is not None:
            try:
                os.close(fd)
            except OSError:
                pass
        fd = None
        cur_dev = None
        cur_dev_id = None

    try:
        while time.time() - t_start < TIMEOUT_SEC:
            now = time.time()

            # Detect USB-UART disconnect / re-enumeration (e.g. ttyUSB0 <-> ttyUSB1)
            if fd is not None and now - last_stat_check >= 0.25:
                last_stat_check = now
                if not dev_still_valid(cur_dev, cur_dev_id):
                    print(f"[tftp_boot] Device {cur_dev} disappeared/changed; reopening...", flush=True)
                    close_cur()

            if fd is None:
                cand = find_serial_dev()
                if cand:
                    try:
                        fd, cur_dev_id = open_serial(cand)
                        cur_dev = cand
                        last_stat_check = now
                        print(f"[tftp_boot] Connected to {cur_dev}, logging to {LOG_PATH}", flush=True)
                        if not probed_initial:
                            probed_initial = True
                            safe_write(fd, b"\r")
                    except OSError:
                        close_cur()
                        time.sleep(0.1)
                        continue
                else:
                    time.sleep(0.1)
                    continue

            poller = select.poll()
            poller.register(fd, select.POLLIN | select.POLLERR | select.POLLHUP | select.POLLNVAL)
            events = poller.poll(50)
            now = time.time()

            disconnected = False
            for _, ev in events:
                if ev & (select.POLLERR | select.POLLHUP | select.POLLNVAL):
                    disconnected = True
                    break
                if ev & select.POLLIN:
                    try:
                        data = os.read(fd, 4096)
                        if not data:
                            disconnected = True
                            break
                        log.write(data)
                        buf.extend(data)
                        if len(buf) > 16384:
                            del buf[:-8192]
                    except BlockingIOError:
                        pass
                    except OSError:
                        disconnected = True
                        break

            if disconnected:
                print(f"[tftp_boot] Serial disconnect on {cur_dev}; waiting for re-enumeration...", flush=True)
                close_cur()
                time.sleep(0.15)
                continue

            tail = bytes(buf[-4096:])

            if state == "WAIT_STAGE2":
                # Auto-recover if stuck at Stage 1 ECNT> prompt
                if b"ECNT>" in tail[-64:] and now - ecnt_reset_sent_at >= 3.0:
                    print("[tftp_boot] Detected Stage 1 ECNT> prompt; sending 'reset' to chain into Stage 2...", flush=True)
                    ecnt_reset_sent_at = now
                    buf.clear()
                    send_paced(fd, "reset\r", delay=0.025)
                    continue

                # If already at Stage 2 U-Boot> prompt
                if b"U-Boot>" in tail[-64:]:
                    print("[tftp_boot] Already at Stage 2 U-Boot> prompt; draining...", flush=True)
                    state = "DRAIN_PROMPT"
                    t_prompt_seen = now
                    buf.clear()
                    continue

                # ONLY match Stage 2 OpenWrt U-Boot markers (never generic Stage 1 autoboot!)
                if (
                    b"U-Boot 2026" in tail
                    or b"Boot system via TFTP" in tail
                    or b"Press UP/DOWN to move" in tail
                ):
                    print("[tftp_boot] Stage 2 OpenWrt U-Boot detected; sending Ctrl-C...", flush=True)
                    state = "INTERRUPT_UBOOT"
                    t_last_ctrlc = 0.0

            if state == "INTERRUPT_UBOOT":
                if b"U-Boot>" in tail[-256:]:
                    print("[tftp_boot] Reached Stage 2 U-Boot> prompt; draining...", flush=True)
                    state = "DRAIN_PROMPT"
                    t_prompt_seen = now
                    buf.clear()
                elif now - t_last_ctrlc >= 0.08:
                    safe_write(fd, b"\x03")
                    t_last_ctrlc = now

            elif state == "DRAIN_PROMPT":
                if now - t_prompt_seen >= 0.6:
                    retries += 1
                    print(f"[tftp_boot] Sending 'run boot_tftp' (attempt {retries})...", flush=True)
                    buf.clear()
                    send_paced(fd, "run boot_tftp\r", delay=0.025)
                    state = "WAIT_TFTP"
                    t_tftp_sent = now

            elif state == "WAIT_TFTP":
                if b"Starting kernel" in tail or b"Booting Linux" in tail or b"Linux version" in tail:
                    print("[tftp_boot] Kernel booting via RAM-only TFTP!", flush=True)
                    state = "BOOTING_LINUX"
                    t_booting = now
                elif (
                    (b"TFTP error" in tail or b"## Error:" in tail or b"Retry count exceeded" in tail or b"Abort" in tail)
                    and b"U-Boot>" in tail[-128:]
                    and now - t_tftp_sent >= 1.5
                ):
                    if retries >= 8:
                        print("[tftp_boot] ERROR: too many TFTP retries", flush=True)
                        return 2
                    print("[tftp_boot] TFTP error/retry, waiting 2s before retry...", flush=True)
                    state = "DRAIN_PROMPT"
                    t_prompt_seen = now + 1.4
                elif now - t_tftp_sent >= 45.0 and b"U-Boot>" in tail[-128:]:
                    if retries >= 8:
                        print("[tftp_boot] ERROR: TFTP stall", flush=True)
                        return 2
                    print("[tftp_boot] Still at U-Boot> after 45s, retrying...", flush=True)
                    state = "DRAIN_PROMPT"
                    t_prompt_seen = now

            elif state == "BOOTING_LINUX":
                if b"init complete" in tail or b"Please press Enter to activate this console" in tail:
                    if t_init_done == 0.0:
                        t_init_done = now
                        print("[tftp_boot] Linux init complete detected; waiting 12s for Wi-Fi/NPU settle...", flush=True)
                if t_init_done > 0.0 and now - t_init_done >= 12.0:
                    safe_write(fd, b"\r\n")
                    time.sleep(0.5)
                    print("[tftp_boot] SUCCESS: RAM-only boot finished!", flush=True)
                    return 0
                if now - t_booting >= 90.0:
                    print("[tftp_boot] Boot timeout after 90s; returning.", flush=True)
                    return 0

        print(f"[tftp_boot] TIMEOUT in state={state}", flush=True)
        return 1
    finally:
        log.close()
        close_cur()


if __name__ == "__main__":
    sys.exit(main())
