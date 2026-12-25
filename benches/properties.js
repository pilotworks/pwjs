// Reading and writing named properties, on the object itself and on its prototype.
class Point {
    constructor(x, y) { this.x = x; this.y = y; }
    add(other) { this.x += other.x; this.y += other.y; return this; }
    get length2() { return this.x * this.x + this.y * this.y; }
}
let sum = 0;
const step = new Point(1, 2);
for (let i = 0; i < 300; i++) {
    const p = new Point(0, 0);
    for (let j = 0; j < 2000; j++) p.add(step);
    sum += p.length2;
}
result(sum);
