import _ from 'underscore'; show(_.countBy([1,2,3],n=>n%2?'odd':'even'),_.template('<% _.each(a,x=>{%><%-x%>;<%})%>')({a:['<',1],_}),_.throttle.length,_.chain([3,1,2]).sortBy().map(x=>x*2).value());
