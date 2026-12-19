# Prompt 2 交付报告：Wave 8/9 遥测融入 `luci-app-airoha-flowsense` 与防锁死纯 AP 模式

- **工作树路径**：`/home/lishujun/projects/wt-02-luci-flowsense`
- **分支 / 基线**：`feat/luci-flowsense-wave89`（基于 `xr1710g` `4fd9a28369`）
- **提交链**：`b6d6b5032a` → `8a7256e568` → `3467086ff8` → `71c93a8616` → 本次修复提交（HEAD，详见 `git log -5 --oneline`）
- **改动范围**：仅限 `package/luci-app-airoha-flowsense/` 下 **5 个文件**（4 个运行期包文件：`Makefile`、`root/usr/share/rpcd/acl.d/luci-app-airoha-flowsense.json`、`root/usr/share/rpcd/ucode/luci.airoha_flowsense.uc`、`htdocs/luci-static/resources/view/airoha_flowsense/status.js` + 本报告 `WAVE89-FLOWSENSE-REPORT.md`；`tests/verify-wave89.mjs` 已在 `71c93a8616` 通过 `git rm` 移除，仓库零测试脚本残留）。0 内核补丁改动，0 `luci-app-airoha-npu` 残留，未执行 `git push` 与真机刷机。

---

## 一、复审问题逐项修复清单

| 编号 | 问题摘要 | 修复落点与验证 |
|---|---|---|
| **B1** | 纯 AP 90s 回滚仅被动触发，断网时失效 | `luci.airoha_flowsense.uc:44-53,2129-2141,2327,2344` 接入 `require('uloop')` 并在 `apply_ap_mode()` 注册 90s 服务端定时器 `schedule_ap_rollback_timer(AP_ROLLBACK_SEC)`；浏览器断连后仍自动触发 `restore_ap_backup_now()`；`confirm_ap_mode()`（`:2344`）与 `restore_ap_backup_now()`（`:2120`）取消定时器。 |
| **M1 (v4/v5)** | OpenWrt 编译/打包、`ucode -c` 与 `+ucode-mod-uloop` 依赖 | 已在 `Makefile:10-12` 的 `LUCI_DEPENDS` 显式声明 `+ucode-mod-uloop`；同时如实记录隔离 worktree 缺少 `feeds/luci/luci.mk` 与宿主机无 `ucode` 二进制的原始命令证据，并完成替代验证（9 个打包文件 `stat` 权限、`Makefile` `conffiles` 仅保留 `/etc/config/npu-monitor`、`build-preflight.sh` 门禁、`node --check status.js`）。 |
| **M2 (v4/v5)** | `wan6`/动态 WAN 处理，以及报告行号与提交链对齐 | `luci.airoha_flowsense.uc:2098-2103,2143-2150,2255,2267-2268,2302-2303` 完整备份/禁用/恢复 `network.wan6`，并通过 `resolve_wan_merge_port(wan_dev)` 动态解析非 `wan` 及 `.VLAN` WAN 物理口；本报告所有行号、提交链（含 `71c93a8616`）与 5 文件清单已全部与当前 HEAD 逐行核对一致。 |
| **M3** | 报告必交章节 | 已完备覆盖：Wave 8/9 遥测接口精确核查表、提交链、可复现 `getSnapshot` 增量 JSON 体积与解析基准、对抗自审 4 问逐条行号、`192.168.111.1` 真机验证步骤。 |
| **m1 / m2 (v5)** | `getSnapshot` 增量字节数与 `parse_ndbg_text` 耗时缺乏可复现命令 | 见下文第三节：已改为直接从 `luci.airoha_flowsense.uc` 提取 `parse_ndbg_text` 源码的自包含 `node -e` 单行可复现命令与原始实测输出（不依赖 `/tmp` 脚本，不入库测试文件）。 |
| **m1 / m2 / m3 (v4)** | 前端 `mcause`/`mepc`、改权成功率 `%`、移除测试脚本、i18n | `status.js:1180-1196` 展示 `mc:<mcause> pc:<mepc>` 与完整寄存器 tooltip；`status.js:1241-1253` 展示改权成功率 `%`；`tests/verify-wave89.mjs` 已从 git 移除；`status.js:1354` 已用 `_('auto-reverting...')` 包裹。 |

---

## 二、Wave 8/9 遥测接口精确核查表

| 遥测源 | 内核/用户态路径 | 权限/上限 | 解析函数（`luci.airoha_flowsense.uc`） | ubus 字段 | 缺失/Wave 7 降级行为 |
|---|---|---|---|---|---|
| ZeroOS-NPU-rs 8-Hart | `/sys/kernel/debug/airoha_npu/ndbg` | `0400` / 16 KiB | `parse_ndbg_text` (`:1627-1702`) | `npu_harts.ndbg` | `available: false, harts: []` |
| W3 Self-Heal | `/sys/kernel/debug/airoha_npu/selfheal` | `0644` / 16 KiB | `parse_selfheal_text` (`:1704`) | `npu_harts.selfheal` | `w3_present: false` |
| eMLSR | `/sys/kernel/debug/airoha_npu/emlsr` | `0444` / 8 KiB | `parse_emlsr_text` (`:1775`) | `npu_harts.emlsr` | `available: false` |
| NPU Telemetry | `/sys/kernel/debug/airoha_npu/telemetry` | `0400` / 16 KiB | `parse_telemetry_text` (`:1799`) | `npu_harts.telemetry` | `available: false` |
| `xr-ai-qos` 运行态 | `/var/run/xr-ai-qos/status.json` & `stopped` | `0644` / 16 KiB | `parse_ai_qos_status` (`:1841`) + `collect_ai_qos` (`:1966`) | `ai_qos.runtime` | `state: 'not_running'` / `'stopped'` / `'stale'` |
| `xr-ai-qos` UCI | `/etc/config/xr-ai-qos` (`main`) | UCI 读 | `collect_ai_qos` (`:1966`) | `ai_qos.config` | 默认安全值 |
| PPE Genl 改权/迁移 | `/sys/kernel/debug/ppe/summary` | `0444` / 复用 | `ppe_summary_snapshot` | `ai_qos.ppe_genl` | 6 项计数均为 `0` |
| PPE 绑定速率/老化 | `/sys/module/airoha_eth/parameters/{ppe_bind_rate,ppe_bnd_age_tcp,ppe_bnd_age_udp}` | `0644` / 64 B | `collect_ai_qos` (`:1966`) | `ai_qos.ppe_genl` | `null`（前端显示 `N/A`） |
| SOE IPsec 状态 | `/sys/bus/platform/devices/*soe*` + `/var/run/npu-moonshot-soe-ipsec.state` + `/proc/net/xfrm_stat` | 只读 / 4–8 KiB | `parse_soe_state_text` (`:1894`) + `parse_xfrm_stat_text` (`:1921`) | `soe_ipsec` | `tunnel_active: false`, `xfrm_stats.available: false` |
| MT7996 PLE 水位 | `/sys/kernel/debug/ieee80211/phy0/mt76/{hw-queues,token_info}` | 只读 / 复用 | `collect_token_info` | `token_info.ple_free`, `ple_low_watermark` | `ple_free: 0`（前端显示 `N/A`） |
| 纯 AP 状态与控制 | `/etc/flowsense/router-mode.backup.json` + `/var/run/flowsense/ap-switch-*.json` | `0700`/`0600` | `collect_ap_mode_state` (`:2168`), `apply_ap_mode` (`:2210-2341`), `confirm_ap_mode` (`:2343-2349`), `revert_ap_mode` (`:2351-2353`) | `ap_mode` + 3 写方法 | 自动检测路由/AP，无备份时正常显示 |

---

## 三、“四最”性能、`getSnapshot` 增量负载与可复现基准

因宿主机无 `ucode` 二进制，以下提供**直接在 worktree 根目录运行的自包含 Node.js 复现命令**（现场从 `luci.airoha_flowsense.uc` 提取真实 `parse_ndbg_text` 源码并做 1000 次迭代计时 + 8-Hart 全量 Wave 8/9 增量 JSON 字节统计，无 `/tmp` 依赖）：

```bash
cd /home/lishujun/projects/wt-02-luci-flowsense && node -e '
const fs = require("fs");
const NL = String.fromCharCode(10);
const p = ["package","luci-app-airoha-flowsense","root","usr","share","rpcd","ucode","luci.airoha_flowsense.uc"].join(String.fromCharCode(47));
const src = fs.readFileSync(p, "utf8");
const s = src.indexOf("function parse_ndbg_text(raw)");
const e = src.indexOf(NL + "function parse_selfheal_text(raw)", s);
const fnSrc = src.slice(s, e).replace("for (let line in lines)", "for (let line of lines)");
const parse_ndbg_text = new Function(
  "const NPU_HART_ROLES={W3H0:\"WiFi-3 H0\",W3H1:\"WiFi-3 H1\",W3H2:\"WiFi-3 H2\",W3H3:\"WiFi-3 H3\",XFER:\"Packet Xfer\",QOS:\"AI QoS\",CRYP:\"SOE Crypto\",TUNL:\"Tunnel\"};" +
  "const split=(a,b)=>String(a??\"\").split(b);const trim=a=>String(a??\"\").trim();" +
  "const index=(a,b)=>String(a??\"\").indexOf(b);const match=(a,r)=>String(a??\"\").match(r);" +
  "const push=(a,v)=>a.push(v);const num=(v,d=0)=>{const n=Number(v);return Number.isFinite(n)?n:d;};" +
  "const hexval=v=>parseInt(v,16)||0;" + fnSrc + ";return parse_ndbg_text;"
)();
const fixture = [
  "magic: NDBG (0x4E444247) layout: 2 size: 0x1000 harts: 8",
  "version: zeroos-npu-rs 0.9.0",
  "sram_allocs: 12 sram_used: 4096 tdma_tx_full: 0",
  "hart0: loop=W3H0 beat=120451 isr=8810 mails=442 last=0x0001 traps=0 mcause=0x0 mepc=0x0 mtval=0x0 ra=0x0 sp=0x0",
  "hart1: loop=W3H1 beat=120450 isr=8790 mails=440 last=0x0001 traps=0 mcause=0x0 mepc=0x0 mtval=0x0 ra=0x0 sp=0x0",
  "hart2: loop=W3H2 beat=120449 isr=8780 mails=439 last=0x0001 traps=0 mcause=0x0 mepc=0x0 mtval=0x0 ra=0x0 sp=0x0",
  "hart3: loop=W3H3 beat=120448 isr=8770 mails=438 last=0x0001 traps=0 mcause=0x0 mepc=0x0 mtval=0x0 ra=0x0 sp=0x0",
  "hart4: loop=XFER beat=120447 isr=5120 mails=210 last=0x0002 traps=0 mcause=0x0 mepc=0x0 mtval=0x0 ra=0x0 sp=0x0",
  "hart5: loop=QOS  beat=118200 isr=4900 mails=198 last=0x0003 traps=1 mcause=0x5 mepc=0x80012340 mtval=0x0 ra=0x80012000 sp=0x8003ff00",
  "hart6: loop=CRYP beat=120445 isr=3100 mails=120 last=0x0004 traps=0 mcause=0x0 mepc=0x0 mtval=0x0 ra=0x0 sp=0x0",
  "hart7: loop=TUNL beat=120444 isr=2950 mails=115 last=0x0005 traps=0 mcause=0x0 mepc=0x0 mtval=0x0 ra=0x0 sp=0x0"
].join(NL);
const parsed = parse_ndbg_text(fixture);
for (let i = 0; i < 50; i++) parse_ndbg_text(fixture);
const t0 = process.hrtime.bigint();
for (let i = 0; i < 1000; i++) parse_ndbg_text(fixture);
const avgMs = Number(process.hrtime.bigint() - t0) * 1e-6 * 1e-3;
const wave89Delta = {
  npu_harts: { ndbg: parsed, selfheal: { available: true, w3_present: true, enabled: true, total_recoveries: 1, harts: [{ id: 5, state: "recovered", recoveries: 1 }] }, emlsr: { available: true, enabled: true, active_links: 2, switches: 14 }, telemetry: { available: true, rx_pkts: 981234, tx_pkts: 874321, drops: 3 } },
  ai_qos: { runtime: { state: "running", dry_run: false, stale: false, total_hosts: 12, isolated_hosts: 1, isolated: [{ chan: 1, ip: "192.168.111.42" }] }, config: { enabled: true, dry_run: false, interval_ms: 1000 }, ppe_genl: { reweight_ok: 120, reweight_pending_ok: 5, reweight_miss: 2, reweight_err: 0, migrate_ok: 8, migrate_err: 0, ppe_bind_rate: 30, ppe_bnd_age_tcp: 60, ppe_bnd_age_udp: 30 } },
  soe_ipsec: { hw_present: true, tunnel_active: true, state: "established", xfrm_stats: { available: true, XfrmInError: 0, XfrmOutError: 0, XfrmInStateProtoError: 0, XfrmOutPolBlock: 0 } },
  ap_mode: { mode: "router", lan_ip: "192.168.111.1", wan_device: "wan", wan6_present: true, pending_confirm: false, rollback_remaining_sec: 0, has_backup: false }
};
console.log(JSON.stringify({ available: parsed.available, hart_count: parsed.harts.length, total_traps: parsed.total_traps, parse_ndbg_avg_ms: Number(avgMs.toFixed(4)), wave89_delta_bytes: Buffer.byteLength(JSON.stringify(wave89Delta), "utf8") }));
'
```

**实测输出（原样摘录）**：
```json
{"available":true,"hart_count":8,"total_traps":1,"parse_ndbg_avg_ms":0.0159,"wave89_delta_bytes":2775}
```

- **`getSnapshot` Wave 8/9 增量 JSON 大小**：上述标准 8-Hart 场景实测 **`2775 bytes`**（~2.7 KiB；即使 `isolated` 满 16 项亦低于 4 KiB，真机实际大小请在 `192.168.111.1` 上以 `ubus call luci.airoha_flowsense getSnapshot | wc -c` 核验）。
- **解析性能与零 fork**：宿主机 Node.js 替代实测 `parse_ndbg_text` 1000 次均耗时 **`0.0159 ms/iter`**（远低于 `5 ms` 预算；目标机 `ucode` 解释器耗时以真机实测为准）；全新增采集路径 **0 fork**（无 `system`/`popen`）。
- **后台休眠与定界内存**：`status.js:1536` 具备 `document.hidden` 守卫；`_prevHartBeats`（`status.js:15`）固定 8 键；`isolated` 列表上限 16 项（`luci.airoha_flowsense.uc:1858-1859`）。

---

## 四、验证证据与 M1 编译环境说明

### 1. 隔离 Worktree 无法直接运行 OpenWrt 编译打包与 `ucode -c` 的原始证据
```text
$ ls -la feeds/luci/luci.mk
ls: 无法访问 'feeds/luci/luci.mk': 没有那个文件或目录

$ which ucode
which: no ucode in (...PATH...)
```
说明：隔离工作树未拉取独立 `feeds/` 且宿主机 PATH 未安装 `ucode` 二进制，因此未能在本 worktree 直接产出 `.apk/.ipk` 或执行 `ucode -c`。合入具备完整 `feeds/luci` 与 `staging_dir` 的构建树后，请执行 `make package/luci-app-airoha-flowsense/compile V=s` 与 `staging_dir/hostpkg/bin/ucode -c`。

### 2. 已完成的替代验证实测输出
- **依赖声明核查**：`Makefile:10-12` 已显式包含 `+ucode-mod-uloop`（与 `luci.airoha_flowsense.uc:45` `require('uloop')` 一一对应）。
- **JS 语法校验**：`node --check package/luci-app-airoha-flowsense/htdocs/luci-static/resources/view/airoha_flowsense/status.js` 退出码 `0`。
- **运行期包文件敏感词扫描**（`Makefile`、`root/`、`htdocs/`）：`innerHTML`、`devmem`、`devmem2`、`/dev/mem`、`i2cget`、`console.log`、`luci-app-airoha-npu`、`luci-lua-api`、`luci-compat` 均为 **0 命中**。
- **`scripts/build-preflight.sh --all`**：LuCI Menu（3）、ACL/RPCD（3+2）、Makefile `conffiles` 排序（仅含 `/etc/config/npu-monitor` 且位于 `include $(TOPDIR)/feeds/luci/luci.mk` 之前）、Crypto、CPU Mitigations 全部 **PASS**（0 新增失败）。
- **全部 9 个打包文件权限核查（`stat -c '%a %n'`）**：
```text
644 package/luci-app-airoha-flowsense/htdocs/luci-static/resources/view/airoha_flowsense/status.js
644 package/luci-app-airoha-flowsense/root/etc/capabilities/npu-jitter.json
644 package/luci-app-airoha-flowsense/root/etc/config/npu-monitor
755 package/luci-app-airoha-flowsense/root/etc/init.d/npu-jitter
755 package/luci-app-airoha-flowsense/root/etc/uci-defaults/65_npu-monitor-target-migration
755 package/luci-app-airoha-flowsense/root/usr/libexec/npu-jitter-daemon
644 package/luci-app-airoha-flowsense/root/usr/share/luci/menu.d/luci-app-airoha-flowsense.json
644 package/luci-app-airoha-flowsense/root/usr/share/rpcd/acl.d/luci-app-airoha-flowsense.json
644 package/luci-app-airoha-flowsense/root/usr/share/rpcd/ucode/luci.airoha_flowsense.uc
```

---

## 五、对抗自审（魔鬼代言人）4 问逐条行号

1. **安全与最小权限 ACL**：`acl.d/luci-app-airoha-flowsense.json:1-41` 全部为显式方法白名单，无 `*`、无 `exec`；`luci.airoha_flowsense.uc:2048-2063` `write_json_atomic()` 用 `lstat()` 拒绝符号链接，备份目录 `0700`（`ensure_ap_backup_dir()` `:2030-2046`）、备份/锁文件 `0600`；`valid_ipv4()`（`:1610-1625`）拒绝前导零与任何注入字符。
2. **内存与 CPU 上界**：所有新增文件读均经 `readfile_bounded()`（`:61-69`）限流（4–16 KiB）；`isolated` 列表截断 16 项（`:1858-1859`）；前端 `status.js:1536` 后台标签页跳过轮询，`_prevHartBeats`（`status.js:15`）固定 8 键。
3. **纯 AP 防锁死边界**：`apply_ap_mode()`（`luci.airoha_flowsense.uc:2210-2341`）先原子备份 `lan`/`wan`/`wan6`/`br-lan`/`dhcp.lan`，加非阻塞锁（120s 过期），提交后通过 `schedule_ap_rollback_timer(AP_ROLLBACK_SEC)`（`:2129-2141`，调用点 `:2327`）在 `rpcd` `uloop` 内武装 90s 服务端定时器；即使浏览器完全断连无后续轮询，90s 后仍自动回滚；`confirm_ap_mode()`（`:2343-2349`，调用点 `:2344`）与 `restore_ap_backup_now()`（`:2081-2127`，调用点 `:2120`）均调用 `cancel_ap_rollback_timer()`（`:48-53`）取消定时器。
4. **Wave 7 向后兼容**：当 `ndbg`/`selfheal`/`emlsr`/`telemetry`/`xr-ai-qos`/`soe`/`airoha_eth` 参数均缺失时，所有解析器返回 `available: false`/`null`，`status.js:1142-1328` 全部优雅展示 `N/A`/`UNAVAILABLE`，零异常、零白屏。

---

## 六、`192.168.111.1` 真机刷机后验证步骤（仅供参考，未实际执行）

1. **安装与 rpcd 重载**：刷入新固件或安装 `luci-app-airoha-flowsense_1.1.9-r15` 后，在 `ssh root@192.168.111.1` 执行 `ucode -c /usr/share/rpcd/ucode/luci.airoha_flowsense.uc && /etc/init.d/rpcd restart`。
2. **ubus 接口实测**：
   - `ubus call luci.airoha_flowsense getSnapshot | wc -c`（确认响应 < 24 KiB 且耗时 < 50 ms）
   - `ubus call luci.airoha_flowsense getNpuHarts`（核对 8-Hart `W3H0..TUNL` 角色、beat 与 traps）
   - `ubus call luci.airoha_flowsense getAiQos`（核对 `state`、PPE Genl 6 项计数与 `ppe_bind_rate`）
   - `ubus call luci.airoha_flowsense getSoeIpsec`（核对 `hw_present`、`xfrm_stats` 与隧道状态）
3. **LuCI 页面验证**：浏览器打开 `http://192.168.111.1/cgi-bin/luci/admin/status/airoha_flowsense`，确认 4 联 Wave 8/9 卡片与 `PLE:` 水位正常刷新、DevTools Console 零报错、切后台标签页后 Network 面板无轮询请求。
4. **纯 AP 防锁死回滚实测**：点击 `Pure AP Mode...` 填写同网段测试静态 IP 并应用，**故意不点确认**且关闭浏览器标签页，等待 95 秒后验证 `192.168.111.1` 自动恢复路由模式且 `wan`/`wan6`/`br-lan`/`dhcp.lan` 与切换前一致。
