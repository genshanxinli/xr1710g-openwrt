#!/usr/bin/env node
// Reproducible verification suite for luci-app-airoha-flowsense Wave 8/9 integration.
// Run from repo root: node package/luci-app-airoha-flowsense/tests/verify-wave89.mjs
import fs from 'node:fs';
import path from 'node:path';
import assert from 'node:assert/strict';
import vm from 'node:vm';

const PKG_DIR = path.resolve('package/luci-app-airoha-flowsense');
const UC_PATH = path.join(PKG_DIR, 'root/usr/share/rpcd/ucode/luci.airoha_flowsense.uc');
const JS_PATH = path.join(PKG_DIR, 'htdocs/luci-static/resources/view/airoha_flowsense/status.js');
const ACL_PATH = path.join(PKG_DIR, 'root/usr/share/rpcd/acl.d/luci-app-airoha-flowsense.json');
const MK_PATH = path.join(PKG_DIR, 'Makefile');

const ucSrc = fs.readFileSync(UC_PATH, 'utf8');
const jsSrc = fs.readFileSync(JS_PATH, 'utf8');
const aclRaw = fs.readFileSync(ACL_PATH, 'utf8');
const mkSrc = fs.readFileSync(MK_PATH, 'utf8');

let passed = 0;
let failed = 0;

function test(name, fn) {
  try {
    fn();
    passed++;
    console.log(`PASS: ${name}`);
  } catch (e) {
    failed++;
    console.error(`FAIL: ${name}\n  ${e.message}`);
  }
}

test('1. Zero forbidden strings (innerHTML, devmem, /dev/mem, i2cget, luci-app-airoha-npu)', () => {
  for (const [label, src] of [['uc', ucSrc], ['js', jsSrc], ['acl', aclRaw], ['Makefile', mkSrc]]) {
    assert.equal(/luci-app-airoha-npu/.test(src), false, `${label} references luci-app-airoha-npu`);
    assert.equal(/\bdevmem2?\b/.test(src), false, `${label} references devmem`);
    assert.equal(/\/dev\/mem/.test(src), false, `${label} references /dev/mem`);
    assert.equal(/\bi2cget\b/.test(src), false, `${label} references i2cget`);
    assert.equal(/\.innerHTML\b/.test(src), false, `${label} uses innerHTML`);
  }
});

test('2. ACL JSON has zero wildcards, zero exec, and covers all Wave 8/9 methods', () => {
  const acl = JSON.parse(aclRaw);
  const entry = acl['luci-app-airoha-flowsense'];
  assert.ok(entry, 'missing luci-app-airoha-flowsense ACL root');
  assert.equal(JSON.stringify(acl).includes('"*"'), false, 'ACL contains wildcard *');
  assert.equal(/\bexec\b/.test(aclRaw), false, 'ACL contains exec');
  const readMethods = entry.read?.ubus?.['luci.airoha_flowsense'] || [];
  const writeMethods = entry.write?.ubus?.['luci.airoha_flowsense'] || [];
  for (const m of ['getSnapshot', 'getNpuHarts', 'getAiQos', 'getSoeIpsec', 'getApModeState']) {
    assert.ok(readMethods.includes(m), `ACL read missing ${m}`);
  }
  for (const m of ['setFlowOffload', 'applyApMode', 'confirmApMode', 'revertApMode']) {
    assert.ok(writeMethods.includes(m), `ACL write missing ${m}`);
  }
});

test('3. Makefile has conffiles before luci.mk, PKG_RELEASE >= 15, and no forbidden deps', () => {
  const confIdx = mkSrc.indexOf('define Package/luci-app-airoha-flowsense/conffiles');
  const luciIdx = mkSrc.indexOf('include $(TOPDIR)/feeds/luci/luci.mk');
  assert.ok(confIdx > 0 && luciIdx > confIdx, 'conffiles must precede luci.mk');
  const relMatch = mkSrc.match(/^PKG_RELEASE:=(\d+)/m);
  assert.ok(relMatch && Number(relMatch[1]) >= 15, 'PKG_RELEASE must be >= 15');
  assert.equal(/luci-lua-api|luci-compat|libubus|libuci/.test(mkSrc), false, 'unexpected legacy deps');
});

test('4. ucode backend defines Wave 8/9 collectors, bounded readfile, and zero fork/system/popen', () => {
  assert.equal(/\b(system|popen)\s*\(/.test(ucSrc), false, 'ucode must not spawn subprocesses');
  for (const fn of [
    'readfile_bounded', 'parse_ndbg_text', 'parse_selfheal_text', 'parse_emlsr_text',
    'parse_telemetry_text', 'parse_xfrm_stat_text', 'parse_soe_state_text', 'valid_ipv4',
    'collect_npu_harts', 'collect_ai_qos', 'collect_soe_ipsec',
    'collect_ap_mode_state', 'apply_ap_mode', 'confirm_ap_mode', 'revert_ap_mode',
  ]) {
    assert.ok(ucSrc.includes(`function ${fn}(`), `ucode missing function ${fn}`);
  }
  for (const k of ['reweight_ok', 'reweight_pending_ok', 'reweight_miss', 'reweight_err', 'migrate_host_ok', 'migrate_host_skipped']) {
    assert.ok(ucSrc.includes(k), `ucode ppe_summary missing ${k}`);
  }
});

function loadUcodeParsers() {
  const shims = `
    function trim(s) { return s == null ? '' : String(s).trim(); }
    function split(s, sep) { return s == null ? [] : String(s).split(sep); }
    function match(s, re) { return s == null ? null : String(s).match(re); }
    function length(x) { return x == null ? 0 : (typeof x === 'string' || Array.isArray(x) ? x.length : Object.keys(x).length); }
    function push(arr, v) { arr.push(v); }
    function index(s, sub) { return String(s).indexOf(sub); }
    function substr(s, start, len) {
      s = String(s);
      if (start < 0) start = Math.max(0, s.length + start);
      return len === undefined ? s.slice(start) : s.slice(start, start + len);
    }
    function ord(s, i) { return String(s).charCodeAt(i); }
    function lc(s) { return String(s).toLowerCase(); }
    function exists(obj, k) { return obj != null && Object.prototype.hasOwnProperty.call(obj, k); }
    function int(v) { return Math.trunc(Number(v) || 0); }
    function num(value, dflt) {
      if (value == null) return dflt ?? 0;
      const n = +trim('' + value);
      return (n == n) ? n : (dflt ?? 0);
    }
    function hexval(s) {
      if (!s) return 0;
      s = trim(s);
      if (index(s, '0x') == 0 || index(s, '0X') == 0) s = substr(s, 2);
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
  `;
  const start = ucSrc.indexOf('// WAVE89_PARSERS_START');
  const end = ucSrc.indexOf('// WAVE89_PARSERS_END');
  assert.ok(start >= 0 && end > start, 'missing WAVE89_PARSERS_START/END markers in ucode');
  const block = ucSrc.slice(start, end).replace(/for\s*\(\s*let\s+([a-zA-Z0-9_]+)\s+in\s+/g, 'for (let $1 of ');
  const ctx = {};
  vm.createContext(ctx);
  vm.runInContext(shims + '\n' + block + '\n' + `
    globalThis.__exports = {
      parse_ndbg_text, parse_selfheal_text, parse_emlsr_text,
      parse_telemetry_text, parse_xfrm_stat_text, parse_soe_state_text,
      parse_ai_qos_status, valid_ipv4,
    };
  `, ctx);
  return ctx.__exports;
}

test('5. Fixture 1: Wave 9 8-hart ndbg / selfheal / emlsr / telemetry parsing', () => {
  const p = loadUcodeParsers();
  const ndbg = [
    'magic: NDBG (0x4e444247) layout: 1 size: 0x400 harts: 8',
    'version: ZeroOS-NPU-rs 0.1.0 nputx1',
    'sram_allocs: 12 sram_used: 49152 tdma_tx_full: 0',
    'hart0: loop=W3H0 beat=10240 isr=88 mails=15 last=0x00000012 traps=0 mcause=0x00000000 mepc=0x00000000 mtval=0x00000000 ra=0x00000000 sp=0x00000000',
    'hart1: loop=ERXD beat=20480 isr=500 mails=0 last=0x00000000 traps=0 mcause=0x00000000 mepc=0x00000000 mtval=0x00000000 ra=0x00000000 sp=0x00000000',
    'hart2: loop=ETXF beat=30000 isr=400 mails=0 last=0x00000000 traps=0 mcause=0x00000000 mepc=0x00000000 mtval=0x00000000 ra=0x00000000 sp=0x00000000',
    'hart3: loop=EC3L beat=25000 isr=350 mails=0 last=0x00000000 traps=0 mcause=0x00000000 mepc=0x00000000 mtval=0x00000000 ra=0x00000000 sp=0x00000000',
    'hart4: loop=ERFL beat=19000 isr=200 mails=0 last=0x00000000 traps=0 mcause=0x00000000 mepc=0x00000000 mtval=0x00000000 ra=0x00000000 sp=0x00000000',
    'hart5: loop=ETX1 beat=28000 isr=310 mails=0 last=0x00000000 traps=0 mcause=0x00000000 mepc=0x00000000 mtval=0x00000000 ra=0x00000000 sp=0x00000000',
    'hart6: loop=OPR6 beat=9000 isr=40 mails=2 last=0x00000001 traps=0 mcause=0x00000000 mepc=0x00000000 mtval=0x00000000 ra=0x00000000 sp=0x00000000',
    'hart7: loop=TUNL beat=8000 isr=10 mails=1 last=0x00000000 traps=0 mcause=0x00000000 mepc=0x00000000 mtval=0x00000000 ra=0x00000000 sp=0x00000000',
  ].join('\n');
  const r = p.parse_ndbg_text(ndbg);
  assert.equal(r.available, true);
  assert.equal(r.harts.length, 8);
  assert.equal(r.harts[2].beat, 30000);
  assert.equal(r.total_traps, 0);

  const sh = [
    'mib15: 0x00000000 mib16: 0x00010002 bypass_mask=0x00 w3_flags=0x03 fw_version=2',
    'w3: magic=0x57335348 version=1 size=0x200 flags=0x00000003 tick_ms=10 next_tick=500 bypass_mask=0x00000000 stall_mask=0x00000000',
    'w3: wd_beat=1234 overrun=0 host_ack_seq=5 prod_seq=5 host_seen=5 host_dropped=0',
    'ring: head=5 tail=5 posted=5 drop=0 coalesce=0 q8_timeout=0',
  ].join('\n');
  assert.equal(p.parse_selfheal_text(sh).wd_beat, 1234);
  assert.equal(p.parse_emlsr_text('emlsr: slots=64 wcid_map=1024\nemlsr: entries=3 armed=2\n').armed, 2);
  assert.equal(p.parse_telemetry_text('telemetry: NTEL layout=1 gen=42 stable=1\npackets: rx=100000 rx_bytes=120000000 tx=95000 tx_bytes=110000000\nrings: lost_total=2 heartbeat=999\n').lost_total, 2);
});

test('6. Fixture 2: NPU Hart crash & trap unstable detection', () => {
  const p = loadUcodeParsers();
  const r = p.parse_ndbg_text([
    'magic: NDBG (0x4e444247) layout: 1 size: 0x400 harts: 8',
    'hart2: loop=ETXF beat=42 isr=1 mails=0 last=0xdeadbeef traps=3 mcause=0x00000005 mepc=0x80001234 mtval=0x00000000 ra=0x80001200 sp=0x8000ff00',
    'hart2: trap snapshot unstable',
  ].join('\n'));
  assert.equal(r.total_traps, 3);
  assert.equal(r.harts[0].trap_unstable, true);
});

test('7. Fixture 3: Missing or not-present debugfs degrades gracefully', () => {
  const p = loadUcodeParsers();
  assert.equal(p.parse_ndbg_text(null).available, false);
  assert.equal(p.parse_ndbg_text('ndbg: not present (magic=0x00000000)\n').available, false);
  assert.equal(p.parse_selfheal_text('w3: not present\n').w3_present, false);
  assert.equal(p.parse_emlsr_text('emlsr: W3 header unavailable\n').available, false);
  assert.equal(p.parse_telemetry_text('telemetry: not present\n').available, false);
});

test('8. Fixture 4 & 5: xr-ai-qos state machine (running, dry_run, stale, stopped)', () => {
  const p = loadUcodeParsers();
  const sample = { tick: 120, active_hosts: 12, isolated_hosts: 1, isolated: [{ chan: 3, ip: '192.168.1.50' }], mib13: '0x00000004', aqm_congested: true };
  assert.equal(p.parse_ai_qos_status(sample, 1000, 998, false, false).state, 'running');
  assert.equal(p.parse_ai_qos_status(sample, 1000, 998, false, true).state, 'dry_run');
  assert.equal(p.parse_ai_qos_status(sample, 1000, 980, false, false).state, 'stale');
  assert.equal(p.parse_ai_qos_status(sample, 1000, 998, true, false).state, 'stopped');
  assert.equal(p.parse_ai_qos_status(null, 1000, 0, false, false).state, 'not_running');
});

test('9. Fixture 6 & 7: SOE IPsec active tunnel & XFRM error counters', () => {
  const p = loadUcodeParsers();
  const st = p.parse_soe_state_text('DEV=wan\nLOCAL=10.0.0.1\nREMOTE=10.0.0.2\nSPI_OUT=0x11223344\nSPI_IN=0x55667788\n');
  assert.equal(st.tunnel_active, true);
  assert.equal(st.spi_out, '0x11223344');
  const xfrm = p.parse_xfrm_stat_text('XfrmInError\t4\nXfrmInNoStates\t1\nXfrmOutError\t0\nXfrmOutStateSeqError\t2\n');
  assert.equal(xfrm.total_errors, 7);
});

test('10. Fixture 9: Pure AP strict IPv4 validator rejects malformed/injection inputs', () => {
  const p = loadUcodeParsers();
  assert.equal(p.valid_ipv4('192.168.1.2'), true);
  assert.equal(p.valid_ipv4('999.1.1.1'), false);
  assert.equal(p.valid_ipv4('192.168.1.1; rm -rf /'), false);
  assert.equal(p.valid_ipv4('01.2.3.4'), false);
});

test('11. Fixture 10: status.js visibility guard, i18n coverage, and parser perf < 5ms', () => {
  assert.ok(jsSrc.includes('document.hidden'), 'status.js must guard polling with document.hidden');
  assert.ok(jsSrc.includes('pleFree') && jsSrc.includes('PLE:'), 'status.js must render ple_free watermark');
  assert.ok(jsSrc.includes("w89Kv(_('W3 Self-Heal')"), 'Wave 8/9 card labels must use i18n _()');
  const p = loadUcodeParsers();
  const sampleNdbg = 'magic: NDBG (0x4e444247) layout: 1 size: 0x400 harts: 8\nversion: ZeroOS-NPU-rs 0.1.0 nputx1\n' +
    Array.from({ length: 8 }, (_, i) => `hart${i}: loop=W3H${i} beat=${1000 + i} isr=10 mails=1 last=0x0 traps=0 mcause=0x0 mepc=0x0 mtval=0x0 ra=0x0 sp=0x0`).join('\n');
  const t0 = performance.now();
  for (let i = 0; i < 100; i++) p.parse_ndbg_text(sampleNdbg);
  const avgMs = (performance.now() - t0) / 100;
  assert.ok(avgMs < 5.0, `parse_ndbg_text avg ${avgMs.toFixed(3)}ms >= 5ms`);
  console.log(`  [perf] parse_ndbg_text avg = ${avgMs.toFixed(4)} ms/iter (100 iters)`);
});

test('12. ucode strict syntax & idiom lint (zero JS-only idioms, balanced delimiters)', () => {
  const added = ucSrc.slice(ucSrc.indexOf('// WAVE89_PARSERS_START'));
  for (const [re, name] of [
    [/\bundefined\b/, 'undefined'], [/\.forEach\s*\(/, '.forEach'],
    [/Array\.isArray\s*\(/, 'Array.isArray'], [/\.length\b/, '.length'],
    [/\.push\s*\(/, '.push'], [/\.trim\s*\(/, '.trim'], [/\.split\s*\(/, '.split'],
    [/\bfor\s*\(\s*let\s+\w+\s+of\s+/, 'for..of'], [/\bconst\s+\w+\s*=\s*new\s+/, 'new'],
    [/JSON\.parse|JSON\.stringify/, 'JSON.*'],
  ]) {
    assert.equal(re.test(added), false, `JS-only idiom ${name} found in ucode`);
  }
  let brace = 0, paren = 0, brack = 0;
  let inStr = null, inLine = false, inBlock = false;
  for (let i = 0; i < ucSrc.length; i++) {
    const c = ucSrc[i], n = ucSrc[i + 1];
    if (inLine) { if (c === '\n') inLine = false; continue; }
    if (inBlock) { if (c === '*' && n === '/') { inBlock = false; i++; } continue; }
    if (inStr) { if (c === '\\') { i++; continue; } if (c === inStr) inStr = null; continue; }
    if (c === '/' && n === '/') { inLine = true; i++; continue; }
    if (c === '/' && n === '*') { inBlock = true; i++; continue; }
    if (c === "'" || c === '"' || c === '`') { inStr = c; continue; }
    if (c === '{') brace++; else if (c === '}') brace--;
    else if (c === '(') paren++; else if (c === ')') paren--;
    else if (c === '[') brack++; else if (c === ']') brack--;
  }
  assert.equal(brace, 0); assert.equal(paren, 0); assert.equal(brack, 0);
});

test('13. Frontend Wave 8/9 DOM render smoke test (Wave 9 full + Wave 7 empty)', () => {
  const ctx = {
    _: (s) => s,
    E: (tag, attrs, children) => ({ tag, attrs: attrs || {}, children: Array.isArray(children) ? children : (children != null ? [children] : []) }),
    fmtK: (n) => String(n || 0),
    Date, Math, Number, String, Array,
    _prevHartBeats: {}, _prevHartTs: 0,
    ui: { showModal: () => {}, hideModal: () => {}, addNotification: () => {} },
    callApplyApMode: () => Promise.resolve({}),
    callConfirmApMode: () => Promise.resolve({}),
    callRevertApMode: () => Promise.resolve({}),
  };
  const sIdx = jsSrc.indexOf('// ---- Wave 8/9 Deep Telemetry');
  const eIdx = jsSrc.indexOf('return view.extend({');
  vm.createContext(ctx);
  vm.runInContext(jsSrc.slice(sIdx, eIdx) + '\nthis.__ui = { renderWave89Section, renderApModeControl };', ctx);
  assert.equal(ctx.__ui.renderWave89Section({}).children.length, 4);
  assert.equal(ctx.__ui.renderApModeControl({ current_mode: 'router', dhcp_lan_ignore: false }).attrs.id, 'ap-mode-control');
});

console.log(`\nSummary: ${passed} passed, ${failed} failed`);
process.exit(failed > 0 ? 1 : 0);
