// Puts each case and the library it uses into one file, with a few changes: `?raw` imports a file
// as text, and the modules of Node are empty.
import * as esbuild from 'esbuild-wasm'; import fs from 'fs'; import path from 'path';
const raw = { name: 'raw', setup(b) { b.onResolve({ filter: /\?raw$/ }, a => ({ path: path.resolve(a.path.startsWith('./node_modules') ? '.' : a.resolveDir, a.path.slice(0, -4)), namespace: 'raw' })); b.onLoad({ filter: /.*/, namespace: 'raw' }, a => ({ contents: fs.readFileSync(a.path, 'utf8'), loader: 'text' })); } };
const stubs = { name: 'stubs', setup(b) { b.onResolve({ filter: /^(node:)?(fs|path|os|crypto|util|module|url|perf_hooks|inspector|source-map-support|chokidar|assert)$/ }, a => ({ path: a.path, namespace: 'stub' })); b.onLoad({ filter: /.*/, namespace: 'stub' }, () => ({ contents: 'module.exports = {}', loader: 'js' })); } };
const U = 'node_modules/uglify-js/'; const files = ['utils', 'ast', 'transform', 'parse', 'scope', 'compress', 'output', 'sourcemap', 'mozilla-ast', 'propmangle', 'minify'];
fs.mkdirSync('out', { recursive: true });
fs.writeFileSync('out/uglify-all.cjs', files.map(f => fs.readFileSync(U + 'lib/' + f + '.js', 'utf8').replace(/^"use strict";/m, '')).join('\n') + '\nexports.minify = minify;');
const names = fs.readdirSync('cases').filter(f => f.endsWith('.mjs') && (process.argv.length < 3 || process.argv.includes(f.slice(0, -4))));
for (const f of names) { try { await esbuild.build({ entryPoints: ['cases/' + f], outfile: 'out/' + f.slice(0, -4) + '.js', bundle: true, format: 'esm', platform: 'browser', target: 'esnext', logLevel: 'silent', define: { 'process.env.NODE_ENV': '"production"', '__VUE_OPTIONS_API__': 'true', '__VUE_PROD_DEVTOOLS__': 'false', '__VUE_PROD_HYDRATION_MISMATCH_DETAILS__': 'false' }, plugins: [raw, stubs] }); } catch (e) { console.log(f, String(e.message).slice(0, 300)); } }
