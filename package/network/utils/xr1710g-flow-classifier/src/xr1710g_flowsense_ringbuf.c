// SPDX-License-Identifier: GPL-2.0-only
/*
 * Zero-poll eBPF RingBuf consumer for xr1710g-flow-classifier / FlowSense.
 *
 * Blocks in epoll via libbpf ring_buffer__poll() on a pinned
 * BPF_MAP_TYPE_RINGBUF (/sys/fs/bpf/tc/globals/xr_flow_events by default).
 * Every decoded flow event is streamed as NDJSON to a bounded rotating log
 * and to clients connected on a Unix domain socket; the legacy single-file
 * /var/run/flowsense-ringbuf/events.json overwrite path is gone.
 */

#include <errno.h>
#include <getopt.h>
#include <signal.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#include <bpf/bpf.h>
#include <bpf/libbpf.h>

#include "xr1710g_flow_event.h"
#include "xr1710g_flowsense_output.h"

#define DEFAULT_MAP_PATH "/sys/fs/bpf/tc/globals/xr_flow_events"

static volatile sig_atomic_t g_stop;

struct daemon_ctx {
	struct xr_flowsense_output out;
	unsigned long long invalid_events;
	unsigned long long publish_errors;
};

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
		"  -r, --run-dir DIR        runtime/log directory (default %s)\n"
		"  -b, --max-log-bytes N    per-file log limit (default %u)\n"
		"  -n, --max-log-files N    total rotating log files (default %u)\n"
		"  -h, --help               show this help\n",
		prog, DEFAULT_MAP_PATH, XR_FLOWSENSE_RUN_DIR,
		XR_FLOWSENSE_DEFAULT_MAX_LOG_BYTES,
		XR_FLOWSENSE_DEFAULT_MAX_LOG_FILES);
}

int main(int argc, char **argv)
{
	const char *map_path = DEFAULT_MAP_PATH;
	const char *run_dir = XR_FLOWSENSE_RUN_DIR;
	size_t max_log_bytes = XR_FLOWSENSE_DEFAULT_MAX_LOG_BYTES;
	unsigned int max_log_files = XR_FLOWSENSE_DEFAULT_MAX_LOG_FILES;
	struct xr_flowsense_config cfg = {};
	struct daemon_ctx dc = {};
	struct ring_buffer *rb = NULL;
	int map_fd, err = 0, opt;
	static const struct option long_opts[] = {
		{ "map", required_argument, NULL, 'm' },
		{ "run-dir", required_argument, NULL, 'r' },
		{ "max-log-bytes", required_argument, NULL, 'b' },
		{ "max-log-files", required_argument, NULL, 'n' },
		{ "help", no_argument, NULL, 'h' },
		{ NULL, 0, NULL, 0 },
	};

	while ((opt = getopt_long(argc, argv, "m:r:b:n:h", long_opts,
				  NULL)) != -1) {
		char *end = NULL;
		unsigned long val;

		switch (opt) {
		case 'm':
			map_path = optarg;
			break;
		case 'r':
			run_dir = optarg;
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

	cfg.run_dir = run_dir;
	cfg.max_log_bytes = max_log_bytes;
	cfg.max_log_files = max_log_files;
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

	while (!g_stop) {
		err = ring_buffer__poll(rb, 1000);
		if (err == -EINTR) {
			err = 0;
			continue;
		}
		if (err < 0) {
			fprintf(stderr, "ring_buffer__poll: %d\n", err);
			break;
		}
	}

	ring_buffer__free(rb);
	close(map_fd);
	xr_flowsense_output_close(&dc.out);
	fprintf(stderr,
		"flowsense: events=%llu log_drops=%llu socket_drops=%llu invalid=%llu publish_errors=%llu\n",
		dc.out.events, dc.out.log_drops, dc.out.socket_drops,
		dc.invalid_events, dc.publish_errors);
	return err < 0 ? 1 : 0;
}
