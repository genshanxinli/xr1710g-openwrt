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
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <syslog.h>
#include <time.h>
#ifndef AIROHA_FAN_MONITOR_UNDER_TEST
#include <uci.h>
#endif
#include <unistd.h>

#define ARRAY_SIZE(a) (sizeof(a) / sizeof((a)[0]))

/* CANON-096 (W2-T13): Cortex-A53 64B L1 cacheline alignment for hot structs. */
#ifndef XR_CACHELINE_BYTES
#define XR_CACHELINE_BYTES 64
#endif
#ifndef XR_CACHELINE_ALIGNED
#define XR_CACHELINE_ALIGNED __attribute__((aligned(XR_CACHELINE_BYTES)))
#endif

#define STOCK_POINT_COUNT 5
#define STOCK_TEMP_1_MC 40000
#define STOCK_TEMP_2_MC 50000
#define STOCK_TEMP_3_MC 60000
#define STOCK_TEMP_4_MC 70000
#define STOCK_TEMP_5_MC 80000
#define STOCK_PWM_1 54
#define STOCK_PWM_2 69
#define STOCK_PWM_3 95
#define STOCK_PWM_4 199
static const int STOCK_TEMPS_MC[STOCK_POINT_COUNT] = {
	STOCK_TEMP_1_MC, STOCK_TEMP_2_MC, STOCK_TEMP_3_MC, STOCK_TEMP_4_MC, STOCK_TEMP_5_MC
};
static const int STOCK_PWMS[STOCK_POINT_COUNT - 1] = {
	STOCK_PWM_1, STOCK_PWM_2, STOCK_PWM_3, STOCK_PWM_4
};

#define AUTO_HYST_MC 3000
#define MANUAL_ZERO_TEMP_MC 65000
#define MANUAL_OVERTEMP_FORCE_MC 80000 /* eff 80C = CPU/PHY/Wi-Fi 95C passive, NCT7802 80C */
#define MANUAL_OVERTEMP_HYST_MC 5000   /* recover strictly below eff 75C (real 90C) */
#define FF_TEMP_LOW_MC 65000
#define FF_TEMP_HIGH_MC 85000
#define FF_HYST_MC 3000
#define FF_PWM_MIN 95
#define FF_PWM_MAX 255

#define DELTA_CPU_MC 15000
#define DELTA_PHY_MC 15000
#define DELTA_WIFI_MC 15000

/*
 * NCT7802 voltage rails (read-only telemetry, zero I2C writes):
 * - in0_input: VCC 3.3V supply (~3320-3328 mV measured in S4-05).
 * - in1_input: static voltage-divider rail (~622-626 mV measured in S4-05),
 *              NOT a dynamic power/Vcore proxy.
 */
#define IN0_MIN_MV 3000
#define IN0_MAX_MV 3600
#define IN1_MIN_MV 500
#define IN1_MAX_MV 750
#define VOLT_WARN_COOLDOWN_SAMPLES 45
#define FAN_ALARM_WARN_COOLDOWN_SAMPLES 45

/* CANON-111: three-mode thermal presets (quiet / balanced / turbo). */
enum fan_profile {
	PROFILE_QUIET = 0,
	PROFILE_BALANCED = 1,
	PROFILE_TURBO = 2,
	PROFILE_COUNT
};

#define QUIET_TEMP_1_MC 45000
#define QUIET_TEMP_2_MC 55000
#define QUIET_TEMP_3_MC 65000
#define QUIET_TEMP_4_MC 73000
#define QUIET_TEMP_5_MC 80000
#define QUIET_PWM_1 54
#define QUIET_PWM_2 64
#define QUIET_PWM_3 90
#define QUIET_PWM_4 199
#define QUIET_FF_LOW_MC 65000
#define QUIET_FF_HIGH_MC 85000
#define QUIET_FF_PWM_MIN 95
#define QUIET_STEP_UP_MS 2000
#define QUIET_STEP_DOWN_MS 4000

#define BALANCED_STEP_UP_MS 1000
#define BALANCED_STEP_DOWN_MS 2500

#define TURBO_TEMP_1_MC 35000
#define TURBO_TEMP_2_MC 45000
#define TURBO_TEMP_3_MC 55000
#define TURBO_TEMP_4_MC 65000
#define TURBO_TEMP_5_MC 75000
#define TURBO_PWM_1 75
#define TURBO_PWM_2 110
#define TURBO_PWM_3 165
#define TURBO_PWM_4 230
#define TURBO_FF_LOW_MC 55000
#define TURBO_FF_HIGH_MC 78000
#define TURBO_FF_PWM_MIN 128
#define TURBO_STEP_UP_MS 250
#define TURBO_STEP_DOWN_MS 1000

/* CANON-111: cross-seasonal LTD temp4 ambient adaptation bounds & hysteresis. */
#define AMBIENT_VALID_MIN_MC 5000
#define AMBIENT_LOW_TAPER_END_MC 10000
#define AMBIENT_HIGH_TAPER_START_MC 60000
#define AMBIENT_VALID_MAX_MC 65000
#define AMBIENT_REF_MC 25000
#define SEASONAL_SHIFT_MAX_POS_MC 3000
#define SEASONAL_SHIFT_MAX_NEG_MC (-5000)
#define SEASONAL_REAPPLY_HYST_MC 2000
#define SEASONAL_COOLDOWN_SAMPLES_DEFAULT 30
#define CURVE_MIN_TEMP_MC 30000
#define CURVE_MAX_TEMP_MC 80000
#define CURVE_MIN_GAP_MC 2000

/* CANON-010: NCT7802Y fan1_min & acoustic ramp bounds. */
#define FAN1_MIN_RPM_DEFAULT 300
#define FAN1_MIN_RPM_MAX 2000
#define STEP_TIME_MIN_MS 0
#define STEP_TIME_MAX_MS 10000

struct fan_profile_spec {
	const char *name;
	int temps_mc[STOCK_POINT_COUNT];
	int pwms[STOCK_POINT_COUNT - 1];
	int ff_low_mc;
	int ff_high_mc;
	int ff_pwm_min;
	int step_up_ms;
	int step_down_ms;
} XR_CACHELINE_ALIGNED;

_Static_assert(_Alignof(struct fan_profile_spec) == XR_CACHELINE_BYTES,
	       "struct fan_profile_spec must be 64B cacheline-aligned");
_Static_assert(sizeof(struct fan_profile_spec) % XR_CACHELINE_BYTES == 0,
	       "struct fan_profile_spec size must be a multiple of 64B");

static const struct fan_profile_spec FAN_PROFILES[PROFILE_COUNT] = {
	[PROFILE_QUIET] = {
		.name = "quiet",
		.temps_mc = {
			QUIET_TEMP_1_MC, QUIET_TEMP_2_MC, QUIET_TEMP_3_MC,
			QUIET_TEMP_4_MC, QUIET_TEMP_5_MC
		},
		.pwms = { QUIET_PWM_1, QUIET_PWM_2, QUIET_PWM_3, QUIET_PWM_4 },
		.ff_low_mc = QUIET_FF_LOW_MC,
		.ff_high_mc = QUIET_FF_HIGH_MC,
		.ff_pwm_min = QUIET_FF_PWM_MIN,
		.step_up_ms = QUIET_STEP_UP_MS,
		.step_down_ms = QUIET_STEP_DOWN_MS,
	},
	[PROFILE_BALANCED] = {
		.name = "balanced",
		.temps_mc = {
			STOCK_TEMP_1_MC, STOCK_TEMP_2_MC, STOCK_TEMP_3_MC,
			STOCK_TEMP_4_MC, STOCK_TEMP_5_MC
		},
		.pwms = { STOCK_PWM_1, STOCK_PWM_2, STOCK_PWM_3, STOCK_PWM_4 },
		.ff_low_mc = FF_TEMP_LOW_MC,
		.ff_high_mc = FF_TEMP_HIGH_MC,
		.ff_pwm_min = FF_PWM_MIN,
		.step_up_ms = BALANCED_STEP_UP_MS,
		.step_down_ms = BALANCED_STEP_DOWN_MS,
	},
	[PROFILE_TURBO] = {
		.name = "turbo",
		.temps_mc = {
			TURBO_TEMP_1_MC, TURBO_TEMP_2_MC, TURBO_TEMP_3_MC,
			TURBO_TEMP_4_MC, TURBO_TEMP_5_MC
		},
		.pwms = { TURBO_PWM_1, TURBO_PWM_2, TURBO_PWM_3, TURBO_PWM_4 },
		.ff_low_mc = TURBO_FF_LOW_MC,
		.ff_high_mc = TURBO_FF_HIGH_MC,
		.ff_pwm_min = TURBO_FF_PWM_MIN,
		.step_up_ms = TURBO_STEP_UP_MS,
		.step_down_ms = TURBO_STEP_DOWN_MS,
	},
};

#define DEFAULT_STATUS_PATH "/run/airoha-fan-monitor.status"
#define DEFAULT_SUBHEALTH_PATH "/run/airoha-fan-monitor.subhealth"
#define DEFAULT_PMSG_PATH "/dev/pmsg0"
#define STATUS_HEARTBEAT_SAMPLES 4

/* CANON-120 (W3-25): 60s in-RAM subhealth ring & ramoops pmsg blackbox limits. */
#define SUBHEALTH_RING_SLOTS 8
#define SUBHEALTH_DUMP_COOLDOWN_SAMPLES 38 /* ~304s at 8s default interval */
#define SUBHEALTH_RETRY_BACKOFF_SAMPLES 4  /* ~32s short backoff on write failure (W3-m17) */
#define SUBHEALTH_RECORD_MAX_BYTES 1536    /* strict ceiling inside 64 KiB ramoops */

#define SUBHEALTH_VOLT_RAIL (1U << 0)
#define SUBHEALTH_OVERTEMP  (1U << 1)
#define SUBHEALTH_FAN_STALL (1U << 2)

#define SUBHEALTH_FLAG_FF_ACTIVE       (1U << 0)
#define SUBHEALTH_FLAG_FORCED          (1U << 1)
#define SUBHEALTH_FLAG_MANUAL_OVERTEMP (1U << 2)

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

/* Compile-time locks for GRILL-09 A integer constants and safety invariants. */
_Static_assert(STOCK_POINT_COUNT == 5, "STOCK_POINT_COUNT must be 5");
_Static_assert(ARRAY_SIZE(STOCK_TEMPS_MC) == STOCK_POINT_COUNT, "STOCK_TEMPS_MC size mismatch");
_Static_assert(ARRAY_SIZE(STOCK_PWMS) == STOCK_POINT_COUNT - 1, "STOCK_PWMS size mismatch");
_Static_assert(STOCK_TEMP_1_MC == 40000 && STOCK_TEMP_2_MC == 50000 &&
	       STOCK_TEMP_3_MC == 60000 && STOCK_TEMP_4_MC == 70000 &&
	       STOCK_TEMP_5_MC == 80000, "STOCK_TEMPS_MC must match GRILL-09 A");
_Static_assert(STOCK_PWM_1 == 54 && STOCK_PWM_2 == 69 &&
	       STOCK_PWM_3 == 95 && STOCK_PWM_4 == 199,
	       "STOCK_PWMS must match GRILL-09 A");
_Static_assert(STOCK_PWM_1 > 0 && STOCK_PWM_4 <= 255, "STOCK_PWMS must forbid zero-spin");
_Static_assert(STOCK_TEMP_1_MC < STOCK_TEMP_2_MC && STOCK_TEMP_2_MC < STOCK_TEMP_3_MC &&
	       STOCK_TEMP_3_MC < STOCK_TEMP_4_MC && STOCK_TEMP_4_MC < STOCK_TEMP_5_MC,
	       "STOCK_TEMPS_MC must be strictly ascending");
_Static_assert(STOCK_PWM_1 <= STOCK_PWM_2 && STOCK_PWM_2 <= STOCK_PWM_3 &&
	       STOCK_PWM_3 <= STOCK_PWM_4, "STOCK_PWMS must be non-decreasing");
_Static_assert(FF_TEMP_LOW_MC == 65000, "FF_TEMP_LOW_MC must be 65000 mC");
_Static_assert(FF_TEMP_HIGH_MC == 85000, "FF_TEMP_HIGH_MC must be 85000 mC");
_Static_assert(FF_HYST_MC == 3000, "FF_HYST_MC must be 3000 mC");
_Static_assert(FF_PWM_MIN == 95, "FF_PWM_MIN must be 95");
_Static_assert(FF_PWM_MAX == 255, "FF_PWM_MAX must be 255");
_Static_assert(FF_TEMP_HIGH_MC > FF_TEMP_LOW_MC, "FF_TEMP_HIGH_MC must exceed FF_TEMP_LOW_MC");
_Static_assert(FF_HYST_MC < FF_TEMP_LOW_MC, "FF_HYST_MC must be below FF_TEMP_LOW_MC");
_Static_assert(MANUAL_OVERTEMP_FORCE_MC == 80000, "MANUAL_OVERTEMP_FORCE_MC must be 80000 mC");
_Static_assert(MANUAL_OVERTEMP_HYST_MC == 5000, "MANUAL_OVERTEMP_HYST_MC must be 5000 mC");
_Static_assert(MANUAL_OVERTEMP_HYST_MC > 0 && MANUAL_OVERTEMP_HYST_MC < MANUAL_OVERTEMP_FORCE_MC,
	       "MANUAL_OVERTEMP_HYST_MC out of range");
_Static_assert(DELTA_CPU_MC == 15000, "DELTA_CPU_MC must be 15000 mC");
_Static_assert(DELTA_PHY_MC == 15000, "DELTA_PHY_MC must be 15000 mC");
_Static_assert(DELTA_WIFI_MC == 15000, "DELTA_WIFI_MC must be 15000 mC");
_Static_assert(SENS_MAX == 9, "SENS_MAX must be 9");
_Static_assert(IN0_MIN_MV < IN0_MAX_MV && IN1_MIN_MV < IN1_MAX_MV, "voltage bounds inverted");

/* Compile-time locks for CANON-111 three-mode presets, seasonal bounds, and CANON-010 limits. */
_Static_assert(PROFILE_QUIET == 0 && PROFILE_BALANCED == 1 && PROFILE_TURBO == 2 && PROFILE_COUNT == 3,
	       "fan_profile enum values must stay stable");
_Static_assert(ARRAY_SIZE(FAN_PROFILES) == PROFILE_COUNT, "FAN_PROFILES size mismatch");
_Static_assert(QUIET_TEMP_1_MC >= CURVE_MIN_TEMP_MC &&
	       QUIET_TEMP_1_MC < QUIET_TEMP_2_MC && QUIET_TEMP_2_MC < QUIET_TEMP_3_MC &&
	       QUIET_TEMP_3_MC < QUIET_TEMP_4_MC && QUIET_TEMP_4_MC < QUIET_TEMP_5_MC &&
	       QUIET_TEMP_5_MC <= CURVE_MAX_TEMP_MC, "QUIET temps must be strictly ascending and <= 80C");
_Static_assert(QUIET_PWM_1 >= STOCK_PWM_1 && QUIET_PWM_1 <= QUIET_PWM_2 &&
	       QUIET_PWM_2 <= QUIET_PWM_3 && QUIET_PWM_3 <= QUIET_PWM_4 && QUIET_PWM_4 <= 255,
	       "QUIET pwms must forbid zero-spin and be non-decreasing");
_Static_assert(QUIET_FF_LOW_MC == FF_TEMP_LOW_MC && QUIET_FF_HIGH_MC == FF_TEMP_HIGH_MC &&
	       QUIET_FF_LOW_MC < QUIET_FF_HIGH_MC && QUIET_FF_PWM_MIN >= FF_PWM_MIN &&
	       QUIET_FF_PWM_MIN <= FF_PWM_MAX, "QUIET must keep 65C eff_temp exit hard-line");
_Static_assert(TURBO_TEMP_1_MC >= CURVE_MIN_TEMP_MC &&
	       TURBO_TEMP_1_MC < TURBO_TEMP_2_MC && TURBO_TEMP_2_MC < TURBO_TEMP_3_MC &&
	       TURBO_TEMP_3_MC < TURBO_TEMP_4_MC && TURBO_TEMP_4_MC < TURBO_TEMP_5_MC &&
	       TURBO_TEMP_5_MC <= CURVE_MAX_TEMP_MC, "TURBO temps must be strictly ascending and <= 80C");
_Static_assert(TURBO_PWM_1 >= STOCK_PWM_1 && TURBO_PWM_1 <= TURBO_PWM_2 &&
	       TURBO_PWM_2 <= TURBO_PWM_3 && TURBO_PWM_3 <= TURBO_PWM_4 && TURBO_PWM_4 <= 255,
	       "TURBO pwms must forbid zero-spin and be non-decreasing");
_Static_assert(TURBO_FF_LOW_MC < TURBO_FF_HIGH_MC && TURBO_FF_LOW_MC > FF_HYST_MC &&
	       TURBO_FF_PWM_MIN >= STOCK_PWM_1 && TURBO_FF_PWM_MIN <= FF_PWM_MAX,
	       "TURBO feedforward bounds invalid");
_Static_assert(QUIET_STEP_UP_MS >= STEP_TIME_MIN_MS && QUIET_STEP_UP_MS <= STEP_TIME_MAX_MS &&
	       QUIET_STEP_DOWN_MS >= STEP_TIME_MIN_MS && QUIET_STEP_DOWN_MS <= STEP_TIME_MAX_MS &&
	       BALANCED_STEP_UP_MS >= STEP_TIME_MIN_MS && BALANCED_STEP_UP_MS <= STEP_TIME_MAX_MS &&
	       BALANCED_STEP_DOWN_MS >= STEP_TIME_MIN_MS && BALANCED_STEP_DOWN_MS <= STEP_TIME_MAX_MS &&
	       TURBO_STEP_UP_MS >= STEP_TIME_MIN_MS && TURBO_STEP_UP_MS <= STEP_TIME_MAX_MS &&
	       TURBO_STEP_DOWN_MS >= STEP_TIME_MIN_MS && TURBO_STEP_DOWN_MS <= STEP_TIME_MAX_MS,
	       "acoustic ramp step times must stay within [0, 10000] ms");
_Static_assert(AMBIENT_VALID_MIN_MC < AMBIENT_REF_MC && AMBIENT_REF_MC < AMBIENT_VALID_MAX_MC,
	       "ambient reference must lie inside valid range");
_Static_assert(AMBIENT_VALID_MIN_MC < AMBIENT_LOW_TAPER_END_MC &&
	       AMBIENT_LOW_TAPER_END_MC < AMBIENT_REF_MC &&
	       AMBIENT_REF_MC < AMBIENT_HIGH_TAPER_START_MC &&
	       AMBIENT_HIGH_TAPER_START_MC < AMBIENT_VALID_MAX_MC,
	       "ambient taper thresholds must be strictly ordered inside valid range");
_Static_assert(SEASONAL_SHIFT_MAX_NEG_MC < 0 && SEASONAL_SHIFT_MAX_POS_MC > 0 &&
	       SEASONAL_REAPPLY_HYST_MC > 0 && SEASONAL_COOLDOWN_SAMPLES_DEFAULT >= 30,
	       "seasonal shift and hysteresis constants invalid");
_Static_assert(CURVE_MIN_TEMP_MC + (STOCK_POINT_COUNT - 1) * CURVE_MIN_GAP_MC <= CURVE_MAX_TEMP_MC,
	       "curve temp span cannot fit 5 strictly ascending points");
_Static_assert(FAN1_MIN_RPM_DEFAULT > 0 && FAN1_MIN_RPM_DEFAULT <= FAN1_MIN_RPM_MAX,
	       "FAN1_MIN_RPM_DEFAULT out of range");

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
	int fan1_min_fd;   /* optional CANON-010 fan1_min (O_RDWR fallback O_RDONLY) */
	int fan1_alarm_fd; /* optional CANON-010 fan1_alarm (O_RDONLY) */
	int step_up_fd;    /* optional CANON-010 pwm1_step_up_time */
	int step_down_fd;  /* optional CANON-010 pwm1_step_down_time */
	int pwm1_fd;
	int pwm1_en_fd;
	int in0_fd; /* optional read-only VCC 3.3V */
	int in1_fd; /* optional read-only static divider rail (~622-626 mV) */
	int auto_temp_fd[STOCK_POINT_COUNT];
	int auto_pwm_fd[STOCK_POINT_COUNT - 1];
} XR_CACHELINE_ALIGNED;

struct status_snapshot {
	int pwm1_enable;
	int pwm1;
	int rpm;
	int temp1_mc;
	int eff_temp_mc;
	bool ff_active;
	bool forced;
	bool manual_forced;
	int in0_mv;
	int in1_mv;
	enum fan_profile profile;
	int ambient_temp4_mc;
	int seasonal_shift_mc;
	int fan1_alarm;
	bool volt_ok;
	unsigned long uci_reloads;
	unsigned long subhealth_dumps;
} XR_CACHELINE_ALIGNED;

/* CANON-106 (W3-06): zero-alloc stat() + env snapshot for on-demand UCI reload. */
struct uci_watch_state {
	bool initialized;
	bool exists;
	dev_t st_dev;
	ino_t st_ino;
	off_t st_size;
	time_t mtime_sec;
	long mtime_nsec;
	bool env_prof_set;
	size_t env_prof_len;
	uint64_t env_prof_hash;
	bool env_adapt_set;
	size_t env_adapt_len;
	uint64_t env_adapt_hash;
	unsigned long uci_reload_count;
};

/* CANON-120 (W3-25): fixed-size in-RAM 60s subhealth trajectory ring (0 malloc). */
struct subhealth_sample {
	unsigned long sample_seq;
	long mono_sec;
	int temp1_mc;
	int eff_temp_mc;
	int max_zone_idx;
	int ambient_mc;
	int in0_mv;
	int in1_mv;
	int rpm;
	int pwm1;
	int pwm1_enable;
	int fan1_alarm;
	unsigned char volt_ok;
	unsigned char flags;
};

struct subhealth_ring {
	struct subhealth_sample slots[SUBHEALTH_RING_SLOTS];
	unsigned int head;
	unsigned int count;
};

_Static_assert(SUBHEALTH_RING_SLOTS == 8,
	       "SUBHEALTH_RING_SLOTS must be 8 (>=60s at 8s default interval)");
_Static_assert(sizeof(struct subhealth_ring) <= 2048,
	       "struct subhealth_ring must stay <= 2048 bytes");
_Static_assert(SUBHEALTH_RECORD_MAX_BYTES <= 1536,
	       "subhealth record must stay <= 1536 bytes for 64 KiB ramoops");
_Static_assert(SUBHEALTH_DUMP_COOLDOWN_SAMPLES >= 30,
	       "subhealth dump cooldown must prevent pmsg flooding");
_Static_assert(SUBHEALTH_RETRY_BACKOFF_SAMPLES > 0 &&
	       SUBHEALTH_RETRY_BACKOFF_SAMPLES <= SUBHEALTH_DUMP_COOLDOWN_SAMPLES,
	       "subhealth retry backoff must be bounded by dump cooldown");

_Static_assert(_Alignof(struct nct_fds) == XR_CACHELINE_BYTES,
	       "struct nct_fds must be 64B cacheline-aligned");
_Static_assert(sizeof(struct nct_fds) % XR_CACHELINE_BYTES == 0,
	       "struct nct_fds size must be a multiple of 64B");
_Static_assert(_Alignof(struct status_snapshot) == XR_CACHELINE_BYTES,
	       "struct status_snapshot must be 64B cacheline-aligned");
_Static_assert(sizeof(struct status_snapshot) % XR_CACHELINE_BYTES == 0,
	       "struct status_snapshot size must be a multiple of 64B");

struct fan_uci_cfg {
	bool has_config;
	bool manual_mode;
	int manual_pwm;
	bool has_curve;
	int point_temp_mc[STOCK_POINT_COUNT];
	int point_pwm[STOCK_POINT_COUNT - 1];
	enum fan_profile profile;
	bool seasonal_adapt;
};

struct monitor_cfg {
	const char *hwmon_root;
	const char *thermal_root;
	const char *uci_confdir;
	const char *status_path;
	const char *subhealth_path;
	const char *pmsg_path;
	int failsafe_temp_mc;
	int failsafe_samples;
	int unstall_samples;
	int failsafe_interval_s;
	int supervise_after;
	int zero_confirm_reads;
	int zero_confirm_sleep_s;
	int recover_cooldown;
	int fan1_min_rpm;
	int seasonal_cooldown_samples;
	int subhealth_cooldown_samples;
	long monitor_max_samples;
};

static volatile sig_atomic_t g_stop_requested = 0;
static volatile sig_atomic_t g_reload_requested = 0;

#ifdef AIROHA_FAN_MONITOR_UNDER_TEST
static void (*g_test_after_sample_cb)(long sample, void *ctx) = NULL;
static void *g_test_after_sample_ctx = NULL;
#endif

static void handle_signal(int sig)
{
	if (sig == SIGHUP)
		g_reload_requested = 1;
	else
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
	const char *status_path = getenv("AIROHA_FAN_STATUS_PATH");
	const char *subhealth_path = getenv("AIROHA_FAN_SUBHEALTH_PATH");
	const char *pmsg_path = getenv("AIROHA_FAN_PMSG_PATH");

	if (!confdir || !*confdir)
		confdir = getenv("UCI_CONFIG_DIR");

	cfg->hwmon_root = env_str("AIROHA_FAN_HWMON_ROOT", "/sys/class/hwmon");
	cfg->thermal_root = env_str("AIROHA_FAN_THERMAL_ROOT", "/sys/class/thermal");
	cfg->uci_confdir = (confdir && *confdir) ? confdir : "/etc/config";
	/* Unset -> default path; explicitly empty "" -> disabled. */
	cfg->status_path = status_path ? status_path : DEFAULT_STATUS_PATH;
	cfg->subhealth_path = subhealth_path ? subhealth_path : DEFAULT_SUBHEALTH_PATH;
	cfg->pmsg_path = pmsg_path ? pmsg_path : DEFAULT_PMSG_PATH;
	cfg->failsafe_temp_mc = (int)env_long("AIROHA_FAN_FAILSAFE_TEMP", 45000, 0, 150000);
	cfg->failsafe_samples = (int)env_long("AIROHA_FAN_FAILSAFE_SAMPLES", 5, 1, 1000);
	cfg->unstall_samples = (int)env_long("AIROHA_FAN_UNSTALL_SAMPLES", 3, 1, 1000);
	cfg->failsafe_interval_s = (int)env_long("AIROHA_FAN_FAILSAFE_INTERVAL", 8, 0, 3600);
	cfg->supervise_after = (int)env_long("AIROHA_FAN_SUPERVISE_AFTER", 2, 1, 1000);
	cfg->zero_confirm_reads = (int)env_long("AIROHA_FAN_ZERO_CONFIRM_READS", 2, 0, 20);
	cfg->zero_confirm_sleep_s = (int)env_long("AIROHA_FAN_ZERO_CONFIRM_SLEEP", 1, 0, 60);
	cfg->recover_cooldown = (int)env_long("AIROHA_FAN_RECOVER_COOLDOWN",
					      cfg->failsafe_samples + 2, 1, 1000);
	cfg->fan1_min_rpm = (int)env_long("AIROHA_FAN_MIN_RPM", FAN1_MIN_RPM_DEFAULT,
					  0, FAN1_MIN_RPM_MAX);
	cfg->seasonal_cooldown_samples = (int)env_long("AIROHA_FAN_SEASONAL_COOLDOWN",
						       SEASONAL_COOLDOWN_SAMPLES_DEFAULT,
						       1, 10000);
	cfg->subhealth_cooldown_samples = (int)env_long("AIROHA_FAN_SUBHEALTH_COOLDOWN",
							SUBHEALTH_DUMP_COOLDOWN_SAMPLES,
							1, 10000);
	cfg->monitor_max_samples = env_long("AIROHA_FAN_MONITOR_MAX_SAMPLES", -1, 0, LONG_MAX);
}

static void sleep_interruptible(int sec)
{
	struct timespec req, rem;

	if (sec <= 0 || g_stop_requested || g_reload_requested)
		return;
	req.tv_sec = sec;
	req.tv_nsec = 0;
	while (nanosleep(&req, &rem) == -1 && errno == EINTR) {
		if (g_stop_requested || g_reload_requested)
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
	nct->fan1_min_fd = -1;
	nct->fan1_alarm_fd = -1;
	nct->step_up_fd = -1;
	nct->step_down_fd = -1;
	nct->pwm1_fd = -1;
	nct->pwm1_en_fd = -1;
	nct->in0_fd = -1;
	nct->in1_fd = -1;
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
	close_fd(&nct->fan1_min_fd);
	close_fd(&nct->fan1_alarm_fd);
	close_fd(&nct->step_up_fd);
	close_fd(&nct->step_down_fd);
	close_fd(&nct->pwm1_fd);
	close_fd(&nct->pwm1_en_fd);
	close_fd(&nct->in0_fd);
	close_fd(&nct->in1_fd);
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
	nct->fan1_min_fd = open_sysfs(dir, "fan1_min", O_RDWR);
	if (nct->fan1_min_fd < 0)
		nct->fan1_min_fd = open_sysfs(dir, "fan1_min", O_RDONLY);
	nct->fan1_alarm_fd = open_sysfs(dir, "fan1_alarm", O_RDONLY);
	nct->step_up_fd = open_sysfs(dir, "pwm1_step_up_time", O_RDWR);
	if (nct->step_up_fd < 0)
		nct->step_up_fd = open_sysfs(dir, "pwm1_step_up_time", O_RDONLY);
	nct->step_down_fd = open_sysfs(dir, "pwm1_step_down_time", O_RDWR);
	if (nct->step_down_fd < 0)
		nct->step_down_fd = open_sysfs(dir, "pwm1_step_down_time", O_RDONLY);
	nct->in0_fd = open_sysfs(dir, "in0_input", O_RDONLY);
	nct->in1_fd = open_sysfs(dir, "in1_input", O_RDONLY);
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

static const char *fan_profile_name(enum fan_profile profile)
{
	if ((unsigned int)profile >= PROFILE_COUNT)
		return FAN_PROFILES[PROFILE_BALANCED].name;
	return FAN_PROFILES[profile].name;
}

static bool parse_fan_profile(const char *s, enum fan_profile *out)
{
	if (!s || !*s)
		return false;
	if (strcmp(s, "quiet") == 0) {
		*out = PROFILE_QUIET;
		return true;
	}
	if (strcmp(s, "balanced") == 0) {
		*out = PROFILE_BALANCED;
		return true;
	}
	if (strcmp(s, "turbo") == 0) {
		*out = PROFILE_TURBO;
		return true;
	}
	return false;
}

static bool parse_bool_flag(const char *s, bool *out)
{
	if (!s || !*s)
		return false;
	if (strcmp(s, "1") == 0 || strcmp(s, "true") == 0 ||
	    strcmp(s, "yes") == 0 || strcmp(s, "on") == 0) {
		*out = true;
		return true;
	}
	if (strcmp(s, "0") == 0 || strcmp(s, "false") == 0 ||
	    strcmp(s, "no") == 0 || strcmp(s, "off") == 0) {
		*out = false;
		return true;
	}
	return false;
}

static void apply_env_fan_overrides(struct fan_uci_cfg *out)
{
	const char *env_prof = getenv("AIROHA_FAN_PROFILE");
	const char *env_adapt = getenv("AIROHA_FAN_SEASONAL_ADAPT");
	enum fan_profile parsed_prof;
	bool parsed_adapt;

	if (env_prof && *env_prof) {
		if (parse_fan_profile(env_prof, &parsed_prof))
			out->profile = parsed_prof;
		else
			out->profile = PROFILE_BALANCED;
	}
	if (env_adapt && *env_adapt) {
		if (parse_bool_flag(env_adapt, &parsed_adapt))
			out->seasonal_adapt = parsed_adapt;
	}
}

static bool curve_temps_valid(const int temps_mc[STOCK_POINT_COUNT]);

static void load_fan_uci(const struct monitor_cfg *cfg, struct fan_uci_cfg *out)
{
	struct uci_context *ctx;
	struct uci_package *pkg = NULL;
	const char *mode, *preset, *manual_str, *profile_str, *adapt_str;
	enum fan_profile parsed_prof;
	bool parsed_adapt;
	char opt[32];
	int i, prev_temp = -1;

	memset(out, 0, sizeof(*out));
	out->manual_pwm = -1;
	out->profile = PROFILE_BALANCED;
	out->seasonal_adapt = true;

	ctx = uci_alloc_context();
	if (!ctx) {
		apply_env_fan_overrides(out);
		return;
	}
	if (cfg->uci_confdir && *cfg->uci_confdir)
		uci_set_confdir(ctx, cfg->uci_confdir);

	if (uci_load(ctx, "fan", &pkg) != UCI_OK || !pkg) {
		uci_free_context(ctx);
		apply_env_fan_overrides(out);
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

	profile_str = uci_lookup_str(ctx, pkg, "settings", "profile");
	if (profile_str && parse_fan_profile(profile_str, &parsed_prof))
		out->profile = parsed_prof;

	adapt_str = uci_lookup_str(ctx, pkg, "settings", "seasonal_adapt");
	if (adapt_str && parse_bool_flag(adapt_str, &parsed_adapt))
		out->seasonal_adapt = parsed_adapt;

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
		if (valid && !curve_temps_valid(out->point_temp_mc)) {
			syslog(LOG_WARNING,
			       "UCI custom curve '%s' failed curve_temps_valid (min=%d max=%d min_gap=%d mC), falling back to built-in profile '%s'",
			       preset, CURVE_MIN_TEMP_MC, CURVE_MAX_TEMP_MC,
			       CURVE_MIN_GAP_MC, fan_profile_name(out->profile));
			valid = false;
		} else if (!valid) {
			syslog(LOG_WARNING,
			       "UCI custom curve '%s' invalid or incomplete, falling back to built-in profile '%s'",
			       preset, fan_profile_name(out->profile));
		}
		if (!valid) {
			memset(out->point_temp_mc, 0, sizeof(out->point_temp_mc));
			memset(out->point_pwm, 0, sizeof(out->point_pwm));
		}
		out->has_curve = valid;
	}

	uci_unload(ctx, pkg);
	uci_free_context(ctx);
	apply_env_fan_overrides(out);
}

static uint64_t fnv1a_str(const char *s, size_t *out_len)
{
	uint64_t h = 14695981039346656037ULL;
	size_t n = 0;

	if (!s) {
		*out_len = 0;
		return 0;
	}
	while (s[n] != '\0') {
		h ^= (unsigned char)s[n];
		h *= 1099511628211ULL;
		n++;
	}
	*out_len = n;
	return h;
}

static bool maybe_reload_fan_uci(const struct monitor_cfg *cfg,
				 struct uci_watch_state *watch,
				 struct fan_uci_cfg *out,
				 bool force,
				 bool *out_sighup_reloaded)
{
	const char *confdir = (cfg->uci_confdir && *cfg->uci_confdir) ?
		cfg->uci_confdir : "/etc/config";
	const char *env_prof = getenv("AIROHA_FAN_PROFILE");
	const char *env_adapt = getenv("AIROHA_FAN_SEASONAL_ADAPT");
	char path[PATH_MAX];
	struct stat st;
	bool cur_exists = false;
	bool stat_changed = false;
	bool env_changed = false;
	bool sighup = false;
	bool prof_set = (env_prof != NULL);
	bool adapt_set = (env_adapt != NULL);
	size_t prof_len = 0, adapt_len = 0;
	uint64_t prof_hash = fnv1a_str(env_prof, &prof_len);
	uint64_t adapt_hash = fnv1a_str(env_adapt, &adapt_len);
	int n;

	if (out_sighup_reloaded)
		*out_sighup_reloaded = false;

	if (g_reload_requested) {
		g_reload_requested = 0;
		sighup = true;
		syslog(LOG_INFO, "SIGHUP received, reloading fan UCI config");
	}

	n = snprintf(path, sizeof(path), "%s/fan", confdir);
	if (n > 0 && (size_t)n < sizeof(path) && stat(path, &st) == 0)
		cur_exists = true;

	if (watch->initialized) {
		if (cur_exists != watch->exists) {
			stat_changed = true;
		} else if (cur_exists) {
			if (st.st_dev != watch->st_dev ||
			    st.st_ino != watch->st_ino ||
			    st.st_size != watch->st_size ||
			    st.st_mtim.tv_sec != watch->mtime_sec ||
			    st.st_mtim.tv_nsec != watch->mtime_nsec)
				stat_changed = true;
		}
		if (prof_set != watch->env_prof_set ||
		    prof_len != watch->env_prof_len ||
		    prof_hash != watch->env_prof_hash ||
		    adapt_set != watch->env_adapt_set ||
		    adapt_len != watch->env_adapt_len ||
		    adapt_hash != watch->env_adapt_hash)
			env_changed = true;
	}

	if (!force && watch->initialized && !sighup && !stat_changed && !env_changed)
		return false;

	load_fan_uci(cfg, out);
	watch->initialized = true;
	watch->exists = cur_exists;
	if (cur_exists) {
		watch->st_dev = st.st_dev;
		watch->st_ino = st.st_ino;
		watch->st_size = st.st_size;
		watch->mtime_sec = st.st_mtim.tv_sec;
		watch->mtime_nsec = st.st_mtim.tv_nsec;
	} else {
		watch->st_dev = 0;
		watch->st_ino = 0;
		watch->st_size = 0;
		watch->mtime_sec = 0;
		watch->mtime_nsec = 0;
	}
	watch->env_prof_set = prof_set;
	watch->env_prof_len = prof_len;
	watch->env_prof_hash = prof_hash;
	watch->env_adapt_set = adapt_set;
	watch->env_adapt_len = adapt_len;
	watch->env_adapt_hash = adapt_hash;
	watch->uci_reload_count++;
	if (out_sighup_reloaded)
		*out_sighup_reloaded = sighup;
	return true;
}

static int compute_seasonal_shift_mc(bool enabled, bool has_ambient, int ambient_mc)
{
	int diff, shift;

	if (!enabled || !has_ambient ||
	    ambient_mc < AMBIENT_VALID_MIN_MC || ambient_mc > AMBIENT_VALID_MAX_MC)
		return 0;

	diff = AMBIENT_REF_MC - ambient_mc;
	shift = diff / 3;
	if (shift > SEASONAL_SHIFT_MAX_POS_MC)
		shift = SEASONAL_SHIFT_MAX_POS_MC;
	else if (shift < SEASONAL_SHIFT_MAX_NEG_MC)
		shift = SEASONAL_SHIFT_MAX_NEG_MC;

	/*
	 * W2-m01: smoothly taper shift to 0 at both edges of [AMBIENT_VALID_MIN_MC,
	 * AMBIENT_VALID_MAX_MC] so crossing 65000<->65001 mC (or 5000<->4999 mC)
	 * never introduces a discontinuous step jump.
	 */
	if (ambient_mc > AMBIENT_HIGH_TAPER_START_MC) {
		long rem = (long)AMBIENT_VALID_MAX_MC - (long)ambient_mc;
		long span = (long)AMBIENT_VALID_MAX_MC - (long)AMBIENT_HIGH_TAPER_START_MC;

		shift = (int)(((long)shift * rem) / span);
	} else if (ambient_mc < AMBIENT_LOW_TAPER_END_MC) {
		long rem = (long)ambient_mc - (long)AMBIENT_VALID_MIN_MC;
		long span = (long)AMBIENT_LOW_TAPER_END_MC - (long)AMBIENT_VALID_MIN_MC;

		shift = (int)(((long)shift * rem) / span);
	}
	return shift;
}

static bool curve_temps_valid(const int temps_mc[STOCK_POINT_COUNT])
{
	size_t i;

	if (temps_mc[0] < CURVE_MIN_TEMP_MC ||
	    temps_mc[STOCK_POINT_COUNT - 1] > CURVE_MAX_TEMP_MC)
		return false;
	for (i = 1; i < STOCK_POINT_COUNT; i++) {
		if (temps_mc[i] - temps_mc[i - 1] < CURVE_MIN_GAP_MC)
			return false;
	}
	return true;
}

static void build_adjusted_curve(const int base_temps[STOCK_POINT_COUNT], int shift_mc,
				 int out_temps[STOCK_POINT_COUNT])
{
	size_t i;

	for (i = 0; i < STOCK_POINT_COUNT; i++) {
		int delta = 0;
		int t;

		if (shift_mc > 0) {
			/* Winter: only relax lower start points; keep upper protection intact. */
			if (i <= 1)
				delta = shift_mc;
			else if (i == 2)
				delta = shift_mc / 2;
		} else if (shift_mc < 0) {
			/* Summer: shift curve downward to pre-cool earlier. */
			delta = shift_mc;
		}
		t = base_temps[i] + delta;
		if (t < CURVE_MIN_TEMP_MC)
			t = CURVE_MIN_TEMP_MC;
		if (t > CURVE_MAX_TEMP_MC)
			t = CURVE_MAX_TEMP_MC;
		out_temps[i] = t;
	}

	/* Enforce ceiling and strictly ascending >= CURVE_MIN_GAP_MC spacing. */
	if (out_temps[STOCK_POINT_COUNT - 1] > CURVE_MAX_TEMP_MC)
		out_temps[STOCK_POINT_COUNT - 1] = CURVE_MAX_TEMP_MC;
	for (i = STOCK_POINT_COUNT - 1; i > 0; i--) {
		int max_prev = out_temps[i] - CURVE_MIN_GAP_MC;

		if (out_temps[i - 1] > max_prev)
			out_temps[i - 1] = max_prev;
	}
	if (out_temps[0] < CURVE_MIN_TEMP_MC)
		out_temps[0] = CURVE_MIN_TEMP_MC;
	for (i = 1; i < STOCK_POINT_COUNT; i++) {
		int min_cur = out_temps[i - 1] + CURVE_MIN_GAP_MC;

		if (out_temps[i] < min_cur)
			out_temps[i] = min_cur;
	}
}

static void apply_fan1_min(struct nct_fds *nct, int min_rpm)
{
	if (!nct->valid || min_rpm <= 0 || min_rpm > FAN1_MIN_RPM_MAX || nct->fan1_min_fd < 0)
		return;
	if (!write_fd_int(nct->fan1_min_fd, min_rpm))
		syslog(LOG_DEBUG, "optional fan1_min=%d write skipped/failed on %s", min_rpm, nct->dir);
}

static void apply_acoustic_ramp(struct nct_fds *nct, enum fan_profile profile)
{
	const struct fan_profile_spec *spec;

	if (!nct->valid)
		return;
	if ((unsigned int)profile >= PROFILE_COUNT)
		profile = PROFILE_BALANCED;
	spec = &FAN_PROFILES[profile];

	if (nct->step_up_fd >= 0 &&
	    spec->step_up_ms >= STEP_TIME_MIN_MS && spec->step_up_ms <= STEP_TIME_MAX_MS) {
		if (!write_fd_int(nct->step_up_fd, spec->step_up_ms))
			syslog(LOG_DEBUG, "optional pwm1_step_up_time=%d write failed on %s",
			       spec->step_up_ms, nct->dir);
	}
	if (nct->step_down_fd >= 0 &&
	    spec->step_down_ms >= STEP_TIME_MIN_MS && spec->step_down_ms <= STEP_TIME_MAX_MS) {
		if (!write_fd_int(nct->step_down_fd, spec->step_down_ms))
			syslog(LOG_DEBUG, "optional pwm1_step_down_time=%d write failed on %s",
			       spec->step_down_ms, nct->dir);
	}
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

static bool apply_curve_profile_fds(struct nct_fds *nct,
				    const int temps_mc[STOCK_POINT_COUNT],
				    const int pwms[STOCK_POINT_COUNT - 1],
				    enum fan_profile profile)
{
	bool ok = apply_curve_fds(nct, temps_mc, pwms);

	if (ok)
		apply_acoustic_ramp(nct, profile);
	return ok;
}

static bool apply_profile_curve(struct nct_fds *nct, enum fan_profile profile, int shift_mc)
{
	const struct fan_profile_spec *spec;
	int adj_temps[STOCK_POINT_COUNT];

	if ((unsigned int)profile >= PROFILE_COUNT)
		profile = PROFILE_BALANCED;
	spec = &FAN_PROFILES[profile];
	build_adjusted_curve(spec->temps_mc, shift_mc, adj_temps);
	if (!curve_temps_valid(adj_temps))
		return false;
	return apply_curve_profile_fds(nct, adj_temps, spec->pwms, profile);
}

static bool apply_stock_curve(struct nct_fds *nct)
{
	return apply_curve_profile_fds(nct, STOCK_TEMPS_MC, STOCK_PWMS, PROFILE_BALANCED);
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
			if (t > INT_MAX - AUTO_HYST_MC)
				auto_thr = INT_MAX;
			else if (t + AUTO_HYST_MC > auto_thr)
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
				int temp_mc, bool allow_manual, int shift_mc,
				int *out_applied_shift)
{
	int en = -1, pwm = -1;

	apply_fan1_min(nct, cfg->fan1_min_rpm);

	if (uci_cfg->has_config) {
		if (uci_cfg->manual_mode && allow_manual && uci_cfg->manual_pwm >= 0) {
			bool matched = false;
			int attempt;

			for (attempt = 0; attempt < 2; attempt++) {
				if (write_fd_int(nct->pwm1_en_fd, 1) &&
				    write_fd_int(nct->pwm1_fd, uci_cfg->manual_pwm) &&
				    read_pwm_state(nct, &en, &pwm) &&
				    en == 1 && pwm == uci_cfg->manual_pwm) {
					matched = true;
					break;
				}
			}
			if (matched) {
				if (out_applied_shift)
					*out_applied_shift = 0;
				syslog(LOG_INFO,
				       "UCI manual restored fan control (%s): pwm1_enable=%d pwm1=%d temp1_input=%d",
				       reason, en, pwm, temp_mc);
				return true;
			}
			syslog(LOG_WARNING,
			       "UCI manual restore readback mismatch (%s): want pwm1_enable=1 pwm1=%d, got pwm1_enable=%d pwm1=%d; falling back",
			       reason, uci_cfg->manual_pwm, en, pwm);
		} else if (!uci_cfg->manual_mode && uci_cfg->has_curve) {
			if (apply_curve_profile_fds(nct, uci_cfg->point_temp_mc,
						    uci_cfg->point_pwm, uci_cfg->profile) &&
			    read_pwm_state(nct, &en, &pwm) && en == 2) {
				int thr = get_auto_threshold(nct, cfg, false, temp_mc);

				if (allow_manual || pwm != 0 || temp_mc <= thr) {
					if (out_applied_shift)
						*out_applied_shift = 0;
					syslog(LOG_INFO,
					       "UCI curve restored fan control (%s): pwm1_enable=%d pwm1=%d temp1_input=%d",
					       reason, en, pwm, temp_mc);
					return true;
				}
			}
		}
	}

	if (apply_profile_curve(nct, uci_cfg->profile, shift_mc) &&
	    read_pwm_state(nct, &en, &pwm) && en == 2) {
		if (out_applied_shift)
			*out_applied_shift = shift_mc;
		syslog(LOG_INFO,
		       "profile '%s' curve applied (%s, shift=%d mC): pwm1_enable=%d pwm1=%d temp1_input=%d",
		       fan_profile_name(uci_cfg->profile), reason, shift_mc, en, pwm, temp_mc);
		return true;
	}

	if (apply_stock_curve(nct) && read_pwm_state(nct, &en, &pwm) && en == 2) {
		if (out_applied_shift)
			*out_applied_shift = 0;
		syslog(LOG_INFO,
		       "stock curve applied (%s): pwm1_enable=%d pwm1=%d temp1_input=%d",
		       reason, en, pwm, temp_mc);
		return true;
	}

	syslog(LOG_ERR, "stock curve apply failed (%s): pwm1_enable=%d temp1_input=%d",
	       reason, en, temp_mc);
	return false;
}

static int compute_feedforward_temp_zone(struct sensor_slot slots[SENS_MAX],
					 int fallback_nct_mc,
					 int *out_max_zone)
{
	int max_eff = fallback_nct_mc;
	int max_zone = SENS_NCT_EXT;
	size_t i;

	for (i = 0; i < SENS_MAX; i++) {
		int val, eff;

		if (slots[i].fd < 0)
			continue;
		if (!pread_int(slots[i].fd, &val))
			continue;
		if (val < INT_MIN + slots[i].delta_mc)
			continue;
		eff = val - slots[i].delta_mc;
		if (eff > max_eff) {
			max_eff = eff;
			max_zone = (int)i;
		}
	}
	if (out_max_zone)
		*out_max_zone = max_zone;
	return max_eff;
}

#ifdef AIROHA_FAN_MONITOR_UNDER_TEST
static int compute_feedforward_temp(struct sensor_slot slots[SENS_MAX], int fallback_nct_mc)
{
	return compute_feedforward_temp_zone(slots, fallback_nct_mc, NULL);
}
#endif

static int feedforward_pwm_for_profile(enum fan_profile profile, int eff_temp_mc)
{
	const struct fan_profile_spec *spec;
	long num, den, pwm;

	if ((unsigned int)profile >= PROFILE_COUNT)
		profile = PROFILE_BALANCED;
	spec = &FAN_PROFILES[profile];

	if (eff_temp_mc <= spec->ff_low_mc)
		return 0;
	if (eff_temp_mc >= spec->ff_high_mc)
		return FF_PWM_MAX;
	num = (long)(eff_temp_mc - spec->ff_low_mc) * (FF_PWM_MAX - spec->ff_pwm_min);
	den = spec->ff_high_mc - spec->ff_low_mc;
	pwm = spec->ff_pwm_min + (num / den);
	if (pwm > FF_PWM_MAX)
		pwm = FF_PWM_MAX;
	return (int)pwm;
}

#ifdef AIROHA_FAN_MONITOR_UNDER_TEST
static int feedforward_pwm_for_temp(int eff_temp_mc)
{
	return feedforward_pwm_for_profile(PROFILE_BALANCED, eff_temp_mc);
}
#endif

static int read_fan1_alarm(int fd)
{
	int v;

	if (fd < 0 || !pread_int(fd, &v) || v < 0)
		return -1;
	return v != 0 ? 1 : 0;
}

static void read_voltage_rail_mv(int fd, bool *has_val, int *mv)
{
	int v;

	if (fd >= 0 && pread_int(fd, &v) && v >= 0) {
		*has_val = true;
		*mv = v;
	} else {
		*has_val = false;
		*mv = -1;
	}
}

static bool write_all(int fd, const char *buf, size_t len)
{
	size_t off = 0;

	while (off < len) {
		ssize_t n = write(fd, buf + off, len - off);

		if (n < 0) {
			if (errno == EINTR)
				continue;
			return false;
		}
		if (n == 0)
			return false;
		off += (size_t)n;
	}
	return true;
}

static void subhealth_ring_init(struct subhealth_ring *ring)
{
	memset(ring, 0, sizeof(*ring));
}

static void subhealth_ring_push(struct subhealth_ring *ring, const struct subhealth_sample *s)
{
	ring->slots[ring->head] = *s;
	ring->head = (ring->head + 1U) % SUBHEALTH_RING_SLOTS;
	if (ring->count < SUBHEALTH_RING_SLOTS)
		ring->count++;
}

static int format_subhealth_record(const struct subhealth_ring *ring,
				   const struct sensor_slot slots[SENS_MAX],
				   unsigned int reason_mask,
				   char *out, size_t out_sz)
{
	const struct subhealth_sample *cur;
	const char *zone_name = "unknown";
	size_t limit, pos = 0;
	unsigned int latest_idx, start_idx, i;
	int n;

	if (!ring || ring->count == 0 || !out || out_sz < 128)
		return -1;

	limit = out_sz - 1;
	if (limit > SUBHEALTH_RECORD_MAX_BYTES)
		limit = SUBHEALTH_RECORD_MAX_BYTES;

	latest_idx = (ring->head + SUBHEALTH_RING_SLOTS - 1U) % SUBHEALTH_RING_SLOTS;
	cur = &ring->slots[latest_idx];
	if (cur->max_zone_idx >= 0 && cur->max_zone_idx < SENS_MAX &&
	    slots[cur->max_zone_idx].label)
		zone_name = slots[cur->max_zone_idx].label;

	n = snprintf(out, limit,
		     "XR1710G_SUBHEALTH reason=0x%x mono_s=%ld eff_mc=%d max_zone=%s "
		     "in0_mv=%d in1_static_mv=%d rpm=%d pwm=%d en=%d alarm=%d volt_ok=%u "
		     "hist_n=%u hist=",
		     reason_mask,
		     cur->mono_sec,
		     cur->eff_temp_mc,
		     zone_name,
		     cur->in0_mv,
		     cur->in1_mv,
		     cur->rpm,
		     cur->pwm1,
		     cur->pwm1_enable,
		     cur->fan1_alarm,
		     (unsigned int)cur->volt_ok,
		     ring->count);
	if (n <= 0 || (size_t)n >= limit - 1)
		return -1;
	pos = (size_t)n;

	start_idx = (ring->count < SUBHEALTH_RING_SLOTS) ? 0U : ring->head;
	for (i = 0; i < ring->count; i++) {
		const struct subhealth_sample *s =
			&ring->slots[(start_idx + i) % SUBHEALTH_RING_SLOTS];
		char item[96];
		int ilen = snprintf(item, sizeof(item), "%s%lu:%d:%d:%d:%d",
				    i == 0 ? "" : ",",
				    s->sample_seq,
				    s->eff_temp_mc,
				    s->in0_mv,
				    s->in1_mv,
				    s->rpm);

		if (ilen <= 0 || (size_t)ilen >= sizeof(item))
			return -1;
		/* Reserve 1 byte for trailing newline. */
		if (pos + (size_t)ilen >= limit)
			break;
		memcpy(out + pos, item, (size_t)ilen);
		pos += (size_t)ilen;
	}

	out[pos++] = '\n';
	out[pos] = '\0';
	return (int)pos;
}

static bool write_subhealth_blackbox(const struct monitor_cfg *cfg,
				     const struct subhealth_ring *ring,
				     const struct sensor_slot slots[SENS_MAX],
				     unsigned int reason_mask)
{
	char rec[SUBHEALTH_RECORD_MAX_BYTES + 1];
	int rec_len;
	bool wrote_any = false;

	rec_len = format_subhealth_record(ring, slots, reason_mask, rec, sizeof(rec));
	if (rec_len <= 0 || rec_len > SUBHEALTH_RECORD_MAX_BYTES)
		return false;

	if (cfg->subhealth_path && *cfg->subhealth_path) {
		struct stat st;
		char tmp_path[PATH_MAX];
		int path_len;

		if (lstat(cfg->subhealth_path, &st) == 0 && !S_ISREG(st.st_mode)) {
			syslog(LOG_WARNING,
			       "subhealth path %s is not a regular file (symlink/special refused)",
			       cfg->subhealth_path);
		} else {
			path_len = snprintf(tmp_path, sizeof(tmp_path), "%s.tmp.%ld",
					    cfg->subhealth_path, (long)getpid());
			if (path_len > 0 && (size_t)path_len < sizeof(tmp_path)) {
				int fd = open(tmp_path,
					      O_WRONLY | O_CREAT | O_TRUNC | O_NOFOLLOW | O_CLOEXEC,
					      0644);
				if (fd >= 0) {
					bool ok = write_all(fd, rec, (size_t)rec_len);

					if (close(fd) != 0)
						ok = false;
					if (ok && rename(tmp_path, cfg->subhealth_path) == 0) {
						wrote_any = true;
					} else {
						(void)unlink(tmp_path);
					}
				}
			}
		}
	}

	if (cfg->pmsg_path && *cfg->pmsg_path) {
		int pfd = open(cfg->pmsg_path,
			       O_WRONLY | O_APPEND | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC);

		if (pfd >= 0) {
			ssize_t wn;

			do {
				wn = write(pfd, rec, (size_t)rec_len);
			} while (wn == -1 && errno == EINTR);
			if (wn == rec_len)
				wrote_any = true;
			close(pfd);
		}
	}

	return wrote_any;
}

static int write_status_snapshot(const char *status_path, const struct status_snapshot *st)
{
	struct timespec ts;
	char tmp_path[PATH_MAX];
	char buf[1024];
	int path_len, buf_len, fd;
	bool ok;

	if (!status_path || !*status_path)
		return -1;
	if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0) {
		ts.tv_sec = 0;
		ts.tv_nsec = 0;
	}
	path_len = snprintf(tmp_path, sizeof(tmp_path), "%s.tmp.%ld",
			    status_path, (long)getpid());
	if (path_len <= 0 || (size_t)path_len >= sizeof(tmp_path))
		return -1;
	buf_len = snprintf(buf, sizeof(buf),
			   "mono_s=%ld\n"
			   "pwm1_enable=%d\n"
			   "pwm1=%d\n"
			   "rpm=%d\n"
			   "temp1_mc=%d\n"
			   "eff_temp_mc=%d\n"
			   "ff_active=%d\n"
			   "forced=%d\n"
			   "manual_forced=%d\n"
			   "in0_mv=%d\n"
			   "in1_mv=%d\n"
			   "profile=%s\n"
			   "ambient_temp4_mc=%d\n"
			   "seasonal_shift_mc=%d\n"
			   "fan1_alarm=%d\n"
			   "volt_ok=%d\n"
			   "uci_reloads=%lu\n"
			   "subhealth_dumps=%lu\n",
			   (long)ts.tv_sec,
			   st->pwm1_enable,
			   st->pwm1,
			   st->rpm,
			   st->temp1_mc,
			   st->eff_temp_mc,
			   st->ff_active ? 1 : 0,
			   st->forced ? 1 : 0,
			   st->manual_forced ? 1 : 0,
			   st->in0_mv,
			   st->in1_mv,
			   fan_profile_name(st->profile),
			   st->ambient_temp4_mc,
			   st->seasonal_shift_mc,
			   st->fan1_alarm,
			   st->volt_ok ? 1 : 0,
			   st->uci_reloads,
			   st->subhealth_dumps);
	if (buf_len <= 0 || (size_t)buf_len >= sizeof(buf))
		return -1;

	fd = open(tmp_path, O_WRONLY | O_CREAT | O_TRUNC | O_NOFOLLOW | O_CLOEXEC, 0644);
	if (fd < 0)
		return -1;
	ok = write_all(fd, buf, (size_t)buf_len);
	if (close(fd) != 0)
		ok = false;
	if (!ok || rename(tmp_path, status_path) != 0) {
		(void)unlink(tmp_path);
		return -1;
	}
	return 0;
}

static bool status_snapshot_equal(const struct status_snapshot *a, const struct status_snapshot *b)
{
	return a->pwm1_enable == b->pwm1_enable &&
	       a->pwm1 == b->pwm1 &&
	       a->rpm == b->rpm &&
	       a->temp1_mc == b->temp1_mc &&
	       a->eff_temp_mc == b->eff_temp_mc &&
	       a->ff_active == b->ff_active &&
	       a->forced == b->forced &&
	       a->manual_forced == b->manual_forced &&
	       a->in0_mv == b->in0_mv &&
	       a->in1_mv == b->in1_mv &&
	       a->profile == b->profile &&
	       a->ambient_temp4_mc == b->ambient_temp4_mc &&
	       a->seasonal_shift_mc == b->seasonal_shift_mc &&
	       a->fan1_alarm == b->fan1_alarm &&
	       a->volt_ok == b->volt_ok &&
	       a->uci_reloads == b->uci_reloads &&
	       a->subhealth_dumps == b->subhealth_dumps;
}

static int init_fan(const struct monitor_cfg *cfg)
{
	struct nct_fds nct;
	struct sensor_slot slots[SENS_MAX];
	struct fan_uci_cfg uci_cfg;
	int t = -1, f = -1, p = -1, e = -1, in0_mv = -1, in1_mv = -1;
	int ambient_mc = -1, shift_mc = 0;
	bool has_t, has_f, has_p, has_e, has_in0, has_in1, has_ambient;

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
	has_ambient = (slots[SENS_NCT_INT].fd >= 0) && pread_int(slots[SENS_NCT_INT].fd, &ambient_mc);
	read_voltage_rail_mv(nct.in0_fd, &has_in0, &in0_mv);
	read_voltage_rail_mv(nct.in1_fd, &has_in1, &in1_mv);
	load_fan_uci(cfg, &uci_cfg);
	shift_mc = uci_cfg.has_curve ? 0 :
		compute_seasonal_shift_mc(uci_cfg.seasonal_adapt, has_ambient, ambient_mc);

	syslog(LOG_INFO,
	       "%s: temp1_input=%d%s temp4_input=%d%s fan1_input=%d%s pwm1=%d%s pwm1_enable=%d%s in0_mv=%d%s in1_static_rail_mv=%d%s profile=%s shift_mc=%d",
	       nct.dir,
	       has_t ? t : -1, has_t ? "" : "(?)",
	       has_ambient ? ambient_mc : -1, has_ambient ? "" : "(?)",
	       has_f ? f : -1, has_f ? "" : "(?)",
	       has_p ? p : -1, has_p ? "" : "(?)",
	       has_e ? e : -1, has_e ? "" : "(?)",
	       has_in0 ? in0_mv : -1, has_in0 ? "" : "(?)",
	       has_in1 ? in1_mv : -1, has_in1 ? "" : "(?)",
	       fan_profile_name(uci_cfg.profile), shift_mc);

	apply_fan1_min(&nct, cfg->fan1_min_rpm);

	if (!uci_cfg.manual_mode) {
		if (uci_cfg.has_curve) {
			if (!apply_curve_profile_fds(&nct, uci_cfg.point_temp_mc,
						     uci_cfg.point_pwm, uci_cfg.profile))
				syslog(LOG_ERR, "initial UCI curve apply failed on %s", nct.dir);
		} else if (!apply_profile_curve(&nct, uci_cfg.profile, shift_mc)) {
			if (!apply_stock_curve(&nct))
				syslog(LOG_ERR, "initial profile/stock curve apply failed on %s", nct.dir);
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

static void sync_applied_curve_points(const struct fan_uci_cfg *uci_cfg,
				      int applied_temp[STOCK_POINT_COUNT],
				      int applied_pwm[STOCK_POINT_COUNT - 1])
{
	if (uci_cfg->has_curve) {
		memcpy(applied_temp, uci_cfg->point_temp_mc,
		       sizeof(uci_cfg->point_temp_mc));
		memcpy(applied_pwm, uci_cfg->point_pwm,
		       sizeof(uci_cfg->point_pwm));
	}
}

static int monitor_fan(const struct monitor_cfg *cfg)
{
	struct nct_fds nct;
	struct sensor_slot slots[SENS_MAX];
	struct fan_uci_cfg uci_cfg;
	struct uci_watch_state uci_watch;
	struct subhealth_ring sh_ring;
	long samples = 0, status_last_written_sample = 0;
	long last_curve_apply_sample;
	int zero = 0, unstall = 0;
	bool forced = false, manual_forced = false, manual_overtemp_forced = false;
	bool ff_active = false, has_last_status = false;
	int recover_cooldown = 0, in0_warn_cd = 0, in1_warn_cd = 0, fan_alarm_warn_cd = 0;
	int subhealth_dump_cd = 0;
	int sh_cooldown = (cfg->subhealth_cooldown_samples > 0) ?
		cfg->subhealth_cooldown_samples : SUBHEALTH_DUMP_COOLDOWN_SAMPLES;
	unsigned int last_dumped_reason = 0;
	bool subhealth_retry_backoff = false;
	unsigned long subhealth_dumps = 0;
	bool reported_missing = false, late_bind_applied = false, tach_missing = false;
	bool fan1_min_applied = false, uci_reload_pending_apply = false;
	bool has_applied_curve = false, applied_has_curve = false, applied_has_ambient = false;
	enum fan_profile applied_profile = PROFILE_BALANCED;
	int applied_shift_mc = 0, applied_ambient_mc = AMBIENT_REF_MC;
	int applied_point_temp_mc[STOCK_POINT_COUNT];
	int applied_point_pwm[STOCK_POINT_COUNT - 1];
	struct status_snapshot last_status;

	memset(&last_status, 0, sizeof(last_status));
	memset(&uci_cfg, 0, sizeof(uci_cfg));
	memset(&uci_watch, 0, sizeof(uci_watch));
	memset(applied_point_temp_mc, 0, sizeof(applied_point_temp_mc));
	memset(applied_point_pwm, 0, sizeof(applied_point_pwm));
	subhealth_ring_init(&sh_ring);
	uci_cfg.profile = PROFILE_BALANCED;
	uci_cfg.seasonal_adapt = true;
	last_curve_apply_sample = -cfg->seasonal_cooldown_samples;

	if (cfg->monitor_max_samples == 0)
		return 0;

	nct_fds_init(&nct);
	init_sensor_slots(slots);

	while (!g_stop_requested) {
		bool healed = false, sample_valid = false;
		bool sighup_reloaded = false;
		int temp_mc = 0, enable = 0, pwm = 0, eff_temp_mc = 0;
		int max_zone_idx = SENS_NCT_EXT;
		int rpm = 0, auto_thr = 0, ff_pwm = 0;
		int in0_mv = -1, in1_mv = -1, ambient_mc = -1, target_shift_mc = 0;
		int fan1_alarm = -1;
		bool has_rpm = false, skip_zero_confirm = false;
		bool has_in0 = false, has_in1 = false, has_ambient = false;
		bool volt_ok = true;

		samples++;
		if (recover_cooldown > 0)
			recover_cooldown--;
		if (in0_warn_cd > 0)
			in0_warn_cd--;
		if (in1_warn_cd > 0)
			in1_warn_cd--;
		if (fan_alarm_warn_cd > 0)
			fan_alarm_warn_cd--;
		if (subhealth_dump_cd > 0) {
			subhealth_dump_cd--;
			if (subhealth_dump_cd == 0) {
				last_dumped_reason = 0;
				subhealth_retry_backoff = false;
			}
		}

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

		if (!fan1_min_applied) {
			apply_fan1_min(&nct, cfg->fan1_min_rpm);
			fan1_min_applied = true;
		}

		if (reported_missing) {
			reported_missing = false;
			if (!late_bind_applied) {
				int lb_shift = 0;
				int lb_amb = -1;
				bool lb_has_amb = (slots[SENS_NCT_INT].fd >= 0) &&
					pread_int(slots[SENS_NCT_INT].fd, &lb_amb);
				bool lb_sighup = false;

				late_bind_applied = true;
				healed = true;
				(void)maybe_reload_fan_uci(cfg, &uci_watch, &uci_cfg, true, &lb_sighup);
				if (lb_sighup)
					sighup_reloaded = true;
				lb_shift = uci_cfg.has_curve ? 0 :
					compute_seasonal_shift_mc(uci_cfg.seasonal_adapt, lb_has_amb, lb_amb);
				if (restore_fan_control(&nct, cfg, &uci_cfg, "late bind", 0, true,
							lb_shift, &applied_shift_mc)) {
					has_applied_curve = true;
					applied_profile = uci_cfg.profile;
					applied_has_curve = uci_cfg.has_curve;
					sync_applied_curve_points(&uci_cfg, applied_point_temp_mc,
								  applied_point_pwm);
					applied_has_ambient = lb_has_amb;
					applied_ambient_mc = lb_has_amb ? lb_amb : AMBIENT_REF_MC;
					last_curve_apply_sample = samples;
					uci_reload_pending_apply = false;
				}
			}
		}

		if (!read_sample(&nct, &temp_mc, &enable, &pwm))
			goto next_sample;
		sample_valid = true;
		eff_temp_mc = temp_mc;

		read_voltage_rail_mv(nct.in0_fd, &has_in0, &in0_mv);
		read_voltage_rail_mv(nct.in1_fd, &has_in1, &in1_mv);
		if (has_in0 && (in0_mv < IN0_MIN_MV || in0_mv > IN0_MAX_MV)) {
			volt_ok = false;
			if (in0_warn_cd == 0) {
				syslog(LOG_WARNING, "nct7802 in0 (VCC 3.3V) out of range: %d mV [%d, %d]",
				       in0_mv, IN0_MIN_MV, IN0_MAX_MV);
				in0_warn_cd = VOLT_WARN_COOLDOWN_SAMPLES;
			}
		}
		if (has_in1 && (in1_mv < IN1_MIN_MV || in1_mv > IN1_MAX_MV)) {
			volt_ok = false;
			if (in1_warn_cd == 0) {
				syslog(LOG_WARNING,
				       "nct7802 in1 (static divider rail, not dynamic power) out of range: %d mV [%d, %d]",
				       in1_mv, IN1_MIN_MV, IN1_MAX_MV);
				in1_warn_cd = VOLT_WARN_COOLDOWN_SAMPLES;
			}
		}

		fan1_alarm = read_fan1_alarm(nct.fan1_alarm_fd);
		if (slots[SENS_NCT_INT].fd >= 0 && pread_int(slots[SENS_NCT_INT].fd, &ambient_mc))
			has_ambient = true;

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
					if (!read_sample(&nct, &temp_mc, &enable, &pwm)) {
						sample_valid = false;
						goto next_sample;
					}
				}
			}
		}

		if (fan1_alarm == 1 && has_rpm && rpm > 0 && fan_alarm_warn_cd == 0) {
			syslog(LOG_WARNING,
			       "nct7802 fan1_alarm asserted while spinning (fan1_input=%d rpm, fan1_min=%d)",
			       rpm, cfg->fan1_min_rpm);
			fan_alarm_warn_cd = FAN_ALARM_WARN_COOLDOWN_SAMPLES;
		}

		if (g_stop_requested)
			break;

		{
			bool s_tmp = false;

			(void)maybe_reload_fan_uci(cfg, &uci_watch, &uci_cfg, false, &s_tmp);
			if (s_tmp || uci_reload_pending_apply)
				sighup_reloaded = true;
		}
		target_shift_mc = uci_cfg.has_curve ? 0 :
			compute_seasonal_shift_mc(uci_cfg.seasonal_adapt, has_ambient, ambient_mc);
		eff_temp_mc = compute_feedforward_temp_zone(slots, temp_mc, &max_zone_idx);
		auto_thr = get_auto_threshold(&nct, cfg, uci_cfg.manual_mode, temp_mc);
		if (!(uci_cfg.manual_mode && enable == 1 && pwm == 255)) {
			manual_forced = false;
			manual_overtemp_forced = false;
		}
		if (ff_active && (uci_cfg.manual_mode || enable != 1 || pwm == 0)) {
			syslog(LOG_INFO,
			       "exiting feedforward state (manual=%d pwm1_enable=%d pwm1=%d)",
			       uci_cfg.manual_mode ? 1 : 0, enable, pwm);
			ff_active = false;
		}

		/* Tier-3 overtemp safety floor for manual_mode (even when pwm > 0). */
		if (uci_cfg.manual_mode) {
			uci_reload_pending_apply = false;
			if (manual_overtemp_forced &&
			    eff_temp_mc < (MANUAL_OVERTEMP_FORCE_MC - MANUAL_OVERTEMP_HYST_MC)) {
				if (restore_fan_control(&nct, cfg, &uci_cfg,
							"manual overtemp cooldown",
							temp_mc, true, target_shift_mc,
							&applied_shift_mc)) {
					manual_forced = false;
					manual_overtemp_forced = false;
					read_pwm_state(&nct, &enable, &pwm);
				}
			} else if (!manual_overtemp_forced &&
				   eff_temp_mc >= MANUAL_OVERTEMP_FORCE_MC &&
				   !(enable == 1 && pwm == 255)) {
				if (force_full_pwm(&nct, "manual overtemp",
						   eff_temp_mc, rpm, has_rpm, enable, pwm)) {
					syslog(LOG_CRIT,
					       "manual overtemp failsafe engaged: eff_temp=%d mC nct_temp=%d mC prev_pwm=%d",
					       eff_temp_mc, temp_mc, pwm);
					manual_forced = true;
					manual_overtemp_forced = true;
					healed = true;
					zero = 0;
					unstall = 0;
					enable = 1;
					pwm = 255;
				}
			}
		}

		if (!forced && !manual_forced && !ff_active && !healed && recover_cooldown == 0 &&
		    samples >= cfg->supervise_after && temp_mc > auto_thr &&
		    !uci_cfg.manual_mode && (enable != 2 || pwm == 0)) {
			healed = true;
			recover_cooldown = cfg->recover_cooldown;
			syslog(LOG_WARNING,
			       "curve not in effect (pwm1_enable=%d pwm1=%d temp1_input=%d), recovering",
			       enable, pwm, temp_mc);
			if (restore_fan_control(&nct, cfg, &uci_cfg, "curve recovery",
						temp_mc, false, target_shift_mc,
						&applied_shift_mc)) {
				has_applied_curve = true;
				applied_profile = uci_cfg.profile;
				applied_has_curve = uci_cfg.has_curve;
				sync_applied_curve_points(&uci_cfg, applied_point_temp_mc,
							  applied_point_pwm);
				applied_has_ambient = has_ambient;
				applied_ambient_mc = has_ambient ? ambient_mc : AMBIENT_REF_MC;
				last_curve_apply_sample = samples;
				uci_reload_pending_apply = false;
			}
			read_pwm_state(&nct, &enable, &pwm);
		}

		if (enable == 1 && pwm == 0 && !ff_active && !healed) {
			if (uci_cfg.manual_mode) {
				if (eff_temp_mc >= MANUAL_ZERO_TEMP_MC &&
				    force_full_pwm(&nct, "manual zero overtemp", eff_temp_mc, rpm, has_rpm, enable, pwm)) {
					manual_forced = true;
					manual_overtemp_forced = false;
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
				manual_overtemp_forced = false;
				healed = true;
				zero = 0;
				unstall = 0;
				enable = 1;
				pwm = 255;
			}
		}

		if (!forced && !manual_forced && !uci_cfg.manual_mode && !healed) {
			const struct fan_profile_spec *spec = &FAN_PROFILES[uci_cfg.profile];

			ff_pwm = feedforward_pwm_for_profile(uci_cfg.profile, eff_temp_mc);
			if (ff_pwm > 0 && (ff_active || ff_pwm > pwm)) {
				if (write_fd_int(nct.pwm1_en_fd, 1) &&
				    write_fd_int(nct.pwm1_fd, ff_pwm)) {
					if (!ff_active)
						syslog(LOG_INFO,
						       "feedforward active (profile=%s eff_temp=%d mC, nct_temp=%d mC, pwm=%d)",
						       spec->name, eff_temp_mc, temp_mc, ff_pwm);
					ff_active = true;
					enable = 1;
					pwm = ff_pwm;
				}
			} else if (ff_active && eff_temp_mc <= (spec->ff_low_mc - FF_HYST_MC)) {
				if (restore_fan_control(&nct, cfg, &uci_cfg, "feedforward cooldown",
							temp_mc, false, target_shift_mc,
							&applied_shift_mc)) {
					ff_active = false;
					has_applied_curve = true;
					applied_profile = uci_cfg.profile;
					applied_has_curve = uci_cfg.has_curve;
					sync_applied_curve_points(&uci_cfg, applied_point_temp_mc,
								  applied_point_pwm);
					applied_has_ambient = has_ambient;
					applied_ambient_mc = has_ambient ? ambient_mc : AMBIENT_REF_MC;
					last_curve_apply_sample = samples;
					uci_reload_pending_apply = false;
					read_pwm_state(&nct, &enable, &pwm);
				}
			}
		}

		/* CANON-111 + CANON-106: profile switching, SIGHUP immediate apply, & seasonal adaptation. */
		if (!forced && !manual_forced && !ff_active && !healed &&
		    !uci_cfg.manual_mode && enable == 2) {
			bool profile_changed = !has_applied_curve ||
				uci_cfg.profile != applied_profile ||
				uci_cfg.has_curve != applied_has_curve;
			bool custom_curve_changed = uci_cfg.has_curve && applied_has_curve &&
				(memcmp(uci_cfg.point_temp_mc, applied_point_temp_mc,
					sizeof(applied_point_temp_mc)) != 0 ||
				 memcmp(uci_cfg.point_pwm, applied_point_pwm,
					sizeof(applied_point_pwm)) != 0);
			bool need_apply = false;

			if (profile_changed || custom_curve_changed) {
				if (!has_applied_curve && !uci_cfg.has_curve &&
				    uci_cfg.profile == PROFILE_BALANCED && target_shift_mc == 0) {
					apply_acoustic_ramp(&nct, uci_cfg.profile);
					has_applied_curve = true;
					applied_profile = uci_cfg.profile;
					applied_has_curve = false;
					applied_shift_mc = 0;
					applied_has_ambient = has_ambient;
					applied_ambient_mc = has_ambient ? ambient_mc : AMBIENT_REF_MC;
					last_curve_apply_sample = samples;
				} else {
					need_apply = true;
				}
			} else if (!uci_cfg.has_curve && target_shift_mc != applied_shift_mc) {
				if (!uci_cfg.seasonal_adapt || sighup_reloaded) {
					/* Immediate apply on seasonal_adapt=0 rollback or SIGHUP reload. */
					need_apply = true;
				} else {
					int amb_delta = (has_ambient && applied_has_ambient) ?
						(ambient_mc >= applied_ambient_mc ?
						 (ambient_mc - applied_ambient_mc) :
						 (applied_ambient_mc - ambient_mc)) :
						SEASONAL_REAPPLY_HYST_MC;
					bool hyst_ok = (!has_ambient || !applied_has_ambient ||
							amb_delta >= SEASONAL_REAPPLY_HYST_MC);
					bool cooldown_ok = (samples - last_curve_apply_sample) >=
						cfg->seasonal_cooldown_samples;

					if (hyst_ok && cooldown_ok)
						need_apply = true;
				}
			}

			if (need_apply) {
				bool ok;

				if (uci_cfg.has_curve)
					ok = apply_curve_profile_fds(&nct, uci_cfg.point_temp_mc,
								     uci_cfg.point_pwm,
								     uci_cfg.profile);
				else
					ok = apply_profile_curve(&nct, uci_cfg.profile,
								 target_shift_mc);
				if (ok) {
					has_applied_curve = true;
					applied_profile = uci_cfg.profile;
					applied_has_curve = uci_cfg.has_curve;
					sync_applied_curve_points(&uci_cfg, applied_point_temp_mc,
								  applied_point_pwm);
					applied_shift_mc = target_shift_mc;
					applied_has_ambient = has_ambient;
					applied_ambient_mc = has_ambient ? ambient_mc : AMBIENT_REF_MC;
					last_curve_apply_sample = samples;
					uci_reload_pending_apply = false;
					read_pwm_state(&nct, &enable, &pwm);
					syslog(LOG_INFO,
					       "adaptive curve applied: profile=%s shift_mc=%d ambient_temp4_mc=%d",
					       fan_profile_name(uci_cfg.profile),
					       applied_shift_mc,
					       has_ambient ? ambient_mc : -1);
				}
			} else {
				uci_reload_pending_apply = false;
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
			    (pwm > 0 || temp_mc > auto_thr)) {
				int step = (fan1_alarm == 1) ? 2 : 1;

				if (zero <= INT_MAX - step)
					zero += step;
			} else {
				zero = 0;
			}

			if (zero >= cfg->failsafe_samples &&
			    (!forced || enable != 1 || pwm != 255) &&
			    force_full_pwm(&nct, fan1_alarm == 1 ? "tach zero+alarm" : "tach zero",
					   temp_mc, 0, true, enable, pwm)) {
				zero = 0;
				unstall = 0;
				forced = true;
				ff_active = false;
				enable = 1;
				pwm = 255;
			}
			goto next_sample;
		}

		zero = 0;
		if (forced) {
			unstall++;
			if (unstall >= cfg->unstall_samples) {
				syslog(LOG_INFO, "fan unstalled (fan1_input=%d temp1_input=%d), restoring fan control",
				       rpm, temp_mc);
				if (restore_fan_control(&nct, cfg, &uci_cfg, "unstall", temp_mc,
							true, target_shift_mc,
							&applied_shift_mc)) {
					forced = false;
					ff_active = false;
					unstall = 0;
					zero = 0;
					has_applied_curve = true;
					applied_profile = uci_cfg.profile;
					applied_has_curve = uci_cfg.has_curve;
					sync_applied_curve_points(&uci_cfg, applied_point_temp_mc,
								  applied_point_pwm);
					applied_has_ambient = has_ambient;
					applied_ambient_mc = has_ambient ? ambient_mc : AMBIENT_REF_MC;
					last_curve_apply_sample = samples;
					uci_reload_pending_apply = false;
					read_pwm_state(&nct, &enable, &pwm);
				} else {
					unstall = cfg->unstall_samples - 1;
				}
			}
		}

next_sample:
		/*
		 * W3-M13: unconditionally consume pending SIGHUP before sleeping even
		 * on !nct.valid or read_sample() early-exit paths so sleep_interruptible()
		 * never spins at 100% CPU. Retain uci_reload_pending_apply until applied.
		 */
		if (g_reload_requested) {
			bool s_tmp = false;

			(void)maybe_reload_fan_uci(cfg, &uci_watch, &uci_cfg, false, &s_tmp);
			if (s_tmp)
				uci_reload_pending_apply = true;
		}
		if (sample_valid) {
			struct timespec sh_ts;
			struct subhealth_sample sh;
			unsigned int reason_mask = 0;

			if (clock_gettime(CLOCK_MONOTONIC, &sh_ts) != 0) {
				sh_ts.tv_sec = 0;
				sh_ts.tv_nsec = 0;
			}
			sh.sample_seq = (unsigned long)samples;
			sh.mono_sec = (long)sh_ts.tv_sec;
			sh.temp1_mc = temp_mc;
			sh.eff_temp_mc = eff_temp_mc;
			sh.max_zone_idx = max_zone_idx;
			sh.ambient_mc = has_ambient ? ambient_mc : -1;
			sh.in0_mv = has_in0 ? in0_mv : -1;
			sh.in1_mv = has_in1 ? in1_mv : -1;
			sh.rpm = has_rpm ? rpm : -1;
			sh.pwm1 = pwm;
			sh.pwm1_enable = enable;
			sh.fan1_alarm = fan1_alarm;
			sh.volt_ok = volt_ok ? 1U : 0U;
			sh.flags = (unsigned char)((ff_active ? SUBHEALTH_FLAG_FF_ACTIVE : 0U) |
						   (forced ? SUBHEALTH_FLAG_FORCED : 0U) |
						   (manual_overtemp_forced ? SUBHEALTH_FLAG_MANUAL_OVERTEMP : 0U));
			subhealth_ring_push(&sh_ring, &sh);

			if (!volt_ok)
				reason_mask |= SUBHEALTH_VOLT_RAIL;
			if (eff_temp_mc >= MANUAL_OVERTEMP_FORCE_MC)
				reason_mask |= SUBHEALTH_OVERTEMP;
			if (forced || fan1_alarm == 1)
				reason_mask |= SUBHEALTH_FAN_STALL;

			if (reason_mask != 0 &&
			    (subhealth_dump_cd == 0 ||
			     (!subhealth_retry_backoff && (reason_mask & ~last_dumped_reason) != 0))) {
				if (write_subhealth_blackbox(cfg, &sh_ring, slots, reason_mask)) {
					subhealth_dumps++;
					subhealth_dump_cd = sh_cooldown;
					last_dumped_reason |= reason_mask;
					subhealth_retry_backoff = false;
				} else {
					subhealth_dump_cd = (sh_cooldown < SUBHEALTH_RETRY_BACKOFF_SAMPLES) ?
						sh_cooldown : SUBHEALTH_RETRY_BACKOFF_SAMPLES;
					subhealth_retry_backoff = true;
				}
			}
		}
		if (sample_valid && cfg->status_path && *cfg->status_path) {
			struct status_snapshot cur;

			cur.pwm1_enable = enable;
			cur.pwm1 = pwm;
			cur.rpm = has_rpm ? rpm : -1;
			cur.temp1_mc = temp_mc;
			cur.eff_temp_mc = eff_temp_mc;
			cur.ff_active = ff_active;
			cur.forced = forced;
			cur.manual_forced = manual_forced;
			cur.in0_mv = has_in0 ? in0_mv : -1;
			cur.in1_mv = has_in1 ? in1_mv : -1;
			cur.profile = uci_cfg.profile;
			cur.ambient_temp4_mc = has_ambient ? ambient_mc : -1;
			cur.seasonal_shift_mc = applied_shift_mc;
			cur.fan1_alarm = fan1_alarm;
			cur.volt_ok = volt_ok;
			cur.uci_reloads = uci_watch.uci_reload_count;
			cur.subhealth_dumps = subhealth_dumps;

			if (!has_last_status ||
			    !status_snapshot_equal(&cur, &last_status) ||
			    (samples - status_last_written_sample) >= STATUS_HEARTBEAT_SAMPLES) {
				if (write_status_snapshot(cfg->status_path, &cur) == 0) {
					last_status = cur;
					has_last_status = true;
					status_last_written_sample = samples;
				}
			}
		}
#ifdef AIROHA_FAN_MONITOR_UNDER_TEST
		if (g_test_after_sample_cb)
			g_test_after_sample_cb(samples, g_test_after_sample_ctx);
#endif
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
