// Building strings bit by bit, and taking them apart.
let text = '';
for (let i = 0; i < 20000; i++) text += 'item ' + i + ';';
const parts = text.split(';');
let length = 0;
for (const part of parts) length += part.slice(5).length;
let hash = 0;
for (let i = 0; i < 100000; i++) hash = (hash * 31 + text.charCodeAt(i)) | 0;
const words = {};
for (const word of 'the quick brown fox jumps over the lazy dog the end'.repeat(500).split(' ')) words[word] = (words[word] || 0) + 1;
result(length + hash + words.the);
