// Classes with the flag `v`, and how each flag ignores case. Node prints the same, apart from the
// two lines that say so.
const test = (pattern, flags, ...texts) => {
    const run = text => {
        const match = new RegExp(pattern, flags).exec(text);
        return match ? JSON.stringify(match[0]) : 'no';
    };
    try {
        print(pattern, flags, texts.map(run).join(' '));
    } catch (error) {
        print(pattern, flags, error.name);
    }
};
// Strings: the longest one first, the empty one last.
test('[\\q{|a|abc|ab}]', 'v', 'abcd', 'abd', 'ad', 'd');
test('[\\q{a|}--\\q{a}]', 'v', 'a');
test('[\\q{abc|ab|a}--\\q{AB}]', 'iv', 'abc', 'ab');
test('\\p{RGI_Emoji}', 'v', '👍🏽', '1️⃣', '1');
test('[\\p{RGI_Emoji}--\\q{👍🏽}]', 'v', '👍🏽', '👍');
test('(?<=^[\\q{ab|xyz}])c', 'v', 'abc', 'xyzc', 'bac');
for (const pattern of ['[^\\q{ab}]', '[^\\p{RGI_Emoji}]', '[^[\\q{ab}]]', '[^\\q{ab}&&a]', '[^a--\\q{ab}]', '[^\\q{a|b}]', '{', '\\-'])
    test(pattern, 'v', 'a', 'c');
// Set operations and complements ignore case, too.
for (const flags of ['v', 'iv']) {
    test('[a-z--[aeiou]]', flags, 'E', 'F', 'ſ');
    test('[[a-z]&&\\p{Lu}]', flags, 'a', 'A');
    test('\\P{Lu}', flags, 'a', 'A', '1');
    test('[^\\P{Lu}]', flags, 'a', 'A', '1');
}
test('[^\\q{a|b}]', 'iv', 'B', 'C'); // Node takes `B`.
test('[\\q{ab|a}]', 'iv', 'A'); // Node does not.
// Without `u` or `v`, only characters with a single uppercase character have variants, and never
// one in ASCII.
for (const pattern of ['ſ', '[ſ]', 'ß', 'ᾳ', '\\w', '\\W', '[\\W]', '[^\\w]', '[^\\W]'])
    for (const flags of ['i', 'iu', 'iv']) test(pattern, flags, 's', 'S', 'ſ', 'ẞ', 'ᾼ');
// A name that several groups share.
test('(?:(?:(?<x>a)|(?<x>b))\\k<x>){2}', '', 'aabb', 'abab');
test('^(?:(?<a>x)|(?<a>y)|z){2}\\k<a>$', '', 'xz', 'xzx', 'xyy');
test('(?<=\\k<a>(?:(?<a>x)|(?<a>y)))z', '', 'xxz', 'yyz', 'xyz');
