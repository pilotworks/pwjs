// Loops that call small functions and methods, and functions of the engine.
class Point {
  constructor(x, y) { this.x = x; this.y = y; }
  dot(other) { return this.x * other.x + this.y * other.y; }
  norm() { return Math.sqrt(this.dot(this)); }
}
function clamp(x, low, high) { return x < low ? low : x > high ? high : x; }
function mix(a, b, t) { return a + (b - a) * t; }
function run(n) {
  const point = new Point(3, 4);
  let sum = 0, hash = 0;
  for (let i = 0; i < n; i++) {
    sum += clamp(mix(i, point.norm(), 0.25), 10, 1000);
    hash = (hash * 31 + clamp(i & 255, 16, 235)) | 0;
  }
  return sum + hash;
}
result(run(3000000));
