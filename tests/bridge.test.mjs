import test from 'node:test';
import assert from 'node:assert/strict';
import { ipcArgs } from '../renderer/ipc-args.mjs';

test('omitted trailing arguments stay omitted, so Rust can tell them from null', () => {
  // updateFolder(id, name): the folder keeps its parent.
  assert.deepEqual(ipcArgs(['f1', 'Renamed', undefined]), ['f1', 'Renamed']);
  // updateFolder(id, name, null): moved to the top level.
  assert.deepEqual(ipcArgs(['f1', 'Renamed', null]), ['f1', 'Renamed', null]);
  assert.deepEqual(ipcArgs(['a', undefined, 'c']), ['a', null, 'c']);
  assert.deepEqual(ipcArgs([undefined, undefined]), []);
});
