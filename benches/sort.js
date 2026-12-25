// Sorting with a function, and collections.
let seed = 7;
const values = Array.from({ length: 30000 }, () => (seed = (seed * 1103515245 + 12345) & 0x7fffffff));
const sorted = values.slice().sort((a, b) => a - b);
const map = new Map();
for (const value of values) map.set(value % 1000, (map.get(value % 1000) || 0) + 1);
result(sorted[100] + map.size + values.map(String).sort()[5]);
