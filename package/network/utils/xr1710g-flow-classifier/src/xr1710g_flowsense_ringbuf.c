// SPDX-License-Identifier: GPL-2.0-only
/*
 * Zero-poll eBPF RingBuf consumer for xr1710g-flow-classifier / FlowSense.
 *
 * Blocks in epoll via libbpf ring_buffer__poll() on a pinned BPF_MAP_TYPE_RINGBUF
 * (/sys/fs/bpf/tc/globals/xr_flow_events by default) and atomically updates
 * /var/run/flowsense-ringbuf/events.json on elephant-flow promotion events.
 */

#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#include <bpf/bpf.h>
#include <bpf/libbpf.h>

#include "xr1710g_flow_event.h"

#define DEFAULT_MAP_PATH	"/sys/fs/bpf/tc/globals/xr_flow_events"
#define DEFAULT_RUN_DIR		"/var/run/flowsense-ringbuf"
#define DEFAULT_OUT_FILE	"/var/run/flowsense-ringbuf/events.json"

static volatile sig_atomic_t g_stop;
static unsigned long long g_total_events;

static void handle_signal(int sig)
{
	(void)sig;
	g_stop = 1;
}

static int write_event_json(const struct xr_flow_event *e)
{
	char src_ip[INET_ADDRSTRLEN] = {};
	char dst_ip[INET_ADDRSTRLEN] = {};
	char tmp_path[256];
	int fd;
	FILE *fp;

	inet_ntop(AF_INET, &e->saddr, src_ip, sizeof(src_ip));
	inet_ntop(AF_INET, &e->daddr, dst_ip, sizeof(dst_ip));

	snprintf(tmp_path, sizeof(tmp_path), "%s/events.json.XXXXXX",
		 DEFAULT_RUN_DIR);
	fd = mkstemp(tmp_path);
	if (fd < 0)
		return -errno;
	fchmod(fd, 0600);

	fp = fdopen(fd, "w");
	if (!fp) {
		close(fd);
		unlink(tmp_path);
		return -errno;
	}

	fprintf(fp,
		"{\"mode\":\"ebpf_ringbuf\",\"total_events\":%llu,"
		"\"last_event\":{\"ts_ns\":%llu,\"proto\":%u,"
		"\"saddr\":\"%s\",\"sport\":%u,\"daddr\":\"%s\",\"dport\":%u,"
		"\"bytes\":%llu,\"packets\":%llu}}\n",
		g_total_events,
		(unsigned long long)e->ts_ns,
		(unsigned int)e->proto,
		src_ip, (unsigned int)ntohs(e->sport),
		dst_ip, (unsigned int)ntohs(e->dport),
		(unsigned long long)e->bytes,
		(unsigned long long)e->packets);

	if (fclose(fp) != 0) {
		unlink(tmp_path);
		return -errno;
	}
	if (rename(tmp_path, DEFAULT_OUT_FILE) != 0) {
		unlink(tmp_path);
		return -errno;
	}
	return 0;
}

static int on_ringbuf_event(void *ctx, void *data, size_t len)
{
	const struct xr_flow_event *e = data;

	(void)ctx;
	if (len < sizeof(*e))
		return 0;

	g_total_events++;
	write_event_json(e);
	return 0;
}

int main(int argc, char **argv)
{
	const char *map_path = (argc > 1 && argv[1][0]) ? argv[1] : DEFAULT_MAP_PATH;
	struct ring_buffer *rb = NULL;
	int map_fd, err = 0;

	signal(SIGINT, handle_signal);
	signal(SIGTERM, handle_signal);

	if (mkdir(DEFAULT_RUN_DIR, 0700) != 0 && errno != EEXIST) {
		fprintf(stderr, "mkdir %s: %s\n", DEFAULT_RUN_DIR, strerror(errno));
		return 1;
	}
	chmod(DEFAULT_RUN_DIR, 0700);

	map_fd = bpf_obj_get(map_path);
	if (map_fd < 0) {
		fprintf(stderr, "bpf_obj_get(%s): %s\n", map_path, strerror(errno));
		return 1;
	}

	rb = ring_buffer__new(map_fd, on_ringbuf_event, NULL, NULL);
	if (!rb) {
		fprintf(stderr, "ring_buffer__new failed\n");
		close(map_fd);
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
	unlink(DEFAULT_OUT_FILE);
	return err < 0 ? 1 : 0;
}
