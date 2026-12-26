/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef _XR_FLOWSENSE_OUTPUT_H
#define _XR_FLOWSENSE_OUTPUT_H

#include <stdbool.h>
#include <stddef.h>

#include "xr1710g_flow_event.h"

#define XR_FLOWSENSE_RUN_DIR		"/var/run/flowsense-ringbuf"
#define XR_FLOWSENSE_LOG_NAME		"events.ndjson"
#define XR_FLOWSENSE_SOCKET_NAME	"flow.sock"

/* Default bounded ring-log budget: 4 files x 1 MiB = at most 4 MiB. */
#define XR_FLOWSENSE_DEFAULT_MAX_LOG_BYTES	(1024U * 1024U)
#define XR_FLOWSENSE_DEFAULT_MAX_LOG_FILES	4U

#define XR_FLOWSENSE_MAX_SOCKET_CLIENTS		8
#define XR_FLOWSENSE_JSON_MAX			2048
#define XR_FLOWSENSE_DEFAULT_PPE_SUMMARY	"/sys/kernel/debug/ppe/summary"

/* CANON-096 (W2-T13): Cortex-A53 64B L1 cacheline alignment (userspace only). */
#ifndef __bpf__
#ifndef XR_CACHELINE_BYTES
#define XR_CACHELINE_BYTES 64
#endif
#ifndef XR_CACHELINE_ALIGNED
#define XR_CACHELINE_ALIGNED __attribute__((aligned(XR_CACHELINE_BYTES)))
#endif
#else
#ifndef XR_CACHELINE_ALIGNED
#define XR_CACHELINE_ALIGNED
#endif
#endif

struct xr_flowsense_config {
	const char *run_dir;
	size_t max_log_bytes;
	unsigned int max_log_files;
	bool no_log;
	const char *ppe_summary_path;
};

struct xr_flowsense_log {
	char path[256];
	int fd;
	size_t max_bytes;
	size_t current_bytes;
	unsigned int max_files;
	bool disabled;
};

struct xr_flowsense_sock {
	char path[256];
	int listen_fd;
	int clients[XR_FLOWSENSE_MAX_SOCKET_CLIENTS];
	unsigned long long client_drops[XR_FLOWSENSE_MAX_SOCKET_CLIENTS];
};

struct xr_flowsense_output {
	struct xr_flowsense_log log;
	struct xr_flowsense_sock sock;
	unsigned long long events;
	unsigned long long anomaly_events;
	unsigned long long log_drops;
	unsigned long long socket_drops;
	char ppe_summary_path[256];
} XR_CACHELINE_ALIGNED;

#ifndef __bpf__
_Static_assert(_Alignof(struct xr_flowsense_output) == XR_CACHELINE_BYTES,
	       "struct xr_flowsense_output must be 64B cacheline-aligned");
_Static_assert(sizeof(struct xr_flowsense_output) % XR_CACHELINE_BYTES == 0,
	       "struct xr_flowsense_output size must be a multiple of 64B");
#endif

/*
 * Open the bounded rotating NDJSON log (unless cfg->no_log is set) and the
 * streaming Unix socket under cfg->run_dir.  The caller owns out and must
 * call xr_flowsense_output_close() to release file descriptors and unlink
 * the socket path.
 */
int xr_flowsense_output_open(struct xr_flowsense_output *out,
			     const struct xr_flowsense_config *cfg);
void xr_flowsense_output_close(struct xr_flowsense_output *out);

/*
 * Return the non-blocking Unix domain listen fd (>= 0) for epoll integration,
 * or -1 if the socket is unavailable.
 */
int xr_flowsense_listen_fd(const struct xr_flowsense_output *out);

/*
 * Accept any pending Unix-socket clients immediately (called from the epoll
 * loop on listen_fd readiness as well as before broadcast).
 */
void xr_flowsense_accept_clients(struct xr_flowsense_output *out);

/*
 * Format one event as a single NDJSON line (including the trailing newline)
 * and append it to the bounded log (if enabled) and all connected stream
 * clients.  Invalid events return -EINVAL and are not published.
 */
int xr_flowsense_publish(struct xr_flowsense_output *out,
			 const struct xr_flow_event *evt);

/*
 * Serialise one event into buf as an NDJSON line.  Returns the number of
 * bytes written (including '\n'), or a negative errno on failure.
 */
int xr_flow_event_to_json(const struct xr_flow_event *evt, char *buf,
			  size_t len);

/*
 * Control-plane-only (do NOT call on per-packet hot paths) reader for
 * sram_util_permille from a read-only PPE summary path (defaulting to
 * XR_FLOWSENSE_DEFAULT_PPE_SUMMARY).
 *
 * xr_flowsense_try_read_ppe_util_permille():
 *   Refuses symlinks (O_NOFOLLOW), non-regular files (!S_ISREG), malformed or
 *   trailing-garbage values, and truncated boundary lines.  Returns 0 on
 *   success (clamped to 0..1000 in *out_permille) or negative -errno on error
 *   so fail-safe callers can distinguish read errors from 0 permille.
 *
 * xr_flowsense_read_ppe_util_permille():
 *   Fail-Open convenience wrapper returning 0 when unavailable or unparseable
 *   (blackhole entries remain hard-capped at XR_IMMUNE_MAX_BLACKHOLE_ENTRIES).
 */
int xr_flowsense_try_read_ppe_util_permille(const char *path,
					    unsigned int *out_permille);
unsigned int xr_flowsense_read_ppe_util_permille(const char *path);

/* Testing helper: close the listening socket and all connected clients. */
void xr_flowsense_output_close_socket(struct xr_flowsense_output *out);

#endif /* _XR_FLOWSENSE_OUTPUT_H */
