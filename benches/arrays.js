// A sieve and a matrix product.
const N = 300000, sieve = [];
for (let i = 0; i <= N; i++) sieve.push(true);
let count = 0;
for (let i = 2; i <= N; i++) {
    if (!sieve[i]) continue;
    count++;
    for (let j = i * 2; j <= N; j += i) sieve[j] = false;
}
const size = 60, make = f => Array.from({ length: size }, (_, i) => Array.from({ length: size }, (_, j) => f(i, j)));
const a = make((i, j) => i + j), b = make((i, j) => i - j), c = make(() => 0);
for (let i = 0; i < size; i++) for (let j = 0; j < size; j++) {
    let sum = 0;
    for (let k = 0; k < size; k++) sum += a[i][k] * b[k][j];
    c[i][j] = sum;
}
result(count + c[7][9]);
