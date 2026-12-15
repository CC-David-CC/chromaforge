// node --experimental-vm-modules --test apps/web/webos.test.mjs
import {test} from 'node:test';
import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import {createContext, SourceTextModule} from 'node:vm';
import {fittedSize} from './webos.mjs';

test('minimized and degenerate stages retain their last drawable viewport', () => {
  for (const n of [0, -1, Infinity, NaN]) {
    assert.equal(fittedSize(n, 480), null);
    assert.equal(fittedSize(360, n), null);
  }
});

test('phone, tile and landscape preserve the aspect ratio and fit within a pixel', () => {
  for (const [w,h] of [[390,690],[844,260],[645,540],[344,660],[1292,714]]) {
    const {width,height,scale} = fittedSize(w,h);
    assert.ok(width >= 600 && height >= 500 && scale > 0 && scale <= 1);
    assert.ok(Math.abs(width * scale - w) < 1 && Math.abs(height * scale - h) < 1);
  }
});

async function editor(search) {
  const canvas = {};
  class Observer {
    constructor(callback) { this.emit = entries => callback(entries, this); }
  }
  const context = createContext({
    document: {getElementById: () => canvas},
    ResizeObserver: Observer, location: {search}, URLSearchParams,
    WebAssembly: {compileStreaming: async () => ({})}, fetch: async () => ({ok:false}),
  });
  const module = new SourceTextModule(await readFile(new URL('./start.js', import.meta.url), 'utf8'), {context});
  await module.link(() => new SourceTextModule(
    'export default function init(){}; export function start_workspace(){}; export function start(){}',
    {context},
  ));
  await module.evaluate();
  return {canvas, Observer, current:context.ResizeObserver};
}

test('collapsed canvas updates are ignored and restore still notifies the observer', async () => {
  const {canvas, current: Observer} = await editor('?workspace=fixture');
  const calls = [];
  const observer = new Observer((entries, sender) => {
    assert.equal(sender, observer);
    calls.push(...entries);
  });
  const entry = (width, height, target=canvas) => ({target,contentRect:{width,height}});
  const visible = entry(390,620), other = entry(0,0,{}), restored = entry(960,700);
  observer.emit([visible]);
  observer.emit([entry(0,0)]);
  observer.emit([entry(0,300),other,entry(500,0)]);
  observer.emit([restored]);
  assert.deepEqual(calls,[visible,other,restored]);
});

test('standalone startup leaves the native observer alone', async () => {
  const {Observer,current} = await editor('');
  assert.equal(current, Observer);
});
