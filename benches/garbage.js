// Much short-lived garbage next to many objects that stay.
const kept = [];
for (let i = 0; i < 200000; i++) kept.push({ id: i, next: kept[i >> 1], name: 'n' + i });
let sum = 0;
for (let i = 0; i < 1500000; i++) {
    const point = { x: i, y: i + 1 };
    sum += point.x + point.y;
    if (i % 1000 == 0) kept[i % kept.length].extra = { i };
}
result(sum + kept.length);
