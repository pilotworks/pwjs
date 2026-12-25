// Tight loops over numbers: the Mandelbrot set, and a hash.
function mandelbrot(size) {
    let total = 0;
    for (let row = 0; row < size; row++) {
        for (let column = 0; column < size; column++) {
            const x = column * 3 / size - 2, y = row * 2 / size - 1;
            let a = 0, b = 0, n = 0;
            while (n < 200) {
                const next = a * a - b * b + x;
                b = 2 * a * b + y;
                a = next;
                if (a * a + b * b > 4) break;
                n++;
            }
            total += n;
        }
    }
    return total;
}
let hash = 7;
for (let i = 0; i < 3000000; i++) hash = (hash * 31 + i) | 0;
result(mandelbrot(200) + hash);
