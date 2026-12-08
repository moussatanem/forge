import type { JsonValue, Topic } from '@forge/protocol';
import type { ConnectionState } from '../../shared/bridge';
import {
  configureAgents,
  handleAgentEvent,
  refreshAgents,
  resyncAgentTopics,
} from './agents/controller';
import { call } from './daemon';
import { saveErrorNotice } from './format';
import { addTab, parseLayout, reconcileSessions, serializeLayout } from './layout/tree';
import { userSessionIds, useApp } from './store/app';
import { useLayout } from './store/layout';
import { reconcilePaneSessions, routeEvent, syncPanes } from './terminal/registry';

const LAYOUT_KEY = 'layout';
const SAVE_DEBOUNCE_MS = 200;

let saveTimer: ReturnType<typeof setTimeout> | null = null;

/** Saves the layout soon; coalesces bursts of changes. Skipped while disconnected. */
function scheduleSave(): void {
  if (saveTimer !== null) clearTimeout(saveTimer);
  saveTimer = setTimeout(() => {
    saveTimer = null;
    const { layout, restored } = useLayout.getState();
    if (!restored || useApp.getState().connection.status !== 'ready') return;
    // Round-trip through JSON: plain data only, typed as the protocol's JsonValue.
    const value = JSON.parse(JSON.stringify(serializeLayout(layout))) as JsonValue;
    call('ui.state.set', { key: LAYOUT_KEY, value }).then(
      () => {
        useApp.getState().setNotice(null);
      },
      (err: unknown) => {
        // Not retried: the next layout change saves again (debounced), never a tight loop.
        useApp.getState().setNotice(saveErrorNotice(err));
        console.error('cannot save layout', err);
      },
    );
  }, SAVE_DEBOUNCE_MS);
}

async function onReady(conn: ConnectionState): Promise<void> {
  // Agents and the inbox are independent of the terminal layout; reload them alongside.
  refreshAgents().catch((err: unknown) => {
    console.error('agent sync failed', err);
  });
  const list = await call('session.list', {});
  useApp.getState().setSessions(list);
  const layout = useLayout.getState();
  if (!layout.restored) {
    const stored = await call('ui.state.get', { key: LAYOUT_KEY }).catch(() => null);
    const parsed = parseLayout(stored);
    // Agent-owned sessions never come back as plain panes (a stale layout may name one).
    const live = userSessionIds(list);
    let next = parsed === null ? { tabs: [], activeTabId: null } : reconcileSessions(parsed, live);
    if (next.tabs.length === 0) next = addTab(next);
    layout.restore(next);
  }
  // Changes made while disconnected were not saved.
  scheduleSave();
  // Panes (re)attach only once the session list is known, so exited sessions show as such.
  if (useApp.getState().connection.epoch === conn.epoch) syncPanes(conn);
}

/**
 * The daemon dropped events of `topics` for this connection: reload them. Sessions come back
 * from `session.list` (panes whose session ended meanwhile are told so); agents and the inbox
 * are reloaded by the agents controller.
 */
export async function resync(topics: readonly Topic[]): Promise<void> {
  const jobs: Promise<void>[] = [resyncAgentTopics(topics)];
  if (topics.includes('sessions')) {
    const known = new Set(Object.keys(useApp.getState().sessions));
    jobs.push(
      call('session.list', {}).then((list) => {
        // Sessions created while the list was in flight are kept.
        const ids = new Set(list.map((x) => x.id));
        const fresh = Object.values(useApp.getState().sessions).filter(
          (x) => !known.has(x.id) && !ids.has(x.id),
        );
        useApp.getState().setSessions([...list, ...fresh]);
        reconcilePaneSessions(list, known);
      }),
    );
  }
  await Promise.all(jobs);
}

/**
 * Wires the bridge to the stores: connection state, session/agent/inbox events, layout restore on
 * the first handshake, agent and inbox reload on every handshake, and debounced layout saves
 * (`ui.state.set("layout")`, D-027).
 */
export function startDaemonSync(bridge = window.forge): void {
  configureAgents({ bridge, now: () => Date.now(), isFocused: () => document.hasFocus() });
  let readyEpoch = -1;
  bridge.onConnection((conn) => {
    useApp.getState().setConnection(conn);
    if (conn.status === 'ready') {
      // The initial snapshot and a push can both report the same handshake.
      if (conn.epoch === readyEpoch) return;
      readyEpoch = conn.epoch;
      onReady(conn).catch((err: unknown) => {
        console.error('daemon sync failed', err);
      });
    } else {
      syncPanes(conn);
    }
  });

  bridge.onEvent((e) => {
    if (e.kind === 'resync') {
      resync(e.topics).catch((err: unknown) => {
        console.error('resync failed', err);
      });
      return;
    }
    useApp.getState().applyEvent(e);
    routeEvent(e);
    handleAgentEvent(e);
  });

  useLayout.subscribe((s, prev) => {
    if (s.restored && s.layout !== prev.layout) scheduleSave();
  });
}
