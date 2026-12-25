// Closures, and array methods that call them.
const list = Array.from({ length: 1000 }, (_, i) => i);
let total = 0;
for (let round = 0; round < 150; round++) {
    total += list.map(x => x * 2).filter(x => x % 3 == 0).reduce((a, b) => a + b, round);
}
function counter() { let n = 0; return { up: () => ++n, get: () => n }; }
const c = counter();
for (let i = 0; i < 300000; i++) c.up();
result(total + c.get());
