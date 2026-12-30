// SPDX-License-Identifier: GPL-2.0-only
/*
 * Host unit tests for airoha-fan-monitor (W0-01 / CANON-011 / GRILL-09 A).
 *
 * Build & run:
 *   gcc -O2 -Wall -Wextra -Werror -DAIROHA_FAN_MONITOR_UNDER_TEST \
 *       -Ipackage/utils/airoha-fan-monitor/src \
 *       package/utils/airoha-fan-monitor/tests/test_fan_monitor.c \
 *       -o /tmp/test_fan_monitor && /tmp/test_fan_monitor && rm -f /tmp/test_fan_monitor
 */

#define _GNU_SOURCE
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

/* Lightweight in-process libuci stub so host tests need no target libuci. */
#define UCI_OK 0

struct uci_context {
	int dummy;
};

struct uci_package {
	int dummy;
};

struct uci_section {
	const char *name;
};

static struct {
	bool enabled;
	const char *mode;
	const char *manual_pwm;
	const char *profile;
	const char *seasonal_adapt;
	const char *curve_preset;
	const char *point_temp[5];
	const char *point_pwm[4];
	unsigned long alloc_calls;
	unsigned long load_calls;
} g_mock_uci = {
	false, NULL, NULL, NULL, NULL, NULL,
	{ NULL, NULL, NULL, NULL, NULL },
	{ NULL, NULL, NULL, NULL },
	0, 0
};

static struct uci_package g_mock_pkg;
static struct uci_section g_mock_sec = { "settings" };
static struct uci_section g_mock_curve_sec = { "custom_curve" };

static struct uci_context *uci_alloc_context(void)
{
	static struct uci_context ctx;

	g_mock_uci.alloc_calls++;
	return &ctx;
}

static void uci_free_context(struct uci_context *ctx)
{
	(void)ctx;
}

static int uci_set_confdir(struct uci_context *ctx, const char *dir)
{
	(void)ctx;
	(void)dir;
	return UCI_OK;
}

static int uci_load(struct uci_context *ctx, const char *name, struct uci_package **package)
{
	(void)ctx;
	g_mock_uci.load_calls++;
	if (!g_mock_uci.enabled || !name || strcmp(name, "fan") != 0)
		return 1;
	*package = &g_mock_pkg;
	return UCI_OK;
}

static int uci_unload(struct uci_context *ctx, struct uci_package *p)
{
	(void)ctx;
	(void)p;
	return UCI_OK;
}

static struct uci_section *uci_lookup_section(struct uci_context *ctx,
					      struct uci_package *p,
					      const char *name)
{
	(void)ctx;
	(void)p;
	if (!name)
		return NULL;
	if (strcmp(name, "settings") == 0)
		return &g_mock_sec;
	if (g_mock_uci.curve_preset && strcmp(name, g_mock_uci.curve_preset) == 0)
		return &g_mock_curve_sec;
	return NULL;
}

static const char *uci_lookup_option_string(struct uci_context *ctx,
					    struct uci_section *s,
					    const char *name)
{
	(void)ctx;
	if (!s || !name)
		return NULL;
	if (s == &g_mock_curve_sec) {
		if (strcmp(name, "point1_temp") == 0)
			return g_mock_uci.point_temp[0];
		if (strcmp(name, "point2_temp") == 0)
			return g_mock_uci.point_temp[1];
		if (strcmp(name, "point3_temp") == 0)
			return g_mock_uci.point_temp[2];
		if (strcmp(name, "point4_temp") == 0)
			return g_mock_uci.point_temp[3];
		if (strcmp(name, "point5_temp") == 0)
			return g_mock_uci.point_temp[4];
		if (strcmp(name, "point1_pwm") == 0)
			return g_mock_uci.point_pwm[0];
		if (strcmp(name, "point2_pwm") == 0)
			return g_mock_uci.point_pwm[1];
		if (strcmp(name, "point3_pwm") == 0)
			return g_mock_uci.point_pwm[2];
		if (strcmp(name, "point4_pwm") == 0)
			return g_mock_uci.point_pwm[3];
		return NULL;
	}
	if (strcmp(name, "mode") == 0)
		return g_mock_uci.mode;
	if (strcmp(name, "manual_pwm") == 0)
		return g_mock_uci.manual_pwm;
	if (strcmp(name, "profile") == 0)
		return g_mock_uci.profile;
	if (strcmp(name, "seasonal_adapt") == 0)
		return g_mock_uci.seasonal_adapt;
	if (strcmp(name, "curve_preset") == 0)
		return g_mock_uci.curve_preset;
	return NULL;
}

#include "airoha-fan-monitor.c"

static void mock_uci_reset(void)
{
	size_t i;

	g_mock_uci.enabled = false;
	g_mock_uci.mode = NULL;
	g_mock_uci.manual_pwm = NULL;
	g_mock_uci.profile = NULL;
	g_mock_uci.seasonal_adapt = NULL;
	g_mock_uci.curve_preset = NULL;
	for (i = 0; i < 5; i++)
		g_mock_uci.point_temp[i] = NULL;
	for (i = 0; i < 4; i++)
		g_mock_uci.point_pwm[i] = NULL;
	g_mock_uci.alloc_calls = 0;
	g_mock_uci.load_calls = 0;
	g_reload_requested = 0;
	g_stop_requested = 0;
	unsetenv("AIROHA_FAN_PROFILE");
	unsetenv("AIROHA_FAN_SEASONAL_ADAPT");
	unsetenv("AIROHA_FAN_MIN_RPM");
	unsetenv("AIROHA_FAN_SEASONAL_COOLDOWN");
	unsetenv("AIROHA_FAN_SUBHEALTH_PATH");
	unsetenv("AIROHA_FAN_PMSG_PATH");
	unsetenv("AIROHA_FAN_SUBHEALTH_COOLDOWN");
}

static void join_path(char *out, size_t sz, const char *dir, const char *name)
{
	size_t dlen = strlen(dir);
	size_t nlen = strlen(name);

	assert(dlen + 1 + nlen + 1 <= sz);
	memcpy(out, dir, dlen);
	out[dlen] = '/';
	memcpy(out + dlen + 1, name, nlen + 1);
}

static void write_file_str(const char *path, const char *s)
{
	int fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0644);
	size_t len = strlen(s);
	ssize_t n;

	assert(fd >= 0);
	n = write(fd, s, len);
	assert(n == (ssize_t)len);
	assert(close(fd) == 0);
}

static void write_file_int(const char *path, int v)
{
	char buf[32];

	snprintf(buf, sizeof(buf), "%d\n", v);
	write_file_str(path, buf);
}

static int read_file_int(const char *path)
{
	char buf[64];
	int fd = open(path, O_RDONLY);
	ssize_t n;
	int val = -999999;

	assert(fd >= 0);
	n = read(fd, buf, sizeof(buf) - 1);
	assert(n > 0);
	buf[n] = '\0';
	assert(close(fd) == 0);
	assert(parse_trimmed_int(buf, &val));
	return val;
}

static bool read_file_all(const char *path, char *buf, size_t sz)
{
	int fd = open(path, O_RDONLY);
	ssize_t n;

	if (fd < 0)
		return false;
	n = read(fd, buf, sz - 1);
	close(fd);
	if (n < 0)
		return false;
	buf[n] = '\0';
	return true;
}

static void mkdir_p(const char *path)
{
	if (mkdir(path, 0755) != 0)
		assert(errno == EEXIST);
}

static void rm_tree_file(const char *dir, const char *name)
{
	char path[PATH_MAX];

	join_path(path, sizeof(path), dir, name);
	(void)unlink(path);
}

struct mock_env {
	char root[256];
	char hwmon[320];
	char nct[384];
	char thermal[320];
	char tz0[384];
	char status[384];
	struct monitor_cfg cfg;
};

static void mock_env_setup(struct mock_env *e, const char *tag)
{
	char attr[PATH_MAX];
	char name[64];
	size_t i;

	memset(e, 0, sizeof(*e));
	snprintf(e->root, sizeof(e->root), "/tmp/test_airoha_fan_%s_%ld", tag, (long)getpid());
	join_path(e->hwmon, sizeof(e->hwmon), e->root, "hwmon");
	join_path(e->nct, sizeof(e->nct), e->hwmon, "hwmon0");
	join_path(e->thermal, sizeof(e->thermal), e->root, "thermal");
	join_path(e->tz0, sizeof(e->tz0), e->thermal, "thermal_zone0");
	join_path(e->status, sizeof(e->status), e->root, "airoha-fan-monitor.status");

	mkdir_p(e->root);
	mkdir_p(e->hwmon);
	mkdir_p(e->nct);
	mkdir_p(e->thermal);
	mkdir_p(e->tz0);

	join_path(attr, sizeof(attr), e->nct, "name");
	write_file_str(attr, "nct7802\n");
	join_path(attr, sizeof(attr), e->nct, "temp1_input");
	write_file_int(attr, 42000);
	join_path(attr, sizeof(attr), e->nct, "temp4_input");
	write_file_int(attr, 40000);
	join_path(attr, sizeof(attr), e->nct, "fan1_input");
	write_file_int(attr, 820);
	join_path(attr, sizeof(attr), e->nct, "pwm1");
	write_file_int(attr, 54);
	join_path(attr, sizeof(attr), e->nct, "pwm1_enable");
	write_file_int(attr, 2);

	for (i = 0; i < STOCK_POINT_COUNT; i++) {
		snprintf(name, sizeof(name), "pwm1_auto_point%zu_temp", i + 1);
		join_path(attr, sizeof(attr), e->nct, name);
		write_file_int(attr, STOCK_TEMPS_MC[i]);
	}
	for (i = 0; i < STOCK_POINT_COUNT - 1; i++) {
		snprintf(name, sizeof(name), "pwm1_auto_point%zu_pwm", i + 1);
		join_path(attr, sizeof(attr), e->nct, name);
		write_file_int(attr, STOCK_PWMS[i]);
	}

	/* cpu-thermal zone for feedforward end-to-end checks */
	join_path(attr, sizeof(attr), e->tz0, "type");
	write_file_str(attr, "cpu-thermal\n");
	join_path(attr, sizeof(attr), e->tz0, "temp");
	write_file_int(attr, 55000);

	e->cfg.hwmon_root = e->hwmon;
	e->cfg.thermal_root = e->thermal;
	e->cfg.uci_confdir = e->root;
	e->cfg.status_path = e->status;
	e->cfg.failsafe_temp_mc = 45000;
	e->cfg.failsafe_samples = 2;
	e->cfg.unstall_samples = 2;
	e->cfg.failsafe_interval_s = 0;
	e->cfg.supervise_after = 1;
	e->cfg.zero_confirm_reads = 0;
	e->cfg.zero_confirm_sleep_s = 0;
	e->cfg.recover_cooldown = 1;
	e->cfg.fan1_min_rpm = FAN1_MIN_RPM_DEFAULT;
	e->cfg.seasonal_cooldown_samples = SEASONAL_COOLDOWN_SAMPLES_DEFAULT;
	e->cfg.monitor_max_samples = 1;
}

static void mock_env_cleanup(const struct mock_env *e)
{
	char attr[64];
	size_t i;

	rm_tree_file(e->nct, "name");
	rm_tree_file(e->nct, "temp1_input");
	rm_tree_file(e->nct, "temp4_input");
	rm_tree_file(e->nct, "fan1_input");
	rm_tree_file(e->nct, "fan1_min");
	rm_tree_file(e->nct, "fan1_alarm");
	rm_tree_file(e->nct, "pwm1_step_up_time");
	rm_tree_file(e->nct, "pwm1_step_down_time");
	rm_tree_file(e->nct, "pwm1");
	rm_tree_file(e->nct, "pwm1_enable");
	rm_tree_file(e->nct, "in0_input");
	rm_tree_file(e->nct, "in1_input");
	for (i = 0; i < STOCK_POINT_COUNT; i++) {
		snprintf(attr, sizeof(attr), "pwm1_auto_point%zu_temp", i + 1);
		rm_tree_file(e->nct, attr);
	}
	for (i = 0; i < STOCK_POINT_COUNT - 1; i++) {
		snprintf(attr, sizeof(attr), "pwm1_auto_point%zu_pwm", i + 1);
		rm_tree_file(e->nct, attr);
	}
	rmdir(e->nct);
	rmdir(e->hwmon);

	rm_tree_file(e->tz0, "type");
	rm_tree_file(e->tz0, "temp");
	rmdir(e->tz0);
	rmdir(e->thermal);

	(void)unlink(e->status);
	rmdir(e->root);
}

static int status_get_int(const char *status_text, const char *key)
{
	const char *p = status_text;
	size_t klen = strlen(key);

	while (*p) {
		if (strncmp(p, key, klen) == 0 && p[klen] == '=') {
			char *end = NULL;
			long v = strtol(p + klen + 1, &end, 10);

			assert(end != p + klen + 1);
			return (int)v;
		}
		while (*p && *p != '\n')
			p++;
		if (*p == '\n')
			p++;
	}
	fprintf(stderr, "missing status key: %s\n", key);
	assert(0);
	return -1;
}

static void test_cfg_and_init_fan(void)
{
	struct monitor_cfg cfg;
	struct mock_env e;
	char attr[PATH_MAX];

	install_signals();

	unsetenv("AIROHA_FAN_STATUS_PATH");
	load_monitor_cfg(&cfg);
	assert(strcmp(cfg.status_path, DEFAULT_STATUS_PATH) == 0);

	setenv("AIROHA_FAN_STATUS_PATH", "", 1);
	load_monitor_cfg(&cfg);
	assert(strcmp(cfg.status_path, "") == 0);
	unsetenv("AIROHA_FAN_STATUS_PATH");

	mock_uci_reset();
	mock_env_setup(&e, "initfan");
	join_path(attr, sizeof(attr), e.nct, "in0_input");
	write_file_int(attr, 3320);
	join_path(attr, sizeof(attr), e.nct, "in1_input");
	write_file_int(attr, 626);

	assert(init_fan(&e.cfg) == 0);
	join_path(attr, sizeof(attr), e.nct, "pwm1_enable");
	assert(read_file_int(attr) == 2);
	join_path(attr, sizeof(attr), e.nct, "pwm1_auto_point1_pwm");
	assert(read_file_int(attr) == 54);
	join_path(attr, sizeof(attr), e.nct, "pwm1_auto_point4_pwm");
	assert(read_file_int(attr) == 199);

	mock_env_cleanup(&e);
	printf("PASS: test_cfg_and_init_fan\n");
}

static void test_feedforward_curve_exact_points(void)
{
	assert(feedforward_pwm_for_temp(62000) == 0);
	assert(feedforward_pwm_for_temp(65000) == 0);
	assert(feedforward_pwm_for_temp(65001) == 95);
	assert(feedforward_pwm_for_temp(70000) == 135);
	assert(feedforward_pwm_for_temp(75000) == 175);
	assert(feedforward_pwm_for_temp(80000) == 215);
	assert(feedforward_pwm_for_temp(85000) == 255);
	assert(feedforward_pwm_for_temp(95000) == 255);
	printf("PASS: test_feedforward_curve_exact_points\n");
}

static void test_compute_feedforward_9_sensors(void)
{
	char dir[256];
	char fpath[PATH_MAX];
	char name[16];
	struct sensor_slot slots[SENS_MAX];
	int i;

	snprintf(dir, sizeof(dir), "/tmp/test_airoha_sens_%ld", (long)getpid());
	mkdir_p(dir);
	init_sensor_slots(slots);

	assert(slots[SENS_NCT_EXT].delta_mc == 0);
	assert(slots[SENS_NCT_INT].delta_mc == 0);
	for (i = SENS_CPU_MAIN; i < SENS_MAX; i++)
		assert(slots[i].delta_mc == 15000);

	/* Populate all 9 sensors: NCT at 50C, CPU/PHY/Wi-Fi at 79C (eff 64C <= 65C). */
	for (i = 0; i < SENS_MAX; i++) {
		snprintf(name, sizeof(name), "s%d", i);
		join_path(fpath, sizeof(fpath), dir, name);
		write_file_int(fpath, i <= SENS_NCT_INT ? 50000 : 79000);
		slots[i].fd = open(fpath, O_RDONLY);
		assert(slots[i].fd >= 0);
	}
	assert(compute_feedforward_temp(slots, 50000) == 64000);

	/* Push Wi-Fi 6G to 81C -> eff 66C (> 65C threshold). */
	snprintf(name, sizeof(name), "s%d", SENS_WIFI_6G);
	join_path(fpath, sizeof(fpath), dir, name);
	write_file_int(fpath, 81000);
	assert(compute_feedforward_temp(slots, 50000) == 66000);

	/* Corrupt one sensor & mark another missing -> must still compute max cleanly. */
	snprintf(name, sizeof(name), "s%d", SENS_CPU_MAIN);
	join_path(fpath, sizeof(fpath), dir, name);
	write_file_str(fpath, "garbage\n");
	close_fd(&slots[SENS_PHY5].fd);
	assert(compute_feedforward_temp(slots, 50000) == 66000);

	/* NCT_EXT at 68C (delta=0) overrides Wi-Fi eff 66C. */
	snprintf(name, sizeof(name), "s%d", SENS_NCT_EXT);
	join_path(fpath, sizeof(fpath), dir, name);
	write_file_int(fpath, 68000);
	assert(compute_feedforward_temp(slots, 50000) == 68000);

	/* M2: Extreme negative / INT_MIN values must NOT underflow to huge positive. */
	snprintf(name, sizeof(name), "s%d", SENS_WIFI_6G);
	join_path(fpath, sizeof(fpath), dir, name);
	write_file_int(fpath, INT_MIN);
	assert(compute_feedforward_temp(slots, 50000) == 68000);

	snprintf(name, sizeof(name), "s%d", SENS_WIFI_5G);
	join_path(fpath, sizeof(fpath), dir, name);
	write_file_int(fpath, INT_MIN + 14999);
	assert(compute_feedforward_temp(slots, 50000) == 68000);

	snprintf(name, sizeof(name), "s%d", SENS_WIFI_2G);
	join_path(fpath, sizeof(fpath), dir, name);
	write_file_int(fpath, -22000);
	assert(compute_feedforward_temp(slots, 50000) == 68000);

	close_sensor_slots(slots);
	for (i = 0; i < SENS_MAX; i++) {
		snprintf(name, sizeof(name), "s%d", i);
		rm_tree_file(dir, name);
	}
	rmdir(dir);
	printf("PASS: test_compute_feedforward_9_sensors\n");
}

static void test_normal_low_temp_and_status_snapshot(void)
{
	struct mock_env e;
	char buf[512];
	char attr[PATH_MAX];

	mock_uci_reset();
	mock_env_setup(&e, "lowtemp");

	/* Present normal in0/in1 rails (S4-05 measured values). */
	join_path(attr, sizeof(attr), e.nct, "in0_input");
	write_file_int(attr, 3328);
	join_path(attr, sizeof(attr), e.nct, "in1_input");
	write_file_int(attr, 622);

	g_stop_requested = 0;
	assert(monitor_fan(&e.cfg) == 0);

	join_path(attr, sizeof(attr), e.nct, "pwm1_enable");
	assert(read_file_int(attr) == 2);
	join_path(attr, sizeof(attr), e.nct, "pwm1");
	assert(read_file_int(attr) == 54);

	assert(read_file_all(e.status, buf, sizeof(buf)));
	assert(status_get_int(buf, "pwm1_enable") == 2);
	assert(status_get_int(buf, "pwm1") == 54);
	assert(status_get_int(buf, "rpm") == 820);
	assert(status_get_int(buf, "ff_active") == 0);
	assert(status_get_int(buf, "forced") == 0);
	assert(status_get_int(buf, "in0_mv") == 3328);
	assert(status_get_int(buf, "in1_mv") == 622);

	/* Test status_path="" disables snapshot. */
	(void)unlink(e.status);
	e.cfg.status_path = "";
	assert(monitor_fan(&e.cfg) == 0);
	assert(access(e.status, F_OK) != 0);

	/* m2: write_status_snapshot returns -1 on unwritable path and 0 on success. */
	{
		struct status_snapshot st;

		memset(&st, 0, sizeof(st));
		assert(write_status_snapshot("/nonexistent_dir_w0_01/status", &st) == -1);
		assert(write_status_snapshot(e.status, &st) == 0);
	}

	mock_env_cleanup(&e);
	printf("PASS: test_normal_low_temp_and_status_snapshot\n");
}

struct step_ctx {
	const char *tz_temp;
	const char *fan_path;
	const char *pwm_path;
	const char *en_path;
	const char *status_path;
	int seen_samples;
};

static void ff_step_cb(long sample, void *raw_ctx)
{
	struct step_ctx *c = (struct step_ctx *)raw_ctx;
	char buf[512];

	c->seen_samples++;
	assert(read_file_all(c->status_path, buf, sizeof(buf)));

	if (sample == 1) {
		/* CPU 90C -> eff 75000 mC -> FF active, pwm=175. */
		assert(status_get_int(buf, "ff_active") == 1);
		assert(status_get_int(buf, "pwm1_enable") == 1);
		assert(status_get_int(buf, "pwm1") == 175);
		/* Next: CPU 78C -> eff 63000 mC (inside hysteresis, stay active). */
		write_file_int(c->tz_temp, 78000);
	} else if (sample == 2) {
		assert(status_get_int(buf, "ff_active") == 1);
		/* Next: CPU 77001 mC -> eff 62001 mC (strictly > 62000, stay active). */
		write_file_int(c->tz_temp, 77001);
	} else if (sample == 3) {
		assert(status_get_int(buf, "ff_active") == 1);
		/* Next: CPU 77000 mC -> eff 62000 mC (exact <= 62000, exit FF). */
		write_file_int(c->tz_temp, 77000);
	} else if (sample == 4) {
		assert(status_get_int(buf, "ff_active") == 0);
		assert(status_get_int(buf, "pwm1_enable") == 2);
		assert(read_file_int(c->en_path) == 2);
	}
}

static void test_feedforward_enter_and_cooldown(void)
{
	struct mock_env e;
	struct nct_fds nct;
	struct sensor_slot slots[SENS_MAX];
	char tz_temp[PATH_MAX], pwm_path[PATH_MAX], en_path[PATH_MAX];
	struct step_ctx ctx;

	mock_uci_reset();
	mock_env_setup(&e, "ff");
	join_path(tz_temp, sizeof(tz_temp), e.tz0, "temp");
	join_path(pwm_path, sizeof(pwm_path), e.nct, "pwm1");
	join_path(en_path, sizeof(en_path), e.nct, "pwm1_enable");

	memset(&ctx, 0, sizeof(ctx));
	ctx.tz_temp = tz_temp;
	ctx.pwm_path = pwm_path;
	ctx.en_path = en_path;
	ctx.status_path = e.status;

	/* Single monitor_fan() session: 90C -> 78C -> 77.001C -> 77.000C (real cooldown). */
	write_file_int(tz_temp, 90000);
	e.cfg.monitor_max_samples = 4;
	g_stop_requested = 0;
	g_test_after_sample_cb = ff_step_cb;
	g_test_after_sample_ctx = &ctx;
	assert(monitor_fan(&e.cfg) == 0);
	g_test_after_sample_cb = NULL;
	g_test_after_sample_ctx = NULL;
	assert(ctx.seen_samples == 4);
	assert(read_file_int(en_path) == 2);

	/* Verify restore_hw_auto_on_exit() fallback when pwm1_enable write fails. */
	nct_fds_init(&nct);
	init_sensor_slots(slots);
	assert(open_nct7802_from_dir(&nct, e.nct));
	close_fd(&nct.pwm1_en_fd);
	nct.pwm1_en_fd = open(en_path, O_RDONLY);
	assert(nct.pwm1_en_fd >= 0);
	write_file_int(pwm_path, 30);
	restore_hw_auto_on_exit(&nct);
	assert(read_file_int(pwm_path) == 255);
	nct_fds_close(&nct);
	close_sensor_slots(slots);

	mock_env_cleanup(&e);
	printf("PASS: test_feedforward_enter_and_cooldown\n");
}

static void manual_ot_step_cb(long sample, void *raw_ctx)
{
	struct step_ctx *c = (struct step_ctx *)raw_ctx;
	char buf[512];

	c->seen_samples++;
	assert(read_file_all(c->status_path, buf, sizeof(buf)));

	if (sample == 1) {
		/* CPU 94999 mC -> eff 79999 mC (< 80000): must NOT force. */
		assert(status_get_int(buf, "manual_forced") == 0);
		assert(status_get_int(buf, "pwm1") == 20);
		/* Next: CPU 95000 mC -> eff 80000 mC (exact >= 80000): FORCE 255. */
		write_file_int(c->tz_temp, 95000);
	} else if (sample == 2) {
		assert(status_get_int(buf, "manual_forced") == 1);
		assert(status_get_int(buf, "pwm1") == 255);
		assert(read_file_int(c->pwm_path) == 255);
		/* Next: CPU 90000 mC -> eff 75000 mC (exact == 75000, NOT < 75000): HOLD 255. */
		write_file_int(c->tz_temp, 90000);
	} else if (sample == 3) {
		assert(status_get_int(buf, "manual_forced") == 1);
		assert(status_get_int(buf, "pwm1") == 255);
		assert(read_file_int(c->pwm_path) == 255);
		/* Next: CPU 89999 mC -> eff 74999 mC (< 75000): RECOVER manual pwm=20. */
		write_file_int(c->tz_temp, 89999);
	} else if (sample == 4) {
		assert(status_get_int(buf, "manual_forced") == 0);
		assert(status_get_int(buf, "pwm1") == 20);
		assert(status_get_int(buf, "pwm1_enable") == 1);
		assert(read_file_int(c->pwm_path) == 20);
	}
}

static void test_manual_mode_overtemp_force(void)
{
	struct mock_env e;
	char tz_temp[PATH_MAX], pwm_path[PATH_MAX], en_path[PATH_MAX];
	struct step_ctx ctx;

	mock_uci_reset();
	g_mock_uci.enabled = true;
	g_mock_uci.mode = "manual";
	g_mock_uci.manual_pwm = "20";

	mock_env_setup(&e, "manualot");
	join_path(tz_temp, sizeof(tz_temp), e.tz0, "temp");
	join_path(pwm_path, sizeof(pwm_path), e.nct, "pwm1");
	join_path(en_path, sizeof(en_path), e.nct, "pwm1_enable");

	memset(&ctx, 0, sizeof(ctx));
	ctx.tz_temp = tz_temp;
	ctx.pwm_path = pwm_path;
	ctx.en_path = en_path;
	ctx.status_path = e.status;

	/* Single monitor_fan() session: 94.999C -> 95.000C -> 90.000C -> 89.999C. */
	write_file_int(en_path, 1);
	write_file_int(pwm_path, 20);
	write_file_int(tz_temp, 94999);
	e.cfg.monitor_max_samples = 4;
	g_stop_requested = 0;
	g_test_after_sample_cb = manual_ot_step_cb;
	g_test_after_sample_ctx = &ctx;
	assert(monitor_fan(&e.cfg) == 0);
	g_test_after_sample_cb = NULL;
	g_test_after_sample_ctx = NULL;
	assert(ctx.seen_samples == 4);

	mock_uci_reset();
	mock_env_cleanup(&e);
	printf("PASS: test_manual_mode_overtemp_force\n");
}

static void tach_step_cb(long sample, void *raw_ctx)
{
	struct step_ctx *c = (struct step_ctx *)raw_ctx;
	char buf[512];

	c->seen_samples++;
	assert(read_file_all(c->status_path, buf, sizeof(buf)));

	if (sample == 1) {
		/* First rpm=0 sample (< failsafe_samples=2): not forced yet. */
		assert(status_get_int(buf, "forced") == 0);
		assert(status_get_int(buf, "rpm") == 0);
	} else if (sample == 2) {
		/* Second rpm=0 sample (>= 2): forced pwm=255. */
		assert(status_get_int(buf, "forced") == 1);
		assert(status_get_int(buf, "pwm1") == 255);
		assert(read_file_int(c->pwm_path) == 255);
		/* Next: fan spins back up to 900 RPM. */
		write_file_int(c->fan_path, 900);
	} else if (sample == 3) {
		/* First rpm>0 sample (unstall=1 < unstall_samples=2): still forced. */
		assert(status_get_int(buf, "forced") == 1);
		assert(status_get_int(buf, "rpm") == 900);
		assert(read_file_int(c->pwm_path) == 255);
	} else if (sample == 4) {
		/* Second rpm>0 sample (unstall=2 >= 2): unstall restored HW auto. */
		assert(status_get_int(buf, "forced") == 0);
		assert(status_get_int(buf, "pwm1_enable") == 2);
		assert(read_file_int(c->en_path) == 2);
	}
}

static void test_tach_stall_and_unstall(void)
{
	struct mock_env e;
	char fan_path[PATH_MAX], pwm_path[PATH_MAX], en_path[PATH_MAX];
	char in0_path[PATH_MAX], in1_path[PATH_MAX];
	char buf[512];
	struct step_ctx ctx;

	mock_uci_reset();
	mock_env_setup(&e, "stall");
	join_path(fan_path, sizeof(fan_path), e.nct, "fan1_input");
	join_path(pwm_path, sizeof(pwm_path), e.nct, "pwm1");
	join_path(en_path, sizeof(en_path), e.nct, "pwm1_enable");

	memset(&ctx, 0, sizeof(ctx));
	ctx.fan_path = fan_path;
	ctx.pwm_path = pwm_path;
	ctx.en_path = en_path;
	ctx.status_path = e.status;

	/* Single monitor_fan() session: 2x rpm=0 (stall -> 255) then 2x rpm=900 (unstall -> auto). */
	write_file_int(fan_path, 0);
	e.cfg.failsafe_samples = 2;
	e.cfg.unstall_samples = 2;
	e.cfg.monitor_max_samples = 4;
	g_stop_requested = 0;
	g_test_after_sample_cb = tach_step_cb;
	g_test_after_sample_ctx = &ctx;
	assert(monitor_fan(&e.cfg) == 0);
	g_test_after_sample_cb = NULL;
	g_test_after_sample_ctx = NULL;
	assert(ctx.seen_samples == 4);
	assert(read_file_int(en_path) == 2);

	/* Voltage out-of-range telemetry must never disrupt fan control. */
	join_path(in0_path, sizeof(in0_path), e.nct, "in0_input");
	join_path(in1_path, sizeof(in1_path), e.nct, "in1_input");
	write_file_int(in0_path, 2800); /* below 3000 mV */
	write_file_int(in1_path, 800);  /* above 750 mV */
	write_file_int(fan_path, 900);
	write_file_int(pwm_path, 54);
	e.cfg.monitor_max_samples = 1;
	assert(monitor_fan(&e.cfg) == 0);
	assert(read_file_int(en_path) == 2);
	assert(read_file_all(e.status, buf, sizeof(buf)));
	assert(status_get_int(buf, "in0_mv") == 2800);
	assert(status_get_int(buf, "in1_mv") == 800);

	mock_env_cleanup(&e);
	printf("PASS: test_tach_stall_and_unstall\n");
}

static void status_get_str(const char *status_text, const char *key, char *out, size_t sz)
{
	const char *p = status_text;
	size_t klen = strlen(key);

	while (*p) {
		if (strncmp(p, key, klen) == 0 && p[klen] == '=') {
			const char *v = p + klen + 1;
			size_t len = 0;

			while (v[len] && v[len] != '\n')
				len++;
			assert(len + 1 <= sz);
			memcpy(out, v, len);
			out[len] = '\0';
			return;
		}
		while (*p && *p != '\n')
			p++;
		if (*p == '\n')
			p++;
	}
	fprintf(stderr, "missing status string key: %s\n", key);
	assert(0);
}

static void test_three_mode_profiles_and_fallback(void)
{
	struct mock_env e;
	struct fan_uci_cfg uci_cfg;
	char attr[PATH_MAX];
	char name[64];
	char buf[1024];
	char prof[32];
	size_t i;

	mock_uci_reset();
	mock_env_setup(&e, "profiles");
	/* Fix ambient at reference 25C so seasonal shift is 0 when checking exact profile points. */
	join_path(attr, sizeof(attr), e.nct, "temp4_input");
	write_file_int(attr, 25000);

	/* 1. Default/balanced equals GRILL-09 A stock points & forbids zero-spin. */
	load_fan_uci(&e.cfg, &uci_cfg);
	assert(uci_cfg.profile == PROFILE_BALANCED);
	assert(init_fan(&e.cfg) == 0);
	for (i = 0; i < STOCK_POINT_COUNT; i++) {
		snprintf(name, sizeof(name), "pwm1_auto_point%zu_temp", i + 1);
		join_path(attr, sizeof(attr), e.nct, name);
		assert(read_file_int(attr) == STOCK_TEMPS_MC[i]);
	}
	for (i = 0; i < STOCK_POINT_COUNT - 1; i++) {
		snprintf(name, sizeof(name), "pwm1_auto_point%zu_pwm", i + 1);
		join_path(attr, sizeof(attr), e.nct, name);
		assert(read_file_int(attr) == STOCK_PWMS[i]);
		assert(read_file_int(attr) >= STOCK_PWM_1);
	}

	/* 2. UCI quiet profile: exact quiet points, pwm[0]>=54, FF exit hard-line at 65C eff. */
	g_mock_uci.enabled = true;
	g_mock_uci.profile = "quiet";
	load_fan_uci(&e.cfg, &uci_cfg);
	assert(uci_cfg.profile == PROFILE_QUIET);
	assert(init_fan(&e.cfg) == 0);
	for (i = 0; i < STOCK_POINT_COUNT; i++) {
		snprintf(name, sizeof(name), "pwm1_auto_point%zu_temp", i + 1);
		join_path(attr, sizeof(attr), e.nct, name);
		assert(read_file_int(attr) == FAN_PROFILES[PROFILE_QUIET].temps_mc[i]);
	}
	for (i = 0; i < STOCK_POINT_COUNT - 1; i++) {
		snprintf(name, sizeof(name), "pwm1_auto_point%zu_pwm", i + 1);
		join_path(attr, sizeof(attr), e.nct, name);
		assert(read_file_int(attr) == FAN_PROFILES[PROFILE_QUIET].pwms[i]);
		assert(read_file_int(attr) >= STOCK_PWM_1);
	}
	assert(feedforward_pwm_for_profile(PROFILE_QUIET, 65000) == 0);
	assert(feedforward_pwm_for_profile(PROFILE_QUIET, 65001) == 95);
	assert(feedforward_pwm_for_profile(PROFILE_QUIET, 85000) == 255);

	/* 3. Env override AIROHA_FAN_PROFILE=turbo overrides UCI quiet without touching /etc. */
	setenv("AIROHA_FAN_PROFILE", "turbo", 1);
	load_fan_uci(&e.cfg, &uci_cfg);
	assert(uci_cfg.profile == PROFILE_TURBO);
	assert(init_fan(&e.cfg) == 0);
	for (i = 0; i < STOCK_POINT_COUNT; i++) {
		snprintf(name, sizeof(name), "pwm1_auto_point%zu_temp", i + 1);
		join_path(attr, sizeof(attr), e.nct, name);
		assert(read_file_int(attr) == FAN_PROFILES[PROFILE_TURBO].temps_mc[i]);
	}
	for (i = 0; i < STOCK_POINT_COUNT - 1; i++) {
		snprintf(name, sizeof(name), "pwm1_auto_point%zu_pwm", i + 1);
		join_path(attr, sizeof(attr), e.nct, name);
		assert(read_file_int(attr) == FAN_PROFILES[PROFILE_TURBO].pwms[i]);
		assert(read_file_int(attr) >= STOCK_PWM_1);
	}
	assert(feedforward_pwm_for_profile(PROFILE_TURBO, 55000) == 0);
	assert(feedforward_pwm_for_profile(PROFILE_TURBO, 55001) == 128);
	assert(feedforward_pwm_for_profile(PROFILE_TURBO, 78000) == 255);

	/* Verify monitor_fan exports turbo profile in status snapshot. */
	e.cfg.monitor_max_samples = 1;
	g_stop_requested = 0;
	assert(monitor_fan(&e.cfg) == 0);
	assert(read_file_all(e.status, buf, sizeof(buf)));
	status_get_str(buf, "profile", prof, sizeof(prof));
	assert(strcmp(prof, "turbo") == 0);

	/* 4. Invalid env value falls back safely to balanced. */
	setenv("AIROHA_FAN_PROFILE", "ludicrous", 1);
	load_fan_uci(&e.cfg, &uci_cfg);
	assert(uci_cfg.profile == PROFILE_BALANCED);
	unsetenv("AIROHA_FAN_PROFILE");

	/* Invalid UCI profile also falls back safely to balanced. */
	g_mock_uci.profile = "nonsense";
	load_fan_uci(&e.cfg, &uci_cfg);
	assert(uci_cfg.profile == PROFILE_BALANCED);

	mock_uci_reset();
	mock_env_cleanup(&e);
	printf("PASS: test_three_mode_profiles_and_fallback\n");
}

struct seasonal_ctx {
	const char *temp4_path;
	const char *pt1_path;
	const char *pt5_path;
	const char *en_path;
	const char *status_path;
	int seen_samples;
};

static void seasonal_step_cb(long sample, void *raw_ctx)
{
	struct seasonal_ctx *c = (struct seasonal_ctx *)raw_ctx;
	char buf[1024];

	c->seen_samples++;
	assert(read_file_all(c->status_path, buf, sizeof(buf)));
	assert(read_file_int(c->en_path) == 2);

	if (sample == 1) {
		/* Baseline 25C -> shift 0, curve unchanged. */
		assert(status_get_int(buf, "ambient_temp4_mc") == 25000);
		assert(status_get_int(buf, "seasonal_shift_mc") == 0);
		assert(read_file_int(c->pt1_path) == 40000);
		assert(read_file_int(c->pt5_path) == 80000);
		/* Small drift +1.5C (< 2C hysteresis): must NOT rewrite I2C. */
		write_file_int(c->temp4_path, 26500);
	} else if (sample == 2) {
		assert(status_get_int(buf, "ambient_temp4_mc") == 26500);
		assert(status_get_int(buf, "seasonal_shift_mc") == 0);
		assert(read_file_int(c->pt1_path) == 40000);
		/* Large jump to summer 40C, but cooldown (3 samples) not elapsed yet. */
		write_file_int(c->temp4_path, 40000);
	} else if (sample == 3) {
		assert(status_get_int(buf, "ambient_temp4_mc") == 40000);
		assert(status_get_int(buf, "seasonal_shift_mc") == 0);
		assert(read_file_int(c->pt1_path) == 40000);
	} else if (sample == 4) {
		/* Cooldown elapsed (4 - 1 >= 3) & delta >= 2C -> applies -5000 mC shift. */
		assert(status_get_int(buf, "ambient_temp4_mc") == 40000);
		assert(status_get_int(buf, "seasonal_shift_mc") == -5000);
		assert(read_file_int(c->pt1_path) == 35000);
		assert(read_file_int(c->pt5_path) == 75000);
		/* Disable seasonal_adapt via env -> immediate rollback to fixed curve. */
		setenv("AIROHA_FAN_SEASONAL_ADAPT", "0", 1);
	} else if (sample == 5) {
		assert(status_get_int(buf, "seasonal_shift_mc") == 0);
		assert(read_file_int(c->pt1_path) == 40000);
		assert(read_file_int(c->pt5_path) == 80000);
	}
}

static void test_seasonal_ambient_adaptation_and_hysteresis(void)
{
	struct mock_env e;
	struct seasonal_ctx ctx;
	int adj[STOCK_POINT_COUNT];
	char temp4_path[PATH_MAX], pt1_path[PATH_MAX], pt5_path[PATH_MAX], en_path[PATH_MAX];

	mock_uci_reset();

	/* Unit checks for shift calculation & curve clamping across seasons. */
	assert(compute_seasonal_shift_mc(true, true, 15000) == 3000);   /* Winter 15C -> +3C cap */
	assert(compute_seasonal_shift_mc(true, true, 25000) == 0);      /* Reference 25C -> 0 */
	assert(compute_seasonal_shift_mc(true, true, 40000) == -5000);  /* Summer 40C -> -5C cap */
	assert(compute_seasonal_shift_mc(true, false, 40000) == 0);     /* Missing temp4 -> Fail-Open */
	assert(compute_seasonal_shift_mc(true, true, 4000) == 0);       /* Below 5C -> Fail-Open */
	assert(compute_seasonal_shift_mc(true, true, 70000) == 0);      /* Above 65C -> Fail-Open */
	assert(compute_seasonal_shift_mc(false, true, 40000) == 0);     /* Disabled -> 0 */

	/* Winter +3000 mC on quiet profile: point5 MUST stay <= 80000 mC and strictly ascending. */
	build_adjusted_curve(FAN_PROFILES[PROFILE_QUIET].temps_mc, 3000, adj);
	assert(curve_temps_valid(adj));
	assert(adj[0] == 48000);
	assert(adj[1] == 58000);
	assert(adj[2] == 66500);
	assert(adj[3] == 73000);
	assert(adj[4] == 80000);

	/* Summer -5000 mC on turbo profile: point0 >= 30000 mC, strictly ascending. */
	build_adjusted_curve(FAN_PROFILES[PROFILE_TURBO].temps_mc, -5000, adj);
	assert(curve_temps_valid(adj));
	assert(adj[0] == 30000);
	assert(adj[4] == 70000);

	/* End-to-end hysteresis + cooldown + instant disable rollback in monitor_fan(). */
	mock_env_setup(&e, "seasonal");
	join_path(temp4_path, sizeof(temp4_path), e.nct, "temp4_input");
	join_path(pt1_path, sizeof(pt1_path), e.nct, "pwm1_auto_point1_temp");
	join_path(pt5_path, sizeof(pt5_path), e.nct, "pwm1_auto_point5_temp");
	join_path(en_path, sizeof(en_path), e.nct, "pwm1_enable");
	write_file_int(temp4_path, 25000);

	memset(&ctx, 0, sizeof(ctx));
	ctx.temp4_path = temp4_path;
	ctx.pt1_path = pt1_path;
	ctx.pt5_path = pt5_path;
	ctx.en_path = en_path;
	ctx.status_path = e.status;

	e.cfg.seasonal_cooldown_samples = 3;
	e.cfg.monitor_max_samples = 5;
	g_stop_requested = 0;
	g_test_after_sample_cb = seasonal_step_cb;
	g_test_after_sample_ctx = &ctx;
	assert(monitor_fan(&e.cfg) == 0);
	g_test_after_sample_cb = NULL;
	g_test_after_sample_ctx = NULL;
	assert(ctx.seen_samples == 5);
	assert(read_file_int(en_path) == 2);

	mock_uci_reset();
	mock_env_cleanup(&e);
	printf("PASS: test_seasonal_ambient_adaptation_and_hysteresis\n");
}

static void test_canon010_fan1_min_alarm_and_acoustic_ramp(void)
{
	struct mock_env e;
	char fan_min_path[PATH_MAX], fan_alarm_path[PATH_MAX];
	char step_up_path[PATH_MAX], step_down_path[PATH_MAX];
	char fan_path[PATH_MAX], pwm_path[PATH_MAX], en_path[PATH_MAX];
	char buf[1024];

	mock_uci_reset();
	mock_env_setup(&e, "canon010");
	join_path(fan_min_path, sizeof(fan_min_path), e.nct, "fan1_min");
	join_path(fan_alarm_path, sizeof(fan_alarm_path), e.nct, "fan1_alarm");
	join_path(step_up_path, sizeof(step_up_path), e.nct, "pwm1_step_up_time");
	join_path(step_down_path, sizeof(step_down_path), e.nct, "pwm1_step_down_time");
	join_path(fan_path, sizeof(fan_path), e.nct, "fan1_input");
	join_path(pwm_path, sizeof(pwm_path), e.nct, "pwm1");
	join_path(en_path, sizeof(en_path), e.nct, "pwm1_enable");

	/* 1. Missing optional nodes -> 100% Fail-Open, fan1_alarm=-1 in status. */
	e.cfg.monitor_max_samples = 1;
	g_stop_requested = 0;
	assert(monitor_fan(&e.cfg) == 0);
	assert(read_file_all(e.status, buf, sizeof(buf)));
	assert(status_get_int(buf, "fan1_alarm") == -1);
	assert(read_file_int(en_path) == 2);

	/* 2. Present optional nodes: fan1_min + acoustic ramp written per profile. */
	write_file_int(fan_min_path, 0);
	write_file_int(fan_alarm_path, 0);
	write_file_int(step_up_path, 0);
	write_file_int(step_down_path, 0);

	setenv("AIROHA_FAN_PROFILE", "quiet", 1);
	assert(init_fan(&e.cfg) == 0);
	assert(read_file_int(fan_min_path) == FAN1_MIN_RPM_DEFAULT);
	assert(read_file_int(step_up_path) == QUIET_STEP_UP_MS);
	assert(read_file_int(step_down_path) == QUIET_STEP_DOWN_MS);

	/* AIROHA_FAN_MIN_RPM=0 skips overwriting fan1_min. */
	write_file_int(fan_min_path, 450);
	e.cfg.fan1_min_rpm = 0;
	setenv("AIROHA_FAN_PROFILE", "turbo", 1);
	assert(init_fan(&e.cfg) == 0);
	assert(read_file_int(fan_min_path) == 450);
	assert(read_file_int(step_up_path) == TURBO_STEP_UP_MS);
	assert(read_file_int(step_down_path) == TURBO_STEP_DOWN_MS);
	e.cfg.fan1_min_rpm = FAN1_MIN_RPM_DEFAULT;
	unsetenv("AIROHA_FAN_PROFILE");

	/* 3. fan1_alarm=1 with rpm>0: logs warning, reports fan1_alarm=1, does NOT force 255. */
	write_file_int(fan_alarm_path, 1);
	write_file_int(fan_path, 650);
	write_file_int(pwm_path, 54);
	e.cfg.failsafe_samples = 2;
	e.cfg.monitor_max_samples = 1;
	g_stop_requested = 0;
	assert(monitor_fan(&e.cfg) == 0);
	assert(read_file_all(e.status, buf, sizeof(buf)));
	assert(status_get_int(buf, "fan1_alarm") == 1);
	assert(status_get_int(buf, "forced") == 0);
	assert(read_file_int(en_path) == 2);

	/* 4. fan1_alarm=1 with rpm==0: accelerates stall confirmation (triggers on sample 1). */
	write_file_int(fan_path, 0);
	write_file_int(pwm_path, 54);
	e.cfg.failsafe_samples = 2;
	e.cfg.monitor_max_samples = 1;
	g_stop_requested = 0;
	assert(monitor_fan(&e.cfg) == 0);
	assert(read_file_all(e.status, buf, sizeof(buf)));
	assert(status_get_int(buf, "fan1_alarm") == 1);
	assert(status_get_int(buf, "forced") == 1);
	assert(status_get_int(buf, "pwm1") == 255);
	/* Exit failsafe must still restore pwm1_enable=2 cleanly. */
	assert(read_file_int(en_path) == 2);

	mock_uci_reset();
	mock_env_cleanup(&e);
	printf("PASS: test_canon010_fan1_min_alarm_and_acoustic_ramp\n");
}

static void test_voltage_rails_volt_ok_and_no_disruption(void)
{
	struct mock_env e;
	char in0_path[PATH_MAX], in1_path[PATH_MAX], en_path[PATH_MAX];
	char buf[1024];

	mock_uci_reset();
	mock_env_setup(&e, "voltok");
	join_path(in0_path, sizeof(in0_path), e.nct, "in0_input");
	join_path(in1_path, sizeof(in1_path), e.nct, "in1_input");
	join_path(en_path, sizeof(en_path), e.nct, "pwm1_enable");

	/* Missing rails -> Fail-Open volt_ok=1, in0_mv=-1, in1_mv=-1. */
	e.cfg.monitor_max_samples = 1;
	g_stop_requested = 0;
	assert(monitor_fan(&e.cfg) == 0);
	assert(read_file_all(e.status, buf, sizeof(buf)));
	assert(status_get_int(buf, "volt_ok") == 1);
	assert(status_get_int(buf, "in0_mv") == -1);
	assert(status_get_int(buf, "in1_mv") == -1);
	assert(read_file_int(en_path) == 2);

	/* Nominal S4-05 rails (in0=3324 mV, in1=624 mV static divider) -> volt_ok=1. */
	write_file_int(in0_path, 3324);
	write_file_int(in1_path, 624);
	assert(monitor_fan(&e.cfg) == 0);
	assert(read_file_all(e.status, buf, sizeof(buf)));
	assert(status_get_int(buf, "volt_ok") == 1);
	assert(status_get_int(buf, "in0_mv") == 3324);
	assert(status_get_int(buf, "in1_mv") == 624);
	assert(read_file_int(en_path) == 2);

	/* in0 out of range -> volt_ok=0, fan control undisturbed (pwm1_enable=2). */
	write_file_int(in0_path, 2900);
	assert(monitor_fan(&e.cfg) == 0);
	assert(read_file_all(e.status, buf, sizeof(buf)));
	assert(status_get_int(buf, "volt_ok") == 0);
	assert(read_file_int(en_path) == 2);

	/* in0 nominal, in1 static divider rail out of range -> volt_ok=0, fan undisturbed. */
	write_file_int(in0_path, 3324);
	write_file_int(in1_path, 450);
	assert(monitor_fan(&e.cfg) == 0);
	assert(read_file_all(e.status, buf, sizeof(buf)));
	assert(status_get_int(buf, "volt_ok") == 0);
	assert(read_file_int(en_path) == 2);

	mock_uci_reset();
	mock_env_cleanup(&e);
	printf("PASS: test_voltage_rails_volt_ok_and_no_disruption\n");
}

static void test_status_snapshot_all_fields_no_truncation(void)
{
	struct mock_env e;
	struct status_snapshot st;
	char buf[1024], tmp_path[PATH_MAX], prof[32];

	mock_uci_reset();
	mock_env_setup(&e, "snapshot");

	memset(&st, 0, sizeof(st));
	st.pwm1_enable = 2;
	st.pwm1 = 69;
	st.rpm = 824;
	st.temp1_mc = 48000;
	st.eff_temp_mc = 52000;
	st.ff_active = false;
	st.forced = false;
	st.manual_forced = false;
	st.in0_mv = 3326;
	st.in1_mv = 625;
	st.profile = PROFILE_QUIET;
	st.ambient_temp4_mc = 38000;
	st.seasonal_shift_mc = -4333;
	st.fan1_alarm = 0;
	st.volt_ok = true;

	assert(write_status_snapshot(e.status, &st) == 0);
	snprintf(tmp_path, sizeof(tmp_path), "%s.tmp.%ld", e.status, (long)getpid());
	assert(access(tmp_path, F_OK) != 0); /* temp file atomically renamed away */

	assert(read_file_all(e.status, buf, sizeof(buf)));
	assert(status_get_int(buf, "mono_s") >= 0);
	assert(status_get_int(buf, "pwm1_enable") == 2);
	assert(status_get_int(buf, "pwm1") == 69);
	assert(status_get_int(buf, "rpm") == 824);
	assert(status_get_int(buf, "temp1_mc") == 48000);
	assert(status_get_int(buf, "eff_temp_mc") == 52000);
	assert(status_get_int(buf, "ff_active") == 0);
	assert(status_get_int(buf, "forced") == 0);
	assert(status_get_int(buf, "manual_forced") == 0);
	assert(status_get_int(buf, "in0_mv") == 3326);
	assert(status_get_int(buf, "in1_mv") == 625);
	status_get_str(buf, "profile", prof, sizeof(prof));
	assert(strcmp(prof, "quiet") == 0);
	assert(status_get_int(buf, "ambient_temp4_mc") == 38000);
	assert(status_get_int(buf, "seasonal_shift_mc") == -4333);
	assert(status_get_int(buf, "fan1_alarm") == 0);
	assert(status_get_int(buf, "volt_ok") == 1);

	mock_uci_reset();
	mock_env_cleanup(&e);
	printf("PASS: test_status_snapshot_all_fields_no_truncation\n");
}

static void test_canon106_no_unconditional_uci_reload_on_steady_poll(void)
{
	struct mock_env e;
	char fan_cfg[PATH_MAX];
	char buf[1024];

	mock_uci_reset();
	mock_env_setup(&e, "steadyuci");
	join_path(fan_cfg, sizeof(fan_cfg), e.root, "fan");
	write_file_str(fan_cfg, "config fan settings\n\toption profile balanced\n");
	g_mock_uci.enabled = true;
	g_mock_uci.profile = "balanced";

	e.cfg.monitor_max_samples = 6;
	assert(monitor_fan(&e.cfg) == 0);

	assert(g_mock_uci.alloc_calls == 1);
	assert(g_mock_uci.load_calls == 1);
	assert(read_file_all(e.status, buf, sizeof(buf)));
	assert(status_get_int(buf, "uci_reloads") == 1);
	assert(status_get_int(buf, "subhealth_dumps") == 0);

	(void)unlink(fan_cfg);
	mock_uci_reset();
	mock_env_cleanup(&e);
	printf("PASS: test_canon106_no_unconditional_uci_reload_on_steady_poll\n");
}

struct reload_ctx {
	const char *fan_cfg;
	const char *fan_cfg_new;
	const char *status_path;
	const char *pt1_path;
	const char *en_path;
	const char *temp4_path;
	int seen_samples;
};

static void reload_step_cb(long sample, void *raw_ctx)
{
	struct reload_ctx *c = (struct reload_ctx *)raw_ctx;
	char buf[1024], prof[32];

	c->seen_samples++;
	assert(read_file_all(c->status_path, buf, sizeof(buf)));

	if (sample == 1) {
		assert(status_get_int(buf, "uci_reloads") == 1);
		status_get_str(buf, "profile", prof, sizeof(prof));
		assert(strcmp(prof, "balanced") == 0);
		assert(read_file_int(c->pt1_path) == STOCK_TEMP_1_MC);

		/* Atomic rename replaces inode & size/mtime -> triggers on-demand reload. */
		write_file_str(c->fan_cfg_new, "config fan settings\n\toption profile quiet\n# changed\n");
		assert(rename(c->fan_cfg_new, c->fan_cfg) == 0);
		g_mock_uci.profile = "quiet";
	} else if (sample == 2) {
		assert(status_get_int(buf, "uci_reloads") == 2);
		status_get_str(buf, "profile", prof, sizeof(prof));
		assert(strcmp(prof, "quiet") == 0);
		assert(read_file_int(c->pt1_path) == QUIET_TEMP_1_MC);
		assert(read_file_int(c->en_path) == 2);
	} else if (sample == 3) {
		/* No file change -> 0 additional UCI loads. */
		assert(status_get_int(buf, "uci_reloads") == 2);
		/* Raise real SIGHUP without modifying file -> must reload AND NOT exit. */
		g_mock_uci.profile = "turbo";
		/* Also shift ambient to 40C during cooldown: SIGHUP must bypass seasonal cooldown. */
		write_file_int(c->temp4_path, 40000);
		assert(raise(SIGHUP) == 0);
	} else if (sample == 4) {
		assert(g_stop_requested == 0);
		assert(status_get_int(buf, "uci_reloads") == 3);
		status_get_str(buf, "profile", prof, sizeof(prof));
		assert(strcmp(prof, "turbo") == 0);
		assert(status_get_int(buf, "seasonal_shift_mc") == -5000);
		assert(read_file_int(c->pt1_path) == 30000); /* TURBO 35000 - 5000 = 30000 */
		assert(read_file_int(c->en_path) == 2);
	}
}

static void test_canon106_reload_on_mtime_inode_change_and_sighup(void)
{
	struct mock_env e;
	struct reload_ctx ctx;
	char fan_cfg[PATH_MAX], fan_cfg_new[PATH_MAX];
	char pt1_path[PATH_MAX], en_path[PATH_MAX], temp4_path[PATH_MAX];

	install_signals();
	mock_uci_reset();
	mock_env_setup(&e, "reload");

	join_path(fan_cfg, sizeof(fan_cfg), e.root, "fan");
	join_path(fan_cfg_new, sizeof(fan_cfg_new), e.root, "fan.new");
	join_path(pt1_path, sizeof(pt1_path), e.nct, "pwm1_auto_point1_temp");
	join_path(en_path, sizeof(en_path), e.nct, "pwm1_enable");
	join_path(temp4_path, sizeof(temp4_path), e.nct, "temp4_input");

	write_file_int(temp4_path, 25000);
	write_file_str(fan_cfg, "config fan settings\n\toption profile balanced\n");
	g_mock_uci.enabled = true;
	g_mock_uci.profile = "balanced";

	memset(&ctx, 0, sizeof(ctx));
	ctx.fan_cfg = fan_cfg;
	ctx.fan_cfg_new = fan_cfg_new;
	ctx.status_path = e.status;
	ctx.pt1_path = pt1_path;
	ctx.en_path = en_path;
	ctx.temp4_path = temp4_path;

	e.cfg.seasonal_cooldown_samples = 100;
	e.cfg.monitor_max_samples = 4;
	g_test_after_sample_cb = reload_step_cb;
	g_test_after_sample_ctx = &ctx;
	assert(monitor_fan(&e.cfg) == 0);
	g_test_after_sample_cb = NULL;
	g_test_after_sample_ctx = NULL;

	assert(ctx.seen_samples == 4);
	assert(g_mock_uci.alloc_calls == 3);
	assert(g_stop_requested == 0);

	(void)unlink(fan_cfg);
	(void)unlink(fan_cfg_new);
	mock_uci_reset();
	mock_env_cleanup(&e);
	printf("PASS: test_canon106_reload_on_mtime_inode_change_and_sighup\n");
}

struct subhealth_ctx {
	const char *in0_path;
	const char *in1_path;
	const char *tz_temp;
	const char *status_path;
	const char *sh_path;
	const char *pmsg_path;
	int seen_samples;
};

static size_t count_lines(const char *s)
{
	size_t n = 0;

	while (*s) {
		if (*s == '\n')
			n++;
		s++;
	}
	return n;
}

static void subhealth_step_cb(long sample, void *raw_ctx)
{
	struct subhealth_ctx *c = (struct subhealth_ctx *)raw_ctx;
	char buf[1024];

	c->seen_samples++;
	assert(read_file_all(c->status_path, buf, sizeof(buf)));

	if (sample <= 9) {
		/* Nominal 9 samples (wraps 8-slot ring cleanly) -> 0 dumps. */
		assert(status_get_int(buf, "subhealth_dumps") == 0);
		if (sample == 9) {
			/* Sample 10: trigger voltage sag (in0=2850 mV). */
			write_file_int(c->in0_path, 2850);
		}
	} else if (sample == 10) {
		assert(status_get_int(buf, "subhealth_dumps") == 1);
		/* Sample 11: same volt fault within cooldown -> must NOT dump again. */
	} else if (sample == 11) {
		assert(status_get_int(buf, "subhealth_dumps") == 1);
		/* Sample 12: escalate with overtemp (CPU 95C -> eff 80000 mC) -> new fault bit dumps! */
		write_file_int(c->tz_temp, 95000);
	} else if (sample == 12) {
		assert(status_get_int(buf, "subhealth_dumps") == 2);
		/* Sample 13: same combined fault within cooldown -> no dump. */
	} else if (sample == 13) {
		assert(status_get_int(buf, "subhealth_dumps") == 2);
	}
}

static void test_canon120_subhealth_ring_pmsg_and_cooldown(void)
{
	struct mock_env e;
	struct subhealth_ctx ctx;
	char in0_path[PATH_MAX], in1_path[PATH_MAX], tz_temp[PATH_MAX], en_path[PATH_MAX];
	char sh_path[PATH_MAX], pmsg_path[PATH_MAX];
	char pmsg_buf[4096], sh_buf[2048], status_buf[1024];
	char *line1, *line2;

	mock_uci_reset();
	mock_env_setup(&e, "subhealth");
	join_path(in0_path, sizeof(in0_path), e.nct, "in0_input");
	join_path(in1_path, sizeof(in1_path), e.nct, "in1_input");
	join_path(tz_temp, sizeof(tz_temp), e.tz0, "temp");
	join_path(en_path, sizeof(en_path), e.nct, "pwm1_enable");
	join_path(sh_path, sizeof(sh_path), e.root, "subhealth.txt");
	join_path(pmsg_path, sizeof(pmsg_path), e.root, "pmsg0.mock");

	write_file_int(in0_path, 3324);
	write_file_int(in1_path, 624);
	write_file_str(pmsg_path, "");

	memset(&ctx, 0, sizeof(ctx));
	ctx.in0_path = in0_path;
	ctx.in1_path = in1_path;
	ctx.tz_temp = tz_temp;
	ctx.status_path = e.status;
	ctx.sh_path = sh_path;
	ctx.pmsg_path = pmsg_path;

	e.cfg.subhealth_path = sh_path;
	e.cfg.pmsg_path = pmsg_path;
	e.cfg.subhealth_cooldown_samples = 38;
	e.cfg.monitor_max_samples = 13;
	g_test_after_sample_cb = subhealth_step_cb;
	g_test_after_sample_ctx = &ctx;
	assert(monitor_fan(&e.cfg) == 0);
	g_test_after_sample_cb = NULL;
	g_test_after_sample_ctx = NULL;
	assert(ctx.seen_samples == 13);

	/* Verify pmsg0 got exactly 2 records, each <= 1536 B, with honest in1_static_mv & 8-slot order. */
	assert(read_file_all(pmsg_path, pmsg_buf, sizeof(pmsg_buf)));
	assert(count_lines(pmsg_buf) == 2);
	line1 = pmsg_buf;
	line2 = strchr(line1, '\n');
	assert(line2 != NULL);
	assert((size_t)(line2 - line1 + 1) <= SUBHEALTH_RECORD_MAX_BYTES);
	line2++;
	assert(strlen(line2) <= SUBHEALTH_RECORD_MAX_BYTES);
	assert(strstr(line1, "XR1710G_SUBHEALTH reason=0x1 ") == line1);
	assert(strstr(line1, "in1_static_mv=624 ") != NULL);
	assert(strstr(line1, "hist_n=8 hist=3:") != NULL); /* samples 3..10 in chronological order */
	assert(strstr(line2, "XR1710G_SUBHEALTH reason=0x3 ") == line2);
	assert(strstr(line2, "max_zone=cpu-thermal ") != NULL);
	assert(strstr(line2, "hist_n=8 hist=5:") != NULL); /* samples 5..12 in chronological order */

	/* Verify /run subhealth file has latest record cleanly terminated with newline. */
	assert(read_file_all(sh_path, sh_buf, sizeof(sh_buf)));
	assert(strlen(sh_buf) <= SUBHEALTH_RECORD_MAX_BYTES);
	assert(sh_buf[strlen(sh_buf) - 1] == '\n');
	assert(strstr(sh_buf, "XR1710G_SUBHEALTH reason=0x3 ") == sh_buf);

	/* Fail-Open check: missing/unwritable pmsg0 must NEVER disrupt fan control. */
	e.cfg.pmsg_path = "/nonexistent_w3t01_pmsg/pmsg0";
	e.cfg.subhealth_path = "";
	e.cfg.monitor_max_samples = 1;
	write_file_int(tz_temp, 55000);
	write_file_int(in0_path, 2800);
	assert(monitor_fan(&e.cfg) == 0);
	assert(read_file_int(en_path) == 2);
	assert(read_file_all(e.status, status_buf, sizeof(status_buf)));
	assert(status_get_int(status_buf, "volt_ok") == 0);
	assert(status_get_int(status_buf, "subhealth_dumps") == 0);

	(void)unlink(sh_path);
	(void)unlink(pmsg_path);
	mock_uci_reset();
	mock_env_cleanup(&e);
	printf("PASS: test_canon120_subhealth_ring_pmsg_and_cooldown\n");
}

static void test_canon120_pmsg_symlink_refused(void)
{
	struct mock_env e;
	char in0_path[PATH_MAX], en_path[PATH_MAX];
	char victim_pmsg[PATH_MAX], victim_sh[PATH_MAX];
	char link_pmsg[PATH_MAX], link_sh[PATH_MAX];
	char buf[1024];

	mock_uci_reset();
	mock_env_setup(&e, "symlink");
	join_path(in0_path, sizeof(in0_path), e.nct, "in0_input");
	join_path(en_path, sizeof(en_path), e.nct, "pwm1_enable");
	join_path(victim_pmsg, sizeof(victim_pmsg), e.root, "victim_pmsg");
	join_path(victim_sh, sizeof(victim_sh), e.root, "victim_sh");
	join_path(link_pmsg, sizeof(link_pmsg), e.root, "link_pmsg");
	join_path(link_sh, sizeof(link_sh), e.root, "link_sh");

	write_file_str(victim_pmsg, "KEEP_PMSG");
	write_file_str(victim_sh, "KEEP_SH");
	assert(symlink(victim_pmsg, link_pmsg) == 0);
	assert(symlink(victim_sh, link_sh) == 0);
	write_file_int(in0_path, 2800); /* trigger SUBHEALTH_VOLT_RAIL */

	e.cfg.pmsg_path = link_pmsg;
	e.cfg.subhealth_path = link_sh;
	e.cfg.monitor_max_samples = 1;
	assert(monitor_fan(&e.cfg) == 0);

	/* Both symlinks refused; victims untouched; fan control uninterrupted. */
	assert(read_file_int(en_path) == 2);
	assert(read_file_all(victim_pmsg, buf, sizeof(buf)));
	assert(strcmp(buf, "KEEP_PMSG") == 0);
	assert(read_file_all(victim_sh, buf, sizeof(buf)));
	assert(strcmp(buf, "KEEP_SH") == 0);
	assert(read_file_all(e.status, buf, sizeof(buf)));
	assert(status_get_int(buf, "subhealth_dumps") == 0);

	(void)unlink(link_pmsg);
	(void)unlink(link_sh);
	(void)unlink(victim_pmsg);
	(void)unlink(victim_sh);
	mock_uci_reset();
	mock_env_cleanup(&e);
	printf("PASS: test_canon120_pmsg_symlink_refused\n");
}

static void test_status_snapshot_backward_compat_plus_w3_fields(void)
{
	struct mock_env e;
	struct status_snapshot st;
	char buf[1024], prof[32];

	mock_uci_reset();
	mock_env_setup(&e, "w3status");

	memset(&st, 0, sizeof(st));
	st.pwm1_enable = 2;
	st.pwm1 = 95;
	st.rpm = 1420;
	st.temp1_mc = 56000;
	st.eff_temp_mc = 63000;
	st.ff_active = false;
	st.forced = false;
	st.manual_forced = false;
	st.in0_mv = 3322;
	st.in1_mv = 623;
	st.profile = PROFILE_BALANCED;
	st.ambient_temp4_mc = 32000;
	st.seasonal_shift_mc = -2333;
	st.fan1_alarm = 0;
	st.volt_ok = true;
	st.uci_reloads = 4;
	st.subhealth_dumps = 2;

	assert(write_status_snapshot(e.status, &st) == 0);
	assert(read_file_all(e.status, buf, sizeof(buf)));
	assert(status_get_int(buf, "mono_s") >= 0);
	assert(status_get_int(buf, "pwm1_enable") == 2);
	assert(status_get_int(buf, "pwm1") == 95);
	assert(status_get_int(buf, "rpm") == 1420);
	assert(status_get_int(buf, "temp1_mc") == 56000);
	assert(status_get_int(buf, "eff_temp_mc") == 63000);
	assert(status_get_int(buf, "ff_active") == 0);
	assert(status_get_int(buf, "forced") == 0);
	assert(status_get_int(buf, "manual_forced") == 0);
	assert(status_get_int(buf, "in0_mv") == 3322);
	assert(status_get_int(buf, "in1_mv") == 623);
	status_get_str(buf, "profile", prof, sizeof(prof));
	assert(strcmp(prof, "balanced") == 0);
	assert(status_get_int(buf, "ambient_temp4_mc") == 32000);
	assert(status_get_int(buf, "seasonal_shift_mc") == -2333);
	assert(status_get_int(buf, "fan1_alarm") == 0);
	assert(status_get_int(buf, "volt_ok") == 1);
	assert(status_get_int(buf, "uci_reloads") == 4);
	assert(status_get_int(buf, "subhealth_dumps") == 2);
	assert(buf[strlen(buf) - 1] == '\n');

	mock_uci_reset();
	mock_env_cleanup(&e);
	printf("PASS: test_status_snapshot_backward_compat_plus_w3_fields\n");
}

static long mono_ms_now(void)
{
	struct timespec ts;

	assert(clock_gettime(CLOCK_MONOTONIC, &ts) == 0);
	return (long)ts.tv_sec * 1000L + ts.tv_nsec / 1000000L;
}

struct w3_m13_missing_ctx {
	const char *nct_name_path;
	const char *pt1_path;
	const char *en_path;
	long t_sample1_ms;
	long t_sample2_ms;
	int seen_samples;
};

static void w3_m13_missing_step_cb(long sample, void *raw_ctx)
{
	struct w3_m13_missing_ctx *c = (struct w3_m13_missing_ctx *)raw_ctx;

	c->seen_samples++;
	if (sample == 1) {
		/* W3-M13: SIGHUP was pending while !nct.valid; must be consumed before sleeping! */
		assert(g_reload_requested == 0);
		assert(g_mock_uci.load_calls == 1);
		c->t_sample1_ms = mono_ms_now();
	} else if (sample == 2) {
		/* Must have actually slept >= 900ms instead of 0ms busy-spin, and no extra UCI load. */
		c->t_sample2_ms = mono_ms_now();
		assert(c->t_sample2_ms - c->t_sample1_ms >= 900);
		assert(g_reload_requested == 0);
		assert(g_mock_uci.load_calls == 1);
		/* Bring nct7802 online for sample 3 (late bind) -> pending turbo curve must apply. */
		write_file_str(c->nct_name_path, "nct7802\n");
	} else if (sample == 3) {
		assert(g_reload_requested == 0);
		assert(read_file_int(c->en_path) == 2);
		assert(read_file_int(c->pt1_path) == TURBO_TEMP_1_MC);
	}
}

static void test_w3_m13_sighup_missing_sensor_no_busy_spin(void)
{
	struct mock_env e;
	struct w3_m13_missing_ctx ctx;
	char name_path[PATH_MAX], pt1_path[PATH_MAX], en_path[PATH_MAX], temp4_path[PATH_MAX];

	install_signals();
	mock_uci_reset();
	mock_env_setup(&e, "w3m13miss");

	join_path(name_path, sizeof(name_path), e.nct, "name");
	join_path(pt1_path, sizeof(pt1_path), e.nct, "pwm1_auto_point1_temp");
	join_path(en_path, sizeof(en_path), e.nct, "pwm1_enable");
	join_path(temp4_path, sizeof(temp4_path), e.nct, "temp4_input");

	/* Hide nct7802 so !nct.valid triggers early exit to next_sample. */
	write_file_str(name_path, "other_sensor\n");
	write_file_int(temp4_path, 25000);

	g_mock_uci.enabled = true;
	g_mock_uci.profile = "turbo";
	g_reload_requested = 1;

	memset(&ctx, 0, sizeof(ctx));
	ctx.nct_name_path = name_path;
	ctx.pt1_path = pt1_path;
	ctx.en_path = en_path;

	e.cfg.failsafe_interval_s = 1;
	e.cfg.monitor_max_samples = 3;
	g_test_after_sample_cb = w3_m13_missing_step_cb;
	g_test_after_sample_ctx = &ctx;
	assert(monitor_fan(&e.cfg) == 0);
	g_test_after_sample_cb = NULL;
	g_test_after_sample_ctx = NULL;

	assert(ctx.seen_samples == 3);
	assert(g_reload_requested == 0);

	mock_uci_reset();
	mock_env_cleanup(&e);
	printf("PASS: test_w3_m13_sighup_missing_sensor_no_busy_spin\n");
}

struct w3_m13_readfail_ctx {
	const char *temp1_path;
	const char *temp4_path;
	const char *pt1_path;
	const char *en_path;
	const char *status_path;
	long t_sample2_ms;
	long t_sample3_ms;
	int seen_samples;
};

static void w3_m13_readfail_step_cb(long sample, void *raw_ctx)
{
	struct w3_m13_readfail_ctx *c = (struct w3_m13_readfail_ctx *)raw_ctx;
	char buf[1024], prof[32];

	c->seen_samples++;
	if (sample == 1) {
		assert(read_file_all(c->status_path, buf, sizeof(buf)));
		assert(status_get_int(buf, "uci_reloads") == 1);
		assert(read_file_int(c->pt1_path) == STOCK_TEMP_1_MC);
		/* Break temp1_input (read_sample() fails) and inject SIGHUP with turbo + 40C ambient. */
		write_file_str(c->temp1_path, "corrupt\n");
		write_file_int(c->temp4_path, 40000);
		g_mock_uci.profile = "turbo";
		assert(raise(SIGHUP) == 0);
	} else if (sample == 2) {
		/* W3-M13: read_sample() failed -> goto next_sample must still consume SIGHUP! */
		assert(g_reload_requested == 0);
		assert(g_mock_uci.load_calls == 2);
		c->t_sample2_ms = mono_ms_now();
		/* Restore temp1_input for sample 3 so deferred SIGHUP config applies immediately. */
		write_file_int(c->temp1_path, 42000);
	} else if (sample == 3) {
		c->t_sample3_ms = mono_ms_now();
		/* Proves sleep_interruptible(1) slept cleanly after sample 2 (no 0ms spin). */
		assert(c->t_sample3_ms - c->t_sample2_ms >= 900);
		assert(g_reload_requested == 0);
		assert(read_file_int(c->en_path) == 2);
		/* Deferred SIGHUP bypassed seasonal cooldown: TURBO 35000 - 5000 = 30000 mC. */
		assert(read_file_int(c->pt1_path) == 30000);
		assert(read_file_all(c->status_path, buf, sizeof(buf)));
		status_get_str(buf, "profile", prof, sizeof(prof));
		assert(strcmp(prof, "turbo") == 0);
		assert(status_get_int(buf, "seasonal_shift_mc") == -5000);
		assert(status_get_int(buf, "uci_reloads") == 2);
	}
}

static void test_w3_m13_sighup_read_sample_fail_no_busy_spin_and_deferred_apply(void)
{
	struct mock_env e;
	struct w3_m13_readfail_ctx ctx;
	char temp1_path[PATH_MAX], temp4_path[PATH_MAX], pt1_path[PATH_MAX], en_path[PATH_MAX];
	char fan_cfg[PATH_MAX];

	install_signals();
	mock_uci_reset();
	mock_env_setup(&e, "w3m13rf");

	join_path(temp1_path, sizeof(temp1_path), e.nct, "temp1_input");
	join_path(temp4_path, sizeof(temp4_path), e.nct, "temp4_input");
	join_path(pt1_path, sizeof(pt1_path), e.nct, "pwm1_auto_point1_temp");
	join_path(en_path, sizeof(en_path), e.nct, "pwm1_enable");
	join_path(fan_cfg, sizeof(fan_cfg), e.root, "fan");

	write_file_int(temp4_path, 25000);
	write_file_str(fan_cfg, "config fan settings\n\toption profile balanced\n");
	g_mock_uci.enabled = true;
	g_mock_uci.profile = "balanced";

	memset(&ctx, 0, sizeof(ctx));
	ctx.temp1_path = temp1_path;
	ctx.temp4_path = temp4_path;
	ctx.pt1_path = pt1_path;
	ctx.en_path = en_path;
	ctx.status_path = e.status;

	e.cfg.seasonal_cooldown_samples = 100;
	e.cfg.failsafe_interval_s = 1;
	e.cfg.monitor_max_samples = 3;
	g_test_after_sample_cb = w3_m13_readfail_step_cb;
	g_test_after_sample_ctx = &ctx;
	assert(monitor_fan(&e.cfg) == 0);
	g_test_after_sample_cb = NULL;
	g_test_after_sample_ctx = NULL;

	assert(ctx.seen_samples == 3);
	(void)unlink(fan_cfg);
	mock_uci_reset();
	mock_env_cleanup(&e);
	printf("PASS: test_w3_m13_sighup_read_sample_fail_no_busy_spin_and_deferred_apply\n");
}

struct w3_m17_ctx {
	const char *sh_dir;
	const char *sh_path;
	const char *tz_temp;
	const char *status_path;
	int seen_samples;
};

static void w3_m17_step_cb(long sample, void *raw_ctx)
{
	struct w3_m17_ctx *c = (struct w3_m17_ctx *)raw_ctx;
	char buf[1024], sh_buf[2048];

	c->seen_samples++;
	assert(read_file_all(c->status_path, buf, sizeof(buf)));

	if (sample == 1) {
		/* Parent dir missing -> write failed; dumps must remain 0 and enter 4-sample backoff. */
		assert(status_get_int(buf, "subhealth_dumps") == 0);
		/* Make parent dir writable right after sample 1 to prove backoff prevents tight retry. */
		mkdir_p(c->sh_dir);
	} else if (sample >= 2 && sample <= SUBHEALTH_RETRY_BACKOFF_SAMPLES) {
		/* Still within 4-sample short backoff -> must NOT retry early. */
		assert(status_get_int(buf, "subhealth_dumps") == 0);
		assert(access(c->sh_path, F_OK) != 0);
	} else if (sample == SUBHEALTH_RETRY_BACKOFF_SAMPLES + 1) {
		/* Short backoff expired (5th sample, far earlier than 38-sample cooldown) -> dumps! */
		assert(status_get_int(buf, "subhealth_dumps") == 1);
		assert(read_file_all(c->sh_path, sh_buf, sizeof(sh_buf)));
		assert(strstr(sh_buf, "XR1710G_SUBHEALTH reason=0x1 ") == sh_buf);
	} else if (sample == SUBHEALTH_RETRY_BACKOFF_SAMPLES + 2) {
		/* Now in full 38-sample cooldown for reason 0x1 -> must NOT dump again. */
		assert(status_get_int(buf, "subhealth_dumps") == 1);
		/* Escalate with overtemp (CPU 95C -> eff 80000 mC) -> new fault bit dumps immediately. */
		write_file_int(c->tz_temp, 95000);
	} else if (sample == SUBHEALTH_RETRY_BACKOFF_SAMPLES + 3) {
		assert(status_get_int(buf, "subhealth_dumps") == 2);
		assert(read_file_all(c->sh_path, sh_buf, sizeof(sh_buf)));
		assert(strstr(sh_buf, "XR1710G_SUBHEALTH reason=0x3 ") == sh_buf);
	}
}

static void test_w3_m17_subhealth_write_failure_short_backoff(void)
{
	struct mock_env e;
	struct w3_m17_ctx ctx;
	char in0_path[PATH_MAX], in1_path[PATH_MAX], tz_temp[PATH_MAX];
	char sh_dir[PATH_MAX], sh_path[PATH_MAX];

	mock_uci_reset();
	mock_env_setup(&e, "w3m17");

	join_path(in0_path, sizeof(in0_path), e.nct, "in0_input");
	join_path(in1_path, sizeof(in1_path), e.nct, "in1_input");
	join_path(tz_temp, sizeof(tz_temp), e.tz0, "temp");
	join_path(sh_dir, sizeof(sh_dir), e.root, "late_run");
	join_path(sh_path, sizeof(sh_path), sh_dir, "subhealth.txt");

	/* Do not create sh_dir yet so sample 1 fails to write subhealth snapshot. */
	write_file_int(in0_path, 2850); /* SUBHEALTH_VOLT_RAIL */
	write_file_int(in1_path, 624);

	memset(&ctx, 0, sizeof(ctx));
	ctx.sh_dir = sh_dir;
	ctx.sh_path = sh_path;
	ctx.tz_temp = tz_temp;
	ctx.status_path = e.status;

	e.cfg.subhealth_path = sh_path;
	e.cfg.pmsg_path = "";
	e.cfg.subhealth_cooldown_samples = 38;
	e.cfg.monitor_max_samples = SUBHEALTH_RETRY_BACKOFF_SAMPLES + 3;
	g_test_after_sample_cb = w3_m17_step_cb;
	g_test_after_sample_ctx = &ctx;
	assert(monitor_fan(&e.cfg) == 0);
	g_test_after_sample_cb = NULL;
	g_test_after_sample_ctx = NULL;

	assert(ctx.seen_samples == SUBHEALTH_RETRY_BACKOFF_SAMPLES + 3);
	(void)unlink(sh_path);
	(void)rmdir(sh_dir);
	mock_uci_reset();
	mock_env_cleanup(&e);
	printf("PASS: test_w3_m17_subhealth_write_failure_short_backoff\n");
}

static void test_w2_m01_seasonal_continuity_manual_pwm_and_uci_curve_validation(void)
{
	struct mock_env e;
	struct nct_fds nct;
	struct fan_uci_cfg uci_cfg;
	char pwm_path[PATH_MAX], en_path[PATH_MAX];
	int a, prev_shift, applied_shift = -1;

	mock_uci_reset();

	/* 1. Seasonal continuity: zero step jump across 65000<->65001 mC and 5000<->4999 mC. */
	assert(compute_seasonal_shift_mc(true, true, 60000) == -5000);
	assert(compute_seasonal_shift_mc(true, true, 62500) == -2500);
	assert(compute_seasonal_shift_mc(true, true, 64999) == -1);
	assert(compute_seasonal_shift_mc(true, true, 65000) == 0);
	assert(compute_seasonal_shift_mc(true, true, 65001) == 0);
	assert(compute_seasonal_shift_mc(true, true, 5000) == 0);
	assert(compute_seasonal_shift_mc(true, true, 4999) == 0);
	assert(compute_seasonal_shift_mc(true, true, 10000) == 3000);

	prev_shift = compute_seasonal_shift_mc(true, true, 4000);
	for (a = 4001; a <= 70000; a++) {
		int cur = compute_seasonal_shift_mc(true, true, a);
		int delta = cur - prev_shift;

		if (delta < 0)
			delta = -delta;
		assert(delta <= 1);
		prev_shift = cur;
	}

	/* 2. Manual restore must verify both pwm1_enable == 1 AND pwm1 == manual_pwm. */
	mock_env_setup(&e, "w2m01");
	join_path(pwm_path, sizeof(pwm_path), e.nct, "pwm1");
	join_path(en_path, sizeof(en_path), e.nct, "pwm1_enable");

	g_mock_uci.enabled = true;
	g_mock_uci.mode = "manual";
	g_mock_uci.manual_pwm = "80";
	load_fan_uci(&e.cfg, &uci_cfg);
	assert(uci_cfg.has_config && uci_cfg.manual_mode && uci_cfg.manual_pwm == 80);

	nct_fds_init(&nct);
	assert(open_nct7802_from_dir(&nct, e.nct));
	/* Make pwm1 read-only and stuck at 255 -> manual restore must reject mismatch & fall back to auto. */
	write_file_int(pwm_path, 255);
	close_fd(&nct.pwm1_fd);
	nct.pwm1_fd = open(pwm_path, O_RDONLY);
	assert(nct.pwm1_fd >= 0);
	assert(restore_fan_control(&nct, &e.cfg, &uci_cfg, "manual mismatch", 45000, true, 0, &applied_shift));
	assert(read_file_int(en_path) == 2); /* safely fell back to HW auto curve */

	/* Restore writable pwm1_fd -> manual restore lands pwm1_enable=1 AND pwm1=80. */
	close_fd(&nct.pwm1_fd);
	nct.pwm1_fd = open(pwm_path, O_RDWR);
	assert(nct.pwm1_fd >= 0);
	assert(restore_fan_control(&nct, &e.cfg, &uci_cfg, "manual ok", 45000, true, 0, &applied_shift));
	assert(read_file_int(en_path) == 1);
	assert(read_file_int(pwm_path) == 80);
	nct_fds_close(&nct);

	/* 3. UCI custom curve parsing must enforce curve_temps_valid (min gap & bounds). */
	mock_uci_reset();
	g_mock_uci.enabled = true;
	g_mock_uci.profile = "quiet";
	g_mock_uci.curve_preset = "custom_curve";
	g_mock_uci.point_pwm[0] = "60";
	g_mock_uci.point_pwm[1] = "80";
	g_mock_uci.point_pwm[2] = "120";
	g_mock_uci.point_pwm[3] = "200";

	/* Too-narrow gap (40C -> 41C, 1000 mC < CURVE_MIN_GAP_MC=2000 mC) -> rejected. */
	g_mock_uci.point_temp[0] = "40";
	g_mock_uci.point_temp[1] = "41";
	g_mock_uci.point_temp[2] = "60";
	g_mock_uci.point_temp[3] = "70";
	g_mock_uci.point_temp[4] = "80";
	load_fan_uci(&e.cfg, &uci_cfg);
	assert(!uci_cfg.has_curve);
	assert(uci_cfg.profile == PROFILE_QUIET);

	/* Below CURVE_MIN_TEMP_MC (20C < 30C) -> rejected. */
	g_mock_uci.point_temp[0] = "20";
	g_mock_uci.point_temp[1] = "45";
	g_mock_uci.point_temp[2] = "55";
	g_mock_uci.point_temp[3] = "65";
	g_mock_uci.point_temp[4] = "75";
	load_fan_uci(&e.cfg, &uci_cfg);
	assert(!uci_cfg.has_curve);

	/* Above CURVE_MAX_TEMP_MC (85C > 80C) -> rejected. */
	g_mock_uci.point_temp[0] = "40";
	g_mock_uci.point_temp[1] = "50";
	g_mock_uci.point_temp[2] = "60";
	g_mock_uci.point_temp[3] = "70";
	g_mock_uci.point_temp[4] = "85";
	load_fan_uci(&e.cfg, &uci_cfg);
	assert(!uci_cfg.has_curve);

	/* Valid strictly-ascending curve with >= 2C gaps within [30C, 80C] -> accepted. */
	g_mock_uci.point_temp[0] = "35";
	g_mock_uci.point_temp[1] = "45";
	g_mock_uci.point_temp[2] = "55";
	g_mock_uci.point_temp[3] = "65";
	g_mock_uci.point_temp[4] = "75";
	load_fan_uci(&e.cfg, &uci_cfg);
	assert(uci_cfg.has_curve);
	assert(uci_cfg.point_temp_mc[0] == 35000);
	assert(uci_cfg.point_temp_mc[4] == 75000);
	assert(uci_cfg.point_pwm[0] == 60);
	assert(uci_cfg.point_pwm[3] == 200);

	mock_uci_reset();
	mock_env_cleanup(&e);
	printf("PASS: test_w2_m01_seasonal_continuity_manual_pwm_and_uci_curve_validation\n");
}

int main(void)
{
	test_cfg_and_init_fan();
	test_feedforward_curve_exact_points();
	test_compute_feedforward_9_sensors();
	test_normal_low_temp_and_status_snapshot();
	test_feedforward_enter_and_cooldown();
	test_manual_mode_overtemp_force();
	test_tach_stall_and_unstall();
	test_three_mode_profiles_and_fallback();
	test_seasonal_ambient_adaptation_and_hysteresis();
	test_canon010_fan1_min_alarm_and_acoustic_ramp();
	test_voltage_rails_volt_ok_and_no_disruption();
	test_status_snapshot_all_fields_no_truncation();
	test_canon106_no_unconditional_uci_reload_on_steady_poll();
	test_canon106_reload_on_mtime_inode_change_and_sighup();
	test_canon120_subhealth_ring_pmsg_and_cooldown();
	test_canon120_pmsg_symlink_refused();
	test_status_snapshot_backward_compat_plus_w3_fields();
	test_w3_m13_sighup_missing_sensor_no_busy_spin();
	test_w3_m13_sighup_read_sample_fail_no_busy_spin_and_deferred_apply();
	test_w3_m17_subhealth_write_failure_short_backoff();
	test_w2_m01_seasonal_continuity_manual_pwm_and_uci_curve_validation();
	printf("ALL W0-01 + W2-T01 + W3-T01 + FIX-T03 UNIT TESTS PASSED (21/21)\n");
	return 0;
}
