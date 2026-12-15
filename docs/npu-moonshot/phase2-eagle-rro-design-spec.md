# Phase 2 设计规范：`AN7581_MT7996` 原生 Eagle RRO Wi-Fi 7 卸载固件

- **工作区**：`/home/lishujun/projects/xr1710g-npu-moonshot`（分支 `exp/npu-moonshot-phase0`，基线 commit `8d3987e7c3`）
- **目标平台**：Gemtek XR1710G（Airoha AN7581GT 8-core RV32IMC NPU，480 KB Buffer SRAM + 64 KB Data SRAM，MT7996E 三频双 HIF PCIe0+PCIe2，OpenWrt Linux 7.4-rc4）
- **证据来源**：Wave 1 16 路并行逆向与审查报告（`.npu-moonshot-tmp/phase2-re/r01..r16`）+ 闭源 `en7581_MT7996_npu_{rv32,data}.bin`（TLB7.7.0.0_v08）原始字节校验
- **方法论**：`@superpowers`（Spec → Bite-sized Plan → RED-GREEN-REFACTOR TDD → 独立多角色审查 → 离线门禁全绿）

---

## 1. Phase 1 `WIFI_EAGLE` 探针失败的实证根因

Wave 1 逆向确认了 Phase 1 实机 `WIFI_EAGLE` 探针触发 PCIe AER `CmpltTO`（`0000:00:00.0` + `0002:00:00.0`）与 `hart1/hart2 beat=0` 的三大根因：

1. **PCIe 入站窗口寄存器地址完全错误（R05 实证）**：
   - `ClankerNPU/npu_regs.h` 在 AN7581 上仍使用 `PCIE0_WIN_BASE/END = 0x1FA90038/3C`（AN7552 地址），且未定义 `PCIE2_WIN_BASE/END`。
   - 闭源 `stock_tlb77.dis`（`0x8400db08` `npu_eagle_tx_init`）对 `0x1FA9xxxx` 为 **0 次访问**，实际使用三组控制器入站窗口寄存器（所有写入均 `& 0x1FFFFFFF`）：
     - `PCIE0_WIN_BASE / END = 0x1FC08030 / 0x1FC08034`
     - `PCIE1_WIN_BASE / END = 0x1FC28030 / 0x1FC28034`
     - `PCIE2_WIN_BASE / END = 0x1FC48030 / 0x1FC48034`
   - `eagle_pcie_port_type` 映射（XR1710G MT7996E 双 HIF 为 `type == 2`）：
     - `type 0`：PCIe0 覆盖 `[rx0, rx1_end)`
     - `type 1`：PCIe1 覆盖 `[rx0, rx1_end)`
     - **`type 2`（PCIe0 + PCIe2）**：Band 0 → **PCIe0** `[rx0, rx1)`；Band 1/2 → **PCIe2** `[rx1, rx1_end)`
     - `type 3`：Band 0 → PCIe1 `[rx0, rx1)`；Band 1/2 → PCIe0 `[rx1, rx1_end)`
   - `SET_WAIT_PCIE_PORT_TYPE`（slot 14）仅保存 `eagle_pcie_port_type`；窗口发布在 `SET_WAIT_TX_RING_PCIE_ADDR`（slot 19, ring 0/2）时执行（`0x8400db08`），也可在 `port_type` 设置后于描述符基址就绪时幂等发布。

2. **Linux 7.4 `mt7996/npu.c` Mailbox ABI 与 MT7996 Ring 编号错配（R02/R03/R04/R06 实证）**：
   - `ClankerNPU` 的 `WIFI_EAGLE` 路径仅有 `set_wait[31]`（0..30）和 `get_wait[10]`（0..9），且 `npu_wifi.c` 拒绝 `>30` / `>9`。
   - 闭源 `en7581_MT7996_npu_data.bin` 与 Linux 7.4 `airoha_offload.h` 均为 **`set_wait[34]`（0..33）+ `get_wait[11]`（0..10）**：
     - `get_wait[8]` = `mdc_lock`，`get_wait[9]` = `dump_mapping`，`get_wait[10]` = `npu_version`（返回 `(7u << 16) | 8u`）。
     - `set_wait[30]` = `hwnat_init`（no-op 返回 1），`set_wait[31]` = `arht_chip_info`（`msg[9]==0xFFFFFFFF` 返回 0 并置 valid），`set_wait[32]` = `tx_buf_check_addr`（存 `(msg[2]&0x3FFFFFFF)|0x40000000`），`set_wait[33]` = `token_id_size`（校验 `0x7ff <= size <= 0x7000` 并保存）。
   - `mt7996/npu.c`（`is_mt7996()` + `dev->hif2`）发送 **29 条 SET + 9 条 GET**，使用 **band `{0, 2}` + 3 路 MSDU page ring `{5, 6, 7}`**：
     - `SET_WAIT_PCIE_ADDR`（slot 0）：ring `0, 2, 5, 6, 7, 8, 10, 15`；ring 0 立即写 `+8 = 0x5ff`（1535），ring 2 立即写 `+8 = 0x3ff`（1023），ring 15（`addr=0` 哨兵）批量发布非零校验后的 `5/6/7/8/10`（`0xff/0x1ff/0x3ff/0x5ff/txdone_cnt-1`）及 RX0/RX1（仅在已配置且非零时）。
     - `SET_WAIT_DESC`（slot 1）：ring `0`（1536）、`2`（1024）、`5`（256）、`6`（512）、`7`（1024）、`8`（1536）、`10`（512）。3 路 MSDU page ring（5/6/7）各自独立描述符基址与状态，不再把 ring 6 当成 `again` 重入且上限不再错误截断为 8。
     - `SET_WAIT_TX_RING_PCIE_ADDR`（slot 19）：ring `0, 2, 3`（ring 2 带 `hif1_ofs=0x4000`；ring 0/2 触发 PCIe 窗口发布）。
     - `SET_WAIT_TX_DESC_HW_BASE`（slot 20）：实际保存 `(msg[2]&0x3FFFFFFF)|0x40000000`。
     - `SET_WAIT_TX_BUF_SPACE_HW_BASE`（slot 21）：ring `0, 2, 5, 7, 10, 12`（兼容 MT7992 `0, 1, 5, 6, 10, 11`）。
     - `SET_WAIT_RX_RING_FOR_TXDONE_HW_BASE`（slot 22）：ring `0, 5, 6, 7`。
     - `SET_WAIT_INODE_TXRX_REG_ADDR`（slot 24）：支持 id `0..7`，其中 id `5` 按闭源语义在 Eagle 上拒绝（`Eagle doesn't need rro 3.1 CPU index`）。
     - `GET_WAIT_RXDESC_BASE`（slot 4）：ring `0, 2`（RX0/RX1），`5, 7`（TX0/TX1），`8`（IND_CMD），`10, 11, 12`（MSDU_PG0/1/2）；同时保留 MT7992 的 `1, 6, 9`。

3. **空指针 / 越界 MMIO 缺少拦截与 `hart1/2` 不可观测自旋（R12/R13/R16 实证）**：
   - `eagle_addr_in_range()` 返回值在全部 7 处调用点被忽略，且 `addr == 0` 通过检查。
   - `hart1`（`eagle_rxdmad_loop`）与 `hart2`（`eagle_tx_fast_path`）在等待 `eagle_tx_en/eagle_rx_en/eagle_fastpath_en` 前未注册 `npu_dbg_loop`、无心跳递增，导致 `ndbg` 显示 `beat=0`。

---

## 2. SRAM 精确布局与 480 KB 预算（R07 + `0x8401dcc0` 实证）

闭源 `0x8401dcc0` 描述符偏移表为 `{u32 id, u32 offset}`：
`1:0x00000, 2:0x22020, 3:0x06020, 4:0x26040, 6:0x1f020, 7:0x18020, 8:0x19020, 9:0x1b020, 10:0x08020, 11:0x2a040`（总长 `0x4A040`，因闭源未同时分配所有类型）。

为在 AN7581 严格 480 KB（`0x78000 = 491,520 B`）Buffer SRAM 内无溢出运行 `AN7581_MT7996_EAGLE`，**所有描述符偏移由 `GET_WAIT_RXDESC_BASE` 动态返回给宿主机**，因此我们在 `type 1 = 0x220C0`（`139,456 B`）内采用零空洞紧凑布局：

| 内部 desc id | 用途 | 深度 × 步长 | 紧凑偏移 | 所属 PCIe 窗口 |
|---:|---|---:|---:|---|
| 1 | RX0 (Band 0 RRO) | 1536 × 16 B + 0x20 | `0x00000` | PCIe0 (`[0x00000, 0x15020)`) |
| 3 | TX0 (Band 0) | 512 × 16 B (`0x2000`) | `0x06020` | PCIe0 |
| 7 | MSDU PG0 (2.4G) | 256 × 16 B (`0x1000`) | `0x08020` | PCIe0 |
| 8 | MSDU PG1 (5G) | 512 × 16 B (`0x2000`) | `0x09020` | PCIe0 |
| 9 | MSDU PG2 (6G) | 1024 × 16 B (`0x4000`) | `0x0B020` | PCIe0 |
| 6 | IND CMD (RRO) | 1536 × 16 B (`0x6000`) | `0x0F020` | PCIe0 |
| 2 | RX1 (Band 2 RRO) | 1024 × 16 B + 0x20 | `0x15020` | PCIe2 (`[0x15020, 0x21040)`) |
| 4 | TX1 (Band 2) | 2048 × 16 B (`0x8000`) | `0x19040` | PCIe2 |

- **紧凑总计**：`0x21040`（`135,232 B`）≤ `0x220C0`（`139,456 B`），**Buffer SRAM 零增量**！
- **AN7581 Eagle `sram_size_lo + sram_size_hi` 对齐后**：`0x765A0 = 484,768 B` ≤ `491,520 B`（`0x78000`），保留 `6,752 B` 余量。
- **分配器溢出修复（R07）**：`npu_sram.c` 改为严格检查 `aligned > SRAM_SIZE || size_class > SRAM_SIZE - aligned`，修复原 `&&` 与漏检末端越界的漏洞。
- **Data SRAM**：`.data + .bss <= 64 KB`（`0x10000`），且 `__bss_end < 0x3e906800`（不侵犯 4 KB NDBG 页）。
- **`.text.hot`**：`<= 8 KB`（`0x2000`）。

---

## 3. 分层补丁架构与安全开关

```text
tools/npu-re/patches/clanker-npu/
├── 0001-an7581-kite-hot-text-id-batch-and-tdma-sram-opt.patch   (已有，冻结)
├── 0002-an7581-kite-linux74-mt7996-mbox-compat.patch            (已有，冻结)
├── 0003-an7581-mt7996-eagle-config-and-linux74-abi.patch        (Phase 2 Layer 1)
├── 0004-an7581-mt7996-eagle-platform-dual-hif-triband.patch     (Phase 2 Layer 2)
└── 0005-an7581-mt7996-eagle-rro-datapath-and-gates.patch        (Phase 2 Layer 3)
```

### 构建开关矩阵
1. `make SOC=AN7581 WIFI=MT7996`：默认 **KITE**（与 Phase 1c 零回归）。
2. `make SOC=AN7581 WIFI=MT7996 EAGLE=1 NPUTX=0`：**Phase 2 Gate 2C 安全模式**（原生 Eagle RRO RX + 完整邮箱/窗口/门控，编译期关闭 `HAS_NPU_WIFI_TX`）。
3. `make SOC=AN7581 WIFI=MT7996 EAGLE=1`：**Phase 2 Gate 3 全功能模式**（原生 Eagle RRO RX + TX）。
4. `make SOC=AN7581 WIFI=MT7992`：原 MT7992 Eagle 回归保护。

### 独立纯逻辑安全门 Seam（`npu_eagle_gate.h`）
提供可由宿主 `cc -std=c11` 直接编译单测的纯逻辑函数（无 RV32 CSR/MMIO 依赖），被 `npu_wifi_eagle.c` 与 `test_phase2_eagle_gates.py` 共同使用：
- `eagle_gate_ring_ok(unsigned op, unsigned ring)`：按命令验证合法 ring 域。
- `eagle_gate_addr_ok(unsigned hif, unsigned addr)`：验证非零、4 字节对齐、在 HIF0/HIF1 有效窗口内且 `addr + 8` 无回绕/越界（同时允许 NPU 可见物理地址 `0x20000000..0xBFFFFFF7` 窗口及双 HIF 精确校验）。
- `eagle_gate_publish_ok(unsigned rx0, unsigned rx1, unsigned ind, unsigned txdone)`：确保 `ring=15` 哨兵批量发布前各 base 均合法，严禁解引用空指针。
- `EAGLE_MSG_GUARD(msg)`：所有 `eagle_mail_{set,get}_*` 入口首句判空。

### 主机侧 `992-48` NDBG / Reload 安全加固（R16 P0）
- `airoha_npu_ndbg_show()`：校验 `priv->base` 与真实资源长度覆盖 `0x6800 + 0x308`，校验 `layout == 1` 与 `size >= 0x308`，在 `atomic_read(&priv->recovering)` 时返回 `-EBUSY` 避免复位期间发起 MMIO，对 48 字节 `version` 字符串逐字节过滤非可打印 ASCII（防止 ANSI/换行注入）。

---

## 4. Wave 2 严格无冲突文件所有权矩阵

| Worker | 独占可写文件 | 职责 |
|---|---|---|
| **W2-A** `cfg-abi` | `ClankerNPU/Makefile`, `ClankerNPU/npu_config.h`, `ClankerNPU/npu_globals.c`, `ClankerNPU/npu_wifi.c` | `EAGLE=1`/`NPUTX=0` 开关、34/11 ABI 表、派发上限 33/10 |
| **W2-F** `tdd-gates` | `tools/npu-re/test_phase2_eagle_gates.py` | R15 G1..G8 + PCIe 窗口/NPUTX=0 离线 TDD 测试套件（先 RED 后 GREEN） |
| **W2-B** `eagle-platform` | `ClankerNPU/npu_regs.h`, `ClankerNPU/npu_wifi.h`, `ClankerNPU/npu_eagle_gate.h`, `ClankerNPU/npu_wifi_eagle.c` | PCIe0/1/2 窗口寄存器、`port_type` 映射、紧凑描述符表、全部 MT7996 mailbox handler 与 gate 守卫 |
| **W2-C** `eagle-datapath` | `ClankerNPU/npu_wifi_eagle_dp.c` | R13 `npu_dbg_loop` 前置 + 初始化期心跳、MMIO 判空、`NPUTX=0` 支持、3 路 MSDU page 兼容 |
| **W2-D** `sram-init-main` | `ClankerNPU/npu_sram.c`, `ClankerNPU/npu_wifi_init.c`, `ClankerNPU/npu_main.c`, `ClankerNPU/npu_internal.h` | SRAM 溢出检查修复、8-hart 分发与 `NPUTX=0` 心跳、内部原型声明 |
| **W2-E** `host-hardening` | `target/linux/airoha/patches-7.4/992-48-net-airoha-npu-add-debugfs-reload-and-ndbg.patch` | R16 P0：`ndbg` 越界/忙状态/版本净化加固 |

**硬红线**：严禁修改 `/home/lishujun/projects/xr1710g-openwrt`；严禁写入路由器 Flash；离线门禁全部 GREEN 且四路独立审查通过前不提交推送。
