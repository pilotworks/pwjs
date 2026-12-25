// Code from strings can have surrogates without a partner.
const units = value => typeof value === 'string'
    ? Array.from({ length: value.length }, (_, i) => value.charCodeAt(i).toString(16)).join(' ')
    : String(value);
const run = text => {
    try {
        print(units(eval(text)));
    } catch (error) {
        print(error.name);
    }
};
run('"\ud800"');
run('"\\\udc00x\ufffd"');
run('"\ud83d" + "\ude00"');
run('"\ud83d\\ude00"');
run('`a\ud800\r\n${1}\r\udfff`');
run('String.raw`\\\ud800\r\n\r\r\nz`');
run('/\ud83d/.source');
run('/[\ud83d]/.test("\ud83d")');
run('/\ud83d/u.test("\ud83d\ude00")');
run('var \ud800 = 1');
run('/*\ud800*/ 3 //\udc00');
run('(function () { return "\udc00\ufffd" }).toString()');
run('({ "\ud801"() {} })["\ud801"].name');
const add = Function('a', 'b = "\ud801"', 'return a + b');
print(units(add('x')));
print(units(add.toString()));
run('({ "\ud801": () => {} })["\ud801"].name');
run('({ get "\ud801"() {} }, Object.getOwnPropertyDescriptor({ get "\ud801"() {} }, "\ud801").get.name)');
run('new (class { "\udc02" = () => {} })()["\udc02"].name');
run('(class { static "\udc02"() {} })["\udc02"].name');
