// SPDX-License-Identifier: GPL-2.0-only
/*
 * Host-side unit tests for the FlowSense event serialiser and bounded
 * rotating log / Unix-socket output.  Build and run with:
 *   cc -Wall -Wextra -Werror -I. -o test_flowsense test_flowsense.c \
 *      xr1710g_flowsense_output.c && ./test_flowsense
 */

#include <arpa/inet.h>
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <unistd.h>

#include "xr1710g_flow_event.h"
#include "xr1710g_flowsense_output.h"

static void fill_event(struct xr_flow_event *e, __u8 family, __u8 proto)
{
	memset(e, 0, sizeof(*e));
	e->magic = XR_FLOW_EVENT_MAGIC;
	e->version = XR_FLOW_EVENT_VERSION;
	e->event_type = XR_FLOW_EVT_EARLY_16;
	e->ts_ns = 123456789ULL;
	e->first_seen_ns = 1000ULL;
	e->last_seen_ns = 123456789ULL;
	e->packets = 16;
	e->bytes = 16000;
	e->len_sum = 16 * 1000;
	e->len_sq_sum = 16 * 1000ULL * 1000ULL;
	e->iat_sum_ns = 15 * 5000ULL;
	e->iat_min_ns = 3000;
	e->iat_max_ns = 7000;
	e->len_min = 60;
	e->len_max = 1500;
	e->fwd_packets = 10;
	e->rev_packets = 6;
	e->fwd_bytes = 10000;
	e->rev_bytes = 6000;
	e->family = family;
	e->proto = proto;
	e->init_dir = XR_FLOW_DIR_FWD;
	e->vlan_count = 2;
	e->vlan_tci[0] = 100;
	e->vlan_tci[1] = 200;
	e->pppoe_sid = 0x1234;
	e->flags = XR_FLOW_FLAG_VLAN | XR_FLOW_FLAG_PPPOE;
	e->sample_packets = 16;
	e->len_hist[0] = 2;
	e->len_hist[1] = 3;
	e->len_hist[2] = 4;
	e->len_hist[3] = 7;
	e->dscp = 46;
	if (family == 4) {
		inet_pton(AF_INET, "192.0.2.10", &e->saddr[0]);
		inet_pton(AF_INET, "198.51.100.20", &e->daddr[0]);
		e->sport = htons(12345);
		e->dport = htons(443);
	} else {
		inet_pton(AF_INET6, "2001:db8::1", e->saddr);
		inet_pton(AF_INET6, "2001:db8::2", e->daddr);
		e->sport = htons(5000);
		e->dport = htons(51820);
	}
}

static void test_json_v4(void)
{
	struct xr_flow_event e;
	char buf[XR_FLOWSENSE_JSON_MAX];
	int n;

	fill_event(&e, 4, 6);
	n = xr_flow_event_to_json(&e, buf, sizeof(buf));
	assert(n > 0);
	assert(strstr(buf, "\"type\":\"early_16\"") != NULL);
	assert(strstr(buf, "\"saddr\":\"192.0.2.10\"") != NULL);
	assert(strstr(buf, "\"daddr\":\"198.51.100.20\"") != NULL);
	assert(strstr(buf, "\"sport\":12345") != NULL);
	assert(strstr(buf, "\"dport\":443") != NULL);
	assert(strstr(buf, "\"len\":{\"min\":60,\"max\":1500") != NULL);
	assert(strstr(buf, "\"hist\":[2,3,4,7]") != NULL);
	assert(strstr(buf, "\"mean\":1000") != NULL);
	assert(strstr(buf, "\"dscp\":46") != NULL);
	assert(strstr(buf, "\"mean\":5000") != NULL);
	assert(strstr(buf, "\"sample_packets\":16") != NULL);
	assert(strstr(buf, "\"vlan_tci\":[100,200]") != NULL);
	assert(strstr(buf, "\"pppoe_sid\":4660") != NULL);
	assert(buf[n - 1] == '\n');
	assert(strlen(buf) == (size_t)n);

	/* Truncated buffer must fail cleanly instead of overrunning. */
	assert(xr_flow_event_to_json(&e, buf, 16) == -ENOSPC);
	/* Bad magic/version rejected. */
	e.magic = 0;
	assert(xr_flow_event_to_json(&e, buf, sizeof(buf)) == -EINVAL);
}

static void test_json_v6(void)
{
	struct xr_flow_event e;
	char buf[XR_FLOWSENSE_JSON_MAX];
	int n;

	fill_event(&e, 6, 17);
	n = xr_flow_event_to_json(&e, buf, sizeof(buf));
	assert(n > 0);
	assert(strstr(buf, "\"family\":6") != NULL);
	assert(strstr(buf, "\"proto_name\":\"udp\"") != NULL);
	assert(strstr(buf, "\"saddr\":\"2001:db8::1\"") != NULL);
	assert(strstr(buf, "\"daddr\":\"2001:db8::2\"") != NULL);
	assert(strstr(buf, "\"sport\":5000") != NULL);
	assert(strstr(buf, "\"dport\":51820") != NULL);
}

static size_t file_size(const char *path)
{
	struct stat st;

	if (stat(path, &st) != 0)
		return 0;
	return (size_t)st.st_size;
}

static void test_bounded_log_rotation(void)
{
	struct xr_flowsense_output out;
	struct xr_flowsense_config cfg = {
		.run_dir = "/tmp/xr-flow-test-log",
		.max_log_bytes = 4096,
		.max_log_files = 3,
	};
	struct xr_flow_event e;
	char path[256];
	int i;

	fill_event(&e, 4, 6);
	system("rm -rf /tmp/xr-flow-test-log");
	assert(xr_flowsense_output_open(&out, &cfg) == 0);
	xr_flowsense_output_close_socket(&out);

	for (i = 0; i < 400; i++)
		assert(xr_flowsense_publish(&out, &e) > 0);

	snprintf(path, sizeof(path), "%s/%s", cfg.run_dir,
		 XR_FLOWSENSE_LOG_NAME);
	assert(file_size(path) > 0 && file_size(path) <= cfg.max_log_bytes);
	for (i = 1; i < (int)cfg.max_log_files; i++) {
		snprintf(path, sizeof(path), "%s/%s.%d", cfg.run_dir,
			 XR_FLOWSENSE_LOG_NAME, i);
		assert(file_size(path) > 0 && file_size(path) <= cfg.max_log_bytes);
	}
	snprintf(path, sizeof(path), "%s/%s.%u", cfg.run_dir,
		 XR_FLOWSENSE_LOG_NAME, cfg.max_log_files);
	assert(file_size(path) == 0);

	xr_flowsense_output_close(&out);
	system("rm -rf /tmp/xr-flow-test-log");
}

static void test_socket_stream(void)
{
	struct xr_flowsense_output out;
	struct xr_flowsense_config cfg = {
		.run_dir = "/tmp/xr-flow-test-sock",
		.max_log_bytes = 1024 * 1024,
		.max_log_files = 2,
	};
	struct xr_flow_event e;
	struct sockaddr_un addr;
	char rx[XR_FLOWSENSE_JSON_MAX];
	int cfd;
	ssize_t n;

	fill_event(&e, 4, 17);
	system("rm -rf /tmp/xr-flow-test-sock");
	assert(xr_flowsense_output_open(&out, &cfg) == 0);

	cfd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
	assert(cfd >= 0);
	memset(&addr, 0, sizeof(addr));
	addr.sun_family = AF_UNIX;
	snprintf(addr.sun_path, sizeof(addr.sun_path), "%s/%s", cfg.run_dir,
		 XR_FLOWSENSE_SOCKET_NAME);
	assert(connect(cfd, (struct sockaddr *)&addr, sizeof(addr)) == 0);

	assert(xr_flowsense_publish(&out, &e) > 0);
	n = recv(cfd, rx, sizeof(rx) - 1, 0);
	assert(n > 0);
	rx[n] = '\0';
	assert(strstr(rx, "\"type\":\"early_16\"") != NULL);
	assert(strstr(rx, "\"sport\":12345") != NULL);

	close(cfd);
	xr_flowsense_output_close(&out);
	system("rm -rf /tmp/xr-flow-test-sock");
}

static void test_invalid_event(void)
{
	struct xr_flowsense_output out;
	struct xr_flowsense_config cfg = {
		.run_dir = "/tmp/xr-flow-test-invalid",
		.max_log_bytes = 4096,
		.max_log_files = 2,
	};
	struct xr_flow_event e;

	fill_event(&e, 4, 6);
	e.magic = 0xdeadbeef;
	system("rm -rf /tmp/xr-flow-test-invalid");
	assert(xr_flowsense_output_open(&out, &cfg) == 0);
	assert(xr_flowsense_publish(&out, &e) == -EINVAL);
	assert(out.events == 0);
	xr_flowsense_output_close(&out);
	system("rm -rf /tmp/xr-flow-test-invalid");
}

int main(void)
{
	test_json_v4();
	test_json_v6();
	test_bounded_log_rotation();
	test_socket_stream();
	test_invalid_event();
	printf("test_flowsense: all tests passed\n");
	return 0;
}
