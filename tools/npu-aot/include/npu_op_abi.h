/* SPDX-License-Identifier: GPL-2.0-or-later */
/*
 * AN7581 NPU AOT operator / Mini-eBPF ABI v2 (shared firmware + host tool).
 *
 * All fields are little-endian, packed and statically sized.  This header is
 * the single source of truth for tools/npu-aot; Python mirrors it in
 * npu_aot/abi.py and the unittest suite cross-checks every offset/size.
 */
#ifndef NPU_OP_ABI_H
#define NPU_OP_ABI_H

#include <stddef.h>
#include <stdint.h>

#if defined(__GNUC__) || defined(__clang__)
#define OP_PACKED __attribute__((packed))
#else
#define OP_PACKED
#endif

#if defined(__cplusplus)
#define OP_STATIC_ASSERT(cond, msg) static_assert(cond, msg)
#else
#define OP_STATIC_ASSERT(cond, msg) _Static_assert(cond, msg)
#endif

/* ------------------------------------------------------------------------- */
/* Magic numbers and versions                                                */
/* ------------------------------------------------------------------------- */
#define OP_SLOT_MAGIC          0x3241504Fu /* "OPA2" */
#define OP_VERIFY_MAGIC        0x4656504Fu /* "OPVF" */
#define OPX2_MAGIC             0x3258504Fu /* "OPX2" */
#define OP_MAIL_REQ_MAGIC      0x5152504Fu /* "OPRQ" */
#define OP_MBOX_MAGIC          0x424D504Fu /* "OPMB" */
#define OP_CTRL_MAGIC          0x5443504Fu /* "OPCT" */
#define OP_RESULT_MAGIC        0x5352504Fu /* "OPRS" */
#define OP_WORK_MAGIC          0x4B57504Fu /* "OPWK" */
#define OP_IMG_MAGIC           0x55504E41u /* "ANPU" */
#define OP_GUARD_CANARY        0xA5u

#ifndef LIBRANPU_ABI_MAJOR
#define LIBRANPU_ABI_MAJOR     2u
#endif
#ifndef LIBRANPU_ABI_MINOR
#define LIBRANPU_ABI_MINOR     12u
#endif
#define OP_ABI_MAJOR           2u
#define OP_ABI_MINOR           12u
#define OP_SLOT_HDR_VERSION    1u
#define OP_SLOT_HDR_SIZE       128u
#define OP_VERIFIER_PROFILE    0x00010001u /* Mini-eBPF profile 1.1 */

/* ------------------------------------------------------------------------- */
/* Limits                                                                    */
/* ------------------------------------------------------------------------- */
#define OP_DEFAULT_MAX_CYCLES  8000u
#define OP_MAX_CYCLES          120000u
#define OP_MAX_INSNS           1024u
#define OP_MAX_FRAME_INSNS     4096u
#define OP_MAX_LOOP_DEPTH      4u
#define OP_MAX_LOOP_ITERS      256u
#define OP_MAX_STACK           512u
#define OP_PKT_CAP             256u

/* ------------------------------------------------------------------------- */
/* Memory map                                                                */
/* ------------------------------------------------------------------------- */
#define OP_SLOT_BASE           0x84180000u
#define OP_SLOT_COUNT          4u
#define OP_SLOT_SIZE           0x8000u
#define OP_SLOT_END            (OP_SLOT_BASE + (OP_SLOT_COUNT * OP_SLOT_SIZE))
#define OP_SLOT_UNCACHED_BASE  0x44180000u

#define OP_SCRATCH_BASE        0x3E904000u
#define OP_SCRATCH_SIZE        0x2000u
#define OP_SCRATCH_END         (OP_SCRATCH_BASE + OP_SCRATCH_SIZE)
#define OP_SCRATCH_HOST_BASE   0x1E904000u
#define OP_NDBG_BASE           0x3E906800u
#define OP_STACK_TOP           0x3E905400u
#define OP_CTX_ADDR            0x3E904100u
#define OP_STACK_BASE          0x3E904400u
#define OP_CTX_SIZE            0x140u

#define OP_SLOT_HDR_OFF        0x0000u
#define OP_SLOT_CERT_OFF       0x0080u
#define OP_SLOT_CODE_OFF       0x0100u
#define OP_SLOT_ENTRY_OFF      0x0100u
#define OP_SLOT_CODE_MAX       0x6F00u
#define OP_SLOT_RODATA_OFF     0x7000u
#define OP_SLOT_RODATA_MAX     0x1000u
#define OP_SLOT_CRC_OFF        0x007Cu

#define OP_CTRL_OFF            0x0000u
#define OP_MBOX_OFF            0x0040u
#define OP_SLOT_OFF            0x0080u
#define OP_CTX_OFF             0x0100u
#define OP_RESULT_OFF          0x0240u
#define OP_TRAP_OFF            0x0280u
#define OP_PAD0_OFF            0x02C0u
#define OP_SAVE_OFF            0x0300u
#define OP_STACK_OFF           0x0400u
#define OP_EVT_OFF             0x1400u
#define OP_WORK_OFF            0x1600u
#define OP_MARK_OFF            0x1A00u
#define OP_GUARD_OFF           0x1E00u

#define OP_CTRL_SIZE           64u
#define OP_MBOX_SIZE           64u
#define OP_SLOT_META_SIZE      32u
#define OP_RESULT_SIZE         64u
#define OP_SAVE_SIZE           256u
#define OP_STACK_SIZE          0x1000u
#define OP_EVT_SIZE            512u
#define OP_WORK_SIZE           1024u
#define OP_MARK_SIZE           1024u
#define OP_GUARD_SIZE          512u

/* ------------------------------------------------------------------------- */
/* Slot flags, actions, abort reasons                                        */
/* ------------------------------------------------------------------------- */
#define OP_SLOT_FLAG_REQUIRE_HART6  (1u << 0)
#define OP_SLOT_FLAG_FALLBACK_OK    (1u << 1)
#define OP_SLOT_FLAG_MASK           (OP_SLOT_FLAG_REQUIRE_HART6 | OP_SLOT_FLAG_FALLBACK_OK)

#define OP_ACTION_CLASS(a)          ((uint32_t)(a) >> 28)
#define OP_ACTION_ARG(a)            ((uint32_t)(a) & 0x0FFFFFFFu)
#define OP_ACTION_DROP              0x00000000u
#define OP_ACTION_PASS              0x10000000u
#define OP_ACTION_REDIRECT(port, flags) \
    (((uint32_t)2u << 28) | ((((uint32_t)(flags)) & 0xFFu) << 8) | \
     (((uint32_t)(port)) & 0xFFu))
#define OP_ACTION_MARK(mark) \
    (((uint32_t)3u << 28) | (((uint32_t)(mark)) & 0xFFFFu))
#define OP_RET_ABORT_BASE           0xF0000000u
#define OP_ACTION_FALLBACK(reason) \
    (OP_RET_ABORT_BASE | (((uint32_t)(reason)) & 0x0FFFFFFFu))

#define OP_ABORT_TIMEOUT            1u
#define OP_ABORT_FAULT              2u
#define OP_ABORT_BOUNDS             3u
#define OP_ABORT_STACK              4u
#define OP_ABORT_INVALID_ACTION     5u
#define OP_ABORT_NO_PROGRAM         6u
#define OP_ABORT_INTERNAL           7u

#define OPX2_EXT_VERSION            1u
#define OPX2_FLAG_SLOTS             (1u << 0)
#define OPX2_FLAG_HART6             (1u << 1)
#define OPX2_FLAG_WATCHDOG          (1u << 2)
#define OPX2_FLAG_FALLBACK          (1u << 3)
#define OPX2_FLAG_MAILBOX_Q6        (1u << 4)
#define OPX2_FLAG_MASK              0x1Fu

#define OP_SLOT_STATE_EMPTY         0u
#define OP_SLOT_STATE_READY         1u
#define OP_SLOT_STATE_ACTIVE        2u
#define OP_SLOT_STATE_STANDBY       3u
#define OP_SLOT_STATE_FAILED        4u

#define OP_CTRL_STATE_DISABLED      0u
#define OP_CTRL_STATE_IDLE          1u
#define OP_CTRL_STATE_BUSY          2u
#define OP_CTRL_STATE_FAULT         3u
#define OP_CTRL_STATE_UNSUPPORTED   4u

#define OP_CMD_STATUS               0u
#define OP_CMD_LOAD                 1u
#define OP_CMD_UNLOAD               2u
#define OP_CMD_SWAP                 3u
#define OP_CMD_ROLLBACK             4u
#define OP_CMD_ENABLE               5u
#define OP_CMD_DISABLE              6u
#define OP_CMD_CLEAR_FAULT          7u

/* ------------------------------------------------------------------------- */
/* Slot header (0x0000..0x007f, 128 B)                                       */
/* ------------------------------------------------------------------------- */
struct op_slot_hdr {
    uint32_t magic;             /* OP_SLOT_MAGIC */
    uint8_t  hdr_version;       /* 1 */
    uint8_t  flags;             /* slot flags */
    uint16_t hdr_size;          /* 128 */
    uint16_t abi_major;         /* 2 */
    uint16_t abi_minor;         /* 12 */
    uint32_t program_id;
    uint32_t generation;
    uint32_t fw_version_min;    /* major<<16|minor<<8|patch, 0 = any */
    uint32_t code_offset;       /* 0x100 */
    uint32_t code_size;         /* 4-byte aligned, <= 0x6f00 */
    uint32_t rodata_offset;     /* 0x7000 */
    uint32_t rodata_size;       /* 4-byte aligned, <= 0x1000 */
    uint32_t entry_offset;      /* 0x100 in v1 */
    uint32_t max_cycles;        /* 1..120000 */
    uint32_t max_stack;         /* <= 512, equals cert */
    uint32_t verifier_profile;  /* 0x00010001 */
    uint8_t  build_id[20];
    uint32_t rsv[12];
    uint32_t crc32;             /* bytes [0,0x7c) + [0x80,0x8000) */
} OP_PACKED;

/* ------------------------------------------------------------------------- */
/* AOT verification certificate (0x0080..0x00ff, 128 B)                      */
/* ------------------------------------------------------------------------- */
struct op_verify_cert {
    uint32_t magic;             /* OP_VERIFY_MAGIC */
    uint32_t profile;           /* 0x00010001 */
    uint32_t insn_count;
    uint32_t loop_depth;
    uint32_t max_pkt_read;
    uint32_t max_stack;
    uint32_t max_cycles;
    uint32_t code_size;
    uint8_t  digest[32];        /* SHA-256 of RV32 code bytes */
    uint32_t rsv[16];
} OP_PACKED;

/* ------------------------------------------------------------------------- */
/* ABI v2 full image header mirror (LibrANPU, 128 B)                         */
/* ------------------------------------------------------------------------- */
struct op_img_sect {
    uint32_t offset;
    uint32_t size;
    uint32_t load;
} OP_PACKED;

struct op_abi_v2_img_hdr {
    uint32_t magic;
    uint8_t  hdr_version;
    uint8_t  harts;
    uint16_t hdr_size;
    uint16_t soc;
    uint16_t rsv0;
    uint32_t fw_version;
    uint16_t abi_major;
    uint16_t abi_minor;
    uint8_t  build_id[20];
    struct op_img_sect code;
    struct op_img_sect data;
    uint32_t entry;
    uint32_t dram_size;
    uint32_t cluster_size;
    uint32_t dbg_offset;
    uint32_t services;
    uint32_t wlan_backends;
    uint32_t wlan_features;
    uint32_t rsv1[8];
    uint32_t crc32;             /* bytes [0,0x7c) + all sections */
} OP_PACKED;

struct op_abi_v2_ext {
    uint32_t magic;             /* OPX2_MAGIC */
    uint32_t info;              /* version | flags<<8 */
    uint32_t slot_base;
    uint32_t slot_count_size;   /* count | size_kb<<8 */
    uint32_t scratch_base;
    uint32_t scratch_size;
    uint32_t mailbox;           /* hart | queue<<8 | func<<16 | flags<<24 */
    uint32_t default_max_cycles;
} OP_PACKED;

/* ------------------------------------------------------------------------- */
/* Packet context (0x0100 in OP_SCRATCH, 0x140 B)                            */
/* ------------------------------------------------------------------------- */
struct op_pkt_ctx {
    uint32_t pkt_len;
    uint32_t cap_len;
    uint32_t ingress;
    uint32_t reason;
    uint32_t mark;
    uint32_t flags;
    uint32_t ifindex;
    uint32_t queue;
    uint32_t meta[8];
    uint8_t  pkt[256];
} OP_PACKED;

/* ------------------------------------------------------------------------- */
/* Mailbox request / completion / slot metadata / ctrl / result / work       */
/* ------------------------------------------------------------------------- */
struct op_mail_req {
    uint32_t magic;             /* OP_MAIL_REQ_MAGIC */
    uint16_t abi_major;
    uint16_t abi_minor;
    uint32_t cmd;
    uint32_t seq;
    uint32_t slot;
    uint32_t slot_len;
    uint32_t expected_epoch;
    uint32_t budget_cycles;
    uint32_t flags;
    uint32_t rsv[7];
} OP_PACKED;

struct op_mbox {
    uint32_t magic;             /* OP_MBOX_MAGIC */
    uint32_t host_seq;
    uint32_t cmd;
    uint32_t slot;
    uint32_t slot_len;
    uint32_t expected_epoch;
    uint32_t budget_cycles;
    uint32_t flags;
    uint32_t done_seq;
    uint32_t status;
    uint32_t result;
    uint32_t active_gen;
    uint32_t epoch;
    uint32_t done_cycles;
    uint32_t rsv[2];
} OP_PACKED;

struct op_slot_meta {
    uint32_t state;
    uint32_t generation;
    uint32_t program_id;
    uint32_t code_size;
    uint32_t max_cycles;
    uint32_t flags;
    uint32_t payload_crc32;
    uint32_t reserved;
} OP_PACKED;

struct op_ctrl {
    uint32_t magic;             /* OP_CTRL_MAGIC */
    uint16_t abi_major;
    uint16_t abi_minor;
    uint32_t size;              /* 0x2000 */
    uint32_t state;
    uint32_t active_slot;
    uint32_t standby_slot;
    uint32_t active_generation;
    uint32_t epoch;
    uint32_t caps;
    uint32_t default_budget;
    uint32_t redirect_mask;
    uint32_t timeout_count;
    uint32_t fault_count;
    uint32_t fallback_count;
    uint32_t heartbeat;
    uint32_t last_abort;
} OP_PACKED;

struct op_result {
    uint32_t magic;             /* OP_RESULT_MAGIC */
    uint32_t req_id;
    uint32_t action;
    uint32_t abort_reason;
    uint32_t cycles;
    uint32_t max_cycles;
    uint32_t program_id;
    uint32_t generation;
    uint32_t slot;
    uint32_t mcause;
    uint32_t mepc;
    uint32_t mtval;
    uint32_t rsv[4];
} OP_PACKED;

struct op_work_hdr {
    uint32_t magic;             /* OP_WORK_MAGIC */
    uint32_t head;
    uint32_t tail;
    uint32_t entries;
    uint32_t rsv[12];
} OP_PACKED;

struct op_work {
    /* request half */
    uint32_t req_magic;
    uint32_t req_id;
    uint32_t pkt_addr;
    uint32_t pkt_len;
    uint32_t ingress;
    uint32_t mark;
    uint32_t flags;
    uint32_t req_rsv;
    /* response half */
    uint32_t rsp_magic;
    uint32_t rsp_id;
    uint32_t action;
    uint32_t arg;
    uint32_t abort_reason;
    uint32_t cycles;
    uint32_t program_id;
    uint32_t status;
} OP_PACKED;

/* ------------------------------------------------------------------------- */
/* Small inline helpers                                                      */
/* ------------------------------------------------------------------------- */

/* zlib-compatible incremental CRC32: seed 0, polynomial 0xEDB88320. */
static inline uint32_t op_crc32_update(uint32_t crc, const uint8_t *data, size_t len)
{
    uint32_t c = ~crc;
    size_t i;
    int bit;

    for (i = 0; i < len; i++) {
        c ^= data[i];
        for (bit = 0; bit < 8; bit++)
            c = (c >> 1) ^ ((c & 1u) ? 0xEDB88320u : 0u);
    }
    return ~c;
}

/* Return 1 iff action is syntactically valid and REDIRECT port is allowed. */
static inline uint32_t op_action_is_valid(uint32_t action, uint32_t redirect_mask)
{
    uint32_t cls = action >> 28;
    uint32_t arg = action & 0x0FFFFFFFu;

    switch (cls) {
    case 0:
    case 1:
        return arg == 0u;
    case 2: {
        uint32_t port = arg & 0xFFu;
        if ((arg & ~0xFFu) != 0u)
            return 0u;
        if (port >= 32u)
            return 0u;
        return (redirect_mask >> port) & 1u;
    }
    case 3:
        return (action & 0x0FFF0000u) == 0u;
    default:
        return 0u;
    }
}

/* ------------------------------------------------------------------------- */
/* Static assertions                                                         */
/* ------------------------------------------------------------------------- */
OP_STATIC_ASSERT(sizeof(struct op_slot_hdr) == 128, "op_slot_hdr size");
OP_STATIC_ASSERT(offsetof(struct op_slot_hdr, magic) == 0x00, "slot magic");
OP_STATIC_ASSERT(offsetof(struct op_slot_hdr, hdr_version) == 0x04, "slot version");
OP_STATIC_ASSERT(offsetof(struct op_slot_hdr, flags) == 0x05, "slot flags");
OP_STATIC_ASSERT(offsetof(struct op_slot_hdr, hdr_size) == 0x06, "slot hdr_size");
OP_STATIC_ASSERT(offsetof(struct op_slot_hdr, abi_major) == 0x08, "slot abi_major");
OP_STATIC_ASSERT(offsetof(struct op_slot_hdr, abi_minor) == 0x0A, "slot abi_minor");
OP_STATIC_ASSERT(offsetof(struct op_slot_hdr, program_id) == 0x0C, "slot program_id");
OP_STATIC_ASSERT(offsetof(struct op_slot_hdr, generation) == 0x10, "slot generation");
OP_STATIC_ASSERT(offsetof(struct op_slot_hdr, code_offset) == 0x18, "slot code_offset");
OP_STATIC_ASSERT(offsetof(struct op_slot_hdr, code_size) == 0x1C, "slot code_size");
OP_STATIC_ASSERT(offsetof(struct op_slot_hdr, rodata_offset) == 0x20, "slot rodata_offset");
OP_STATIC_ASSERT(offsetof(struct op_slot_hdr, rodata_size) == 0x24, "slot rodata_size");
OP_STATIC_ASSERT(offsetof(struct op_slot_hdr, entry_offset) == 0x28, "slot entry_offset");
OP_STATIC_ASSERT(offsetof(struct op_slot_hdr, max_cycles) == 0x2C, "slot max_cycles");
OP_STATIC_ASSERT(offsetof(struct op_slot_hdr, max_stack) == 0x30, "slot max_stack");
OP_STATIC_ASSERT(offsetof(struct op_slot_hdr, verifier_profile) == 0x34, "slot profile");
OP_STATIC_ASSERT(offsetof(struct op_slot_hdr, build_id) == 0x38, "slot build_id");
OP_STATIC_ASSERT(offsetof(struct op_slot_hdr, rsv) == 0x4C, "slot rsv");
OP_STATIC_ASSERT(offsetof(struct op_slot_hdr, crc32) == 0x7C, "slot crc32");

OP_STATIC_ASSERT(sizeof(struct op_verify_cert) == 128, "op_verify_cert size");
OP_STATIC_ASSERT(offsetof(struct op_verify_cert, digest) == 0x20, "cert digest");
OP_STATIC_ASSERT(offsetof(struct op_verify_cert, rsv) == 0x40, "cert rsv");

OP_STATIC_ASSERT(sizeof(struct op_abi_v2_ext) == 32, "op_abi_v2_ext size");
OP_STATIC_ASSERT(sizeof(struct op_abi_v2_img_hdr) == 128, "abi v2 image hdr size");
OP_STATIC_ASSERT(offsetof(struct op_abi_v2_img_hdr, rsv1) == 0x5C, "abi v2 rsv1");
OP_STATIC_ASSERT(offsetof(struct op_abi_v2_img_hdr, crc32) == 0x7C, "abi v2 crc32");

OP_STATIC_ASSERT(sizeof(struct op_mail_req) == 64, "op_mail_req size");
OP_STATIC_ASSERT(offsetof(struct op_mail_req, flags) == 0x20, "mail_req flags");
OP_STATIC_ASSERT(offsetof(struct op_mail_req, rsv) == 0x24, "mail_req rsv");
OP_STATIC_ASSERT(sizeof(struct op_pkt_ctx) == 0x140, "op_pkt_ctx size");
OP_STATIC_ASSERT(offsetof(struct op_pkt_ctx, meta) == 0x20, "pkt_ctx meta");
OP_STATIC_ASSERT(offsetof(struct op_pkt_ctx, pkt) == 0x40, "pkt_ctx pkt");
OP_STATIC_ASSERT(sizeof(struct op_slot_meta) == 32, "op_slot_meta size");
OP_STATIC_ASSERT(sizeof(struct op_ctrl) == 64, "op_ctrl size");
OP_STATIC_ASSERT(sizeof(struct op_mbox) == 64, "op_mbox size");
OP_STATIC_ASSERT(offsetof(struct op_mbox, done_seq) == 0x20, "op_mbox done_seq");
OP_STATIC_ASSERT(sizeof(struct op_result) == 64, "op_result size");
OP_STATIC_ASSERT(sizeof(struct op_work_hdr) == 64, "op_work_hdr size");
OP_STATIC_ASSERT(sizeof(struct op_work) == 64, "op_work size");

OP_STATIC_ASSERT((OP_CTRL_OFF + OP_CTRL_SIZE) == OP_MBOX_OFF, "scratch ctrl/mbox");
OP_STATIC_ASSERT((OP_MBOX_OFF + OP_MBOX_SIZE) == OP_SLOT_OFF, "scratch mbox/slot");
OP_STATIC_ASSERT((OP_SLOT_OFF + 4u * OP_SLOT_META_SIZE) == OP_CTX_OFF, "scratch slot/ctx");
OP_STATIC_ASSERT((OP_CTX_OFF + OP_CTX_SIZE) == OP_RESULT_OFF, "scratch ctx/result");
OP_STATIC_ASSERT((OP_RESULT_OFF + OP_RESULT_SIZE) == OP_TRAP_OFF, "scratch result/trap");
OP_STATIC_ASSERT((OP_TRAP_OFF + 64u) == OP_PAD0_OFF, "scratch trap/pad0");
OP_STATIC_ASSERT((OP_PAD0_OFF + 64u) == OP_SAVE_OFF, "scratch pad0/save");
OP_STATIC_ASSERT((OP_SAVE_OFF + OP_SAVE_SIZE) == OP_STACK_OFF, "scratch save/stack");
OP_STATIC_ASSERT((OP_STACK_OFF + OP_STACK_SIZE) == OP_EVT_OFF, "scratch stack/evt");
OP_STATIC_ASSERT((OP_EVT_OFF + OP_EVT_SIZE) == OP_WORK_OFF, "scratch evt/work");
OP_STATIC_ASSERT((OP_WORK_OFF + OP_WORK_SIZE) == OP_MARK_OFF, "scratch work/mark");
OP_STATIC_ASSERT((OP_MARK_OFF + OP_MARK_SIZE) == OP_GUARD_OFF, "scratch mark/guard");
OP_STATIC_ASSERT((OP_GUARD_OFF + OP_GUARD_SIZE) == OP_SCRATCH_SIZE, "scratch guard/end");
OP_STATIC_ASSERT(OP_SCRATCH_BASE + OP_SCRATCH_SIZE == OP_SCRATCH_END, "scratch end");
OP_STATIC_ASSERT(OP_SCRATCH_END <= OP_NDBG_BASE, "scratch overlaps NDBG");
OP_STATIC_ASSERT(OP_SCRATCH_BASE + OP_STACK_OFF + OP_STACK_SIZE == OP_STACK_TOP, "stack top");
OP_STATIC_ASSERT(OP_SCRATCH_BASE + OP_CTX_OFF == OP_CTX_ADDR, "ctx addr");
OP_STATIC_ASSERT(OP_SLOT_END == 0x841A0000u, "slot end");
OP_STATIC_ASSERT(OP_SLOT_CODE_MAX <= OP_SLOT_RODATA_OFF - OP_SLOT_CODE_OFF, "code/rodata overlap");
OP_STATIC_ASSERT(OP_SLOT_RODATA_OFF + OP_SLOT_RODATA_MAX == OP_SLOT_SIZE, "rodata end");

#endif /* NPU_OP_ABI_H */
