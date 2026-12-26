import * as y from 'js-yaml'; show(y.load('a: 1\nb:\n  - x\n  - {c: 0x1F, d: ~}\ne: |\n  l1\n  l2\n&r f: *r',{}).b??0,y.dump({a:[1,'x: y',null,{b:true}],s:'multi\nline'}));
