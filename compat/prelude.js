(function (g) {
  const fmt = v => typeof v === 'string' ? v : typeof v === 'bigint' ? v + 'n' : v === undefined ? 'undefined' : JSON.stringify(v, (k, x) => typeof x === 'bigint' ? x + 'n' : x instanceof Map ? [...x] : x instanceof Set ? [...x] : x);
  g.show = (...a) => { for (const v of a) print(fmt(v)); };
  g.hash = s => { let h = 5381; for (let i = 0; i < s.length; i++) h = (h * 33 ^ s.charCodeAt(i)) >>> 0; return h; };
  // Timers, run in order of their time once the script is done.
  let now = 0, id = 0; const timers = new Map();
  g.setTimeout = (f, ms = 0, ...a) => { timers.set(++id, { at: now + Math.max(1, +ms || 0), f, a }); return id; };
  g.setInterval = (f, ms = 1, ...a) => { const me = ++id; const again = () => { f(...a); if (timers.has(me)) timers.set(me, { at: now + Math.max(1, ms), f: again, a: [] }); }; timers.set(me, { at: now + Math.max(1, ms), f: again, a: [], keep: true }); return me; };
  g.clearTimeout = g.clearInterval = i => { timers.delete(i); };
  g.__tick = () => { let best; for (const [i, t] of timers) if (!best || t.at < best[1].at) best = [i, t]; if (!best) return false; now = Math.max(now, best[1].at); if (!best[1].keep) timers.delete(best[0]); best[1].f(...best[1].a); return true; };
  const log = (...a) => print('console: ' + a.map(String).join(' ')); g.console = { log, warn: log, error: log, info: log, debug: log, trace: log, group() {}, groupEnd() {} };
  g.process = { env: { NODE_ENV: 'production' }, argv: [], platform: 'x', cwd: () => '/', browser: true, nextTick: (f, ...a) => Promise.resolve().then(() => f(...a)), versions: {} };
  g.queueMicrotask ??= f => { Promise.resolve().then(f); };
  g.TextEncoder = class { encode(s = '') { const b = unescape(encodeURIComponent(s)); return Uint8Array.from(b, c => c.charCodeAt(0)); } };
  g.TextDecoder = class { decode(b) { return decodeURIComponent(escape(String.fromCharCode(...(b || [])))); } };
  g.MessageChannel = class { constructor() { const p1 = { onmessage: null }; this.port1 = p1; this.port2 = { postMessage: d => setTimeout(() => p1.onmessage({ data: d })) }; } };
  g.EventTarget = class { #l = new Map(); addEventListener(t, f) { (this.#l.get(t) ?? this.#l.set(t, []).get(t)).push(f); } dispatchEvent(e) { for (const f of this.#l.get(e.type) ?? []) f.call(this, e); return true; } removeEventListener() {} }; g.Event = class { constructor(t) { this.type = t; } };
  const B = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  g.atob = s => { let o = '', b = 0, n = 0; for (const c of s.replace(/=+$/, '')) { b = b << 6 | B.indexOf(c); n += 6; if (n >= 8) { n -= 8; o += String.fromCharCode(b >> n & 255); } } return o; };
  g.btoa = s => { let o = '', b = 0, n = 0; for (const c of s) { b = b << 8 | c.charCodeAt(0); n += 8; while (n >= 6) { n -= 6; o += B[b >> n & 63]; } } if (n) o += B[b << 6 - n & 63]; while (o.length % 4) o += '='; return o; };
  g.AbortController ??= class { constructor() { this.signal = { aborted: false, addEventListener() {} }; } abort() {} };
  g.performance ??= { now: () => 0 }; g.self = g.window = undefined; delete g.self; delete g.window; g.global = g;
})(globalThis);
