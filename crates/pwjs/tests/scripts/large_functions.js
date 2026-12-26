// Functions with so many variables that their offsets do not fit in one instruction of ARM64.
// Real programs have such functions once a bundler puts them into one file.
const names = n => Array.from({ length: n }, (_, i) => 'v' + i);
const N = 5000;
const list = names(N);
const init = 'let ' + list.map((v, i) => `${v} = ${i}`).join() + ';';

// In registers.
const sum = Function('k', `${init} ${list.map(v => v + ' += k;').join('')}
    let s = 0; for (let i = 0; i < 10; i++) { s += v0 + v4999 + v4100; v4999++; } return s + v4500;`);
let total = 0;
for (let i = 0; i < 300; i++) total += sum(i);
print(total);

// In an environment.
const captured = Function(`${init}
    return { get: () => v4999 + v4097 + v1, set: x => { v4999 = x; v4097 += 0.5; }, all: () => ${list.join('+')} };`)();
for (let i = 0; i < 5000; i++) { captured.set(i); total += captured.get(); }
print(total, captured.all());

// As properties.
const object = Object.fromEntries(list.map((v, i) => [v, i]));
const read = o => o.v4999 + o.v4098 + o.v0;
for (let i = 0; i < 5000; i++) { object.v4098 = i; total += read(object); }
print(total);

// More values in a loop than machine registers and a page of stack hold.
const many = names(700);
const loop = Function('n', `let ${many.map((v, i) => `${v} = n + ${i} / 2`).join()};
    for (let i = 0; i < n; i++) { ${many.map((v, i) => `${v} = ${v} * 0.5 + v${(i + 1) % 700};`).join('')} }
    return ${many.join('+')};`);
let last;
for (let i = 0; i < 20; i++) last = loop(60);
print(last === loop(60), Number.isFinite(last), last);
