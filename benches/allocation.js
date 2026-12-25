// Loops that create short-lived objects, with literals and with `new`.
class Point {
  constructor(x, y) { this.x = x; this.y = y; }
  plus(other) { return new Point(this.x + other.x, this.y + other.y); }
}
function literals(n) {
  let sum = 0;
  for (let i = 0; i < n; i++) {
    const pair = { first: i, second: i + 1 };
    sum += pair.first + pair.second;
  }
  return sum;
}
function instances(n) {
  const step = new Point(1, 2);
  let point = new Point(0, 0);
  for (let i = 0; i < n; i++) point = point.plus(step);
  return point.x + point.y;
}
result(literals(3000000) + instances(3000000));
