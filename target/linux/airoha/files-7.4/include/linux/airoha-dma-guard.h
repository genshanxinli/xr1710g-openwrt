/* SPDX-License-Identifier: GPL-2.0 */
/*
 * Airoha AN7581 low-memory (<0xc0000000) DMA lifeline and <4 KiB bus-yield guard.
 *
 * Dual-mode header-only static inline contract for both Linux 7.4 kernel
 * consumers (__KERNEL__) and host unit tests (!__KERNEL__).
 *
 * Alignment:
 *   - HL-08: dma-coherent is permanently disabled on XR1710G/AN7581.
 *   - REJ-CANON-029: cacheable DDR copies <4 KiB MUST fall back to CPU NEON memcpy.
 *   - S4-05 EMI 540M contention: yield when L2-hot, EMI-congested, or panic/atomic.
 *   - Lowmem invariant: host generic DMA offload delta below 0xc0000000 is 0 B.
 *   - Protected ranges: ramoops@86ff0000 and NPU private DRAM + 0x44xx_xxxx aliases.
 */

#ifndef _LINUX_AIROHA_DMA_GUARD_H
#define _LINUX_AIROHA_DMA_GUARD_H

#ifdef __KERNEL__
#include <linux/limits.h>
#include <linux/stddef.h>
#include <linux/types.h>
#define AN7581_DMA_U64_MAX ((u64)U64_MAX)
typedef u64 an7581_phys_u64_t;
#else
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#define AN7581_DMA_U64_MAX ((uint64_t)UINT64_MAX)
typedef uint64_t an7581_phys_u64_t;
#endif

/* Copy size gates (S3-10 §2.2, REJ-CANON-029). */
#define AN7581_DMA_MIN_COPY_BYTES		4096U
#define AN7581_DMA_RECOMMENDED_BYTES		16384U
#define AN7581_GDMA_MAX_COPY_BYTES		0xFFFFU
#define AN7581_HSDMA_MAX_COPY_BYTES		0x3F80U

/* Physical DRAM and Host high-memory floor (INV-08..10, gate.rs:82-112). */
#define AN7581_DRAM_PHYS_BASE			0x40000000ULL
#define AN7581_HOST_HIGHMEM_BASE		0xC0000000ULL

/* Protected reserved/private physical windows [start, end). */
#define AN7581_RAMOOPS_PHYS_START		0x86FF0000ULL
#define AN7581_RAMOOPS_PHYS_END			0x87000000ULL

#define AN7581_NPU_PRIV_FW_START		0x84000000ULL
#define AN7581_NPU_PRIV_FW_END			0x84040000ULL
#define AN7581_NPU_PRIV_FW_ALIAS_START		0x44000000ULL
#define AN7581_NPU_PRIV_FW_ALIAS_END		0x44040000ULL

#define AN7581_NPU_PRIV_CTL_START		0x84140000ULL
#define AN7581_NPU_PRIV_CTL_END			0x84200000ULL
#define AN7581_NPU_PRIV_CTL_ALIAS_START		0x44140000ULL
#define AN7581_NPU_PRIV_CTL_ALIAS_END		0x44200000ULL

/**
 * an7581_phys_range_overlaps - Overflow-safe half-open overlap check.
 *
 * Returns true (fail-closed) when @len == 0, @lo >= @hi, or @start + @len
 * overflows 64 bits; otherwise returns true iff [start, start + len) overlaps
 * [lo, hi).
 */
static inline bool an7581_phys_range_overlaps(an7581_phys_u64_t start,
					      size_t len,
					      an7581_phys_u64_t lo,
					      an7581_phys_u64_t hi)
{
	an7581_phys_u64_t len64 = (an7581_phys_u64_t)len;
	an7581_phys_u64_t end;

	if (len64 == 0 || lo >= hi)
		return true;
	if (start > AN7581_DMA_U64_MAX - len64)
		return true;

	end = start + len64;
	return start < hi && end > lo;
}

/**
 * an7581_dma_range_forbidden - Check whether [addr, addr + len) is forbidden.
 *
 * Rejects zero-length ranges, 64-bit wraparound, addresses below DRAM base
 * (0x4000_0000), ramoops@86ff0000, and NPU private DRAM ranges along with
 * their uncached 0x44xx_xxxx aliases.
 */
static inline bool an7581_dma_range_forbidden(an7581_phys_u64_t addr,
					      size_t len)
{
	an7581_phys_u64_t len64 = (an7581_phys_u64_t)len;

	if (len64 == 0 || addr > AN7581_DMA_U64_MAX - len64)
		return true;
	if (addr < AN7581_DRAM_PHYS_BASE)
		return true;
	if (an7581_phys_range_overlaps(addr, len,
				       AN7581_RAMOOPS_PHYS_START,
				       AN7581_RAMOOPS_PHYS_END))
		return true;
	if (an7581_phys_range_overlaps(addr, len,
				       AN7581_NPU_PRIV_FW_START,
				       AN7581_NPU_PRIV_FW_END))
		return true;
	if (an7581_phys_range_overlaps(addr, len,
				       AN7581_NPU_PRIV_FW_ALIAS_START,
				       AN7581_NPU_PRIV_FW_ALIAS_END))
		return true;
	if (an7581_phys_range_overlaps(addr, len,
				       AN7581_NPU_PRIV_CTL_START,
				       AN7581_NPU_PRIV_CTL_END))
		return true;
	if (an7581_phys_range_overlaps(addr, len,
				       AN7581_NPU_PRIV_CTL_ALIAS_START,
				       AN7581_NPU_PRIV_CTL_ALIAS_END))
		return true;

	return false;
}

/**
 * an7581_dma_copy_allowed - Fail-closed gate for AN7581 GDMA/HSDMA offload.
 *
 * Returns true only when the copy size, alignment, execution context, cache
 * temperature, EMI contention state, and both physical address ranges are safe.
 */
static inline bool an7581_dma_copy_allowed(an7581_phys_u64_t src,
					   an7581_phys_u64_t dst,
					   size_t len,
					   size_t max_bytes,
					   size_t align,
					   bool is_cacheable,
					   bool is_hot_l2,
					   bool emi_congested,
					   bool in_panic_or_atomic)
{
	an7581_phys_u64_t len64 = (an7581_phys_u64_t)len;

	if (len == 0 || max_bytes == 0 || len > max_bytes)
		return false;
	if (src > AN7581_DMA_U64_MAX - len64 ||
	    dst > AN7581_DMA_U64_MAX - len64)
		return false;
	if (align > 1) {
		if ((align & (align - 1)) != 0)
			return false;
		if (((src | dst) & (an7581_phys_u64_t)(align - 1)) != 0)
			return false;
	}
	if (in_panic_or_atomic)
		return false;
	if (is_cacheable && len < AN7581_DMA_MIN_COPY_BYTES)
		return false;
	if (is_hot_l2 || emi_congested)
		return false;
	if (an7581_dma_range_forbidden(src, len) ||
	    an7581_dma_range_forbidden(dst, len))
		return false;

	return true;
}

/**
 * an7581_dma_host_copy_allowed - Host Linux offload gate enforcing >= 0xc0000000.
 *
 * Guarantees lowmem (<0xc0000000) DMA offload delta remains strictly 0 B on
 * top of an7581_dma_copy_allowed().
 */
static inline bool an7581_dma_host_copy_allowed(an7581_phys_u64_t src,
						an7581_phys_u64_t dst,
						size_t len,
						size_t max_bytes,
						size_t align,
						bool is_cacheable,
						bool is_hot_l2,
						bool emi_congested,
						bool in_panic_or_atomic)
{
	if (src < AN7581_HOST_HIGHMEM_BASE || dst < AN7581_HOST_HIGHMEM_BASE)
		return false;

	return an7581_dma_copy_allowed(src, dst, len, max_bytes, align,
				       is_cacheable, is_hot_l2, emi_congested,
				       in_panic_or_atomic);
}

#endif /* _LINUX_AIROHA_DMA_GUARD_H */
