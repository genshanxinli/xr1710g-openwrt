# SPDX-License-Identifier: GPL-2.0-or-later
#
# Shared POSIX shell helpers for the npu-moonshot OpenWrt package.
# This file is sourced by the /usr/share/npu-moonshot/legacy helpers; it performs no I/O on its own.
# shellcheck shell=sh
# shellcheck disable=SC2034

NPU_MOONSHOT_LIB_VERSION="0.1.0"

# AN7581 NPU MIB word addresses (NPU_MIB(n) = 0x1EC0C140 + 4*n).
NPU_MIB_BASE="0x1EC0C140"
NPU_MIB_AQM_ADDR="0x1EC0C174"   # MIB13: AQM/L4S runtime switch
NPU_MIB_FAULT_ADDR="0x1EC0C178" # MIB14: B6 fault injection

# Airoha EN7581 SOE register block (ARM-side; not owned by NPU firmware).
NPU_SOE_BASE="0x1fbfa000"
NPU_SOE_SIZE="0x268"

NPU_SYSROOT="${NPU_SYSROOT:-}"
case "$NPU_SYSROOT" in
"/")
	NPU_SYSROOT=""
	;;
*)
	while [ "${NPU_SYSROOT%/}" != "$NPU_SYSROOT" ]; do
		NPU_SYSROOT="${NPU_SYSROOT%/}"
	done
	;;
esac
case "$NPU_SYSROOT" in
"" | /*) ;;
*)
	NPU_SYSROOT=""
	;;
esac

npu_prog() {
	printf '%s\n' "${0##*/}"
}

npu_info() {
	printf '%s: %s\n' "$(npu_prog)" "$*"
}

npu_warn() {
	printf '%s: warning: %s\n' "$(npu_prog)" "$*" >&2
}

npu_err() {
	printf '%s: error: %s\n' "$(npu_prog)" "$*" >&2
}

npu_die() {
	npu_err "$*"
	exit 1
}

npu_usage_error() {
	npu_err "$*"
	exit 2
}

# Prefix an absolute target path with NPU_SYSROOT (for offline fixtures/tests).
npu_path() {
	printf '%s%s\n' "$NPU_SYSROOT" "$1"
}

npu_have() {
	command -v "$1" >/dev/null 2>&1
}

npu_require_root() {
	if [ "$(id -u 2>/dev/null || printf '1')" -ne 0 ]; then
		npu_die "root privileges are required for this operation"
	fi
}

npu_require_cmd() {
	if ! npu_have "$1"; then
		npu_die "required command not found: $1"
	fi
}

npu_trim() {
	printf '%s\n' "$1" | sed 's/^[[:space:]]*//; s/[[:space:]]*$//'
}

npu_is_uint() {
	case "${1:-}" in
	0 | [1-9] | [1-9][0-9]*) ;;
	*) return 1 ;;
	esac
	case "$1" in
	*[!0-9]*) return 1 ;;
	esac
	return 0
}

# Validate an unsigned 32-bit value (decimal or 0x hex) and print its decimal value.
npu_u32_value() {
	case "${1:-}" in
	0[xX]*)
		npu_hex_in=${1#0[xX]}
		case "$npu_hex_in" in
		"" | *[!0-9a-fA-F]*) return 1 ;;
		esac
		while [ "${npu_hex_in#0}" != "$npu_hex_in" ]; do
			npu_hex_in="${npu_hex_in#0}"
		done
		[ -n "$npu_hex_in" ] || npu_hex_in="0"
		[ "${#npu_hex_in}" -le 8 ] || return 1
		printf '%s\n' "$((0x$npu_hex_in))"
		;;
	*)
		case "${1:-}" in
		0 | [1-9] | [1-9][0-9]*) ;;
		*) return 1 ;;
		esac
		case "$1" in
		*[!0-9]*) return 1 ;;
		esac
		[ "${#1}" -le 10 ] || return 1
		if [ "${#1}" -eq 10 ] && [ "$1" -gt 4294967295 ] 2>/dev/null; then
			return 1
		fi
		printf '%s\n' "$1"
		;;
	esac
}

npu_hex32() {
	printf '0x%08X\n' "$1"
}

npu_valid_ifname() {
	case "${1:-}" in
	"" | . | .. | -* | *[!A-Za-z0-9_.:-]*) return 1 ;;
	esac
	[ "${#1}" -le 15 ]
}

npu_ipv4_to_int() {
	case "${1:-}" in
	"" | *[!0-9.]* | .* | *. | *..*) return 1 ;;
	esac
	IFS=. read -r npu_oct_a npu_oct_b npu_oct_c npu_oct_d <<EOF
$1
EOF
	for npu_oct in "$npu_oct_a" "$npu_oct_b" "$npu_oct_c" "$npu_oct_d"; do
		case "$npu_oct" in
		"" | *[!0-9]*) return 1 ;;
		esac
		case "$npu_oct" in
		0 | [1-9] | [1-9][0-9] | [1-9][0-9][0-9]) ;;
		*) return 1 ;;
		esac
		[ "$npu_oct" -le 255 ] || return 1
	done
	printf '%s\n' "$(((npu_oct_a << 24) | (npu_oct_b << 16) | (npu_oct_c << 8) | npu_oct_d))"
}

npu_int_to_ipv4() {
	npu_is_uint "$1" || return 1
	[ "$1" -le 4294967295 ] 2>/dev/null || return 1
	printf '%d.%d.%d.%d\n' "$((($1 >> 24) & 255))" "$((($1 >> 16) & 255))" \
		"$((($1 >> 8) & 255))" "$((($1) & 255))"
}

# Normalize an IPv4 address or CIDR to "network/prefix" (host bits masked off).
npu_normalize_cidr() {
	case "${1:-}" in
	*/*)
		npu_cidr_addr="${1%%/*}"
		npu_cidr_plen="${1#*/}"
		;;
	*)
		npu_cidr_addr="$1"
		npu_cidr_plen=32
		;;
	esac
	case "$npu_cidr_plen" in
	0 | [1-9] | [1-9][0-9]) ;;
	*) return 1 ;;
	esac
	npu_cidr_plen=$((npu_cidr_plen))
	[ "$npu_cidr_plen" -le 32 ] || return 1
	npu_cidr_addr_int=$(npu_ipv4_to_int "$npu_cidr_addr") || return 1
	if [ "$npu_cidr_plen" -eq 0 ]; then
		npu_cidr_mask=0
	else
		npu_cidr_mask=$(((4294967295 << (32 - npu_cidr_plen)) & 4294967295))
	fi
	npu_cidr_net=$((npu_cidr_addr_int & npu_cidr_mask))
	printf '%s/%s\n' "$(npu_int_to_ipv4 "$npu_cidr_net")" "$npu_cidr_plen"
}

# Read a hex key text file (optional 0x prefix, whitespace ignored) and print 0x<hex>.
npu_read_hex_key() {
	if [ ! -f "$1" ] || [ ! -r "$1" ]; then
		return 1
	fi
	npu_key_raw=$(tr -d '[:space:]' <"$1" || true)
	case "$npu_key_raw" in
	0[xX]*) npu_key_raw="${npu_key_raw#0[xX]}" ;;
	esac
	case "$npu_key_raw" in
	"" | *[!0-9a-fA-F]*) return 1 ;;
	esac
	[ $(( ${#npu_key_raw} % 2 )) -eq 0 ] || return 1
	printf '0x%s\n' "$npu_key_raw"
}

npu_warn_if_key_readable() {
	if ! npu_have stat; then
		return 0
	fi
	npu_key_mode=$(stat -c '%a' "$1" 2>/dev/null || true)
	case "$npu_key_mode" in
	"" | *[!0-9]*) return 0 ;;
	esac
	if awk -v mode="$npu_key_mode" 'BEGIN { m = mode + 0; exit !(m % 10 == 0 && int(m / 10) % 10 == 0) }'; then
		return 0
	fi
	npu_warn "key file $1 is accessible by group/other; use chmod 600"
}

npu_debugfs_node() {
	printf '%s/airoha_npu/%s\n' "${1%/}" "$2"
}

# Return the names of all devices listed in an nft flowtable stanza.
npu_flowtable_devices() {
	printf '%s\n' "$1" | awk '
		/devices[ \t]*=[ \t]*\{/ {
			in_devs = 1
			line = $0
			sub(/.*devices[ \t]*=[ \t]*\{/, "", line)
			if (index(line, "}")) {
				sub(/\}.*/, "", line)
				in_devs = 0
			}
			n = split(line, parts, /[ ,\t]+/)
			for (i = 1; i <= n; i++) {
				t = parts[i]
				gsub(/^"|"$/, "", t)
				if (t != "")
					print t
			}
			next
		}
		in_devs {
			line = $0
			if (index(line, "}")) {
				sub(/\}.*/, "", line)
				in_devs = 0
			}
			n = split(line, parts, /[ ,\t]+/)
			for (i = 1; i <= n; i++) {
				t = parts[i]
				gsub(/^"|"$/, "", t)
				if (t != "")
					print t
			}
		}
	'
}
