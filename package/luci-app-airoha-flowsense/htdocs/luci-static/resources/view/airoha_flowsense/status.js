'use strict';
'require view';
'require poll';
'require rpc';
'require ui';

var _prevPseDrops    = null;
var _prevCdmHwfDrops = null;
var _prevBridgeDrops = null;
var _prevWanErrors   = null;
var _prevPpeBnd      = null;
var _prevBandBnd     = [null, null, null];
var _prevEthBytes    = {};
var _maxEthMbps      = {};
var _prevHartBeats   = {};
var _prevHartTs      = 0;
var _activeTab       = 'flowsense';
var _lastSnapshot    = null;
var _overviewPollFn  = null;
var _overviewPollOn  = false;
var _lastOverview    = null;
var _overviewError   = false;
var _overviewInFlight = false;

function setSvgContent(el, markup) {
	if (!el) return;
	var s = String(markup || '').trim();
	var isRootSvg = /^<svg[\s>]/i.test(s);
	var wrapped = isRootSvg ? s : ('<svg xmlns="http://www.w3.org/2000/svg">' + s + '</svg>');
	var doc = new DOMParser().parseFromString(wrapped, 'image/svg+xml');
	while (el.firstChild) el.removeChild(el.firstChild);
	if (!doc || !doc.documentElement) return;
	if (isRootSvg) {
		el.appendChild(document.importNode(doc.documentElement, true));
	} else {
		var nodes = doc.documentElement.childNodes;
		for (var i = 0; i < nodes.length; i++)
			el.appendChild(document.importNode(nodes[i], true));
	}
}

function esc(s) {
	return String(s == null ? '' : s)
		.replace(/&/g, '&amp;')
		.replace(/</g, '&lt;')
		.replace(/>/g, '&gt;')
		.replace(/"/g, '&quot;')
		.replace(/'/g, '&#39;');
}

var callGetSnapshot       = rpc.declare({ object: 'luci.airoha_flowsense', method: 'getSnapshot' });
var callGetPluginOverview = rpc.declare({ object: 'luci.airoha_flowsense', method: 'getPluginOverview' });
var callSetFlowOffload    = rpc.declare({ object: 'luci.airoha_flowsense', method: 'setFlowOffload', params: ['enabled'] });
var callApplyApMode       = rpc.declare({ object: 'luci.airoha_flowsense', method: 'applyApMode', params: ['target_mode', 'lan_proto', 'ipaddr', 'netmask', 'gateway', 'dns', 'merge_wan'] });
var callConfirmApMode     = rpc.declare({ object: 'luci.airoha_flowsense', method: 'confirmApMode' });
var callRevertApMode      = rpc.declare({ object: 'luci.airoha_flowsense', method: 'revertApMode' });

var themeCSS = '\
.soc-muted{color:var(--soc-muted)}\
.compass-wrap{display:flex;flex-direction:row;align-items:flex-end;gap:2px;padding:4px 0;flex-wrap:wrap}\
.eth-gauge-wrap{display:flex;flex-direction:row;gap:8px;flex-wrap:wrap;margin-top:8px}\
.compass-svg-wrap{flex-shrink:0;max-width:326px;width:100%}\
.compass-cards{display:flex;flex-direction:row;gap:8px;flex-wrap:wrap;margin-top:12px;margin-bottom:4px}\
.compass-card{--soc-card-bg:#16181d;--soc-border:#333;--soc-muted:#999;--soc-text:#e0e0e0;background:var(--soc-card-bg);border:2px solid #222222;border-radius:9px;padding:10px 14px;flex:1;min-width:140px;box-shadow:inset 0 0 0 1px var(--soc-border)}\
.compass-card-title{font-size:10px;text-transform:uppercase;letter-spacing:1px;color:var(--soc-muted);margin-bottom:4px;font-family:monospace}\
.compass-card-value{font-size:20px;font-weight:700;line-height:1.1;font-family:monospace}\
.compass-card-sub{font-size:11px;color:var(--soc-muted);margin-top:3px}\
.mode-banner{display:flex;align-items:center;gap:12px;padding:8px 14px;border-radius:6px;margin-bottom:8px;background:var(--soc-card-bg)}\
.mode-badge{font-size:11px;font-weight:700;letter-spacing:1px;padding:3px 10px;border-radius:3px;font-family:monospace}\
.mode-router{background:var(--badge-info-bg);color:var(--badge-info);border:1px solid var(--badge-info-bd)}\
.mode-ap{background:var(--badge-warn-bg);color:var(--badge-warn);border:1px solid var(--badge-warn-bd)}\
.offload-badge{font-size:13px;font-weight:700;letter-spacing:1px;padding:0 10px;border-radius:3px;font-family:monospace;display:inline-flex;align-items:center;align-self:stretch}\
.offload-on{background:var(--badge-on-bg);color:var(--badge-on);border:1px solid var(--badge-on-bd)}\
.offload-off{background:var(--badge-warn-bg);color:var(--badge-warn);border:1px solid var(--badge-warn-bd)}\
.alert-wrap{margin-bottom:8px}\
.alert-item{display:flex;align-items:flex-start;gap:10px;padding:8px 12px;border-radius:5px;margin-bottom:5px;font-size:13px}\
.alert-warning{border-left:3px solid #f5a623;background:rgba(245,166,35,0.1)}\
.alert-error{border-left:3px solid #d0021b;background:rgba(208,2,27,0.1)}\
.alert-icon{font-size:16px;line-height:1;flex-shrink:0;margin-top:1px}\
.alert-title{font-weight:600;margin-bottom:2px}\
.alert-msg{font-size:12px;color:var(--soc-muted)}\
@keyframes sqm-pulse{0%{opacity:0.2}50%{opacity:1}100%{opacity:0.2}}\
@keyframes hw-breathe{0%,100%{opacity:0.35}50%{opacity:0.7}}\
@keyframes ppe-blink{0%,100%{opacity:1}50%{opacity:0}}\
.ppe-terminal{background:#0c0c0c;border:1px solid #2a2a2a;border-radius:6px;overflow:hidden;display:flex;flex-direction:column;flex:1;min-width:220px}\
.ppe-terminal-bar{background:#1a1a1a;padding:5px 10px;display:flex;align-items:center;gap:5px;border-bottom:1px solid #2a2a2a;flex-shrink:0}\
.ppe-terminal-title{color:#555;font-size:10px;margin-left:6px;font-family:monospace;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}\
.ppe-terminal-body{padding:8px 10px;overflow-y:auto;flex:1;font-size:10px;line-height:1.55;color:#ccc;font-family:"Courier New",Courier,monospace;white-space:pre-wrap;word-break:break-all;min-height:200px}\
.ppe-cursor{animation:ppe-blink 1s step-end infinite}\
.w89-grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(310px,1fr));gap:10px;margin-top:12px}\
.w89-card{--soc-card-bg:#16181d;--soc-border:#2d313a;--soc-muted:#9aa0ab;--soc-text:#e4e7ec;background:var(--soc-card-bg);border:1px solid var(--soc-border);border-radius:8px;padding:12px 14px;color:var(--soc-text)}\
.w89-hdr{display:flex;align-items:center;justify-content:space-between;gap:8px;margin-bottom:8px;flex-wrap:wrap}\
.w89-title{font-size:11px;font-weight:700;text-transform:uppercase;letter-spacing:1px;color:#cfd4dc;font-family:monospace}\
.w89-pill{font-size:10px;font-weight:700;padding:2px 7px;border-radius:3px;font-family:monospace;border:1px solid transparent}\
.w89-ok{background:rgba(0,204,68,.14);color:#2cff72;border-color:rgba(0,204,68,.38)}\
.w89-warn{background:rgba(255,160,0,.15);color:#ffb32c;border-color:rgba(255,160,0,.4)}\
.w89-err{background:rgba(255,68,68,.16);color:#ff6b6b;border-color:rgba(255,68,68,.45)}\
.w89-muted{background:rgba(150,150,150,.12);color:#9aa0ab;border-color:rgba(150,150,150,.3)}\
.w89-hart-grid{display:grid;grid-template-columns:repeat(4,minmax(0,1fr));gap:6px;margin-top:6px}\
.w89-hart{background:#111318;border:1px solid #262a33;border-radius:5px;padding:6px 7px;font-family:monospace;font-size:10px}\
.w89-hart-trap{border-color:#ff4444;background:rgba(255,68,68,.12)}\
.w89-kv{display:flex;justify-content:space-between;gap:8px;font-size:11px;font-family:monospace;padding:2px 0;border-bottom:1px dashed rgba(255,255,255,.06)}\
.w89-kv:last-child{border-bottom:none}\
.w89-k{color:var(--soc-muted)}\
.w89-v{color:var(--soc-text);font-weight:600;text-align:right}\
.w89-sub{font-size:10px;color:var(--soc-muted);font-family:monospace;margin-top:6px;line-height:1.45}\
.w89-bar-bg{height:6px;background:#262a33;border-radius:3px;overflow:hidden;margin:6px 0}\
.w89-bar-fill{height:100%;border-radius:3px;transition:width .3s}\
.fs-tabs{display:flex;gap:6px;margin:8px 0 12px 0;border-bottom:1px solid var(--soc-border);padding-bottom:6px}\
.fs-tab-btn{background:var(--soc-card-bg);color:var(--soc-muted);border:1px solid var(--soc-border);border-radius:4px;padding:5px 14px;font-size:12px;font-weight:600;cursor:pointer;font-family:inherit}\
.fs-tab-btn.active{color:var(--badge-info);border-color:var(--badge-info-bd);background:var(--badge-info-bg)}\
.soc-section-title{font-size:12px;font-weight:700;text-transform:uppercase;letter-spacing:0.8px;color:var(--soc-muted);margin:14px 0 6px 0;font-family:monospace}\
.soc-panel{background:var(--soc-card-bg);border:1px solid var(--soc-border);border-radius:6px;padding:10px 12px;margin-bottom:10px;overflow-x:auto}\
.soc-table{width:100%;border-collapse:collapse;font-size:12px;font-family:monospace}\
.soc-table th,.soc-table td{padding:5px 8px;text-align:left;border-bottom:1px solid var(--soc-border);white-space:nowrap}\
.soc-table th{color:var(--soc-muted);font-weight:600;font-size:11px;text-transform:uppercase}\
.soc-table tr:last-child td{border-bottom:none}\
.soc-kv-grid{display:flex;flex-wrap:wrap;gap:8px}\
.soc-kv-item{background:var(--soc-card-bg);border:1px solid var(--soc-border);border-radius:5px;padding:6px 10px;min-width:130px;font-family:monospace}\
.soc-kv-label{font-size:10px;color:var(--soc-muted);text-transform:uppercase}\
.soc-kv-val{font-size:13px;font-weight:700;color:var(--soc-text);margin-top:2px}\
.soc-badge{display:inline-block;padding:2px 8px;border-radius:3px;font-size:11px;font-weight:700;font-family:monospace;margin-right:6px}\
.soc-badge-ok{background:var(--badge-on-bg);color:var(--badge-on);border:1px solid var(--badge-on-bd)}\
.soc-badge-bad{background:rgba(208,2,27,0.12);color:#e53935;border:1px solid rgba(208,2,27,0.4)}\
.soc-badge-warn{background:var(--badge-warn-bg);color:var(--badge-warn);border:1px solid var(--badge-warn-bd)}\
.soc-badge-info{background:var(--badge-info-bg);color:var(--badge-info);border:1px solid var(--badge-info-bd)}\
';

function isDarkMode() {
	var els = [document.body, document.querySelector('.main-content'), document.querySelector('#maincontent'), document.querySelector('.cbi-map')];
	for (var i = 0; i < els.length; i++) {
		if (!els[i]) continue;
		var bg = window.getComputedStyle(els[i]).backgroundColor;
		var m = bg.match(/\d+/g);
		if (m && m.length >= 3) {
			var a = m.length >= 4 ? parseFloat(m[3]) : 1;
			if (a < 0.1) continue;
			var lum = (parseInt(m[0]) * 299 + parseInt(m[1]) * 587 + parseInt(m[2]) * 114) / 1000;
			return lum < 128;
		}
	}
	var sheets = document.querySelectorAll('link[href*="dark"], link[href*="glass"]');
	return sheets.length > 0;
}

var _lastDarkMode = null;

function injectCSS() {
	var el = document.getElementById('soc-theme-css');
	if (!el) { el = document.createElement('style'); el.id = 'soc-theme-css'; document.head.appendChild(el); }
	var dark = isDarkMode();
	if (dark === _lastDarkMode) return;
	_lastDarkMode = dark;
	var vars = dark
		? ':root{--soc-card-bg:#1e1e1e;--soc-border:#333;--soc-muted:#999;--soc-text:#e0e0e0;--soc-bar-track:#333;--soc-gauge:#fff;--soc-load:#ffe066;--badge-on:#00ff00;--badge-on-bg:rgba(0,255,0,.12);--badge-on-bd:rgba(0,255,0,.35);--badge-warn:#ffa000;--badge-warn-bg:rgba(255,160,0,.15);--badge-warn-bd:rgba(255,160,0,.35);--badge-info:#00c8ff;--badge-info-bg:rgba(0,200,255,.15);--badge-info-bd:rgba(0,200,255,.35)}'
		: ':root{--soc-card-bg:#fff;--soc-border:#d0d0d0;--soc-muted:#666;--soc-text:#222;--soc-bar-track:#e0e0e0;--soc-gauge:#222;--soc-load:#b58900;--badge-on:#16a34a;--badge-on-bg:rgba(22,163,74,.10);--badge-on-bd:rgba(22,163,74,.42);--badge-warn:#b45309;--badge-warn-bg:rgba(180,83,9,.10);--badge-warn-bd:rgba(180,83,9,.40);--badge-info:#0e7490;--badge-info-bg:rgba(14,116,144,.10);--badge-info-bd:rgba(14,116,144,.40)}';
	el.textContent = themeCSS + vars;
}

// Keep gauge SVG faces dark across both light and dark LuCI themes.
var GAUGE_VARS = '--soc-card-bg:#16181d;--soc-border:#333;--soc-text:#e0e0e0;--soc-muted:#999;--soc-gauge:#fff;--soc-load:#ffe066';

var bandInfo = [
	{ name: '2.4 GHz', rtyCol: '#EFBF04', gaugeCol: '#EFBF04', sMax: 700,   sStep: 100,  sDiv: 100,  sCap: '×100 MBPS'  },
	{ name: '5 GHz',   rtyCol: '#305CDE', gaugeCol: '#4d7cff', sMax: 6000,  sStep: 1000, sDiv: 1000, sCap: '×1000 MBPS' },
	{ name: '6 GHz',   rtyCol: '#2CFF05', gaugeCol: '#2CFF05', sMax: 12000, sStep: 2000, sDiv: 1000, sCap: '×1000 MBPS' }
];

function fmtK(n) {
	if (!n || n === 0) return '0';
	if (n >= 1e6) return (n / 1e6).toFixed(1) + 'M';
	if (n >= 1e3) return (n / 1e3).toFixed(1) + 'K';
	return n.toString();
}

function getTxQueue(ti, b) {
	var q = Array.isArray(ti.tx_queues) ? ti.tx_queues : [];
	for (var i = 0; i < q.length; i++) if (q[i].band === b) return q[i];
	return null;
}

function freqBarState(hw, max, pll, gov) {
	var pll_khz = (pll || 0) * 1000;
	if (!hw && pll_khz > 0)
		return { freq: pll_khz, max: pll_khz, oc: false };
	var oc = gov === 'performance' && pll > 0 && pll_khz > max;
	return { freq: oc ? pll_khz : Math.min(hw, max), max: oc ? pll_khz : max, oc: oc };
}

function renderFlowOffloadSelect(enabled) {
	var cur = enabled ? '1' : '0';
	return E('select', { 'id': 'flow-offload-select', 'class': 'cbi-input-select', 'style': 'min-width:140px', 'change': function(ev) {
		var v = parseInt(ev.target.value);
		ev.target.disabled = true;
		callSetFlowOffload(v).then(function(r) {
			ev.target.disabled = false;
			if (r && r.error) ui.addNotification(null, E('p', {}, [ _('Error: ') + r.error ]), 'error');
		}).catch(function() { ev.target.disabled = false; });
	}}, [
		E('option', { 'value': '0', 'selected': cur === '0' ? '' : null }, [ _('Disabled') ]),
		E('option', { 'value': '1', 'selected': cur === '1' ? '' : null }, [ _('Enabled') ])
	]);
}

function buildTachoInner(ppe, cs, mode) {
	var bnd    = ppe.bnd || {};
	var unb    = ppe.unb || {};
	var bndTot = Number(bnd.total) || 0;
	var unbTot = Number(unb.total) || 0;
	var n4     = Number(bnd.ipv4)  || 0;
	var n6     = Number(bnd.ipv6)  || 0;

	var pulsing = (_prevPpeBnd !== null && bndTot > _prevPpeBnd);
	_prevPpeBnd = bndTot;

	var total  = bndTot + unbTot;
	var offPct = total > 0 ? Math.round(bndTot / total * 100) : (cs.npuActive ? 100 : 0);

	var modeText   = mode === 'ap' ? 'AP MODE' : 'ROUTER';
	var statusText = cs.npuActive ? 'HW ACCELERATED' : (cs.hwEnabled ? 'NPU IDLE' : 'CPU PATH');
	var statusCol  = cs.npuActive ? '#00c8ff' : (cs.hwEnabled ? '#888' : '#ff6b35');
	var bndColor   = bndTot > 0 ? '#00c8ff' : 'var(--soc-muted)';
	var unbColor   = unbTot > 0 ? '#ff9800' : 'var(--soc-muted)';

	var max = 100;
	var CX = 150, CY = 150, TH0 = 150, TH1 = 390, SWEEP = 240;
	function pt(r, deg) { var a = deg * Math.PI / 180; return [CX + r * Math.cos(a), CY + r * Math.sin(a)]; }
	function theta(v) { return TH0 + (Math.max(0, Math.min(max, v)) / max) * SWEEP; }
	function arcPoly(r, dA, dB, steps) {
		var s = '', k, d, q;
		for (k = 0; k <= steps; k++) { d = dA + (dB - dA) * k / steps; q = pt(r, d); s += (k ? 'L' : '') + q[0].toFixed(2) + ' ' + q[1].toFixed(2) + ' '; }
		return s;
	}
	var p = [];

	p.push('<path d="M ' + arcPoly(72, TH0, TH1, 60) + '" fill="none" stroke="#31363f" stroke-width="3.5" stroke-linecap="round"/>');
	if (offPct > 0) p.push('<path d="M ' + arcPoly(72, TH0, theta(offPct), 60) + '" fill="none" stroke="#00c8ff" stroke-width="4" stroke-linecap="round" filter="url(#f-tn4)"/>');

	var step = 20, minor = step / 5;
	for (var v = 0; v <= max + 0.5; v += minor) {
		var major = (Math.round(v) % step === 0), th = theta(v), lit = v <= offPct + 0.001;
		var o = pt(86, th), inn = pt(major ? 76 : 81, th);
		p.push('<line x1="' + o[0].toFixed(1) + '" y1="' + o[1].toFixed(1) + '" x2="' + inn[0].toFixed(1) + '" y2="' + inn[1].toFixed(1) + '" stroke="' + (lit ? '#00c8ff' : '#3a3f47') + '" stroke-width="' + (major ? 2.2 : 1.2) + '" stroke-linecap="round" opacity="' + (lit ? 1 : 0.5) + '"/>');
	}
	p.push('<text x="150" y="205" text-anchor="middle" font-family="monospace" font-size="7" letter-spacing="1" fill="var(--soc-muted)">' + offPct + '% OFFLOAD</text>');

	if (pulsing) p.push('<circle cx="150" cy="150" r="64" fill="none" stroke="#00c8ff" stroke-width="2" opacity="0.6" style="animation:sqm-pulse 1.2s ease-out forwards"/>');

	p.push('<text x="150" y="116" text-anchor="middle" fill="var(--soc-text)" font-size="9" font-weight="700" font-family="monospace" letter-spacing="2">' + esc(modeText) + '</text>');
	p.push('<text x="150" y="127" text-anchor="middle" fill="' + statusCol + '" font-size="7" font-family="monospace" letter-spacing="1">' + esc(statusText) + '</text>');
	p.push('<text x="150" y="159" text-anchor="middle" fill="' + bndColor + '" font-size="30" font-weight="700" font-family="monospace" filter="url(#f-tn4)">' + bndTot + '</text>');
	p.push('<text x="150" y="171" text-anchor="middle" fill="var(--soc-muted)" font-size="7" font-family="monospace" letter-spacing="2">BND FLOWS</text>');
	p.push('<text x="150" y="187" text-anchor="middle" fill="' + unbColor + '" font-size="12" font-weight="700" font-family="monospace">' + unbTot + ' <tspan font-size="7" fill="var(--soc-muted)">UNB</tspan></text>');
	p.push('<text x="120" y="146" text-anchor="middle" fill="#00c8ff" font-size="7.5" font-family="monospace">v4:' + n4 + '</text>');
	p.push('<text x="180" y="146" text-anchor="middle" fill="#9c27b0" font-size="7.5" font-family="monospace">v6:' + n6 + '</text>');

	return p.join('');
}

function buildPpeTerminalBody(ppe) {
	var bnd = ppe.bnd || {}, unb = ppe.unb || {};
	var bndTot = Number(bnd.total) || 0, unbTot = Number(unb.total) || 0;
	var bndE = Array.isArray(bnd.entries) ? bnd.entries : [];
	var unbE = Array.isArray(unb.entries) ? unb.entries : [];

	var grn  = 'color:#55ff55';
	var wht  = 'color:#e0e0e0';
	var dim  = 'color:#555';
	var sep  = 'color:#333';
	var mute = 'color:#666';
	var cyn  = 'color:#00c8ff';
	var org  = 'color:#ff9800';
	var pur  = 'color:#9c27b0';
	var grey = 'color:#999';

	var frag = document.createDocumentFragment();
	function addText(t) { frag.appendChild(document.createTextNode(String(t))); }
	function addSp(style, text, cls) {
		var el = document.createElement('span');
		if (cls) el.className = cls;
		el.setAttribute('style', style);
		el.textContent = String(text);
		frag.appendChild(el);
	}
	function pad(s, n) {
		s = String(s == null ? '' : s);
		if (s.length > n) return s.substring(0, n - 1) + '\u2026';
		while (s.length < n) s += ' ';
		return s;
	}

	var W = { idx: 6, state: 6, type: 9, orig: 45, flow: 45, eth: 37 };
	var lineLen = W.idx+2+W.state+2+W.type+2+W.orig+2+W.flow+2+W.eth;
	var divLine = '\u2500'.repeat(lineLen);

	function hdrRow() {
		addSp(mute,
			pad('Index',W.idx)+'  '+pad('State',W.state)+'  '+pad('Type',W.type)+'  '+
			pad('Original Flow',W.orig)+'  '+pad('New Flow',W.flow)+'  '+'Ethernet'
		);
		addText('\n');
	}

	function entryRow(e, origCol) {
		var typeStr = (e.type||'') + (e.proto ? ' '+e.proto : '');
		var isV6 = String(e.type||'').indexOf('IPv6') >= 0;
		var ipCol = isV6 ? pur : grey;
		var stCol = (e.state === 'BND' || e.state === 'BIND') ? cyn : org;
		addSp(dim,     pad(e.index||'????', W.idx));    addText('  ');
		addSp(stCol,   pad(e.state||'',     W.state));  addText('  ');
		addSp(ipCol,   pad(typeStr,          W.type));  addText('  ');
		addSp(origCol, pad(e.orig||'',       W.orig));  addText('  ');
		addSp(mute,    pad(e.new_flow||'-',  W.flow));  addText('  ');
		addSp(grey,    String(e.eth||'-'));             addText('\n');
	}

	addSp(grn,'root@OpenWrt'); addSp(mute,':~# '); addSp(wht,'ppe status --watch'); addText('\n\n');

	var clients = (bnd.client_bnd && Array.isArray(bnd.client_bnd)) ? bnd.client_bnd.slice() : [];
	var bandLbl = ['2.4 GHz', '5 GHz', '6 GHz'];
	clients.sort(function(a, b) { return (Number(b.bnd) || 0) - (Number(a.bnd) || 0); });
	var offCount = 0, maxBnd = 0;
	clients.forEach(function(c) {
		var bn = Number(c.bnd) || 0;
		if (bn > 0) offCount++;
		if (bn > maxBnd) maxBnd = bn;
	});

	addSp(cyn, '■ CLIENTS'); addText('  '); addSp(wht, offCount + ' offloaded');
	addText('  '); addSp(mute, '(' + clients.length + ' assoc)'); addText('\n');
	addSp(sep, divLine); addText('\n');
	if (clients.length === 0) {
		addSp(mute, '  no wifi clients'); addText('\n');
	} else {
		var CW = { name: 20, mac: 19, band: 9, bnd: 7 };
		addSp(mute, pad('Client', CW.name) + '  ' + pad('MAC', CW.mac) + '  ' + pad('Band', CW.band) + '  ' + pad('Bound', CW.bnd) + '  ');
		addText('\n');
		clients.forEach(function(c) {
			var n = Number(c.bnd) || 0;
			var barLen = maxBnd > 0 ? Math.max(0, Math.min(20, Math.round((n / maxBnd) * 20))) : 0;
			var cCol = n > 0 ? cyn : dim;
			var nameStr = c.host || c.ip || '—';
			addSp(wht,  pad(nameStr, CW.name));                                     addText('  ');
			addSp(grey, pad(c.mac || '?', CW.mac));                                 addText('  ');
			addSp(mute, pad(bandLbl[c.band] || ('band' + c.band), CW.band));        addText('  ');
			addSp(cCol, pad(String(n), CW.bnd));                                    addText('  ');
			addSp(cCol, '█'.repeat(barLen));                                        addText('\n');
		});
	}
	addText('\n');

	addSp(cyn,'■ BND'); addText('  '); addSp(wht, bndTot+' flows');
	addText('  '); addSp(mute,'(v4:'+(Number(bnd.ipv4)||0)+' v6:'+(Number(bnd.ipv6)||0)+')'); addText('\n');
	addSp(sep, divLine); addText('\n');

	if (bndTot === 0) {
		addSp(mute,'  no entries'); addText('\n');
	} else {
		hdrRow();
		addSp(sep, divLine); addText('\n');
		bndE.forEach(function(e) { entryRow(e, cyn); });
		if (bndTot > bndE.length) { addSp(mute,'  +' + (bndTot - bndE.length) + ' more\n'); }
	}

	addText('\n');

	addSp(org,'■ UNB'); addText('  '); addSp(wht, unbTot+' flows'); addText('\n');
	addSp(sep, divLine); addText('\n');

	if (unbTot === 0) {
		addSp(mute,'  no entries'); addText('\n');
	} else {
		hdrRow();
		addSp(sep, divLine); addText('\n');
		unbE.forEach(function(e) { entryRow(e, org); });
		if (unbTot > unbE.length) { addSp(mute,'  +' + (unbTot - unbE.length) + ' more\n'); }
	}

	addText('\n');
	addSp(grn,'root@OpenWrt'); addSp(mute,':~# '); addSp(wht, '▌', 'ppe-cursor');
	return frag;
}

function renderPpeTerminal(ppe) {
	var bar = E('div', { 'class': 'ppe-terminal-bar' }, [
		E('span', { 'class': 'ppe-terminal-title' }, [ 'ppe_monitor  \u2014  root@OpenWrt:~' ])
	]);
	var body = E('div', { 'class': 'ppe-terminal-body', 'id': 'ppe-terminal-body' });
	body.appendChild(buildPpeTerminalBody(ppe));
	return E('div', { 'class': 'ppe-terminal' }, [ bar, body ]);
}

function arcPt(cx, cy, r, deg) {
	var rad = deg * Math.PI / 180;
	return [cx + r * Math.cos(rad), cy + r * Math.sin(rad)];
}

function arcPath(cx, cy, r, startDeg, endDeg) {
	var s = arcPt(cx, cy, r, startDeg);
	var e = arcPt(cx, cy, r, endDeg);
	var span = endDeg - startDeg;
	if (span < 0) span += 360;
	var large = span > 180 ? 1 : 0;
	return 'M '+s[0].toFixed(1)+' '+s[1].toFixed(1)+
	       ' A '+r+' '+r+' 0 '+large+' 1 '+
	       e[0].toFixed(1)+' '+e[1].toFixed(1);
}

function needleTip(latencyMs) {
	// Log-scale latency pendulum hanging below centre readout (0..100ms -> -50..+50 deg).
	var clamped = Math.min(Math.max(latencyMs||0, 0), 100);
	var logPct = Math.log(clamped + 1) / Math.log(101);
	var d = (-50 + logPct * 100) * Math.PI / 180;
	return [150 + 32 * Math.sin(d), 224 + 32 * Math.cos(d)];
}

function latencyColor(ms) {
	if (ms <= 20) return '#00cc44';
	if (ms <= 60) return '#f5a623';
	return '#d0021b';
}

function renderModeBanner(dm) {
	var mode = dm.mode || 'router';
	var reason = dm.reason || '';
	var reasonMap = { dhcp_disabled: 'DHCP disabled in UCI', no_wan: 'No WAN IP detected', local_gateway: 'Local gateway detected' };
	var reasonText = reasonMap[reason] || '';
	return E('div', { 'class': 'mode-banner' }, [
		E('span', { 'class': 'mode-badge ' + (mode === 'ap' ? 'mode-ap' : 'mode-router') },
			[ mode === 'ap' ? 'AP MODE' : 'ROUTER MODE' ]),
		E('span', { 'class': 'soc-muted', 'style': 'font-size:12px' },
			[ 'Auto-detected' + (reasonText ? ' \u2014 ' + reasonText : '') ]),
		E('span', { 'id': 'mode-banner-status', 'style': 'margin-left:auto;font-size:12px;color:var(--soc-muted)' }, [])
	]);
}

function renderConflictAlerts(alertData) {
	var alerts = (alertData && Array.isArray(alertData.alerts)) ? alertData.alerts : [];
	if (!alerts.length) return E('div', { 'id': 'conflict-alerts' });
	var items = alerts.map(function(a) {
		var isErr = a.severity === 'error';
		return E('div', { 'class': 'alert-item ' + (isErr ? 'alert-error' : 'alert-warning') }, [
			E('span', { 'class': 'alert-icon' }, [ isErr ? '\u26A0' : '\u26A1' ]),
			E('div', {}, [
				E('div', { 'class': 'alert-title' }, [ a.title || '' ]),
				E('div', { 'class': 'alert-msg' }, [ a.message || '' ])
			])
		]);
	});
	return E('div', { 'id': 'conflict-alerts', 'class': 'alert-wrap' }, items);
}

function hwBufferState(fe, ppe, ti) {
	fe = fe || {}; ppe = ppe || {}; ti = ti || {};

	var ports = Array.isArray(fe.pse_ports) ? fe.pse_ports : [];
	var feSupported = fe.supported !== false && (ports.length > 0 || !!fe.cdm1 || !!fe.cdm2);
	var pseDrops = 0, cdmHwfDrops = 0, pseDelta = 0, cdmHwfDelta = 0;
	if (feSupported) {
		ports.forEach(function(p) { pseDrops += (p.drops || 0); });
		cdmHwfDrops = ((fe.cdm1||{}).rx_hwf_drop||0) + ((fe.cdm2||{}).rx_hwf_drop||0);
		pseDelta    = (_prevPseDrops    !== null && pseDrops    >= _prevPseDrops)    ? (pseDrops    - _prevPseDrops)    : 0;
		cdmHwfDelta = (_prevCdmHwfDrops !== null && cdmHwfDrops >= _prevCdmHwfDrops) ? (cdmHwfDrops - _prevCdmHwfDrops) : 0;
		_prevPseDrops    = pseDrops;
		_prevCdmHwfDrops = cdmHwfDrops;
	}

	var activeDrop = feSupported && (cdmHwfDelta > 0 || pseDelta > 200);

	var ppeBound = (ppe.bnd || {}).total || 0;
	var ppeUnb   = (ppe.unb || {}).total || 0;
	var ppeTotal = ppeBound + ppeUnb;
	var ppePct   = ppeTotal > 0 ? Math.round(ppeBound / ppeTotal * 100) : 0;
	var tokUsed  = Number(ti.tokens_used) || 0;
	var tokTotal = Number(ti.tokens_total) || 0;
	var pleFree  = Number(ti.ple_free) || 0;

	var color = activeDrop ? '#f5a623' : '#00cc44';
	return {
		feSupported: feSupported,
		pseDrops: pseDrops, cdmHwfDrops: cdmHwfDrops, pseDelta: pseDelta, cdmHwfDelta: cdmHwfDelta,
		pseUsed: Number(fe.pse_used) || 0, pseFree: Number(fe.pse_free) || 0,
		tokUsed: tokUsed, tokTotal: tokTotal, pleFree: pleFree,
		activeDrop: activeDrop,
		ppeBound: ppeBound, ppeTotal: ppeTotal, ppePct: ppePct,
		color: color, pulsing: activeDrop
	};
}

function compassState(bypass, hwBuf, jitter, wan, wifi, mode) {
	bypass = bypass || {}; hwBuf = hwBuf || {}; jitter = jitter || {};
	wan = wan || {}; wifi = wifi || {};

	var npuActive = bypass.npu_active === true;
	var hwEnabled = bypass.hw_offload_enabled === true;
	var cpuPct    = bypass.cpu_pct || 0;
	var wanMbps   = bypass.wan_mbps || 0;
	var latMs     = jitter.last_ping || 0;

	var errCount = 0, errDelta = 0, rxErrDelta = 0, txErrDelta = 0;
	var eastAlarm = false;
	var worstSignal = 0;
	var wbDelta = [];
	if (mode === 'router') {
		var rxTot = wan.rx_errors || 0;
		var txTot = wan.tx_errors || 0;
		var dev = wan.device || '';
		errCount = rxTot + txTot;
		if (_prevWanErrors !== null && _prevWanErrors.dev === dev) {
			if (rxTot >= _prevWanErrors.rx) rxErrDelta = rxTot - _prevWanErrors.rx;
			if (txTot >= _prevWanErrors.tx) txErrDelta = txTot - _prevWanErrors.tx;
			errDelta = rxErrDelta + txErrDelta;
		}
		_prevWanErrors = { dev: dev, rx: rxTot, tx: txTot };
		eastAlarm = errDelta > 0;
	} else {
		_prevWanErrors = null;
		(wifi.bands||[]).filter(function(b){ return (b.stations||0) > 0; }).forEach(function(b) {
			var sig = b.min_signal || 0;
			wbDelta.push({ band: b.band, stations: b.stations, signal: sig, avg_signal: b.avg_signal || 0 });
			if (sig !== 0 && (worstSignal === 0 || sig < worstSignal)) worstSignal = sig;
		});
		eastAlarm = worstSignal !== 0 && worstSignal < -75;
	}

	var eastColor;
	if (mode === 'router') {
		eastColor = eastAlarm ? '#d0021b' : '#00cc44';
	} else {
		eastColor = worstSignal === 0 ? '#888'
		          : worstSignal < -82  ? '#d0021b'
		          : worstSignal < -75  ? '#f5a623'
		          :                      '#00cc44';
	}
	return {
		npuActive:npuActive, hwEnabled:hwEnabled, cpuPct:cpuPct, wanMbps:wanMbps,
		hwBuf:hwBuf, mode:mode,
		latMs:latMs, errCount:errCount, errDelta:errDelta, rxErrDelta:rxErrDelta, txErrDelta:txErrDelta, eastAlarm:eastAlarm,
		wbDelta:wbDelta, worstSignal:worstSignal,
		latColor:latencyColor(latMs),
		eastColor: eastColor
	};
}

function buildCompassSVG(cs, mode, ppe) {
	var cx=150, cy=150;
	var npuOpacity  = cs.npuActive ? '1'    : cs.hwEnabled ? '0.45' : '0.2';
	var cpuOpacity  = !cs.hwEnabled ? '1'   : cs.npuActive ? '0.2'  : '0.45';
	var npuGlow     = cs.npuActive  ? ' filter="url(#f-cyan)"'   : '';
	var cpuGlow     = !cs.hwEnabled ? ' filter="url(#f-orange)"' : '';
	var eastOpacity = cs.eastAlarm ? '1' : '0.45';
	var eastGlow    = cs.eastAlarm ? ' filter="url(#f-red)"'  : '';
	var southOpacity= cs.hwBuf.pulsing ? '1' : '0.45';
	var southAnim   = cs.hwBuf.pulsing ? ' style="animation:sqm-pulse 1.5s ease-in-out infinite"' : '';
	var tip = needleTip(cs.latMs);
	var ppeRing = _cnPpeRingStyle(ppe);

	var pNpuOuter = arcPath(cx,cy,132, 210,330);
	var pNpuInner = arcPath(cx,cy,118, 210,330);
	var pEast     = arcPath(cx,cy,126, 300, 60);
	var pSouth    = arcPath(cx,cy,126,  30,150);
	var pWest     = arcPath(cx,cy,126, 120,240);

	var tpN = 'M 35.3 69.7 A 140 140 0 0 1 264.7 69.7';
	var tpS = 'M 30.5 219.0 A 138 138 0 0 0 269.5 219.0';
	var tpE = 'M 219.0 30.5 A 138 138 0 0 1 219.0 269.5';
	var tpW = 'M 81.0 30.5 A 138 138 0 0 0 81.0 269.5';

	return '<svg viewBox="-8 -8 316 316" xmlns="http://www.w3.org/2000/svg" style="width:100%;max-width:326px;display:block;margin:0 auto;'+GAUGE_VARS+'">' +
	'<defs>' +
	'<filter id="f-cyan"  x="-60%" y="-60%" width="220%" height="220%"><feGaussianBlur in="SourceGraphic" stdDeviation="4" result="b"/><feMerge><feMergeNode in="b"/><feMergeNode in="SourceGraphic"/></feMerge></filter>' +
	'<filter id="f-orange" x="-60%" y="-60%" width="220%" height="220%"><feGaussianBlur in="SourceGraphic" stdDeviation="4" result="b"/><feMerge><feMergeNode in="b"/><feMergeNode in="SourceGraphic"/></feMerge></filter>' +
	'<filter id="f-red"   x="-60%" y="-60%" width="220%" height="220%"><feGaussianBlur in="SourceGraphic" stdDeviation="5" result="b"/><feMerge><feMergeNode in="b"/><feMergeNode in="SourceGraphic"/></feMerge></filter>' +
	'<filter id="f-tn4"  x="-100%" y="-100%" width="300%" height="300%"><feGaussianBlur in="SourceGraphic" stdDeviation="3" result="b"/><feMerge><feMergeNode in="b"/><feMergeNode in="SourceGraphic"/></feMerge></filter>' +
	'<filter id="f-tn6"  x="-100%" y="-100%" width="300%" height="300%"><feGaussianBlur in="SourceGraphic" stdDeviation="3" result="b"/><feMerge><feMergeNode in="b"/><feMergeNode in="SourceGraphic"/></feMerge></filter>' +
	'<path id="tp-north" d="'+tpN+'" fill="none"/>' +
	'<path id="tp-south" d="'+tpS+'" fill="none"/>' +
	'<path id="tp-east"  d="'+tpE+'" fill="none"/>' +
	'<path id="tp-west"  d="'+tpW+'" fill="none"/>' +
	'</defs>' +
	'<circle cx="150" cy="150" r="153" style="fill:var(--soc-card-bg)" stroke="var(--soc-border)" stroke-width="1"/>' +
	'<g id="cp-tacho">'+buildTachoInner(ppe, cs, mode)+'</g>' +
	'<path id="cp-arc-npu" d="'+pNpuOuter+'" fill="none" stroke="#00c8ff" stroke-width="10" stroke-linecap="round" opacity="'+npuOpacity+'"'+npuGlow+'/>' +
	'<path id="cp-arc-cpu" d="'+pNpuInner+'" fill="none" stroke="#ff6b35" stroke-width="8"  stroke-linecap="round" opacity="'+cpuOpacity+'"'+cpuGlow+'/>' +
	'<path id="cp-arc-east" d="'+pEast+'" fill="none" stroke="'+cs.eastColor+'" stroke-width="9" stroke-linecap="round" opacity="'+eastOpacity+'"'+eastGlow+'/>' +
	'<path id="cp-arc-south" d="'+pSouth+'" fill="none" stroke="'+cs.hwBuf.color+'" stroke-width="9" stroke-linecap="round" opacity="'+southOpacity+'"'+southAnim+'/>' +
	'<path id="cp-arc-west" d="'+pWest+'" fill="none" stroke="'+cs.latColor+'" stroke-width="9" stroke-linecap="round" opacity="0.7"/>' +
	'<text font-size="9" font-family="monospace" letter-spacing="1.5" opacity="0.75" fill="#00c8ff"><textPath href="#tp-north" startOffset="50%" text-anchor="middle">NPU PATH</textPath></text>' +
	'<text font-size="9" font-family="monospace" letter-spacing="1.5" opacity="0.75" id="cp-lbl-south"><textPath href="#tp-south" startOffset="50%" text-anchor="middle">HW BUFFER</textPath></text>' +
	'<text font-size="9" font-family="monospace" letter-spacing="1.5" opacity="0.75" id="cp-lbl-east"><textPath href="#tp-east"  startOffset="50%" text-anchor="middle">INTEGRITY</textPath></text>' +
	'<text font-size="9" font-family="monospace" letter-spacing="1.5" opacity="0.75" id="cp-lbl-west"><textPath href="#tp-west"  startOffset="50%" text-anchor="middle">LATENCY</textPath></text>' +
	'<line id="cp-needle" x1="150" y1="224" x2="'+tip[0].toFixed(1)+'" y2="'+tip[1].toFixed(1)+'" stroke="'+cs.latColor+'" stroke-width="2.5" stroke-linecap="round" opacity="0.9"/>' +
	'<circle id="cp-needle-pivot" cx="150" cy="224" r="4" fill="'+cs.latColor+'" opacity="0.9"/>' +
	'<circle id="cp-ppe-glow" cx="150" cy="150" r="150" fill="none" stroke="'+ppeRing.color+'" stroke-width="2.5" style="'+ppeRing.style+'"/>' +
	'<circle cx="150" cy="150" r="152" fill="none" stroke="#ff8c1a" stroke-width="2.5" opacity="0.7"/>' +
	'<circle cx="150" cy="150" r="155" fill="none" stroke="#222222" stroke-width="2.5"/>' +
	'</svg>';
}

function updateCompassSVG(cs, mode, ppe) {
	function sa(id, attr, val) { var el=document.getElementById(id); if(el) el.setAttribute(attr, val); }

	var npuOpacity  = cs.npuActive ? '1'    : cs.hwEnabled ? '0.45' : '0.2';
	var cpuOpacity  = !cs.hwEnabled ? '1'   : cs.npuActive ? '0.2'  : '0.45';
	var eastOpacity = cs.eastAlarm ? '1' : '0.45';
	var southOpacity= cs.hwBuf.pulsing ? '1' : '0.45';
	var tip = needleTip(cs.latMs);

	sa('cp-arc-npu',   'opacity', npuOpacity);
	sa('cp-arc-cpu',   'opacity', cpuOpacity);
	sa('cp-arc-east',  'stroke',  cs.eastColor);
	sa('cp-arc-east',  'opacity', eastOpacity);
	sa('cp-arc-south', 'stroke',  cs.hwBuf.color);
	sa('cp-arc-south', 'opacity', southOpacity);
	sa('cp-arc-west',  'stroke',  cs.latColor);

	var south = document.getElementById('cp-arc-south');
	if (south) south.style.animation = cs.hwBuf.pulsing ? 'sqm-pulse 1.5s ease-in-out infinite' : '';

	var arcNpu = document.getElementById('cp-arc-npu');
	if (arcNpu) { if(cs.npuActive) arcNpu.setAttribute('filter','url(#f-cyan)'); else arcNpu.removeAttribute('filter'); }
	var arcCpu = document.getElementById('cp-arc-cpu');
	if (arcCpu) { if(!cs.hwEnabled) arcCpu.setAttribute('filter','url(#f-orange)'); else arcCpu.removeAttribute('filter'); }
	var arcEast = document.getElementById('cp-arc-east');
	if (arcEast) { if(cs.eastAlarm) arcEast.setAttribute('filter','url(#f-red)'); else arcEast.removeAttribute('filter'); }

	sa('cp-needle',       'x2',    tip[0].toFixed(1));
	sa('cp-needle',       'y2',    tip[1].toFixed(1));
	sa('cp-needle',       'stroke',cs.latColor);
	sa('cp-needle-pivot', 'fill',  cs.latColor);
	sa('cp-lbl-south',    'fill',  cs.hwBuf.color);
	sa('cp-lbl-west',     'fill',  cs.latColor);
	sa('cp-lbl-east',     'fill',  cs.eastColor);

	var tg = document.getElementById('cp-tacho');
	if (tg) setSvgContent(tg, buildTachoInner(ppe, cs, mode));

	var ppeGlow = document.getElementById('cp-ppe-glow');
	if (ppeGlow) {
		var ppeRing = _cnPpeRingStyle(ppe);
		ppeGlow.setAttribute('stroke', ppeRing.color);
		ppeGlow.setAttribute('style', ppeRing.style);
	}
}

function buildCpuNpuTacho(cs, ppe, st) {
	st = st || {};
	var cpuPct     = Number(cs.cpuPct) || 0;
	var ppeBound   = Number((ppe.bnd || {}).total) || 0;
	var ppeUnb     = Number((ppe.unb || {}).total) || 0;
	var ppeTotal   = ppeBound + ppeUnb;
	var offloadPct = ppeTotal > 0 ? Math.round(ppeBound / ppeTotal * 100)
	               : (cs.npuActive ? 100 : 0);

	var fs       = freqBarState(st.cpu_hw_freq, st.cpu_max_freq, st.pll_freq_mhz, st.cpu_governor);
	var freqMhz  = Math.round(Number(fs.freq) / 1000) || 0;
	var governor = (st.cpu_governor && st.cpu_governor !== 'unknown') ? String(st.cpu_governor).toUpperCase() : '';

	var loadCol  = cpuPct >= 80 ? '#ff3b30' : cpuPct >= 50 ? '#f5a623' : '#ffd21e';
	var ACCENT   = '#00cc44';
	var FREQ_COL = '#4d7cff';

	var max = 100;
	var CX = 150, CY = 150, TH0 = 150, TH1 = 390, SWEEP = 240;
	function pt(r, deg) { var a = deg * Math.PI / 180; return [CX + r * Math.cos(a), CY + r * Math.sin(a)]; }
	function theta(v) { return TH0 + (Math.max(0, Math.min(max, v)) / max) * SWEEP; }
	function arcPoly(r, dA, dB, steps) {
		var s = '', k, d, q;
		for (k = 0; k <= steps; k++) { d = dA + (dB - dA) * k / steps; q = pt(r, d); s += (k ? 'L' : '') + q[0].toFixed(2) + ' ' + q[1].toFixed(2) + ' '; }
		return s;
	}
	var p = [];

	var revSplit = TH0 + SWEEP * 0.80;
	p.push('<path d="M ' + arcPoly(106, TH0, revSplit, 44) + '" fill="none" stroke="#ff8c1a" stroke-width="2.5" stroke-linecap="round" opacity="0.7"/>');
	p.push('<path d="M ' + arcPoly(106, revSplit, TH1, 12) + '" fill="none" stroke="#ff3b30" stroke-width="2.5" stroke-linecap="round" opacity="0.85"/>');

	var REDLINE_V = 80;
	p.push('<path d="M ' + arcPoly(90, TH0, TH1, 60) + '" fill="none" stroke="#31363f" stroke-width="4" stroke-linecap="round"/>');
	if (cpuPct > 0) {
		var litArc = cpuPct >= REDLINE_V ? '#ff3b30' : '#ffd21e';
		p.push('<path d="M ' + arcPoly(90, TH0, theta(cpuPct), 60) + '" fill="none" stroke="' + litArc + '" stroke-width="4.5" stroke-linecap="round" filter="url(#f-cn-glow)"/>');
	}
	var step = 20, minor = step / 5;
	for (var v = 0; v <= max + 0.5; v += minor) {
		var major = (Math.round(v) % step === 0), th = theta(v), red = v >= REDLINE_V, lit = v <= cpuPct + 0.001;
		var o = pt(104, th), inn = pt(major ? 92 : 98, th);
		var tc = lit ? (red ? '#ff3b30' : '#ffd21e') : '#3a3f47';
		p.push('<line x1="' + o[0].toFixed(1) + '" y1="' + o[1].toFixed(1) + '" x2="' + inn[0].toFixed(1) + '" y2="' + inn[1].toFixed(1) + '" stroke="' + tc + '" stroke-width="' + (major ? 2.4 : 1.4) + '" stroke-linecap="round" opacity="' + (lit ? 1 : 0.55) + '"/>');
		if (major) { var lp = pt(82, th); p.push('<text x="' + lp[0].toFixed(1) + '" y="' + (lp[1] + 4).toFixed(1) + '" text-anchor="middle" font-family="monospace" font-size="13" font-weight="700" fill="' + (v >= 80 ? '#ff6b60' : '#cfd3d8') + '">' + v + '</text>'); }
	}

	var FMIN = 500, FMAX = 1400, R_F = 73, NF = 16;
	var fLit = Math.round(Math.max(0, Math.min(1, (freqMhz - FMIN) / (FMAX - FMIN))) * NF);
	for (var i = 0; i < NF; i++) {
		var a1 = TH0 + (i / NF) * SWEEP + 1.4, a2 = TH0 + ((i + 1) / NF) * SWEEP - 1.4;
		var on = i >= NF - fLit;
		p.push('<path d="M ' + arcPoly(R_F, a1, a2, 3) + '" fill="none" stroke="' + (on ? FREQ_COL : '#1e2a45') + '" stroke-width="5" stroke-linecap="round" opacity="' + (on ? 0.9 : 0.4) + '"/>');
	}
	p.push('<text x="150" y="214" text-anchor="middle" font-family="monospace" font-size="7.5" fill="' + FREQ_COL + '" opacity="0.9">' + (freqMhz || '—') + ' MHz</text>');

	var hwOn = cs.npuActive;
	p.push('<circle cx="150" cy="150" r="52" fill="none" stroke="#00c8ff" stroke-width="2" opacity="' + (hwOn ? '0.5' : '0.18') + '"' + (hwOn ? ' style="animation:hw-breathe 2.4s ease-in-out infinite"' : '') + '/>');

	var totalBnd = (ppe && ppe.bnd) ? (Number(ppe.bnd.total) || 0) : 0;
	var bndOn = totalBnd > 0, bndOp = bndOn ? (0.55 + Math.min(1, totalBnd / 12) * 0.45).toFixed(2) : '0.16';
	p.push('<path d="M ' + arcPoly(98, 40, 140, 36) + '" fill="none" stroke="#00c8ff" stroke-width="9" stroke-linecap="round" opacity="' + bndOp + '"' + (bndOn ? ' filter="url(#f-cn-bnd)"' : '') + '/>');
	p.push('<text x="150" y="238" text-anchor="middle" font-family="monospace" font-size="8" font-weight="600" fill="' + (bndOn ? '#00c8ff' : '#556') + '" opacity="0.95">' + totalBnd + ' BND</text>');

	p.push('<text x="150" y="118" text-anchor="middle" font-family="monospace" font-size="10" font-weight="700" letter-spacing="1" fill="' + ACCENT + '">CPU</text>');
	p.push('<text x="150" y="128" text-anchor="middle" font-family="monospace" font-size="7" letter-spacing="1" fill="var(--soc-muted)">' + esc(governor) + '</text>');

	p.push('<text x="150" y="162" text-anchor="middle" font-family="monospace" font-size="34" font-weight="700" fill="' + loadCol + '" filter="url(#f-cn-soft)">' + cpuPct + '</text>');
	p.push('<text x="150" y="178" text-anchor="middle" font-family="monospace" font-size="8" letter-spacing="3" fill="var(--soc-muted)">LOAD</text>');
	p.push('<text x="150" y="226" text-anchor="middle" font-family="monospace" font-size="7.5" font-weight="600" fill="var(--soc-muted)">' + offloadPct + '% OFFLOADED</text>');

	return p.join('');
}

function _cnPpeRingStyle(ppe) {
	var bnd = (ppe && ppe.bnd) ? (ppe.bnd.total || 0) : 0;
	if (bnd === 0) return { style: 'opacity:0', color: '#00c8ff' };
	var intensity = Math.min(1, bnd / 100);
	var blur = (3 + intensity * 6).toFixed(1);
	var op   = (0.5 + intensity * 0.45).toFixed(2);
	return { style: 'filter:blur('+blur+'px);opacity:'+op, color: '#00c8ff' };
}

function buildCpuNpuCompassSVG(cs, ppe, st) {
	return '<svg viewBox="30 30 240 240" xmlns="http://www.w3.org/2000/svg" overflow="hidden" style="width:100%;max-width:213px;display:block;margin:0 auto;'+GAUGE_VARS+'">' +
	'<defs>' +
	'<radialGradient id="f-cn-face" cx="50%" cy="42%" r="72%"><stop offset="0%" stop-color="#1b2733"/><stop offset="55%" stop-color="#12161c"/><stop offset="100%" stop-color="#0a0c0f"/></radialGradient>' +
	'<filter id="f-cn-glow" x="-70%" y="-70%" width="240%" height="240%"><feGaussianBlur stdDeviation="2" result="b"/><feMerge><feMergeNode in="b"/><feMergeNode in="SourceGraphic"/></feMerge></filter>' +
	'<filter id="f-cn-soft" x="-70%" y="-70%" width="240%" height="240%"><feGaussianBlur stdDeviation="1.4" result="b"/><feMerge><feMergeNode in="b"/><feMergeNode in="SourceGraphic"/></feMerge></filter>' +
	'<filter id="f-cn-bnd" x="-70%" y="-70%" width="240%" height="240%"><feGaussianBlur stdDeviation="4" result="b"/><feMerge><feMergeNode in="b"/><feMergeNode in="SourceGraphic"/></feMerge></filter>' +
	'</defs>' +
	'<circle cx="150" cy="150" r="108" fill="url(#f-cn-face)" stroke="var(--soc-border)" stroke-width="1"/>' +
	'<g id="cn-tacho">'+buildCpuNpuTacho(cs, ppe, st)+'</g>' +
	'<circle cx="150" cy="150" r="109" fill="none" stroke="#222222" stroke-width="2.5"/>' +
	'</svg>';
}

function updateCpuNpuCompassSVG(cs, ppe, st) {
	var tg = document.getElementById('cn-tacho');
	if (tg) setSvgContent(tg, buildCpuNpuTacho(cs, ppe, st));
}

function buildWifiBandTacho(bandIdx, ws, qType, bndCount) {
	ws = ws || {};
	var info = bandInfo[bandIdx] || { name: 'Band '+bandIdx, gaugeCol: '#888', sMax: 1000, sStep: 200, sDiv: 1, sCap: 'MBPS' };
	var col  = info.gaugeCol || '#888';
	var mbps = (ws.tx_mbps || 0) + (ws.rx_mbps || 0);
	var hwMbps = (ws.hw_tx_mbps || 0) + (ws.hw_rx_mbps || 0);
	if (hwMbps > mbps) mbps = hwMbps;
	var mbpsEst = false;
	if ((bndCount || 0) > 0 && (ws.air_mbps || 0) > mbps * 1.25) { mbps = ws.air_mbps; mbpsEst = true; }
	var retry = Number(ws.retry_pct) || 0;
	var bnd   = Number(bndCount) || 0;
	var sta   = Number(ws.stations) || 0;
	var sig   = Number(ws.avg_signal) || 0;
	var npu   = qType === 'npu';
	var max   = info.sMax || 1000;

	var pulsing = (_prevBandBnd[bandIdx] !== null && bnd > _prevBandBnd[bandIdx]);
	_prevBandBnd[bandIdx] = bnd;

	var CX = 150, CY = 150, TH0 = 150, TH1 = 390, SWEEP = 240;
	function pt(r, deg) { var a = deg * Math.PI / 180; return [CX + r * Math.cos(a), CY + r * Math.sin(a)]; }
	function theta(v) { return TH0 + (Math.max(0, Math.min(max, v)) / max) * SWEEP; }
	function arcPoly(r, dA, dB, steps) {
		var s = '', k, d, q;
		for (k = 0; k <= steps; k++) { d = dA + (dB - dA) * k / steps; q = pt(r, d); s += (k ? 'L' : '') + q[0].toFixed(2) + ' ' + q[1].toFixed(2) + ' '; }
		return s;
	}
	var p = [];

	var revSplit = TH0 + SWEEP * 0.85;
	p.push('<path d="M ' + arcPoly(106, TH0, revSplit, 44) + '" fill="none" stroke="#ff8c1a" stroke-width="2.5" stroke-linecap="round" opacity="0.7"/>');
	p.push('<path d="M ' + arcPoly(106, revSplit, TH1, 10) + '" fill="none" stroke="#ff3b30" stroke-width="2.5" stroke-linecap="round" opacity="0.85"/>');

	var minor = info.sStep / 5;
	for (var v = 0; v <= max + 0.5; v += minor) {
		var major = (Math.round(v) % info.sStep === 0), th = theta(v);
		var o = pt(104, th), inn = pt(major ? 92 : 98, th);
		p.push('<line x1="' + o[0].toFixed(1) + '" y1="' + o[1].toFixed(1) + '" x2="' + inn[0].toFixed(1) + '" y2="' + inn[1].toFixed(1) + '" stroke="' + (major ? col : '#5a6472') + '" stroke-width="' + (major ? 2 : 1.1) + '" stroke-linecap="round" opacity="' + (major ? 0.95 : 0.5) + '"/>');
		if (major) { var lp = pt(82, th); p.push('<text x="' + lp[0].toFixed(1) + '" y="' + (lp[1] + 4).toFixed(1) + '" text-anchor="middle" font-family="monospace" font-size="13" font-weight="700" fill="' + (v >= max * 0.85 ? '#ff6b60' : '#cfd3d8') + '">' + (v / info.sDiv) + '</text>'); }
	}
	p.push('<text x="150" y="128" text-anchor="middle" font-family="monospace" font-size="7.5" letter-spacing="1" fill="var(--soc-muted)">' + esc(info.sCap) + '</text>');

	var R_RTY = 73, NR = 16, rtyLit = Math.round(Math.min(1, retry / 30) * NR), redFrom = 13;
	for (var i = 0; i < NR; i++) {
		var a1 = TH0 + (i / NR) * SWEEP + 1.4, a2 = TH0 + ((i + 1) / NR) * SWEEP - 1.4;
		var on = i < rtyLit, red = i >= redFrom, rc = on ? (red ? '#ff4d4d' : '#ffcc00') : '#4a4620';
		p.push('<path d="M ' + arcPoly(R_RTY, a1, a2, 3) + '" fill="none" stroke="' + rc + '" stroke-width="5" stroke-linecap="round" opacity="' + (on ? 0.95 : 0.4) + '"/>');
	}
	p.push('<text x="150" y="214" text-anchor="middle" font-family="monospace" font-size="7.5" fill="' + (retry >= 24 ? '#ff4d4d' : '#ffcc00') + '" opacity="0.9">' + retry + '% RTY</text>');

	var hwOn = npu && bnd > 0;
	p.push('<circle cx="150" cy="150" r="52" fill="none" stroke="#00c8ff" stroke-width="2" opacity="' + (hwOn ? '0.5' : '0.18') + '"' + (hwOn ? ' style="animation:hw-breathe 2.4s ease-in-out infinite"' : '') + '/>');
	if (pulsing) p.push('<circle cx="150" cy="150" r="58" fill="none" stroke="#00c8ff" stroke-width="2.5" style="animation:sqm-pulse 1.2s ease-out forwards"/>');

	var bndOn = bnd > 0, inten = Math.min(1, bnd / 12), bndOp = bndOn ? (0.55 + inten * 0.45).toFixed(2) : '0.16';
	p.push('<path d="M ' + arcPoly(98, 40, 140, 36) + '" fill="none" stroke="#00c8ff" stroke-width="9" stroke-linecap="round" opacity="' + bndOp + '"' + (bndOn ? ' filter="url(#f-wbnd-' + (Number(bandIdx) || 0) + ')"' : '') + '/>');
	p.push('<text x="150" y="238" text-anchor="middle" font-family="monospace" font-size="8" font-weight="600" fill="' + (bndOn ? '#00c8ff' : '#556') + '" opacity="0.95">' + bnd + ' BND</text>');

	p.push('<text x="150" y="118" text-anchor="middle" font-family="monospace" font-size="10" font-weight="700" letter-spacing="1" fill="' + col + '">' + esc(String(info.name || '').toUpperCase()) + '</text>');
	var hwCol = hwOn ? '#00c8ff' : '#666';
	p.push('<text x="150" y="140" text-anchor="middle" font-family="monospace" font-size="7" letter-spacing="1" fill="' + hwCol + '">' + (hwOn ? 'HW ACCELERATED' : (npu ? 'NPU IDLE' : 'CPU PATH')) + '</text>');

	var nth = theta(mbps), tip = pt(96, nth), a = nth * Math.PI / 180, dx = Math.cos(a), dy = Math.sin(a), px = -dy, py = dx;
	var b1 = [CX + px * 5, CY + py * 5], b2 = [CX - px * 5, CY - py * 5], tail = [CX - dx * 20, CY - dy * 20];
	p.push('<polygon points="' + tip[0].toFixed(1) + ',' + tip[1].toFixed(1) + ' ' + b1[0].toFixed(1) + ',' + b1[1].toFixed(1) + ' ' + tail[0].toFixed(1) + ',' + tail[1].toFixed(1) + ' ' + b2[0].toFixed(1) + ',' + b2[1].toFixed(1) + '" fill="url(#f-wndl-' + (Number(bandIdx) || 0) + ')" filter="url(#f-wglow-' + (Number(bandIdx) || 0) + ')"/>');
	p.push('<circle cx="150" cy="150" r="12" fill="url(#f-whub-' + (Number(bandIdx) || 0) + ')" stroke="#ff7a2f" stroke-width="1.5"/>');
	p.push('<circle cx="150" cy="150" r="4" fill="#001417"/>');

	var lbl = mbps > 0 ? String(Math.round(mbps)) : (sta > 0 ? '0' : '—');
	p.push('<text x="150" y="176" text-anchor="middle" font-family="monospace" font-size="20" font-weight="700" fill="' + col + '"' + (mbps > 0 ? ' filter="url(#f-wsoft-' + (Number(bandIdx) || 0) + ')"' : '') + '>' + esc(lbl) + '</text>');
	var unitLbl = (mbpsEst && mbps > 0) ? 'MBPS (est)' : 'MBPS';
	var unitLs  = (mbpsEst && mbps > 0) ? '1' : '2';
	p.push('<text x="150" y="187" text-anchor="middle" font-family="monospace" font-size="7" letter-spacing="' + unitLs + '" fill="var(--soc-muted)">' + esc(unitLbl) + '</text>');
	p.push('<text x="150" y="226" text-anchor="middle" font-family="monospace" font-size="7.5" font-weight="600" fill="var(--soc-muted)">' + sta + ' STA' + (sta > 0 && sig ? '  ' + sig + ' dBm' : '') + '</text>');

	return p.join('');
}

function buildWifiBandSVG(bandIdx, ws, qType, ppe) {
	var idx      = Number(bandIdx) || 0;
	var bndCount = (ppe && ppe.bnd && Array.isArray(ppe.bnd.band_bnd)) ? (ppe.bnd.band_bnd[idx] || 0) : 0;
	return '<svg viewBox="30 30 240 240" xmlns="http://www.w3.org/2000/svg" overflow="hidden" style="width:100%;max-width:207px;display:block;margin:0 auto;'+GAUGE_VARS+'">' +
	'<defs>' +
	'<radialGradient id="f-wface-'+idx+'" cx="50%" cy="42%" r="72%"><stop offset="0%" stop-color="#1b2733"/><stop offset="55%" stop-color="#12161c"/><stop offset="100%" stop-color="#0a0c0f"/></radialGradient>' +
	'<radialGradient id="f-whub-'+idx+'" cx="50%" cy="50%" r="50%"><stop offset="0%" stop-color="#7dffff"/><stop offset="55%" stop-color="#00c8ff"/><stop offset="100%" stop-color="#053947"/></radialGradient>' +
	'<linearGradient id="f-wndl-'+idx+'" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#ffb060"/><stop offset="100%" stop-color="#ff5a1f"/></linearGradient>' +
	'<filter id="f-wglow-'+idx+'" x="-70%" y="-70%" width="240%" height="240%"><feGaussianBlur stdDeviation="2" result="b"/><feMerge><feMergeNode in="b"/><feMergeNode in="SourceGraphic"/></feMerge></filter>' +
	'<filter id="f-wsoft-'+idx+'" x="-70%" y="-70%" width="240%" height="240%"><feGaussianBlur stdDeviation="1.4" result="b"/><feMerge><feMergeNode in="b"/><feMergeNode in="SourceGraphic"/></feMerge></filter>' +
	'<filter id="f-wbnd-'+idx+'" x="-70%" y="-70%" width="240%" height="240%"><feGaussianBlur stdDeviation="4" result="b"/><feMerge><feMergeNode in="b"/><feMergeNode in="SourceGraphic"/></feMerge></filter>' +
	'</defs>' +
	'<circle cx="150" cy="150" r="108" fill="url(#f-wface-'+idx+')" stroke="var(--soc-border)" stroke-width="1"/>' +
	'<g id="wifi-tacho-'+idx+'">'+buildWifiBandTacho(idx, ws, qType, bndCount)+'</g>' +
	'<circle cx="150" cy="150" r="109" fill="none" stroke="#222222" stroke-width="2.5"/>' +
	'</svg>';
}

function updateWifiBandSVG(bandIdx, ws, qType, ppe) {
	var tg       = document.getElementById('wifi-tacho-'+bandIdx);
	var bndCount = (ppe && ppe.bnd && Array.isArray(ppe.bnd.band_bnd)) ? (ppe.bnd.band_bnd[bandIdx] || 0) : 0;
	if (tg) setSvgContent(tg, buildWifiBandTacho(bandIdx, ws, qType, bndCount));
	var bw = document.getElementById('wifi-banana-wrap-'+bandIdx);
	if (bw) setSvgContent(bw, buildWifiFramesBanana(bandIdx, ws));
}

function buildWifiFramesBanana(bandIdx, ws) {
	ws = ws || {};
	var info = bandInfo[bandIdx] || { rtyCol: '#888' };
	var col  = info.gaugeCol || info.rtyCol;
	var fps  = Number(ws.frames_ps) || 0;
	var id   = Number(bandIdx) || 0;

	var HX = 120, HY = 100, R_TICK = 90, R_LABEL = 66, R_VALARC = 86, R_FACE = 96;
	var TH0 = 202, TH1 = -22, SWEEP = TH0 - TH1;
	var MAX_FPS = 15000, REDLINE = 12000;
	function pt(r, deg) { var a = deg * Math.PI / 180; return [HX + r * Math.cos(a), HY - r * Math.sin(a)]; }
	function theta(f) { var v = Math.max(0, Math.min(MAX_FPS, f)); return TH0 - (v / MAX_FPS) * SWEEP; }
	function arcPoly(r, dA, dB, steps) {
		var s = '', i, d, q;
		for (i = 0; i <= steps; i++) { d = dA + (dB - dA) * i / steps; q = pt(r, d); s += (i ? 'L' : '') + q[0].toFixed(2) + ' ' + q[1].toFixed(2) + ' '; }
		return s;
	}

	var p = [];
	p.push('<defs>' +
		'<radialGradient id="f-face-' + id + '" cx="50%" cy="38%" r="75%"><stop offset="0%" stop-color="#20242b"/><stop offset="70%" stop-color="#14161b"/><stop offset="100%" stop-color="#0c0d10"/></radialGradient>' +
		'<filter id="f-fps-glow-' + id + '" x="-60%" y="-60%" width="220%" height="220%"><feGaussianBlur stdDeviation="2.2" result="b"/><feMerge><feMergeNode in="b"/><feMergeNode in="SourceGraphic"/></feMerge></filter>' +
		'<filter id="f-fps-ndl-' + id + '" x="-60%" y="-60%" width="220%" height="220%"><feGaussianBlur stdDeviation="1.6" result="b"/><feMerge><feMergeNode in="b"/><feMergeNode in="SourceGraphic"/></feMerge></filter>' +
		'<linearGradient id="f-needle-' + id + '" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#ff8a3d"/><stop offset="100%" stop-color="#ff2d20"/></linearGradient>' +
	'</defs>');
	var pFaceL = pt(R_FACE, 203);
	var faceD = 'M ' + arcPoly(R_FACE, 203, -23, 48) + 'Q 120 108 ' + pFaceL[0].toFixed(2) + ' ' + pFaceL[1].toFixed(2) + ' Z';
	p.push('<path d="' + faceD + '" fill="none" stroke="#222222" stroke-width="2.5" stroke-linejoin="round"/>');
	p.push('<path d="' + faceD + '" fill="url(#f-face-' + id + ')" stroke="var(--soc-border)" stroke-width="1" stroke-linejoin="round"/>');
	var revA = theta(REDLINE);
	p.push('<path d="M ' + arcPoly(93, TH0, revA, 40) + '" fill="none" stroke="#ff8c1a" stroke-width="2.5" stroke-linecap="round" opacity="0.7"/>');
	p.push('<path d="M ' + arcPoly(93, revA, TH1, 12) + '" fill="none" stroke="#ff3b30" stroke-width="2.5" stroke-linecap="round" opacity="0.85"/>');
	p.push('<path d="M ' + arcPoly(R_VALARC, TH0, TH1, 60) + '" fill="none" stroke="#31363f" stroke-width="4" stroke-linecap="round"/>');
	p.push('<path d="M ' + arcPoly(R_VALARC, theta(REDLINE), TH1, 20) + '" fill="none" stroke="#ff3b30" stroke-width="4" stroke-linecap="round" opacity="0.30"/>');
	if (fps > 0) {
		var litArc = (fps >= REDLINE) ? '#ff3b30' : col;
		p.push('<path d="M ' + arcPoly(R_VALARC, TH0, theta(fps), 60) + '" fill="none" stroke="' + litArc + '" stroke-width="4.5" stroke-linecap="round" filter="url(#f-fps-glow-' + id + ')"/>');
	}
	for (var v = 0; v <= MAX_FPS; v += 500) {
		var major = (v % 3000 === 0), th = theta(v), red = (v >= REDLINE);
		var len = major ? 15 : 8, o = pt(R_TICK, th), inn = pt(R_TICK - len, th);
		var lit = v <= fps, tc = lit ? (red ? '#ff3b30' : col) : '#3a3f47';
		p.push('<line x1="' + o[0].toFixed(2) + '" y1="' + o[1].toFixed(2) + '" x2="' + inn[0].toFixed(2) + '" y2="' + inn[1].toFixed(2) + '" stroke="' + tc + '" stroke-width="' + (major ? 2.4 : 1.4) + '" stroke-linecap="round" opacity="' + (lit ? 1 : 0.55) + '"/>');
	}
	[0, 3, 6, 9, 12, 15].forEach(function(k) {
		var lp = pt(R_LABEL, theta(k * 1000));
		p.push('<text x="' + lp[0].toFixed(1) + '" y="' + (lp[1] + 4).toFixed(1) + '" text-anchor="middle" font-family="monospace" font-weight="700" font-size="13" fill="' + (k >= 12 ? '#ff6b60' : '#cfd3d8') + '">' + k + '</text>');
	});
	p.push('<text x="120" y="70" text-anchor="middle" font-family="monospace" font-size="8.5" letter-spacing="1.5" fill="var(--soc-muted)">×1000 F/S</text>');
	p.push('<text x="120" y="90" text-anchor="middle" font-family="monospace" font-weight="700" font-size="15" fill="' + (fps > 0 ? (fps >= REDLINE ? '#ff3b30' : col) : 'var(--soc-muted)') + '">' + (fps > 0 ? esc(fmtK(fps)) : '—') + '</text>');
	var nth = theta(fps), tip = pt(82, nth), a = nth * Math.PI / 180;
	var dx = Math.cos(a), dy = -Math.sin(a), px = -dy, py = dx;
	var b1 = [HX + px * 4.5, HY + py * 4.5], b2 = [HX - px * 4.5, HY - py * 4.5], tail = [HX - dx * 16, HY - dy * 16];
	p.push('<polygon points="' + tip[0].toFixed(1) + ',' + tip[1].toFixed(1) + ' ' + b1[0].toFixed(1) + ',' + b1[1].toFixed(1) + ' ' + tail[0].toFixed(1) + ',' + tail[1].toFixed(1) + ' ' + b2[0].toFixed(1) + ',' + b2[1].toFixed(1) + '" fill="url(#f-needle-' + id + ')" filter="url(#f-fps-ndl-' + id + ')"/>');
	p.push('<circle cx="120" cy="100" r="9" fill="#1a1d22" stroke="#4a5058" stroke-width="1.5"/>');
	p.push('<circle cx="120" cy="100" r="3.4" fill="#2a2f37"/>');

	return '<svg viewBox="0 0 240 140" xmlns="http://www.w3.org/2000/svg" overflow="visible" style="width:100%;max-width:176px;display:block;margin:0 auto -16px;' + GAUGE_VARS + '">' +
		p.join('') + '</svg>';
}

function buildWifiTachoElements(wifi, ti, st, ppe) {
	var bands = (wifi && Array.isArray(wifi.bands)) ? wifi.bands : [];
	var fallbackType = (st && st.npu_loaded) ? 'npu' : 'dma';
	var elems = [];
	for (var b = 2; b >= 0; b--) {
		var ws = null;
		for (var j = 0; j < bands.length; j++) if (bands[j].band === b) { ws = bands[j]; break; }
		var txQ = getTxQueue(ti, b) || { type: fallbackType };
		var svgWrap = E('div', { 'id': 'wifi-svg-wrap-'+b });
		var bananaWrap = E('div', { 'id': 'wifi-banana-wrap-'+b });
		setSvgContent(bananaWrap, buildWifiFramesBanana(b, ws));
		var gaugeWrap = E('div');
		setSvgContent(gaugeWrap, buildWifiBandSVG(b, ws, txQ.type, ppe));
		svgWrap.appendChild(bananaWrap);
		svgWrap.appendChild(gaugeWrap);
		elems.push(svgWrap);
	}
	return elems;
}

function _ethLabel(iface) {
	var m = { wan:'WAN', lan1:'LAN 1', lan2:'LAN 2', lan3:'LAN 3', lan4:'LAN 4' };
	return m[iface] || iface.toUpperCase();
}
function _ethSpeed(speed) {
	if (!speed || speed <= 0) return 'NO LINK';
	if (speed >= 10000) return '10G';
	if (speed >= 5000)  return '5G';
	if (speed >= 2500)  return '2.5G';
	if (speed >= 1000)  return '1G';
	if (speed >= 100)   return '100M';
	return speed + 'M';
}
function _ethFmt(mbps) {
	if (mbps >= 100) return mbps.toFixed(0);
	if (mbps >= 10)  return mbps.toFixed(1);
	return mbps.toFixed(2);
}

function buildEthPortSVG(port, txMbps, rxMbps, ppe) {
	var iface    = String(port.iface || '');
	var isWan    = (iface === 'wan');
	var up       = !!port.up;
	var maxSc    = _maxEthMbps[iface] || 100;
	var barW     = 140;
	var txPct    = up ? Math.min(1, txMbps / maxSc) : 0;
	var rxPct    = up ? Math.min(1, rxMbps / maxSc) : 0;
	var txW      = (txPct * barW).toFixed(1);
	var rxW      = (rxPct * barW).toFixed(1);
	var txVal    = up ? _ethFmt(txMbps) : '--';
	var rxVal    = up ? _ethFmt(rxMbps) : '--';
	var label    = _ethLabel(iface);
	var spLbl    = _ethSpeed(up ? (Number(port.speed) || 0) : 0);
	var portClr  = up ? (isWan ? '#00ffff' : '#00ff00') : '#555';
	var dimOp    = up ? '1' : '0.4';
	// Footer: WAN shows wired BND (total minus per-band WiFi BND); LAN ports show per-port BND from bridge FDB match
	var footerTxt, footerClr;
	if (isWan) {
		if (up) {
			var bndTotal  = (ppe && ppe.bnd) ? (Number(ppe.bnd.total) || 0) : 0;
			var bandBnd   = (ppe && ppe.bnd && ppe.bnd.band_bnd) ? ppe.bnd.band_bnd : [0,0,0];
			var wifiBnd   = (Number(bandBnd[0])||0) + (Number(bandBnd[1])||0) + (Number(bandBnd[2])||0);
			var wiredBnd  = Math.max(0, bndTotal - wifiBnd);
			var unbTotal  = (ppe && ppe.unb) ? (Number(ppe.unb.total) || 0) : 0;
			var bandUnb   = (ppe && ppe.unb && ppe.unb.band_unb) ? ppe.unb.band_unb : [0,0,0];
			var wifiUnb   = (Number(bandUnb[0])||0) + (Number(bandUnb[1])||0) + (Number(bandUnb[2])||0);
			var wiredUnb  = Math.max(0, unbTotal - wifiUnb);
			footerTxt = 'BND: ' + wiredBnd + '  UNB: ' + wiredUnb;
			footerClr = '#00c8ff';
		} else {
			footerTxt = '';
			footerClr = '#555';
		}
	} else {
		var portIdx  = {lan1:0, lan2:1, lan3:2, lan4:3}[iface];
		var bndPort  = (ppe && ppe.bnd && ppe.bnd.port_bnd) ? (Number(ppe.bnd.port_bnd[portIdx]) || 0) : 0;
		footerTxt = 'BND: ' + bndPort;
		footerClr = bndPort > 0 ? '#00c8ff' : '#555';
	}

	return '<svg viewBox="0 0 240 90" xmlns="http://www.w3.org/2000/svg" style="width:100%;display:block;'+GAUGE_VARS+'">' +
	'<rect x="1" y="1" width="238" height="88" rx="6" fill="none" stroke="#222222" stroke-width="2.5"/>' +
	'<rect x="3" y="3" width="234" height="84" rx="5" fill="var(--soc-card-bg)" stroke="var(--soc-border)" stroke-width="1"/>' +
	'<text x="16" y="16" fill="'+portClr+'" font-size="12" font-weight="700" font-family="monospace">'+esc(label)+'</text>' +
	'<text x="234" y="16" text-anchor="end" fill="'+portClr+'" font-size="10" font-family="monospace">'+esc(spLbl)+'</text>' +
	'<line x1="12" y1="21" x2="229" y2="21" stroke="#333" stroke-width="0.5"/>' +
	'<text x="12" y="35" fill="#00c8ff" font-size="9" font-family="monospace" letter-spacing="1" opacity="'+dimOp+'">TX</text>' +
	'<rect x="30" y="26" width="'+barW+'" height="13" rx="3" fill="var(--soc-border)" opacity="'+dimOp+'"/>' +
	(txPct > 0 ? '<rect x="30" y="26" width="'+txW+'" height="13" rx="3" fill="#00c8ff" opacity="'+dimOp+'"/>' : '') +
	'<text x="218" y="35" text-anchor="end" fill="var(--soc-text)" font-size="10" font-weight="700" font-family="monospace" opacity="'+dimOp+'">'+esc(txVal)+'</text>' +
	'<text x="234" y="35" text-anchor="end" fill="var(--soc-muted)" font-size="7" font-family="monospace" opacity="'+dimOp+'">Mb</text>' +
	'<text x="12" y="59" fill="#ff6b35" font-size="9" font-family="monospace" letter-spacing="1" opacity="'+dimOp+'">RX</text>' +
	'<rect x="30" y="50" width="'+barW+'" height="13" rx="3" fill="var(--soc-border)" opacity="'+dimOp+'"/>' +
	(rxPct > 0 ? '<rect x="30" y="50" width="'+rxW+'" height="13" rx="3" fill="#ff6b35" opacity="'+dimOp+'"/>' : '') +
	'<text x="218" y="59" text-anchor="end" fill="var(--soc-text)" font-size="10" font-weight="700" font-family="monospace" opacity="'+dimOp+'">'+esc(rxVal)+'</text>' +
	'<text x="234" y="59" text-anchor="end" fill="var(--soc-muted)" font-size="7" font-family="monospace" opacity="'+dimOp+'">Mb</text>' +
	'<text x="120" y="80" text-anchor="middle" fill="'+footerClr+'" font-size="7.5" font-family="monospace">'+esc(footerTxt)+'</text>' +
	'</svg>';
}

function updateEthPortSVG(port, txMbps, rxMbps, ppe) {
	var wrap = document.getElementById('eth-port-svg-' + port.iface);
	if (wrap) setSvgContent(wrap, buildEthPortSVG(port, txMbps, rxMbps, ppe));
}

function buildEthGaugeRow(ethPorts, ppe) {
	var wrap = E('div', { 'class': 'eth-gauge-wrap', 'id': 'eth-gauge-wrap' });
	ethPorts.forEach(function(p) {
		var div = E('div', { 'id': 'eth-port-svg-' + p.iface, 'style': 'flex:1;min-width:140px' });
		setSvgContent(div, buildEthPortSVG(p, 0, 0, ppe));
		wrap.appendChild(div);
	});
	return wrap;
}

function renderCompassCards(cs, jitter, wan, bridge, mode) {
	jitter = jitter || {}; wan = wan || {}; bridge = bridge || {};

	var rawBridgeDrops = bridge.tx_dropped || 0;
	var bridgeDelta = (_prevBridgeDrops !== null && rawBridgeDrops >= _prevBridgeDrops) ? (rawBridgeDrops - _prevBridgeDrops) : 0;
	_prevBridgeDrops = rawBridgeDrops;
	var northVal   = cs.npuActive ? 'ACTIVE' : (cs.hwEnabled ? 'IDLE' : 'CPU PATH');
	var northColor = cs.npuActive ? '#00c8ff' : (cs.hwEnabled ? '#888' : '#ff6b35');
	var northSub   = mode === 'ap'
		? 'CPU: '+cs.cpuPct+'%  |  Bridge drops Δ: '+bridgeDelta
		: 'CPU: '+cs.cpuPct+'%  |  WAN: '+cs.wanMbps+' Mbps';

	var eastVal, eastSub;
	if (mode === 'router') {
		eastVal = cs.eastAlarm ? '+'+cs.errDelta+' ERROR'+(cs.errDelta>1?'S':'') : 'CLEAN';
		eastSub = cs.eastAlarm
			? 'RX Δ: +'+cs.rxErrDelta+' ('+(wan.rx_errors||0)+')  TX Δ: +'+cs.txErrDelta+' ('+(wan.tx_errors||0)+')'
			: (cs.errCount > 0
				? 'Δ: 0  |  Total RX: '+(wan.rx_errors||0)+'  TX: '+(wan.tx_errors||0)
				: 'RX errors: 0  TX errors: 0');
	} else {
		var ws = cs.worstSignal;
		eastVal = cs.wbDelta.length === 0 ? 'NO CLIENTS'
		        : ws === 0               ? 'NO DATA'
		        : ws < -82               ? 'POOR'
		        : ws < -75               ? 'WEAK'
		        :                          'CLEAN';
		var bnames = ['2.4G','5G','6G'];
		eastSub = cs.wbDelta.length > 0
			? 'Signal: '+cs.wbDelta.map(function(b){ return (bnames[b.band]||('B'+b.band))+': '+b.signal+' dBm'; }).join('  |  ')
			: 'No connected clients';
	}
	var eastColor = cs.eastColor;

	var hb = cs.hwBuf || {};
	var tokSuffix  = hb.tokTotal > 0 ? ' | Tok: '+hb.tokUsed+'/'+hb.tokTotal : '';
	var pleSuffix  = hb.pleFree > 0 ? ' | PLE: '+hb.pleFree+(hb.pleFree < 128 ? ' '+_('LOW') : '') : '';
	var southVal   = hb.activeDrop ? _('DROPPING') : ((hb.pleFree > 0 && hb.pleFree < 32) ? _('PLE CRIT') : ((hb.pleFree > 0 && hb.pleFree < 128) ? _('PLE LOW') : _('HEALTHY')));
	var southColor = hb.activeDrop ? '#ff4444' : ((hb.pleFree > 0 && hb.pleFree < 32) ? '#ff4444' : ((hb.pleFree > 0 && hb.pleFree < 128) ? '#ffa000' : (hb.color || '#00cc44')));
	var southSub   = hb.feSupported
		? 'PSE Δ: '+hb.pseDelta+' CDM Δ: '+hb.cdmHwfDelta+' | PPE: '+hb.ppePct+'% BND ('+hb.ppeBound+'/'+hb.ppeTotal+')'+tokSuffix+pleSuffix
		: 'PPE: '+hb.ppePct+'% BND ('+hb.ppeBound+'/'+hb.ppeTotal+')'+tokSuffix+pleSuffix+' | FE: N/A';

	var latVal   = cs.latMs > 0 ? cs.latMs.toFixed(1)+'ms' : (jitter.available===false ? 'N/A' : '---');
	var latColor = cs.latColor;
	var latSub   = jitter.available === false
		? 'Jitter monitor disabled'
		: 'Jitter: '+(jitter.jitter||0).toFixed(1)+'ms  |  '+(jitter.samples||0)+' samples  |  '+(jitter.target||'auto');

	function card(title, val, color, sub) {
		return E('div', { 'class': 'compass-card' }, [
			E('div', { 'class': 'compass-card-title' }, [ title ]),
			E('div', { 'class': 'compass-card-value', 'style': 'color:'+color }, [ val ]),
			E('div', { 'class': 'compass-card-sub' }, [ sub ])
		]);
	}

	return E('div', { 'class': 'compass-cards', 'id': 'compass-cards' }, [
		card('NPU Path',    northVal, northColor, northSub),
		card('Integrity',   eastVal,  eastColor,  eastSub),
		card('Latency',     latVal,   latColor,   latSub),
		card('HW Buffer',   southVal, southColor, southSub)
	]);
}

function updateCompassCards(cs, jitter, wan, bridge, mode) {
	var cards = document.getElementById('compass-cards');
	if (!cards) return;
	var divs = cards.querySelectorAll('.compass-card');
	if (divs.length < 4) return;

	jitter = jitter || {}; wan = wan || {}; bridge = bridge || {};

	function setCard(div, val, color, sub) {
		var v = div.querySelector('.compass-card-value');
		var s = div.querySelector('.compass-card-sub');
		if (v) { v.textContent=val; v.style.color=color; }
		if (s) s.textContent=sub;
	}

	var rawBridgeDrops2 = bridge.tx_dropped || 0;
	var bridgeDelta2 = (_prevBridgeDrops !== null && rawBridgeDrops2 >= _prevBridgeDrops) ? (rawBridgeDrops2 - _prevBridgeDrops) : 0;
	_prevBridgeDrops = rawBridgeDrops2;

	setCard(divs[0], cs.npuActive?'ACTIVE':(cs.hwEnabled?'IDLE':'CPU PATH'),
		cs.npuActive?'#00c8ff':(cs.hwEnabled?'#888':'#ff6b35'),
		mode==='ap'
			?'CPU: '+cs.cpuPct+'%  |  Bridge drops Δ: '+bridgeDelta2
			:'CPU: '+cs.cpuPct+'%  |  WAN: '+cs.wanMbps+' Mbps');

	if (mode === 'router') {
		setCard(divs[1], cs.eastAlarm?'+'+cs.errDelta+' ERROR'+(cs.errDelta>1?'S':''):'CLEAN',
			cs.eastColor,
			cs.eastAlarm
				? 'RX Δ: +'+cs.rxErrDelta+' ('+(wan.rx_errors||0)+')  TX Δ: +'+cs.txErrDelta+' ('+(wan.tx_errors||0)+')'
				: (cs.errCount > 0
					? 'Δ: 0  |  Total RX: '+(wan.rx_errors||0)+'  TX: '+(wan.tx_errors||0)
					: 'RX errors: 0  TX errors: 0'));
	} else {
		var ws2 = cs.worstSignal;
		var bnames2 = ['2.4G','5G','6G'];
		setCard(divs[1],
			cs.wbDelta.length === 0 ? 'NO CLIENTS'
			: ws2 === 0             ? 'NO DATA'
			: ws2 < -82             ? 'POOR'
			: ws2 < -75             ? 'WEAK'
			:                         'CLEAN',
			cs.eastColor,
			cs.wbDelta.length > 0
				? 'Signal: '+cs.wbDelta.map(function(b){ return (bnames2[b.band]||('B'+b.band))+': '+b.signal+' dBm'; }).join('  |  ')
				: 'No connected clients');
	}

	var latVal = cs.latMs > 0 ? cs.latMs.toFixed(1)+'ms' : (jitter.available===false?'N/A':'---');
	setCard(divs[2], latVal, cs.latColor,
		jitter.available === false
			? 'Jitter monitor disabled'
			: 'Jitter: '+(jitter.jitter||0).toFixed(1)+'ms  |  '+(jitter.samples||0)+' samples  |  '+(jitter.target||'auto'));

	var hb = cs.hwBuf || {};
	var tokSuffix2 = hb.tokTotal > 0 ? ' | Tok: '+hb.tokUsed+'/'+hb.tokTotal : '';
	var pleSuffix2 = hb.pleFree > 0 ? ' | PLE: '+hb.pleFree+(hb.pleFree < 128 ? ' '+_('LOW') : '') : '';
	setCard(divs[3],
		hb.activeDrop ? _('DROPPING') : ((hb.pleFree > 0 && hb.pleFree < 32) ? _('PLE CRIT') : ((hb.pleFree > 0 && hb.pleFree < 128) ? _('PLE LOW') : _('HEALTHY'))),
		hb.activeDrop ? '#ff4444' : ((hb.pleFree > 0 && hb.pleFree < 32) ? '#ff4444' : ((hb.pleFree > 0 && hb.pleFree < 128) ? '#ffa000' : (hb.color||'#00cc44'))),
		hb.feSupported
			? 'PSE Δ: '+hb.pseDelta+' CDM Δ: '+hb.cdmHwfDelta+' | PPE: '+hb.ppePct+'% BND ('+hb.ppeBound+'/'+hb.ppeTotal+')'+tokSuffix2+pleSuffix2
			: 'PPE: '+hb.ppePct+'% BND ('+hb.ppeBound+'/'+hb.ppeTotal+')'+tokSuffix2+pleSuffix2+' | FE: N/A');
}

// ---- Wave 8/9 Deep Telemetry & Pure AP (Dumb AP) Control ----

function w89Kv(k, v, color) {
	var vAttrs = color ? { 'class': 'w89-v', 'style': 'color:' + color } : { 'class': 'w89-v' };
	return E('div', { 'class': 'w89-kv' }, [
		E('span', { 'class': 'w89-k' }, [ k ]),
		E('span', vAttrs, [ String(v == null ? '—' : v) ])
	]);
}

function renderNpuHartsCard(nh) {
	nh = nh || {};
	var ndbg = nh.ndbg || {};
	var sh = nh.selfheal || {};
	var em = nh.emlsr || {};
	var tel = nh.telemetry || {};

	var pillText = _('UNAVAILABLE'), pillCls = 'w89-pill w89-muted';
	if (ndbg.available) {
		if (ndbg.total_traps > 0 || (sh.stall_mask || 0) > 0) {
			pillText = _('TRAP/STALL');
			pillCls = 'w89-pill w89-err';
		} else if ((sh.bypass_mask || 0) > 0) {
			pillText = _('BYPASS') + ' 0x' + (sh.bypass_mask || 0).toString(16);
			pillCls = 'w89-pill w89-warn';
		} else {
			pillText = ndbg.version || _('ONLINE');
			pillCls = 'w89-pill w89-ok';
		}
	}

	var now = Date.now() / 1000;
	var dt = (_prevHartTs > 0 && now > _prevHartTs) ? (now - _prevHartTs) : 0;
	var harts = Array.isArray(ndbg.harts) ? ndbg.harts : [];
	var tiles = [];
	for (var i = 0; i < harts.length; i++) {
		var h = harts[i];
		var prevB = _prevHartBeats[h.id];
		var rateStr = '';
		if (dt > 0 && prevB != null && h.beat >= prevB) {
			var r = Math.round((h.beat - prevB) / dt);
			rateStr = '+' + fmtK(r) + '/s';
		} else {
			rateStr = fmtK(h.beat);
		}
		_prevHartBeats[h.id] = h.beat;
		var hasTrap = (h.traps || 0) > 0 || h.trap_unstable;
		var trapTip = hasTrap
			? ('mcause=' + (h.mcause || '0x0') + ' mepc=' + (h.mepc || '0x0') + ' mtval=' + (h.mtval || '0x0') + ' ra=' + (h.ra || '0x0') + ' sp=' + (h.sp || '0x0'))
			: '';
		var tileKids = [
			E('div', { 'style': 'display:flex;justify-content:space-between;font-weight:700;color:' + (hasTrap ? '#ff6b6b' : '#00c8ff') }, [
				E('span', {}, [ 'H' + h.id + ' ' + (h.loop || '----') ]),
				E('span', { 'style': 'color:' + (hasTrap ? '#ff6b6b' : '#2cff72') }, [ hasTrap ? ('T:' + h.traps) : rateStr ])
			]),
			E('div', { 'style': 'color:#8a909b;font-size:9px;margin-top:2px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis' }, [ h.role || '' ]),
			E('div', { 'style': 'color:#7a808b;font-size:9px;margin-top:1px' }, [
				'ISR:' + fmtK(h.isr) + ' M:' + fmtK(h.mails)
			])
		];
		if (hasTrap) {
			tileKids.push(E('div', { 'style': 'color:#ff8080;font-size:8px;margin-top:2px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis' }, [
				'mc:' + (h.mcause || '0x0') + ' pc:' + (h.mepc || '0x0')
			]));
		}
		tiles.push(E('div', { 'class': 'w89-hart' + (hasTrap ? ' w89-hart-trap' : ''), 'title': trapTip }, tileKids));
	}
	if (harts.length > 0) _prevHartTs = now;

	var body = [];
	if (tiles.length > 0) {
		body.push(E('div', { 'class': 'w89-hart-grid' }, tiles));
	} else {
		body.push(E('div', { 'class': 'w89-sub' }, [ _('ZeroOS-NPU-rs debugfs (ndbg) not present on this firmware.') ]));
	}

	body.push(E('div', { 'style': 'margin-top:8px' }, [
		w89Kv(_('W3 Self-Heal'), sh.w3_present ? ('wd=' + fmtK(sh.wd_beat) + ' bypass=0x' + (sh.bypass_mask || 0).toString(16) + ' stall=0x' + (sh.stall_mask || 0).toString(16)) : _('N/A')),
		w89Kv(_('eMLSR Armed / Entries'), em.available ? (em.armed + ' / ' + em.entries + ' (' + _('slots') + ' ' + em.slots + ')') : _('N/A')),
		w89Kv(_('TLM RX / TX / Lost'), tel.available ? (fmtK(tel.rx) + ' / ' + fmtK(tel.tx) + ' / ' + fmtK(tel.lost_total)) : _('N/A'), (tel.lost_total || 0) > 0 ? '#ffb32c' : null),
		w89Kv(_('NDBG SRAM / TDMA Full'), ndbg.available ? (fmtK(ndbg.sram_used) + 'B (' + ndbg.sram_allocs + ') / ' + ndbg.tdma_tx_full) : _('N/A'))
	]));

	return E('div', { 'class': 'w89-card' }, [
		E('div', { 'class': 'w89-hdr' }, [
			E('span', { 'class': 'w89-title' }, [ _('ZeroOS-NPU-rs 8-Hart Matrix') ]),
			E('span', { 'class': pillCls }, [ pillText ])
		])
	].concat(body));
}

function renderAiQosCard(aq) {
	aq = aq || {};
	var cfg = aq.config || {};
	var rt = aq.runtime || {};
	var pg = aq.ppe_genl || {};
	var bm = rt.bpf_metrics || {};

	var st = rt.state || 'not_running';
	var pillCls = 'w89-pill w89-muted', pillText = _('NOT RUNNING');
	if (st === 'running') { pillCls = 'w89-pill w89-ok'; pillText = _('RUNNING') + ' (' + (cfg.mode || 'fused') + ')'; }
	else if (st === 'dry_run') { pillCls = 'w89-pill w89-warn'; pillText = _('DRY-RUN'); }
	else if (st === 'stale') { pillCls = 'w89-pill w89-warn'; pillText = _('STALE') + ' (' + (rt.age_sec || 0) + 's)'; }
	else if (st === 'stopped') { pillCls = 'w89-pill w89-muted'; pillText = _('STOPPED'); }

	var bindParams = (pg.ppe_bind_rate != null)
		? (pg.ppe_bind_rate + ' pps | TCP ' + (pg.ppe_bnd_age_tcp || 0) + 's / UDP ' + (pg.ppe_bnd_age_udp || 0) + 's')
		: _('N/A');

	var rwOk = (pg.reweight_ok || 0) + (pg.reweight_pending_ok || 0);
	var rwTot = rwOk + (pg.reweight_miss || 0) + (pg.reweight_err || 0);
	var rwRate = rwTot > 0 ? (' (' + (rwOk * 100 / rwTot).toFixed(1) + '%)') : '';

	return E('div', { 'class': 'w89-card' }, [
		E('div', { 'class': 'w89-hdr' }, [
			E('span', { 'class': 'w89-title' }, [ _('xr-ai-qos & PPE Genl') ]),
			E('span', { 'class': pillCls }, [ pillText ])
		]),
		w89Kv(_('Active / Isolated Hosts'), (rt.active_hosts || 0) + ' / ' + (rt.isolated_hosts || 0), (rt.isolated_hosts || 0) > 0 ? '#ffb32c' : null),
		w89Kv(_('AQM Congested / MIB13'), (rt.aqm_congested ? _('YES') : _('NO')) + ' / ' + (rt.mib13 || '0x0'), rt.aqm_congested ? '#ff6b6b' : '#2cff72'),
		w89Kv(_('BPF Seen / Class / DSCP'), fmtK(bm.pkts_seen) + ' / ' + fmtK(bm.classified) + ' / ' + fmtK(bm.dscp_rewrites)),
		w89Kv(_('PPE Genl Reweight (ok/pend/miss/err)'), (pg.reweight_ok || 0) + '/' + (pg.reweight_pending_ok || 0) + '/' + (pg.reweight_miss || 0) + '/' + (pg.reweight_err || 0) + rwRate, (pg.reweight_err || 0) > 0 ? '#ff6b6b' : null),
		w89Kv(_('PPE Host Migrate (ok/skip)'), (pg.migrate_host_ok || 0) + ' / ' + (pg.migrate_host_skipped || 0)),
		w89Kv(_('PPE Bind Rate & Aging'), bindParams)
	]);
}

function renderSoeIpsecCard(soe) {
	soe = soe || {};
	var xf = soe.xfrm_stats || {};
	var pillCls = 'w89-pill w89-muted', pillText = _('IDLE');
	if (soe.tunnel_active) {
		pillCls = (xf.total_errors || 0) > 0 ? 'w89-pill w89-warn' : 'w89-pill w89-ok';
		pillText = _('TUNNEL ACTIVE');
	} else if (soe.hw_present) {
		pillCls = 'w89-pill w89-ok';
		pillText = _('HW READY (IDLE)');
	}

	return E('div', { 'class': 'w89-card' }, [
		E('div', { 'class': 'w89-hdr' }, [
			E('span', { 'class': 'w89-title' }, [ _('SOE IPsec Offload') ]),
			E('span', { 'class': pillCls }, [ pillText ])
		]),
		w89Kv(_('SOE Hardware Engine'), soe.hw_present ? _('Detected (AN7581 SOE)') : _('Not detected')),
		w89Kv(_('Tunnel Device'), soe.tunnel_active ? (soe.dev || '—') : _('No active SA')),
		w89Kv(_('Endpoints'), soe.tunnel_active ? ((soe.local || '?') + ' ↔ ' + (soe.remote || '?')) : '—'),
		w89Kv(_('SPI Out / In'), soe.tunnel_active ? ((soe.spi_out || '—') + ' / ' + (soe.spi_in || '—')) : '—'),
		w89Kv(_('XFRM Errors (In / Out / Total)'), xf.available ? ((xf.in_errors || 0) + ' / ' + (xf.out_errors || 0) + ' / ' + (xf.total_errors || 0)) : _('N/A'), (xf.total_errors || 0) > 0 ? '#ff6b6b' : '#2cff72'),
		w89Kv(_('XFRM NoState / SeqErr'), xf.available ? (((xf.in_no_states || 0) + (xf.out_no_states || 0)) + ' / ' + ((xf.in_state_seq_err || 0) + (xf.out_state_seq_err || 0))) : _('N/A'))
	]);
}

function renderPleTokenCard(ti) {
	ti = ti || {};
	var pleFree = Number(ti.ple_free) || 0;
	var hifUsed = Number(ti.hif_used) || 0;
	var hifRes = Number(ti.hif_reserved) || 0;
	var tokUsed = Number(ti.tokens_used) || 0;
	var tokTotal = Number(ti.tokens_total) || 0;
	var wedTok = Number(ti.wed_token_count) || 0;

	var pillCls = 'w89-pill w89-muted', pillText = _('N/A');
	var barCol = '#2cff72';
	if (ti.ple_available || pleFree > 0) {
		if (pleFree > 0 && pleFree < 32) { pillCls = 'w89-pill w89-err'; pillText = _('PLE CRITICAL'); barCol = '#ff4444'; }
		else if (pleFree > 0 && pleFree < 128) { pillCls = 'w89-pill w89-warn'; pillText = _('PLE LOW'); barCol = '#ffb32c'; }
		else { pillCls = 'w89-pill w89-ok'; pillText = _('PLE HEALTHY'); }
	}
	var tokPct = tokTotal > 0 ? Math.min(100, Math.round(tokUsed * 100 / tokTotal)) : 0;
	var txq = Array.isArray(ti.tx_queues) ? ti.tx_queues : [];
	var qSummary = txq.length > 0
		? txq.map(function(q) { return 'B' + q.band + ':' + String(q.type || '?').toUpperCase() + '(' + (q.queued || 0) + '/' + (q.ndesc || 0) + ')'; }).join(' ')
		: _('N/A');

	return E('div', { 'class': 'w89-card' }, [
		E('div', { 'class': 'w89-hdr' }, [
			E('span', { 'class': 'w89-title' }, [ _('MT7996 PLE & Token Watermark') ]),
			E('span', { 'class': pillCls }, [ pillText ])
		]),
		w89Kv(_('PLE Free Pages'), pleFree > 0 ? (pleFree + ' ' + _('pages')) : _('N/A'), barCol),
		w89Kv(_('HIF Used / Reserved'), (hifRes > 0 || hifUsed > 0) ? (hifUsed + ' / ' + hifRes) : _('N/A')),
		w89Kv(_('Token Pool Used / Total'), tokTotal > 0 ? (tokUsed + ' / ' + tokTotal + ' (' + tokPct + '%)') : _('N/A')),
		E('div', { 'class': 'w89-bar-bg' }, [
			E('div', { 'class': 'w89-bar-fill', 'style': 'width:' + tokPct + '%;background:' + (tokPct > 85 ? '#ff4444' : (tokPct > 65 ? '#ffb32c' : '#00c8ff')) })
		]),
		w89Kv(_('WED Tokens / NPU Offload'), wedTok + ' / ' + (ti.npu_offload_active ? _('ACTIVE') : _('OFF'))),
		w89Kv(_('Per-Band TX Queues'), qSummary)
	]);
}

function renderWave89Section(snap) {
	snap = snap || {};
	return E('div', { 'class': 'w89-grid', 'id': 'wave89-telemetry-grid' }, [
		renderNpuHartsCard(snap.npu_harts),
		renderAiQosCard(snap.ai_qos),
		renderSoeIpsecCard(snap.soe_ipsec),
		renderPleTokenCard(snap.token_info)
	]);
}

function updateWave89Section(snap) {
	var cur = document.getElementById('wave89-telemetry-grid');
	if (cur && cur.parentNode) {
		cur.parentNode.replaceChild(renderWave89Section(snap), cur);
	}
}

function openApRollbackModal(res) {
	var rem = res.rollback_sec || 90;
	var timerId = null;
	var countdownEl = E('strong', { 'style': 'color:#ffb32c;font-family:monospace' }, [ rem + 's' ]);
	var newUrl = res.target_ip ? ('http://' + res.target_ip + '/cgi-bin/luci') : '';

	function stopTimer() {
		if (timerId) { clearInterval(timerId); timerId = null; }
	}

	timerId = setInterval(function() {
		rem--;
		if (rem <= 0) {
			stopTimer();
			countdownEl.textContent = '0s (' + _('auto-reverting...') + ')';
			callRevertApMode().finally(function() { ui.hideModal(); });
		} else {
			countdownEl.textContent = rem + 's';
		}
	}, 1000);

	var nodes = [
		E('p', {}, [
			_('Pure AP mode has been applied. Confirm connectivity within '),
			countdownEl,
			_(' or the router will automatically revert to the saved Router-mode backup.')
		])
	];
	if (newUrl) {
		nodes.push(E('p', { 'style': 'font-family:monospace' }, [
			_('New management URL: '),
			E('a', { 'href': newUrl, 'target': '_blank', 'rel': 'noopener' }, [ newUrl ])
		]));
	}
	nodes.push(E('div', { 'class': 'right', 'style': 'margin-top:14px;display:flex;gap:8px;justify-content:flex-end' }, [
		E('button', {
			'class': 'btn cbi-button-negative',
			'click': function() {
				stopTimer();
				callRevertApMode().then(function() {
					ui.hideModal();
					ui.addNotification(null, E('p', _('Reverted to Router mode.')), 'info');
				});
			}
		}, [ _('Revert Now') ]),
		E('button', {
			'class': 'btn cbi-button-positive',
			'click': function() {
				stopTimer();
				callConfirmApMode().then(function() {
					ui.hideModal();
					ui.addNotification(null, E('p', _('Pure AP mode confirmed and saved.')), 'info');
				});
			}
		}, [ _('Confirm Keep Pure AP') ])
	]));
	ui.showModal(_('Confirm Pure AP Mode'), nodes);
}

function openApModeWizard(apState) {
	apState = apState || {};
	var isAp = (apState.current_mode === 'ap' && apState.dhcp_lan_ignore);
	if (isAp) {
		ui.showModal(_('Restore Router Mode'), [
			E('p', {}, [ _('Restore saved Router-mode UCI configuration (re-enables LAN DHCP, WAN interface, and original br-lan ports)?') ]),
			E('div', { 'class': 'right', 'style': 'margin-top:12px;display:flex;gap:8px;justify-content:flex-end' }, [
				E('button', { 'class': 'btn', 'click': ui.hideModal }, [ _('Cancel') ]),
				E('button', {
					'class': 'btn cbi-button-action',
					'click': function() {
						callApplyApMode('router', 'static', '', '', '', '', 0).then(function(res) {
							ui.hideModal();
							if (res && res.error)
								ui.addNotification(null, E('p', res.error), 'error');
							else
								ui.addNotification(null, E('p', _('Router mode restored. Reconnect if IP changed.')), 'info');
						});
					}
				}, [ _('Restore Router Mode') ])
			])
		]);
		return;
	}

	var protoSel = E('select', { 'class': 'cbi-input-select' }, [
		E('option', { 'value': 'static', 'selected': 'selected' }, [ _('Static IPv4 (Recommended)') ]),
		E('option', { 'value': 'dhcp' }, [ _('DHCP Client (Upstream Router)') ])
	]);
	var ipIn = E('input', { 'type': 'text', 'class': 'cbi-input-text', 'value': apState.lan_ipaddr || '192.168.1.2', 'placeholder': '192.168.1.2' });
	var maskIn = E('input', { 'type': 'text', 'class': 'cbi-input-text', 'value': apState.lan_netmask || '255.255.255.0' });
	var gwIn = E('input', { 'type': 'text', 'class': 'cbi-input-text', 'value': apState.lan_gateway || '192.168.1.1', 'placeholder': '192.168.1.1' });
	var dnsIn = E('input', { 'type': 'text', 'class': 'cbi-input-text', 'value': apState.lan_dns || '192.168.1.1', 'placeholder': '192.168.1.1' });
	var mergeChk = E('input', { 'type': 'checkbox', 'checked': 'checked' });
	var staticBox = E('div', { 'style': 'display:flex;flex-direction:column;gap:6px;margin-top:8px' }, [
		E('label', {}, [ _('LAN IPv4: '), ipIn ]),
		E('label', {}, [ _('Netmask: '), maskIn ]),
		E('label', {}, [ _('Gateway: '), gwIn ]),
		E('label', {}, [ _('DNS: '), dnsIn ])
	]);
	protoSel.addEventListener('change', function() {
		staticBox.style.display = (protoSel.value === 'static') ? 'flex' : 'none';
	});

	var warns = Array.isArray(apState.warnings) ? apState.warnings : [];
	var warnNodes = warns.length > 0
		? [ E('div', { 'class': 'alert-item alert-warning' }, [ _('Topology warnings detected: ') + warns.join(', ') + '. ' + _('Backup will be saved before applying.') ]) ]
		: [];

	var body = warnNodes.concat([
		E('p', {}, [ _('Switching to Pure AP (Dumb AP) disables LAN DHCP/RA, disables WAN routing, backs up current Router config to /etc/flowsense/router-mode.backup.json, and starts a 90-second auto-rollback safety window.') ]),
		E('label', {}, [ _('Management Address Mode: '), protoSel ]),
		staticBox,
		E('label', { 'style': 'display:flex;align-items:center;gap:6px;margin-top:8px' }, [ mergeChk, _('Bridge WAN port into br-lan (all ports act as LAN)') ]),
		E('div', { 'class': 'right', 'style': 'margin-top:14px;display:flex;gap:8px;justify-content:flex-end' }, [
			E('button', { 'class': 'btn', 'click': ui.hideModal }, [ _('Cancel') ]),
			E('button', {
				'class': 'btn cbi-button-action',
				'click': function() {
					callApplyApMode(
						'ap', protoSel.value, ipIn.value, maskIn.value, gwIn.value, dnsIn.value, mergeChk.checked ? 1 : 0
					).then(function(res) {
						ui.hideModal();
						if (res && res.error) {
							ui.addNotification(null, E('p', res.error), 'error');
						} else {
							openApRollbackModal(res || {});
						}
					});
				}
			}, [ _('Apply Pure AP Mode') ])
		])
	]);
	ui.showModal(_('Switch to Pure AP (Dumb AP) Mode'), body);
}

function renderApModeControl(apState) {
	apState = apState || {};
	var isAp = (apState.current_mode === 'ap' && apState.dhcp_lan_ignore);
	return E('div', { 'id': 'ap-mode-control', 'style': 'display:inline-flex;align-items:center;gap:8px' }, [
		E('span', { 'class': 'mode-badge ' + (isAp ? 'mode-ap' : 'mode-router') }, [ isAp ? _('PURE AP') : _('ROUTER') ]),
		E('button', {
			'type': 'button',
			'class': 'btn cbi-button-neutral',
			'click': function() { openApModeWizard(apState); }
		}, [ isAp ? _('Restore Router Mode...') : _('Pure AP Mode...') ])
	]);
}

function fmtOrDash(v) {
	return (v === null || v === undefined || v === '') ? '—' : String(v);
}

function fmtBytesOrDash(b) {
	if (b === null || b === undefined || typeof b !== 'number' || !isFinite(b))
		return '—';
	if (b >= 1048576) return (b / 1048576).toFixed(1) + ' MiB';
	if (b >= 1024) return (b / 1024).toFixed(0) + ' KiB';
	return b + ' B';
}

function fmtKiBOrDash(k) {
	if (k === null || k === undefined || typeof k !== 'number' || !isFinite(k))
		return '—';
	return (k / 1024).toFixed(1) + ' MiB (' + k + ' KiB)';
}

function socKvItem(label, value) {
	return E('div', { 'class': 'soc-kv-item' }, [
		E('div', { 'class': 'soc-kv-label' }, [ String(label) ]),
		E('div', { 'class': 'soc-kv-val' }, [ fmtOrDash(value) ])
	]);
}

function buildSocHardwareSection(snap) {
	snap = snap || {};
	var st = snap.status || {};
	var fe = snap.frame_engine || {};
	var ti = snap.token_info || {};

	var gdmKeys = ['gdm1', 'gdm2', 'gdm4'];
	var gdmRows = gdmKeys.map(function(k) {
		var g = fe[k] || {};
		return E('tr', {}, [
			E('td', {}, [ k.toUpperCase() ]),
			E('td', {}, [ fmtOrDash(g.tx) ]),
			E('td', {}, [ fmtOrDash(g.tx_drop) ]),
			E('td', {}, [ fmtOrDash(g.rx) ]),
			E('td', {}, [ fmtOrDash(g.rx_drop) ])
		]);
	});

	var npuQueues = Array.isArray(ti.npu_queues) ? ti.npu_queues : [];
	var queueRows = npuQueues.length > 0
		? npuQueues.map(function(q) {
			return E('tr', {}, [
				E('td', {}, [ 'npu_rx' + fmtOrDash(q.queue) ]),
				E('td', {}, [ fmtOrDash(q.ndesc) ]),
				E('td', {}, [ fmtOrDash(q.queued) ]),
				E('td', {}, [ fmtOrDash(q.head) ]),
				E('td', {}, [ fmtOrDash(q.tail) ])
			]);
		})
		: [ E('tr', {}, [ E('td', { 'colspan': '5', 'class': 'soc-muted' }, [ _('No NPU queue data') ]) ]) ];

	var npuClkMhz = (st.npu_clock && st.npu_clock > 0) ? (st.npu_clock / 1e6).toFixed(1) + ' MHz' : '—';
	var lastPc = (st.npu_last_pc !== undefined && st.npu_last_pc !== null) ? String(st.npu_last_pc) : '—';

	var regions = Array.isArray(st.memory_regions) ? st.memory_regions : [];
	var regionRows = regions.length > 0
		? regions.map(function(r) {
			return E('tr', {}, [
				E('td', {}, [ fmtOrDash(r.name) ]),
				E('td', {}, [ fmtOrDash(r.start) ]),
				E('td', {}, [ fmtOrDash(r.end) ]),
				E('td', {}, [ fmtOrDash(r.size) ])
			]);
		})
		: [ E('tr', {}, [ E('td', { 'colspan': '4', 'class': 'soc-muted' }, [ _('No reserved memory regions') ]) ]) ];

	return E('div', { 'id': 'soc-hw-section' }, [
		E('div', { 'class': 'soc-section-title' }, [ _('NPU Core, Clock & Watchdog') ]),
		E('div', { 'class': 'soc-kv-grid' }, [
			socKvItem(_('NPU Cores'), st.npu_cores),
			socKvItem(_('NPU Clock'), npuClkMhz),
			socKvItem(_('WDT Events'), st.npu_wdt_events),
			socKvItem(_('Recovery OK'), st.npu_recovery_ok),
			socKvItem(_('Recovery Fail'), st.npu_recovery_fail),
			socKvItem(_('Recovering'), st.npu_recovering ? _('Yes') : _('No')),
			socKvItem(_('Last WDT Core'), st.npu_last_wdt_core),
			socKvItem(_('Last PC'), lastPc),
			socKvItem(_('Last Recovery'), st.npu_last_recovery_ms !== undefined ? st.npu_last_recovery_ms + ' ms' : '—')
		]),

		E('div', { 'class': 'soc-section-title' }, [ _('Frame Engine GDM Counters') ]),
		E('div', { 'class': 'soc-panel' }, [
			E('table', { 'class': 'soc-table' }, [
				E('thead', {}, [ E('tr', {}, [
					E('th', {}, [ _('MAC') ]),
					E('th', {}, [ _('TX') ]),
					E('th', {}, [ _('TX Drop') ]),
					E('th', {}, [ _('RX') ]),
					E('th', {}, [ _('RX Drop') ])
				]) ]),
				E('tbody', {}, gdmRows)
			])
		]),

		E('div', { 'class': 'soc-section-title' }, [ _('NPU RX Ring Queues') ]),
		E('div', { 'class': 'soc-panel' }, [
			E('table', { 'class': 'soc-table' }, [
				E('thead', {}, [ E('tr', {}, [
					E('th', {}, [ _('Queue') ]),
					E('th', {}, [ _('NDesc') ]),
					E('th', {}, [ _('Queued') ]),
					E('th', {}, [ _('Head') ]),
					E('th', {}, [ _('Tail') ])
				]) ]),
				E('tbody', {}, queueRows)
			])
		]),

		E('div', { 'class': 'soc-section-title' }, [ _('NPU Reserved Memory Regions') ]),
		E('div', { 'class': 'soc-panel' }, [
			E('table', { 'class': 'soc-table' }, [
				E('thead', {}, [ E('tr', {}, [
					E('th', {}, [ _('Region') ]),
					E('th', {}, [ _('Start') ]),
					E('th', {}, [ _('End') ]),
					E('th', {}, [ _('Size') ])
				]) ]),
				E('tbody', {}, regionRows)
			])
		])
	]);
}

function buildSocOverviewSection(ov) {
	if (!ov) {
		return E('div', { 'id': 'soc-overview-section' }, [
			E('div', { 'class': 'soc-section-title' }, [ _('Control Plane & Isolation Slices') ]),
			E('div', { 'class': 'soc-panel soc-muted' }, [
				_overviewError ? _('Overview RPC unavailable.') : _('Loading overview...')
			])
		]);
	}

	var ln = ov.legacy_netfilter || {};
	var nfClean = !ln.br_netfilter && !ln.ip_tables && !ln.ebtables && !ln.ip_set;
	var nfBadges = [
		E('span', { 'class': 'soc-badge ' + (nfClean ? 'soc-badge-ok' : 'soc-badge-bad') }, [
			nfClean ? _('PURE NFTABLES') : _('LEGACY NETFILTER DETECTED')
		]),
		E('span', { 'class': 'soc-badge ' + (ln.br_netfilter ? 'soc-badge-bad' : 'soc-badge-ok') }, [ 'br_netfilter: ' + (ln.br_netfilter ? 'ON' : 'off') ]),
		E('span', { 'class': 'soc-badge ' + (ln.ip_tables ? 'soc-badge-bad' : 'soc-badge-ok') }, [ 'ip_tables: ' + (ln.ip_tables ? 'ON' : 'off') ]),
		E('span', { 'class': 'soc-badge ' + (ln.ebtables ? 'soc-badge-bad' : 'soc-badge-ok') }, [ 'ebtables: ' + (ln.ebtables ? 'ON' : 'off') ]),
		E('span', { 'class': 'soc-badge ' + (ln.ip_set ? 'soc-badge-bad' : 'soc-badge-ok') }, [ 'ip_set: ' + (ln.ip_set ? 'ON' : 'off') ])
	];

	var mi = ov.meminfo || {};
	var g = ov.gates || {};
	var slices = ov.slices || {};
	var sliceOrder = ['ctl', 'obs', 'wifi-ctl', 'sys-ctl', 'app', 'app/proxy', 'app/vpn', 'app/dns'];
	var sliceRows = sliceOrder.map(function(name) {
		var s = slices[name] || {};
		return E('tr', {}, [
			E('td', {}, [ name ]),
			E('td', {}, [ fmtOrDash(s.cpuset_cpus) ]),
			E('td', {}, [ fmtOrDash(s.cpu_weight) ]),
			E('td', {}, [ fmtOrDash(s.cpu_max) ]),
			E('td', {}, [ fmtBytesOrDash(s.mem_current_b) ]),
			E('td', {}, [ fmtBytesOrDash(s.mem_high_b) ]),
			E('td', {}, [ fmtBytesOrDash(s.mem_max_b) ]),
			E('td', {}, [ fmtOrDash(s.oom_kill) ]),
			E('td', {}, [ fmtOrDash(s.pids_current) + ' / ' + fmtOrDash(s.pids_max) ])
		]);
	});

	return E('div', { 'id': 'soc-overview-section' }, [
		E('div', { 'class': 'soc-section-title' }, [ _('Netfilter Purity') ]),
		E('div', { 'class': 'soc-panel' }, nfBadges),

		E('div', { 'class': 'soc-section-title' }, [ _('Memory Overview') ]),
		E('div', { 'class': 'soc-kv-grid' }, [
			socKvItem('MemTotal', fmtKiBOrDash(mi.mem_total_kib)),
			socKvItem('MemAvailable', fmtKiBOrDash(mi.mem_available_kib)),
			socKvItem('Shmem', fmtKiBOrDash(mi.shmem_kib)),
			socKvItem('SUnreclaim', fmtKiBOrDash(mi.s_unreclaim_kib)),
			socKvItem('SwapTotal', fmtKiBOrDash(mi.swap_total_kib))
		]),

		E('div', { 'class': 'soc-section-title' }, [ _('Offload Gate & Marks') ]),
		E('div', { 'class': 'soc-panel' }, [
			E('div', { 'style': 'margin-bottom:8px' }, [
				E('span', { 'class': 'soc-badge soc-badge-info' }, [ 'mode: ' + fmtOrDash(g.effective_mode) ]),
				E('span', { 'class': 'soc-badge ' + (g.soe_exempt ? 'soc-badge-ok' : 'soc-badge-warn') }, [ 'soe_exempt: ' + (g.soe_exempt ? 'true' : 'false') ]),
				E('span', { 'class': 'soc-badge ' + (g.flow_cls_state_present ? 'soc-badge-ok' : 'soc-badge-warn') }, [ 'flow_cls_state: ' + (g.flow_cls_state_present ? 'present' : 'absent') ]),
				E('span', { 'class': 'soc-badge ' + (g.xr_aiqos_cfg_pinned ? 'soc-badge-ok' : 'soc-badge-warn') }, [ 'xr_aiqos_cfg: ' + (g.xr_aiqos_cfg_pinned ? 'pinned' : 'absent') ]),
				E('span', { 'class': 'soc-badge ' + (g.ai_qos_status_present ? 'soc-badge-ok' : 'soc-badge-warn') }, [ 'ai_qos_status: ' + (g.ai_qos_status_present ? 'present' : 'absent') ])
			]),
			E('div', { 'class': 'soc-kv-grid' }, [
				socKvItem('effective_mask', g.effective_mask),
				socKvItem('effective_mark', g.effective_mark),
				socKvItem('dae_ct_mask', g.dae_ct_mask),
				socKvItem('dae_ct_mark', g.dae_ct_mark),
				socKvItem('ai_mask', g.ai_mask),
				socKvItem('ai_mark', g.ai_mark),
				socKvItem('dae_offload_mask', g.dae_offload_mask),
				socKvItem('dae_offload_mark', g.dae_offload_mark)
			])
		]),

		E('div', { 'class': 'soc-section-title' }, [ _('xr-cgroup2 Isolation Slices') ]),
		E('div', { 'class': 'soc-panel' }, [
			E('table', { 'class': 'soc-table' }, [
				E('thead', {}, [ E('tr', {}, [
					E('th', {}, [ _('Slice') ]),
					E('th', {}, [ 'cpuset.cpus' ]),
					E('th', {}, [ 'cpu.weight' ]),
					E('th', {}, [ 'cpu.max' ]),
					E('th', {}, [ 'mem.current' ]),
					E('th', {}, [ 'mem.high' ]),
					E('th', {}, [ 'mem.max' ]),
					E('th', {}, [ 'oom_kill' ]),
					E('th', {}, [ _('pids (cur / max)') ])
				]) ]),
				E('tbody', {}, sliceRows)
			])
		])
	]);
}

function updateSocHardwareSection(snap) {
	var old = document.getElementById('soc-hw-section');
	if (old && old.parentNode)
		old.parentNode.replaceChild(buildSocHardwareSection(snap), old);
}

function updateSocOverviewSection(ov) {
	var old = document.getElementById('soc-overview-section');
	if (old && old.parentNode)
		old.parentNode.replaceChild(buildSocOverviewSection(ov), old);
}

function stopOverviewPolling() {
	if (_overviewPollOn && _overviewPollFn) {
		try { poll.remove(_overviewPollFn); } catch (e) {}
		_overviewPollOn = false;
	}
}

function fetchOverviewOnce() {
	if (_overviewInFlight)
		return Promise.resolve();
	_overviewInFlight = true;
	return callGetPluginOverview().then(function(ov) {
		_overviewInFlight = false;
		_overviewError = (ov == null);
		if (ov != null)
			_lastOverview = ov;
		if (_activeTab === 'soc')
			updateSocOverviewSection(_lastOverview);
	}).catch(function() {
		_overviewInFlight = false;
		_overviewError = true;
		if (_activeTab === 'soc')
			updateSocOverviewSection(_lastOverview);
	});
}

function startOverviewPolling() {
	if (!_overviewPollFn) {
		_overviewPollFn = function() {
			if (!document.getElementById('fs-tab-soc')) {
				stopOverviewPolling();
				return Promise.resolve();
			}
			if (_activeTab !== 'soc' || (typeof document !== 'undefined' && document.hidden))
				return Promise.resolve();
			return fetchOverviewOnce();
		};
	}
	fetchOverviewOnce();
	if (!_overviewPollOn) {
		poll.add(_overviewPollFn, 5);
		_overviewPollOn = true;
	}
}

return view.extend({
	load: function() {
		return callGetSnapshot();
	},

	render: function(snap) {
		injectCSS();
		stopOverviewPolling();
		_overviewError = false;
		_overviewInFlight = false;
		_activeTab = 'flowsense';
		snap = snap || {};
		_lastSnapshot = snap;
		var st=snap.status||{}, ppe=snap.ppe||{}, ti=snap.token_info||{}, fe=snap.frame_engine||{};
		var dm=snap.device_mode||{}, bypass=snap.npu_bypass||{}, wan=snap.wan_health||{};
		var jitter=snap.jitter||{}, alertData=snap.conflict_alerts||{};
		var wifi=snap.wifi_stats||{}, bridge=snap.bridge_stats||{};
		var flo=snap.flow_offload||{}, eth=snap.eth_stats||{};
		var mode = dm.mode || 'router';

		var hwBuf = hwBufferState(fe, ppe, ti);
		var cs = compassState(bypass, hwBuf, jitter, wan, wifi, mode);

		var compassSvgWrap = E('div', { 'class': 'compass-svg-wrap', 'id': 'compass-svg-wrap' });
		setSvgContent(compassSvgWrap, buildCompassSVG(cs, mode, ppe));

		var cnWrap = E('div', { 'id': 'cpu-npu-svg-wrap', 'style': 'flex-shrink:0' });
		setSvgContent(cnWrap, buildCpuNpuCompassSVG(cs, ppe, st));

		var tab1Pane = E('div', { 'id': 'fs-tab-flowsense' }, [
			renderConflictAlerts(alertData),
			E('div',{'class':'cbi-section'},[
				E('div', { 'class': 'compass-wrap' }, [
					cnWrap,
					compassSvgWrap
				].concat(buildWifiTachoElements(wifi, ti, st, ppe))),
				renderCompassCards(cs, jitter, wan, bridge, mode),
				buildEthGaugeRow((eth && Array.isArray(eth.ports)) ? eth.ports : [], ppe),
				renderModeBanner(dm),
				E('div',{'style':'display:flex;align-items:center;justify-content:space-evenly;margin-top:10px;flex-wrap:wrap;gap:12px;width:100%'},[
					E('label',{'style':'display:flex;align-items:center;gap:6px;font-size:13px'},[
						E('span',{'id':'flow-offload-badge','class':'offload-badge '+(flo.enabled?'offload-on':'offload-off')},[ _('HW Flow Offload') ]),
						renderFlowOffloadSelect(flo.enabled)
					]),
					renderApModeControl(snap.ap_mode)
				]),
				renderWave89Section(snap),
				E('div',{'style':'margin-top:12px'}, renderPpeTerminal(ppe))
			])
		]);

		var tab2Pane = E('div', { 'id': 'fs-tab-soc', 'style': 'display:none' }, [
			buildSocHardwareSection(snap),
			buildSocOverviewSection(_lastOverview)
		]);

		var tabBtn1 = E('button', { 'type': 'button', 'class': 'fs-tab-btn active', 'id': 'fs-tab-btn-flowsense' }, [ _('FlowSense') ]);
		var tabBtn2 = E('button', { 'type': 'button', 'class': 'fs-tab-btn', 'id': 'fs-tab-btn-soc' }, [ _('SoC / Slices') ]);

		function updateFlowSenseTab(d) {
			var st=d.status||{}, ppe=d.ppe||{}, ti=d.token_info||{}, fe=d.frame_engine||{};
			var dm=d.device_mode||{}, bypass=d.npu_bypass||{}, wan=d.wan_health||{};
			var jitter=d.jitter||{}, alertData=d.conflict_alerts||{};
			var wifi=d.wifi_stats||{}, bridge=d.bridge_stats||{};
			var flo=d.flow_offload||{}, eth=d.eth_stats||{};
			var mode = dm.mode || 'router';

			var hwBuf = hwBufferState(fe, ppe, ti);
			var cs = compassState(bypass, hwBuf, jitter, wan, wifi, mode);
			updateCompassSVG(cs, mode, ppe);
			updateCompassCards(cs, jitter, wan, bridge, mode);
			updateCpuNpuCompassSVG(cs, ppe, st);

			var wbands = (wifi && Array.isArray(wifi.bands)) ? wifi.bands : [];
			var wFallback = st.npu_loaded ? 'npu' : 'dma';
			for (var wb = 0; wb < 3; wb++) {
				var wws = null;
				for (var wj = 0; wj < wbands.length; wj++) if (wbands[wj].band === wb) { wws = wbands[wj]; break; }
				updateWifiBandSVG(wb, wws, (getTxQueue(ti, wb) || { type: wFallback }).type, ppe);
			}

			var alertWrap = document.getElementById('conflict-alerts');
			if (alertWrap && alertWrap.parentNode) {
				alertWrap.parentNode.replaceChild(renderConflictAlerts(alertData), alertWrap);
			}

			var flb = document.getElementById('flow-offload-badge');
			if (flb) flb.className = 'offload-badge ' + (flo.enabled ? 'offload-on' : 'offload-off');
			var fls = document.getElementById('flow-offload-select');
			if (fls && !fls.matches(':focus')) fls.value = (flo.enabled ? '1' : '0');

			var apc = document.getElementById('ap-mode-control');
			if (apc && apc.parentNode)
				apc.parentNode.replaceChild(renderApModeControl(d.ap_mode), apc);
			updateWave89Section(d);

			var ethPorts = (eth && Array.isArray(eth.ports)) ? eth.ports : [];
			var now = Date.now() / 1000;
			ethPorts.forEach(function(p) {
				var prev = _prevEthBytes[p.iface];
				var txMbps = 0, rxMbps = 0;
				if (prev && prev.time) {
					var dt = now - prev.time;
					if (dt > 0) {
						txMbps = Math.max(0, (p.tx_bytes - prev.tx) * 8 / dt / 1e6);
						rxMbps = Math.max(0, (p.rx_bytes - prev.rx) * 8 / dt / 1e6);
					}
				}
				_prevEthBytes[p.iface] = { tx: p.tx_bytes, rx: p.rx_bytes, time: now };
				if (!_maxEthMbps[p.iface] || txMbps > _maxEthMbps[p.iface]) _maxEthMbps[p.iface] = Math.max(txMbps, 100);
				if (rxMbps > _maxEthMbps[p.iface]) _maxEthMbps[p.iface] = rxMbps;
				updateEthPortSVG(p, txMbps, rxMbps, ppe);
			});

			var tb = document.getElementById('ppe-terminal-body');
			if (tb) { tb.textContent = ''; tb.appendChild(buildPpeTerminalBody(ppe)); }
		}

		function switchTab(tab) {
			_activeTab = tab;
			if (tab === 'soc') {
				tabBtn1.className = 'fs-tab-btn';
				tabBtn2.className = 'fs-tab-btn active';
				tab1Pane.style.display = 'none';
				tab2Pane.style.display = '';
				updateSocHardwareSection(_lastSnapshot);
				startOverviewPolling();
			} else {
				tabBtn1.className = 'fs-tab-btn active';
				tabBtn2.className = 'fs-tab-btn';
				tab1Pane.style.display = '';
				tab2Pane.style.display = 'none';
				stopOverviewPolling();
				if (_lastSnapshot)
					updateFlowSenseTab(_lastSnapshot);
			}
		}

		tabBtn1.addEventListener('click', function() { switchTab('flowsense'); });
		tabBtn2.addEventListener('click', function() { switchTab('soc'); });

		var view = E('div',{'class':'cbi-map'},[
			E('h2',{},[ _('Airoha FlowSense') ]),
			E('div', { 'class': 'fs-tabs' }, [ tabBtn1, tabBtn2 ]),
			tab1Pane,
			tab2Pane
		]);

		poll.add(L.bind(function() {
			if (typeof document !== 'undefined' && document.hidden)
				return Promise.resolve();
			return callGetSnapshot().then(L.bind(function(d) {
				injectCSS();
				d = d || {};
				_lastSnapshot = d;
				if (_activeTab === 'soc')
					updateSocHardwareSection(d);
				else
					updateFlowSenseTab(d);
			},this));
		},this), 5);

		return view;
	},

	handleSaveApply: null, handleSave: null, handleReset: null
});
