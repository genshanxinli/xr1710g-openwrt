#ifndef _KCOMPAT_ATOMIC_H
#define _KCOMPAT_ATOMIC_H
#include <errno.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#ifndef NPU_TYPES_H
typedef uint8_t u8;
typedef uint16_t u16;
typedef uint32_t u32;
typedef unsigned long long u64;
typedef int32_t s32;
#endif
typedef uint32_t __le32;
typedef uint64_t __le64;
typedef uint64_t dma_addr_t;
typedef unsigned int gfp_t;
typedef struct { int counter; } atomic_t;
struct device;
struct sk_buff;
struct net_device;
struct regmap;
struct rhash_head;
#define __packed __attribute__((__packed__))
#define IS_BUILTIN(x) 0
#define IS_MODULE(x) 0
#endif
