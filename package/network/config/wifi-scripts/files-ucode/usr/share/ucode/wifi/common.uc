'use strict';

import * as libubus from 'ubus';
import * as nl80211 from 'nl80211';
import * as fs from 'fs';

global.ubus = libubus.connect();

let config_data = '';
let network_data = '';

const nl80211_bands = [ '2g', '5g', '60g', '6g' ];

export function wiphy_info(phy) {
	let idx = +fs.readfile(`/sys/class/ieee80211/${phy}/index`);

	return nl80211.request(nl80211.const.NL80211_CMD_GET_WIPHY, nl80211.const.NLM_F_DUMP, {
		wiphy: idx,
		split_wiphy_dump: true
	});
};

export function wiphy_band(info, band) {
	let band_idx = index(nl80211_bands, band);
	if (band_idx < 0 || !info)
		return;

	return info.wiphy_bands[band_idx];
};

export function wiphy_ext_feature(info, flag) {
	return !!(info.extended_features?.[flag / 8] & (1 << (flag % 8)));
};

export function log(msg) {
	printf(`wifi-scripts: ${msg}\n`);
};

export function append_raw(value) {
	config_data += value + '\n';
};

export function append(key, value) {
	if (value == null)
		return;

	switch (type(value)) {
	case 'array':
		value = join(' ', value);
		break;
	case 'bool':
		value = value ? 1 : 0;
		break;
	}

	append_raw(key + '=' + value);
};

function escape_string(value) {
	let chars = map(split(value, ''), (v) => ord(v));
	if (length(filter(chars, (v) => (v < 32 || v >= 128))) > 0)
		return hexenc(value);

	return `"${value}"`;
}

export function append_string(key, value) {
	if (value == null)
		return;

	append(key, escape_string(value));
};

export function append_vars(dict, keys) {
	for (let key in keys)
		append(key, dict[key]);
};

/* emit one "key=value" line per list element (for options hostapd parses
 * one entry per line, which must not be space-joined) */
export function append_list(dict, keys) {
	for (let key in keys) {
		let val = dict[key];
		if (val == null)
			continue;
		if (type(val) != 'array')
			val = [ val ];
		for (let v in val)
			append(key, v);
	}
};

export function append_string_vars(dict, keys) {
	for (let key in keys)
		append_string(key, dict[key]);
};

export function network_append_raw(value) {
	network_data += value + '\n';
};

export function network_append(key, value) {
	if (value == null)
		return;

	switch (type(value)) {
	case 'array':
		value = join(' ', value);
		break;
	case 'bool':
		value = value ? 1 : 0;
		break;
	}

	network_append_raw('\t' + key + '=' + value);
};

export function network_append_string(key, value) {
	if (value == null)
		return;

	network_append_raw('\t' + key + '=' + escape_string(value));
};

export function network_append_vars(dict, keys) {
	for (let key in keys)
		network_append(key, dict[key]);
};

export function network_append_string_vars(dict, keys) {
	for (let key in keys)
		network_append_string(key, dict[key]);
};

export function set_default(dict, key, value) {
	if (dict[key] == null)
		dict[key] = value;
};

export function push_config(dict, key, option, value) {
	if (!dict[option])
		return;

	dict[key] ??= [];
	push(dict[key], value);
};

export const WPAD_CFG_DIR = '/var/run/wpad-cfg';
export const HOSTAPD_CFG_DIR = '/var/run/wpad-cfg/hostapd';
export const WPAS_CFG_DIR = '/var/run/wpad-cfg/wpa_supplicant';

function ensure_cfg_dir(path) {
	if (!fs.stat(path))
		fs.mkdir(path, 0o700);
	if (fs.chown(path, 0, 'network') || fs.chown(path, 0, 101))
		fs.chmod(path, 0o750);
	else
		fs.chmod(path, 0o700);
}

export function ensure_wpad_cfg_dir(subdir) {
	ensure_cfg_dir(WPAD_CFG_DIR);
	if (subdir) {
		let target = (substr(subdir, 0, 1) == '/') ? subdir : `${WPAD_CFG_DIR}/${subdir}`;
		ensure_cfg_dir(target);
		return target;
	}
	return WPAD_CFG_DIR;
};

function ensure_parent_wpad_cfg_dir(path) {
	if (substr(path, 0, length(HOSTAPD_CFG_DIR) + 1) == HOSTAPD_CFG_DIR + '/')
		ensure_wpad_cfg_dir(HOSTAPD_CFG_DIR);
	else if (substr(path, 0, length(WPAS_CFG_DIR) + 1) == WPAS_CFG_DIR + '/')
		ensure_wpad_cfg_dir(WPAS_CFG_DIR);
}

export function secure_file_perms(path) {
	fs.chmod(path, 0o600);
	if (fs.chown(path, 0, 'network') || fs.chown(path, 0, 101))
		fs.chmod(path, 0o640);
};

export function write_secure_file(path, data) {
	ensure_parent_wpad_cfg_dir(path);
	let file = fs.open(path, 'w', 0o600);
	if (!file)
		return false;

	fs.chmod(path, 0o600);
	if (data != null && length(data))
		file.write(data);
	file.close();
	secure_file_perms(path);

	return true;
};

export function touch_file(filename) {
	ensure_parent_wpad_cfg_dir(filename);
	let file = fs.open(filename, "a", 0o600);
	if (file) {
		file.close();
		secure_file_perms(filename);
	} else {
		log('Failed to touch ' + filename);
	}
};

export function append_value(config, key, value) {
	if (!config[key])
		config[key] = value;
	else
		config[key] += ' ' + value;
};

export function comment(comment) {
	append_raw('\n# ' + comment);
};

export function dump_config(file) {
	if (file)
		write_secure_file(file, config_data);

	return config_data;
};

export function dump_network(file) {
	config_data += 'network={\n';
	config_data += network_data;
	config_data += '}\n';

	if (file)
		write_secure_file(file, config_data);

	return config_data;
};

export function flush_config() {
	config_data = '';
};

export function config_mark() {
	return length(config_data);
};

export function config_rewind(mark) {
	config_data = substr(config_data, 0, mark);
};

export function flush_network() {
	config_data = '';
	network_data = '';
};
