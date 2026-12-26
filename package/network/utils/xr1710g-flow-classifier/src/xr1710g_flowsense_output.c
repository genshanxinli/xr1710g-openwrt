// SPDX-License-Identifier: GPL-2.0-only
#define _GNU_SOURCE
/*
 * Bounded NDJSON ring-log and Unix-socket streaming output for the
 * xr1710g-flow-classifier FlowSense eBPF consumer.
 *
 * Every RingBuf event is formatted once as an NDJSON line and then:
 *   - appended to <run_dir>/events.ndjson (unless --no-log is set), which
 *     rotates to events.ndjson.1 .. events.ndjson.<max_files-1> so the total
 *     on-disk footprint is bounded by max_log_files * max_log_bytes;
 *   - broadcast to clients connected to <run_dir>/flow.sock (AF_UNIX
 *     SOCK_STREAM).  Transient EAGAIN/EWOULDBLOCK on a client increments
 *     that client's per-client drop counter without disconnecting it; only
 *     fatal errors or partial-line writes close the client.
 */

#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/un.h>
#include <unistd.h>

#include "xr1710g_flowsense_output.h"
#include "xr1710g_microtree.h"

static const char *xr_event_type_name(__u16 event_type)
{
	switch (event_type) {
	case XR_FLOW_EVT_EARLY_8:
		return "early_8";
	case XR_FLOW_EVT_EARLY_16:
		return "early_16";
	case XR_FLOW_EVT_ELEPHANT:
		return "elephant";
	default:
		return "unknown";
	}
}

static const char *xr_proto_name(__u8 proto)
{
	switch (proto) {
	case 6:
		return "tcp";
	case 17:
		return "udp";
	default:
		return "other";
	}
}

static int xr_format_addr(const __be32 *words, __u8 family, char *buf,
			  size_t len)
{
	if (family == 4) {
		if (!inet_ntop(AF_INET, words, buf, (socklen_t)len))
			return -EINVAL;
		return 0;
	}
	if (family == 6) {
		if (!inet_ntop(AF_INET6, words, buf, (socklen_t)len))
			return -EINVAL;
		return 0;
	}
	if (snprintf(buf, len, "?") >= (int)len)
		return -ENOSPC;
	return 0;
}

static int xr_flow_event_to_json_verdict(const struct xr_flow_event *evt,
					 char *buf, size_t len,
					 struct xr_anomaly_verdict *out_anom)
{
	char saddr[INET6_ADDRSTRLEN] = "?";
	char daddr[INET6_ADDRSTRLEN] = "?";
	unsigned long long sample_packets;
	unsigned long long len_mean = 0;
	unsigned long long iat_samples;
	unsigned long long iat_mean = 0;
	unsigned int vlan0 = 0, vlan1 = 0;
	struct xr_anomaly_verdict anom;
	int n;

	if (!evt || !buf || !len)
		return -EINVAL;
	if (evt->magic != XR_FLOW_EVENT_MAGIC ||
	    evt->version != XR_FLOW_EVENT_VERSION)
		return -EINVAL;

	if (xr_format_addr(evt->saddr, evt->family, saddr, sizeof(saddr)) ||
	    xr_format_addr(evt->daddr, evt->family, daddr, sizeof(daddr)))
		return -EINVAL;

	sample_packets = evt->sample_packets ?
				 (unsigned long long)evt->sample_packets :
				 (unsigned long long)evt->packets;
	if (sample_packets)
		len_mean = evt->len_sum / sample_packets;
	iat_samples = sample_packets > 1 ? sample_packets - 1 : 0;
	if (iat_samples)
		iat_mean = evt->iat_sum_ns / iat_samples;
	if (evt->vlan_count >= 1)
		vlan0 = evt->vlan_tci[0];
	if (evt->vlan_count >= 2)
		vlan1 = evt->vlan_tci[1];

	xr_detect_anomaly_fingerprint(evt, &anom);
	if (out_anom)
		*out_anom = anom;

	n = snprintf(buf, len,
		"{\"v\":2,\"type\":\"%s\",\"event_type\":%u,"
		"\"ts_ns\":%llu,\"first_seen_ns\":%llu,\"last_seen_ns\":%llu,"
		"\"family\":%u,\"proto\":%u,\"proto_name\":\"%s\","
		"\"saddr\":\"%s\",\"sport\":%u,\"daddr\":\"%s\",\"dport\":%u,"
		"\"packets\":%llu,\"bytes\":%llu,"
		"\"sample_packets\":%llu,"
		"\"len\":{\"min\":%u,\"max\":%u,\"sum\":%llu,"
		"\"sq_sum\":%llu,\"mean\":%llu,"
		"\"hist\":[%u,%u,%u,%u]},"
		"\"iat_ns\":{\"min\":%llu,\"max\":%llu,\"sum\":%llu,"
		"\"mean\":%llu},"
		"\"dir\":{\"fwd_packets\":%u,\"rev_packets\":%u,"
		"\"fwd_bytes\":%llu,\"rev_bytes\":%llu,\"init_dir\":%u},"
		"\"l2\":{\"vlan_count\":%u,\"vlan_tci\":[%u,%u],"
		"\"pppoe_sid\":%u,\"dscp\":%u,\"flags\":%u},"
		"\"dir_init\":\"%s\",\"anomaly\":\"%s\"}\n",
		xr_event_type_name(evt->event_type), (unsigned int)evt->event_type,
		(unsigned long long)evt->ts_ns,
		(unsigned long long)evt->first_seen_ns,
		(unsigned long long)evt->last_seen_ns,
		(unsigned int)evt->family, (unsigned int)evt->proto,
		xr_proto_name(evt->proto),
		saddr, (unsigned int)ntohs(evt->sport),
		daddr, (unsigned int)ntohs(evt->dport),
		(unsigned long long)evt->packets,
		(unsigned long long)evt->bytes,
		sample_packets,
		(unsigned int)evt->len_min, (unsigned int)evt->len_max,
		(unsigned long long)evt->len_sum,
		(unsigned long long)evt->len_sq_sum,
		len_mean,
		(unsigned int)evt->len_hist[0],
		(unsigned int)evt->len_hist[1],
		(unsigned int)evt->len_hist[2],
		(unsigned int)evt->len_hist[3],
		(unsigned long long)(evt->iat_min_ns == ~0ULL ? 0 :
				     evt->iat_min_ns),
		(unsigned long long)evt->iat_max_ns,
		(unsigned long long)evt->iat_sum_ns,
		iat_mean,
		(unsigned int)evt->fwd_packets,
		(unsigned int)evt->rev_packets,
		(unsigned long long)evt->fwd_bytes,
		(unsigned long long)evt->rev_bytes,
		(unsigned int)evt->init_dir,
		(unsigned int)evt->vlan_count, vlan0, vlan1,
		(unsigned int)evt->pppoe_sid, (unsigned int)evt->dscp,
		(unsigned int)evt->flags,
		evt->init_dir == XR_FLOW_DIR_FWD ? "fwd" : "rev",
		xr_anomaly_kind_name(anom.kind));

	if (n < 0)
		return -EIO;
	if ((size_t)n >= len)
		return -ENOSPC;
	return n;
}

int xr_flow_event_to_json(const struct xr_flow_event *evt, char *buf,
			  size_t len)
{
	return xr_flow_event_to_json_verdict(evt, buf, len, NULL);
}

static int xr_log_open_fd(struct xr_flowsense_log *log)
{
	int fd = open(log->path, O_WRONLY | O_CREAT | O_APPEND | O_CLOEXEC,
		      0600);
	struct stat st;

	if (fd < 0)
		return -errno;
	if (fstat(fd, &st) == 0)
		log->current_bytes = (size_t)st.st_size;
	else
		log->current_bytes = 0;
	log->fd = fd;
	return 0;
}

static int xr_log_rotate(struct xr_flowsense_log *log)
{
	char src[300], dst[300];
	unsigned int i;

	if (log->fd >= 0) {
		close(log->fd);
		log->fd = -1;
	}

	if (log->max_files > 1) {
		snprintf(src, sizeof(src), "%s.%u", log->path,
			 log->max_files - 1);
		unlink(src);
		for (i = log->max_files - 1; i > 1; i--) {
			snprintf(src, sizeof(src), "%s.%u", log->path, i - 1);
			snprintf(dst, sizeof(dst), "%s.%u", log->path, i);
			rename(src, dst);
		}
		snprintf(dst, sizeof(dst), "%s.1", log->path);
		rename(log->path, dst);
	} else {
		unlink(log->path);
	}

	log->current_bytes = 0;
	return xr_log_open_fd(log);
}

static int xr_log_write(struct xr_flowsense_output *out, const char *line,
			size_t len)
{
	struct xr_flowsense_log *log = &out->log;
	size_t off = 0;
	int err;

	if (log->disabled)
		return 0;
	if (log->fd < 0)
		return -EBADF;
	if (len > log->max_bytes)
		return -E2BIG;

	if (log->current_bytes > 0 &&
	    log->current_bytes + len > log->max_bytes) {
		err = xr_log_rotate(log);
		if (err)
			return err;
	}

	while (off < len) {
		ssize_t n = write(log->fd, line + off, len - off);

		if (n < 0) {
			if (errno == EINTR)
				continue;
			return -errno;
		}
		if (n == 0)
			return -EIO;
		off += (size_t)n;
	}
	log->current_bytes += len;
	return 0;
}

static int xr_sock_open(struct xr_flowsense_sock *sock, const char *run_dir)
{
	struct sockaddr_un addr;
	int fd, i;

	for (i = 0; i < XR_FLOWSENSE_MAX_SOCKET_CLIENTS; i++) {
		sock->clients[i] = -1;
		sock->client_drops[i] = 0;
	}
	sock->listen_fd = -1;
	snprintf(sock->path, sizeof(sock->path), "%s/%s", run_dir,
		 XR_FLOWSENSE_SOCKET_NAME);

	memset(&addr, 0, sizeof(addr));
	addr.sun_family = AF_UNIX;
	if (strlen(sock->path) >= sizeof(addr.sun_path))
		return -ENAMETOOLONG;
	strcpy(addr.sun_path, sock->path);

	fd = socket(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
	if (fd < 0)
		return -errno;

	unlink(sock->path);
	if (bind(fd, (struct sockaddr *)&addr, sizeof(addr)) < 0) {
		int err = -errno;

		close(fd);
		return err;
	}
	if (listen(fd, XR_FLOWSENSE_MAX_SOCKET_CLIENTS) < 0) {
		int err = -errno;

		close(fd);
		unlink(sock->path);
		return err;
	}
	chmod(sock->path, 0600);
	sock->listen_fd = fd;
	return 0;
}

void xr_flowsense_accept_clients(struct xr_flowsense_output *out)
{
	struct xr_flowsense_sock *sock;
	int i;

	if (!out)
		return;
	sock = &out->sock;
	if (sock->listen_fd < 0)
		return;

	for (;;) {
		int fd = accept4(sock->listen_fd, NULL, NULL,
				 SOCK_NONBLOCK | SOCK_CLOEXEC);

		if (fd < 0) {
			if (errno == EINTR)
				continue;
			break;
		}
		for (i = 0; i < XR_FLOWSENSE_MAX_SOCKET_CLIENTS; i++) {
			if (sock->clients[i] < 0) {
				sock->clients[i] = fd;
				sock->client_drops[i] = 0;
				fd = -1;
				break;
			}
		}
		if (fd >= 0) {
			close(fd);
			out->socket_drops++;
		}
	}
}

int xr_flowsense_listen_fd(const struct xr_flowsense_output *out)
{
	if (!out)
		return -1;
	return out->sock.listen_fd;
}

static void xr_sock_drop_client(struct xr_flowsense_sock *sock, int slot)
{
	if (sock->clients[slot] >= 0) {
		close(sock->clients[slot]);
		sock->clients[slot] = -1;
		sock->client_drops[slot] = 0;
	}
}

static void xr_sock_stream(struct xr_flowsense_output *out, const char *line,
			   size_t len)
{
	struct xr_flowsense_sock *sock = &out->sock;
	int i;

	if (sock->listen_fd < 0)
		return;

	xr_flowsense_accept_clients(out);
	for (i = 0; i < XR_FLOWSENSE_MAX_SOCKET_CLIENTS; i++) {
		ssize_t n;
		int fd = sock->clients[i];

		if (fd < 0)
			continue;
		n = send(fd, line, len, MSG_NOSIGNAL | MSG_DONTWAIT);
		if (n == (ssize_t)len)
			continue;
		if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK)) {
			/*
			 * Transient backpressure: keep the client connected
			 * and record the dropped frame in its per-client
			 * counter instead of kicking it off immediately.
			 */
			sock->client_drops[i]++;
			out->socket_drops++;
			continue;
		}
		/* Fatal peer error or partial line write that broke framing. */
		xr_sock_drop_client(sock, i);
		out->socket_drops++;
	}
}

int xr_flowsense_output_open(struct xr_flowsense_output *out,
			     const struct xr_flowsense_config *cfg)
{
	const char *run_dir;
	size_t max_bytes;
	unsigned int max_files;
	int err, i;

	if (!out || !cfg)
		return -EINVAL;

	memset(out, 0, sizeof(*out));
	out->log.fd = -1;
	out->log.disabled = cfg->no_log;
	out->sock.listen_fd = -1;
	for (i = 0; i < XR_FLOWSENSE_MAX_SOCKET_CLIENTS; i++) {
		out->sock.clients[i] = -1;
		out->sock.client_drops[i] = 0;
	}

	run_dir = (cfg->run_dir && cfg->run_dir[0]) ? cfg->run_dir :
						      XR_FLOWSENSE_RUN_DIR;
	{
		const char *ppe_path = (cfg->ppe_summary_path &&
					cfg->ppe_summary_path[0]) ?
					       cfg->ppe_summary_path :
					       XR_FLOWSENSE_DEFAULT_PPE_SUMMARY;
		int pn = snprintf(out->ppe_summary_path,
				  sizeof(out->ppe_summary_path), "%s", ppe_path);

		if (pn < 0 || (size_t)pn >= sizeof(out->ppe_summary_path))
			return -ENAMETOOLONG;
	}
	max_bytes = cfg->max_log_bytes ? cfg->max_log_bytes :
					 XR_FLOWSENSE_DEFAULT_MAX_LOG_BYTES;
	max_files = cfg->max_log_files ? cfg->max_log_files :
					 XR_FLOWSENSE_DEFAULT_MAX_LOG_FILES;

	if (mkdir(run_dir, 0700) < 0 && errno != EEXIST)
		return -errno;

	out->log.max_bytes = max_bytes;
	out->log.max_files = max_files;
	snprintf(out->log.path, sizeof(out->log.path), "%s/%s", run_dir,
		 XR_FLOWSENSE_LOG_NAME);
	if (!cfg->no_log) {
		err = xr_log_open_fd(&out->log);
		if (err)
			return err;
		if (out->log.current_bytes >= out->log.max_bytes) {
			err = xr_log_rotate(&out->log);
			if (err) {
				close(out->log.fd);
				out->log.fd = -1;
				return err;
			}
		}
	}

	err = xr_sock_open(&out->sock, run_dir);
	if (err) {
		if (cfg->no_log)
			return err;
		/* The bounded log still works; report socket as unavailable. */
		out->sock.listen_fd = -1;
		out->socket_drops++;
	}
	return 0;
}

void xr_flowsense_output_close_socket(struct xr_flowsense_output *out)
{
	int i;

	if (!out)
		return;
	for (i = 0; i < XR_FLOWSENSE_MAX_SOCKET_CLIENTS; i++)
		xr_sock_drop_client(&out->sock, i);
	if (out->sock.listen_fd >= 0) {
		close(out->sock.listen_fd);
		out->sock.listen_fd = -1;
	}
	if (out->sock.path[0])
		unlink(out->sock.path);
}

void xr_flowsense_output_close(struct xr_flowsense_output *out)
{
	if (!out)
		return;
	xr_flowsense_output_close_socket(out);
	if (out->log.fd >= 0) {
		close(out->log.fd);
		out->log.fd = -1;
	}
}

/*
 * Control-plane-only helper (do NOT call on per-packet hot paths).
 * Uses a 4 KiB stack buffer; refuses symlinks, non-regular files, malformed
 * trailing characters, and truncated boundary lines.
 */
int xr_flowsense_try_read_ppe_util_permille(const char *path,
					    unsigned int *out_permille)
{
	static const char key[] = "sram_util_permille:";
	const char *target = (path && path[0]) ? path :
						 XR_FLOWSENSE_DEFAULT_PPE_SUMMARY;
	char buf[4096];
	struct stat st;
	size_t off = 0;
	bool hit_cap = false;
	const char *line;
	int fd;

	if (!out_permille)
		return -EINVAL;
	*out_permille = 0U;

	fd = open(target, O_RDONLY | O_NOFOLLOW | O_CLOEXEC);
	if (fd < 0)
		return -errno;

	if (fstat(fd, &st) != 0) {
		int err = -errno;

		close(fd);
		return err;
	}
	if (!S_ISREG(st.st_mode)) {
		close(fd);
		return -EINVAL;
	}

	while (off < sizeof(buf) - 1) {
		ssize_t r = read(fd, buf + off, sizeof(buf) - 1 - off);

		if (r < 0) {
			if (errno == EINTR)
				continue;
			{
				int err = -errno;

				close(fd);
				return err;
			}
		}
		if (r == 0)
			break;
		off += (size_t)r;
	}
	if (off == sizeof(buf) - 1) {
		char extra;
		ssize_t r;

		do {
			r = read(fd, &extra, 1);
		} while (r < 0 && errno == EINTR);
		if (r > 0)
			hit_cap = true;
	}
	close(fd);
	buf[off] = '\0';

	line = buf;
	while (line && *line) {
		const char *nl = strchr(line, '\n');

		if (strncmp(line, key, sizeof(key) - 1) == 0) {
			const char *p = line + (sizeof(key) - 1);
			char *end = NULL;
			unsigned long val;

			/* Reject truncated final line so 999 is never read as 99 */
			if (hit_cap && !nl)
				return -EMSGSIZE;

			while (*p == ' ' || *p == '\t')
				p++;
			if (*p < '0' || *p > '9')
				return -EINVAL;
			errno = 0;
			val = strtoul(p, &end, 10);
			if (errno || end == p)
				return -EINVAL;
			if (*end != '\0' && *end != '\n' && *end != '\r' &&
			    *end != ' ' && *end != '\t')
				return -EINVAL;
			if (val > 1000UL)
				val = 1000UL;
			*out_permille = (unsigned int)val;
			return 0;
		}
		if (!nl)
			break;
		line = nl + 1;
	}

	return -ENOENT;
}

unsigned int xr_flowsense_read_ppe_util_permille(const char *path)
{
	unsigned int val = 0U;

	if (xr_flowsense_try_read_ppe_util_permille(path, &val) != 0)
		return 0U;
	return val;
}

int xr_flowsense_publish(struct xr_flowsense_output *out,
			 const struct xr_flow_event *evt)
{
	char line[XR_FLOWSENSE_JSON_MAX];
	struct xr_anomaly_verdict anom;
	int n;

	if (!out || !evt)
		return -EINVAL;
	n = xr_flow_event_to_json_verdict(evt, line, sizeof(line), &anom);
	if (n < 0)
		return n;

	out->events++;
	if (anom.kind != XR_ANOM_NONE)
		out->anomaly_events++;
	if (!out->log.disabled && xr_log_write(out, line, (size_t)n))
		out->log_drops++;
	xr_sock_stream(out, line, (size_t)n);
	return n;
}
