// SPDX-License-Identifier: GPL-2.0-only
/*
 * Zero-fork NCT7802 fan curve supervisor, 8/9-sensor thermal feedforward
 * controller, and tach-stall failsafe daemon for Airoha AN7581 / XR1710G.
 */

#define _GNU_SOURCE
#include <ctype.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <signal.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <syslog.h>
#include <time.h>
#include <uci.h>
#include <unistd.h>

#define ARRAY_SIZE(a) (sizeof(a) / sizeof((a)[0]))

#define STOCK_POINT_COUNT 5
static const int STOCK_TEMPS_MC[STOCK_POINT_COUNT] = { 40000, 50000, 60000, 70000, 80000 };
static const int STOCK_PWMS[STOCK_POINT_COUNT - 1] = { 54, 69, 95, 199 };

#define AUTO_HYST_MC 3000
#define MANUAL_ZERO_TEMP_MC 65000
#define FF_TEMP_LOW_MC 65000
#define FF_TEMP_HIGH_MC 85000
#define FF_HYST_MC 3000
#define FF_PWM_MIN 95
#define FF_PWM_MAX 255

#define DELTA_CPU_MC 15000
#define DELTA_PHY_MC 15000
#define DELTA_WIFI_MC 15000

enum sensor_id {
	SENS_NCT_EXT = 0,
	SENS_NCT_INT,
	SENS_CPU_MAIN,
	SENS_CPU_DIE,
	SENS_PHY5,
	SENS_PHY8,
	SENS_WIFI_2G,
	SENS_WIFI_5G,
	SENS_WIFI_6G,
	SENS_MAX
};

struct sensor_slot {
	const char *label;
	int delta_mc;
	int fd;
	bool warn_missing;
};

struct nct_fds {
	char dir[PATH_MAX];
	bool valid;
	int temp1_fd;
	int fan1_fd;
	int pwm1_fd;
	int pwm1_en_fd;
	int auto_temp_fd[STOCK_POINT_COUNT];
	int auto_pwm_fd[STOCK_POINT_COUNT - 1];
};

struct fan_uci_cfg {
	bool has_config;
	bool manual_mode;
	int manual_pwm;
	bool has_curve;
	int point_temp_mc[STOCK_POINT_COUNT];
	int point_pwm[STOCK_POINT_COUNT - 1];
};

struct monitor_cfg {
	const char *hwmon_root;
	const char *thermal_root;
	const char *uci_confdir;
	int failsafe_temp_mc;
	int failsafe_samples;
	int unstall_samples;
	int failsafe_interval_s;
	int supervise_after;
	int zero_confirm_reads;
	int zero_confirm_sleep_s;
	int recover_cooldown;
	long monitor_max_samples;
};

static volatile sig_atomic_t g_stop_requested = 0;

static void handle_signal(int sig)
{
	(void)sig;
	g_stop_requested = 1;
}

static void install_signals(void)
{
	struct sigaction sa;

	memset(&sa, 0, sizeof(sa));
	sa.sa_handler = handle_signal;
	sigemptyset(&sa.sa_mask);
	sa.sa_flags = 0; /* Do not set SA_RESTART so nanosleep wakes on signal. */
	sigaction(SIGTERM, &sa, NULL);
	sigaction(SIGINT, &sa, NULL);
	sigaction(SIGHUP, &sa, NULL);
}

static long env_long(const char *name, long def_val, long min_val, long max_val)
{
	const char *s = getenv(name);
	char *end = NULL;
	long v;

	if (!s || !*s)
		return def_val;
	errno = 0;
	v = strtol(s, &end, 10);
	if (errno != 0 || end == s || *end != '\0')
		return def_val;
	if (v < min_val)
		return min_val;
	if (v > max_val)
		return max_val;
	return v;
}

static const char *env_str(const char *name, const char *def_val)
{
	const char *s = getenv(name);

	return (s && *s) ? s : def_val;
}

static void load_monitor_cfg(struct monitor_cfg *cfg)
{
	const char *confdir = getenv("AIROHA_FAN_UCI_CONFDIR");

	if (!confdir || !*confdir)
		confdir = getenv("UCI_CONFIG_DIR");

	cfg->hwmon_root = env_str("AIROHA_FAN_HWMON_ROOT", "/sys/class/hwmon");
	cfg->thermal_root = env_str("AIROHA_FAN_THERMAL_ROOT", "/sys/class/thermal");
	cfg->uci_confdir = (confdir && *confdir) ? confdir : "/etc/config";
	cfg->failsafe_temp_mc = (int)env_long("AIROHA_FAN_FAILSAFE_TEMP", 45000, 0, 150000);
	cfg->failsafe_samples = (int)env_long("AIROHA_FAN_FAILSAFE_SAMPLES", 5, 1, 1000);
	cfg->unstall_samples = (int)env_long("AIROHA_FAN_UNSTALL_SAMPLES", 3, 1, 1000);
	cfg->failsafe_interval_s = (int)env_long("AIROHA_FAN_FAILSAFE_INTERVAL", 8, 0, 3600);
	cfg->supervise_after = (int)env_long("AIROHA_FAN_SUPERVISE_AFTER", 2, 1, 1000);
	cfg->zero_confirm_reads = (int)env_long("AIROHA_FAN_ZERO_CONFIRM_READS", 2, 0, 20);
	cfg->zero_confirm_sleep_s = (int)env_long("AIROHA_FAN_ZERO_CONFIRM_SLEEP", 1, 0, 60);
	cfg->recover_cooldown = (int)env_long("AIROHA_FAN_RECOVER_COOLDOWN",
					      cfg->failsafe_samples + 2, 1, 1000);
	cfg->monitor_max_samples = env_long("AIROHA_FAN_MONITOR_MAX_SAMPLES", -1, 0, LONG_MAX);
}

static void sleep_interruptible(int sec)
{
	struct timespec req, rem;

	if (sec <= 0 || g_stop_requested)
		return;
	req.tv_sec = sec;
	req.tv_nsec = 0;
	while (nanosleep(&req, &rem) == -1 && errno == EINTR) {
		if (g_stop_requested)
			return;
		req = rem;
	}
}

static bool parse_trimmed_int(const char *buf, int *out)
{
	const char *p = buf;
	char *end = NULL;
	long v;

	while (*p && isspace((unsigned char)*p))
		p++;
	if (!*p)
		return false;
	errno = 0;
	v = strtol(p, &end, 10);
	if (errno != 0 || end == p)
		return false;
	while (*end) {
		if (!isspace((unsigned char)*end))
			return false;
		end++;
	}
	if (v < INT_MIN || v > INT_MAX)
		return false;
	*out = (int)v;
	return true;
}

static bool pread_str(int fd, char *buf, size_t sz)
{
	ssize_t n;
	size_t len;

	if (fd < 0 || sz < 2)
		return false;
	do {
		n = pread(fd, buf, sz - 1, 0);
	} while (n == -1 && errno == EINTR);
	if (n <= 0)
		return false;
	buf[n] = '\0';
	len = (size_t)n;
	while (len > 0 && isspace((unsigned char)buf[len - 1]))
		buf[--len] = '\0';
	return len > 0;
}

static bool pread_int(int fd, int *out)
{
	char buf[64];

	if (!pread_str(fd, buf, sizeof(buf)))
		return false;
	return parse_trimmed_int(buf, out);
}

static bool write_fd_int(int fd, int val)
{
	char buf[32];
	int len;
	ssize_t n;

	if (fd < 0)
		return false;
	len = snprintf(buf, sizeof(buf), "%d\n", val);
	if (len <= 0 || (size_t)len >= sizeof(buf))
		return false;
	if (ftruncate(fd, 0) == -1) {
		/* Real sysfs attributes return EINVAL on ftruncate; regular mock files truncate cleanly. */
	}
	do {
		n = pwrite(fd, buf, (size_t)len, 0);
	} while (n == -1 && errno == EINTR);
	if (n == len)
		return true;
	/* Fallback for sysfs nodes that reject non-zero/pwrite offset semantics. */
	if (lseek(fd, 0, SEEK_SET) != -1) {
		do {
			n = write(fd, buf, (size_t)len);
		} while (n == -1 && errno == EINTR);
		if (n == len)
			return true;
	}
	return false;
}

static bool read_small_file(const char *path, char *buf, size_t sz)
{
	int fd;
	bool ok;

	fd = open(path, O_RDONLY | O_NOFOLLOW | O_CLOEXEC);
	if (fd < 0)
		return false;
	ok = pread_str(fd, buf, sz);
	close(fd);
	return ok;
}

static void close_fd(int *fd)
{
	if (*fd >= 0) {
		close(*fd);
		*fd = -1;
	}
}

static void nct_fds_init(struct nct_fds *nct)
{
	size_t i;

	memset(nct, 0, sizeof(*nct));
	nct->temp1_fd = -1;
	nct->fan1_fd = -1;
	nct->pwm1_fd = -1;
	nct->pwm1_en_fd = -1;
	for (i = 0; i < STOCK_POINT_COUNT; i++)
		nct->auto_temp_fd[i] = -1;
	for (i = 0; i < STOCK_POINT_COUNT - 1; i++)
		nct->auto_pwm_fd[i] = -1;
}

static void nct_fds_close(struct nct_fds *nct)
{
	size_t i;

	close_fd(&nct->temp1_fd);
	close_fd(&nct->fan1_fd);
	close_fd(&nct->pwm1_fd);
	close_fd(&nct->pwm1_en_fd);
	for (i = 0; i < STOCK_POINT_COUNT; i++)
		close_fd(&nct->auto_temp_fd[i]);
	for (i = 0; i < STOCK_POINT_COUNT - 1; i++)
		close_fd(&nct->auto_pwm_fd[i]);
	nct->valid = false;
	nct->dir[0] = '\0';
}

static int open_sysfs(const char *dir, const char *attr, int flags)
{
	char path[PATH_MAX];
	int n;

	n = snprintf(path, sizeof(path), "%s/%s", dir, attr);
	if (n <= 0 || (size_t)n >= sizeof(path))
		return -1;
	return open(path, flags | O_NOFOLLOW | O_CLOEXEC);
}

static bool ends_with(const char *s, const char *suffix)
{
	size_t slen = strlen(s);
	size_t suflen = strlen(suffix);

	if (slen < suflen)
		return false;
	return strcmp(s + (slen - suflen), suffix) == 0;
}

static void init_sensor_slots(struct sensor_slot slots[SENS_MAX])
{
	static const struct {
		const char *label;
		int delta_mc;
	} defs[SENS_MAX] = {
		[SENS_NCT_EXT]  = { "nct7802_temp1", 0 },
		[SENS_NCT_INT]  = { "nct7802_temp4", 0 },
		[SENS_CPU_MAIN] = { "cpu-thermal", DELTA_CPU_MC },
		[SENS_CPU_DIE]  = { "cpu-die-thermal", DELTA_CPU_MC },
		[SENS_PHY5]     = { "phy5", DELTA_PHY_MC },
		[SENS_PHY8]     = { "phy8", DELTA_PHY_MC },
		[SENS_WIFI_2G]  = { "mt7996_2g", DELTA_WIFI_MC },
		[SENS_WIFI_5G]  = { "mt7996_5g", DELTA_WIFI_MC },
		[SENS_WIFI_6G]  = { "mt7996_6g", DELTA_WIFI_MC },
	};
	size_t i;

	for (i = 0; i < SENS_MAX; i++) {
		slots[i].label = defs[i].label;
		slots[i].delta_mc = defs[i].delta_mc;
		slots[i].fd = -1;
		slots[i].warn_missing = false;
	}
}

static void close_sensor_slots(struct sensor_slot slots[SENS_MAX])
{
	size_t i;

	for (i = 0; i < SENS_MAX; i++)
		close_fd(&slots[i].fd);
}

static bool open_nct7802_from_dir(struct nct_fds *nct, const char *dir)
{
	char attr[64];
	size_t i;

	nct_fds_close(nct);
	if (strlen(dir) >= sizeof(nct->dir))
		return false;
	snprintf(nct->dir, sizeof(nct->dir), "%s", dir);

	nct->temp1_fd = open_sysfs(dir, "temp1_input", O_RDONLY);
	nct->fan1_fd = open_sysfs(dir, "fan1_input", O_RDONLY);
	nct->pwm1_fd = open_sysfs(dir, "pwm1", O_RDWR);
	if (nct->pwm1_fd < 0)
		nct->pwm1_fd = open_sysfs(dir, "pwm1", O_RDONLY);
	nct->pwm1_en_fd = open_sysfs(dir, "pwm1_enable", O_RDWR);
	if (nct->pwm1_en_fd < 0)
		nct->pwm1_en_fd = open_sysfs(dir, "pwm1_enable", O_RDONLY);

	for (i = 0; i < STOCK_POINT_COUNT; i++) {
		snprintf(attr, sizeof(attr), "pwm1_auto_point%zu_temp", i + 1);
		nct->auto_temp_fd[i] = open_sysfs(dir, attr, O_RDWR);
		if (nct->auto_temp_fd[i] < 0)
			nct->auto_temp_fd[i] = open_sysfs(dir, attr, O_RDONLY);
	}
	for (i = 0; i < STOCK_POINT_COUNT - 1; i++) {
		snprintf(attr, sizeof(attr), "pwm1_auto_point%zu_pwm", i + 1);
		nct->auto_pwm_fd[i] = open_sysfs(dir, attr, O_RDWR);
		if (nct->auto_pwm_fd[i] < 0)
			nct->auto_pwm_fd[i] = open_sysfs(dir, attr, O_RDONLY);
	}

	if (nct->temp1_fd < 0 || nct->pwm1_fd < 0 || nct->pwm1_en_fd < 0) {
		nct_fds_close(nct);
		return false;
	}
	nct->valid = true;
	return true;
}

static void discover_hwmon_devices(const struct monitor_cfg *cfg,
				   struct nct_fds *nct,
				   struct sensor_slot slots[SENS_MAX])
{
	DIR *d;
	struct dirent *de;
	char path[PATH_MAX], name[128];

	d = opendir(cfg->hwmon_root);
	if (!d)
		return;

	while ((de = readdir(d)) != NULL) {
		if (strncmp(de->d_name, "hwmon", 5) != 0)
			continue;
		if (snprintf(path, sizeof(path), "%s/%s/name", cfg->hwmon_root, de->d_name) >= (int)sizeof(path))
			continue;
		if (!read_small_file(path, name, sizeof(name)))
			continue;

		if (snprintf(path, sizeof(path), "%s/%s", cfg->hwmon_root, de->d_name) >= (int)sizeof(path))
			continue;

		if (strcmp(name, "nct7802") == 0) {
			if (!nct->valid)
				open_nct7802_from_dir(nct, path);
			if (slots[SENS_NCT_EXT].fd < 0)
				slots[SENS_NCT_EXT].fd = open_sysfs(path, "temp1_input", O_RDONLY);
			if (slots[SENS_NCT_INT].fd < 0)
				slots[SENS_NCT_INT].fd = open_sysfs(path, "temp4_input", O_RDONLY);
		} else if (ends_with(name, ":05") || strcmp(name, "phy5") == 0) {
			if (slots[SENS_PHY5].fd < 0)
				slots[SENS_PHY5].fd = open_sysfs(path, "temp1_input", O_RDONLY);
		} else if (ends_with(name, ":08") || strcmp(name, "phy8") == 0) {
			if (slots[SENS_PHY8].fd < 0)
				slots[SENS_PHY8].fd = open_sysfs(path, "temp1_input", O_RDONLY);
		} else if (strcmp(name, "mt7996_phy0.0") == 0 || strcmp(name, "mt7996_phy0_0") == 0) {
			if (slots[SENS_WIFI_2G].fd < 0)
				slots[SENS_WIFI_2G].fd = open_sysfs(path, "temp1_input", O_RDONLY);
		} else if (strcmp(name, "mt7996_phy0.1") == 0 || strcmp(name, "mt7996_phy0_1") == 0) {
			if (slots[SENS_WIFI_5G].fd < 0)
				slots[SENS_WIFI_5G].fd = open_sysfs(path, "temp1_input", O_RDONLY);
		} else if (strcmp(name, "mt7996_phy0.2") == 0 || strcmp(name, "mt7996_phy0_2") == 0) {
			if (slots[SENS_WIFI_6G].fd < 0)
				slots[SENS_WIFI_6G].fd = open_sysfs(path, "temp1_input", O_RDONLY);
		}
	}

	closedir(d);
}

static void discover_thermal_zones(const struct monitor_cfg *cfg,
				   struct sensor_slot slots[SENS_MAX])
{
	DIR *d;
	struct dirent *de;
	char path[PATH_MAX], type[128];

	d = opendir(cfg->thermal_root);
	if (!d)
		return;

	while ((de = readdir(d)) != NULL) {
		if (strncmp(de->d_name, "thermal_zone", 12) != 0)
			continue;
		if (snprintf(path, sizeof(path), "%s/%s/type", cfg->thermal_root, de->d_name) >= (int)sizeof(path))
			continue;
		if (!read_small_file(path, type, sizeof(type)))
			continue;
		if (snprintf(path, sizeof(path), "%s/%s", cfg->thermal_root, de->d_name) >= (int)sizeof(path))
			continue;

		if (strcmp(type, "cpu-thermal") == 0 && slots[SENS_CPU_MAIN].fd < 0)
			slots[SENS_CPU_MAIN].fd = open_sysfs(path, "temp", O_RDONLY);
		else if (strcmp(type, "cpu-die-thermal") == 0 && slots[SENS_CPU_DIE].fd < 0)
			slots[SENS_CPU_DIE].fd = open_sysfs(path, "temp", O_RDONLY);
		else if (strcmp(type, "lan2-phy-thermal") == 0 && slots[SENS_PHY5].fd < 0)
			slots[SENS_PHY5].fd = open_sysfs(path, "temp", O_RDONLY);
		else if (strcmp(type, "wan-phy-thermal") == 0 && slots[SENS_PHY8].fd < 0)
			slots[SENS_PHY8].fd = open_sysfs(path, "temp", O_RDONLY);
		else if (strcmp(type, "wifi-2g-thermal") == 0 && slots[SENS_WIFI_2G].fd < 0)
			slots[SENS_WIFI_2G].fd = open_sysfs(path, "temp", O_RDONLY);
		else if (strcmp(type, "wifi-5g-thermal") == 0 && slots[SENS_WIFI_5G].fd < 0)
			slots[SENS_WIFI_5G].fd = open_sysfs(path, "temp", O_RDONLY);
		else if (strcmp(type, "wifi-6g-thermal") == 0 && slots[SENS_WIFI_6G].fd < 0)
			slots[SENS_WIFI_6G].fd = open_sysfs(path, "temp", O_RDONLY);
	}

	closedir(d);
}

static bool has_missing_optional_sensors(const struct sensor_slot slots[SENS_MAX])
{
	size_t i;

	for (i = 0; i < SENS_MAX; i++) {
		if (slots[i].fd < 0)
			return true;
	}
	return false;
}

static const char *uci_lookup_str(struct uci_context *ctx, struct uci_package *pkg,
				  const char *sec_name, const char *opt_name)
{
	struct uci_section *sec;
	const char *val;

	sec = uci_lookup_section(ctx, pkg, sec_name);
	if (!sec)
		return NULL;
	val = uci_lookup_option_string(ctx, sec, opt_name);
	return val;
}

static void load_fan_uci(const struct monitor_cfg *cfg, struct fan_uci_cfg *out)
{
	struct uci_context *ctx;
	struct uci_package *pkg = NULL;
	const char *mode, *preset, *manual_str;
	char opt[32];
	int i, prev_temp = -1;

	memset(out, 0, sizeof(*out));
	out->manual_pwm = -1;

	ctx = uci_alloc_context();
	if (!ctx)
		return;
	if (cfg->uci_confdir && *cfg->uci_confdir)
		uci_set_confdir(ctx, cfg->uci_confdir);

	if (uci_load(ctx, "fan", &pkg) != UCI_OK || !pkg) {
		uci_free_context(ctx);
		return;
	}

	out->has_config = true;
	mode = uci_lookup_str(ctx, pkg, "settings", "mode");
	if (mode && strcmp(mode, "manual") == 0)
		out->manual_mode = true;

	manual_str = uci_lookup_str(ctx, pkg, "settings", "manual_pwm");
	if (manual_str) {
		int p;

		if (parse_trimmed_int(manual_str, &p) && p >= 0 && p <= 255)
			out->manual_pwm = p;
	}

	preset = uci_lookup_str(ctx, pkg, "settings", "curve_preset");
	if (preset && *preset) {
		bool valid = true;

		for (i = 0; i < STOCK_POINT_COUNT; i++) {
			const char *ts, *ps;
			int tc, pwm;

			snprintf(opt, sizeof(opt), "point%d_temp", i + 1);
			ts = uci_lookup_str(ctx, pkg, preset, opt);
			if (!ts || !parse_trimmed_int(ts, &tc) || tc < 0 || tc > 100 || tc < prev_temp) {
				valid = false;
				break;
			}
			prev_temp = tc;
			out->point_temp_mc[i] = tc * 1000;

			if (i < STOCK_POINT_COUNT - 1) {
				snprintf(opt, sizeof(opt), "point%d_pwm", i + 1);
				ps = uci_lookup_str(ctx, pkg, preset, opt);
				if (!ps || !parse_trimmed_int(ps, &pwm) || pwm < 0 || pwm > 255) {
					valid = false;
					break;
				}
				out->point_pwm[i] = pwm;
			}
		}
		out->has_curve = valid;
	}

	uci_unload(ctx, pkg);
	uci_free_context(ctx);
}

static bool apply_curve_fds(struct nct_fds *nct,
			    const int temps_mc[STOCK_POINT_COUNT],
			    const int pwms[STOCK_POINT_COUNT - 1])
{
	bool ok = true;
	size_t i;

	if (!write_fd_int(nct->pwm1_en_fd, 1))
		return false;

	for (i = 0; i < STOCK_POINT_COUNT; i++) {
		if (!write_fd_int(nct->auto_temp_fd[i], temps_mc[i]))
			ok = false;
	}
	for (i = 0; i < STOCK_POINT_COUNT - 1; i++) {
		if (!write_fd_int(nct->auto_pwm_fd[i], pwms[i]))
			ok = false;
	}

	if (!write_fd_int(nct->pwm1_en_fd, 2)) {
		(void)write_fd_int(nct->pwm1_fd, 255);
		return false;
	}
	return ok;
}

static bool apply_stock_curve(struct nct_fds *nct)
{
	return apply_curve_fds(nct, STOCK_TEMPS_MC, STOCK_PWMS);
}

static bool read_pwm_state(struct nct_fds *nct, int *enable, int *pwm)
{
	int e, p;

	if (!pread_int(nct->pwm1_en_fd, &e) || e < 0)
		return false;
	if (!pread_int(nct->pwm1_fd, &p) || p < 0 || p > 255)
		return false;
	*enable = e;
	*pwm = p;
	return true;
}

static bool read_sample(struct nct_fds *nct, int *temp_mc, int *enable, int *pwm)
{
	if (!pread_int(nct->temp1_fd, temp_mc))
		return false;
	return read_pwm_state(nct, enable, pwm);
}

static bool read_tach(struct nct_fds *nct, const struct monitor_cfg *cfg, bool skip, int *rpm)
{
	int val, tries = 0;

	if (nct->fan1_fd < 0 || !pread_int(nct->fan1_fd, &val) || val < 0)
		return false;
	if (val == 0 && !skip) {
		while (tries < cfg->zero_confirm_reads && !g_stop_requested) {
			tries++;
			sleep_interruptible(cfg->zero_confirm_sleep_s);
			if (g_stop_requested)
				return false;
			if (!pread_int(nct->fan1_fd, &val) || val < 0)
				return false;
			if (val > 0)
				break;
		}
	}
	*rpm = val;
	return true;
}

static bool force_full_pwm(struct nct_fds *nct, const char *label,
			   int temp_mc, int rpm, bool has_rpm, int enable, int pwm)
{
	int rb_en = -1, rb_pwm = -1;

	(void)write_fd_int(nct->pwm1_en_fd, 1);
	(void)write_fd_int(nct->pwm1_fd, 255);
	if (read_pwm_state(nct, &rb_en, &rb_pwm) && rb_en == 1 && rb_pwm == 255) {
		syslog(LOG_WARNING,
		       "temp1_input=%d fan1_input=%d%s pwm1_enable=%d pwm1=%d %s, forcing pwm1=255",
		       temp_mc, has_rpm ? rpm : -1, has_rpm ? "" : "(?)",
		       enable, pwm, label);
		return true;
	}
	syslog(LOG_ERR,
	       "temp1_input=%d fan1_input=%d%s pwm1_enable=%d pwm1=%d %s, force write did not land (pwm1_enable=%d pwm1=%d), will retry",
	       temp_mc, has_rpm ? rpm : -1, has_rpm ? "" : "(?)",
	       enable, pwm, label, rb_en, rb_pwm);
	return false;
}

static int get_auto_threshold(struct nct_fds *nct, const struct monitor_cfg *cfg,
			      bool manual_mode, int cur_temp_mc)
{
	int auto_thr = cfg->failsafe_temp_mc;
	size_t i;

	if (!manual_mode && cur_temp_mc > cfg->failsafe_temp_mc) {
		for (i = 0; i < STOCK_POINT_COUNT; i++) {
			int t = -1, p = 255;

			if (!pread_int(nct->auto_temp_fd[i], &t) || t < 0)
				continue;
			if (i < STOCK_POINT_COUNT - 1) {
				if (pread_int(nct->auto_pwm_fd[i], &p) && p <= 0)
					continue;
			}
			if (t + AUTO_HYST_MC > auto_thr)
				auto_thr = t + AUTO_HYST_MC;
			break;
		}
	}
	if (MANUAL_ZERO_TEMP_MC > cfg->failsafe_temp_mc && auto_thr > MANUAL_ZERO_TEMP_MC)
		auto_thr = MANUAL_ZERO_TEMP_MC;
	return auto_thr;
}

static bool restore_fan_control(struct nct_fds *nct, const struct monitor_cfg *cfg,
				const struct fan_uci_cfg *uci_cfg, const char *reason,
				int temp_mc, bool allow_manual)
{
	int en = -1, pwm = -1;

	if (uci_cfg->has_config) {
		if (uci_cfg->manual_mode && allow_manual && uci_cfg->manual_pwm >= 0) {
			if (write_fd_int(nct->pwm1_en_fd, 1) &&
			    write_fd_int(nct->pwm1_fd, uci_cfg->manual_pwm) &&
			    read_pwm_state(nct, &en, &pwm) && en == 1) {
				syslog(LOG_INFO,
				       "UCI manual restored fan control (%s): pwm1_enable=%d pwm1=%d temp1_input=%d",
				       reason, en, pwm, temp_mc);
				return true;
			}
		} else if (!uci_cfg->manual_mode && uci_cfg->has_curve) {
			if (apply_curve_fds(nct, uci_cfg->point_temp_mc, uci_cfg->point_pwm) &&
			    read_pwm_state(nct, &en, &pwm) && en == 2) {
				int thr = get_auto_threshold(nct, cfg, false, temp_mc);

				if (allow_manual || pwm != 0 || temp_mc <= thr) {
					syslog(LOG_INFO,
					       "UCI curve restored fan control (%s): pwm1_enable=%d pwm1=%d temp1_input=%d",
					       reason, en, pwm, temp_mc);
					return true;
				}
			}
		}
	}

	if (apply_stock_curve(nct) && read_pwm_state(nct, &en, &pwm) && en == 2) {
		syslog(LOG_INFO,
		       "stock curve applied (%s): pwm1_enable=%d pwm1=%d temp1_input=%d",
		       reason, en, pwm, temp_mc);
		return true;
	}

	syslog(LOG_ERR, "stock curve apply failed (%s): pwm1_enable=%d temp1_input=%d",
	       reason, en, temp_mc);
	return false;
}

static int compute_feedforward_temp(struct sensor_slot slots[SENS_MAX], int fallback_nct_mc)
{
	int max_eff = fallback_nct_mc;
	size_t i;

	for (i = 0; i < SENS_MAX; i++) {
		int val, eff;

		if (slots[i].fd < 0)
			continue;
		if (!pread_int(slots[i].fd, &val))
			continue;
		eff = val - slots[i].delta_mc;
		if (eff > max_eff)
			max_eff = eff;
	}
	return max_eff;
}

static int feedforward_pwm_for_temp(int eff_temp_mc)
{
	long num, den, pwm;

	if (eff_temp_mc <= FF_TEMP_LOW_MC)
		return 0;
	if (eff_temp_mc >= FF_TEMP_HIGH_MC)
		return FF_PWM_MAX;
	num = (long)(eff_temp_mc - FF_TEMP_LOW_MC) * (FF_PWM_MAX - FF_PWM_MIN);
	den = FF_TEMP_HIGH_MC - FF_TEMP_LOW_MC;
	pwm = FF_PWM_MIN + (num / den);
	if (pwm > FF_PWM_MAX)
		pwm = FF_PWM_MAX;
	return (int)pwm;
}

static int init_fan(const struct monitor_cfg *cfg)
{
	struct nct_fds nct;
	struct sensor_slot slots[SENS_MAX];
	struct fan_uci_cfg uci_cfg;
	int t = -1, f = -1, p = -1, e = -1;
	bool has_t, has_f, has_p, has_e;

	nct_fds_init(&nct);
	init_sensor_slots(slots);
	discover_hwmon_devices(cfg, &nct, slots);
	if (!nct.valid) {
		close_sensor_slots(slots);
		return 0;
	}

	has_t = pread_int(nct.temp1_fd, &t);
	has_f = (nct.fan1_fd >= 0) && pread_int(nct.fan1_fd, &f);
	has_p = pread_int(nct.pwm1_fd, &p);
	has_e = pread_int(nct.pwm1_en_fd, &e);
	syslog(LOG_INFO, "%s: temp1_input=%d%s fan1_input=%d%s pwm1=%d%s pwm1_enable=%d%s",
	       nct.dir,
	       has_t ? t : -1, has_t ? "" : "(?)",
	       has_f ? f : -1, has_f ? "" : "(?)",
	       has_p ? p : -1, has_p ? "" : "(?)",
	       has_e ? e : -1, has_e ? "" : "(?)");

	load_fan_uci(cfg, &uci_cfg);
	if (!uci_cfg.has_config) {
		if (!apply_stock_curve(&nct))
			syslog(LOG_ERR, "initial stock curve apply failed on %s", nct.dir);
	} else if (!uci_cfg.manual_mode) {
		if (uci_cfg.has_curve) {
			if (!apply_curve_fds(&nct, uci_cfg.point_temp_mc, uci_cfg.point_pwm))
				syslog(LOG_ERR, "initial UCI curve apply failed on %s", nct.dir);
		} else if (!apply_stock_curve(&nct)) {
			syslog(LOG_ERR, "initial stock curve fallback failed on %s", nct.dir);
		}
	}

	nct_fds_close(&nct);
	close_sensor_slots(slots);
	return 0;
}

static void restore_hw_auto_on_exit(struct nct_fds *nct)
{
	if (!nct->valid)
		return;
	if (!write_fd_int(nct->pwm1_en_fd, 2)) {
		(void)write_fd_int(nct->pwm1_fd, 255);
		syslog(LOG_ERR, "exit failsafe: failed to restore pwm1_enable=2, forced pwm1=255");
	} else {
		syslog(LOG_INFO, "exit failsafe: restored SmartFan IV HW auto (pwm1_enable=2)");
	}
}

static int monitor_fan(const struct monitor_cfg *cfg)
{
	struct nct_fds nct;
	struct sensor_slot slots[SENS_MAX];
	struct fan_uci_cfg uci_cfg;
	long samples = 0;
	int zero = 0, unstall = 0;
	bool forced = false, manual_forced = false, ff_active = false;
	int recover_cooldown = 0;
	bool reported_missing = false, late_bind_applied = false, tach_missing = false;

	if (cfg->monitor_max_samples == 0)
		return 0;

	nct_fds_init(&nct);
	init_sensor_slots(slots);

	while (!g_stop_requested) {
		bool healed = false;
		int temp_mc = 0, enable = 0, pwm = 0, eff_temp_mc = 0;
		int rpm = 0, auto_thr = 0, ff_pwm = 0;
		bool has_rpm = false, skip_zero_confirm = false;

		samples++;
		if (recover_cooldown > 0)
			recover_cooldown--;

		if (!nct.valid || has_missing_optional_sensors(slots)) {
			discover_hwmon_devices(cfg, &nct, slots);
			discover_thermal_zones(cfg, slots);
		}

		if (!nct.valid) {
			if (!reported_missing) {
				syslog(LOG_WARNING, "nct7802 not found, leaving the fan unmanaged");
				reported_missing = true;
			}
			goto next_sample;
		}

		if (reported_missing) {
			reported_missing = false;
			if (!late_bind_applied) {
				late_bind_applied = true;
				healed = true;
				load_fan_uci(cfg, &uci_cfg);
				restore_fan_control(&nct, cfg, &uci_cfg, "late bind", 0, true);
			}
		}

		if (!read_sample(&nct, &temp_mc, &enable, &pwm))
			goto next_sample;

		if (nct.fan1_fd < 0) {
			if (!tach_missing) {
				syslog(LOG_WARNING, "%s/fan1_input unreadable, tach stall detection inactive", nct.dir);
				tach_missing = true;
			}
		} else {
			tach_missing = false;
			skip_zero_confirm = (enable == 1 && pwm == 0);
			if (read_tach(&nct, cfg, skip_zero_confirm, &rpm)) {
				has_rpm = true;
				if (rpm == 0 && !skip_zero_confirm &&
				    cfg->zero_confirm_reads > 0 && cfg->zero_confirm_sleep_s > 0) {
					if (!read_sample(&nct, &temp_mc, &enable, &pwm))
						goto next_sample;
				}
			}
		}

		if (g_stop_requested)
			break;

		load_fan_uci(cfg, &uci_cfg);
		eff_temp_mc = compute_feedforward_temp(slots, temp_mc);
		auto_thr = get_auto_threshold(&nct, cfg, uci_cfg.manual_mode, temp_mc);
		if (!(uci_cfg.manual_mode && enable == 1 && pwm == 255))
			manual_forced = false;
		if (ff_active && (uci_cfg.manual_mode || enable != 1 || pwm == 0)) {
			syslog(LOG_INFO,
			       "exiting feedforward state (manual=%d pwm1_enable=%d pwm1=%d)",
			       uci_cfg.manual_mode ? 1 : 0, enable, pwm);
			ff_active = false;
		}

		if (!forced && !manual_forced && !ff_active && !healed && recover_cooldown == 0 &&
		    samples >= cfg->supervise_after && temp_mc > auto_thr &&
		    !uci_cfg.manual_mode && (enable != 2 || pwm == 0)) {
			healed = true;
			recover_cooldown = cfg->recover_cooldown;
			syslog(LOG_WARNING,
			       "curve not in effect (pwm1_enable=%d pwm1=%d temp1_input=%d), recovering",
			       enable, pwm, temp_mc);
			restore_fan_control(&nct, cfg, &uci_cfg, "curve recovery", temp_mc, false);
			read_pwm_state(&nct, &enable, &pwm);
		}

		if (enable == 1 && pwm == 0 && !ff_active) {
			if (uci_cfg.manual_mode) {
				if (eff_temp_mc >= MANUAL_ZERO_TEMP_MC &&
				    force_full_pwm(&nct, "manual zero overtemp", eff_temp_mc, rpm, has_rpm, enable, pwm)) {
					manual_forced = true;
					healed = true;
					zero = 0;
					unstall = 0;
					enable = 1;
					pwm = 255;
				}
			} else if ((temp_mc > auto_thr || eff_temp_mc >= MANUAL_ZERO_TEMP_MC) &&
				   samples >= cfg->supervise_after &&
				   force_full_pwm(&nct, "manual zero", temp_mc, rpm, has_rpm, enable, pwm)) {
				forced = true;
				manual_forced = false;
				healed = true;
				zero = 0;
				unstall = 0;
				enable = 1;
				pwm = 255;
			}
		}

		if (!forced && !manual_forced && !uci_cfg.manual_mode && !healed) {
			ff_pwm = feedforward_pwm_for_temp(eff_temp_mc);
			if (ff_pwm > 0 && (ff_active || ff_pwm > pwm)) {
				if (write_fd_int(nct.pwm1_en_fd, 1) &&
				    write_fd_int(nct.pwm1_fd, ff_pwm)) {
					if (!ff_active)
						syslog(LOG_INFO,
						       "feedforward active (eff_temp=%d mC, nct_temp=%d mC, pwm=%d)",
						       eff_temp_mc, temp_mc, ff_pwm);
					ff_active = true;
					enable = 1;
					pwm = ff_pwm;
				}
			} else if (ff_active && eff_temp_mc <= (FF_TEMP_LOW_MC - FF_HYST_MC)) {
				if (restore_fan_control(&nct, cfg, &uci_cfg, "feedforward cooldown", temp_mc, false)) {
					ff_active = false;
					read_pwm_state(&nct, &enable, &pwm);
				}
			}
		}

		if (healed) {
			zero = 0;
			goto next_sample;
		}

		if (manual_forced || !has_rpm)
			goto next_sample;

		if (rpm == 0) {
			unstall = 0;
			if (!(enable == 1 && pwm == 0) &&
			    (pwm > 0 || temp_mc > auto_thr))
				zero++;
			else
				zero = 0;

			if (zero >= cfg->failsafe_samples &&
			    (!forced || enable != 1 || pwm != 255) &&
			    force_full_pwm(&nct, "tach zero", temp_mc, 0, true, enable, pwm)) {
				zero = 0;
				unstall = 0;
				forced = true;
				ff_active = false;
			}
			goto next_sample;
		}

		zero = 0;
		if (forced) {
			unstall++;
			if (unstall >= cfg->unstall_samples) {
				syslog(LOG_INFO, "fan unstalled (fan1_input=%d temp1_input=%d), restoring fan control",
				       rpm, temp_mc);
				if (restore_fan_control(&nct, cfg, &uci_cfg, "unstall", temp_mc, true)) {
					forced = false;
					ff_active = false;
					unstall = 0;
					zero = 0;
				} else {
					unstall = cfg->unstall_samples - 1;
				}
			}
		}

next_sample:
		if (cfg->monitor_max_samples >= 0 && samples >= cfg->monitor_max_samples)
			break;
		sleep_interruptible(cfg->failsafe_interval_s);
	}

	restore_hw_auto_on_exit(&nct);
	nct_fds_close(&nct);
	close_sensor_slots(slots);
	return 0;
}

#ifndef AIROHA_FAN_MONITOR_UNDER_TEST
int main(int argc, char **argv)
{
	struct monitor_cfg cfg;
	int rc;

	openlog("airoha_fan", LOG_PID, LOG_DAEMON);
	install_signals();
	load_monitor_cfg(&cfg);

	if (argc > 1 && strcmp(argv[1], "--init") == 0)
		rc = init_fan(&cfg);
	else
		rc = monitor_fan(&cfg);

	closelog();
	return rc;
}
#endif
