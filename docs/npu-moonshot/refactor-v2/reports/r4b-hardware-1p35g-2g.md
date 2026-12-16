# R4b · 1.35 GHz / 2 GB 约束下的端侧 AI 重估（host 本地模型 vs NPU 微型旁路）

> 追加报告，不改 `r4-local-ai.md`。新硬性条件：**4×Cortex-A53，默认最高 1.35 GHz**（stock 1.2 GHz，1.4 GHz 仅单核/应力后），
> **DRAM 2 GB**；NPU 侧 AI arena 改为 **1 MiB A/B 双镜像**（不是 r4 的 768 KiB），NPU 800 MHz，**Hart6 默认 10% 弹性预算**。
> 标注沿用：`【已核实】`= 仓库源码/DTS/文档/HIL 日志；`【强推算】`= 由已核实参数按公式导出；`【待实测】`；`【推测】`。
> 上游：`docs/npu-moonshot/refactor-v2/reports/r4-local-ai.md`（NPU 算力/缓存/带宽推导）、`r5-cloud-ai.md`（云端网关边界）、
> `target/linux/airoha/dts/an7581.dtsi`（OPP 到 1.35/1.4 GHz、`npu_binary` 10 MiB、`npu_dma` 12 MiB、QDMA 池 48 MiB）。

## 0. 核心数字（先给结论）

| 项 | 数字 | 等级 |
|---|---|---|
| A53 集群 INT8 吞吐（1.35 GHz，无 SDOT） | **10.8–21.6 GMAC/s**（2–4 MAC/cycle/核 × 4 核） | 【强推算】 |
| A53 与 NPU 10% 预算之比 | **470–870×**（22.9 MMAC/s vs 10.8–21.6 GMAC/s）；只给 1% CPU 仍 5–10× | 【强推算】 |
| 2 GB 中可用于 AI 的 RAM | **1.34–1.43 GiB（≈1.40 GiB / 1,400 MiB）**：低 1 GiB pinned no-map 已占 182 MiB，内核/缓冲 180–240、page cache 下限 160、系统/网关 64–96 | 【强推算】 |
| 本地 LLM 真上限 | **1.5B Q4**（权重 804–900 + 运行时 96–160 + KV 27–55 ≈ **1.0–1.1 GiB**）；3B Q4（1.64–1.85 GiB）**不成立**；Q8 只到 1B | 【强推算】 |
| host-local「拉满」版图 | S1（1B+RAG+embed）≈**740 MiB/53%**；S2（1.5B+RAG）≈**1,010 MiB/72%**；S3（1.5B+rerank+100 MiB 缓存）≈**1,145 MiB/82%**，仅维护窗口 | 【强推算】 |
| 1B Q4 生成 / 预填 | **2.3–4.7 tok/s / 5–10 tok/s**（1K 上下文预填 **102–205 s**） | 【强推算 + 公开基准】 |
| NPU 单 Hart @800 MHz（c=3.5） | **228.6 MMAC/s**；10% 预算 = **22.86 MMAC/s**（80 M cycles/s） | 【强推算】 |
| NPU 1 MiB A/B | **每侧 512 KiB / ≤500 K INT8 参数**；换镜像 <25 ms | 【强推算】 |
| NPU 单次时延 1K/10K/100K/1M MAC | **4.4 µs / 43.8 µs / 438 µs / 4.38 ms**；10% 下最大频率 22.9k/2.3k/229/22.9 inf/s | 【强推算】 |
| 8 MiB host-pinned 权重区 | 容量/地址都成立（0.4% RAM），但单次 8M MAC = 35 ms，10% 下 0.23 Hz——**定位不变** | 【强推算/待实测】 |

---

## 1. 主机侧：2 GB + 4×A53 1.35 GHz 能跑什么

### 1.1 内存预算（先算清“2 GB 到底剩多少”）

`可用 ≈ 2048 − no-map 预留 − 内核/网络缓冲 − page cache 下限`

| 项 | 大小 | 依据 |
|---|---:|---|
| 总 DRAM | 2048 MiB | lead 约束 |
| **低 1 GiB pinned no-map** | **182 MiB**：ATF 2 + `npu_binary` 10 + `npu_pkt` 44 + `npu_txpkt` 64 + `npu_txbufid` 0.03 + `npu_ba` 2 + `npu_dma` 12 + QDMA0 32 + QDMA1 16 + ramoops 0.06 | `dts/an7581.dtsi:33-80`、`dts/an7581-npu-wlan.dtsi:9-28`【已核实】 |
| OpenWrt 基线（内核+slab+wpad+驱动+网络缓冲） | 180–240 MiB | 【待实测】 |
| page cache 下限（不能归零，否则 eMMC/UBI 抖动） | **160 MiB**（128–256 区间取中低值） | 【推测/待实测】 |
| 系统服务 + r5 云网关 + 路由/监控 | 60–90 MiB（网关 8–16、路由/监控 6–10、wpad/netifd/ubus/procd 50–70） | r5 §1.1；【强推算】 |
| **AI 可用（权重+KV+运行时+RAG）** | **1,370–1,462 MiB（≈1.40 GiB / 1,400 MiB）** | 【强推算】 |

> 关键修正：`npu_pkt`（44 MiB，`0x8a000000`）与 `npu_txpkt`（64 MiB，`0x8cc00000`）同样是 `no-map`——它们是 MT7996E
> offload 的包缓冲，**不参与 Linux 内存管理**。因此 2 GB 机器上 Linux 实际只见 **1,866 MiB**，再扣内核/页缓存后
> 只剩 **≈1.40 GiB** 给 AI。若换掉 Airoha offload 的 Wi-Fi（不预留这 110 MiB），AI 预算可回到 ≈1.50 GiB，本机不适用。
> 另：`npu_binary` 的 10 MiB 内含 8 MiB AI arena，**不额外占 Linux 内存**（§2.3）；超过 10 MiB 的新预留才会直接扣减本行预算。

### 1.2 KV cache 公式与实例

`KV_bytes/token = 2 × n_layers × n_kv_heads × head_dim × bytes`（fp16=2，q8=1）；`总 KV = 上式 × ctx`。

| 模型（典型配置） | 每 token（fp16） | 2K ctx | 8K ctx | 每 token（q8） | 2K ctx |
|---|---:|---:|---:|---:|---:|
| Llama-3.2-1B（16L/8KVH/64） | 32 KiB | 62.5 MiB | 250 MiB | 16 KiB | 31 MiB |
| Qwen2.5-1.5B（28L/2KVH/128） | 28 KiB | 54.7 MiB | 219 MiB | 14 KiB | 27 MiB |
| Qwen2.5-3B（36L/2KVH/128） | 36 KiB | 70.3 MiB | 281 MiB | 18 KiB | 35 MiB |

【强推算】KV 在 2K 上下文下只有 27–70 MiB，**不是 2 GB 的主要矛盾**；矛盾是权重（§1.3）与预填算力（§1.4）。

### 1.3 权重、总量与可行性（4-bit / 8-bit）

`weights ≈ params × bits/8`（GGUF：Q4_K_M 4.5 bit、Q8_0 8 bit、Q3_K_M 3.5 bit，见
<https://notebooks.githubusercontent.com/view/ipynb?browser=chrome&bypass_fastly=true&color_mode=auto&commit=9c0bac4107ba10d88bb065812389143834e5d340&device=unknown_device&docs_host=https%3a%2f%2fdocs.github.com&enc_url=68747470733a2f2f7261772e636f6d2f4a6f686e536368756565722f6c6c6d2d696e666572656e63652d61742d7363616c652f396330626163343130376261313064383862623036353831323338393134333833346535643334302f636f6e74656e742f30395f6f7065726174696f6e732f30382e335f6564655f6465706c6f796d656e742f6c6162752e6970976e62&logged_in=false&nwo=JohnScheuer%2fllm-inference-at-scale&path=content%2f09_operations%2f08.3_edge_deployment%2flab.ipynb&platform=windows&repository_id=1313450965&platform_str=GitHub%20Actions>）。

| 模型 / 量化 | 权重（GiB） | +KV@2K（MiB） | 合计 GiB | vs ≈1.40 GiB 预算（1,400 MiB 基准，近似） | 结论 |
|---|---:|---:|---:|---|---|
| 1B Q4_K_M | 0.52–0.60 | 62.5（fp16）/31（q8） | 0.58–0.66 | **42–48%** | ✅ 舒适区（加运行时 64–128 → 47–57%） |
| 1B Q8_0 | 0.93–1.05 | 62.5 | 1.00–1.11 | 73–81% | ✅ 可行（加运行时 77–90%） |
| 1.5B Q4_K_M | 0.78–0.90 | 54.7 | 0.84–0.95 | 61–70% | ✅ 可行但紧（加运行时 68–81%） |
| 1.5B Q8_0 | 1.40–1.55 | 54.7 | 1.45–1.61 | 106–118% | ❌ 边界外 |
| 3B Q4_K_M | 1.57–1.78 | 70.3 | 1.64–1.85 | 120–135% | ❌ 不成立（加运行时 127–147%） |
| 3B Q3_K_M | 1.22–1.40 | 70.3 | 1.29–1.47 | 94–108% | ❌ 加运行时 101–119%，同样不成立 |
| 3B Q8_0 | 2.80–3.10 | 70.3 | 2.87–3.17 | 210–232% | ❌ 不成立 |
| 7B Q4 | 3.6–4.2 | 100+ | >3.7 | >271% | ❌ 云 |

**3B 在 2 GB 上不是“有点紧”，是算术上不成立**：权重 + KV 已 1.64–1.85 GiB（Q3 也有 1.29–1.47 GiB），再扣低 1 GiB 的
182 MiB pinned 与内核基线，必然触发 page cache 回收（见 §1.9 与 §4 反例 A1）。**1.40 GiB 是硬天花板，不是软建议。**

### 1.4 权重带宽与实际 tok/s

生成（decode）近似 `tok/s ≈ min(有效带宽 / 权重字节数, A53 算力 / (2N))`；预填（prefill）是算力受限
`tok/s_prefill ≈ A53 算力 / (2N)`。

- 有效带宽：A53 单板实测 memcpy 约 **1.5–3 GB/s**（Pi4 的 LPDDR4 理论 12.8 GB/s，实测 memcpy 约 **1.7 GB/s**，说明
  理论值不可用，见 <https://www.ijcaonline.org/archives/volume186/number78/papakyriakou-2025-ijca-924687.pdf>；A53 1.33 GHz +
  DDR4 平台理论 9.6 GB/s，见 <https://ieeexplore.ieee.org/ielx8/8782664/10834807/11159158.pdf>）。本机 DDR 位宽/频率**【待实测】**。
- A53 算力：128-bit NEON、ARMv8.0 无 SDOT/UDOT，Q4 需解包 + 加宽乘加 → **2–4 MAC/cycle/核**，4 核 **10.8–21.6 GMAC/s**
  【强推算】。1.2 GHz 持续档按 0.89× 缩放。

| 模型/量化 | 权重 GB | decode tok/s（BW 1.5–3 GB/s） | prefill tok/s（10.8–21.6 GMAC/s） | 512-token 预填耗时 |
|---|---:|---|---|---:|
| 1B Q4 | 0.56–0.64 | **2.3–4.7** | **5–10** | 51–102 s |
| 1.5B Q4 | 0.84–0.97 | **1.5–3.1** | **3.6–7.2** | 71–142 s |
| 3B Q4 | 1.68–1.91 | 0.8–1.6 | 1.8–3.6 | 142–284 s |
| 1B Q8 | 1.00–1.13 | 1.3–2.7 | 5–10 | 51–102 s |
| 1.5B Q8 | 1.50–1.66 | 0.9–1.8 | 3.6–7.2 | 71–142 s |

**公开基准交叉验证**：Pi4（4×A72 1.5 GHz、LPDDR4-3200 32-bit）上 1B Q4 生成 **2–3 tok/s**、1B 已属“勉强”，
Pi5（4×A76、实测 15–17 GB/s）上 1.5B Q4 **6–7 tok/s**、3B Q4 **3 tok/s**（<https://chipradar.io/blog/sbc-for-local-ai-assistant>）。
A53 1.35 GHz 的 NEON 每周期能力约为 A72 的 0.5–0.7 倍、带宽更低，落在上表区间是合理的。

### 1.5 什么能做、什么不能做（host 侧清单）

| 能力 | 内存 | A53 1.35 GHz 表现 | 结论 |
|---|---:|---|---|
| 唤醒词（openWakeWord/microWakeWord） | <1 MB | 每帧数 ms，<1–3% 单核 | ✅ |
| Whisper tiny（int8，~40 MB） | 40–75 MB | 0.5–1× 实时（命令词可用） | ✅（仅短语音） |
| bi-encoder 检索（MiniLM-L6 22.7M int8） | 23 MB | 128-token 块 ≈ 5.8 GMAC → **0.27–0.54 s/块** | ✅ 后台入库；不适合在线 |
| cross-encoder 重排（22.7M） | 23–100 MB | 每 query+doc ≈ 8.7 GMAC → **0.4–0.8 s/对** | ⚠️ 10 候选 = 4–8 s；重排放云 |
| 向量索引 10 K×384（int8/fp32） | 3.8–15 MB | 暴力检索 <10 ms | ✅ |
| 1B Q4 生成 | 0.6 GiB | 2.3–4.7 tok/s；预填 5–10 tok/s | ⚠️ 后台可用，交互不可 |
| 1.5B Q4 生成 | 0.95 GiB | 1.5–3.1 tok/s；512 上下文 71–142 s | ⚠️ 仅批处理/夜间 |
| 3B Q4 | 1.7–1.9 GiB | 不 fit；Q3 勉强 | ❌ |
| 3B Q8 / 7B / 长上下文交互 / 多用户 | >2 GB | —— | ❌ 云 |
| 一个本地服务容器（llama.cpp + 小 daemon） | 1.0–1.2 GiB RSS | 与系统/页缓存争抢 | ⚠️ 只能一个且需 cgroup |

**本地 RAG 的现实形态**：检索（embedding + 索引 + 关键词）在 A53 本地可行；**生成必须放云**（交互式）或
**放 A53 的夜间批处理窗口**（短上下文、非交互）。理由是预填：1K token 上下文在 1B Q4 上要 **102–205 s**，
交互式首字延迟不可接受（r5 的云端路径首字 2–4 s 量级）。

### 1.6 哪些 r4 的 C 级模型应迁回 A53

| r4 C 级条目 | A53 可行性（10.8–21.6 GMAC/s） | 处置 |
|---|---|---|
| MobileNet/EfficientNet-lite（3–5 M 参数、300–600 M MAC） | 15–56 ms → 18–65 fps | 迁回 A53（本机无摄像头场景则不做） |
| ResNet-18（11 M/1.8 G MAC） | 83–167 ms → 6–12 fps | 迁回 A53（同上） |
| DistilBERT/MiniLM 类 embedding（22–66 M） | 0.1–1.5 s/输入 | **迁回 A53**（RAG 检索） |
| 1B/1.5B Q4 LLM | 2.3–4.7 / 1.5–3.1 tok/s | 迁回 A53，但只做后台/短上下文 |
| 3B Q4/Q8、7B、任意 >2 GB | —— | 仍云（r5）或不做 |
| 大视觉/视频生成/完整 Transformer 训练 | —— | 不做/云 |

### 1.7 2 GB 内存版图（“拉满”但不 OOM）

**固定开销（先扣，再谈 AI）**

| 区域 | MiB | 说明 |
|---|---:|---|
| 低 1 GiB pinned no-map | **182** | NPU/Wi-Fi/QDMA/ATF，不可回收（§1.1） |
| 内核 + 驱动 + slab + 网络缓冲 | 180–240 | 【待实测】 |
| page cache 下限 | 160 | eMMC/UBI、固件/模型重读 |
| 系统服务（wpad/netifd/ubus/procd/logd） | 50–70 | |
| r5 云网关 + 路由/监控 | 14–26 | 网关 8–16 + 路由/监控 6–10 |
| **AI 可用（权重+KV+运行时+RAG）** | **1,370–1,462（≈1,400）** | 1,866 − 404…496 |

**AI 组成（单项实测/推算）**

| 项 | MiB（低–高） | 依据 |
|---|---:|---|
| 1B Q4_K_M 权重（含 q6 输出层） | 560–610 | 1e9×4.5 bit = 536 MiB + 输出层/嵌入 |
| 1.5B Q4_K_M 权重 | 804–900 | 1.5e9×4.5 bit |
| KV @2K（1B fp16/q8） | 62.5 / 31.2 | §1.2 公式 |
| KV @2K（1.5B fp16/q8） | 54.7 / 27.3 | 同上 |
| 运行时（llama.cpp 图/批缓冲/logits/线程栈） | 64–160 | batch 256；【待实测】 |
| embedding MiniLM-L6 int8 + 运行时 | 30–40 | 22.7 MB + 图 |
| RAG 索引 10 K×384 int8 + metadata + BM25 | 14–25 | 3.66 MB 向量 + 2 + 8–16 |
| RAG 索引 50 K | 60–90 | 线性放大 |
| cross-encoder 重排 int8 + 运行时 | 30–36 | 22.7 MB |
| 模型缓存（第二份/量化变体，可回收） | 0–200 | mmap + fadvise 可丢 |
| llama.cpp 进程/库自身 | 8–16 | |

**四个配置（含反例，对照 1,400 MiB 预算）**

| 配置 | 组成 | 合计 MiB | 占预算 | 余量 | 结论 |
|---|---|---:|---:|---:|---|
| **S1 日常** | 1B Q4 + q8 KV + 运行时 96 + embed 34 + 索引 18 | **≈740**（699–866） | 53% | ≈660 | ✅ 常开，随便跑 |
| **S2 主力** | 1.5B Q4 + q8 KV 27 + 运行时 128 + embed 34 + 索引 18 | **≈1,010**（971–1,152） | 72% | ≈390 | ✅ 但需准入（§1.9） |
| **S3 拉满** | S2 + 重排 32 + 模型缓存 100 | **≈1,145**（1,101–1,388） | 82% | ≈255 | ⚠️ 仅维护窗口/审批；缓存部分可回收 |
| S4 3B | 3B Q4 1,700 + KV 35 + 运行时 160 + embed 34 + 索引 18 | ≈1,947 | 139% | −547 | ❌ 不成立 |

**“拉满”的正确做法**

1. 稳态目标 **MemAvailable 250–350 MiB**，不是 0：free 见底会触发 direct reclaim，B1/B3 的 p99 立刻变差。
2. 权重用 **mmap**（页缓存可回收）而不是 malloc；只对 64–128 MiB 热区 `MADV_WILLNEED`，**禁止 mlock 整体权重**
   （mlock 把页变成不可回收，会把“慢”变成“OOM”）。
3. 空闲 5–10 分钟后 `posix_fadvise(DONTNEED)` 释放权重页，保留 embedding + 索引（30–60 MiB）常驻。
4. zram 只压匿名页（守护进程），**不压量化权重**（int8/4-bit 近似不可压，白烧 CPU）。
5. 禁用 `vm.drop_caches`；模型文件放 eMMC/USB，不塞 overlay（overlay 空间与 2 GB RAM 是两件事）。
6. 云网关/路由用 `oom_score_adj` 保护，AI 进程给高分（§1.9）。

### 1.8 2 GB 下的模型分层（谁能常驻、谁要审批、谁上云）

| 层 | 模型 | 内存 | 运行条件 | 审批 | 结论 |
|---|---|---:|---|---|---|
| **T0 常驻** | 唤醒词、微型分类器、host 侧路由/打分 | <10 MiB | 始终 | 无 | ✅ 常开 |
| **T1 常驻** | MiniLM embedding + 10 K 索引（可选重排 32） | 30–70 MiB | 始终 | 无 | ✅ 常开 |
| **T2 按需** | 1B Q4 @2K（S1） | ≈740 MiB | MemAvailable ≥400 MiB | 无 | ✅ 空闲 10 min 自动卸载 |
| **T3 维护窗口** | 1.5B Q4（S2）/ 1B Q8 / S3 拉满 | 1,010–1,145 MiB | PSI idle + 无 B1/B3 压测 + 02:00–05:00 或手动审批 | **必须** | ⚠️ 只做批处理/短上下文 |
| **T4 不落地** | 3B Q4/Q8、7B、长上下文（>4K）交互 | ≥1.6 GiB | —— | —— | ❌ 云（r5） |
| **云** | >1.5B、多用户、质量敏感、批量重排 | 不占本机 | —— | —— | ✅ r5 网关 |

一句话：**“占满内存但只在空闲/审批时运行”的是 T3（1.5B Q4 / S3）**；T2 是日常；T4 与交互式长上下文一律云。

### 1.9 内存压力下的自动降级

**信号**：`MemAvailable`（每 1 s）、PSI `memory some/full avg10`（若内核启用 `CONFIG_PSI`）、cgroup
`memory.events`（high/max/oom）、以及模型自身 decode tok/s（页缓存被逐出的直接体现）。

| 级别 | 触发（MemAvailable / PSI some avg10） | 动作（按序） | 恢复 |
|---|---|---|---|
| **L0 正常** | ≥400 MiB / <5% | 全开；S2 可跑 | —— |
| **L1 偏紧** | 250–400 / 5–15% | ① 停批处理 ② 释放模型缓存（fadvise）③ RAG 候选 20→10 ④ 停止权重预热 | 连续 60 s 回 L0 |
| **L2 压力** | 150–250 / 15–30% | ⑤ 卸重排 ⑥ ctx 2048→1024 ⑦ batch 256→64 ⑧ threads 4→2 ⑨ 暂停云网关上下文缓存 | 连续 60 s 回 L1 |
| **L3 危险** | <150 / >30% 或 PSI full avg10 >5% | ⑩ 卸载 LLM，只留 embedding+索引（30–60 MiB）⑪ 关闭网关重试/缓存 ⑫ 写 `ai_pressure` 事件 | 连续 120 s 回 L2 |

**OOM 防线（必须与降级同时存在）**

- cgroup v2：AI 放独立组，`memory.max=1340M`、`memory.high=1100M`（先节流）、`memory.swap.max=0`、
  `memory.oom.group=1`（只杀 AI 组，不连带 wpad/内核）。
- `oom_score_adj` 顺序：kernel/wpad −900、netifd/ubus −700、云网关 −500、监控 −300、AI 路由 +400、
  llama.cpp +700、批处理 +900。
- 若内核无 cgroup v2/PSI（OpenWrt 需确认 `CONFIG_PSI`），退化为“进程内看门狗 + `setrlimit(RLIMIT_AS)`”，
  并把 T3 默认关闭。
- **降级的代价**是速度不是可用性：页缓存被逐出后 decode 从 2.3–4.7 掉到 0.5–1 tok/s（eMMC 重读），
  但转发、NPU 侧 AI、云端网关都不受影响——这正是“host AI 与数据面隔离”的价值。

---

## 2. NPU 侧：1 MiB A/B、800 MHz、Hart6 10% 弹性预算

### 2.1 预算与 inf/s

- 单 Hart 中性算力 = 800 MHz / 3.5 cycles/MAC = **228.6 MMAC/s**（保守 100、乐观 400，见 r4 §1.3）。
- 10% 弹性预算 = **80 M cycles/s = 22.86 MMAC/s**；弹性含义：单个 chunk 可以跑满（burst），但**平均值**受 token bucket
  限制，所以“单次时延”和“可持续频率”必须分开算。
- 预算曲线：`MAC/次 ≤ 22.86 M / 频率(Hz)`。

| 单次 MAC | cycles | 单次时延（不被打断） | 10% 下可持续 inf/s | 100% 占用时 inf/s | 20 Hz 占预算 |
|---:|---:|---:|---:|---:|---:|
| 1 K | 3.5 K | **4.4 µs** | **22 857** | 228 571 | 0.09% |
| 10 K | 35 K | **43.8 µs** | **2 286** | 22 857 | 0.87% |
| 100 K | 350 K | **438 µs** | **229** | 2 286 | 8.7% |
| 1 M | 3.5 M | **4.38 ms** | **22.9** | 228.6 | **87.5%** |

- 10% 预算下的最坏响应 = 单次时延 × 10（轮转排队）：1M MAC → **43.8 ms**；100K → 4.4 ms；10K → 0.44 ms；1K → 44 µs。
  对 10–50 ms 级控制，只有 ≤100K MAC 的模型能保证截止时间。

### 2.2 分级重算（A/B/C/D）

A/B 镜像各 512 KiB：单镜像权重 ≤500 K 参数（元数据/量化参数另留 8 KiB）。

| 级 | 新上限（1 MiB A/B，10% 预算） | 典型模型 | 可持续频率 | 放置 |
|---|---|---|---|---|
| **A** | ≤32 KiB 权重、≤100 K MAC、单次 ≤438 µs | GBDT 32 树 3.8 KiB；LR 64 B；MLP 64-32-8 2.25 KiB；HMM；微型自编码器；CM/HLL 4 KiB | 20 Hz–2.3 kHz（取决于 MAC） | 权重在 arena 首页（D$ 常驻），代码=共享内核 + 描述符表 |
| **B** | 32–512 KiB 权重、100 K–5 M MAC | 小型 1D/2D CNN（64–256 KiB）、embedding 表 128×2048=256 KiB、1–4 K 树集成 | **1 Hz–20 Hz**（5 M MAC 时 4.6 inf/s） | arena 流式（cached），chunk 化 |
| **C** | >512 KiB 单镜像（或 >5 M MAC/次且需 ≥1 Hz） | MobileNet、ResNet-18、>1 M 参数、3B LLM | —— | **A53**（§1.6） |
| **D** | —— | LLM、大视觉、视频生成、完整 Transformer、FP32 | —— | 云/不做 |

> 单镜像 1 MiB 变体（无 A/B）可到 ≤1 M 参数、`1M MAC/次`，但失去回滚；本报告建议保留 A/B 512 KiB。

### 2.3 2 GB 能否把 NPU 权重区扩到 8 MiB（host-pinned）

- **容量**：8 MiB = 0.4% of 2 GB，完全可承受；`npu_binary` 已 no-map 预留 10 MiB（`0x84000000..0x84A00000`），
  8 MiB arena（`0x84040000..0x84840000`）落在其中【已核实 DTS】。
- **地址/一致性**：NPU 通过 `(pa&0x3fffffff)|0x80000000` 的 cached alias 访问；跨出 `link.ld` 声明的 2 MiB 窗口的
  实际可达性、以及 host 写后按 64 B 行 invalidate（8 MiB = 131 072 行，约 0.26 M cycles = 0.33 ms@800）**均【待实测】**。
- **性能**：8 MiB 权重流式 = 8 MiB / 1.28 B/cycle = 6.55 M cycles = **8.2 ms@800**；若每字节一次 MAC（1M 参数 = 1 MAC/字节），
  8M MAC 计算 = 28 M cycles = **35 ms**；合计 **43 ms/次**，10% 预算下 **0.23 Hz**。
- **结论**：8 MiB 只让“**更大但更稀疏**”的模型成为可能（例如 0.2–0.5 Hz 的离线异常检测/指纹模型），
  **不改变定位**——算力仍是 228.6 MMAC/s，D$ 只有 8 KiB（8 MiB 权重 100% 冷 miss），也没有 FP32/attention 能力。
- **对 2 GB 内存的影响**：8 MiB 落在 `npu_binary` 已预留的 10 MiB 内，**不额外扣减 Linux 可见内存**（§1.7 的 1,400 MiB
  预算不变）；但若 P1 把权重区扩到 >10 MiB，新增的 no-map 预留会**等量**吃掉 §1.7 的 AI 预算，且必须落在低 1 GiB 窗口内。

---

## 3. 三个 MVP 重评 + 三方决策树

### 3.1 MVP 重评（加入 A53 同模型基线）

| | MVP-1 eMLSR 停滞预测 | MVP-2 扫描/SYN 早期检测 | MVP-3 QoS 尾延迟 → QLimit |
|---|---|---|---|
| 模型 | GBDT 3.8 KiB（≈1 K MAC 比较） | LR 64 B + HLL 4 KiB | 树/4 特征 LR 64 B（≈2 K MAC） |
| NPU 时延/频率 | 4.4 µs @20 Hz（0.09% 预算） | 1.6 µs/打分 @100 Hz（<0.1%） | 0.5 µs/STA @10 Hz（<0.1%） |
| **A53 同模型基线** | 5–15 µs/次，20 Hz → **0.003–0.01% CPU**；读 8 KiB 表 ≈160 KB/s | **特征无法在 A53 侧复现**（1 Mpps 逐包），10 ms 桶拉取 4 KiB 计数器 ≈400 KB/s，但丢弃动作要 mailbox 往返 | 256 STA×2 µs=0.5 ms/拍 → **0.1% CPU**；动作经 MIB 写回，延迟 0.1–1 ms |
| 谁该跑 | **A53 优先**；仅当 B5 证明 host 50 ms worker 在满载下失约，才用 NPU 兜底 | **NPU 唯一可行**（特征与动作都在 Hart5 数据面） | **A53 够用**；p99 抖动敏感时用 NPU（<10 µs 确定性） |
| 2 GB 内存影响 | 可忽略（KB 级） | 可忽略（KB 级） | 可忽略 |
| 本地 RAG/LLM 对照 | 无关 | 无关 | 无关（但若有人想“用 LLM 解释丢包”，那属于 A53/云，且会抢 CPU） |

### 3.2 三方决策树（A53 本地 / NPU 旁路 / 云）

```
输入：单次 MAC、调用频率、截止时间、特征位置、动作位置、模型大小、是否多用户/长上下文
G0 模型 >1.5B Q4 或 >1.5 GiB 或 需要长上下文交互/多用户 → 云（r5 网关）
G1 特征已在 NPU SRAM 且 动作必须在 NPU（ACL/队列/丢包）且 单次 ≤100 K MAC → NPU（Hart6 10% 或 P2 内联 Hart5）
G2 调用 ≥1 kHz 或 截止时间 <100 µs 或 CPU 饱和/DFS 时仍需在线 → NPU（即使 MAC 很小：A53 的瓶颈是每次 10–100 µs 软件开销）
G3 10 Hz–1 kHz、单次 ≤5 M MAC、模型 ≤1.5B Q4、可接受 Linux 调度抖动 → A53（过准入闸：cpu.max ≤50%、
   memory.max ≤1.3 GiB、避开 CPU0 与 Wi-Fi IRQ 核、PSI 触发暂停）
G4 检索/embedding/重排/唤醒词/STT → A53（重排放云）
G5 生成式交互 → 云；生成式批处理（短上下文、非交互）→ A53 夜间窗口
```

**阈值速查**：NPU 适合“**≤100 K MAC + ≥1 kHz 或 必须内联**”；A53 适合“**10 Hz–1 kHz + ≤5 M MAC**”；
云适合“**>1.5B Q4 或 需要交互式预填**”。三者按此分层，不要用“算力多少 TOPS”来选。

### 3.3 何时直接用 A53 本地模型

- 需要语义能力（分类、抽取、改写、问答）且输入 ≤512 token、可等 30–120 s：A53 + 1B Q4；
- 需要向量检索/重排/语音命令：A53；
- 需要“离线可用、不出网”：A53（但接受 1–3 tok/s）。

### 3.4 何时用 NPU 微型旁路

- 决策必须在包路径内、或 CPU 已饱和/睡眠、或要求 <100 µs 确定性；
- 特征本来就在 `type 41`/eMLSR/`TLM_LANE`/MIB 里（零拷贝）；
- 模型 ≤100 K MAC（A 级）——超过就该问“为什么要放在数据面”。

### 3.5 何时上云

- >1.5B Q4、权重 >1.5 GiB、长上下文、多用户、需要质量与工具调用；
- 或“本地预填时间 > 用户可接受首字延迟”（1K 上下文 >100 s 即属于此类）。

---

## 4. 五条新结论、三个新增工作、三个反例

### 4.1 五条新结论

1. **A53 才是本机 AI 主算力**：4×1.35 GHz NEON ≈ **10.8–21.6 GMAC/s**，是 NPU 10% 预算（22.86 MMAC/s）的 **470–870 倍**；
   即便只给 1% CPU，仍有 0.11–0.22 GMAC/s，是 NPU 的 **5–10 倍**。NPU 的 AI 吞吐故事在 2 GB/1.35 GHz 配置下彻底不成立。
2. **2 GB 的真实上限是 1.5B Q4，AI 预算只有 ≈1.40 GiB**：低 1 GiB 已被 182 MiB pinned（`npu_pkt` 44 + `npu_txpkt` 64
   是大头）；S1（1B+RAG）≈740 MiB 日常、S2（1.5B+RAG）≈1,010 MiB 需准入、S3 拉满 ≈1,145 MiB 仅维护窗口；
   3B Q4（1.64–1.85 GiB）算术上不成立、Q8 只到 1B。**“拉满”的正确目标是 MemAvailable 250–350 MiB，不是 0。**
3. **本地 LLM 的瓶颈是预填而非生成**：1B Q4 预填 5–10 tok/s，1K 上下文 **102–205 s**；因此本地 RAG 只能“检索本地、
   生成上云/夜间批处理”，交互式不可行。
4. **NPU 的预算线是 `MAC/次 ≤ 22.86 M / 频率`**：1K MAC 可到 22.9 kHz、1M MAC 只有 22.9 Hz；10% 预算下最坏响应是
   单次时延的 10 倍（1M → 43.8 ms）。
5. **NPU 唯一不可替代的价值是确定性/零唤醒/数据面内联**：A53 在 1M MAC 上比 NPU 快 **47–95 倍**、CPU 只占 0.09%，
   所以“省 CPU”不再是理由；MVP-2（扫描检测）是 A53 无法替代的，MVP-1/3 应以 A53 为基线、NPU 作兜底。

### 4.2 三个新增可落地工作

1. **A53 基线 harness + 资源准入闸 + 内存压力 governor**：同一模型（GBDT/LR/1B Q4/MiniLM）在 A53 上跑，测
   prefill/decode、RSS、CPU%、MemAvailable/PSI 曲线、页缓存逐出后的掉速，以及对 B1/B3 p99 的影响；实现 §1.9 的
   L0–L3 降级状态机（cgroup v2 `cpu.max`/`memory.max`/`oom.group`、`oom_score_adj`、亲和性避开 CPU0 与 Wi-Fi IRQ 核、
   PSI 触发暂停、空闲 `fadvise(DONTNEED)`）。产出“A53 白名单”与“禁止在数据面时段运行”的时间窗。
2. **NPU 1 MiB A/B + 8 MiB P1 实测**：双镜像装载/回滚时间（目标 <25 ms）、cached/uncached 带宽、跨 2 MiB 窗口的
   8 MiB 访问、与 `npu_binary` 10 MiB 预留及 Linux 内存压力的交互；给出 8 MiB 是否值得的判据（≥0.2 Hz 才做）。
3. **三方 AI 路由层 `xr-ai-router`**：一个 host 守护进程，按 §3.2 的阈值为每类任务选择 NPU/A53/云，输出到
   `debugfs ai/route` 与 UCI（可灰度、可回滚、可整层关闭）；与 r5 的云端闸门共用同一个预算/审计接口。

### 4.3 三个反例（必须写进验收清单）

- **A1 “2 GB 跑 3B LLM”**：3B Q4 权重 1.57–1.78 GiB + KV 70 MiB + 运行时 100–160 = **1.73–2.00 GiB**，而 AI 预算只有
  **≈1.40 GiB**（182 MiB 已 pinned、160 MiB 页缓存下限、180–240 MiB 内核基线），缺口 0.33–0.60 GiB；即使 Q3 也要
  1.29–1.47 GiB + 运行时 → 99–116%，同样越界。叠加预填 1.8–3.6 tok/s（1K 上下文 5–10 分钟），以及 mmap 到 eMMC 时
  每 token 顺序读 1.7 GB（100 MB/s 级 eMMC → 17 s/token）。**结论：不可用，不是“慢”，是“假死”。**
- **A2 “本地 LLM 不占 CPU 0”**：llama.cpp 默认 `-t 4` 会占满 4 核，softirq/NAPI、mt76 TX、PPE 异常处理被推迟，
  B1 的 ARM CPU 指标与 B3 p99 直接崩；S2/S3 的 1.0–1.15 GiB RSS 还会触发页回收，挤掉 wpad/驱动缓存并可能 OOM。
  **必须**：`-t 2`、`cpu.max 50%`、避开 IRQ 核、只在 PSI idle 且无 B1/B3 压测时运行——否则“本地 AI”就是“本地故障”。
- **A3 “NPU 权重扩到 8 MiB 就能跑大模型”**：算力仍是 228.6 MMAC/s，8M MAC 单次 35 ms；要 20 Hz 需 160 MMAC/s，
  是 10% 预算的 **7 倍**；且 D$ 8 KiB 对 8 MiB 权重 100% 冷 miss、无 FP32/attention。**容量不是瓶颈，算力与缓存才是。**

---

## 5. 待实测与参考

### 5.1 待实测（按影响排序）

1. **DRAM 有效带宽与位宽**：决定 1B/1.5B Q4 的 decode 是 2.3 还是 4.7 tok/s（§1.4 的 1.5–3 GB/s 是假设）。
2. **A53 持续频率与热**：1.35 GHz 是否可持续（stock 1.2），以及 4 核满载时是否降频；影响所有 host 数字 ±11%。
3. **OpenWrt 基线 RSS 与 page cache 下限**：决定 3B Q3 的边界（当前判断：加运行时 101–119%，不成立）。
4. **cgroup v2 / PSI / 亲和性支持**：OpenWrt 7.4 内核是否启用 `CONFIG_PSI`、cgroup cpu/memory 控制器；不成立则 A53 LLM 无法准入。
5. **NPU 8 MiB 跨 2 MiB 窗口访问与一致性**（§2.3）；**1 MiB A/B 换镜像 <25 ms** 的实测。
6. **eMMC/UBI 顺序读带宽**（mmap 回退路径的生死线）。
7. **`npu_pkt`/`npu_txpkt` 在目标板上的实际预留**：若板级 DTS 未启用 Wi-Fi offload，110 MiB 可回到 AI 预算（+8%）。
8. **llama.cpp mmap 权重在 2 GB 上的真实行为**：页缓存逐出后的 decode 掉速曲线与 eMMC 重读带宽。

### 5.2 参考

- r4：`docs/npu-moonshot/refactor-v2/reports/r4-local-ai.md`（NPU c/MAC、缓存、权重带宽推导）
- r5：`docs/npu-moonshot/refactor-v2/reports/r5-cloud-ai.md`（云端网关的 CPU/内存预算与安全边界）
- DTS：`target/linux/airoha/dts/an7581.dtsi:33-80`（no-map：ATF 2、`npu_binary` 10、`npu_dma` 12、QDMA 48、ramoops 0.06 MiB）、
  `:175-283`（CPU OPP 到 1.4 GHz turbo）；`target/linux/airoha/dts/an7581-npu-wlan.dtsi:9-28`（`npu_pkt` 44 + `npu_txpkt` 64 +
  `npu_ba` 2 + `npu_txbufid` 0.03 MiB）——两者合计 **182 MiB** 低 1 GiB pinned。
- 公开基准：Pi4/Pi5 LLM tok/s 与内存现实 <https://chipradar.io/blog/sbc-for-local-ai-assistant>；
  Pi4 实测 memcpy ≈1.7 GB/s <https://www.ijcaonline.org/archives/volume186/number78/papakyriakou-2025-ijca-924687.pdf>；
  A53 1.33 GHz + DDR4 理论 9.6 GB/s <https://ieeexplore.ieee.org/ielx8/8782664/10834807/11159158.pdf>；
  GGUF 量化 bit/权重（Q4_K_M 4.5、Q8_0 8.0、Q3_K_M 3.5）见上述 notebook 链接。
