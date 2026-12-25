var s = ''; for (var i = 0; i < 50000; i++) s += i % 10; print(s.length, s[49999], s.slice(-5), s === '0123456789'.repeat(5000));
var r = ''; for (var i = 0; i < 5000; i++) r = String.fromCharCode(97 + i % 26) + r; print(r.length, r.slice(0, 5), r.indexOf('zyx'));
var a = 'x'.repeat(30), b = a + 'y', c = a + b, d = c + c + b; print(d.length, d.split('y').length, d.replace(/x/g, '').length, b === 'x'.repeat(30) + 'y', b < c, c > a, !('' + '' + a) , [a + b].join() === c);
var o = {}; o[a + 'key'] = 1; print(o['x'.repeat(30) + 'key'], (a + 'key') in o, Object.keys(o)[0].length, JSON.stringify(a + '"').length, new Map([[a + 'm', 1]]).get('x'.repeat(30) + 'm'));
var t = 'start'; for (var i = 0; i < 2000; i++) { t += 'ab'; if (t.charCodeAt(t.length - 1) != 98) print('bad'); } print(t.length); switch (a + '1') { case 'x'.repeat(30) + '1': print('case'); }
try { var big = 'x'.repeat(1 << 28); for (;;) big += big; } catch (e) { print(e.name); } print(typeof (a + b), (a + b).toUpperCase().length, `${a}${b}`.length, (a + 1).length, (1 + a + null).slice(-4), a + '' === a);
