import '@xterm/xterm/css/xterm.css';
import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { App } from './App';
import { runCommand } from './commands';
import { commandForEvent } from './keymap';
import { IS_DEV, PLATFORM } from './platform';
import { useApp } from './store/app';
import { loadPrefs } from './store/prefs';
import { startDaemonSync } from './sync';
import { addProjectAt } from './sidebar/controller';
import { screens } from './terminal/registry';
import './index.css';

startDaemonSync();

// Preferences (terminal keys first) live in the daemon's ui.state; load on each ready connection.
let prefsEpoch = -1;
useApp.subscribe((s) => {
  if (s.connection.status === 'ready' && s.connection.epoch !== prefsEpoch) {
    prefsEpoch = s.connection.epoch;
    void loadPrefs();
  }
});

// App shortcuts win over the terminal: handled in the capture phase, before xterm sees the key.
window.addEventListener(
  'keydown',
  (e) => {
    const id = commandForEvent(PLATFORM, IS_DEV, e);
    if (id === null) return;
    e.preventDefault();
    e.stopPropagation();
    runCommand(id);
  },
  true,
);

// E2E runs (main loads `#e2e` when FORGE_E2E=1, unpackaged only) read terminal text through this
// hook, since the WebGL renderer draws to a canvas. Read-only; nothing the page could not see
// anyway. The condition is constant-folded at build time, so production bundles (mode
// `production`) do not contain the hook at all; only dev and `--mode e2e` builds do.
if ((import.meta.env.DEV || import.meta.env.MODE === 'e2e') && window.location.hash === '#e2e') {
  Object.assign(window, { __forgeE2E: { screens, addProject: addProjectAt } });
}

const rootElement = document.getElementById('root');
if (rootElement === null) {
  throw new Error('Missing #root element');
}

createRoot(rootElement).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
