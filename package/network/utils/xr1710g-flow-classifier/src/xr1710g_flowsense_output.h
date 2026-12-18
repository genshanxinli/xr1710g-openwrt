/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef _XR_FLOWSENSE_OUTPUT_H
#define _XR_FLOWSENSE_OUTPUT_H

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

struct xr_flowsense_config {
	const char *run_dir;
	size_t max_log_bytes;
	unsigned int max_log_files;
};

struct xr_flowsense_log {
	char path[256];
	int fd;
	size_t max_bytes;
	size_t current_bytes;
	unsigned int max_files;
};

struct xr_flowsense_sock {
	char path[256];
	int listen_fd;
	int clients[XR_FLOWSENSE_MAX_SOCKET_CLIENTS];
};

struct xr_flowsense_output {
	struct xr_flowsense_log log;
	struct xr_flowsense_sock sock;
	unsigned long long events;
	unsigned long long log_drops;
	unsigned long long socket_drops;
};

/*
 * Open the bounded rotating NDJSON log and the streaming Unix socket under
 * cfg->run_dir.  The caller owns out and must call xr_flowsense_output_close()
 * to release file descriptors and unlink the socket path.
 */
int xr_flowsense_output_open(struct xr_flowsense_output *out,
			     const struct xr_flowsense_config *cfg);
void xr_flowsense_output_close(struct xr_flowsense_output *out);

/*
 * Format one event as a single NDJSON line (including the trailing newline)
 * and append it to the bounded log and all connected stream clients.  Invalid
 * events return -EINVAL and are not published.
 */
int xr_flowsense_publish(struct xr_flowsense_output *out,
			 const struct xr_flow_event *evt);

/*
 * Serialise one event into buf as an NDJSON line.  Returns the number of
 * bytes written (including '\n'), or a negative errno on failure.
 */
int xr_flow_event_to_json(const struct xr_flow_event *evt, char *buf,
			  size_t len);

/* Testing helper: close one client slot (used by the self-test). */
void xr_flowsense_output_close_socket(struct xr_flowsense_output *out);

#endif /* _XR_FLOWSENSE_OUTPUT_H */
