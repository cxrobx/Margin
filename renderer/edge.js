// The screen-edge tab: one small window per display while the panel is hidden.
import { invoke } from '@tauri-apps/api/core';
import { getCurrentWebviewWindow } from '@tauri-apps/api/webviewWindow';
import './edge.css';

const side = value => document.body.classList.toggle('left', value === 'left');
document.querySelector('button').addEventListener('click', () => invoke('edge_open'));
getCurrentWebviewWindow().listen('edge:side', event => side(event.payload));
invoke('edge_side').then(side).catch(() => {});
