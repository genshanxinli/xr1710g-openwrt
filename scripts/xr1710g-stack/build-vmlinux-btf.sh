#!/bin/sh
# Generate a detached raw BTF blob from the compiled XR1710G Linux 7.4-rc4 vmlinux ELF.
# Avoids enabling CONFIG_DEBUG_INFO_BTF=y in-kernel so IMAGE_SIZE stays well under 32612k.
#
# Usage (on build host after kernel compile):
#   sh scripts/xr1710g-stack/build-vmlinux-btf.sh [path/to/vmlinux] [output_dir]
#
# Then copy the generated vmlinux-<kver> to the router:
#   scp <output_dir>/vmlinux-<kver> root@192.168.111.1:/usr/lib/debug/boot/
#   ssh root@192.168.111.1 'ln -sf vmlinux-<kver> /usr/lib/debug/boot/vmlinux'

set -eu

VMLINUX="${1:-}"
OUTDIR="${2:-bin/targets/airoha/an7581/btf}"

if [ -z "$VMLINUX" ]; then
	VMLINUX="$(find build_dir/target-aarch64* -maxdepth 4 -name vmlinux -type f 2>/dev/null | head -n 1 || true)"
fi

if [ -z "$VMLINUX" ] || [ ! -f "$VMLINUX" ]; then
	printf 'ERROR: vmlinux ELF not found. Compile kernel first or pass path as $1.\n' >&2
	exit 1
fi

if ! command -v pahole >/dev/null 2>&1; then
	printf 'ERROR: pahole (dwarves package) is required on the build host.\n' >&2
	exit 1
fi

mkdir -p "$OUTDIR"
OUT_RAW="$OUTDIR/vmlinux.btf"

printf 'Encoding detached BTF from: %s\n' "$VMLINUX"
if pahole --help 2>&1 | grep -q 'btf_encode_detached'; then
	pahole --btf_encode_detached="$OUT_RAW" "$VMLINUX"
else
	if ! command -v objcopy >/dev/null 2>&1; then
		printf 'ERROR: objcopy is required for pahole -J fallback.\n' >&2
		exit 1
	fi
	TMP_ELF="$OUTDIR/vmlinux.tmp"
	cp "$VMLINUX" "$TMP_ELF"
	pahole -J "$TMP_ELF"
	objcopy --dump-section .BTF="$OUT_RAW" "$TMP_ELF"
	rm -f "$TMP_ELF"
fi

if [ ! -s "$OUT_RAW" ]; then
	printf 'ERROR: Generated BTF blob is empty.\n' >&2
	exit 1
fi

# Verify sk_buff type exists inside generated BTF
if ! pahole --btf_base="$OUT_RAW" -C sk_buff "$OUT_RAW" >/dev/null 2>&1 && \
   ! pahole -F btf -C sk_buff "$OUT_RAW" >/dev/null 2>&1; then
	printf 'WARN: Could not verify sk_buff via pahole -F btf; verify pahole version.\n' >&2
fi

SIZE_KB="$(( $(wc -c < "$OUT_RAW") / 1024 ))"
printf 'OK: Generated detached BTF blob: %s (%s KiB)\n' "$OUT_RAW" "$SIZE_KB"
printf 'Deploy on router:\n'
printf '  KVER=$(ssh root@192.168.111.1 uname -r)\n'
printf '  ssh root@192.168.111.1 "mkdir -p /usr/lib/debug/boot"\n'
printf '  scp "%s" "root@192.168.111.1:/usr/lib/debug/boot/vmlinux-$KVER"\n' "$OUT_RAW"
printf '  ssh root@192.168.111.1 "ln -sf vmlinux-$KVER /usr/lib/debug/boot/vmlinux"\n'
