import M from 'markdown-it'; import src from './node_modules/markdown-it/README.md?raw'; const r=new M({html:true,linkify:true,typographer:true}).render(src); show(r.length,hash(r));
