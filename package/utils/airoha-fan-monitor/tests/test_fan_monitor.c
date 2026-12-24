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
} g_mock_uci = { false, NULL, NULL };

static struct uci_package g_mock_pkg;
static struct uci_section g_mock_sec = { "settings" };

static struct uci_context *uci_alloc_context(void)
{
	static struct uci_context ctx;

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
	if (name && strcmp(name, "settings") == 0)
		return &g_mock_sec;
	return NULL;
}

static const char *uci_lookup_option_string(struct uci_context *ctx,
					    struct uci_section *s,
					    const char *name)
{
	(void)ctx;
	if (!s || !name)
		return NULL;
	if (strcmp(name, "mode") == 0)
		return g_mock_uci.mode;
	if (strcmp(name, "manual_pwm") == 0)
		return g_mock_uci.manual_pwm;
	return NULL;
}

#include "airoha-fan-monitor.c"

static void mock_uci_reset(void)
{
	g_mock_uci.enabled = false;
	g_mock_uci.mode = NULL;
	g_mock_uci.manual_pwm = NULL;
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

int main(void)
{
	test_cfg_and_init_fan();
	test_feedforward_curve_exact_points();
	test_compute_feedforward_9_sensors();
	test_normal_low_temp_and_status_snapshot();
	test_feedforward_enter_and_cooldown();
	test_manual_mode_overtemp_force();
	test_tach_stall_and_unstall();
	printf("ALL W0-01 UNIT TESTS PASSED (7/7)\n");
	return 0;
}
