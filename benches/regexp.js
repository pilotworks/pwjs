// Regular expressions and JSON.
const line = '2026-01-15 12:30:45 [info] user=42 path=/api/items?id=7 status=200 time=12ms\n';
const log = line.repeat(1500);
let total = 0;
for (const m of log.matchAll(/user=(\d+) path=(\S+) status=(\d+)/g)) total += Number(m[1]) + Number(m[3]) + m[2].length;
const data = JSON.parse(JSON.stringify(log.split('\n').map((text, i) => ({ i, text, tags: ['a', i] }))));
result(total + data.length + log.replace(/\d+/g, n => n.length).length);
