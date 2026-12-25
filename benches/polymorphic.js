// The same code for objects with different shapes and classes.
class Shape { area() { return 0; } }
class Square extends Shape { constructor(s) { super(); this.s = s; } area() { return this.s * this.s; } }
class Rect extends Shape { constructor(w, h) { super(); this.w = w; this.h = h; } area() { return this.w * this.h; } }
class Circle extends Shape { constructor(r) { super(); this.r = r; } area() { return 3 * this.r * this.r; } }
const shapes = [];
for (let i = 0; i < 1000; i++) shapes.push(i % 3 == 0 ? new Square(i) : i % 3 == 1 ? new Rect(i, 2) : new Circle(i));
let sum = 0;
for (let round = 0; round < 500; round++) for (let i = 0; i < shapes.length; i++) sum = (sum + shapes[i].area()) % 1000003;
result(sum);
