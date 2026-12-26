import j from 'jsonata'; show(await j('$sum(a.b[c>1].(c*d))').evaluate({a:[{b:[{c:1,d:2},{c:2,d:3}]},{b:{c:5,d:7}}]}),await j('a.{"n":$uppercase(x)}').evaluate({a:[{x:'q'},{x:'w'}]}));
