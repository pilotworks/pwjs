// The methods take a shortcut for regular expressions that no script has changed. An object
// of a subclass always goes the long way, so both have to agree. `library.rs` defines `flags`.
class Slow extends RegExp {}
const patterns = ['', 'a', 'a*', 'a+?', '(a)(b)?', '(?:)|b', '^', '$', '\\b', 'b$', '^a', '(?=b)', '(?<=a)b?',
    '[^a]', '.', '\\ud83d', '😀', '(.)\\1', '(?<x>a)|b', 'zz', '\\s*,\\s*', '(a|ab)(c|bcd)?'];
const texts = ['', 'a', 'ab', 'aabbab', 'b\na\nb', '😀a😀😀', 'a , b,c ,, d', 'abcdabcabcd', '\ud83da'];
const templates = ['', '-', '[$&]', '<$1$2$3>', '$`|$\'', '$$x$', '$<x>', '$01$10'];
const show = value => JSON.stringify(value, (key, v) => v === undefined ? 'undefined' : v);
let count = 0, wrong = 0;
const same = (what, a, b) => {
    count++;
    if (a !== b && wrong++ < 10) print(what, a, b);
};
const state = regexp => [regexp.lastIndex, RegExp.lastMatch, RegExp.$1, RegExp.leftContext].join('|');
for (const source of patterns) {
    const both = [new RegExp(source, flags), new Slow(source, flags)];
    for (const text of texts) {
        const run = (what, f) => {
            const [a, b] = both.map(regexp => {
                regexp.lastIndex = 1;
                /q/.exec('q');
                return show(f(regexp)) + regexp.lastIndex;
            });
            same([source, flags, show(text), what].join(' '), a, b);
        };
        run('match', r => text.match(r));
        run('split', r => text.split(r));
        run('function', r => text.replace(r, (...args) => show(args)));
        for (const template of templates) run('replace ' + template, r => text.replace(r, template));
    }
}
print(count, wrong);
