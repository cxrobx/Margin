import test from 'node:test';
import assert from 'node:assert/strict';
import { promises as fs } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';
import { NoteStore } from '../shared/store.mjs';
import { existsSync } from 'node:fs';

// Every check runs against the shipped Rust server (src-tauri, `margin-mcp`)
// and the Node reference server, so the two can't drift apart.
const nodeServer = { name: 'node', command: process.execPath, args: [fileURLToPath(new URL('../server/index.mjs', import.meta.url))] };
const rustBinary = process.env.MARGIN_MCP_BIN || ['release', 'debug'].map(p => fileURLToPath(new URL(`../src-tauri/target/${p}/margin-mcp`, import.meta.url))).find(existsSync);
const servers = [nodeServer, ...(rustBinary ? [{ name: 'rust', command: rustBinary, args: [] }] : [])];
if (!rustBinary) console.warn('margin-mcp is not built; run `cargo build --bin margin-mcp` in src-tauri to test the Rust server too.');

for (const server of servers) test(`${server.name}: stdio MCP creates notes and inputs visible to the app storage, and protects concurrent edits`, async t => {
  const dir = await fs.mkdtemp(path.join(tmpdir(), 'margin-mcp-'));
  t.after(() => fs.rm(dir, { recursive: true, force: true }));
  const client = new Client({ name: 'test-codex', version: '1.0.0' });
  const transport = new StdioClientTransport({ command: server.command, args: server.args, env: { ...process.env, MARGIN_DATA_DIR: dir }, stderr: 'pipe' });
  await client.connect(transport); t.after(() => client.close());
  const tools = await client.listTools(); assert.equal(tools.tools.length, 17);
  assert.ok(tools.tools.find(t => t.name === 'list_notes').annotations.readOnlyHint);
  const call = async (name, args) => { const result = await client.callTool({ name, arguments: args }); assert.ok(!result.isError, result.content?.[0]?.text); return JSON.parse(result.content[0].text); };
  const folder = await call('create_folder', { name: 'Agent workspace', color: 'sage' });
  const note = await call('create_note', { title: 'Conversation decisions', body: 'We chose local storage.', folderId: folder.id, source: 'Codex' });
  await call('add_input', { id: note.id, type: 'task', text: 'Review the beta', source: 'Claude' });
  await call('add_input', { id: note.id, type: 'link', text: 'MCP docs', url: 'https://modelcontextprotocol.io', source: 'Codex' });
  await call('add_input', { id: note.id, type: 'code', text: 'const a = `literal`;', language: 'js', source: 'Codex' });
  const store = await new NoteStore(dir).init(); const saved = await store.get(note.id);
  assert.match(saved.body, /- \[ \] Review the beta/); assert.match(saved.body, /\[MCP docs\]/); assert.match(saved.body, /```js\nconst a/);
  const stale = await client.callTool({ name: 'update_note', arguments: { id: note.id, body: 'overwrite', expectedRevision: note.revision } });
  assert.equal(stale.isError, true); assert.match(stale.content[0].text, /changed in another app/);
  assert.equal((await store.get(note.id)).body, saved.body);
  const lines = saved.body.split('\n'); const line = lines.findIndex(l => l.startsWith('- [ ]'));
  await call('toggle_task', { id: note.id, line, completed: true, expectedRevision: saved.revision });
  const read = await call('read_note', { id: note.id }); assert.match(read.body, /- \[x\] Review/);
  const found = await call('list_notes', { query: 'Conversation', folderId: folder.id }); assert.equal(found.total, 1);
  const resource = await client.readResource({ uri: `margin://notes/${note.id}` }); assert.match(resource.contents[0].text, /We chose local storage/);
  const invalid = await client.callTool({ name: 'add_input', arguments: { id: note.id, type: 'link', text: 'bad', url: 'file:///etc/passwd' } }); assert.equal(invalid.isError, true);
  await call('trash_note', { id: note.id }); assert.equal((await call('list_notes', { query: 'Conversation', folderId: folder.id })).total, 0);
  await call('restore_note', { id: note.id }); assert.equal((await call('list_notes', { query: 'Conversation', folderId: folder.id })).total, 1);
  const history = await call('note_history', { id: note.id });
  assert.ok(history.versions.some(version => version.revision === note.revision));
  assert.equal((await call('read_note_version', { id: note.id, revision: note.revision })).note.body, 'We chose local storage.');
  assert.equal((await call('note_link', { id: note.id })).url, `margin://note/${note.id}`);
  const copy = await call('duplicate_note', { id: note.id, source: 'Claude' });
  assert.notEqual(copy.id, note.id); assert.equal(copy.source, 'Claude');
  const restoreStale = await client.callTool({ name: 'restore_note_version', arguments: { id: note.id, revision: note.revision, expectedRevision: note.revision } });
  assert.equal(restoreStale.isError, true);
  const restored = await call('restore_note_version', { id: note.id, revision: note.revision, expectedRevision: (await store.get(note.id)).revision });
  assert.equal(restored.body, 'We chose local storage.');
  assert.equal(tools.tools.find(tool => tool.name === 'restore_note_version').annotations.destructiveHint, true);
  await store.setDemoMode(true);
  assert.equal((await call('list_notes', {})).demoMode, true);
  assert.equal((await call('list_folders', {})).demoMode, true);
  const demoInput = await call('create_note', { title: 'Demo MCP input', source: 'Codex' });
  const privateRead = await client.callTool({ name: 'read_note', arguments: { id: note.id } });
  assert.equal(privateRead.isError, true);
  await store.setDemoMode(false);
  assert.equal((await call('list_notes', {})).demoMode, false);
  assert.equal((await call('list_notes', { query: 'Demo MCP input' })).total, 0);
  assert.match((await call('read_note', { id: note.id })).body, /We chose local storage/);
  await assert.rejects(() => store.get(demoInput.id), /not found/);

});
for (const server of servers) test(`${server.name}: HTTP mode serves separate sessions from one process, rejects foreign hosts, and keeps concurrent writes`, async t => {
  const { spawn } = await import('node:child_process');
  const http = await import('node:http');
  const { StreamableHTTPClientTransport } = await import('@modelcontextprotocol/sdk/client/streamableHttp.js');
  const dir = await fs.mkdtemp(path.join(tmpdir(), 'margin-mcp-http-'));
  t.after(() => fs.rm(dir, { recursive: true, force: true }));
  const port = 20000 + Math.floor(Math.random() * 20000);
  const child = spawn(server.command, [...server.args, '--http', String(port)], { env: { ...process.env, MARGIN_DATA_DIR: dir }, stdio: ['ignore', 'ignore', 'pipe'] });
  t.after(() => child.kill());
  await new Promise((resolve, reject) => {
    let log = ''; child.stderr.on('data', d => { log += d; if (log.includes('listening on')) resolve(); });
    child.once('exit', code => reject(new Error(`server exited ${code}: ${log}`)));
  });
  const url = new URL(`http://127.0.0.1:${port}/mcp`);
  const connect = async name => { const client = new Client({ name, version: '1.0.0' }); await client.connect(new StreamableHTTPClientTransport(url)); t.after(() => client.close()); return client; };
  const [a, b] = await Promise.all([connect('a'), connect('b')]);
  assert.equal((await a.listTools()).tools.length, 17);
  const call = async (client, name, args) => { const result = await client.callTool({ name, arguments: args }); assert.ok(!result.isError, result.content?.[0]?.text); return JSON.parse(result.content[0].text); };
  const made = await Promise.all(Array.from({ length: 10 }, (_, i) => call(i % 2 ? a : b, 'create_note', { title: `Concurrent ${i}`, source: i % 2 ? 'Codex' : 'Claude' })));
  assert.equal(new Set(made.map(n => n.id)).size, 10);
  assert.equal((await call(b, 'list_notes', { query: 'Concurrent' })).total, 10);
  const status = headers => new Promise((resolve, reject) => {
    const req = http.request({ host: '127.0.0.1', port, path: '/mcp', method: 'POST', headers: { 'content-type': 'application/json', accept: 'application/json, text/event-stream', ...headers } }, res => { res.resume(); resolve(res.statusCode); });
    req.on('error', reject); req.end(JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'x', version: '1' } } }));
  });
  assert.equal(await status({ host: `evil.example:${port}` }), 403);
  assert.equal(await status({ origin: 'http://evil.example' }), 403);
  assert.equal(await status({ 'mcp-session-id': '00000000-0000-4000-8000-000000000000' }), 404);
});
test('Margin 0.1.x registrations (Electron-as-Node calls) reach margin-mcp after the update', async t => {
  const appBinary = ['release', 'debug'].map(p => fileURLToPath(new URL(`../src-tauri/target/${p}/margin`, import.meta.url))).find(existsSync);
  if (!appBinary || !rustBinary) return t.skip('the app is not built');
  const dir = await fs.mkdtemp(path.join(tmpdir(), 'margin-legacy-'));
  t.after(() => fs.rm(dir, { recursive: true, force: true }));
  const env = { ...process.env, MARGIN_DATA_DIR: dir, ELECTRON_RUN_AS_NODE: '1' };
  // The binaries sit side by side in target/, as they do in Contents/MacOS.
  const client = new Client({ name: 'legacy', version: '1.0.0' });
  await client.connect(new StdioClientTransport({ command: appBinary, args: ['/Applications/Margin Notes.app/Contents/Resources/app/server/index.mjs'], env, stderr: 'pipe' }));
  t.after(() => client.close());
  assert.equal((await client.listTools()).tools.length, 17);
  const { spawnSync } = await import('node:child_process');
  const capture = spawnSync(appBinary, ['/Applications/Margin Notes.app/Contents/Resources/app/scripts/capture.mjs'], { env, input: 'Old Alfred workflow', encoding: 'utf8' });
  assert.equal(capture.status, 0, capture.stderr);
  assert.equal(JSON.parse(capture.stdout).title, 'Old Alfred workflow');
});
