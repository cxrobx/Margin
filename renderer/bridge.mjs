// window.margin for the Tauri app: the same API the Electron preload
// (app/preload.cjs) exposed, so the React app is unchanged. Every request goes
// through Rust's `call(channel, args)`, whose channels are the old ipcMain
// names, and resolves to { ok, value } or { ok: false, error, conflict }.
import { invoke } from '@tauri-apps/api/core';
import { getCurrentWebviewWindow } from '@tauri-apps/api/webviewWindow';
import { ipcArgs } from './ipc-args.mjs';

const current = (() => { try { return getCurrentWebviewWindow(); } catch { return null; } })();
const call = (channel, ...args) => invoke('call', { channel, args: ipcArgs(args) });

// Events Rust sends to this window. Listeners register at once; the returned
// function removes them, like ipcRenderer.removeListener did.
function on(event, fn) {
  let stop = null, stopped = false;
  current?.listen(event, e => fn(e.payload)).then(unlisten => { if (stopped) unlisten(); else stop = unlisten; });
  return () => { stopped = true; stop?.(); };
}

const MAX_BYTES = 25 * 1024 * 1024;
async function sendBytes(kind, id, file, extra = {}) {
  const size = file.byteLength ?? file.size;
  if (!size || size > MAX_BYTES) return { ok: false, error: kind === 'paste' ? 'Images are limited to 25 MB.' : 'Attachments are limited to 25 MB.' };
  const bytes = file instanceof Uint8Array ? file : new Uint8Array(await file.arrayBuffer());
  const headers = { 'x-kind': kind, 'x-note-id': id, 'x-name': encodeURIComponent(extra.name ?? file.name ?? ''), ...(extra.revision !== undefined ? { 'x-revision': String(extra.revision) } : {}) };
  return invoke('attach_bytes', bytes, { headers });
}

// Rust asks the open editor to save before hiding, quitting or importing.
on('margin:flush', async token => {
  let ok = true;
  try {
    const detail = {};
    window.dispatchEvent(new CustomEvent('margin:flush-note', { detail }));
    ok = (await detail.pending) !== false;
  } catch { ok = false; }
  invoke('flushed', { token, ok }).catch(() => {});
});

window.margin = {
  appearancePreferences: () => call('appearance:preferences').then(r => r.value),
  onAppearancePreferences: fn => on('appearance:preferences', fn),
  snapshot: () => call('notes:snapshot'),
  demo: enabled => call('notebook:demo', enabled),
  resetNotebook: revision => call('notebook:reset', revision),
  create: input => call('notes:create', input),
  duplicate: id => call('notes:duplicate', id),
  history: id => call('notes:history', id),
  restoreVersion: (id, version, revision) => call('notes:restore-version', id, version, revision),
  copyLink: id => call('notes:copy-link', id),
  onOpenNote: fn => on('notes:open', fn),
  prepareImport: () => call('notebook:prepare-import'),
  backups: () => call('notebook:backups'),
  previewBackup: name => call('notebook:preview-backup', name),
  applyImport: (token, mode) => call('notebook:apply-import', token, mode),
  importMarkdown: (folderId, directory = false) => call('markdown:import', folderId, directory),
  // The webview can read dropped files but not their paths.
  // The webview has the dropped files but not their paths; Rust finds the
  // paths on the drag pasteboard (for attachments/) and falls back to the text.
  dropMarkdown: async (files, folderId) => {
    if (files.some(file => file.size > 1_000_000)) return { ok: false, error: 'Choose regular text files smaller than 1 MB.' };
    return call('markdown:drop', await Promise.all(files.map(async file => ({ name: file.name, size: file.size, text: await file.text() }))), folderId);
  },
  exportMarkdown: options => call('markdown:export', options),
  update: (id, input) => call('notes:update', id, input),
  sectionAppearance: (id, input) => call('sections:appearance', id, input),
  chooseIcon: () => call('icons:choose'),
  reorderNote: (id, targetId, placement) => call('notes:reorder', id, targetId, placement),
  reorderTab: (id, targetId, placement) => call('folders:reorder', id, targetId, placement),
  trash: id => call('notes:trash', id),
  restore: id => call('notes:restore', id),
  toggleTask: (id, line, done, revision) => call('notes:task', id, line, done, revision),
  createFolder: (name, color, parentId = null) => call('folders:create', name, color, parentId),
  renameFolder: (id, name) => call('folders:rename', id, name),
  updateFolder: (id, name, parentId) => call('folders:update', id, name, parentId),
  moveFolder: (id, parentId, targetId = null, placement = 'after') => call('folders:move', id, parentId, targetId, placement),
  createDivider: (view, label, targetId = null, placement = 'before') => call('dividers:create', view, label, targetId, placement),
  renameDivider: (id, label) => call('dividers:rename', id, label),
  deleteDivider: id => call('dividers:delete', id),
  deleteFolder: id => call('folders:delete', id),
  settings: patch => call('settings:set', patch),
  launchAtStartup: () => call('startup:get'),
  setLaunchAtStartup: enabled => call('startup:set', enabled),
  vaultTheme: (refresh = false) => call('themes:vault', refresh),
  saveTheme: (name, id) => call('themes:save', name, id),
  deleteTheme: id => call('themes:delete', id),
  connections: () => call('app:connections'),
  attach: id => call('notes:attach', id),
  pasteImage: (id, image, revision) => sendBytes('paste', id, image.bytes, { name: image.name, revision }),
  dropFiles: async (id, files) => {
    if (!Array.isArray(files) || files.length > 20) return { ok: false, error: 'Drop up to 20 files at once.' };
    let result = { ok: true, value: null };
    for (const file of files) { result = await sendBytes('drop', id, file); if (!result.ok) break; }
    return result;
  },
  openAttachment: id => call('app:attachment', id),
  openLink: (url, preferred) => call('app:link', url, preferred),
  linkMenu: url => call('app:link-menu', url),
  linkPreview: url => call('app:link-preview', url),
  linkApps: () => call('app:link-apps'),
  showData: () => call('app:data'),
  export: () => call('app:export'),
  copy: text => call('app:copy', text),
  nativeEdit: action => call('app:native-edit', action),
  onEditCommand: fn => on('app:edit-command', fn),
  hide: () => call('app:hide'),
  panelPrepared: id => invoke('panel_motion', { step: 'ready', id }),
  panelFinished: id => invoke('panel_motion', { step: 'finished', id }),
  onPanelPrepare: fn => on('panel:motion-prepare', fn),
  onPanelStart: fn => on('panel:motion-start', fn),
  onPanelSettle: fn => on('panel:motion-settle', fn),
  onChange: fn => on('notes:changed', fn),
  onVaultStatus: fn => on('vault:status', fn),
  onNew: fn => on('app:new', fn)
};

// Tell Rust the panel can open once the app has mounted and is listening.
const ready = () => setTimeout(() => invoke('renderer_ready').catch(() => {}), 0);
if (document.readyState === 'complete') ready(); else window.addEventListener('load', ready, { once: true });
