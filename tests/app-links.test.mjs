import test from 'node:test';
import assert from 'node:assert/strict';
import { parseAppLink, fileLink, taskLink, safeAppHref, editableLink } from '../shared/app-links.mjs';
import { referenceNodes, rehypeAppLinks } from '../renderer/app-links.mjs';
import { promises as fs } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { NoteStore } from '../shared/store.mjs';

const file = '/Users/me/Notes/Design & café #2.md';
test('document references preserve spaces, Unicode, reserved characters, and home paths', () => {
  const href = fileLink(file);
  assert.equal(href, 'file:///Users/me/Notes/Design%20%26%20caf%C3%A9%20%232.md');
  for (const value of [file, `"${file}"`, href, href.replace('file:///', 'file://localhost/')]) assert.deepEqual(parseAppLink(value), { kind: 'document', path: file, href });
  assert.equal(parseAppLink('~/Notes/Plan.md').path, '~/Notes/Plan.md');
  assert.equal(parseAppLink('http://127.0.0.1:8765/view?src=' + encodeURIComponent(file) + '&folder=notes').path, file);
  assert.equal(parseAppLink('https://example.com/view?src=' + encodeURIComponent(file)).kind, 'web');
  assert.equal(editableLink(file), href);
  assert.equal(editableLink('example.com'), 'https://example.com');
});
test('only uppercase T-number references and explicit CXTasks links resolve to tasks', () => {
  assert.equal(taskLink('T42'), 'cxtasks://task/T42');
  assert.equal(editableLink('T42'), 'cxtasks://task/T42');
  for (const value of ['42', 't42', 'task 42', 'Task #42', '#42']) {
    assert.throws(() => taskLink(value), value);
    assert.throws(() => parseAppLink(value), value);
    assert.throws(() => editableLink(value), value);
  }
  assert.equal(parseAppLink('cxtasks://task/t42/?from=margin#details').href, 'cxtasks://task/T42');
  const id = '12345678-1234-4234-9234-123456789012';
  assert.equal(parseAppLink('cxtasks://task/' + id).reference, id);
});
test('CXBoards board links and the copied board address open the same board', () => {
  const href = 'cxboards://b/b_7060324397';
  for (const value of [href, href + '/', 'http://127.0.0.1:4870/b/b_7060324397', 'http://localhost:4870/b/b_7060324397/']) assert.deepEqual(parseAppLink(value), { kind: 'board', href, id: 'b_7060324397' }, value);
  assert.equal(editableLink('http://127.0.0.1:4870/b/b_7060324397'), href);
  for (const value of ['http://127.0.0.1:4871/b/b_7060324397', 'http://127.0.0.1:4870/api/boards/b_7060324397', 'http://example.com:4870/b/b_7060324397']) assert.equal(parseAppLink(value).kind, 'web', value);
  for (const value of ['cxboards://b/', 'cxboards://b/../etc', 'cxboards://board/b_7060324397', 'cxboards://b/b_70603/delete', 'cxboards://b:1/b_7060324397', 'cxboards://b/c_7060324397']) assert.throws(() => parseAppLink(value), value);
  assert.deepEqual(referenceNodes('See cxboards://b/b_7060324397.').filter(node => node.tagName === 'a').map(node => node.properties.href), [href]);
});
test('local document links and app schemes reject remote files, executables, and mutation commands', () => {
  for (const value of ['file://server/Note.md', 'file:///tmp/app.command', '/tmp/app.sh', 'file:///tmp/note.md?run=true', 'file:///tmp/note.md#fragment', 'javascript:alert(1)', 'data:text/html,test', 'obsidian://new?vault=Notes&file=oops&content=changed', 'obsidian://open?path=/tmp/note.md&append=true', 'cxtasks://run/T42', 'cxtasks://task/T42/delete', 'https://user:password@example.com', '/tmp/evil\u0000.md']) {
    assert.throws(() => parseAppLink(value), value); assert.equal(safeAppHref(value), '', value);
  }
  assert.equal(parseAppLink('obsidian://open?path=' + encodeURIComponent(file)).kind, 'obsidian');
  assert.equal(parseAppLink('obsidian://open?vault=Notes&file=Plan%23Heading').kind, 'obsidian');
});
test('reading links copied paths and task references without touching code or nested links', () => {
  const links = value => referenceNodes(value, { cxtasksLinks: true }).filter(node => node.tagName === 'a');
  assert.equal(links(file)[0].properties.href, fileLink(file));
  assert.equal(links(`Read "${file}" tomorrow.`)[0].properties.href, fileLink(file));
  assert.deepEqual(links('Follow T42 and task 86, then #9.').map(node => node.properties.href), ['cxtasks://task/T42']);
  for (const value of ['42', 'task 42', 'Task #42', '#42', 't42', 'Follow task 42, #42 and t42.']) assert.equal(links(value).length, 0, value);
  assert.equal(links('There are 42 tasks in 2026.').length, 0);
  assert.equal(links('abcT42 path/T42 T42_more').length, 0);
  const tree = { children: [{ tagName: 'p', children: [{ type: 'text', value: 'T42' }] }, { tagName: 'code', children: [{ type: 'text', value: 'T42' }] }, { tagName: 'a', properties: { href: 'https://example.com' }, children: [{ type: 'text', value: 'T42' }] }] };
  rehypeAppLinks({ cxtasksLinks: true })(tree);
  assert.equal(tree.children[0].children.some(node => node.tagName === 'a'), true);
  assert.equal(tree.children[1].children[0].type, 'text');
  assert.equal(tree.children[2].children[0].type, 'text');
});
test('task links default off, migrate without rewriting notes, and persist only after opt-in', async t => {
  const dir = await fs.mkdtemp(path.join(os.tmpdir(), 'margin-task-opt-in-'));
  t.after(() => fs.rm(dir, { recursive: true, force: true }));
  const store = await new NoteStore(dir).init();
  assert.equal((await store.read()).settings.cxtasksLinks, false);
  const note = await store.create({ title: 'References', body: 'T42 task 42 42' });
  const legacy = await store.read(); delete legacy.settings.cxtasksLinks;
  await fs.writeFile(store.file, JSON.stringify(legacy));
  const before = await fs.readFile(store.file, 'utf8');
  const reopened = await new NoteStore(dir).init();
  assert.equal((await reopened.read()).settings.cxtasksLinks, false);
  assert.equal(await fs.readFile(store.file, 'utf8'), before);
  assert.equal(referenceNodes('T42').some(node => node.tagName === 'a'), false);
  assert.equal(referenceNodes(file).some(node => node.tagName === 'a'), true);
  await reopened.setSettings({ cxtasksLinks: true });
  assert.equal((await new NoteStore(dir).read()).settings.cxtasksLinks, true);
  assert.equal((await reopened.get(note.id)).body, note.body);
  await reopened.setSettings({ cxtasksLinks: false });
  assert.equal((await new NoteStore(dir).read()).settings.cxtasksLinks, false);
  await assert.rejects(reopened.setSettings({ cxtasksLinks: 'yes' }));
});

test('automatic update checks default on, migrate, and persist when turned off', async t => {
  const dir = await fs.mkdtemp(path.join(os.tmpdir(), 'margin-update-pref-'));
  t.after(() => fs.rm(dir, { recursive: true, force: true }));
  const store = await new NoteStore(dir).init();
  assert.equal((await store.read()).settings.autoUpdateCheck, true);
  const legacy = await store.read(); delete legacy.settings.autoUpdateCheck;
  await fs.writeFile(store.file, JSON.stringify(legacy));
  const reopened = await new NoteStore(dir).init();
  assert.equal((await reopened.read()).settings.autoUpdateCheck, true, 'existing notebooks keep checking');
  await reopened.setSettings({ autoUpdateCheck: false });
  assert.equal((await new NoteStore(dir).read()).settings.autoUpdateCheck, false);
  await assert.rejects(reopened.setSettings({ autoUpdateCheck: 'no' }));
});

