// SPDX-License-Identifier: GPL-2.0-only
/*
 * Zero-poll eBPF RingBuf consumer for xr1710g-flow-classifier / FlowSense.
 *
 * Uses epoll to watch BOTH ring_buffer__epoll_fd() and the Unix socket
 * listen_fd simultaneously so new streaming clients are accepted immediately
 * even during idle periods.  --no-log disables default tmpfs NDJSON writes.
 */

#include <errno.h>
#include <getopt.h>
#include <poll.h>
#include <signal.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <time.h>
#include <unistd.h>

#include <bpf/bpf.h>
#include <bpf/libbpf.h>

#include "xr1710g_flow_event.h"
#include "xr1710g_flowsense_output.h"
#include "xr1710g_microtree.h"

#define DEFAULT_MAP_PATH "/sys/fs/bpf/tc/globals/xr_flow_events"
#define DEFAULT_STATS_MAP_PATH "/sys/fs/bpf/tc/globals/xr_flow_stats"
#define DEFAULT_GC_IDLE_SEC 60U
#define GC_SWEEP_INTERVAL_NS (10ULL * 1000000000ULL)

static volatile sig_atomic_t g_stop;

struct daemon_ctx {
	struct xr_flowsense_output out;
	unsigned long long invalid_events;
	unsigned long long publish_errors;
	unsigned long long gc_sweeps;
	unsigned long long gc_deleted;
};

struct flow_stats_gc {
	int fd;
	__u32 key_size;
	__u32 value_size;
	__u32 max_entries;
	unsigned char *cur_key;
	unsigned char *next_key;
	unsigned char *val_buf;
	__u64 base_idle_ns;
	__u64 cur_idle_ns;
	__u64 last_sweep_ns;
};

static __u64 monotonic_now_ns(void)
{
	struct timespec ts;

	if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0)
		return 0;
	return (__u64)ts.tv_sec * 1000000000ULL + (__u64)ts.tv_nsec;
}

static void flow_stats_gc_open(struct flow_stats_gc *gc, const char *path,
			       unsigned int idle_sec)
{
	struct bpf_map_info info = {};
	__u32 info_len = sizeof(info);

	memset(gc, 0, sizeof(*gc));
	gc->fd = -1;
	gc->base_idle_ns = (__u64)idle_sec * 1000000000ULL;
	gc->cur_idle_ns = gc->base_idle_ns;

	if (!path || !*path || idle_sec == 0U)
		return;

	gc->fd = bpf_obj_get(path);
	if (gc->fd < 0)
		return;

	if (bpf_obj_get_info_by_fd(gc->fd, &info, &info_len) < 0 ||
	    info.key_size == 0U ||
	    info.value_size < XR_FLOW_STAT_LAST_SEEN_OFF + sizeof(__u64)) {
		close(gc->fd);
		gc->fd = -1;
		return;
	}

	gc->key_size = info.key_size;
	gc->value_size = info.value_size;
	gc->max_entries = info.max_entries ? info.max_entries : 16384U;
	gc->cur_key = malloc(gc->key_size);
	gc->next_key = malloc(gc->key_size);
	gc->val_buf = malloc(gc->value_size);
	if (!gc->cur_key || !gc->next_key || !gc->val_buf) {
		free(gc->cur_key);
		free(gc->next_key);
		free(gc->val_buf);
		gc->cur_key = gc->next_key = gc->val_buf = NULL;
		close(gc->fd);
		gc->fd = -1;
	}
}

static void flow_stats_gc_close(struct flow_stats_gc *gc)
{
	if (gc->fd >= 0) {
		close(gc->fd);
		gc->fd = -1;
	}
	free(gc->cur_key);
	free(gc->next_key);
	free(gc->val_buf);
	gc->cur_key = gc->next_key = gc->val_buf = NULL;
}

static int bpf_gc_get_next_key(void *ctx, const void *cur_key, void *next_key)
{
	struct flow_stats_gc *gc = ctx;

	return bpf_map_get_next_key(gc->fd, cur_key, next_key);
}

static int bpf_gc_lookup_last_seen(void *ctx, const void *key,
				   __u64 *last_seen_ns)
{
	struct flow_stats_gc *gc = ctx;

	if (bpf_map_lookup_elem_flags(gc->fd, key, gc->val_buf, BPF_F_LOCK) != 0)
		return -1;
	memcpy(last_seen_ns, gc->val_buf + XR_FLOW_STAT_LAST_SEEN_OFF,
	       sizeof(*last_seen_ns));
	return 0;
}

static int bpf_gc_delete_key(void *ctx, const void *key)
{
	struct flow_stats_gc *gc = ctx;

	return bpf_map_delete_elem(gc->fd, key);
}

static void bpf_gc_copy_key(void *dst, const void *src, __u32 key_size)
{
	memcpy(dst, src, key_size);
}

/*
 * Bounded periodic sweep of the BPF_MAP_TYPE_HASH xr_flow_stats table via
 * shared xr_gc_run_sweep().  Uses BPF_F_LOCK on lookup and advances
 * bpf_map_get_next_key() BEFORE bpf_map_delete_elem().
 */
static void flow_stats_gc_sweep(struct flow_stats_gc *gc,
				struct daemon_ctx *dc)
{
	static const struct xr_gc_ops ops = {
		.get_next_key = bpf_gc_get_next_key,
		.lookup_last_seen = bpf_gc_lookup_last_seen,
		.delete_key = bpf_gc_delete_key,
		.copy_key = bpf_gc_copy_key,
	};
	__u64 now_ns;

	if (gc->fd < 0)
		return;

	now_ns = monotonic_now_ns();
	if (now_ns == 0ULL)
		return;
	if (gc->last_sweep_ns && now_ns - gc->last_sweep_ns < GC_SWEEP_INTERVAL_NS)
		return;
	gc->last_sweep_ns = now_ns;
	dc->gc_sweeps++;

	dc->gc_deleted += xr_gc_run_sweep(&ops, gc, gc->cur_key, gc->next_key,
					  gc->key_size, gc->max_entries,
					  now_ns, gc->base_idle_ns,
					  &gc->cur_idle_ns);
}

static void handle_signal(int sig)
{
	(void)sig;
	g_stop = 1;
}

static int on_ringbuf_event(void *ctx, void *data, size_t len)
{
	struct daemon_ctx *dc = ctx;
	const struct xr_flow_event *evt = data;

	if (len < sizeof(*evt) ||
	    evt->magic != XR_FLOW_EVENT_MAGIC ||
	    evt->version != XR_FLOW_EVENT_VERSION) {
		dc->invalid_events++;
		return 0;
	}

	if (xr_flowsense_publish(&dc->out, evt) < 0)
		dc->publish_errors++;
	return 0;
}

static void usage(const char *prog)
{
	fprintf(stderr,
		"Usage: %s [options]\n"
		"  -m, --map PATH           pinned ringbuf map path (default %s)\n"
		"  -s, --stats-map PATH     pinned xr_flow_stats HASH path for GC (default %s)\n"
		"  -g, --gc-idle-sec N      idle seconds before GC eviction, 0=off (default %u)\n"
		"  -G, --gc-only            run lightweight xr_flow_stats HASH GC only (no RingBuf/log)\n"
		"  -r, --run-dir DIR        runtime/log directory (default %s)\n"
		"  -p, --ppe-summary PATH   read-only PPE summary path (default %s)\n"
		"  -b, --max-log-bytes N    per-file log limit (default %u)\n"
		"  -n, --max-log-files N    total rotating log files (default %u)\n"
		"  -L, --no-log             disable tmpfs NDJSON log writes\n"
		"  -h, --help               show this help\n",
		prog, DEFAULT_MAP_PATH, DEFAULT_STATS_MAP_PATH,
		DEFAULT_GC_IDLE_SEC, XR_FLOWSENSE_RUN_DIR,
		XR_FLOWSENSE_DEFAULT_PPE_SUMMARY,
		XR_FLOWSENSE_DEFAULT_MAX_LOG_BYTES,
		XR_FLOWSENSE_DEFAULT_MAX_LOG_FILES);
}

int main(int argc, char **argv)
{
	const char *map_path = DEFAULT_MAP_PATH;
	const char *stats_map_path = DEFAULT_STATS_MAP_PATH;
	unsigned int gc_idle_sec = DEFAULT_GC_IDLE_SEC;
	const char *run_dir = XR_FLOWSENSE_RUN_DIR;
	const char *ppe_summary_path = XR_FLOWSENSE_DEFAULT_PPE_SUMMARY;
	size_t max_log_bytes = XR_FLOWSENSE_DEFAULT_MAX_LOG_BYTES;
	unsigned int max_log_files = XR_FLOWSENSE_DEFAULT_MAX_LOG_FILES;
	bool no_log = false;
	bool gc_only = false;
	struct xr_flowsense_config cfg = {};
	struct daemon_ctx dc = {};
	struct flow_stats_gc stats_gc = { .fd = -1 };
	struct ring_buffer *rb = NULL;
	struct epoll_event ev = {};
	struct epoll_event events[4];
	int map_fd = -1, rb_fd = -1, listen_fd = -1, epfd = -1;
	int err = 0, opt;
	static const struct option long_opts[] = {
		{ "map", required_argument, NULL, 'm' },
		{ "stats-map", required_argument, NULL, 's' },
		{ "gc-idle-sec", required_argument, NULL, 'g' },
		{ "gc-only", no_argument, NULL, 'G' },
		{ "run-dir", required_argument, NULL, 'r' },
		{ "ppe-summary", required_argument, NULL, 'p' },
		{ "max-log-bytes", required_argument, NULL, 'b' },
		{ "max-log-files", required_argument, NULL, 'n' },
		{ "no-log", no_argument, NULL, 'L' },
		{ "help", no_argument, NULL, 'h' },
		{ NULL, 0, NULL, 0 },
	};

	while ((opt = getopt_long(argc, argv, "m:s:g:Gr:p:b:n:Lh", long_opts,
				  NULL)) != -1) {
		char *end = NULL;
		unsigned long val;

		switch (opt) {
		case 'm':
			map_path = optarg;
			break;
		case 's':
			stats_map_path = optarg;
			break;
		case 'g':
			errno = 0;
			val = strtoul(optarg, &end, 0);
			if (errno || !end || *end || val > 86400UL) {
				fprintf(stderr, "invalid --gc-idle-sec: %s\n",
					optarg);
				return 2;
			}
			gc_idle_sec = (unsigned int)val;
			break;
		case 'r':
			run_dir = optarg;
			break;
		case 'p':
			ppe_summary_path = optarg;
			break;
		case 'b':
			errno = 0;
			val = strtoul(optarg, &end, 0);
			if (errno || !end || *end || !val) {
				fprintf(stderr, "invalid --max-log-bytes: %s\n",
					optarg);
				return 2;
			}
			max_log_bytes = (size_t)val;
			break;
		case 'n':
			errno = 0;
			val = strtoul(optarg, &end, 0);
			if (errno || !end || *end || !val || val > 64) {
				fprintf(stderr, "invalid --max-log-files: %s\n",
					optarg);
				return 2;
			}
			max_log_files = (unsigned int)val;
			break;
		case 'L':
			no_log = true;
			break;
		case 'G':
			gc_only = true;
			break;
		case 'h':
			usage(argv[0]);
			return 0;
		default:
			usage(argv[0]);
			return 2;
		}
	}

	signal(SIGINT, handle_signal);
	signal(SIGTERM, handle_signal);

	if (gc_only) {
		if (gc_idle_sec == 0U)
			gc_idle_sec = DEFAULT_GC_IDLE_SEC;
		flow_stats_gc_open(&stats_gc, stats_map_path, gc_idle_sec);
		if (stats_gc.fd < 0) {
			fprintf(stderr, "cannot open stats map %s for --gc-only: %s\n",
				stats_map_path, strerror(errno));
			return 1;
		}
		while (!g_stop) {
			flow_stats_gc_sweep(&stats_gc, &dc);
			poll(NULL, 0, 1000);
		}
		flow_stats_gc_close(&stats_gc);
		fprintf(stderr, "flowsense-gc: gc_sweeps=%llu gc_deleted=%llu\n",
			dc.gc_sweeps, dc.gc_deleted);
		return 0;
	}

	cfg.run_dir = run_dir;
	cfg.max_log_bytes = max_log_bytes;
	cfg.max_log_files = max_log_files;
	cfg.no_log = no_log;
	cfg.ppe_summary_path = ppe_summary_path;
	if (xr_flowsense_output_open(&dc.out, &cfg) < 0) {
		fprintf(stderr, "cannot open FlowSense output under %s: %s\n",
			run_dir, strerror(errno));
		return 1;
	}

	map_fd = bpf_obj_get(map_path);
	if (map_fd < 0) {
		fprintf(stderr, "bpf_obj_get(%s): %s\n", map_path,
			strerror(errno));
		xr_flowsense_output_close(&dc.out);
		return 1;
	}

	rb = ring_buffer__new(map_fd, on_ringbuf_event, &dc, NULL);
	if (!rb) {
		fprintf(stderr, "ring_buffer__new failed\n");
		close(map_fd);
		xr_flowsense_output_close(&dc.out);
		return 1;
	}

	rb_fd = ring_buffer__epoll_fd(rb);
	listen_fd = xr_flowsense_listen_fd(&dc.out);
	epfd = epoll_create1(EPOLL_CLOEXEC);
	if (epfd < 0 || rb_fd < 0) {
		fprintf(stderr, "epoll_create1 / ring_buffer__epoll_fd failed: %s\n",
			strerror(errno));
		err = -1;
		goto out;
	}

	ev.events = EPOLLIN;
	ev.data.fd = rb_fd;
	if (epoll_ctl(epfd, EPOLL_CTL_ADD, rb_fd, &ev) < 0) {
		fprintf(stderr, "epoll_ctl(rb_fd): %s\n", strerror(errno));
		err = -1;
		goto out;
	}

	if (listen_fd >= 0) {
		ev.events = EPOLLIN;
		ev.data.fd = listen_fd;
		if (epoll_ctl(epfd, EPOLL_CTL_ADD, listen_fd, &ev) < 0) {
			fprintf(stderr, "epoll_ctl(listen_fd): %s\n",
				strerror(errno));
			err = -1;
			goto out;
		}
	}

	/* Open pinned xr_flow_stats HASH map for periodic idle GC (non-fatal if absent) */
	flow_stats_gc_open(&stats_gc, stats_map_path, gc_idle_sec);

	/* Drain any events already queued before entering epoll_wait */
	ring_buffer__consume(rb);

	while (!g_stop) {
		int nfds = epoll_wait(epfd, events, 4, 1000);
		int i;

		if (nfds < 0) {
			if (errno == EINTR)
				continue;
			fprintf(stderr, "epoll_wait: %s\n", strerror(errno));
			err = -1;
			break;
		}

		for (i = 0; i < nfds; i++) {
			if (events[i].data.fd == listen_fd) {
				xr_flowsense_accept_clients(&dc.out);
			} else if (events[i].data.fd == rb_fd) {
				err = ring_buffer__consume(rb);
				if (err < 0) {
					fprintf(stderr,
						"ring_buffer__consume: %d\n",
						err);
					goto out;
				}
			}
		}

		flow_stats_gc_sweep(&stats_gc, &dc);
	}

out:
	flow_stats_gc_close(&stats_gc);
	if (epfd >= 0)
		close(epfd);
	ring_buffer__free(rb);
	close(map_fd);
	{
		unsigned int ppe_util = xr_flowsense_read_ppe_util_permille(
			dc.out.ppe_summary_path);
		unsigned int ppe_wl = xr_ppe_waterline_state(ppe_util);

		xr_flowsense_output_close(&dc.out);
		fprintf(stderr,
			"flowsense: events=%llu anomalies=%llu ppe_util_pm=%u ppe_waterline=%u log_drops=%llu socket_drops=%llu invalid=%llu publish_errors=%llu gc_sweeps=%llu gc_deleted=%llu\n",
			dc.out.events, dc.out.anomaly_events,
			ppe_util, ppe_wl,
			dc.out.log_drops, dc.out.socket_drops,
			dc.invalid_events, dc.publish_errors,
			dc.gc_sweeps, dc.gc_deleted);
	}
	return err < 0 ? 1 : 0;
}
