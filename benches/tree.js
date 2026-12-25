// Many small objects that live for a while: a binary search tree with rotations.
let seed = 42;
const random = () => (seed = (seed * 1103515245 + 12345) & 0x7fffffff);
function insert(node, key) {
    if (node === null) return { key, priority: random(), left: null, right: null };
    if (key < node.key) {
        node.left = insert(node.left, key);
        if (node.left.priority > node.priority) { const l = node.left; node.left = l.right; l.right = node; return l; }
    } else if (key > node.key) {
        node.right = insert(node.right, key);
        if (node.right.priority > node.priority) { const r = node.right; node.right = r.left; r.left = node; return r; }
    }
    return node;
}
const depth = node => node === null ? 0 : 1 + Math.max(depth(node.left), depth(node.right));
let found = 0;
for (let round = 0; round < 3; round++) {
    let root = null;
    for (let i = 0; i < 20000; i++) root = insert(root, random() % 100000);
    found += depth(root);
}
result(found);
