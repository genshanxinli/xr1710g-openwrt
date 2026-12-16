/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * Kernel-mode <stdint.h> compatibility shim for including userspace/kernel
 * shared ABI headers (zeroos-npu-rs/generated/airoha_npu_abi_gen.h) under
 * -D__KERNEL__ without clashing with <linux/types.h>'s intptr_t/uintptr_t.
 */
#ifndef XR1710G_KERNEL_COMPAT_STDINT_H
#define XR1710G_KERNEL_COMPAT_STDINT_H

#ifdef __KERNEL__
#include <linux/types.h>
#else
#include_next <stdint.h>
#endif

#endif /* XR1710G_KERNEL_COMPAT_STDINT_H */
