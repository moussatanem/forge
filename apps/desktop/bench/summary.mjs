// Spike A: builds the summary.md table from per-target result JSONs (dev-only, not shipped).
// Used by run.mjs at the end of a run and by `run.mjs --summarize=<dir>` to rebuild the
// summary of an interrupted run from the JSON files it did write.
import { readdirSync, readFileSync } from 'node:fs';
import { basename, join } from 'node:path';

/** Display order of targets; unknown targets sort after these, alphabetically. */
export const TARGET_ORDER = [
  'electron',
  'electron-wayland',
  'electron-x11',
  'webkit',
  'webkit-wayland',
  'webkit-x11',
  'chromium',
  'chrome',
  'chrome-wayland',
  'chrome-x11',
];
export const RENDERER_ORDER = ['webgl', 'dom'];

const f = (n, d = 1) => (typeof n === 'number' && Number.isFinite(n) ? n.toFixed(d) : 'n/a');

export const TABLE_HEADER = [
  '| target | renderer (req → active) | MB/s (median) | worst fps during flood | worst janky frames | worst max frame gap ms | write→render p50/p95/p99 ms | write→next frame p50/p95/p99 ms | RSS after MB (Δ) | JS heap MB |',
  '|---|---|---|---|---|---|---|---|---|---|',
];

const pcts = (s) => `${f(s?.p50, 2)} / ${f(s?.p95, 2)} / ${f(s?.p99, 2)}`;

/** One table row for a `<target>-<renderer>.json` report. */
export function summaryRow(target, renderer, rep) {
  const r = rep.result;
  const reps = r.throughput.reps ?? [];
  // Worst repetition: lowest fps, most janky frames, longest frame gap. With no repetitions
  // Math.max()/min() give ∓Infinity, which f() prints as n/a.
  const worst = (k) => Math.max(...reps.map((x) => x.frames[k]));
  const worstFps = Math.min(...reps.map((x) => x.frames.fps));
  const mem = rep.processMemory ?? {};
  const memDelta =
    typeof mem.afterTotalMb === 'number' && typeof mem.baselineTotalMb === 'number'
      ? mem.afterTotalMb - mem.baselineTotalMb
      : null;
  return `| ${target} | ${renderer} → ${r.renderer.active} | ${f(r.throughput.medianMbPerSec)} | ${f(worstFps)} | ${f(worst('jankyFrames'), 0)} | ${f(worst('maxIntervalMs'), 0)} | ${pcts(
    r.latency.writeToRenderMs,
  )} | ${pcts(r.latency.writeToNextFrameMs)} | ${f(mem.afterTotalMb, 0)} (${f(memDelta, 0)}) | ${f(
    r.memory.jsHeapAfterMb,
  )} |`;
}

/** Splits `electron-x11-webgl.json` into `{ target: 'electron-x11', renderer: 'webgl' }`. */
export function parseResultName(file) {
  const m = /^(.+)-(webgl|dom)\.json$/.exec(basename(file));
  return m ? { target: m[1], renderer: m[2] } : null;
}

function orderIndex(list, v) {
  const i = list.indexOf(v);
  return i === -1 ? list.length : i;
}

export function compareEntries(a, b) {
  return (
    orderIndex(TARGET_ORDER, a.target) - orderIndex(TARGET_ORDER, b.target) ||
    a.target.localeCompare(b.target) ||
    orderIndex(RENDERER_ORDER, a.renderer) - orderIndex(RENDERER_ORDER, b.renderer)
  );
}

/** Keeps an error message on one table row: no newlines, no column separators. */
const oneLine = (s) => s.replace(/\s+/g, ' ').replace(/\|/g, '\\|').trim();

/**
 * Builds summary.md from already-parsed reports. `entries` is a list of
 * `{ target, renderer, report }` or `{ target, renderer, error }` for an unreadable file. Combinations of the seen targets × seen renderers that have
 * no report are listed as missing, so an interrupted run is visible in the table.
 */
export function buildSummary(title, entries, headerLines = []) {
  const sorted = [...entries].sort(compareEntries);
  const targets = [...new Set(sorted.map((e) => e.target))];
  const renderers = [...new Set(sorted.map((e) => e.renderer))].sort(
    (a, b) => orderIndex(RENDERER_ORDER, a) - orderIndex(RENDERER_ORDER, b),
  );
  const rows = [];
  for (const target of targets) {
    for (const renderer of renderers) {
      const e = sorted.find((x) => x.target === target && x.renderer === renderer);
      if (!e) rows.push(`| ${target} | ${renderer} | MISSING: no result file |`);
      else if (e.error) rows.push(`| ${target} | ${renderer} | UNREADABLE: ${oneLine(e.error)} |`);
      else rows.push(summaryRow(target, renderer, e.report));
    }
  }
  return [`# ${title}`, '', ...headerLines, '', ...TABLE_HEADER, ...rows, ''].join('\n');
}

/** Header lines describing where reports were recorded, taken from the reports themselves. */
export function describeReports(entries) {
  const lines = [];
  const first = entries.find((e) => e.report?.harness)?.report;
  if (!first) return lines;
  const h = first.harness;
  lines.push(`Host (from reports): ${String(h.platform)} ${String(h.arch)}`);
  if (h.display) lines.push(`Display: ${JSON.stringify(h.display)}`);
  const cfg = first.result?.config;
  if (cfg) {
    const rest = { ...cfg };
    delete rest.renderer;
    lines.push(`Params: ${new URLSearchParams(rest).toString()}`);
  }
  return lines;
}

/**
 * Reads every `<target>-<renderer>.json` in `dir` and returns summary.md as a string. A file
 * that cannot be read or parsed (e.g. truncated by an interrupted run) becomes an UNREADABLE
 * row instead of failing the whole directory.
 */
export function summarizeDir(dir) {
  const entries = [];
  for (const file of readdirSync(dir)) {
    const parsed = parseResultName(file);
    if (!parsed) continue;
    try {
      entries.push({ ...parsed, report: JSON.parse(readFileSync(join(dir, file), 'utf8')) });
    } catch (e) {
      entries.push({ ...parsed, error: String(e?.message ?? e) });
    }
  }
  if (entries.length === 0) {
    throw new Error(`no <target>-<renderer>.json result files in ${dir}`);
  }
  return buildSummary(
    `Spike A results ${basename(dir)} (rebuilt from ${String(entries.length)} result files)`,
    entries,
    describeReports(entries),
  );
}
