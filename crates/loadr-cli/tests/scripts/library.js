// Parts of the script library that need no server.
import { check } from 'loadr';
import csv from 'loadr/csv';
import crypto from 'loadr/crypto';
import exec from 'loadr/execution';
import { open as openFile, SeekMode } from 'loadr/fs';
import { parseHTML } from 'loadr/html';
import { ReadableStream, WritableStream } from 'loadr/streams';

export const options = {
  scenarios: { only: { executor: 'shared-iterations', exec: 'library' } },
  tags: { team: 'web' },
  thresholds: { checks: ['rate==1'] },
};

const people = await openFile('people.csv');
const rows = await csv.parse(people, { asObjects: true });
const some = await csv.parse(people, { fromLine: 1, toLine: 2 });
const missing = await openFile('nope.csv').catch((e) => e.name);
const outside = await openFile('../../Cargo.toml').catch((e) => e.name);

const equal = (name, got, wanted) => {
  const [a, b] = [got, wanted].map((value) => JSON.stringify(value));
  if (a !== b) console.error(`${name}: ${a}, not ${b}`);
  check(null, { [name]: () => a === b });
};

const page = `<title>T</title><ul id="list" class="a  b"><li id="one">1</li><li id="two" class="x">2</li>
  <li id="three">3</li></ul><a href="/p?q=1#f" rel="nofollow me" lang="fr">go<b>B</b><!--c--></a>`;

export async function library() {
  // ----- csv and files
  equal('csv objects', [...rows], [{ name: 'ann', age: '1' }, { name: 'b,ob', age: '2' }, { name: 'cat', age: '3' }]);
  equal('csv lines', [...some], [['ann', '1'], ['b,ob', '2']]);
  const parser = new csv.Parser(people, { skipFirstLine: true });
  equal('csv next', await parser.next(), { done: false, value: ['ann', '1'] });
  const rest = [];
  for await (const [name] of parser) rest.push(name);
  equal('csv rest', rest, ['b,ob', 'cat']);
  equal('csv done', (await parser.next()).done, true);
  equal('missing file', [missing, outside], ['NotFoundError', 'ForbiddenError']);

  const buffer = new Uint8Array(8);
  equal('read', [await people.read(buffer), String.fromCharCode(...buffer)], [8, 'name,age']);
  equal('seek', await people.seek(-2, SeekMode.End), (await people.stat()).size - 2);
  equal('read to the end', [await people.read(buffer), await people.read(buffer)], [2, null]);
  equal('seek outside', await people.seek(-1).catch((e) => e.name), 'RangeError');
  await people.seek(0);

  // ----- streams and blobs
  const seen = [];
  const sink = new WritableStream({ write: (chunk) => void seen.push(chunk * 2) });
  await ReadableStream.from([1, 2, 3]).pipeTo(sink);
  equal('streams', seen, [2, 4, 6]);
  const blob = new Blob(['h\u00e9', new Uint8Array([33])], { type: 'text/plain' });
  equal('blob', [blob.size, blob.type, await blob.text(), await blob.slice(-1).text()], [4, 'text/plain', 'h\u00e9!', '!']);
  const decoder = new TextDecoder();
  const halves = [[0xe2, 0x82], [0xac, 0x21]].map((part) => new Uint8Array(part));
  equal('split text', halves.map((half) => decoder.decode(half, { stream: true })), ['', '\u20ac!']);

  // ----- html
  const doc = parseHTML(page);
  const ids = (selection) => selection.map((_, element) => element.id());
  equal('siblings', ids(doc.find('#two').siblings()), ['one', 'three']);
  equal('add', ids(doc.find('#three').add('#one')), ['one', 'three']);
  equal('index', [doc.find('#two').index(), doc.find('#two').index('li'), doc.find('zz').index()], [1, 1, -1]);
  equal('single', [doc.single('li').text(), doc.single('zz').size()], ['1', 0]);
  const list = doc.find('#list').get(0);
  equal('classes', [list.classList(), list.getElementsByClassName('x').length], [['a', 'b'], 1]);
  equal('children', [list.childElementCount(), list.childNodes().length, list.lastElementChild().id()], [3, 4, 'three']);
  equal('contains', [list.contains(doc.find('#one').get(0)), list.contains(doc.find('a').get(0))], [true, false]);
  equal('same node', [list.isSameNode(doc.find('ul').get(0)), list.matches('ul.a')], [true, true]);
  const link = doc.find('a').get(0);
  equal('link', [link.href(), link.pathname(), link.search(), link.hash(), link.relList(), link.lang()],
    ['/p?q=1#f', '/p', '?q=1', '#f', ['nofollow', 'me'], 'fr']);
  equal('nodes', link.childNodes().map((node) => [node.nodeName(), node.nodeType()]), [['#text', 3], ['b', 1], ['#comment', 8]]);
  equal('no neighbour', doc.find('title').get(0).previousSibling(), undefined);
  const full = parseHTML(page, 'https://shop.example/a/').find('a').get(0);
  equal('whole link', [full.href(), full.host(), full.protocol()], ['https://shop.example/p?q=1#f', 'shop.example', 'https:']);

  // ----- hashes
  equal('md4', crypto.md4('abc'), 'a448017aaf21d8525fc10ae87aa6729d');
  equal('ripemd160', crypto.ripemd160('abc'), '8eb208f7e05d987a9b044a8e98c6b087f15a0bfc');
  equal('sha512_224', crypto.sha512_224('abc'), '4634270f707b6a54daae7530460842e20e37ed265ceee9a43e8924aa');
  equal('sha512_256', crypto.hmac('sha512_256', 'k', 'abc'), 'c11cef8c5a9950f792b70def496a1349d24cdf03616ca383bd9cdd0055e2b1fd');
  equal('hex', crypto.hexEncode(new Uint8Array([1, 255])), '01ff');

  // ----- where it runs
  equal('module', [import.meta.url.endsWith('/library.js'), import.meta.filename.endsWith('library.js')], [true, true]);
  equal('resolve', [import.meta.resolve('./a%20b.js') === new URL('a%20b.js', import.meta.url).href, import.meta.resolve('loadr/http')], [true, 'loadr/http']);
  equal('open resolved', open(import.meta.resolve('./people.csv')).length, (await people.stat()).size);
  const { scenarios, tags, thresholds } = exec.test.options;
  equal('options', [scenarios.only.executor, scenarios.only.exec, tags, thresholds],
    ['shared-iterations', 'library', { team: 'web' }, { checks: ['rate==1'] }]);
  if (__ENV.FAIL) exec.test.fail(__ENV.FAIL);
}
