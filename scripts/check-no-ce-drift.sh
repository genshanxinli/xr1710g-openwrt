#!/bin/sh
# check-no-ce-drift.sh - Offline fail-closed CI gate (HL-01: no ARM64 CE / +crypto)
# Usage: check-no-ce-drift.sh [--root <dir>] [--] [kernel_config_path]
# Exit codes: 0 = clean, 1 = violation detected, 2 = missing/unreadable/error
set -eu

root="."
kcfg=""
while [ "$#" -gt 0 ]; do
	case "$1" in
	--root)
		[ "$#" -ge 2 ] || { echo "ERROR: --root requires a directory argument" >&2; exit 2; }
		root="$2"
		shift 2
		;;
	-h|--help)
		echo "Usage: $0 [--root <dir>] [--] [kernel_config_path]"
		exit 0
		;;
	--)
		shift
		break
		;;
	-*)
		echo "ERROR: unknown option: $1" >&2
		exit 2
		;;
	*)
		[ -z "$kcfg" ] || { echo "ERROR: unexpected extra argument: $1" >&2; exit 2; }
		kcfg="$1"
		shift
		;;
	esac
done

while [ "$#" -gt 0 ]; do
	[ -z "$kcfg" ] || { echo "ERROR: unexpected extra argument: $1" >&2; exit 2; }
	kcfg="$1"
	shift
done

[ -n "$root" ] || { echo "ERROR: root directory must not be empty" >&2; exit 2; }
case "$root" in
/) ;;
*/)
	while [ "$root" != "/" ] && [ "${root%/}" != "$root" ]; do
		root="${root%/}"
	done
	[ -n "$root" ] || root="/"
	;;
esac

[ -d "$root" ] || { echo "ERROR: root directory not found: $root" >&2; exit 2; }

target_dir="$root/target/linux/airoha"
cfg_frag="$root/target/linux/airoha/an7581/config-7.4"
top_cfg="$root/.config"
fail=0

[ -d "$target_dir" ] || { echo "ERROR: missing target dir: $target_dir" >&2; exit 2; }
[ -f "$cfg_frag" ] && [ -r "$cfg_frag" ] || { echo "ERROR: missing or unreadable config fragment: $cfg_frag" >&2; exit 2; }

ce_re='^[[:space:]]*CONFIG_CRYPTO_[A-Z0-9_]*ARM64_CE[A-Z0-9_]*[[:space:]]*=[[:space:]]*[yYmM]([[:space:]]|#|$)'
wolf_re='^[[:space:]]*CONFIG_PACKAGE_libwolfsslcpu-crypto[[:space:]]*=[[:space:]]*[yYmM]([[:space:]]|#|$)'

scan_ce_file() {
	scf_path="$1"
	scf_rc=0
	grep -nE "$ce_re" -- "$scf_path" >&2 || scf_rc=$?
	if [ "$scf_rc" -eq 0 ]; then
		echo "ERROR: ARM64 CE enabled in $scf_path (HL-01)" >&2
		fail=1
	elif [ "$scf_rc" -ne 1 ]; then
		echo "ERROR: grep failed (rc=$scf_rc) on $scf_path" >&2
		exit 2
	fi
}

scan_ce_file "$cfg_frag"

if [ -f "$top_cfg" ]; then
	[ -r "$top_cfg" ] || { echo "ERROR: unreadable top-level .config: $top_cfg" >&2; exit 2; }
	tc_rc=0
	grep -nE "$wolf_re" -- "$top_cfg" >&2 || tc_rc=$?
	if [ "$tc_rc" -eq 0 ]; then
		echo "ERROR: active libwolfsslcpu-crypto in $top_cfg (HL-01)" >&2
		fail=1
	elif [ "$tc_rc" -ne 1 ]; then
		echo "ERROR: grep failed (rc=$tc_rc) on $top_cfg" >&2
		exit 2
	fi
	pc_rc=0
	grep -nE '^[[:space:]]*[^#[:space:]].*\+crypto([^A-Za-z0-9_-]|$)' -- "$top_cfg" >&2 || pc_rc=$?
	if [ "$pc_rc" -eq 0 ]; then
		echo "ERROR: forbidden +crypto in $top_cfg (HL-01)" >&2
		fail=1
	elif [ "$pc_rc" -ne 1 ]; then
		echo "ERROR: grep failed (rc=$pc_rc) on $top_cfg" >&2
		exit 2
	fi
fi

# Scan target/linux/airoha, config, include, package (excluding patches/diffs/md/binaries
# and the conditional opt-in wolfssl package definition files).
scan_tree_file() {
	stf="$1"
	if [ "$root" = "/" ]; then
		stf_rel="${stf#/}"
	else
		stf_rel="${stf#"$root"/}"
	fi
	case "$stf_rel" in
	package/libs/wolfssl/Makefile|package/libs/wolfssl/Config.in) return 0 ;;
	esac
	[ -r "$stf" ] || { echo "ERROR: unreadable file: $stf" >&2; exit 2; }
	STF_REL="$stf_rel" awk '
		BEGIN { path = ENVIRON["STF_REL"] }
		/^[[:space:]]*#/ { next }
		{
			if ($0 ~ /\+crypto([^A-Za-z0-9_-]|$)/) {
				printf "ERROR: %s:%d: forbidden +crypto (HL-01): %s\n", path, NR, $0 > "/dev/stderr"
				bad = 1
			}
			if ($0 ~ /^[[:space:]]*(DEFAULT_PACKAGES|DEVICE_PACKAGES)([[:space:]:+?]|=)/) {
				in_pkg = 1
			}
			if (in_pkg && $0 ~ /(^|[^A-Za-z0-9_-])libwolfsslcpu-crypto([^A-Za-z0-9_-]|$)/) {
				printf "ERROR: %s:%d: forbidden libwolfsslcpu-crypto in package list (HL-01): %s\n", path, NR, $0 > "/dev/stderr"
				bad = 1
			}
			if (in_pkg && $0 !~ /\\[[:space:]]*$/) {
				in_pkg = 0
			}
		}
		END { exit bad ? 1 : 0 }
	' "$stf" || {
		awk_rc=$?
		if [ "$awk_rc" -eq 1 ]; then
			fail=1
		else
			echo "ERROR: awk failed (rc=$awk_rc) on $stf" >&2
			exit 2
		fi
	}
}

tmp_list=$(mktemp) || { echo "ERROR: mktemp failed" >&2; exit 2; }
trap 'rm -f "$tmp_list"' EXIT

for d in "$root/target/linux/airoha" "$root/config" "$root/include" "$root/package"; do
	[ -d "$d" ] || continue
	find "$d" \( -name '.git' -o -name 'feeds' -o -name 'patches' -o -name 'patches-*' \) -prune -o \
		-type f \( -name 'Makefile' -o -name 'Config.in' -o -name '*.mk' -o -name '*.config' -o -name 'config-*' -o -name 'Config-*' \) \
		! -name '*.patch' ! -name '*.diff' ! -name '*.md' -print > "$tmp_list" || {
		echo "ERROR: find failed on $d" >&2
		exit 2
	}
	while IFS= read -r f; do
		[ -n "$f" ] || continue
		scan_tree_file "$f"
	done < "$tmp_list"
done

if [ -n "$kcfg" ]; then
	[ -f "$kcfg" ] && [ -r "$kcfg" ] || { echo "ERROR: missing or unreadable kernel .config: $kcfg" >&2; exit 2; }
	scan_ce_file "$kcfg"
else
	for cand in "$root"/build_dir/target-aarch64_*/linux-airoha_an7581/linux-*/.config; do
		if [ -f "$cand" ]; then
			[ -r "$cand" ] || { echo "ERROR: unreadable kernel .config: $cand" >&2; exit 2; }
			scan_ce_file "$cand"
		fi
	done
fi

exit "$fail"
