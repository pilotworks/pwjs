// In strict code, a variable has to exist before the value for it is evaluated. Node only checks
// afterwards, so these are worked out by hand.
// https://tc39.es/ecma262/#sec-assignment-operators-runtime-semantics-evaluation
const run = body => {
    try {
        print(Function('"use strict"; ' + body)());
    } catch (error) {
        print(error.name + ': ' + error.message);
    }
};
run('a1 = (globalThis.a1 = 5)');
run('[a2] = [globalThis.a2 = 5]; return a2');
run('[a3 = (globalThis.a3 = 1)] = []');
run('({ a: a4 } = { get a() { return globalThis.a4 = 1 } })');
run('globalThis.a5 = 1; a5 = a5 + 1; return a5');
run('globalThis.a6 = 1; a6 = (delete globalThis.a6, 2)');
run('globalThis.a7 = 1; [a7] = [7]; return a7');
run('a8 = 1');
run('a9 = () => 1');
run('return typeof a1');
run('let a = 1; for (let i = 0; i < 3000; i++) { globalThis.b1 ??= 0; b1 = b1 + a } return b1');
// Sloppy code creates it.
c1 = (globalThis.c1 = 5);
print(c1);
