/**
 * Spike A renderer benchmark page (dev-only, never part of the production bundle).
 *
 * Loaded by `bench/run.mjs` in Electron (Wayland / X11) and in Playwright WebKit (WebKitGTK
 * proxy). The harness calls `window.forgeBench.run()` and stores the returned JSON.
 * It can also be opened manually in any browser: `?renderer=webgl|dom&mb=32&samples=1000`.
 */
import '@xterm/xterm/css/xterm.css';
import { FitAddon } from '@xterm/addon-fit';
import { Unicode11Addon } from '@xterm/addon-unicode11';
import { WebglAddon } from '@xterm/addon-webgl';
import { Terminal } from '@xterm/xterm';
import type { FrameStats, Summary } from './stats';
import { frameStats, summarize } from './stats';
import { generateBlock, generateChunks, makeRng, totalLength } from './workload';

type RendererKind = 'webgl' | 'dom';

export interface BenchConfig {
  renderer: RendererKind;
  /** Megabytes written per throughput repetition. */
  mb: number;
  chunkKb: number;
  reps: number;
  /** Latency samples (after warm-up). */
  samples: number;
  scrollback: number;
}

interface WebglProbe {
  webgl2: boolean;
  webgl1: boolean;
  vendor: string | null;
  renderer: string | null;
  version: string | null;
}

interface RendererStatus {
  requested: RendererKind;
  /** What actually rendered: WebGL addon may fail to load and xterm falls back to DOM. */
  active: RendererKind;
  webglAddonError: string | null;
  contextLosses: number;
}

interface ThroughputRep {
  bytes: number;
  parseMs: number;
  /** Until the first animation frame after the last chunk was parsed. */
  totalMs: number;
  mbPerSec: number;
  frames: FrameStats;
  longTasks: { supported: boolean; count: number; totalMs: number; maxMs: number };
}

interface LatencyResult {
  samples: number;
  timeouts: number;
  /** term.write() -> write callback (parse done). */
  writeToParsedMs: Summary;
  /** term.write() -> xterm onRender (rows drawn by the renderer, in JS). */
  writeToRenderMs: Summary;
  /** term.write() -> the next requestAnimationFrame after onRender (frame submitted). */
  writeToNextFrameMs: Summary;
}

interface MemoryResult {
  scrollback: number;
  bufferLines: number;
  fillMs: number;
  /** Chromium-only, non-standard `performance.memory`; null elsewhere. */
  jsHeapBeforeMb: number | null;
  jsHeapAfterMb: number | null;
  gcExposed: boolean;
}

export interface BenchResult {
  version: 1;
  startedAt: string;
  config: BenchConfig;
  env: {
    userAgent: string;
    devicePixelRatio: number;
    screen: { width: number; height: number };
    viewport: { width: number; height: number };
    cols: number;
    rows: number;
    webgl: WebglProbe;
    longTaskSupported: boolean;
  };
  renderer: RendererStatus;
  throughput: { reps: ThroughputRep[]; medianMbPerSec: number };
  latency: LatencyResult;
  memory: MemoryResult;
  errors: string[];
}

declare global {
  interface Window {
    forgeBench?: { run: (overrides?: Partial<BenchConfig>) => Promise<BenchResult> };
    gc?: () => void;
  }
  interface Performance {
    memory?: { usedJSHeapSize: number; totalJSHeapSize: number };
  }
}

function readConfig(overrides: Partial<BenchConfig>): BenchConfig {
  const q = new URLSearchParams(window.location.search);
  const num = (k: string, d: number): number => {
    const v = Number(q.get(k));
    return Number.isFinite(v) && v > 0 ? v : d;
  };
  const renderer: RendererKind = q.get('renderer') === 'dom' ? 'dom' : 'webgl';
  return {
    renderer,
    mb: num('mb', 32),
    chunkKb: num('chunkKb', 64),
    reps: num('reps', 3),
    samples: num('samples', 1000),
    scrollback: num('scrollback', 10000),
    ...overrides,
  };
}

function probeWebgl(): WebglProbe {
  const c = document.createElement('canvas');
  const gl2 = c.getContext('webgl2');
  const gl = gl2 ?? document.createElement('canvas').getContext('webgl');
  let vendor: string | null = null;
  let renderer: string | null = null;
  let version: string | null = null;
  if (gl) {
    const dbg = gl.getExtension('WEBGL_debug_renderer_info');
    vendor = String(gl.getParameter(dbg ? dbg.UNMASKED_VENDOR_WEBGL : gl.VENDOR));
    renderer = String(gl.getParameter(dbg ? dbg.UNMASKED_RENDERER_WEBGL : gl.RENDERER));
    version = String(gl.getParameter(gl.VERSION));
    gl.getExtension('WEBGL_lose_context')?.loseContext();
  }
  return { webgl2: gl2 !== null, webgl1: gl !== null, vendor, renderer, version };
}

/**
 * Resolves on the next animation frame. Rejects if no frame arrives within 5 s: a Wayland
 * compositor (e.g. GNOME/Mutter) withholds frame callbacks from fully occluded windows, which
 * stalls requestAnimationFrame. Fail fast with a clear message instead of hanging the run.
 */
const nextFrame = (): Promise<number> =>
  new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      reject(new Error('requestAnimationFrame stalled for 5 s: is the bench window occluded?'));
    }, 5000);
    requestAnimationFrame((t) => {
      clearTimeout(timer);
      resolve(t);
    });
  });

const sleep = (ms: number): Promise<void> =>
  new Promise((resolve) => {
    setTimeout(resolve, ms);
  });

function heapMb(): number | null {
  const m = performance.memory;
  return m ? m.usedJSHeapSize / (1024 * 1024) : null;
}

const longTaskSupported =
  typeof PerformanceObserver !== 'undefined' &&
  PerformanceObserver.supportedEntryTypes.includes('longtask');

function mountTerminal(
  host: HTMLElement,
  cfg: BenchConfig,
  scrollback: number,
): { term: Terminal; status: RendererStatus } {
  host.replaceChildren();
  const term = new Terminal({
    allowProposedApi: true,
    scrollback,
    fontFamily: 'monospace',
    fontSize: 14,
    cursorBlink: false,
    theme: { background: '#0b0d10' },
  });
  const fit = new FitAddon();
  term.loadAddon(fit);
  term.loadAddon(new Unicode11Addon());
  term.unicode.activeVersion = '11';
  term.open(host);
  fit.fit();
  const status: RendererStatus = {
    requested: cfg.renderer,
    active: 'dom',
    webglAddonError: null,
    contextLosses: 0,
  };
  if (cfg.renderer === 'webgl') {
    try {
      const webgl = new WebglAddon();
      webgl.onContextLoss(() => {
        status.contextLosses++;
        status.active = 'dom';
        webgl.dispose();
      });
      term.loadAddon(webgl);
      status.active = 'webgl';
    } catch (e) {
      status.webglAddonError = e instanceof Error ? e.message : String(e);
    }
  }
  return { term, status };
}

async function throughputRep(term: Terminal, chunks: Uint8Array[]): Promise<ThroughputRep> {
  term.reset();
  await nextFrame();

  const lt = { supported: longTaskSupported, count: 0, totalMs: 0, maxMs: 0 };
  let observer: PerformanceObserver | null = null;
  if (longTaskSupported) {
    observer = new PerformanceObserver((list) => {
      for (const e of list.getEntries()) {
        lt.count++;
        lt.totalMs += e.duration;
        lt.maxMs = Math.max(lt.maxMs, e.duration);
      }
    });
    observer.observe({ type: 'longtask' });
  }

  const stamps: number[] = [];
  let sampling = true;
  const tick = (t: number): void => {
    stamps.push(t);
    if (sampling) {
      requestAnimationFrame(tick);
    }
  };
  requestAnimationFrame(tick);

  // Watermark flow control, as recommended by xterm.js for PTY-backed terminals: the daemon
  // will pause the stream the same way when the UI falls behind.
  const HIGH = 512 * 1024;
  const LOW = 128 * 1024;
  const bytes = totalLength(chunks);
  const t0 = performance.now();
  const parsedAt = await new Promise<number>((resolve) => {
    let i = 0;
    let pending = 0;
    let done = 0;
    const pump = (): void => {
      while (i < chunks.length && pending < HIGH) {
        const c = chunks[i++];
        if (c === undefined) {
          break;
        }
        pending += c.byteLength;
        term.write(c, () => {
          pending -= c.byteLength;
          done++;
          if (done === chunks.length) {
            resolve(performance.now());
          } else if (pending < LOW) {
            pump();
          }
        });
      }
    };
    pump();
  });
  await nextFrame();
  const t1 = performance.now();
  sampling = false;
  observer?.disconnect();

  const totalMs = t1 - t0;
  return {
    bytes,
    parseMs: parsedAt - t0,
    totalMs,
    mbPerSec: bytes / (1024 * 1024) / (totalMs / 1000),
    frames: frameStats(stamps),
    longTasks: lt,
  };
}

async function latency(term: Terminal, samples: number): Promise<LatencyResult> {
  term.reset();
  term.write('$ ');
  await nextFrame();
  const warmup = 50;
  const parsed: number[] = [];
  const rendered: number[] = [];
  const framed: number[] = [];
  const rng = makeRng(3);
  let timeouts = 0;
  let col = 2;

  for (let s = 0; s < warmup + samples; s++) {
    // De-correlate the write from vsync so we sample the whole frame phase, like real typing.
    await nextFrame();
    await sleep(rng() * 16);
    const ch = String.fromCharCode(97 + Math.floor(rng() * 26));
    const data = col >= term.cols - 2 ? `${ch}\r\n$ ` : ch;
    col = data.length > 1 ? 2 : col + 1;

    const t0 = performance.now();
    let tParsed = Number.NaN;
    const sample = await Promise.race([
      new Promise<[number, number]>((resolve) => {
        const sub = term.onRender(() => {
          sub.dispose();
          const tRender = performance.now();
          requestAnimationFrame(() => {
            resolve([tRender, performance.now()]);
          });
        });
        term.write(data, () => {
          tParsed = performance.now();
        });
      }),
      sleep(1000).then(() => null),
    ]);
    if (sample === null) {
      timeouts++;
      continue;
    }
    if (s >= warmup) {
      parsed.push(tParsed - t0);
      rendered.push(sample[0] - t0);
      framed.push(sample[1] - t0);
    }
  }
  return {
    samples,
    timeouts,
    writeToParsedMs: summarize(parsed),
    writeToRenderMs: summarize(rendered),
    writeToNextFrameMs: summarize(framed),
  };
}

async function fillScrollback(term: Terminal, lines: number): Promise<number> {
  const rng = makeRng(11);
  const t0 = performance.now();
  let batch = '';
  while (term.buffer.active.length < lines) {
    batch = '';
    for (let i = 0; i < 500; i++) {
      batch += generateBlock(rng);
    }
    await new Promise<void>((resolve) => {
      term.write(batch, resolve);
    });
  }
  await nextFrame();
  return performance.now() - t0;
}

async function run(overrides: Partial<BenchConfig> = {}): Promise<BenchResult> {
  const cfg = readConfig(overrides);
  const host = document.getElementById('term');
  const out = document.getElementById('out');
  if (!host || !out) {
    throw new Error('bench page is missing #term or #out');
  }
  const errors: string[] = [];
  const log = (msg: string): void => {
    out.textContent = `${msg}\n${out.textContent}`;
  };
  window.addEventListener('error', (e) => errors.push(e.message));

  const webgl = probeWebgl();
  log(`webgl2=${String(webgl.webgl2)} renderer=${String(webgl.renderer)}`);

  // Throughput + latency share one terminal with a modest scrollback (like a busy pane).
  const { term, status } = mountTerminal(host, cfg, 1000);
  const env = {
    userAgent: navigator.userAgent,
    devicePixelRatio: window.devicePixelRatio,
    screen: { width: window.screen.width, height: window.screen.height },
    viewport: { width: window.innerWidth, height: window.innerHeight },
    cols: term.cols,
    rows: term.rows,
    webgl,
    longTaskSupported,
  };

  const chunks = generateChunks(cfg.mb * 1024 * 1024, cfg.chunkKb * 1024);
  const reps: ThroughputRep[] = [];
  for (let r = 0; r < cfg.reps; r++) {
    const rep = await throughputRep(term, chunks);
    reps.push(rep);
    log(`throughput rep ${String(r)}: ${rep.mbPerSec.toFixed(1)} MB/s`);
  }
  const medianMbPerSec = summarize(reps.map((r) => r.mbPerSec)).p50;

  const lat = await latency(term, cfg.samples);
  log(
    `latency p50/p95 next frame: ${lat.writeToNextFrameMs.p50.toFixed(2)} / ${lat.writeToNextFrameMs.p95.toFixed(2)} ms`,
  );
  const renderer = { ...status };
  term.dispose();
  chunks.length = 0;

  // Memory: one terminal holding a full 10k-line scrollback. The harness samples process RSS
  // after run() resolves, while this terminal is still alive.
  window.gc?.();
  await sleep(200);
  const jsHeapBeforeMb = heapMb();
  const mem = mountTerminal(host, cfg, cfg.scrollback);
  const fillMs = await fillScrollback(mem.term, cfg.scrollback + mem.term.rows);
  window.gc?.();
  await sleep(200);
  const memory: MemoryResult = {
    scrollback: cfg.scrollback,
    bufferLines: mem.term.buffer.active.length,
    fillMs,
    jsHeapBeforeMb,
    jsHeapAfterMb: heapMb(),
    gcExposed: typeof window.gc === 'function',
  };
  log(`memory: ${String(memory.bufferLines)} lines, heap ${String(memory.jsHeapAfterMb)} MB`);
  if (mem.status.contextLosses > 0) {
    renderer.contextLosses += mem.status.contextLosses;
  }

  return {
    version: 1,
    startedAt: new Date().toISOString(),
    config: cfg,
    env,
    renderer,
    throughput: { reps, medianMbPerSec },
    latency: lat,
    memory,
    errors,
  };
}

window.forgeBench = { run };

const btn = document.getElementById('run');
btn?.addEventListener('click', () => {
  void run().then((r) => {
    const out = document.getElementById('out');
    if (out) {
      out.textContent = JSON.stringify(r, null, 2);
    }
  });
});
