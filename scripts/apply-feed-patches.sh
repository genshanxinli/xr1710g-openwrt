#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
# Sync or verify tracked XR1710G feed package patches under target/linux/airoha/feed-patches/.
set -u

TOPDIR=${TOPDIR:-$PWD}
PATCH_ROOT="$TOPDIR/target/linux/airoha/feed-patches"
MODE="apply"

usage() {
	cat <<'EOF'
Usage:
  apply-feed-patches.sh [--apply|--check]

Synchronizes or verifies tracked feed patches from
target/linux/airoha/feed-patches/<feed>/... into feeds/<feed>/...
EOF
}

while [ $# -gt 0 ]; do
	case "$1" in
	-h|--help) usage; exit 0 ;;
	--apply) MODE="apply"; shift ;;
	--check) MODE="check"; shift ;;
	*) usage >&2; exit 2 ;;
	esac
done

[ -d "$PATCH_ROOT" ] || {
	printf 'OK: no tracked feed patches directory (%s)\n' "$PATCH_ROOT"
	exit 0
}

FAILS=0
TOTAL=0
SYNCED=0
CHECKED=0
SKIPPED=0

check_patch_header() {
	_pf=$1
	_miss=$(awk '
		/^(diff --git |--- (a\/|\/dev\/null))/ { exit }
		/^From: / { f=1 }
		/^Subject: / { s=1 }
		/^Origin: / { o=1 }
		/example\.org|\.local>/ { ph=1 }
		END {
			if (!f) printf "From: "
			if (!s) printf "Subject: "
			if (!o) printf "Origin: "
			if (ph) printf "placeholder-email "
		}
	' "$_pf")
	if [ -n "$_miss" ]; then
		printf 'FAIL: %s header issue: %s\n' "$_pf" "$_miss" >&2
		FAILS=$((FAILS + 1))
	fi
	_bad=$(awk '
		NR == 1 && /^From [0-9a-f]+ Mon Sep 17/ && length($2) == 40 { m=1 }
		f && /^[0-9]+\.[0-9]+/ { g=1 }
		{ f = ($0 == "-- ") ? 1 : 0 }
		END {
			if (m) printf "From-mbox "
			if (g) printf "git-footer "
		}
	' "$_pf")
	if [ -n "$_bad" ]; then
		printf 'FAIL: %s contains git format-patch artifact(s): %s\n' "$_pf" "$_bad" >&2
		FAILS=$((FAILS + 1))
	fi
}

LIST_FILE=$(mktemp 2>/dev/null) || { printf 'ERROR: mktemp failed\n' >&2; exit 2; }
trap 'rm -f "$LIST_FILE"' EXIT INT TERM
find "$PATCH_ROOT" -type f -name '*.patch' | LC_ALL=C sort > "$LIST_FILE"

while IFS= read -r src; do
	[ -n "$src" ] || continue
	TOTAL=$((TOTAL + 1))
	rel=${src#"$PATCH_ROOT"/}
	feed=${rel%%/*}
	dst="$TOPDIR/feeds/$rel"
	feed_dir="$TOPDIR/feeds/$feed"

	check_patch_header "$src"

	if [ ! -d "$feed_dir" ]; then
		SKIPPED=$((SKIPPED + 1))
		continue
	fi

	if [ "$MODE" = "check" ]; then
		if [ ! -f "$dst" ]; then
			printf 'FAIL: missing feed patch %s (run: sh scripts/apply-feed-patches.sh)\n' "feeds/$rel" >&2
			FAILS=$((FAILS + 1))
		elif ! cmp -s "$src" "$dst"; then
			printf 'FAIL: drifted feed patch %s (run: sh scripts/apply-feed-patches.sh)\n' "feeds/$rel" >&2
			FAILS=$((FAILS + 1))
		else
			CHECKED=$((CHECKED + 1))
		fi
	else
		mkdir -p "$(dirname "$dst")"
		if [ ! -f "$dst" ] || ! cmp -s "$src" "$dst"; then
			cp "$src" "$dst" || {
				printf 'FAIL: could not copy %s -> %s\n' "$src" "$dst" >&2
				FAILS=$((FAILS + 1))
				continue
			}
			SYNCED=$((SYNCED + 1))
		fi
		CHECKED=$((CHECKED + 1))
	fi
done < "$LIST_FILE"

[ "$FAILS" -eq 0 ] || exit 1

if [ "$MODE" = "check" ]; then
	printf 'OK: verified %d tracked feed patch(es) (%d synced in feeds/, %d skipped without feeds/)\n' "$TOTAL" "$CHECKED" "$SKIPPED"
else
	printf 'OK: processed %d tracked feed patch(es) (%d updated, %d synced in feeds/, %d skipped without feeds/)\n' "$TOTAL" "$SYNCED" "$CHECKED" "$SKIPPED"
fi
exit 0
