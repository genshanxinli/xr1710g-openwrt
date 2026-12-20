#!/usr/bin/env ucode

// Airoha FlowSense RPC backend (rpcd-mod-ucode plugin).
// Zero-fork telemetry: reads O(1) kernel debugfs (/sys/kernel/debug/ppe/summary,
// /sys/kernel/debug/fe/stats), sysfs bridge FDB, devicetree reserved-memory,
// and nl80211/ubus with a 1-second shared snapshot cache.

'use strict';

import { readfile, open, glob, lsdir, stat, lstat, chmod, mkdir, unlink, rename } from 'fs';
import { cursor } from 'uci';
import { connect } from 'ubus';
import * as nl from 'nl80211';

const PPE_BIND = '/sys/kernel/debug/ppe/bind';
const PPE_ENTRIES = '/sys/kernel/debug/ppe/entries';
const PPE_SUMMARY = '/sys/kernel/debug/ppe/summary';
const FE_STATS = '/sys/kernel/debug/fe/stats';
const PHY_DBG = '/sys/kernel/debug/ieee80211/phy0';
const DT_RSVMEM = '/sys/firmware/devicetree/base/reserved-memory';
const STATE_DIR = '/var/run/flowsense';
const JITTER_DIR = '/var/run/flowsense-jitter';
const JITTER_USER = 'npu-jitter';
const JITTER_FILE = `${JITTER_DIR}/npu-jitter.json`;

// Wave 8/9 telemetry & Pure AP state paths (all read-only except atomic AP backup/pending state)
const NPU_NDBG = '/sys/kernel/debug/airoha_npu/ndbg';
const NPU_SELFHEAL = '/sys/kernel/debug/airoha_npu/selfheal';
const NPU_EMLSR = '/sys/kernel/debug/airoha_npu/emlsr';
const NPU_TELEMETRY = '/sys/kernel/debug/airoha_npu/telemetry';
const AI_QOS_STATUS = '/var/run/xr-ai-qos/status.json';
const AI_QOS_STOPPED = '/var/run/xr-ai-qos/stopped';
const AIROHA_ETH_PARAMS = '/sys/module/airoha_eth/parameters';
const SOE_STATE_FILE = '/var/run/npu-moonshot-soe-ipsec.state';
const XFRM_STAT = '/proc/net/xfrm_stat';
const AP_BACKUP_DIR = '/etc/flowsense';
const AP_BACKUP_FILE = `${AP_BACKUP_DIR}/router-mode.backup.json`;
const AP_PENDING_FILE = `${STATE_DIR}/ap-switch-pending.json`;
const AP_LOCK_FILE = `${STATE_DIR}/ap-switch.lock`;
const AP_ROLLBACK_SEC = 90;
const DEFAULT_MAX_READ = 65536;

let ubus_conn;
let uloop_mod = null;
try { uloop_mod = require('uloop'); } catch (e) { uloop_mod = null; }
let ap_rollback_timer = null;

function cancel_ap_rollback_timer() {
	if (ap_rollback_timer) {
		try { ap_rollback_timer.cancel(); } catch (e) {}
		ap_rollback_timer = null;
	}
}

function ubus_call(obj, method, args) {
	if (!ubus_conn)
		ubus_conn = connect();
	return ubus_conn?.call(obj, method, args ?? {});
}

function readfile_bounded(path, max_bytes) {
	const limit = max_bytes ?? DEFAULT_MAX_READ;
	const f = open(path, 'r');
	if (!f)
		return null;
	const data = f.read(limit);
	f.close();
	return data;
}

function slurp_lines(path) {
	const data = readfile(path);
	return data ? split(data, '\n') : [];
}

function num(value, dflt) {
	if (value == null)
		return dflt ?? 0;
	const n = +trim('' + value);
	return (n == n) ? n : (dflt ?? 0);
}

function read_num(path, dflt) {
	return num(readfile(path), dflt);
}

function read_str(path, dflt) {
	const v = readfile(path);
	return v != null ? trim(v) : (dflt ?? '');
}

// Strip trailing CR/LF only, keeping inner/trailing spaces.
function read_line_raw(path, dflt) {
	let v = readfile(path);
	if (v == null)
		return dflt ?? '';
	while (length(v) && (substr(v, -1) == '\n' || substr(v, -1) == '\r'))
		v = substr(v, 0, length(v) - 1);
	return v;
}

// Parse 0x-prefixed hex strings (ucode lacks int(str, base)).
function hexval(s) {
	if (!s)
		return 0;
	s = trim(s);
	if (index(s, '0x') == 0 || index(s, '0X') == 0)
		s = substr(s, 2);
	let v = 0;
	for (let i = 0; i < length(s); i++) {
		const c = ord(s, i);
		let d = -1;
		if (c >= 48 && c <= 57) d = c - 48;
		else if (c >= 97 && c <= 102) d = c - 87;
		else if (c >= 65 && c <= 70) d = c - 55;
		else break;
		v = v * 16 + d;
	}
	return v;
}

function be32(buf, off) {
	return ((ord(buf, off) * 16777216) +
		(ord(buf, off + 1) << 16) +
		(ord(buf, off + 2) << 8) +
		ord(buf, off + 3));
}

function be64(buf, off) {
	return be32(buf, off) * 4294967296 + be32(buf, off + 4);
}

function fmt_mem_size(bytes) {
	if (bytes <= 0)
		return '';
	if ((bytes % 1048576) == 0)
		return `${int(bytes / 1048576)} MiB`;
	if ((bytes % 1024) == 0)
		return `${int(bytes / 1024)} KiB`;
	return `${bytes} B`;
}

function ensure_state_dir() {
	let st = lstat(STATE_DIR);
	if (st?.type == 'directory') {
		if (st.uid != null && st.uid != 0)
			return false;
		chmod(STATE_DIR, 0700);
		return true;
	}
	if (st != null)
		return false;
	mkdir(STATE_DIR, 0700);
	st = lstat(STATE_DIR);
	if (st?.type != 'directory' || (st.uid != null && st.uid != 0))
		return false;
	chmod(STATE_DIR, 0700);
	return true;
}

function lookup_uid(username) {
	const raw = readfile('/etc/passwd');
	if (!raw)
		return null;
	for (let line in split(raw, '\n')) {
		if (!length(line) || substr(line, 0, 1) == '#')
			continue;
		const fields = split(line, ':');
		if (fields[0] != username)
			continue;
		if (length(fields) < 4 || !match(fields[2], /^[0-9]+$/))
			return null;
		const uid = +fields[2];
		return (uid > 0) ? uid : null;
	}
	return null;
}

function read_jitter() {
	const jitter_uid = lookup_uid(JITTER_USER);
	if (jitter_uid == null)
		return null;

	const dir_st = lstat(JITTER_DIR);
	if (!dir_st || dir_st.type != 'directory' ||
	    type(dir_st.uid) != 'int' || dir_st.uid != jitter_uid ||
	    type(dir_st.mode) != 'int' || (dir_st.mode & 0o077) != 0)
		return null;

	const file_st = lstat(JITTER_FILE);
	if (!file_st || file_st.type != 'file' ||
	    type(file_st.uid) != 'int' || file_st.uid != jitter_uid ||
	    type(file_st.mode) != 'int' || (file_st.mode & 0o077) != 0)
		return null;

	const raw = readfile(JITTER_FILE);
	if (!raw)
		return null;
	try { return json(raw); } catch (e) { return null; }
}

function state_write(name, content) {
	if (!ensure_state_dir())
		return;
	const target = `${STATE_DIR}/${name}`;
	const tmp = `${target}.new`;
	unlink(tmp);
	const f = open(tmp, 'wx');
	if (!f)
		return;
	f.write(content);
	f.close();
	chmod(tmp, 0600);
	rename(tmp, target);
}

function count_hex_lines(path) {
	let n = 0;
	for (let line in slurp_lines(path))
		if (match(line, /^[0-9a-fA-F]/))
			n++;
	return n;
}

function ppe_summary_snapshot() {
	const raw = readfile(PPE_SUMMARY);
	if (!raw)
		return { available: false };
	const out = {
		available: true,
		sram_entries: 0,
		total_entries: 0,
		sw_flows_total: 0,
		sw_l2_flows: 0,
		bnd_total: 0,
		bnd_ipv4: 0,
		bnd_ipv6: 0,
		bnd_l2: 0,
		unb_pending: 0,
		foe_stats_enabled: 0,
		commit_ok: 0,
		commit_fail: 0,
		reweight_ok: 0,
		reweight_pending_ok: 0,
		reweight_miss: 0,
		reweight_err: 0,
		migrate_host_ok: 0,
		migrate_host_skipped: 0
	};
	for (let line in split(raw, '\n')) {
		const m = match(line, /^([a-z0-9_]+):\s*(\S+)/);
		if (!m)
			continue;
		const k = m[1], v = m[2];
		if (k == 'foe_ts')
			out.foe_ts = hexval(v);
		else if (exists(out, k))
			out[k] = num(v, 0);
	}
	return out;
}

function parse_kv_line(line) {
	const kv = {};
	for (let tok in split(trim(line), /\s+/)) {
		const eq = index(tok, '=');
		if (eq > 0)
			kv[substr(tok, 0, eq)] = num(substr(tok, eq + 1), 0);
	}
	return kv;
}

function fe_stats_snapshot() {
	const raw = readfile(FE_STATS);
	if (!raw)
		return { supported: false };

	const pse_ports = [];
	const gdm = {};
	const cdm = {};
	const qdiscs = {};
	let pse_used = 0, pse_free = 0, pse_fq_limit = 0, pse_all_rsv = 0;

	for (let line in split(raw, '\n')) {
		let m;
		if ((m = match(line, /^pse_used:\s*([0-9]+)/))) {
			pse_used = num(m[1], 0);
		} else if ((m = match(line, /^pse_free:\s*([0-9]+)/))) {
			pse_free = num(m[1], 0);
		} else if ((m = match(line, /^pse_fq_limit:\s*([0-9]+)/))) {
			pse_fq_limit = num(m[1], 0);
		} else if ((m = match(line, /^pse_all_rsv:\s*([0-9]+)/))) {
			pse_all_rsv = num(m[1], 0);
		} else if ((m = match(line, /^pse_port\s+([0-9]+)\s+(\S+)/))) {
			const kv = parse_kv_line(line);
			push(pse_ports, {
				port: num(m[1], 0),
				name: m[2],
				iq: kv.iq ?? 0,
				oq: kv.oq ?? 0,
				drops: kv.drops ?? 0
			});
		} else if ((m = match(line, /^cdm([12])\s+/))) {
			const kv = parse_kv_line(line);
			cdm[`cdm${m[1]}`] = {
				tx: kv.tx ?? 0,
				rx_cpu: kv.rx_cpu ?? 0,
				rx_hwf: kv.rx_hwf ?? 0,
				rx_cpu_drop: kv.rx_cpu_drop ?? 0,
				rx_hwf_drop: kv.rx_hwf_drop ?? 0
			};
		} else if ((m = match(line, /^gdm([1234])\s+/))) {
			const kv = parse_kv_line(line);
			gdm[`gdm${m[1]}`] = {
				tx: kv.tx_pkts ?? 0,
				tx_bytes: kv.tx_bytes ?? 0,
				tx_drop: kv.tx_drops ?? 0,
				rx: kv.rx_pkts ?? 0,
				rx_bytes: kv.rx_bytes ?? 0,
				rx_drop: (kv.rx_drops ?? 0) + (kv.rx_fc_drops ?? 0) +
					(kv.rx_rc_drops ?? 0) + (kv.rx_over_errors ?? 0)
			};
		} else if ((m = match(line, /^qdisc\s+(\S+)\s+(\S+)/))) {
			qdiscs[m[1]] = m[2];
		}
	}

	return {
		supported: true,
		pse_ports,
		pse_used,
		pse_free,
		pse_fq_limit,
		pse_all_rsv,
		gdm1: gdm.gdm1 ?? { tx: 0, tx_drop: 0, rx: 0, rx_drop: 0 },
		gdm2: gdm.gdm2 ?? { tx: 0, tx_drop: 0, rx: 0, rx_drop: 0 },
		gdm4: gdm.gdm4 ?? { tx: 0, tx_drop: 0, rx: 0, rx_drop: 0 },
		cdm1: cdm.cdm1 ?? { tx: 0, rx_cpu: 0, rx_hwf: 0, rx_cpu_drop: 0, rx_hwf_drop: 0 },
		cdm2: cdm.cdm2 ?? { tx: 0, rx_cpu: 0, rx_hwf: 0, rx_cpu_drop: 0, rx_hwf_drop: 0 },
		qdiscs
	};
}

function freq_to_band(freq) {
	if (freq >= 5925) return 2;
	if (freq >= 5000) return 1;
	if (freq > 0) return 0;
	return null;
}

function valid_ifname(dev) {
	return (type(dev) == 'string' &&
		length(dev) > 0 && length(dev) <= 15 &&
		dev != '.' && dev != '..' &&
		match(dev, /^[a-zA-Z0-9._-]+$/) != null &&
		stat(`/sys/class/net/${dev}`)?.type == 'directory');
}

// AP interfaces from netlink, with the band index encoded in phyN.<band>-...
function ap_interfaces() {
	const res = nl.request(nl.const.NL80211_CMD_GET_INTERFACE, nl.const.NLM_F_DUMP) ?? [];
	const out = [];
	for (let i in res) {
		if (!valid_ifname(i.ifname))
			continue;
		if (i.iftype != null && i.iftype != nl.const.NL80211_IFTYPE_AP)
			continue;
		const mld = (index(i.ifname, '-mld') >= 0) ||
			(type(i.mlo_links) == 'array' && length(i.mlo_links) > 0);
		const m = match(i.ifname, /^[^.]+\.([0-9]+)-/);
		let band = m ? +m[1] : null;
		if (band == null)
			band = freq_to_band(i.wiphy_freq ?? 0);
		const mask = i.vif_radio_mask ?? 0;
		if (band == null && !mld && mask > 0) {
			for (let b = 0; b < 3; b++)
				if (mask == (1 << b)) { band = b; break; }
		}
		const active_bands = [];
		if (mld) {
			if (type(i.mlo_links) == 'array') {
				for (let lk in i.mlo_links) {
					const lb = freq_to_band(lk?.wiphy_freq ?? 0) ?? lk?.link_id ?? lk?.mlo_link_id;
					if (lb != null && lb >= 0 && lb < 3 && index(active_bands, lb) < 0)
						push(active_bands, lb);
				}
			}
			if (!length(active_bands) && mask > 0) {
				for (let b = 0; b < 3; b++)
					if (mask & (1 << b))
						push(active_bands, b);
			}
		} else if (band != null && band >= 0 && band < 3) {
			push(active_bands, band);
		}
		const up = (read_str(`/sys/class/net/${i.ifname}/operstate`, '') == 'up') ||
			(i.wiphy_freq ?? 0) > 0 ||
			(mld && length(active_bands) > 0);
		push(out, { ifname: i.ifname, band, mld, active_bands, up });
	}
	return out;
}

function stations(ifname, ctx) {
	if (ctx?.sta_cache && exists(ctx.sta_cache, ifname))
		return ctx.sta_cache[ifname];
	const res = nl.request(nl.const.NL80211_CMD_GET_STATION, nl.const.NLM_F_DUMP, { dev: ifname }) ?? [];
	if (ctx?.sta_cache)
		ctx.sta_cache[ifname] = res;
	return res;
}

// Read NPU reserved-memory regions directly from devicetree sysfs (zero fork/dmesg).
let npu_regions_cache;
function npu_memory_regions() {
	if (npu_regions_cache != null)
		return npu_regions_cache;
	const regions = [];
	const dirs = glob(`${DT_RSVMEM}/npu*`) ?? [];
	for (let dir in dirs) {
		if (stat(dir)?.type != 'directory')
			continue;
		const leaf = substr(dir, rindex(dir, '/') + 1);
		const name = split(leaf, '@')[0];
		const reg = readfile(`${dir}/reg`);
		if (reg && length(reg) >= 16) {
			const base = be64(reg, 0);
			const sz = be64(reg, 8);
			if (sz > 0) {
				push(regions, {
					name,
					start: sprintf('0x%08x', base),
					end: sprintf('0x%08x', base + sz - 1),
					size: fmt_mem_size(sz)
				});
				continue;
			}
		}
		const dyn_sz = readfile(`${dir}/size`);
		const ar = readfile(`${dir}/alloc-ranges`);
		if (dyn_sz && length(dyn_sz) >= 8) {
			const sz = be64(dyn_sz, 0);
			const base = (ar && length(ar) >= 16) ? be64(ar, 0) : 0;
			const span = (ar && length(ar) >= 16) ? be64(ar, 8) : sz;
			push(regions, {
				name,
				start: base > 0 ? sprintf('0x%08x', base) : 'dynamic',
				end: (base > 0 && span > 0) ? sprintf('0x%08x', base + span - 1) : '',
				size: fmt_mem_size(sz)
			});
		}
	}
	npu_regions_cache = regions;
	return npu_regions_cache;
}

function valid_fw_relpath(rel) {
	return (type(rel) == 'string' &&
		length(rel) > 0 && length(rel) <= 128 &&
		substr(rel, 0, 1) != '/' &&
		index(rel, '..') < 0 &&
		match(rel, /^[a-zA-Z0-9._\/-]+$/) != null);
}

function npu_firmware_path() {
	const dt_globs = [
		'/sys/bus/platform/devices/*.npu/of_node/firmware-name',
		'/sys/firmware/devicetree/base/soc/npu@*/firmware-name',
		'/sys/firmware/devicetree/base/npu@*/firmware-name'
	];
	for (let pattern in dt_globs) {
		for (let dt_path in glob(pattern) ?? []) {
			const raw = readfile(dt_path);
			if (!raw)
				continue;
			let nul = -1;
			for (let i = 0; i < length(raw); i++) {
				if (ord(raw, i) == 0) {
					nul = i;
					break;
				}
			}
			const rel = trim(nul >= 0 ? substr(raw, 0, nul) : raw);
			if (valid_fw_relpath(rel)) {
				const full = `/lib/firmware/${rel}`;
				if (stat(full)?.type == 'file')
					return full;
			}
		}
	}
	for (let fallback in [
		'/lib/firmware/airoha/en7581_MT7996_npu_rv32.bin',
		'/lib/firmware/airoha/en7581_npu_rv32.bin',
		'/lib/firmware/airoha/an7583_npu_rv32.bin'
	]) {
		if (stat(fallback)?.type == 'file')
			return fallback;
	}
	return null;
}

// firmware blob never changes while rpcd runs
let npu_version_cache;
function npu_version() {
	if (npu_version_cache != null)
		return npu_version_cache;
	npu_version_cache = 'Unknown';
	const fw_path = npu_firmware_path();
	if (!fw_path)
		return npu_version_cache;
	const buf = readfile(fw_path, 1048576);
	if (!buf)
		return npu_version_cache;
	const len = length(buf);
	for (let i = 0; i + 2 < len; i++) {
		if (ord(buf, i) != 84 || ord(buf, i + 1) != 76 || ord(buf, i + 2) != 66)
			continue;
		let s = i;
		const min_s = i > 24 ? i - 24 : 0;
		while (s > min_s) {
			const c = ord(buf, s - 1);
			if (c < 0x20 || c > 0x7e)
				break;
			s--;
		}
		let e = i + 3;
		const max_e = (i + 64 < len) ? i + 64 : len;
		while (e < max_e) {
			const c = ord(buf, e);
			if (c < 0x20 || c > 0x7e)
				break;
			e++;
		}
		const m = match(substr(buf, s, e - s), /([0-9]+\.[0-9]+\.[0-9]+-)?TLB[0-9.]+[-_v0-9]*/);
		if (m) {
			npu_version_cache = m[0];
			return npu_version_cache;
		}
	}
	return npu_version_cache;
}

function hw_offload_enabled(uci) {
	return uci.get('firewall', '@defaults[0]', 'flow_offloading') == '1' &&
	       uci.get('firewall', '@defaults[0]', 'flow_offloading_hw') == '1';
}

function detect_device_mode(uci, wan) {
	if (uci.get('dhcp', 'lan', 'ignore') == '1')
		return { mode: 'ap', reason: 'dhcp_disabled' };
	const wan_ip = wan?.['ipv4-address']?.[0]?.address;
	if (wan?.up !== true || !wan_ip)
		return { mode: 'ap', reason: 'no_wan' };
	return { mode: 'router', reason: '' };
}

function wan_phys_device(wan) {
	wan = wan ?? ubus_call('network.interface.wan', 'status');
	if (!wan)
		return null;
	if (valid_ifname(wan.device))
		return wan.device;
	if (valid_ifname(wan.l3_device))
		return wan.l3_device;
	return null;
}

function wan_l3_device(wan) {
	wan = wan ?? ubus_call('network.interface.wan', 'status');
	if (!wan)
		return null;
	if (valid_ifname(wan.l3_device))
		return wan.l3_device;
	if (valid_ifname(wan.device))
		return wan.device;
	return null;
}

function is_virtual_ifname(dev) {
	return match(dev ?? '', /^(pppoe-|ppp|tun|tap|wg|vti|gre|sit|ip6tnl)/) != null;
}

function iface_stat(dev, name) {
	if (!valid_ifname(dev))
		return 0;
	return read_num(`/sys/class/net/${dev}/statistics/${name}`, 0);
}

// PPE tables

function parse_ppe_lines(lines, state_filter, limit) {
	const out = { total: 0, ipv4: 0, ipv6: 0, entries: [] };
	for (let line in lines) {
		if (!match(line, /^[0-9a-fA-F]+ /))
			continue;
		const f = split(trim(line), /\s+/);
		const state = f[1];
		if (state_filter != '' && state != state_filter)
			continue;
		out.total++;
		if (f[2] == 'IPv4') out.ipv4++;
		if (f[2] == 'IPv6') out.ipv6++;
		if (length(out.entries) >= limit)
			continue;

		let type = f[2], subtype = f[3] ?? '';
		if (f[2] != 'IPv4' && f[2] != 'IPv6' && (f[2] == 'L2B' || f[3] == 'L2B')) {
			type = 'L2B';
			subtype = '';
		}
		const orig = match(line, /orig=([^ \t]+)/);
		const nf = match(line, /new=([^ \t]+)/);
		const eth = match(line, /eth=([^ \t]+)/);
		push(out.entries, {
			index: f[0], state, type, proto: subtype,
			orig: orig ? orig[1] : '',
			new_flow: nf ? nf[1] : '',
			eth: eth ? eth[1] : ''
		});
	}
	return out;
}

// per-band client MACs; an MLD station counts on every band it holds a link on
function station_macs_by_band(ctx) {
	const ifaces = ctx?.ifaces ?? ap_interfaces();
	const bands = [ [], [], [] ];
	let mlo = false;
	for (let ifc in ifaces) {
		if (ifc.mld) {
			mlo = true;
			for (let dir in glob(`${PHY_DBG}/netdev:${ifc.ifname}/stations/*`) ?? []) {
				const mac = lc(substr(dir, rindex(dir, '/') + 1));
				for (let b = 0; b < 3; b++)
					if (stat(`${dir}/link-${b}`)?.type == 'directory')
						push(bands[b], mac);
			}
			continue;
		}
		if (ifc.band == null || ifc.band > 2)
			continue;
		for (let s in stations(ifc.ifname, ctx))
			if (s.mac)
				push(bands[ifc.band], lc(s.mac));
	}
	return { bands, mlo };
}

function mac_in(list, haystack) {
	if (!length(list) || !haystack)
		return false;
	const low = lc(haystack);
	for (let m in list)
		if (m != '' && index(low, m) >= 0)
			return true;
	return false;
}

function arp_ipv4_by_mac() {
	const map = {};
	let first = true;
	for (let line in slurp_lines('/proc/net/arp')) {
		if (first) { first = false; continue; }          // header
		const f = split(trim(line), /\s+/);
		if (length(f) < 4)
			continue;
		const ip = f[0], mac = lc(f[3]);
		if (mac == '' || mac == '00:00:00:00:00:00' || map[mac] != null)
			continue;
		map[mac] = ip;
	}
	return map;
}

function dhcp_hostname_by_mac() {
	const map = {};
	for (let line in slurp_lines('/tmp/dhcp.leases')) {
		const f = split(trim(line), /\s+/);
		if (length(f) < 4)
			continue;
		const mac = lc(f[1]), host = f[3];
		if (mac != '' && host != '' && host != '*')
			map[mac] = host;
	}
	return map;
}

// Read bridge FDB directly from sysfs binary /sys/class/net/br-lan/brforward
// (16-byte struct __fdb_entry, zero fork).
function fdb_macs_by_port() {
	const ports = {};
	const port_by_no = {};
	for (let pdir in glob('/sys/class/net/br-lan/brif/*') ?? []) {
		const ifname = substr(pdir, rindex(pdir, '/') + 1);
		const pno = hexval(read_str(`${pdir}/port_no`, ''));
		if (pno > 0)
			port_by_no[pno] = ifname;
	}
	const raw = readfile('/sys/class/net/br-lan/brforward');
	if (!raw)
		return ports;
	const total = length(raw);
	for (let off = 0; off + 16 <= total; off += 16) {
		const is_local = ord(raw, off + 7);
		if (is_local != 0)
			continue;
		const pno = ord(raw, off + 6) | (ord(raw, off + 12) << 8);
		const ifname = port_by_no[pno];
		if (!ifname)
			continue;
		const mac = sprintf('%02x:%02x:%02x:%02x:%02x:%02x',
			ord(raw, off), ord(raw, off + 1), ord(raw, off + 2),
			ord(raw, off + 3), ord(raw, off + 4), ord(raw, off + 5));
		if (!ports[ifname])
			ports[ifname] = [];
		push(ports[ifname], mac);
	}
	return ports;
}

// ------------------------------------------------------------- WiFi stats

function round1(v) {
	return +sprintf('%.1f', v);
}

function state_read(name) {
	const raw = readfile(`${STATE_DIR}/${name}`);
	if (!raw)
		return null;
	const f = split(trim(raw), /\s+/);
	const out = [];
	for (let v in f)
		push(out, +v);
	return length(out) ? out : null;
}

// mt76 per-band MAC counters (survive NPU offload)
function band_bytes_mib() {
	const mib = [ 0, 0, 0 ];
	let band = -1;
	for (let line in slurp_lines(`${PHY_DBG}/mt76/band_bytes`)) {
		let m = match(line, /Phy band ([0-9]+)/);
		if (m) { band = +m[1]; continue; }
		m = match(line, /rx_ampdu_bytes:\s+([0-9]+)/);
		if (m && band >= 0 && band < 3)
			mib[band] = +m[1];
	}
	return mib;
}

// per-station firmware ADM tx_bytes, keyed by band
function fw_tx_bytes_by_band() {
	const tx = [ 0, 0, 0 ];
	const paths = [];
	for (let g in glob(`${PHY_DBG}/netdev:*/stations/*/stats`) ?? [])
		push(paths, g);
	for (let g in glob(`${PHY_DBG}/netdev:*/stations/*/link-*/stats`) ?? [])
		push(paths, g);
	for (let path in paths) {
		let band = -1;
		let m = match(path, /\/link-([0-9])\/stats$/);
		if (m) band = +m[1];
		else if ((m = match(path, /netdev:phy0\.([0-9])-/))) band = +m[1];
		if (band < 0 || band > 2)
			continue;
		for (let line in slurp_lines(path)) {
			const v = match(line, /^tx_bytes:\s+([0-9]+)/);
			if (v) { tx[band] += +v[1]; break; }
		}
	}
	return tx;
}

function proc_stat_cpu_pct() {
	const raw = readfile('/proc/stat');
	if (!raw)
		return 0;
	const line = split(raw, '\n')[0];
	if (!line || index(line, 'cpu ') != 0)
		return 0;
	const f = split(trim(line), /\s+/);
	if (length(f) < 8)
		return 0;
	let total = 0;
	for (let i = 1; i <= 7; i++)
		total += num(f[i], 0);
	const idle = num(f[4], 0) + num(f[5], 0);
	let pct = 0;
	const prev = state_read('npu-cpu-stat.prev');
	if (prev && length(prev) >= 2) {
		const dt = total - prev[0];
		const di = idle - prev[1];
		if (dt > 0 && di >= 0 && di <= dt)
			pct = int((dt - di) * 100 / dt);
	}
	state_write('npu-cpu-stat.prev', `${total} ${idle}`);
	return pct;
}

function tx_stats_by_band() {
	const per = [ 0, 0, 0 ], txok = [ 0, 0, 0 ], txatt = [ 0, 0, 0 ];
	let band = -1;
	for (let line in slurp_lines(`${PHY_DBG}/mt76/tx_stats`)) {
		let m = match(line, /Phy band ([0-9]+)/);
		if (m) { band = +m[1]; continue; }
		if (band < 0 || band > 2)
			continue;
		if ((m = match(line, /Tx PER:\s+([0-9.]+)/))) per[band] = int(+m[1]);
		else if ((m = match(line, /Tx attempts:\s+([0-9]+)/))) txatt[band] = +m[1];
		else if ((m = match(line, /Tx success:\s+([0-9]+)/))) txok[band] = +m[1];
	}
	for (let b = 0; b < 3; b++)
		if (txatt[b] == 0)
			per[b] = 0;
	return { per, txok };
}

function make_ctx() {
	const uci = cursor();
	const wan = ubus_call('network.interface.wan', 'status');
	return {
		now: time(),
		uci,
		wan,
		ifaces: ap_interfaces(),
		sta_cache: {},
		ppe_sum: ppe_summary_snapshot(),
		fe: fe_stats_snapshot(),
		jitter: read_jitter()
	};
}

function npu_wdt_stats() {
	const out = {
		wdt_events: 0,
		recovery_ok: 0,
		recovery_fail: 0,
		recovering: 0,
		last_wdt_core: -1,
		last_pc: '',
		last_recovery_ms: 0
	};
	for (let line in slurp_lines('/sys/kernel/debug/airoha_npu/stats')) {
		const m = match(line, /^([a-z0-9_]+):\s*(.+)$/);
		if (!m)
			continue;
		const k = m[1], v = trim(m[2]);
		if (k == 'wdt_events') out.wdt_events = num(v, 0);
		else if (k == 'recovery_ok') out.recovery_ok = num(v, 0);
		else if (k == 'recovery_fail') out.recovery_fail = num(v, 0);
		else if (k == 'recovering') out.recovering = num(v, 0);
		else if (k == 'last_wdt_core') out.last_wdt_core = num(v, -1);
		else if (k == 'last_pc') out.last_pc = v;
		else if (k == 'last_recovery_ms') out.last_recovery_ms = num(v, 0);
	}
	return out;
}

function wifi_recovery_stats() {
	let wm = 0, wa = 0;
	for (let line in slurp_lines(`${PHY_DBG}/mt76/sys_recovery`)) {
		const m = match(line, /SYS_RESET_COUNT:\s*WM\s+(\d+),\s*WA\s+(\d+)/);
		if (m) {
			wm = num(m[1], 0);
			wa = num(m[2], 0);
			break;
		}
	}
	return { wm_resets: wm, wa_resets: wa };
}

function collect_status(ctx) {
	ctx = ctx ?? make_ctx();
	const drv = '/sys/bus/platform/drivers/airoha-npu';
	let npu_device = '';
	for (let e in lsdir(drv) ?? [])
		if (match(e, /\.npu$/)) { npu_device = e; break; }

	let npu_cores = 0;
	for (let line in slurp_lines('/proc/interrupts'))
		if (index(line, 'airoha-npu-wdt') >= 0)
			npu_cores++;

	let cpu_count = 0;
	for (let e in lsdir('/sys/devices/system/cpu') ?? [])
		if (match(e, /^cpu[0-9]+$/))
			cpu_count++;

	const cpufreq = '/sys/devices/system/cpu/cpufreq/policy0';
	const cpu_cur_freq = read_num(`${cpufreq}/scaling_cur_freq`, 0);
	const cpu_hw_freq = read_num(`${cpufreq}/cpuinfo_cur_freq`, 0);
	const cur_khz = cpu_cur_freq || cpu_hw_freq;

	const ps = ctx.ppe_sum;
	const offload_bound = ps.available ? ps.bnd_total : count_hex_lines(PPE_BIND);
	const offload_total = ps.available
		? (ps.bnd_total + ps.unb_pending)
		: count_hex_lines(PPE_ENTRIES);
	const npu_wdt = npu_wdt_stats();
	const wifi_rec = wifi_recovery_stats();

	return {
		npu_version: npu_version(),
		npu_loaded: (npu_device != ''),
		npu_device,
		npu_clock: read_num('/sys/kernel/debug/clk/npu/clk_rate', 0),
		npu_cores,
		npu_wdt_events: npu_wdt.wdt_events,
		npu_recovery_ok: npu_wdt.recovery_ok,
		npu_recovery_fail: npu_wdt.recovery_fail,
		npu_recovering: (npu_wdt.recovering != 0),
		npu_last_wdt_core: npu_wdt.last_wdt_core,
		npu_last_pc: npu_wdt.last_pc,
		npu_last_recovery_ms: npu_wdt.last_recovery_ms,
		wifi_wm_resets: wifi_rec.wm_resets,
		wifi_wa_resets: wifi_rec.wa_resets,
		offload_bound,
		offload_total,
		sram_entries: ps.available ? ps.sram_entries : 16384,
		memory_regions: npu_memory_regions(),
		cpu_cur_freq,
		cpu_hw_freq,
		cpu_governor: read_str(`${cpufreq}/scaling_governor`, 'unknown'),
		cpu_avail_governors: read_line_raw(`${cpufreq}/scaling_available_governors`, ''),
		cpu_min_freq: read_num(`${cpufreq}/scaling_min_freq`, 0),
		cpu_max_freq: read_num(`${cpufreq}/scaling_max_freq`, 0),
		cpu_avail_freqs: read_line_raw(`${cpufreq}/scaling_available_frequencies`, ''),
		cpu_count,
		pll_freq_mhz: cur_khz > 0 ? int((cur_khz + 500) / 1000) : 0
	};
}

function collect_ppe_entries(ctx) {
	ctx = ctx ?? make_ctx();
	const ps = ctx.ppe_sum;
	const sm = station_macs_by_band(ctx);
	const fdb = fdb_macs_by_port();
	const arp = arp_ipv4_by_mac();
	const hosts = dhcp_hostname_by_mac();

	const band_bnd = [ 0, 0, 0 ];
	const port_bnd = [ 0, 0, 0, 0 ];
	const client_bnd = [];
	for (let b = 0; b < 3; b++)
		for (let mac in sm.bands[b])
			push(client_bnd, { mac, ip: arp[mac] ?? '', host: hosts[mac] ?? '', band: b, bnd: 0 });

	const port_lists = [
		fdb.lan1 ?? [], fdb.lan2 ?? [], fdb.lan3 ?? [], fdb.lan4 ?? []
	];

	let bnd_lines = [];
	if (!ps.available || ps.bnd_total > 0) {
		const raw = readfile(PPE_BIND);
		if (raw != null)
			bnd_lines = split(raw, '\n');
	}
	const bnd = parse_ppe_lines(bnd_lines, '', 25);
	if (ps.available) {
		if (ps.bnd_total > bnd.total)
			bnd.total = ps.bnd_total;
		if (ps.bnd_ipv4 > bnd.ipv4)
			bnd.ipv4 = ps.bnd_ipv4;
		if (ps.bnd_ipv6 > bnd.ipv6)
			bnd.ipv6 = ps.bnd_ipv6;
	} else if (length(bnd_lines) == 1) {
		const direct = +trim(bnd_lines[0]);
		if (direct == direct && direct > bnd.total)
			bnd.total = direct;
	}

	for (let line in bnd_lines) {
		if (!match(line, /^[0-9a-fA-F]+ BND /))
			continue;
		const m = match(line, /eth=([^ \t]+)/);
		if (!m)
			continue;
		const eth = lc(m[1]);
		for (let b = 0; b < 3; b++)
			if (mac_in(sm.bands[b], eth))
				band_bnd[b]++;
		for (let p = 0; p < 4; p++)
			if (mac_in(port_lists[p], eth)) { port_bnd[p]++; break; }
		for (let c in client_bnd)
			if (index(eth, c.mac) >= 0)
				c.bnd++;
	}

	let unb_lines = [];
	if (!ps.available || ps.unb_pending > 0)
		unb_lines = slurp_lines(PPE_ENTRIES);
	const unb = parse_ppe_lines(unb_lines, 'UNB', 25);
	if (ps.available && ps.unb_pending > unb.total)
		unb.total = ps.unb_pending;

	const band_ips = [ [], [], [] ];
	for (let b = 0; b < 3; b++)
		for (let mac in sm.bands[b])
			if (arp[mac] != null)
				push(band_ips[b], arp[mac]);

	const band_unb = [ 0, 0, 0 ];
	for (let line in unb_lines) {
		if (!match(line, /^[0-9a-fA-F]+ UNB /))
			continue;
		const m = match(line, /orig=([^ \t]+)/);
		if (!m || substr(m[1], 0, 1) == '[')
			continue;
		const src = split(m[1], ':')[0];
		for (let b = 0; b < 3; b++)
			for (let ip in band_ips[b])
				if (ip == src) { band_unb[b]++; break; }
	}

	bnd.band_bnd = band_bnd;
	bnd.port_bnd = port_bnd;
	bnd.client_bnd = client_bnd;
	unb.band_unb = band_unb;
	return { bnd, unb };
}

function collect_token_info(ctx) {
	ctx = ctx ?? make_ctx();
	const ifaces = ctx.ifaces;
	const counts = [];
	for (let band = 0; band < 3; band++)
		push(counts, { band, count: 0, tx_packets: 0, tx_retries: 0 });

	for (let ifc in ifaces) {
		if (ifc.mld) {
			const by_mac = {};
			for (let s in stations(ifc.ifname, ctx))
				if (s.mac) by_mac[lc(s.mac)] = s.sta_info;
			const base = `${PHY_DBG}/netdev:${ifc.ifname}/stations`;
			for (let dir in glob(`${base}/*`) ?? []) {
				const mac = lc(substr(dir, rindex(dir, '/') + 1));
				const si = by_mac[mac];
				for (let b = 0; b < 3; b++) {
					if (stat(`${dir}/link-${b}`)?.type != 'directory')
						continue;
					counts[b].count++;
					counts[b].tx_packets += si?.tx_packets ?? 0;
					counts[b].tx_retries += si?.tx_retries ?? 0;
				}
			}
			continue;
		}
		if (ifc.band == null || ifc.band < 0 || ifc.band > 2)
			continue;
		const c = counts[ifc.band];
		for (let s in stations(ifc.ifname, ctx)) {
			c.count++;
			c.tx_packets += s.sta_info?.tx_packets ?? 0;
			c.tx_retries += s.sta_info?.tx_retries ?? 0;
		}
	}

	let ple_free = 0, hif_used = 0, hif_reserved = 0;
	for (let line in slurp_lines(`${PHY_DBG}/mt76/hw-queues`)) {
		let m = match(line, /Total free page:\s+(\S+)/);
		if (m && !ple_free) ple_free = hexval(m[1]);
		m = match(line, /HIF free page:\s+\S+\s+\S+\s+(\S+)\s+\S+\s+(\S+)/);
		if (m && !hif_reserved) { hif_reserved = hexval(m[1]); hif_used = hexval(m[2]); }
	}

	let tokens_used = 0, tokens_total = 0, token_start = 0, wed_token_count = 0, rx_token_size = 0;
	let npu_offload_active = false;
	const npu_queues = [];
	const tx_queues = [];

	for (let line in slurp_lines(`${PHY_DBG}/mt76/token_info`)) {
		let m;
		if ((m = match(line, /token_count:\s+([0-9]+)\s*\/\s*([0-9]+)/))) {
			tokens_used = num(m[1], 0);
			tokens_total = num(m[2], 0);
		} else if ((m = match(line, /token_start:\s+([0-9]+)/))) {
			token_start = num(m[1], 0);
		} else if ((m = match(line, /wed_token_count:\s+([0-9]+)/))) {
			wed_token_count = num(m[1], 0);
		} else if ((m = match(line, /rx_token_size:\s+([0-9]+)/))) {
			rx_token_size = num(m[1], 0);
		} else if (match(line, /status:\s+active/)) {
			npu_offload_active = true;
		} else if ((m = match(line, /npu_rx([0-9]+)\s*\|\s*([0-9]+)\s*\|\s*([0-9]+)\s*\|\s*([0-9]+)\s*\|\s*([0-9]+)/))) {
			push(npu_queues, {
				queue: num(m[1], 0),
				ndesc: num(m[2], 0),
				queued: num(m[3], 0),
				head: num(m[4], 0),
				tail: num(m[5], 0)
			});
		} else if ((m = match(line, /band\s+([0-9]+)\s*\|\s*([a-zA-Z0-9_]+)\s*\|\s*([0-9]+)\s*\|\s*([0-9]+)\s*\|\s*([0-9]+)\s*\|\s*([0-9]+)/))) {
			push(tx_queues, {
				band: num(m[1], 0),
				type: lc(m[2]),
				ndesc: num(m[3], 0),
				queued: num(m[4], 0),
				head: num(m[5], 0),
				tail: num(m[6], 0)
			});
		}
	}

	const tokens_free = tokens_total > tokens_used ? (tokens_total - tokens_used) : 0;
	const ple_available = (ple_free > 0 || hif_reserved > 0 || hif_used > 0);
	const ple_low_watermark = (ple_available && ple_free > 0 && ple_free < 128);
	return {
		ple_free,
		ple_available,
		ple_low_watermark,
		hif_used,
		hif_reserved,
		tokens_used,
		tokens_free,
		tokens_total,
		token_start,
		wed_token_count,
		rx_token_size,
		npu_offload_active,
		npu_queues,
		tx_queues,
		station_counts: counts
	};
}

function collect_frame_engine(ctx) {
	ctx = ctx ?? make_ctx();
	const fe = ctx.fe;
	if (!fe || !fe.supported)
		return {
			supported: false,
			reason: 'fe_debugfs_unavailable',
			pse_ports: [],
			pse_used: 0,
			pse_free: 0
		};
	return {
		supported: true,
		pse_ports: fe.pse_ports,
		pse_used: fe.pse_used,
		pse_free: fe.pse_free,
		pse_fq_limit: fe.pse_fq_limit,
		pse_all_rsv: fe.pse_all_rsv,
		gdm1: fe.gdm1,
		gdm2: fe.gdm2,
		gdm4: fe.gdm4,
		cdm1: fe.cdm1,
		cdm2: fe.cdm2
	};
}

function collect_flow_offload(ctx) {
	ctx = ctx ?? make_ctx();
	return { enabled: hw_offload_enabled(ctx.uci) ? 1 : 0 };
}

function collect_device_mode(ctx) {
	ctx = ctx ?? make_ctx();
	return detect_device_mode(ctx.uci, ctx.wan);
}

function collect_wan_health(ctx) {
	ctx = ctx ?? make_ctx();
	const wan = ctx.wan;
	if (!wan)
		return { available: false };
	const dev = wan_phys_device(wan) ?? '';
	return {
		available: true,
		up: wan.up === true,
		device: dev,
		uptime: wan.uptime ?? 0,
		rx_bytes: dev ? iface_stat(dev, 'rx_bytes') : 0,
		tx_bytes: dev ? iface_stat(dev, 'tx_bytes') : 0,
		rx_errors: dev ? iface_stat(dev, 'rx_errors') : 0,
		tx_errors: dev ? iface_stat(dev, 'tx_errors') : 0,
		rx_dropped: dev ? iface_stat(dev, 'rx_dropped') : 0,
		tx_dropped: dev ? iface_stat(dev, 'tx_dropped') : 0
	};
}

function collect_jitter_result(ctx) {
	ctx = ctx ?? make_ctx();
	const j = ctx.jitter;
	if (j)
		return j;
	const target = ctx.uci.get('npu-monitor', 'jitter', 'target') ?? '';
	return {
		jitter: 0, last_ping: 0, samples: 0,
		target, reachable: false, available: false
	};
}

function collect_wifi_stats(ctx, ppe_data) {
	ctx = ctx ?? make_ctx();
	const ifaces = ctx.ifaces;
	if (!length(ifaces))
		return { available: true, bands: [] };

	const acc = [];
	for (let b = 0; b < 3; b++)
		push(acc, {
			active: false, stations: 0, tx_packets: 0, tx_retries: 0, tx_failed: 0,
			sum_phy: 0, phy_n: 0, sum_sig: 0, sig_n: 0, min_sig: 0,
			tx_bytes: 0, rx_bytes: 0, tx_dur: 0, rx_dur: 0,
			sum_txrate: 0, txrate_n: 0, sum_rxrate: 0, rxrate_n: 0,
			rxfrag: 0
		});

	const add_station = function(a, si, with_bytes) {
		a.stations++;
		a.tx_packets += si?.tx_packets ?? 0;
		a.tx_retries += si?.tx_retries ?? 0;
		a.tx_failed += si?.tx_failed ?? 0;
		const txr = (si?.tx_bitrate?.bitrate32 ?? 0) / 10;   // 100kbps -> Mbps
		const rxr = (si?.rx_bitrate?.bitrate32 ?? 0) / 10;
		if (txr > 0) { a.sum_phy += txr; a.phy_n++; a.sum_txrate += txr; a.txrate_n++; }
		if (rxr > 0) { a.sum_rxrate += rxr; a.rxrate_n++; }
		const sig = si?.signal_avg;
		if (sig != null) {
			a.sum_sig += sig; a.sig_n++;
			if (a.sig_n == 1 || sig < a.min_sig) a.min_sig = sig;
		}
		if (with_bytes) {
			a.tx_bytes += si?.tx_bytes64 ?? 0;
			a.rx_bytes += si?.rx_bytes64 ?? 0;
			a.tx_dur += si?.tx_duration ?? 0;
			a.rx_dur += si?.rx_duration ?? 0;
		}
	};

	let mlo = false;
	const sta_macs = [ [], [], [] ];
	for (let ifc in ifaces) {
		if (ifc.up) {
			for (let ab in ifc.active_bands ?? [])
				if (ab >= 0 && ab < 3)
					acc[ab].active = true;
		}
		const base = `${PHY_DBG}/netdev:${ifc.ifname}/stations`;
		if (ifc.mld) {
			mlo = true;
			const by_mac = {};
			for (let s in stations(ifc.ifname, ctx))
				if (s.mac) by_mac[lc(s.mac)] = s.sta_info;
			for (let dir in glob(`${base}/*`) ?? []) {
				const mac = lc(substr(dir, rindex(dir, '/') + 1));
				for (let b = 0; b < 3; b++) {
					if (stat(`${dir}/link-${b}`)?.type != 'directory')
						continue;
					push(sta_macs[b], mac);
					if (by_mac[mac])
						add_station(acc[b], by_mac[mac], false);
					acc[b].rxfrag += read_num(`${dir}/link-${b}/rx_fragments`, 0);
				}
			}
			continue;
		}
		if (ifc.band == null || ifc.band > 2)
			continue;
		const a = acc[ifc.band];
		for (let s in stations(ifc.ifname, ctx)) {
			if (s.mac) push(sta_macs[ifc.band], lc(s.mac));
			add_station(a, s.sta_info, true);
		}
		for (let dir in glob(`${base}/*`) ?? [])
			a.rxfrag += read_num(`${dir}/rx_fragments`, 0);
	}

	const now = ctx.now;

	// --- mac80211 byte rates (exact when the flow is not offloaded)
	const bytes_prev = state_read('npu-wifi-bytes.prev');
	const tx_mbps = [ 0, 0, 0 ], rx_mbps = [ 0, 0, 0 ];
	if (bytes_prev && length(bytes_prev) >= 4) {
		const dt = now - bytes_prev[0];
		if (bytes_prev[0] > 0 && dt > 0)
			for (let b = 0; b < 3; b++) {
				let d = acc[b].tx_bytes - bytes_prev[1 + b];
				if (d < 0) d = 0;
				tx_mbps[b] = round1(d / dt / 125000);
				if (length(bytes_prev) >= 7) {
					d = acc[b].rx_bytes - bytes_prev[4 + b];
					if (d < 0) d = 0;
					rx_mbps[b] = round1(d / dt / 125000);
				}
			}
	}
	state_write('npu-wifi-bytes.prev',
		`${now} ${acc[0].tx_bytes} ${acc[1].tx_bytes} ${acc[2].tx_bytes} ` +
		`${acc[0].rx_bytes} ${acc[1].rx_bytes} ${acc[2].rx_bytes}`);

	// --- hardware rates: MAC MIB uplink + firmware ADM downlink
	const hw_rx = [ 0, 0, 0 ], hw_tx = [ 0, 0, 0 ];
	const mib = band_bytes_mib();
	const fwtx = fw_tx_bytes_by_band();
	if (stat(`${PHY_DBG}/mt76/band_bytes`)?.type == 'file') {
		const hp = state_read('npu-wifi-hwbytes.prev');
		let replayed = false;
		if (hp && length(hp) >= 13 && hp[0] > 0 && now <= hp[0]) {
			for (let b = 0; b < 3; b++) {
				hw_rx[b] = hp[7 + b];
				hw_tx[b] = hp[10 + b];
			}
			replayed = true;
		} else if (hp && length(hp) >= 7 && hp[0] > 0 && now > hp[0]) {
			const dt = now - hp[0];
			for (let b = 0; b < 3; b++) {
				let d = mib[b] - hp[1 + b];
				if (d < 0) d += 4294967296;                 // u32 wrap
				if (d < 0 || d > 2147483648) d = 0;
				hw_rx[b] = round1(d * 8 / dt / 1000000);
				d = fwtx[b] - hp[4 + b];
				if (d < 0) d = 0;
				hw_tx[b] = round1(d * 8 / dt / 1000000);
			}
		}
		if (!replayed)
			state_write('npu-wifi-hwbytes.prev',
				`${now} ${mib[0]} ${mib[1]} ${mib[2]} ${fwtx[0]} ${fwtx[1]} ${fwtx[2]} ` +
				`${hw_rx[0]} ${hw_rx[1]} ${hw_rx[2]} ${hw_tx[0]} ${hw_tx[1]} ${hw_tx[2]}`);
	}

	// --- per-band PER + frame rate
	const ts = tx_stats_by_band();
	const fcur = [ 0, 0, 0 ], frames = [ 0, 0, 0 ];
	for (let b = 0; b < 3; b++)
		fcur[b] = ts.txok[b] + acc[b].rxfrag;
	const fprev = state_read('npu-wifi-frames.prev');
	if (fprev && length(fprev) >= 4 && fprev[0] > 0 && now > fprev[0]) {
		const dt = now - fprev[0];
		for (let b = 0; b < 3; b++) {
			let d = fcur[b] - fprev[1 + b];
			if (d < 0) d = 0;
			frames[b] = int(d / dt);
		}
	}
	state_write('npu-wifi-frames.prev', `${now} ${fcur[0]} ${fcur[1]} ${fcur[2]}`);

	// --- airtime-derived throughput for offloaded bands, efficiency auto-learned
	let seed = num(ctx.uci.get('npu-monitor', 'settings', 'air_eff'), 80);
	if (seed < 1 || seed > 200) seed = 80;
	let seedf = seed / 100;
	if (seedf < 0.3) seedf = 0.3;
	if (seedf > 1) seedf = 1;

	let bnd_per_band = [ 0, 0, 0 ];
	if (ppe_data?.bnd?.band_bnd) {
		bnd_per_band = ppe_data.bnd.band_bnd;
	} else if (!ctx.ppe_sum.available || ctx.ppe_sum.bnd_total > 0) {
		for (let line in slurp_lines(PPE_BIND)) {
			if (!match(line, /^[0-9a-fA-F]+ BND /))
				continue;
			const m = match(line, /eth=([^ \t]+)/);
			if (!m)
				continue;
			for (let b = 0; b < 3; b++)
				if (mac_in(sta_macs[b], m[1]))
					bnd_per_band[b]++;
		}
	}

	const air = [ 0, 0, 0 ], eff = [ seedf, seedf, seedf ];
	const ap = state_read('npu-wifi-airtime.prev');
	const FLOOR = 15, ALPHA = 0.25;
	if (ap && length(ap) >= 10) {
		for (let b = 0; b < 3; b++) {
			const e = ap[7 + b];
			if (e >= 0.3 && e <= 1.0)
				eff[b] = e;
		}
		const dt = now - ap[0];
		if (ap[0] > 0 && dt > 0)
			for (let b = 0; b < 3; b++) {
				let dtd = acc[b].tx_dur - ap[1 + b];
				if (dtd < 0) dtd = 0;
				let drd = acc[b].rx_dur - ap[4 + b];
				if (drd < 0) drd = 0;
				const btr = acc[b].txrate_n ? acc[b].sum_txrate / acc[b].txrate_n : 0;
				const brr = acc[b].rxrate_n ? acc[b].sum_rxrate / acc[b].rxrate_n : 0;
				let raw = (dtd * btr + drd * brr) / 1000000 / dt;
				if (raw != raw || raw > 20000) raw = 0;
				const exact = tx_mbps[b] + rx_mbps[b];
				if (bnd_per_band[b] == 0 && raw > FLOOR && exact > FLOOR) {
					const sc = exact / raw;
					if (sc >= 0.3 && sc <= 1.0)
						eff[b] = eff[b] * (1 - ALPHA) + sc * ALPHA;
				}
				air[b] = round1(raw * eff[b]);
			}
	}
	state_write('npu-wifi-airtime.prev',
		`${now} ${int(acc[0].tx_dur)} ${int(acc[1].tx_dur)} ${int(acc[2].tx_dur)} ` +
		`${int(acc[0].rx_dur)} ${int(acc[1].rx_dur)} ${int(acc[2].rx_dur)} ` +
		sprintf('%.3f %.3f %.3f', eff[0], eff[1], eff[2]));

	const bands = [];
	for (let b = 0; b < 3; b++) {
		const a = acc[b];
		if (!a.stations && !a.active)
			continue;
		push(bands, {
			band: b,
			active: a.active,
			stations: a.stations,
			tx_packets: a.tx_packets,
			tx_retries: a.tx_retries,
			tx_failed: a.tx_failed,
			avg_phy_rate: a.phy_n ? round1(a.sum_phy / a.phy_n) : 0,
			retry_pct: ts.per[b],
			avg_signal: a.sig_n ? int(a.sum_sig / a.sig_n) : 0,
			min_signal: a.min_sig,
			tx_mbps: tx_mbps[b],
			rx_mbps: rx_mbps[b],
			air_mbps: air[b],
			hw_tx_mbps: hw_tx[b],
			hw_rx_mbps: hw_rx[b],
			air_eff: int(eff[b] * 100),
			frames_ps: frames[b],
			tx_bytes_raw: a.tx_bytes
		});
	}

	return { available: true, mlo, bands };
}

function collect_bridge_stats() {
	if (stat('/sys/class/net/br-lan')?.type != 'directory')
		return { available: false };
	return {
		available: true,
		rx_bytes: iface_stat('br-lan', 'rx_bytes'),
		rx_packets: iface_stat('br-lan', 'rx_packets'),
		rx_dropped: iface_stat('br-lan', 'rx_dropped'),
		tx_bytes: iface_stat('br-lan', 'tx_bytes'),
		tx_packets: iface_stat('br-lan', 'tx_packets'),
		tx_dropped: iface_stat('br-lan', 'tx_dropped'),
		fwd_errors: 0
	};
}

function collect_npu_bypass(ctx) {
	ctx = ctx ?? make_ctx();
	const hw_offload = hw_offload_enabled(ctx.uci);
	const ps = ctx.ppe_sum;
	const offload_bound = ps.available ? ps.bnd_total : count_hex_lines(PPE_BIND);

	const j = ctx.jitter;
	const cpu_pct = (j?.cpu_pct != null) ? num(j.cpu_pct, 0) : proc_stat_cpu_pct();

	let wan_mbps = 0;
	const dev = wan_phys_device(ctx.wan);
	if (dev) {
		const cur_tx = iface_stat(dev, 'tx_bytes');
		const now = ctx.now;
		const p = state_read('npu-wan-tx.prev');
		if (p && length(p) >= 2) {
			const prev_tx = num(p[0], 0), prev_time = num(p[1], 0);
			const elapsed = now - prev_time;
			if (elapsed > 0 && cur_tx >= prev_tx)
				wan_mbps = int((cur_tx - prev_tx) * 8 / elapsed / 1000000);
		}
		state_write('npu-wan-tx.prev', `${cur_tx} ${now}`);
	}

	let npu_active = false, path = 'cpu';
	if (hw_offload && offload_bound > 0) { npu_active = true; path = 'npu'; }
	else if (hw_offload) path = 'npu_idle';

	return {
		hw_offload_enabled: hw_offload,
		cpu_pct, wan_mbps, offload_bound, npu_active, path
	};
}

function is_cake_qdisc(kind) {
	return kind == 'cake' || kind == 'cake_mq';
}

function collect_conflict_alerts(ctx) {
	ctx = ctx ?? make_ctx();
	const hw_offload = hw_offload_enabled(ctx.uci);
	const mode = detect_device_mode(ctx.uci, ctx.wan).mode;
	const phys_dev = wan_phys_device(ctx.wan);
	const l3_dev = wan_l3_device(ctx.wan);
	const alerts = [];

	let cake_on_wan = false;
	const qdiscs = ctx.fe?.qdiscs ?? {};
	if ((phys_dev && is_cake_qdisc(qdiscs[phys_dev])) ||
	    (l3_dev && is_cake_qdisc(qdiscs[l3_dev]))) {
		cake_on_wan = true;
	} else if (!ctx.fe?.supported && read_num('/sys/module/sch_cake/refcnt', 0) > 0) {
		// Fallback when fe/stats debugfs is absent: check UCI sqm/qosify bindings
		ctx.uci.foreach('sqm', 'queue', function(s) {
			if (s.enabled == '1' && (s.interface == phys_dev || s.interface == l3_dev))
				cake_on_wan = true;
		});
		if (ctx.uci.get('qosify', 'wan', 'disabled') == '0')
			cake_on_wan = true;
	}

	const ps = ctx.ppe_sum;
	const offload_bound = ps.available ? ps.bnd_total : count_hex_lines(PPE_BIND);

	if (hw_offload && cake_on_wan && offload_bound > 0)
		push(alerts, {
			id: 'ghost_shaper', severity: 'warning', title: 'Ghost Shaper Active',
			message: 'NPU HW offload is active alongside CAKE SQM on WAN. Verify offloaded flows are not bypassing software queue management.'
		});

	if (phys_dev) {
		const rx_errors = iface_stat(phys_dev, 'rx_errors');
		const tx_errors = iface_stat(phys_dev, 'tx_errors');
		let rx_delta = 0, tx_delta = 0;
		const prev_raw = readfile(`${STATE_DIR}/npu-wan-alert-err.prev`);
		if (prev_raw) {
			const pf = split(trim(prev_raw), /\s+/);
			if (length(pf) >= 3 && pf[0] == phys_dev) {
				const prev_rx = num(pf[1], 0), prev_tx = num(pf[2], 0);
				if (rx_errors >= prev_rx) rx_delta = rx_errors - prev_rx;
				if (tx_errors >= prev_tx) tx_delta = tx_errors - prev_tx;
			}
		}
		state_write('npu-wan-alert-err.prev', `${phys_dev} ${rx_errors} ${tx_errors}`);
		if (rx_delta > 0 || tx_delta > 0) {
			const hint = is_virtual_ifname(phys_dev) ? 'Check WAN link.' : 'Check WAN cable/link.';
			push(alerts, {
				id: 'physical_bottleneck', severity: 'error', title: 'Physical Bottleneck',
				message: `Active errors on WAN (${phys_dev}): +${rx_delta} RX / +${tx_delta} TX (total ${rx_errors}/${tx_errors}). ${hint}`
			});
		}
	}

	if (hw_offload && mode == 'router' && offload_bound > 0) {
		const j = ctx.jitter;
		if (j && j.available === true && j.reachable === true) {
			const samples = num(j.samples, 0);
			const jitter = num(j.jitter, 0);
			const target = j.target || 'gateway';
			let delta = null;
			if (j.rtt_delta != null)
				delta = num(j.rtt_delta, 0);
			else if (j.avg_ping != null && j.baseline_ping != null)
				delta = num(j.avg_ping, 0) - num(j.baseline_ping, 0);
			if (delta != null && delta < 0)
				delta = 0;

			const baseline = j.baseline_ping != null ? num(j.baseline_ping, 0) : null;
			const inflated = (delta != null && samples >= 3 && delta >= 40);
			const jitter_sustained = (delta != null)
				? (samples >= 5 && jitter >= 25 && delta >= 15)
				: (samples >= 5 && jitter >= 30);

			if (inflated)
				push(alerts, {
					id: 'npu_bypass_latency', severity: 'warning', title: 'Latency Inflation Under Offload',
					message: `RTT inflated by +${sprintf('%.1f', delta)}ms` +
						(baseline != null ? ` over ${sprintf('%.1f', baseline)}ms baseline` : '') +
						` (jitter ${sprintf('%.1f', jitter)}ms to ${target}) with ${offload_bound} HW-offloaded flows.`
				});
			else if (jitter_sustained)
				push(alerts, {
					id: 'npu_bypass_latency', severity: 'warning', title: 'Latency Inflation Under Offload',
					message: `Sustained latency jitter (${sprintf('%.1f', jitter)}ms to ${target}) with ${offload_bound} HW-offloaded flows.`
				});
		}
	}

	return { alert_count: length(alerts), alerts };
}

function collect_eth_stats() {
	const ports = [];
	for (let iface in [ 'wan', 'lan1', 'lan2', 'lan3', 'lan4' ]) {
		if (stat(`/sys/class/net/${iface}`)?.type != 'directory')
			continue;
		let speed = read_num(`/sys/class/net/${iface}/speed`, 0);
		if (speed < 0) speed = 0;
		push(ports, {
			iface,
			up: (read_str(`/sys/class/net/${iface}/operstate`, 'unknown') == 'up'),
			speed,
			tx_bytes: iface_stat(iface, 'tx_bytes'),
			rx_bytes: iface_stat(iface, 'rx_bytes'),
			tx_errors: iface_stat(iface, 'tx_errors'),
			rx_errors: iface_stat(iface, 'rx_errors')
		});
	}
	return { ports };
}

// WAVE89_PARSERS_START
// Pure Wave 8/9 telemetry parsers & validators (0 I/O, 0 forks, unit-testable).

const NPU_HART_ROLES = {
	'W3H0': 'Supervisor / W3',
	'ERXD': 'Wi-Fi RXD / RRO',
	'ETXF': 'Wi-Fi TX Fast (6G+2.4G)',
	'ETX0': 'Wi-Fi RX-Only',
	'EC3L': 'TXDone + L4S/AQM',
	'ERFL': 'RX Refill',
	'ETX1': 'Wi-Fi TX1 (5G)',
	'IDLE': 'Idle',
	'OPR6': 'Telemetry / Sandbox',
	'TUNL': 'Tunnel / ACL'
};

function valid_ipv4(ip) {
	if (!ip)
		return false;
	const s = trim('' + ip);
	const m = match(s, /^([0-9]{1,3})\.([0-9]{1,3})\.([0-9]{1,3})\.([0-9]{1,3})$/);
	if (!m)
		return false;
	for (let i = 1; i <= 4; i++) {
		const oct = num(m[i], -1);
		if (oct < 0 || oct > 255)
			return false;
		if (length(m[i]) > 1 && substr(m[i], 0, 1) == '0')
			return false;
	}
	return true;
}

function parse_ndbg_text(raw) {
	if (!raw)
		return { available: false, reason: 'missing', harts: [], total_traps: 0 };
	const lines = split(raw, '\n');
	const out = {
		available: false,
		reason: '',
		layout: 0,
		size: 0,
		hart_count: 0,
		version: '',
		sram_allocs: 0,
		sram_used: 0,
		tdma_tx_full: 0,
		total_traps: 0,
		harts: []
	};
	const by_id = {};
	for (let line in lines) {
		line = trim(line);
		if (!line)
			continue;
		if (index(line, 'ndbg: not present') == 0) {
			out.reason = 'not_present';
			return out;
		}
		if (index(line, 'ndbg: invalid') == 0) {
			out.reason = 'invalid_layout';
			return out;
		}
		let m;
		if ((m = match(line, /^magic:\s+NDBG\s+\(0x[0-9a-fA-F]+\)\s+layout:\s+([0-9]+)\s+size:\s+(0x[0-9a-fA-F]+)\s+harts:\s+([0-9]+)/))) {
			out.available = true;
			out.layout = num(m[1], 0);
			out.size = hexval(m[2]);
			out.hart_count = num(m[3], 0);
		} else if ((m = match(line, /^version:\s*(.+)$/))) {
			out.version = trim(m[1]);
		} else if ((m = match(line, /^sram_allocs:\s*([0-9]+)\s+sram_used:\s*([0-9]+)\s+tdma_tx_full:\s*([0-9]+)/))) {
			out.sram_allocs = num(m[1], 0);
			out.sram_used = num(m[2], 0);
			out.tdma_tx_full = num(m[3], 0);
		} else if ((m = match(line, /^hart([0-9]+):\s+loop=([^\s]+)\s+beat=([0-9]+)\s+isr=([0-9]+)\s+mails=([0-9]+)\s+last=(0x[0-9a-fA-F]+)\s+traps=([0-9]+)\s+mcause=(0x[0-9a-fA-F]+)\s+mepc=(0x[0-9a-fA-F]+)\s+mtval=(0x[0-9a-fA-F]+)\s+ra=(0x[0-9a-fA-F]+)\s+sp=(0x[0-9a-fA-F]+)/))) {
			out.available = true;
			const hid = num(m[1], 0);
			const loop = m[2];
			const traps = num(m[7], 0);
			out.total_traps += traps;
			const h = {
				id: hid,
				loop,
				role: NPU_HART_ROLES[loop] ?? `Hart ${hid}`,
				beat: num(m[3], 0),
				isr: num(m[4], 0),
				mails: num(m[5], 0),
				last: m[6],
				traps,
				mcause: m[8],
				mepc: m[9],
				mtval: m[10],
				ra: m[11],
				sp: m[12],
				trap_unstable: false
			};
			push(out.harts, h);
			by_id[hid] = h;
		} else if ((m = match(line, /^hart([0-9]+):\s+trap snapshot unstable/))) {
			const hid = num(m[1], 0);
			if (by_id[hid])
				by_id[hid].trap_unstable = true;
		}
	}
	if (!out.available && !out.reason)
		out.reason = 'empty';
	return out;
}

function parse_selfheal_text(raw) {
	if (!raw)
		return { available: false, w3_present: false, harts: [] };
	const out = {
		available: false,
		w3_present: false,
		mib15: '0x00000000',
		mib16: '0x00000000',
		bypass_mask: 0,
		stall_mask: 0,
		w3_flags: 0,
		fw_version: 0,
		tick_ms: 0,
		wd_beat: 0,
		overrun: 0,
		host_ack_seq: 0,
		prod_seq: 0,
		host_seen: 0,
		host_dropped: 0,
		ring_posted: 0,
		ring_drop: 0,
		ring_coalesce: 0,
		q8_timeout: 0,
		harts: []
	};
	for (let line in split(raw, '\n')) {
		line = trim(line);
		if (!line)
			continue;
		let m;
		if ((m = match(line, /^mib15:\s*(0x[0-9a-fA-F]+)\s+mib16:\s*(0x[0-9a-fA-F]+)\s+bypass_mask=(0x[0-9a-fA-F]+)\s+w3_flags=(0x[0-9a-fA-F]+)\s+fw_version=([0-9]+)/))) {
			out.available = true;
			out.mib15 = m[1];
			out.mib16 = m[2];
			out.bypass_mask = hexval(m[3]);
			out.w3_flags = hexval(m[4]);
			out.fw_version = num(m[5], 0);
		} else if (index(line, 'w3: not present') == 0) {
			out.w3_present = false;
		} else if ((m = match(line, /^w3:\s+magic=0x[0-9a-fA-F]+\s+version=[0-9]+\s+size=0x[0-9a-fA-F]+\s+flags=(0x[0-9a-fA-F]+)\s+tick_ms=([0-9]+)\s+next_tick=[0-9]+\s+bypass_mask=(0x[0-9a-fA-F]+)\s+stall_mask=(0x[0-9a-fA-F]+)/))) {
			out.available = true;
			out.w3_present = true;
			out.w3_flags = hexval(m[1]);
			out.tick_ms = num(m[2], 0);
			out.bypass_mask = hexval(m[3]);
			out.stall_mask = hexval(m[4]);
		} else if ((m = match(line, /^w3:\s+wd_beat=([0-9]+)\s+overrun=([0-9]+)\s+host_ack_seq=([0-9]+)\s+prod_seq=([0-9]+)\s+host_seen=(-?[0-9]+)\s+host_dropped=(-?[0-9]+)/))) {
			out.w3_present = true;
			out.wd_beat = num(m[1], 0);
			out.overrun = num(m[2], 0);
			out.host_ack_seq = num(m[3], 0);
			out.prod_seq = num(m[4], 0);
			out.host_seen = num(m[5], 0);
			out.host_dropped = num(m[6], 0);
		} else if ((m = match(line, /^ring:\s+head=[0-9]+\s+tail=[0-9]+\s+posted=([0-9]+)\s+drop=([0-9]+)\s+coalesce=([0-9]+)\s+q8_timeout=([0-9]+)/))) {
			out.ring_posted = num(m[1], 0);
			out.ring_drop = num(m[2], 0);
			out.ring_coalesce = num(m[3], 0);
			out.q8_timeout = num(m[4], 0);
		} else if ((m = match(line, /^hart([0-9]+):\s+state=([0-9]+)\s+reason=(0x[0-9a-fA-F]+)/))) {
			const hm = { id: num(m[1], 0), state: num(m[2], 0), reason: m[3], miss: 0, bypass_seq: 0 };
			const mm = match(line, /miss=([0-9]+)/);
			if (mm) hm.miss = num(mm[1], 0);
			const bm = match(line, /bypass_seq=([0-9]+)/);
			if (bm) hm.bypass_seq = num(bm[1], 0);
			push(out.harts, hm);
		}
	}
	return out;
}

function parse_emlsr_text(raw) {
	if (!raw)
		return { available: false, slots: 0, entries: 0, armed: 0 };
	const out = { available: false, slots: 0, wcid_map: 0, entries: 0, armed: 0 };
	for (let line in split(raw, '\n')) {
		line = trim(line);
		if (!line)
			continue;
		if (index(line, 'emlsr: W3 header unavailable') == 0)
			return out;
		let m;
		if ((m = match(line, /^emlsr:\s+slots=([0-9]+)\s+wcid_map=([0-9]+)/))) {
			out.available = true;
			out.slots = num(m[1], 0);
			out.wcid_map = num(m[2], 0);
		} else if ((m = match(line, /^emlsr:\s+entries=([0-9]+)\s+armed=([0-9]+)/))) {
			out.available = true;
			out.entries = num(m[1], 0);
			out.armed = num(m[2], 0);
		}
	}
	return out;
}

function parse_telemetry_text(raw) {
	if (!raw)
		return { available: false, rx: 0, rx_bytes: 0, tx: 0, tx_bytes: 0, lost_total: 0, heartbeat: 0 };
	const out = {
		available: false,
		gen: 0,
		stable: false,
		clock_hz: 0,
		rx: 0,
		rx_bytes: 0,
		tx: 0,
		tx_bytes: 0,
		lost_total: 0,
		heartbeat: 0
	};
	for (let line in split(raw, '\n')) {
		line = trim(line);
		if (!line)
			continue;
		if (index(line, 'telemetry: not present') == 0 || index(line, 'telemetry: unavailable') == 0)
			return out;
		let m;
		if ((m = match(line, /^telemetry:\s+NTEL\s+.*gen=([0-9]+)\s+stable=([0-9]+)/))) {
			out.available = true;
			out.gen = num(m[1], 0);
			out.stable = (num(m[2], 0) == 1);
		} else if ((m = match(line, /^clock_hz:\s*([0-9]+)/))) {
			out.clock_hz = num(m[1], 0);
		} else if ((m = match(line, /^packets:\s+rx=([0-9]+)\s+rx_bytes=([0-9]+)\s+tx=([0-9]+)\s+tx_bytes=([0-9]+)/))) {
			out.available = true;
			out.rx = num(m[1], 0);
			out.rx_bytes = num(m[2], 0);
			out.tx = num(m[3], 0);
			out.tx_bytes = num(m[4], 0);
		} else if ((m = match(line, /^rings:\s+lost_total=([0-9]+)\s+heartbeat=([0-9]+)/))) {
			out.lost_total = num(m[1], 0);
			out.heartbeat = num(m[2], 0);
		}
	}
	return out;
}

function parse_ai_qos_status(data, now, mtime, stopped, dry_run) {
	let state = 'not_running';
	const age_sec = (mtime > 0 && now >= mtime) ? (now - mtime) : -1;
	if (stopped) {
		state = 'stopped';
	} else if (data) {
		if (age_sec > 10)
			state = 'stale';
		else if (dry_run)
			state = 'dry_run';
		else
			state = 'running';
	}
	const isolated_list = [];
	if (data && data.isolated) {
		let lim = 0;
		for (let item in data.isolated) {
			if (lim >= 16)
				break;
			push(isolated_list, {
				chan: num(item?.chan, 0),
				ip: '' + (item?.ip ?? '')
			});
			lim++;
		}
	}
	const bm = data?.bpf_metrics ?? {};
	return {
		available: data != null,
		state,
		age_sec,
		tick: num(data?.tick, 0),
		active_hosts: num(data?.active_hosts, 0),
		isolated_hosts: num(data?.isolated_hosts, 0),
		isolated: isolated_list,
		ppe_reweights: num(data?.ppe_reweights, 0),
		ppe_migrations: num(data?.ppe_migrations, 0),
		qdma_updates: num(data?.qdma_updates, 0),
		mib13: '' + (data?.mib13 ?? '0x00000000'),
		aqm_congested: data?.aqm_congested === true,
		fe_drops: num(data?.fe_drops, 0),
		bpf_metrics: {
			pkts_seen: num(bm.pkts_seen, 0),
			classified: num(bm.classified, 0),
			dscp_rewrites: num(bm.dscp_rewrites, 0),
			gated_held: num(bm.gated_held, 0),
			failopen_bypass: num(bm.failopen_bypass, 0),
			rb_emitted: num(bm.rb_emitted, 0),
			rb_drops: num(bm.rb_drops, 0)
		}
	};
}

function parse_soe_state_text(raw) {
	const out = {
		tunnel_active: false,
		dev: '',
		local: '',
		remote: '',
		spi_out: '',
		spi_in: ''
	};
	if (!raw)
		return out;
	for (let line in split(raw, '\n')) {
		const m = match(trim(line), /^([A-Z0-9_]+)=(.+)$/);
		if (!m)
			continue;
		const k = m[1], v = trim(m[2]);
		if (k == 'DEV') out.dev = v;
		else if (k == 'LOCAL') out.local = v;
		else if (k == 'REMOTE') out.remote = v;
		else if (k == 'SPI_OUT') out.spi_out = v;
		else if (k == 'SPI_IN') out.spi_in = v;
	}
	if (out.dev != '' && (out.spi_out != '' || out.spi_in != ''))
		out.tunnel_active = true;
	return out;
}

function parse_xfrm_stat_text(raw) {
	const out = {
		available: false,
		in_errors: 0,
		out_errors: 0,
		in_no_states: 0,
		out_no_states: 0,
		in_state_seq_err: 0,
		out_state_seq_err: 0,
		total_errors: 0
	};
	if (!raw)
		return out;
	for (let line in split(raw, '\n')) {
		const m = match(trim(line), /^(Xfrm[A-Za-z0-9]+)\s+([0-9]+)$/);
		if (!m)
			continue;
		out.available = true;
		const k = m[1], v = num(m[2], 0);
		out.total_errors += v;
		if (k == 'XfrmInError') out.in_errors = v;
		else if (k == 'XfrmOutError') out.out_errors = v;
		else if (k == 'XfrmInNoStates') out.in_no_states = v;
		else if (k == 'XfrmOutNoStates') out.out_no_states = v;
		else if (k == 'XfrmInStateSeqError') out.in_state_seq_err = v;
		else if (k == 'XfrmOutStateSeqError') out.out_state_seq_err = v;
	}
	return out;
}
// WAVE89_PARSERS_END

function collect_npu_harts(ctx) {
	const ndbg = parse_ndbg_text(readfile_bounded(NPU_NDBG, 16384));
	const selfheal = parse_selfheal_text(readfile_bounded(NPU_SELFHEAL, 16384));
	const emlsr = parse_emlsr_text(readfile_bounded(NPU_EMLSR, 8192));
	const telemetry = parse_telemetry_text(readfile_bounded(NPU_TELEMETRY, 16384));
	return {
		available: ndbg.available || selfheal.available || telemetry.available,
		ndbg,
		selfheal,
		emlsr,
		telemetry
	};
}

function collect_ai_qos(ctx) {
	ctx = ctx ?? make_ctx();
	const uci = ctx.uci;
	const cfg = {
		enabled: uci.get('xr-ai-qos', 'main', 'enabled') == '1',
		mode: uci.get('xr-ai-qos', 'main', 'mode') ?? 'fused',
		dry_run: uci.get('xr-ai-qos', 'main', 'dry_run') == '1',
		wan_dev: uci.get('xr-ai-qos', 'main', 'wan_dev') ?? 'wan',
		wan_up_mbit: num(uci.get('xr-ai-qos', 'main', 'wan_up_mbit'), 0),
		wan_down_mbit: num(uci.get('xr-ai-qos', 'main', 'wan_down_mbit'), 0),
		ai_qos_gate: uci.get('xr-ai-qos', 'main', 'ai_qos_gate') == '1',
		ppe_genl: uci.get('xr-ai-qos', 'main', 'ppe_genl') == '1',
		qdma_shaping: uci.get('xr-ai-qos', 'main', 'qdma_shaping') == '1',
		npu_aqm_dynamic: uci.get('xr-ai-qos', 'main', 'npu_aqm_dynamic') == '1'
	};

	const stopped = (stat(AI_QOS_STOPPED) != null);
	const st = stat(AI_QOS_STATUS);
	let parsed = null;
	if (st?.type == 'file') {
		const raw = readfile_bounded(AI_QOS_STATUS, 16384);
		if (raw) {
			try { parsed = json(raw); } catch (e) { parsed = null; }
		}
	}
	const runtime = parse_ai_qos_status(parsed, ctx.now, st?.mtime ?? 0, stopped, cfg.dry_run);
	const ps = ctx.ppe_sum;
	const ppe_genl = {
		available: ps.available === true,
		reweight_ok: ps.reweight_ok ?? 0,
		reweight_pending_ok: ps.reweight_pending_ok ?? 0,
		reweight_miss: ps.reweight_miss ?? 0,
		reweight_err: ps.reweight_err ?? 0,
		migrate_host_ok: ps.migrate_host_ok ?? 0,
		migrate_host_skipped: ps.migrate_host_skipped ?? 0,
		ppe_bind_rate: readfile_bounded(`${AIROHA_ETH_PARAMS}/ppe_bind_rate`, 64) != null
			? read_num(`${AIROHA_ETH_PARAMS}/ppe_bind_rate`, 0) : null,
		ppe_bnd_age_tcp: readfile_bounded(`${AIROHA_ETH_PARAMS}/ppe_bnd_age_tcp`, 64) != null
			? read_num(`${AIROHA_ETH_PARAMS}/ppe_bnd_age_tcp`, 0) : null,
		ppe_bnd_age_udp: readfile_bounded(`${AIROHA_ETH_PARAMS}/ppe_bnd_age_udp`, 64) != null
			? read_num(`${AIROHA_ETH_PARAMS}/ppe_bnd_age_udp`, 0) : null
	};

	return { config: cfg, runtime, ppe_genl };
}

function collect_soe_ipsec(ctx) {
	const soe_devs = glob('/sys/bus/platform/devices/*soe*') ?? [];
	const hw_present = (length(soe_devs) > 0) || (length(glob('/sys/firmware/devicetree/base/soc/soe*') ?? []) > 0);
	const st = parse_soe_state_text(readfile_bounded(SOE_STATE_FILE, 4096));
	const xfrm = parse_xfrm_stat_text(readfile_bounded(XFRM_STAT, 8192));
	return {
		available: hw_present || st.tunnel_active || xfrm.available,
		hw_present,
		tunnel_active: st.tunnel_active,
		dev: st.dev,
		local: st.local,
		remote: st.remote,
		spi_out: st.spi_out,
		spi_in: st.spi_in,
		xfrm_stats: xfrm
	};
}

function ensure_ap_backup_dir() {
	let st = lstat(AP_BACKUP_DIR);
	if (st?.type == 'directory') {
		if (st.uid != null && st.uid != 0)
			return false;
		chmod(AP_BACKUP_DIR, 0700);
		return true;
	}
	if (st != null)
		return false;
	mkdir(AP_BACKUP_DIR, 0700);
	st = lstat(AP_BACKUP_DIR);
	if (st?.type != 'directory' || (st.uid != null && st.uid != 0))
		return false;
	chmod(AP_BACKUP_DIR, 0700);
	return true;
}

function write_json_atomic(path, obj, mode) {
	const tmp = `${path}.tmp`;
	if (lstat(tmp)?.type == 'symlink' || lstat(path)?.type == 'symlink')
		return false;
	const f = open(tmp, 'w');
	if (!f)
		return false;
	f.write(sprintf('%J', obj));
	f.close();
	chmod(tmp, mode ?? 0600);
	if (!rename(tmp, path)) {
		unlink(tmp);
		return false;
	}
	return true;
}

function read_json_file(path, max_bytes) {
	const raw = readfile_bounded(path, max_bytes ?? 16384);
	if (!raw)
		return null;
	try { return json(raw); } catch (e) { return null; }
}

function find_br_lan_section(uci) {
	let found = null;
	uci.foreach('network', 'device', function(s) {
		if (s.name == 'br-lan' && !found)
			found = s['.name'];
	});
	return found;
}

function restore_ap_backup_now() {
	const bak = read_json_file(AP_BACKUP_FILE, 16384);
	if (!bak)
		return { error: 'no router-mode backup found' };
	const uci = cursor();
	const lan = bak.lan ?? {};
	for (let k in [ 'proto', 'ipaddr', 'netmask', 'gateway', 'dns' ]) {
		if (lan[k] != null && lan[k] != '')
			uci.set('network', 'lan', k, lan[k]);
		else
			uci.delete('network', 'lan', k);
	}
	if (bak.wan_disabled != null)
		uci.set('network', 'wan', 'disabled', bak.wan_disabled);
	else
		uci.delete('network', 'wan', 'disabled');

	if (bak.wan6_present === true) {
		if (bak.wan6_disabled != null)
			uci.set('network', 'wan6', 'disabled', bak.wan6_disabled);
		else
			uci.delete('network', 'wan6', 'disabled');
	}

	const br_sec = find_br_lan_section(uci);
	if (br_sec && bak.br_lan_ports)
		uci.set('network', br_sec, 'ports', bak.br_lan_ports);

	const dhcp_lan = bak.dhcp_lan ?? {};
	for (let k in [ 'ignore', 'dhcpv6', 'ra' ]) {
		if (dhcp_lan[k] != null && dhcp_lan[k] != '')
			uci.set('dhcp', 'lan', k, dhcp_lan[k]);
		else
			uci.delete('dhcp', 'lan', k);
	}

	if (!uci.commit('network') || !uci.commit('dhcp'))
		return { error: 'failed to commit restored UCI config' };

	cancel_ap_rollback_timer();
	unlink(AP_PENDING_FILE);
	unlink(AP_LOCK_FILE);
	snapshot_cache_val = null;
	ubus_call('service', 'event', { type: 'config.change', data: { package: 'network' } });
	ubus_call('service', 'event', { type: 'config.change', data: { package: 'dhcp' } });
	return { result: 'reverted', target_mode: 'router' };
}

function schedule_ap_rollback_timer(delay_sec) {
	cancel_ap_rollback_timer();
	if (!uloop_mod || !uloop_mod.timer)
		return false;
	const ms = (delay_sec > 0 ? delay_sec : AP_ROLLBACK_SEC) * 1000;
	ap_rollback_timer = uloop_mod.timer(ms, function() {
		ap_rollback_timer = null;
		const pend = read_json_file(AP_PENDING_FILE, 4096);
		if (pend)
			restore_ap_backup_now();
	});
	return ap_rollback_timer != null;
}

function resolve_wan_merge_port(wan_dev) {
	const raw = trim('' + (wan_dev ?? ''));
	if (!raw)
		return 'wan';
	const dot = index(raw, '.');
	const base = (dot > 0) ? substr(raw, 0, dot) : raw;
	return valid_ifname(base) ? base : null;
}

function check_pending_ap_rollback(now) {
	const pend = read_json_file(AP_PENDING_FILE, 4096);
	if (!pend)
		return null;
	if (pend.deadline_ts && now > pend.deadline_ts) {
		restore_ap_backup_now();
		return null;
	}
	return {
		target_mode: pend.target_mode ?? '',
		target_ip: pend.target_ip ?? '',
		deadline_ts: num(pend.deadline_ts, 0),
		remaining_sec: (pend.deadline_ts && pend.deadline_ts > now) ? (pend.deadline_ts - now) : 0
	};
}

function collect_ap_mode_state(ctx) {
	ctx = ctx ?? make_ctx();
	const uci = ctx.uci;
	const pending = check_pending_ap_rollback(ctx.now);
	const dm = detect_device_mode(uci, ctx.wan);
	const br_sec = find_br_lan_section(uci);
	const br_ports = br_sec ? (uci.get('network', br_sec, 'ports') ?? []) : [];
	const wan_proto = uci.get('network', 'wan', 'proto') ?? '';
	const wan_dev = uci.get('network', 'wan', 'device') ?? '';
	const wan_disabled = uci.get('network', 'wan', 'disabled') == '1';

	const warnings = [];
	if (wan_proto == 'pppoe')
		push(warnings, 'pppoe_wan');
	if (index(wan_dev, '.') >= 0)
		push(warnings, 'vlan_wan');
	let wan_iface_cnt = 0;
	uci.foreach('network', 'interface', function(s) {
		if (match(s['.name'] ?? '', /^wan/))
			wan_iface_cnt++;
	});
	if (wan_iface_cnt > 2)
		push(warnings, 'multi_wan');

	return {
		current_mode: dm.mode,
		reason: dm.reason,
		lan_proto: uci.get('network', 'lan', 'proto') ?? 'static',
		lan_ipaddr: uci.get('network', 'lan', 'ipaddr') ?? '',
		lan_netmask: uci.get('network', 'lan', 'netmask') ?? '255.255.255.0',
		lan_gateway: uci.get('network', 'lan', 'gateway') ?? '',
		lan_dns: uci.get('network', 'lan', 'dns') ?? '',
		dhcp_lan_ignore: uci.get('dhcp', 'lan', 'ignore') == '1',
		wan_disabled,
		wan_proto,
		br_lan_ports: br_ports,
		backup_exists: (stat(AP_BACKUP_FILE)?.type == 'file'),
		pending,
		warnings
	};
}

function apply_ap_mode(args) {
	const target_mode = trim('' + (args?.target_mode ?? ''));
	if (target_mode != 'ap' && target_mode != 'router')
		return { error: 'target_mode must be ap or router' };

	if (!ensure_state_dir())
		return { error: 'cannot initialize runtime state directory' };

	const now = time();
	const lock_st = stat(AP_LOCK_FILE);
	if (lock_st && (now - (lock_st.mtime ?? 0)) < 120)
		return { error: 'another mode switch is already in progress' };

	if (target_mode == 'router')
		return restore_ap_backup_now();

	const lan_proto = trim('' + (args?.lan_proto ?? 'static'));
	if (lan_proto != 'static' && lan_proto != 'dhcp')
		return { error: 'lan_proto must be static or dhcp' };

	const ipaddr = trim('' + (args?.ipaddr ?? ''));
	const netmask = trim('' + (args?.netmask ?? '255.255.255.0'));
	const gateway = trim('' + (args?.gateway ?? ''));
	const dns = trim('' + (args?.dns ?? ''));
	const merge_wan = (num(args?.merge_wan, 0) == 1);

	if (lan_proto == 'static') {
		if (!valid_ipv4(ipaddr))
			return { error: 'invalid static IPv4 address' };
		if (!valid_ipv4(netmask))
			return { error: 'invalid IPv4 netmask' };
		if (gateway != '' && !valid_ipv4(gateway))
			return { error: 'invalid gateway IPv4 address' };
		if (dns != '' && !valid_ipv4(dns))
			return { error: 'invalid DNS IPv4 address' };
	}

	if (!ensure_ap_backup_dir())
		return { error: 'cannot initialize backup directory' };

	const uci = cursor();
	const br_sec = find_br_lan_section(uci);
	const cur_ports = br_sec ? (uci.get('network', br_sec, 'ports') ?? []) : [];
	const wan_dev_cfg = uci.get('network', 'wan', 'device') ?? 'wan';
	const merge_port = merge_wan ? resolve_wan_merge_port(wan_dev_cfg) : null;
	const wan6_present = (uci.get('network', 'wan6') != null);

	const backup = {
		saved_at: now,
		lan: {
			proto: uci.get('network', 'lan', 'proto') ?? 'static',
			ipaddr: uci.get('network', 'lan', 'ipaddr') ?? '',
			netmask: uci.get('network', 'lan', 'netmask') ?? '255.255.255.0',
			gateway: uci.get('network', 'lan', 'gateway') ?? '',
			dns: uci.get('network', 'lan', 'dns') ?? ''
		},
		wan_disabled: uci.get('network', 'wan', 'disabled'),
		wan6_present,
		wan6_disabled: wan6_present ? uci.get('network', 'wan6', 'disabled') : null,
		br_lan_ports: cur_ports,
		merged_wan_port: merge_port ?? '',
		dhcp_lan: {
			ignore: uci.get('dhcp', 'lan', 'ignore'),
			dhcpv6: uci.get('dhcp', 'lan', 'dhcpv6'),
			ra: uci.get('dhcp', 'lan', 'ra')
		}
	};
	if (!write_json_atomic(AP_BACKUP_FILE, backup, 0600))
		return { error: 'failed to write router-mode backup' };

	write_json_atomic(AP_LOCK_FILE, { pid_ts: now }, 0600);

	uci.set('dhcp', 'lan', 'ignore', '1');
	uci.set('dhcp', 'lan', 'dhcpv6', 'disabled');
	uci.set('dhcp', 'lan', 'ra', 'disabled');

	uci.set('network', 'lan', 'proto', lan_proto);
	if (lan_proto == 'static') {
		uci.set('network', 'lan', 'ipaddr', ipaddr);
		uci.set('network', 'lan', 'netmask', netmask);
		if (gateway != '') uci.set('network', 'lan', 'gateway', gateway);
		else uci.delete('network', 'lan', 'gateway');
		if (dns != '') uci.set('network', 'lan', 'dns', dns);
		else uci.delete('network', 'lan', 'dns');
	} else {
		uci.delete('network', 'lan', 'ipaddr');
		uci.delete('network', 'lan', 'netmask');
		uci.delete('network', 'lan', 'gateway');
		uci.delete('network', 'lan', 'dns');
	}

	uci.set('network', 'wan', 'disabled', '1');
	if (wan6_present)
		uci.set('network', 'wan6', 'disabled', '1');
	if (merge_wan && br_sec && merge_port) {
		const new_ports = [];
		let has_port = false;
		for (let p in cur_ports) {
			push(new_ports, p);
			if (p == merge_port) has_port = true;
		}
		if (!has_port) push(new_ports, merge_port);
		uci.set('network', br_sec, 'ports', new_ports);
	}

	if (!uci.commit('network') || !uci.commit('dhcp')) {
		unlink(AP_LOCK_FILE);
		return { error: 'failed to commit Pure AP UCI config' };
	}

	const pending = {
		target_mode: 'ap',
		target_ip: (lan_proto == 'static') ? ipaddr : '',
		deadline_ts: now + AP_ROLLBACK_SEC,
		backup_file: AP_BACKUP_FILE
	};
	write_json_atomic(AP_PENDING_FILE, pending, 0600);
	const server_timer_armed = schedule_ap_rollback_timer(AP_ROLLBACK_SEC);
	snapshot_cache_val = null;
	ubus_call('service', 'event', { type: 'config.change', data: { package: 'network' } });
	ubus_call('service', 'event', { type: 'config.change', data: { package: 'dhcp' } });

	return {
		result: 'pending_confirm',
		target_mode: 'ap',
		target_ip: pending.target_ip,
		rollback_sec: AP_ROLLBACK_SEC,
		server_timer_armed,
		merged_wan_port: merge_port ?? '',
		backup_saved: true
	};
}

function confirm_ap_mode() {
	cancel_ap_rollback_timer();
	unlink(AP_PENDING_FILE);
	unlink(AP_LOCK_FILE);
	snapshot_cache_val = null;
	return { result: 'confirmed' };
}

function revert_ap_mode() {
	return restore_ap_backup_now();
}

function read_u64_or_null(path) {
	const raw = readfile(path);
	if (raw == null)
		return null;
	const s = trim(raw);
	if (!length(s) || !match(s, /^[0-9]+$/))
		return null;
	return int(s);
}

function read_u64_or_max_null(path) {
	const raw = readfile(path);
	if (raw == null)
		return null;
	const s = trim(raw);
	if (!length(s) || s == 'max' || !match(s, /^[0-9]+$/))
		return null;
	return int(s);
}

function read_cpuset_or_null(path) {
	const raw = readfile(path);
	if (raw == null)
		return null;
	const s = trim(raw);
	return length(s) ? s : null;
}

function read_cpu_max_or_null(path) {
	const raw = readfile(path);
	if (raw == null)
		return null;
	const s = trim(raw);
	if (!length(s))
		return null;
	const parts = split(s, /\s+/);
	if (!length(parts) || parts[0] == 'max')
		return null;
	return (length(parts) >= 2) ? `${parts[0]} ${parts[1]}` : parts[0];
}

function read_oom_kill_or_null(path) {
	const raw = readfile(path);
	if (raw == null)
		return null;
	for (let line in split(raw, '\n')) {
		const m = match(trim(line), /^oom_kill\s+([0-9]+)$/);
		if (m)
			return int(m[1]);
	}
	return null;
}

function read_slice_status(rel) {
	const base = `/sys/fs/cgroup/${rel}`;
	return {
		mem_current_b: read_u64_or_null(`${base}/memory.current`),
		mem_high_b: read_u64_or_max_null(`${base}/memory.high`),
		mem_max_b: read_u64_or_max_null(`${base}/memory.max`),
		oom_kill: read_oom_kill_or_null(`${base}/memory.events`),
		cpuset_cpus: read_cpuset_or_null(`${base}/cpuset.cpus`),
		cpu_max: read_cpu_max_or_null(`${base}/cpu.max`),
		cpu_weight: read_u64_or_null(`${base}/cpu.weight`),
		pids_current: read_u64_or_null(`${base}/pids.current`),
		pids_max: read_u64_or_max_null(`${base}/pids.max`)
	};
}

function read_meminfo_overview() {
	const out = {
		mem_total_kib: null,
		mem_available_kib: null,
		shmem_kib: null,
		s_unreclaim_kib: null,
		swap_total_kib: null
	};
	const raw = readfile('/proc/meminfo');
	if (!raw)
		return out;
	const keymap = {
		MemTotal: 'mem_total_kib',
		MemAvailable: 'mem_available_kib',
		Shmem: 'shmem_kib',
		SUnreclaim: 's_unreclaim_kib',
		SwapTotal: 'swap_total_kib'
	};
	for (let line in split(raw, '\n')) {
		const m = match(line, /^([A-Za-z0-9_()]+):\s*([0-9]+)/);
		if (!m)
			continue;
		const dst = keymap[m[1]];
		if (dst)
			out[dst] = int(m[2]);
	}
	return out;
}

function parse_uci_bool_val(v) {
	if (v == null)
		return false;
	const s = lc(trim('' + v));
	return (s == '1' || s == 'true' || s == 'yes' || s == 'on');
}

function parse_fw4_hex_mark(v) {
	if (v == null)
		return null;
	const s = trim('' + v);
	if (!match(s, /^0x[0-9a-fA-F]{1,8}$/))
		return null;
	return hexval(s);
}

function read_gates_overview() {
	const DEFAULT_DAE_MARK = 0x40000000;
	const DEFAULT_DAE_HEX = '0x40000000';
	const AI_QOS_MARK = 0x20000000;
	const AI_QOS_HEX = '0x20000000';
	const DAE_RESERVED_MARK_BITS = 0x20000000 | 0x80000000;

	// Fresh cursor each call so live UCI changes are never stale.
	const fw_cur = cursor();
	fw_cur.load('firewall');
	let fw_defaults = {};
	fw_cur.foreach('firewall', 'defaults', function(s) {
		fw_defaults = s;
		return false;
	});

	// Mirror fw4.uc ai_qos_gate_enabled(): iterate all `global` sections and
	// activate auto-gate if ANY single section strictly has enabled === '1'
	// && ai_qos_gate === '1'. Report the matching active section's flags, or
	// else the first `global` section so split sections never appear both true
	// while auto-gate is inactive.
	const ai_cur = cursor();
	ai_cur.load('xr-ai-qos');
	let ai_first = null;
	let ai_active_sec = null;
	ai_cur.foreach('xr-ai-qos', 'global', function(s) {
		if (ai_first == null)
			ai_first = s;
		if (s.enabled === '1' && s.ai_qos_gate === '1') {
			ai_active_sec = s;
			return false;
		}
	});
	const ai_global = ai_active_sec ?? ai_first ?? {};

	const flow_offloading = parse_uci_bool_val(fw_defaults.flow_offloading);
	const flow_offloading_hw = parse_uci_bool_val(fw_defaults.flow_offloading_hw);
	const bridge_flow_offloading = parse_uci_bool_val(fw_defaults.bridge_flow_offloading);
	const dae_guard = parse_uci_bool_val(fw_defaults.dae_guard);
	const dae_l2_intercept = parse_uci_bool_val(fw_defaults.dae_l2_intercept);
	const ai_qos_gate_opt = parse_uci_bool_val(fw_defaults.ai_qos_gate);

	const xr_ai_qos_enabled = (ai_global.enabled === '1');
	const xr_ai_qos_gate = (ai_global.ai_qos_gate === '1');
	const xr_ai_qos_auto_gate = (ai_active_sec != null);

	const flow_cls_state_present = (stat('/var/run/xr1710g-flow-cls.state') != null);
	const xr_aiqos_cfg_pinned = (stat('/sys/fs/bpf/tc/globals/xr_aiqos_cfg') != null);
	const ai_qos_status_present = (stat('/var/run/xr-ai-qos/status.json') != null);

	let nmask = parse_fw4_hex_mark(fw_defaults.dae_offload_mask);
	if (nmask == null) nmask = DEFAULT_DAE_MARK;
	let nmark = parse_fw4_hex_mark(fw_defaults.dae_offload_mark);
	if (nmark == null) nmark = DEFAULT_DAE_MARK;
	if (nmask == 0 || (nmark & (0xffffffff ^ nmask)) != 0 ||
	    (nmask & DAE_RESERVED_MARK_BITS) != 0 || (nmark & DAE_RESERVED_MARK_BITS) != 0) {
		nmask = DEFAULT_DAE_MARK;
		nmark = DEFAULT_DAE_MARK;
	}

	const raw_mask = (type(fw_defaults.dae_offload_mask) == 'string' && length(trim(fw_defaults.dae_offload_mask)))
		? trim(fw_defaults.dae_offload_mask) : DEFAULT_DAE_HEX;
	const raw_mark = (type(fw_defaults.dae_offload_mark) == 'string' && length(trim(fw_defaults.dae_offload_mark)))
		? trim(fw_defaults.dae_offload_mark) : DEFAULT_DAE_HEX;

	const dae_offload_mask = dae_guard ? sprintf('0x%x', nmask) : raw_mask;
	const dae_offload_mark = dae_guard ? sprintf('0x%x', nmark) : raw_mark;

	// Mirror Round 3 fw4.uc ai_qos_gate_enabled() and flow_offload_gate():
	// both explicit ai_qos_gate and xr-ai-qos auto-gate require the TC-BPF
	// classifier state file and pinned xr_aiqos_cfg map, else fail-open.
	const ai_active = flow_cls_state_present &&
		xr_aiqos_cfg_pinned &&
		(ai_qos_gate_opt || xr_ai_qos_auto_gate);

	let effective_mode = 'unconditional';
	let effective_mark = null;
	let effective_mask = null;
	let dae_ct_mask = null;
	let dae_ct_mark = null;
	let ai_mask = null;
	let ai_mark = null;
	let soe_exempt = false;

	if (dae_guard && ai_active) {
		const cmask = nmask | AI_QOS_MARK;
		const cmark = nmark | AI_QOS_MARK;
		effective_mode = 'combined';
		effective_mark = sprintf('0x%x', cmark);
		effective_mask = sprintf('0x%x', cmask);
		dae_ct_mask = sprintf('0x%x', nmask);
		dae_ct_mark = sprintf('0x%x', nmark);
		ai_mask = AI_QOS_HEX;
		ai_mark = AI_QOS_HEX;
		soe_exempt = true;
	} else if (dae_guard) {
		effective_mode = 'dae_only';
		effective_mark = sprintf('0x%x', nmark);
		effective_mask = sprintf('0x%x', nmask);
		dae_ct_mask = sprintf('0x%x', nmask);
		dae_ct_mark = sprintf('0x%x', nmark);
		soe_exempt = true;
	} else if (ai_active) {
		effective_mode = 'ai_only';
		effective_mark = AI_QOS_HEX;
		effective_mask = AI_QOS_HEX;
		ai_mask = AI_QOS_HEX;
		ai_mark = AI_QOS_HEX;
		soe_exempt = true;
	}

	return {
		flow_offloading,
		flow_offloading_hw,
		bridge_flow_offloading,
		dae_guard,
		dae_l2_intercept,
		dae_offload_mark,
		dae_offload_mask,
		ai_qos_gate_opt,
		xr_ai_qos_enabled,
		xr_ai_qos_gate,
		flow_cls_state_present,
		xr_aiqos_cfg_pinned,
		ai_qos_status_present,
		effective_mode,
		effective_mark,
		effective_mask,
		dae_ct_mask,
		dae_ct_mark,
		ai_mask,
		ai_mark,
		soe_exempt
	};
}

function read_ppe_summary_raw() {
	const raw = readfile(PPE_SUMMARY);
	if (raw == null)
		return null;
	const out = {};
	for (let line in split(raw, '\n')) {
		const idx = index(line, ':');
		if (idx < 0)
			continue;
		const k = trim(substr(line, 0, idx));
		const v = trim(substr(line, idx + 1));
		if (!length(k) || !length(v))
			continue;
		out[k] = match(v, /^[0-9]+$/) ? int(v) : v;
	}
	return out;
}

function read_legacy_netfilter() {
	const br_netfilter = (stat('/sys/module/br_netfilter') != null);
	const ip_tables = (stat('/sys/module/ip_tables') != null) ||
		(stat('/proc/net/ip_tables_names') != null) ||
		(stat('/proc/net/ip_tables_matches') != null);

	let ebtables = false;
	let ip_set = false;
	const mods = readfile('/proc/modules');
	if (mods) {
		for (let line in split(mods, '\n')) {
			const name = split(trim(line), /\s+/)[0];
			if (!name)
				continue;
			if (index(name, 'ebtable_') == 0)
				ebtables = true;
			if (name == 'ip_set')
				ip_set = true;
		}
	}

	return {
		br_netfilter,
		ip_tables,
		ebtables,
		ip_set
	};
}

function collect_plugin_overview() {
	const slices = {
		'ctl': read_slice_status('ctl.slice'),
		'obs': read_slice_status('obs.slice'),
		'wifi-ctl': read_slice_status('wifi-ctl.slice'),
		'sys-ctl': read_slice_status('sys-ctl.slice'),
		'app': read_slice_status('app.slice'),
		'app/proxy': read_slice_status('app.slice/proxy.slice'),
		'app/vpn': read_slice_status('app.slice/vpn.slice'),
		'app/dns': read_slice_status('app.slice/dns.slice')
	};
	const fe = fe_stats_snapshot();
	return {
		schema_version: 1,
		slices,
		meminfo: read_meminfo_overview(),
		gates: read_gates_overview(),
		ppe_summary: read_ppe_summary_raw(),
		legacy_netfilter: read_legacy_netfilter(),
		root_qdiscs: fe.qdiscs ?? {}
	};
}

// 1-second in-memory snapshot cache to coalesce burst/multi-tab UI polls.
let snapshot_cache_ts = 0;
let snapshot_cache_val = null;

function collect_snapshot() {
	const now = time();
	if (snapshot_cache_val != null && now == snapshot_cache_ts)
		return snapshot_cache_val;

	const ctx = make_ctx();
	const ppe = collect_ppe_entries(ctx);
	const snap = {
		status: collect_status(ctx),
		ppe,
		token_info: collect_token_info(ctx),
		frame_engine: collect_frame_engine(ctx),
		device_mode: collect_device_mode(ctx),
		npu_bypass: collect_npu_bypass(ctx),
		wan_health: collect_wan_health(ctx),
		jitter: collect_jitter_result(ctx),
		conflict_alerts: collect_conflict_alerts(ctx),
		wifi_stats: collect_wifi_stats(ctx, ppe),
		bridge_stats: collect_bridge_stats(),
		flow_offload: collect_flow_offload(ctx),
		eth_stats: collect_eth_stats(),
		npu_harts: collect_npu_harts(ctx),
		ai_qos: collect_ai_qos(ctx),
		soe_ipsec: collect_soe_ipsec(ctx),
		ap_mode: collect_ap_mode_state(ctx)
	};

	snapshot_cache_ts = ctx.now;
	snapshot_cache_val = snap;
	return snap;
}

const methods = {
	getSnapshot: {
		call: function() {
			return collect_snapshot();
		}
	},

	getStatus: {
		call: function() {
			return collect_status(null);
		}
	},

	getPpeEntries: {
		call: function() {
			return collect_ppe_entries(null);
		}
	},

	getTokenInfo: {
		call: function() {
			return collect_token_info(null);
		}
	},

	getFrameEngine: {
		call: function() {
			return collect_frame_engine(null);
		}
	},

	getFlowOffload: {
		call: function() {
			return collect_flow_offload(null);
		}
	},

	setFlowOffload: {
		args: { enabled: 0 },
		call: function(req) {
			let enabled = req.args?.enabled;
			enabled = (enabled == null) ? 0 : +enabled;
			if (enabled != 0 && enabled != 1)
				return { error: 'enabled must be 0 or 1' };
			const uci = cursor();
			if (enabled == 1) {
				uci.set('firewall', '@defaults[0]', 'flow_offloading', '1');
				uci.set('firewall', '@defaults[0]', 'flow_offloading_hw', '1');
			} else {
				uci.delete('firewall', '@defaults[0]', 'flow_offloading');
				uci.delete('firewall', '@defaults[0]', 'flow_offloading_hw');
			}
			if (!uci.commit('firewall'))
				return { error: 'failed to commit firewall config' };
			snapshot_cache_val = null;
			ubus_call('service', 'event', { type: 'config.change', data: { package: 'firewall' } });
			return { result: 'ok', enabled };
		}
	},

	getDeviceMode: {
		call: function() {
			return collect_device_mode(null);
		}
	},

	getWanHealth: {
		call: function() {
			return collect_wan_health(null);
		}
	},

	getJitterResult: {
		call: function() {
			return collect_jitter_result(null);
		}
	},

	getWifiStats: {
		call: function() {
			return collect_wifi_stats(null, null);
		}
	},

	getBridgeStats: {
		call: function() {
			return collect_bridge_stats();
		}
	},

	getNpuBypass: {
		call: function() {
			return collect_npu_bypass(null);
		}
	},

	getConflictAlerts: {
		call: function() {
			return collect_conflict_alerts(null);
		}
	},

	getEthStats: {
		call: function() {
			return collect_eth_stats();
		}
	},

	getNpuHarts: {
		call: function() {
			return collect_npu_harts(null);
		}
	},

	getAiQos: {
		call: function() {
			return collect_ai_qos(null);
		}
	},

	getSoeIpsec: {
		call: function() {
			return collect_soe_ipsec(null);
		}
	},

	getApModeState: {
		call: function() {
			return collect_ap_mode_state(null);
		}
	},

	applyApMode: {
		args: {
			target_mode: 'ap',
			lan_proto: 'static',
			ipaddr: '',
			netmask: '255.255.255.0',
			gateway: '',
			dns: '',
			merge_wan: 0
		},
		call: function(req) {
			return apply_ap_mode(req.args ?? {});
		}
	},

	confirmApMode: {
		call: function() {
			return confirm_ap_mode();
		}
	},

	revertApMode: {
		call: function() {
			return revert_ap_mode();
		}
	},

	getPluginOverview: {
		call: function() {
			return collect_plugin_overview();
		}
	}
};

return { 'luci.airoha_flowsense': methods };
