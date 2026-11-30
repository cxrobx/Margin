#!/usr/bin/env node
// End-to-end smoke test of the built Tauri app, against a throwaway notebook.
//
//   node scripts/smoke.mjs [path/to/Margin Notes.app]
//
// Launches the app with MARGIN_SMOKE_TEST and MARGIN_SMOKE_PORT, which start a
// loopback-only hook (src-tauri/src/smoke.rs) that runs JS in the panel and
// reports the native panel state. Checks the edge tab, the slide, the notebook
// in the renderer, typing and autosave, MCP writes appearing live, pasted
// images through margin://attachment, links, preferences, and quitting.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { promises as fs, existsSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { NoteStore } from '../shared/store.mjs';

const root = path.dirname(path.dirname(fileURLToPath(import.meta.url)));
const app = process.argv[2] || path.join(root, 'src-tauri/target/release/bundle/macos/Margin Notes.app');
const binary = path.join(app, 'Contents/MacOS/Margin Notes');
const mcp = path.join(app, 'Contents/MacOS/margin-mcp');
if (!existsSync(binary)) { console.error(`No app at ${app}. Run npm run package first.`); process.exit(2); }

// Tauri's single-instance plugin hands a second launch to a running Margin
// (same bundle id) and exits, so the smoke app would never start.
const running = (await import('node:child_process')).spawnSync('/usr/bin/pgrep', ['-x', 'Margin Notes']).stdout.toString().trim();
if (running) { console.error(`Margin Notes is running (pid ${running.split('\n').join(', ')}). Quit it first: the smoke app would hand off to it and exit.`); process.exit(2); }

const dir = await fs.mkdtemp(path.join(process.env.MARGIN_SMOKE_DIR || tmpdir(), 'margin-smoke-'));
const port = 30000 + Math.floor(Math.random() * 20000);
const linkLog = path.join(dir, 'links.log');
const doc = path.join(dir, 'Design notes.md');
await fs.writeFile(doc, '---\ntitle: Smoke design\n---\n# Heading');
const store = await new NoteStore(dir).init();
await store.setDemoMode(true);

const child = spawn(binary, [], { env: { ...process.env, MARGIN_DATA_DIR: dir, MARGIN_SMOKE_TEST: '1', MARGIN_SMOKE_PORT: String(port), MARGIN_LINK_LOG: linkLog, MARGIN_LINK_APPS: 'onyx=/Applications/Onyx.app,cxtasks=/Applications/CXTasks.app' }, stdio: ['ignore', 'pipe', 'pipe'] });
let log = ''; child.stdout.on('data', d => log += d); child.stderr.on('data', d => log += d);
const exited = new Promise(resolve => child.once('exit', code => resolve(code)));

const request = async (pathname, body) => {
  for (let i = 0; ; i++) {
    try {
      const res = await fetch(`http://127.0.0.1:${port}${pathname}`, { method: body === undefined ? 'GET' : 'POST', body });
      return await res.json();
    } catch (e) { if (i > 100) throw e; await sleep(100); }
  }
};
const sleep = ms => new Promise(r => setTimeout(r, ms));
const run = async (code, window = 'panel') => {
  const r = await request(`/eval?window=${window}`, code);
  if (r.error) throw new Error(`Renderer check failed: ${code}\n${r.error}`);
  return r.value;
};
const status = () => request('/status');
const command = action => request('/command', action);
const waitFor = async (check, label) => { for (let i = 0; i < 100; i++) { if (await check()) return; await sleep(100); } throw new Error(`Timed out: ${label}`); };
const waitRun = (code, window) => waitFor(() => run(`return Boolean(${code})`, window), code);
const step = name => console.log(`ok - ${name}`);

try {
  await waitFor(async () => /renderer loaded/.test(log), 'the renderer to load');
  await waitRun(`document.querySelectorAll('.note-card').length === 6`);
  let s = await status();
  assert.equal(s.visible, false, 'startup leaves only the edge tab visible');
  assert.equal(s.resizable, false); assert.equal(s.decorated, false);
  assert.equal(s.allSpaces, true, 'the panel follows every Space'); assert.equal(s.hiddenInMissionControl, true);
  assert.equal(s.edges.length, s.monitors, 'one edge tab per display');
  await waitFor(async () => (await status()).edges.every(e => e.visible), 'edge tabs to show');
  step('startup: hidden panel, one edge tab per display, a utility window');

  await waitRun(`document.readyState === 'complete' && window.__TAURI_INTERNALS__`, s.edges[0].label);
  await sleep(300);
  await run(`document.querySelector('button').click()`, s.edges[0].label);
  await waitFor(async () => (await status()).phase === 'open', 'the edge tab to open the panel');
  s = await status();
  assert.equal(s.visible, true); assert.ok(s.edges.every(e => !e.visible), 'edge tabs hide while the panel is open');
  await waitRun(`document.getElementById('root').dataset.panelMotion === 'open'`);
  assert.equal(await run(`return getComputedStyle(document.getElementById('root')).transform`), 'matrix(1, 0, 0, 1, 0, 0)');
  step('the edge tab slides the panel open');

  // Showing the open panel again refocuses it; that path once took the motion
  // lock across set_focus, whose Focused event takes it again (a hang).
  await command('show'); await command('show');
  await waitFor(async () => (await status()).phase === 'open', 'the refocused panel to answer');
  assert.equal(await run(`return 1 + 1`), 2);
  step('showing an open panel refocuses it without hanging');

  // New note: type a title and body, then hiding flushes the autosave.
  await command('new-note');
  await waitRun(`document.querySelector('.editor-title')`);
  await run(`const t = document.querySelector('.editor-title'); t.focus(); document.execCommand('insertText', false, 'Typed in Tauri');`);
  await run(`const b = document.querySelector('.rich-body [contenteditable]') || document.querySelector('.rich-body'); b.focus(); document.execCommand('insertText', false, 'Body from the smoke test');`);
  await command('hide');
  await waitFor(async () => (await status()).phase === 'closed', 'the panel to close');
  await waitFor(async () => (await store.list({ query: 'Typed in Tauri' })).total === 1, 'the typed note to save');
  const typed = (await store.list({ query: 'Typed in Tauri' })).notes[0];
  assert.match(typed.body, /Body from the smoke test/);
  assert.ok((await status()).edges.every(e => e.visible), 'edge tabs return when the panel hides');
  // A closed panel stays ordered in, transparent and click-through: a hidden
  // WKWebView stops drawing, and the next open would flicker and wait.
  assert.equal((await status()).ordered, true, 'the closed panel is parked, not hidden');
  step('typing autosaves, and hiding flushes the editor');

  // An assistant writes over MCP while the panel is open; it appears live.
  await command('show');
  await waitFor(async () => (await status()).phase === 'open', 'reopen');
  await new Promise((resolve, reject) => {
    const c = spawn(mcp, ['capture'], { env: { ...process.env, MARGIN_DATA_DIR: dir } });
    c.on('exit', code => code === 0 ? resolve() : reject(new Error('capture failed'))); c.stdin.end('Captured while open');
  });
  await waitRun(`document.body.innerText.includes('Captured while open')`);
  step('notes written by margin-mcp appear in the open panel');

  // Pasted image: saved as an inline attachment and served by margin://attachment.
  const png = 'iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAAEUlEQVR4nGP4z8DwH4QZYAwAR8oH+WdZbrcAAAAASUVORK5CYII=';
  const pasted = await run(`const bytes = Uint8Array.from(atob('${png}'), c => c.charCodeAt(0)); const id = ${JSON.stringify(typed.id)}; const rev = (await window.margin.snapshot()).value.notes.find(n => n.id === id).revision; return window.margin.pasteImage(id, { bytes, name: 'shot.png' }, rev);`);
  assert.equal(pasted.ok, true, pasted.error);
  const attachment = pasted.value.attachment;
  assert.equal(attachment.inline, true);
  const size = await run(`const img = new Image(); img.src = 'margin://attachment/${attachment.id}'; await img.decode(); return [img.naturalWidth, img.naturalHeight];`);
  assert.deepEqual(size, [2, 2]);
  const blocked = await run(`try { const img = new Image(); img.src = 'margin://attachment/00000000-0000-4000-8000-000000000000'; await img.decode(); return 'loaded'; } catch { return 'refused'; }`);
  assert.equal(blocked, 'refused');
  step('pasted images save inline and load through margin://attachment');

  // Links: documents open in Onyx, T-numbers need the preference, notes open in Margin.
  const opened = await run(`return window.margin.openLink(${JSON.stringify(doc)})`);
  assert.equal(opened.ok, true, opened.error);
  assert.match(await fs.readFile(linkLog, 'utf8'), /Onyx\.app\t.*Design notes\.md/);
  assert.match((await run(`return window.margin.openLink('T42')`)).error, /Enable CXTasks links/);
  const chip = await run(`return window.margin.linkPreview(${JSON.stringify(doc)})`);
  assert.equal(chip.value.title, 'Smoke design');
  const noteLink = await run(`return window.margin.openLink('margin://note/${typed.id}')`);
  assert.equal(noteLink.ok, true);
  // A stray navigation must not replace the notebook with a web page.
  await run(`location.href = 'https://example.com/'`);
  await sleep(500);
  assert.equal(await run(`return location.protocol + '//' + location.host`), 'tauri://localhost');
  assert.equal(await run(`return window.open('https://example.com/') === null`), true);
  step('links route to their apps, chips read document titles, and the page stays put');

  // Dropped Markdown: the webview gives the page the file but not its path, so
  // Rust reads the drag pasteboard to import images in its attachments/ folder.
  const dropDir = path.join(dir, 'drop');
  await fs.mkdir(path.join(dropDir, 'attachments'), { recursive: true });
  await fs.writeFile(path.join(dropDir, 'attachments', 'dot.png'), Buffer.from(png, 'base64'));
  const dropText = '# Dropped with an image\n\n![dot](attachments/dot.png)\n';
  await fs.writeFile(path.join(dropDir, 'Dropped.md'), dropText);
  const board = (await import('node:child_process')).spawnSync('/usr/bin/osascript', ['-l', 'JavaScript', '-e', `ObjC.import('AppKit'); const pb = $.NSPasteboard.pasteboardWithName('Apple CFPasteboard drag'); pb.clearContents; pb.writeObjects($([$.NSURL.fileURLWithPath(${JSON.stringify(path.join(dropDir, 'Dropped.md'))})])); 'ok'`], { encoding: 'utf8' });
  assert.equal(board.stdout.trim(), 'ok', board.stderr);
  const dropped = await run(`return window.margin.dropMarkdown([new File([${JSON.stringify(dropText)}], 'Dropped.md')], 'inbox')`);
  assert.equal(dropped.ok, true, dropped.error);
  const droppedNote = (await store.list({ query: 'Dropped with an image' })).notes[0];
  assert.equal(droppedNote?.attachments?.length, 1, 'the dropped note brings its image');
  const tooBig = await run(`return window.margin.dropMarkdown([new File(['x'.repeat(1_000_001)], 'Big.md')], 'inbox')`);
  assert.match(tooBig.error, /smaller than 1 MB/);
  step('dropped Markdown imports with its attachments, and large files are refused');

  // Preferences: the left edge moves the panel and the tabs; connections name margin-mcp.
  const settings = await run(`return window.margin.settings({ edge: 'left' })`);
  assert.equal(settings.value.edge, 'left');
  const info = await run(`return window.margin.connections()`);
  assert.match(info.value.claude, /margin-mcp'$/);
  assert.equal(info.value.dataDir, dir);
  await run(`return window.margin.settings({ edge: 'right' })`);
  step('preferences save, and the assistant setup names the bundled margin-mcp');

  // Rapid toggles settle in a consistent state.
  for (let i = 0; i < 5; i++) await command('toggle');
  await waitFor(async () => ['open', 'closed'].includes((await status()).phase), 'rapid toggles to settle');
  await sleep(1500);
  s = await status();
  assert.equal(s.visible, s.phase === 'open', 'the window agrees with the motion');
  step('rapid toggles settle');

  // A system quit (AppleScript, the Dock, logout) must not be refused.
  const quit = (await import('node:child_process')).spawnSync('/usr/bin/osascript', ['-e', `tell application id "local.margin.notes" to quit`], { encoding: 'utf8', timeout: 15000 });
  assert.equal(await Promise.race([exited, sleep(8000).then(() => 'timeout')]), 0, `a system quit exits cleanly (${quit.stderr || 'no error'})`);
  step('a system quit saves and exits');
  console.log('\nSMOKE OK');
} catch (error) {
  console.error(error);
  console.error('--- app log ---\n' + log);
  process.exitCode = 1;
} finally {
  child.kill();
  if (!process.exitCode) await fs.rm(dir, { recursive: true, force: true }); else console.error(`Kept ${dir}`);
}
