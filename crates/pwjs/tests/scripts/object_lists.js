function show(...a) { print(a.map(x => Object.is(x, -0) ? '-0' : String(x)).join(' ')); }
function twice(f) { show(f.name, f(), f()); }
twice(function kept() { var a = []; for (var i = 0; i < 1800; i++) a.push({ id: i, next: a[i >> 1], name: 'n' + i }); var s = 0; for (var i = 0; i < 1800; i++) s += a[i].id + (a[i].next ? a[i].next.id : 0) + a[i].name.length; return s + a[77].name; });
twice(function adds() { var s = '', n = 0; for (var i = 0; i < 1400; i++) { s = i % 10 ? s + i : 'x' + i; n += s.length; } return s + n; });
twice(function adds_mixed() { var r = 0, v = [1, 'a', 2.5, null, undefined, true, { valueOf() { return 3; } }]; for (var i = 0; i < 1400; i++) { var t = v[i % 7] + i; r += typeof t == 'string' ? t.length : t === t ? t : 1; } return r; });
twice(function lists() { var l = null; for (var i = 0; i < 1600; i++) l = { v: i, l: i % 1000 ? l : null }; var n = 0; while (l) { n += l.v; l = l.l; } return n; });
twice(function old_objects() { var o = { list: null, n: 0 }; for (var i = 0; i < 1800; i++) { o.list = { v: i, prev: i & 63 ? o.list : null }; o.n += o.list.v & 1; } var c = 0; for (var l = o.list; l; l = l.prev) c += l.v; return o.n + c; });
