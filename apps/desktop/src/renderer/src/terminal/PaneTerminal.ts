import { ErrorCode, type SessionInfo, type TermSize } from '@forge/protocol';
import { FitAddon } from '@xterm/addon-fit';
import { Unicode11Addon } from '@xterm/addon-unicode11';
import { WebLinksAddon } from '@xterm/addon-web-links';
import { WebglAddon } from '@xterm/addon-webgl';
import { Terminal } from '@xterm/xterm';
import type { ConnectionState, ForgeBridge, Unsubscribe } from '../../../shared/bridge';
import { call, DaemonError } from '../daemon';
import type { DetachReason, PaneStatus } from '../store/app';
import { TERMINAL_FONT, TERMINAL_THEME } from './theme';

/** How a pane talks back to the stores (kept out of this class for testability). */
export interface PaneHooks {
  onSession(paneId: string, sessionId: string | undefined): void;
  onStatus(paneId: string, status: PaneStatus): void;
  /** Short transient notice shown over the pane; null clears it. */
  onNotice(paneId: string, text: string | null): void;
  onFocus(paneId: string): void;
  /** True if this pane should hold keyboard focus (focused pane of the visible tab). */
  wantsFocus(paneId: string): boolean;
  /** True for key events that trigger an app command; those never reach the shell. */
  isAppShortcut(e: KeyboardEvent): boolean;
  sessionInfo(sessionId: string): SessionInfo | undefined;
  /** Worktree path of the workspace this pane lives in; undefined in `shells`. */
  workspaceOf?(paneId: string): string | undefined;
}

const RESIZE_DEBOUNCE_MS = 60;
/** How long the re-attach notice stays up. */
const NOTICE_MS = 4000;
/** Detaches closer together than this count as repeated: re-attach with growing delay. */
const REPEAT_WINDOW_MS = 5000;
const REATTACH_BACKOFF_FIRST_MS = 250;
const REATTACH_BACKOFF_MAX_MS = 5000;

/**
 * Delay before re-attaching after a slow-consumer detach: immediate the first time, then
 * doubling while detaches keep coming within `REPEAT_WINDOW_MS`, so a pane that cannot keep up
 * never spins in a tight detach/attach loop.
 */
export function reattachDelay(previousDelayMs: number | null, sinceLastDetachMs: number): number {
  if (previousDelayMs === null || sinceLastDetachMs > REPEAT_WINDOW_MS) return 0;
  return Math.min(
    REATTACH_BACKOFF_MAX_MS,
    previousDelayMs === 0 ? REATTACH_BACKOFF_FIRST_MS : previousDelayMs * 2,
  );
}

function binaryToBytes(data: string): Uint8Array {
  const out = new Uint8Array(data.length);
  for (let i = 0; i < data.length; i++) out[i] = data.charCodeAt(i) & 0xff;
  return out;
}

/**
 * One pane's terminal: an xterm.js instance bound to a daemon session. Lives outside React so
 * splitting, tab switches and re-renders only move its DOM element; the terminal, its scrollback
 * and its channel survive.
 */
export class PaneTerminal {
  readonly element: HTMLDivElement;
  private readonly term: Terminal;
  private readonly fit = new FitAddon();
  private opened = false;
  private observer: ResizeObserver | null = null;
  private fitFrame = 0;
  private resizeTimer: ReturnType<typeof setTimeout> | null = null;
  private sessionId: string | undefined;
  private channel: number | null = null;
  private offOutput: Unsubscribe | null = null;
  private conn: ConnectionState | null = null;
  private boundEpoch = -1;
  private hasOutput = false;
  private exited = false;
  /**
   * The daemon dropped our channel (slow consumer) or a re-attach failed: a re-attach is
   * scheduled, and Enter / the reattach command start it now.
   */
  private detached = false;
  /** Creating or attaching the pane's session failed (not a re-attach): Enter retries. */
  private startFailed = false;
  private reattachTimer: ReturnType<typeof setTimeout> | null = null;
  private noticeTimer: ReturnType<typeof setTimeout> | null = null;
  private lastDetachAt: number | null = null;
  private lastReattachDelay: number | null = null;
  private disposed = false;

  constructor(
    readonly paneId: string,
    sessionId: string | undefined,
    private readonly hooks: PaneHooks,
    private readonly bridge: ForgeBridge = window.forge,
    /**
     * Shows a session it does not own (an agent's live terminal, D-040): it only ever attaches
     * to `sessionId`; it never creates, restarts or closes a session.
     */
    readonly owned = false,
  ) {
    this.sessionId = sessionId;
    this.element = document.createElement('div');
    this.element.className = 'h-full w-full';
    this.element.addEventListener('focusin', () => {
      this.hooks.onFocus(this.paneId);
    });
    this.term = new Terminal({
      allowProposedApi: true,
      fontFamily: TERMINAL_FONT,
      fontSize: 13,
      lineHeight: 1.2,
      cursorBlink: true,
      cursorStyle: 'bar',
      scrollback: 10_000,
      theme: TERMINAL_THEME,
      drawBoldTextInBrightColors: false,
      macOptionIsMeta: true,
    });
    this.term.loadAddon(this.fit);
    this.term.loadAddon(new Unicode11Addon());
    this.term.unicode.activeVersion = '11';
    // window.open is routed by main's window-open handler to the OS browser (https only).
    this.term.loadAddon(
      new WebLinksAddon((_event, uri) => {
        window.open(uri, '_blank', 'noopener');
      }),
    );
    this.term.attachCustomKeyEventHandler((e) => !this.hooks.isAppShortcut(e));
    this.term.onData((data) => {
      this.input(data);
    });
    this.term.onBinary((data) => {
      this.input(binaryToBytes(data));
    });
    this.term.onResize(() => {
      this.scheduleResize();
    });
  }

  get currentSessionId(): string | undefined {
    return this.sessionId;
  }

  /** Attaches the terminal's DOM to `host` (opening xterm on first use). */
  mount(host: HTMLElement): void {
    if (this.disposed) return;
    host.appendChild(this.element);
    if (!this.opened) {
      this.term.open(this.element);
      this.opened = true;
      this.loadWebgl();
    }
    this.observer?.disconnect();
    this.observer = new ResizeObserver(() => {
      this.scheduleFit();
    });
    this.observer.observe(host);
    this.fitNow();
    // Moving a focused element in the DOM drops focus, and panes can mount after the effect
    // that focuses them (split groups render children late): claim focus here too.
    if (this.hooks.wantsFocus(this.paneId)) this.term.focus();
    // Bind now that the real size is known.
    if (this.conn !== null) this.sync(this.conn);
  }

  unmount(): void {
    this.observer?.disconnect();
    this.observer = null;
    cancelAnimationFrame(this.fitFrame);
    this.element.remove();
  }

  focus(): void {
    if (this.opened && !this.disposed) this.term.focus();
  }

  /** Follows the connection: (re)attaches after every new handshake. */
  sync(conn: ConnectionState): void {
    if (this.disposed) return;
    this.conn = conn;
    if (conn.status !== 'ready') {
      // Channels die with the connection.
      this.dropChannel();
      return;
    }
    if (!this.opened || conn.epoch === this.boundEpoch) return;
    // A new connection attaches afresh anyway.
    this.detached = false;
    this.startFailed = false;
    this.clearReattachTimer();
    this.boundEpoch = conn.epoch;
    void this.bind(conn.epoch);
  }

  /** The session ended (exited, or closed by someone else). */
  sessionEnded(sessionId: string, code?: number, signal?: string): void {
    if (sessionId !== this.sessionId || this.exited) return;
    // A re-attach pending for this session must not fire: it would find the session gone.
    this.detached = false;
    this.clearReattachTimer();
    this.markExited(code, signal);
  }

  /**
   * The daemon detached `channel` on its own (the channel is gone; never detach it again).
   * Ignored unless it is this pane's channel.
   * - `slowConsumer`: re-attach automatically (new channel, clean screen, replay), with backoff
   *   when it keeps happening, and show a short notice.
   * - `sessionClosed`: drop the pane's binding to the session and show it as ended.
   */
  channelDetached(sessionId: string, channel: number, reason: DetachReason): void {
    if (this.disposed || sessionId !== this.sessionId || channel !== this.channel) return;
    this.dropChannel();
    if (reason === 'sessionClosed') {
      this.setSession(undefined);
      if (!this.exited) this.markExited();
      return;
    }
    const now = Date.now();
    const delay = reattachDelay(
      this.lastReattachDelay,
      this.lastDetachAt === null ? Infinity : now - this.lastDetachAt,
    );
    this.lastDetachAt = now;
    this.lastReattachDelay = delay;
    this.detached = true;
    this.hooks.onStatus(this.paneId, { kind: 'detached', reason });
    this.showNotice('Output fell behind: reattached and replayed recent output');
    this.scheduleReattach(delay);
  }

  /** Attaches again after the daemon detached this pane; replays recent output. */
  reattach(): void {
    if (this.disposed || !this.detached || this.conn?.status !== 'ready') return;
    this.clearReattachTimer();
    this.detached = false;
    this.hooks.onStatus(this.paneId, { kind: 'starting' });
    void this.bind(this.conn.epoch, 'reattach');
  }

  /**
   * User-triggered retry (overlay button, Enter, reattach shortcut): re-attaches a detached
   * pane now, or retries starting the session after a failed start.
   */
  retry(): void {
    if (this.disposed) return;
    if (this.detached) {
      this.reattach();
      return;
    }
    if (!this.startFailed || this.conn?.status !== 'ready') return;
    this.startFailed = false;
    this.hooks.onStatus(this.paneId, { kind: 'starting' });
    void this.bind(this.conn.epoch);
  }

  private scheduleReattach(delay: number): void {
    this.clearReattachTimer();
    if (delay === 0) {
      this.reattach();
      return;
    }
    this.reattachTimer = setTimeout(() => {
      this.reattachTimer = null;
      this.reattach();
    }, delay);
  }

  /** A re-attach failed: stay detached and try again later, with growing delay. */
  private reattachFailed(message: string): void {
    const delay = reattachDelay(this.lastReattachDelay ?? 0, 0);
    this.lastReattachDelay = delay;
    this.lastDetachAt = Date.now();
    this.detached = true;
    this.hooks.onStatus(this.paneId, { kind: 'error', op: 'reattach', message });
    this.scheduleReattach(delay);
  }

  private clearReattachTimer(): void {
    if (this.reattachTimer !== null) clearTimeout(this.reattachTimer);
    this.reattachTimer = null;
  }

  private showNotice(text: string): void {
    if (this.noticeTimer !== null) clearTimeout(this.noticeTimer);
    this.hooks.onNotice(this.paneId, text);
    this.noticeTimer = setTimeout(() => {
      this.noticeTimer = null;
      this.hooks.onNotice(this.paneId, null);
    }, NOTICE_MS);
  }

  /** Replaces an ended session by a fresh one in the same pane (never for `owned` panes). */
  restart(): void {
    if (this.disposed || this.owned) return;
    const old = this.sessionId;
    this.exited = false;
    this.dropChannel(true);
    this.setSession(undefined);
    if (old !== undefined) call('session.close', { id: old, force: true }).catch(ignore);
    this.term.reset();
    this.hasOutput = false;
    if (this.conn?.status === 'ready') void this.bind(this.conn.epoch);
  }

  /** Disposes the terminal; with `closeSession`, also closes its daemon session. */
  dispose(closeSession: boolean): void {
    if (this.disposed) return;
    this.disposed = true;
    if (this.resizeTimer !== null) clearTimeout(this.resizeTimer);
    this.clearReattachTimer();
    if (this.noticeTimer !== null) clearTimeout(this.noticeTimer);
    this.dropChannel(true);
    const id = this.sessionId;
    if (closeSession && !this.owned && id !== undefined) {
      call('session.close', { id, force: false }).catch(ignore);
    }
    this.unmount();
    this.term.dispose();
  }

  /** Visible buffer text (e2e checks only). */
  screenText(): string {
    const buf = this.term.buffer.active;
    const lines: string[] = [];
    for (let i = 0; i < buf.length; i++) lines.push(buf.getLine(i)?.translateToString(true) ?? '');
    return lines.join('\n');
  }

  get size(): TermSize {
    return { cols: this.term.cols, rows: this.term.rows };
  }

  /**
   * Binds the pane to its session (creating one if needed). In `reattach` mode the pane only
   * re-attaches to its current session: if that session is gone the pane shows it ended and
   * never starts a new shell on its own; other failures schedule another re-attach.
   */
  private async bind(epoch: number, mode: 'bind' | 'reattach' = 'bind'): Promise<void> {
    const stale = (): boolean => this.disposed || this.boundEpoch !== epoch;
    this.startFailed = false;
    try {
      // An owned pane never starts a session of its own.
      if ((mode === 'reattach' || this.owned) && this.sessionId === undefined) {
        if (!this.exited) this.markExited();
        return;
      }
      if (this.sessionId !== undefined) {
        try {
          await this.attach(this.sessionId, stale);
          return;
        } catch (err) {
          if (!(err instanceof DaemonError && err.code === ErrorCode.SessionNotFound)) throw err;
          if (stale()) return;
          if (mode === 'reattach' || this.owned) {
            this.setSession(undefined);
            if (!this.exited) this.markExited();
            return;
          }
          // The daemon restarted or the session was closed elsewhere: start a fresh one.
          this.setSession(undefined);
          this.term.reset();
          this.hasOutput = false;
        }
      }
      this.hooks.onStatus(this.paneId, { kind: 'starting' });
      const workspace = this.hooks.workspaceOf?.(this.paneId);
      const info = await call(
        'session.create',
        workspace === undefined ? { size: this.size } : { size: this.size, workspace },
      );
      if (this.disposed) {
        call('session.close', { id: info.id, force: true }).catch(ignore);
        return;
      }
      if (stale()) return;
      this.setSession(info.id);
      await this.attach(info.id, stale);
    } catch (err) {
      if (stale()) return;
      const message = err instanceof Error ? err.message : String(err);
      if (mode === 'reattach') {
        this.reattachFailed(message);
        return;
      }
      this.startFailed = true;
      this.hooks.onStatus(this.paneId, { kind: 'error', op: 'start', message });
    }
  }

  private async attach(id: string, stale: () => boolean): Promise<void> {
    const res = await call('session.attach', { id });
    if (stale()) {
      call('session.detach', { channel: res.channel }).catch(ignore);
      return;
    }
    this.dropChannel(true);
    // The replay redraws recent output; start from a clean screen to avoid duplicates.
    if (this.hasOutput) this.term.reset();
    this.channel = res.channel;
    this.offOutput = this.bridge.onOutput(res.channel, (data) => {
      this.hasOutput = true;
      this.term.write(data);
    });
    const info = this.hooks.sessionInfo(id);
    if (info !== undefined && info.state.kind !== 'running') {
      this.markExited(
        info.state.kind === 'exited' ? info.state.code : undefined,
        info.state.kind === 'exited' ? info.state.signal : undefined,
      );
    } else {
      this.exited = false;
      this.hooks.onStatus(this.paneId, { kind: 'running' });
      if (res.size.cols !== this.term.cols || res.size.rows !== this.term.rows) {
        this.scheduleResize();
      }
    }
  }

  private markExited(code?: number, signal?: string): void {
    this.exited = true;
    // Local to xterm (never sent to the PTY): hide the cursor of the dead session.
    this.term.write('\x1b[?25l');
    const status: PaneStatus =
      code !== undefined
        ? { kind: 'exited', code }
        : signal !== undefined
          ? { kind: 'exited', signal }
          : { kind: 'exited' };
    this.hooks.onStatus(this.paneId, status);
  }

  private input(data: string | Uint8Array): void {
    if (this.exited) {
      if (data === '\r' && !this.owned) this.restart();
      return;
    }
    if (this.detached || this.startFailed) {
      if (data === '\r') this.retry();
      return;
    }
    if (this.channel !== null) this.bridge.write(this.channel, data);
  }

  private setSession(id: string | undefined): void {
    this.sessionId = id;
    this.hooks.onSession(this.paneId, id);
  }

  /** Stops listening to the current channel; with `detach`, also tells the daemon. */
  private dropChannel(detach = false): void {
    this.offOutput?.();
    this.offOutput = null;
    const channel = this.channel;
    this.channel = null;
    if (detach && channel !== null && this.conn?.status === 'ready') {
      call('session.detach', { channel }).catch(ignore);
    }
  }

  private loadWebgl(): void {
    try {
      const webgl = new WebglAddon();
      // On GPU context loss fall back to the DOM renderer for good.
      webgl.onContextLoss(() => {
        webgl.dispose();
      });
      this.term.loadAddon(webgl);
    } catch {
      // WebGL unavailable: xterm keeps its DOM renderer.
    }
  }

  private scheduleFit(): void {
    cancelAnimationFrame(this.fitFrame);
    this.fitFrame = requestAnimationFrame(() => {
      this.fitNow();
    });
  }

  private fitNow(): void {
    const host = this.element.parentElement;
    if (!this.opened || host === null || host.clientWidth === 0 || host.clientHeight === 0) return;
    this.fit.fit();
  }

  private scheduleResize(): void {
    if (this.resizeTimer !== null) clearTimeout(this.resizeTimer);
    this.resizeTimer = setTimeout(() => {
      this.resizeTimer = null;
      const id = this.sessionId;
      if (id === undefined || this.channel === null || this.exited) return;
      call('session.resize', { id, size: this.size }).catch(ignore);
    }, RESIZE_DEBOUNCE_MS);
  }
}

function ignore(): void {
  // Best effort: the session or channel may already be gone.
}
