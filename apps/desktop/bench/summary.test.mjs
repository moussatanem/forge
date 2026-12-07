import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { buildSummary, parseResultName, summarizeDir, summaryRow } from './summary.mjs';

function report({ mbps = 50, active = 'webgl', heap = 24.2 } = {}) {
  const frames = (fps, janky, gap) => ({ frames: { fps, jankyFrames: janky, maxIntervalMs: gap } });
  const lat = (p50, p95, p99) => ({ p50, p95, p99 });
  return {
    harness: { platform: 'linux', arch: 'x64', display: { kind: 'headless-gnome-shell' } },
    processMemory: { baselineTotalMb: 500, afterTotalMb: 600.4 },
    result: {
      config: { renderer: 'webgl', mb: 32, reps: 3 },
      renderer: { active },
      throughput: {
        medianMbPerSec: mbps,
        reps: [frames(46.7, 3, 83.4), frames(55.9, 0, 20), frames(58.4, 1, 21.2)],
      },
      latency: { writeToRenderMs: lat(7.6, 15.7, 16.8), writeToNextFrameMs: lat(23.9, 32.1, 33.2) },
      memory: { jsHeapAfterMb: heap },
    },
  };
}

describe('parseResultName', () => {
  it('splits target and renderer', () => {
    expect(parseResultName('electron-x11-webgl.json')).toEqual({
      target: 'electron-x11',
      renderer: 'webgl',
    });
    expect(parseResultName('/a/b/chrome-wayland-dom.json')).toEqual({
      target: 'chrome-wayland',
      renderer: 'dom',
    });
  });

  it('ignores other files', () => {
    expect(parseResultName('summary.md')).toBeNull();
    expect(parseResultName('electron-x11-canvas.json')).toBeNull();
  });
});

describe('summaryRow', () => {
  it('reports the median, the worst rep and the latency percentiles', () => {
    expect(summaryRow('electron-wayland', 'webgl', report())).toBe(
      '| electron-wayland | webgl → webgl | 50.0 | 46.7 | 3 | 83 | 7.60 / 15.70 / 16.80 | 23.90 / 32.10 / 33.20 | 600 (100) | 24.2 |',
    );
  });

  it('prints n/a for metrics an engine does not expose', () => {
    expect(summaryRow('webkit-x11', 'dom', report({ heap: null }))).toMatch(/\| n\/a \|$/);
  });

  it('prints n/a for the memory delta when either total is missing', () => {
    const noBaseline = report();
    noBaseline.processMemory = { afterTotalMb: 600.4 };
    expect(summaryRow('webkit-x11', 'dom', noBaseline)).toContain('| 600 (n/a) |');
    const noMemory = report();
    delete noMemory.processMemory;
    expect(summaryRow('webkit-x11', 'dom', noMemory)).toContain('| n/a (n/a) |');
  });

  it('prints n/a for the worst-rep columns when there are no repetitions', () => {
    const rep = report();
    rep.result.throughput.reps = [];
    const row = summaryRow('electron-x11', 'webgl', rep);
    expect(row).toContain('| 50.0 | n/a | n/a | n/a |');
    expect(row).not.toContain('Infinity');
  });
});

describe('buildSummary', () => {
  it('orders rows by target then renderer and flags missing combinations', () => {
    const md = buildSummary('t', [
      { target: 'chrome-x11', renderer: 'webgl', report: report() },
      { target: 'webkit-x11', renderer: 'dom', report: report() },
      { target: 'electron-x11', renderer: 'dom', report: report() },
      { target: 'electron-x11', renderer: 'webgl', report: report() },
      { target: 'webkit-x11', renderer: 'webgl', report: report() },
    ]);
    const rows = md.split('\n').filter((l) => /^\| [a-z]/.test(l) && !l.startsWith('| target'));
    expect(rows.map((l) => l.split(' | ').slice(0, 2).join(' '))).toEqual([
      '| electron-x11 webgl → webgl',
      '| electron-x11 dom → webgl',
      '| webkit-x11 webgl → webgl',
      '| webkit-x11 dom → webgl',
      '| chrome-x11 webgl → webgl',
      '| chrome-x11 dom',
    ]);
    expect(rows.at(-1)).toContain('MISSING');
  });
});

describe('summarizeDir', () => {
  let dir = '';
  afterEach(() => {
    if (dir) rmSync(dir, { recursive: true, force: true });
  });

  it('rebuilds a summary from result files only', () => {
    dir = mkdtempSync(join(tmpdir(), 'forge-bench-summary-'));
    writeFileSync(join(dir, 'electron-x11-webgl.json'), JSON.stringify(report({ mbps: 41 })));
    writeFileSync(join(dir, 'notes.txt'), 'ignored');
    const md = summarizeDir(dir);
    expect(md).toContain('rebuilt from 1 result files');
    expect(md).toContain('Params: mb=32&reps=3');
    expect(md).toContain('| electron-x11 | webgl → webgl | 41.0 |');
  });

  it('reports an unreadable result file as a row instead of failing', () => {
    dir = mkdtempSync(join(tmpdir(), 'forge-bench-summary-'));
    writeFileSync(join(dir, 'electron-x11-webgl.json'), JSON.stringify(report({ mbps: 41 })));
    writeFileSync(join(dir, 'electron-x11-dom.json'), '{"result": {"throughput"');
    const md = summarizeDir(dir);
    expect(md).toContain('| electron-x11 | webgl → webgl | 41.0 |');
    const row = md.split('\n').find((l) => l.startsWith('| electron-x11 | dom |'));
    expect(row).toMatch(/^\| electron-x11 \| dom \| UNREADABLE: .+ \|$/);
    expect(row?.split('\n')).toHaveLength(1);
  });

  it('fails on a directory without results', () => {
    dir = mkdtempSync(join(tmpdir(), 'forge-bench-summary-'));
    expect(() => summarizeDir(dir)).toThrow(/no <target>-<renderer>\.json/);
  });
});
