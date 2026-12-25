const show = () => print([RegExp.$1, RegExp.$2, RegExp.$9, RegExp.input, RegExp.lastMatch, RegExp['$&'], RegExp.lastParen, RegExp.leftContext, RegExp["$'"], RegExp.$_].join('|'));
show(); /b(c)(d)?/.exec('abcde'); show(); 'xay'.replace(/a/g, 'b'); show(); /q/.test('none'); show(); RegExp.input = 'new'; show(); 'k=v'.match(/(\w)=(\w)/); show();
