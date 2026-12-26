import {minify} from 'terser'; import src from './node_modules/dayjs/esm/index.js?raw'; const r=await minify(src,{module:true,sourceMap:true}); show(r.code.length,hash(r.code),hash(r.map));
