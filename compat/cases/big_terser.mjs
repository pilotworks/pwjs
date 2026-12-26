import {minify} from 'terser'; import src from './node_modules/lodash/lodash.js?raw'; const r=await minify(src,{compress:{passes:2}}); show(r.code.length,hash(r.code));
