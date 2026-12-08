import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import {
  app,
  BrowserWindow,
  dialog,
  ipcMain,
  Notification,
  session,
  shell,
  type WebContents,
} from 'electron';
import { IpcChannel } from '../shared/bridge';
import { DaemonClient } from './daemon/client';
import {
  ChannelTracker,
  detachOwner,
  isTrustedSender,
  registerIpc,
  senderInfo,
  trustedUrlMatcher,
} from './daemon/ipc';
import { DaemonLauncher, resolveDaemonBinary } from './daemon/launcher';
import { allowedExternalUrl } from './external-url';
import { pruneScratchDirs, registerOsIpc } from './os-ipc';
import { navigationAllowed, runtimeFlags } from './runtime-flags';

const rendererIndex = join(__dirname, '../renderer/index.html');
/**
 * Dev/test switches, all ignored when packaged. E2E runs (FORGE_E2E=1) load the renderer with
 * `#e2e` so an e2e build exposes a read-only screen-text hook. Headless (FORGE_HEADLESS=1,
 * implied by e2e) never shows the window: the page renders offscreen; capture it with
 * `webContents.capturePage()`.
 */
const { isDev, devUrl, e2e, headless } = runtimeFlags(process.env, app.isPackaged);

let mainWindow: BrowserWindow | null = null;
const tracker = new ChannelTracker();

// One daemon connection for the whole app, owned by main (D-025). The daemon is never killed
// on quit: its sessions outlive the UI.
const launcher = new DaemonLauncher({
  binaryPath: resolveDaemonBinary({
    env: process.env,
    isPackaged: app.isPackaged,
    appPath: app.getAppPath(),
    resourcesPath: process.resourcesPath,
  }),
  env: process.env,
  // Resolved at first launch, after `ready`.
  stderrLogPath: () => join(app.getPath('logs'), 'forged-stderr.log'),
});
const daemon = new DaemonClient({
  connect: launcher.connect,
  client: { name: 'forge-desktop', version: app.getVersion() },
});

function appContents(): WebContents | null {
  return mainWindow !== null && !mainWindow.isDestroyed() ? mainWindow.webContents : null;
}

daemon.onState((state) => {
  tracker.setConnection(state);
  appContents()?.send(IpcChannel.Connection, state);
});
daemon.onEvent((event) => {
  // The daemon already dropped this channel: never send it a detach later.
  if (event.kind === 'sessionDetached') tracker.forget(event.channel);
  appContents()?.send(IpcChannel.Event, event);
});
daemon.onOutput((channel, data) => {
  appContents()?.send(IpcChannel.Output, channel, data);
});

function createMainWindow(): BrowserWindow {
  const win = new BrowserWindow({
    width: 1280,
    height: 800,
    minWidth: 640,
    minHeight: 400,
    title: 'Forge',
    show: false,
    backgroundColor: '#0b0d10',
    webPreferences: {
      preload: join(__dirname, '../preload/index.js'),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
      webSecurity: true,
      allowRunningInsecureContent: false,
      webviewTag: false,
      spellcheck: false,
      // Headless: render offscreen (never on the display) and keep timers running, so tests
      // can drive and capture the page reliably.
      backgroundThrottling: !headless,
      offscreen: headless,
    },
  });

  const contentsId = win.webContents.id;
  // A reload or crash orphans the channels the old page attached: detach them.
  win.webContents.on('did-start-navigation', (details) => {
    if (details.isMainFrame && !details.isSameDocument) detachOwner(tracker, daemon, contentsId);
  });
  win.webContents.on('render-process-gone', () => {
    detachOwner(tracker, daemon, contentsId);
  });
  win.on('closed', () => {
    detachOwner(tracker, daemon, contentsId);
    if (mainWindow === win) mainWindow = null;
  });

  win.once('ready-to-show', () => {
    if (headless) return;
    win.show();
  });

  // Never open new Electron windows from content; send https links to the OS browser.
  win.webContents.setWindowOpenHandler(({ url }) => {
    const external = allowedExternalUrl(url);
    if (external !== null) {
      void shell.openExternal(external);
    }
    return { action: 'deny' };
  });

  // The renderer must never navigate away from the app bundle.
  win.webContents.on('will-navigate', (event, url) => {
    if (!navigationAllowed(devUrl, url)) {
      event.preventDefault();
    }
  });

  if (devUrl !== undefined) {
    void win.loadURL(e2e ? `${devUrl}#e2e` : devUrl);
  } else {
    void win.loadFile(rendererIndex, e2e ? { hash: 'e2e' } : {});
  }

  mainWindow = win;
  return win;
}

app.enableSandbox();

void app.whenReady().then(() => {
  // Deny all permission requests (camera, mic, geolocation, notifications, ...) until needed.
  session.defaultSession.setPermissionRequestHandler((_wc, _permission, callback) => {
    callback(false);
  });
  session.defaultSession.setPermissionCheckHandler(() => false);

  const isTrustedUrl = trustedUrlMatcher(devUrl, pathToFileURL(rendererIndex).href);
  registerIpc({
    ipcMain,
    backend: daemon,
    isTrustedUrl,
    appContents,
    getConnection: () => daemon.state,
    isDev,
    tracker,
  });
  // Notifications shown and not yet dismissed; kept referenced so their click handler survives GC.
  const liveNotes = new Set<Notification>();
  registerOsIpc({
    ipcMain,
    trusted: (e) => isTrustedSender(senderInfo(e, appContents()), isTrustedUrl),
    window: () => (mainWindow !== null && !mainWindow.isDestroyed() ? mainWindow : null),
    headless,
    showOpenDialog: (win, opts) => dialog.showOpenDialog(win, opts),
    showNotification: (note, onClick) => {
      if (!Notification.isSupported()) return;
      const n = new Notification({ title: note.title, body: note.body });
      liveNotes.add(n);
      const forget = (): void => {
        liveNotes.delete(n);
      };
      n.on('click', () => {
        forget();
        onClick();
      });
      n.on('close', forget);
      n.show();
    },
  });
  // Best effort, in the background: old empty Demo scratch folders only.
  void pruneScratchDirs();
  daemon.start();

  createMainWindow();

  app.on('activate', () => {
    if (BrowserWindow.getAllWindows().length === 0) {
      createMainWindow();
    }
  });
});

app.on('before-quit', () => {
  // Closes our connection only; forged and its sessions keep running.
  daemon.stop();
});

app.on('window-all-closed', () => {
  if (process.platform !== 'darwin') {
    app.quit();
  }
});

// Block <webview> and any attempt to attach one.
app.on('web-contents-created', (_event, contents) => {
  contents.on('will-attach-webview', (event) => {
    event.preventDefault();
  });
});
