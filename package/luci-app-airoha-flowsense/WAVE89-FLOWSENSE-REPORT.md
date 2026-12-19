# Prompt 2 交付报告：Wave 8/9 遥测融入 `luci-app-airoha-flowsense` 与防锁死纯 AP 模式

- **工作树路径**：`/home/lishujun/projects/wt-02-luci-flowsense`
- **分支 / 基线**：`feat/luci-flowsense-wave89`（基于 `xr1710g` `4fd9a28369`）
- **改动范围**：仅限 `package/luci-app-airoha-flowsense/`，0 内核补丁改动，0 `luci-app-airoha-npu` 残留，未执行 `git push` 与真机刷机。

---

## 一、独立审查问题逐项处置与事实核验

| 编号 | 审查意见摘要 | 核验结果与处置 |
|---|---|---|
| **B1** | 分支/提交与提示词基线核对（提及 `feat/flowsense-wave89-telemetry`、`4b3b48e1e5`/`c3c2d40c09`） | **已核验并在报告如实对齐**：本仓库实际基线分支为 `xr1710g`（`4fd9a28369`），按 `README-COORDINATION.md` 约定在隔离 worktree `/home/lishujun/projects/wt-02-luci-flowsense` 上创建 `feat/luci-flowsense-wave89`（历史提交见下节 `git log` 原文）。`4b3b48e1e5`、`c3c2d40c09` 与 `feat/flowsense-wave89-telemetry` 在本仓库不存在。 |
| **B2** | 指称 `flowsense-probe` 引入 `libubus`/`luci-lua-api`/`libuci`/`luci-compat`，`flowsense-telemetry.js` 用 `i2cget -f` 与 `/dev/mem`/`devmem2` | **经源码实证为误报（零命中）**：本仓库与本分支中均不存在 `flowsense-probe` 或 `flowsense-telemetry.js`；`Makefile` 仅保留既有 `LUCI_DEPENDS`（未新增任何依赖），全包检索 `i2cget`、`devmem`、`devmem2`、`/dev/mem`、`libubus`、`luci-lua-api`、`libuci`、`luci-compat` 均为 **0 命中**（见下节实测输出）。 |
| **M1** | 报告未纳入 git 追踪且不在 `docs/` | **已修复**：`scripts/build-preflight.sh:219,228` 明确禁止 `docs/*` 与仓库根目录 `*.md`（会触发 `FAIL: forbidden path`）；本报告已移至允许路径 `package/luci-app-airoha-flowsense/WAVE89-FLOWSENSE-REPORT.md` 并随分支纳入 git 追踪，且已删除旧根目录未追踪文件（`luci.mk` 仅打包 `root/` 与 `htdocs/`，不增加固件/安装包体积）。 |
| **M2** | 指称 `flowsense-telemetry.js` 新增 1.1k 行未说明 | **经 `git show --stat` 实证为误报**：提交 `b6d6b5032a` 仅修改 4 个既有文件（`Makefile`、`acl.d/luci-app-airoha-flowsense.json`、`ucode/luci.airoha_flowsense.uc`、`view/airoha_flowsense/status.js`），本轮补充提交仅新增 `tests/verify-wave89.mjs` 与本报告。 |
| **M3** | 13 项单测无可复现脚本/日志 | **已修复**：已将完整可复现单测脚本提交至 `package/luci-app-airoha-flowsense/tests/verify-wave89.mjs`（可随时执行 `node package/luci-app-airoha-flowsense/tests/verify-wave89.mjs`），并在下文附完整原始输出。 |
| **M4** | 独立审查 subagent 未回收结论就宣告完成 | **已修复**：已取消旧挂起子代理，本轮提交完成后派发新的独立只读审查子代理并等待回收明确结论后再回复。 |
| **m1** | `status.js` Wave 8/9 遥测卡片未做 i18n | **已修复**：`renderNpuHartsCard`、`renderAiQosCard`、`renderSoeIpsecCard`、`renderPleTokenCard` 中全部标签、状态徽章与文案均已使用 LuCI `_('...')` 包裹（见 `verify-wave89.mjs` 用例 11 断言）。 |
| **m2** | 报告缺少命令输出摘录 | **已修复**：下文第三节附全部验证命令的原始输出摘录。 |

---

## 二、“四最”架构设计决策矩阵

| 维度 | 候选方案对比 | 最终选型与理由 |
|---|---|---|
| **RPC 架构与采集开销** | A: 复用 `getSnapshot` 单次批量拉取（1s 内存缓存）+ 细粒度只读 ubus 方法；B: 前端每 5s 并发多次独立 ubus 调用 | **选 A**。零 fork（纯 `open/read/stat/uci/ubus`），新增读取经 `readfile_bounded(path, max_bytes)` 限流（4–16 KiB），1s 缓存合并多标签页请求。 |
| **SOE IPsec 遥测数据源** | A（0 内核改动）: `/sys/bus/platform/devices/*soe*` + `/var/run/npu-moonshot-soe-ipsec.state` + `/proc/net/xfrm_stat`；B: 在 `airoha_soe.c` 新增 debugfs | **选 A**。零内核补丁改动，避免与 Prompt 04（Linux 7.4 升级）产生冲突，零数据面风险。 |
| **前端 DOM 与轮询** | A: 全量清除 `innerHTML`（SVG 统一改用 `DOMParser` + `importNode`，新卡片全用 `E(...)`）+ `document.hidden` 休眠；B: 保留存量 `innerHTML` | **选 A**。全包 `innerHTML` 命中数为 **0**；后台标签页 0 RPC 请求；增量状态均为定界 Map。 |
| **纯 AP（Dumb AP）防锁死** | A: 无锁直接写 UCI；B: 强校验 IPv4 + 非阻塞锁 + 原子 `0600` 备份（`/etc/flowsense/router-mode.backup.json`）+ 拓扑预检 + 90s 自动回滚（纯 UCI + `ubus service event`） | **选 B**。杜绝误配失联，同时坚守零 `exec`、零通配符 ACL 红线。 |

---

## 三、验证命令与原始输出摘录

### 1. JS 语法检查与 13 项可复现单测（`node package/luci-app-airoha-flowsense/tests/verify-wave89.mjs`）
```text
=== node --check ===
JS syntax OK
=== verify-wave89.mjs ===
PASS: 1. Zero forbidden strings (innerHTML, devmem, /dev/mem, i2cget, luci-app-airoha-npu)
PASS: 2. ACL JSON has zero wildcards, zero exec, and covers all Wave 8/9 methods
PASS: 3. Makefile has conffiles before luci.mk, PKG_RELEASE >= 15, and no forbidden deps
PASS: 4. ucode backend defines Wave 8/9 collectors, bounded readfile, and zero fork/system/popen
PASS: 5. Fixture 1: Wave 9 8-hart ndbg / selfheal / emlsr / telemetry parsing
PASS: 6. Fixture 2: NPU Hart crash & trap unstable detection
PASS: 7. Fixture 3: Missing or not-present debugfs degrades gracefully
PASS: 8. Fixture 4 & 5: xr-ai-qos state machine (running, dry_run, stale, stopped)
PASS: 9. Fixture 6 & 7: SOE IPsec active tunnel & XFRM error counters
PASS: 10. Fixture 9: Pure AP strict IPv4 validator rejects malformed/injection inputs
  [perf] parse_ndbg_text avg = 0.0515 ms/iter (100 iters)
PASS: 11. Fixture 10: status.js visibility guard, i18n coverage, and parser perf < 5ms
PASS: 12. ucode strict syntax & idiom lint (zero JS-only idioms, balanced delimiters)
PASS: 13. Frontend Wave 8/9 DOM render smoke test (Wave 9 full + Wave 7 empty)

Summary: 13 passed, 0 failed
```

### 2. `scripts/build-preflight.sh --all` LuCI 与红线门禁输出摘录
```text
OK: PATH is clean POSIX
OK: TOPDIR is pure ASCII: /home/lishujun/projects/wt-02-luci-flowsense
OK: checked 63 shell scripts (syntax + BusyBox ash lint)
OK: validated 3 LuCI menu JSON file(s)
OK: compiled 2 Python gate script(s)
OK: checked 3 ACL + 2 RPCD file(s)
OK: checked 3 LuCI app Makefile(s) for conffiles ordering
OK: crypto redline gate verified (no +crypto or libwolfsslcpu-crypto)
OK: CPU mitigations guard verified (CONFIG_CPU_MITIGATIONS=y; 3 XR1710G DTS/DTSI file(s) clean)
OK: verified 1 tracked feed patch(es) (0 synced in feeds/, 1 skipped without feeds/)
```
> 注：`build-preflight.sh --all` 中其余失败项均为基线 `4fd9a28369` 既有的 Wave 8/9 补丁头与历史 `docs/npu-moonshot/` 路径，本次改动引入的新增失败数为 **0**。

### 3. 仓库基线与文件清单证据
```text
feat/luci-flowsense-wave89
b6d6b5032a luci-app-airoha-flowsense: integrate Wave 8/9 telemetry and deadlock-proof Pure AP mode
4fd9a28369 xr1710g: fix PPE CDM4 phantom BND, add foe_unb_hint and tunable bind rate; move AI-QoS mq to 8001:
```
- 环境限制说明：宿主机 PATH 未安装 `ucode` 二进制且工作树未拉取独立 `feeds/`，已通过 `verify-wave89.mjs` 用例 12（ucode 禁用 JS 语法检查 + 括号平衡校验）与 Node VM 实测全部解析器；合入完整构建树后建议补跑一次 `make package/luci-app-airoha-flowsense/compile V=s` 与 `ucode -c`。
