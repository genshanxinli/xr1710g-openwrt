# XR1710G Rust v4.1 生产 Flash 安全烧录与实机验收报告

- **日期**：2026-12-16
- **目标设备**：Gemtek XR1710G (UBI) — `192.168.111.1`
- **分支**：`exp/npu-moonshot-phase0`（已推送至远端 `origin`）
- **烧录镜像**：`openwrt-airoha-an7581-gemtek_xr1710g-ubi-squashfs-sysupgrade.itb`（18 MiB，SHA-256 `2b9062b772a65be305facf07b3b77c52ba65e64218822e609207e42cd7ecae00`）

---

## 1. 烧录前完整备份与安全门控

烧录前已在宿主机 `/home/lishujun/xr1710g-backups/pre-rust-v4.1-20261216/`（`chmod 700`，未入库）完成原始系统全量只读备份并校验 `SHA256SUMS`：
- 配置备份：`xr1710g-config-backup.tar.gz`（含 `network`、`wireless`、`dropbear` 密钥等）
- 分区与引导备份：`ubi0_0-original-fit.itb`（18,284,544 B，magic `d00dfeed`）、`ubi0_3-factory.bin`（24,582 B，magic `9079`）、`mtd1-chainloader.bin`（1,048,576 B）、`uboot-env.txt`、`proc-mtd.txt`、`ubinfo.txt`、`installed-pkgs.txt`
- 串口全程记录：`sysupgrade-serial.log`
- 门控：`sysupgrade -T` 签名与机型校验 `rc=0`，路由器端 `/tmp/rust-v4.1-sysupgrade.itb` SHA-256 与宿主机逐字节一致，全程执行保留配置升级（未加 `-n`），34 秒内恢复 `192.168.111.1` 在线。

---

## 2. 烧录后实机核验结果（`hil-logs/post-flash-v4.1/post-flash-verify.log`）

| 检查项 | 结果 | 关键实测数据 |
|---|---|---|
| 内核与根文件系统 | **PASS** | `Linux OpenWrt 7.4-rc4 #0 SMP PREEMPT Wed Dec 16 15:16:21 2026 aarch64`，`/dev/ubi0_4` `/overlay` 正常挂载 |
| UBI 与 `factory` 完整性 | **PASS** | `bad PEB = 0`；`fit`、`ubootenv`、`ubootenv2`、`factory`（24,582 B）、`rootfs_data`、`provisioning` 全 `OK` |
| 内存与启动日志 | **PASS** | `MemTotal = 1,854,180 kB`（vs 原 C 版 `1,854,508 kB`，`-328 KiB`）；0 oops / 0 WDT / 0 `0xdead2117` |
| NPU 固件与 8-Hart NDBG | **PASS** | `ZeroOS-NPU-rs 0.1.0 nputx1`，`NPU fw version: 7.8`，8/8 Hart 推进，`traps=0`，`mails=174`，`wdt_events=0` |
| `selfheal` 与冷却护栏 | **PASS** | `magic=0x57334831`，`reload_cooldown_ms: 2500` |
| MT7996E Wi-Fi 7 AP | **PASS** | `phy0.1-ap0`（5 GHz ch149/80MHz）与 `phy0.0-ap0`（2.4 GHz ch6）UP，`token_info status: active` |
| Rust 控制面与 cgroup2 | **PASS** | `xr-box ctl status` (`healthy=true`)、`xr-cgroup2 selfcheck` **8/8 PASS**（`xr-npud` 在 `ctl.slice`） |
| 实时 PMU 与 ARM CPU 探针 | **PASS** | `s0_util_pct=13.80%`、`u_cp=0.006995` (`<= 0.008`)、`i_task_pct=99.775%`、`npud_rss_mib=0.250`、`npud_cpu_s_per_s=0.000000` |
| Hart 6 AOT 沙箱快速冒烟 | **PASS** | `demo_mark.bin` 实测 `exec_count=33488`、`last_cycles=481`、`last_ret=0x30001710`、`fault_count=0`，随后干净卸载 |
| LuCI HTTPS 管理界面 | **PASS** | `curl -skI https://192.168.111.1/` 返回 `HTTP/1.1 200 OK` |

---

## 3. 烧录后 `xr-cert` 诚实 Fail-Closed 认证结果

- 证书：`docs/npu-moonshot/rust-v4/hil-logs/post-flash-v4.1/xr-cert-signed.json`（SHA-256 `0dfb71449a1384ef0694033da96cbb471c2823ad697636d895499bf9ff6aebea`）
- `xr-cert verify --trusted-key`：**PASS**（`Zero-CPU Certificate VERIFIED`，`rc=0`）；篡改 1 字节测试：**REJECTED**（`certificate SHA-256 mismatch`，`rc=1`）。
- 相比此前 4 项 `null` 哨兵，本次已使用实测值填入 `s0_util_pct=13.80%`、`u_cp=0.006995`、`i_task_pct=99.775%`；诚实 fail-closed 未通过项仅剩物理测试床/时长/无 Wi-Fi TX 客户端项：`h2_cycles_per_frame`（无关联 Wi-Fi TX 客户端故保持 fail-closed 哨兵 `99999.0`）、`b0/b1`（`0.93/0.94 < 9.0 Gbps`，受限于 1G 有线网卡）、`i_task_pct`（`99.775% < 99.800%`）、`soak_hours`（`0.0 < 72.0 h`）。
