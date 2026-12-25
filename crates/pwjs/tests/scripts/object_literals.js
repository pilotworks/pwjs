function show(...a) { print(a.map(x => Object.is(x, -0) ? '-0' : String(x)).join(' ')); }
function twice(f) { show(f.name, f(), f()); }
twice(function literals() { var s = 0; for (var i = 0; i < 1800; i++) { var o = { x: i, y: i + 0.5 }; s += o.x + o.y; } return s; });
twice(function many_properties() { var s = 0, o; for (var i = 0; i < 1400; i++) { o = { a: i, b: 1, c: 2, d: 3, e: 4, f: 5, g: 6, h: 7, i: 8, j: 9, k: i }; s += o.a + o.f + o.g + o.k; } return s + Object.keys(o).join(''); });
twice(function not_extensible() { var s = 0; for (var i = 0; i < 1400; i++) { var o = {}; if (i > 1200) Object.preventExtensions(o); o.a = i; s += o.a === undefined ? 1 : 2; } return s; });
twice(function becomes_prototype() { var s = 0; for (var i = 0; i < 1400; i++) { var o = { a: 1 }; if (i > 1200) { var c = Object.create(o); s += c.b === undefined; } o.b = 2; s += c ? c.b ?? 5 : 0; } return s; });
twice(function inline_literal() { function make(a, b) { return { a, b, c: { a } }; } var s = 0; for (var i = 0; i < 1800; i++) { var o = make(i, 'k' + i); s += o.c.a + o.b.length; } return s; });
twice(function deletes() { var s = 0; for (var i = 0; i < 1200; i++) { var o = { a: 1, b: 2, c: 3 }; if (i & 1) delete o.b; o.d = i; s += Object.keys(o).length + (o.b ?? 7) + o.d; } return s; });
twice(function proto_literal() { var s = 0; for (var i = 0; i < 1200; i++) { var o = { __proto__: { z: i }, get g() { return i; }, ['c' + (i & 3)]: 1 }; s += o.z + o.g + (o.c0 ?? 0); } return s; });
