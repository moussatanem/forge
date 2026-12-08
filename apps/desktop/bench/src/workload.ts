/**
 * Deterministic generator of "realistic" terminal output for throughput tests: compiler and
 * test-runner logs with SGR colors (16, 256 and truecolor), `ls --color` listings, very long
 * wrapping lines, unicode (CJK wide chars, emoji, box drawing, combining marks) and `\r`
 * progress bars. Pure: no DOM access, unit-tested.
 */

/** mulberry32: tiny, fast, seedable PRNG. Good enough for workload shaping. */
export function makeRng(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const ESC = '\x1b[';
const RESET = `${ESC}0m`;

const WORDS = [
  'compiling',
  'forge-protocol',
  'tokio',
  'serde_json',
  'warning:',
  'unused',
  'variable',
  'src/session/manager.rs',
  'Finished',
  'release',
  'target(s)',
  'in',
  'error[E0308]:',
  'mismatched',
  'types',
  'expected',
  '`u32`,',
  'found',
  '`usize`',
  'PASS',
  'FAIL',
  'test',
  'result:',
  'ok.',
  'passed;',
  'ignored;',
  'node_modules/.pnpm/vite@8',
  'GET',
  '/api/v1/agents',
  '200',
  'OK',
];

const UNICODE = [
  '日本語のテキスト',
  '中文字符测试',
  '한국어 텍스트',
  '✔ done',
  '✘ failed',
  '→ next',
  '🚀 deploy',
  '📦 package',
  '👩‍💻 dev',
  'é è ê ë',
  'á é ö',
  'λ→∀∃∈',
  '┌─┬─┐│ │ │└─┴─┘',
  '█▓▒░',
];

function pick<T>(rng: () => number, arr: readonly T[]): T {
  const v = arr[Math.floor(rng() * arr.length)];
  if (v === undefined) {
    throw new Error('pick from empty array');
  }
  return v;
}

function words(rng: () => number, n: number): string {
  const out: string[] = [];
  for (let i = 0; i < n; i++) {
    out.push(pick(rng, WORDS));
  }
  return out.join(' ');
}

function sgr16(rng: () => number): string {
  return `${ESC}${String(30 + Math.floor(rng() * 8))}${rng() < 0.3 ? ';1' : ''}m`;
}

function sgr256(rng: () => number): string {
  return `${ESC}38;5;${String(Math.floor(rng() * 256))}m`;
}

/**
 * Truecolor from a fixed palette: real output (syntax highlighters, themed CLIs) uses a few
 * dozen RGB values. Fully random RGB would thrash the WebGL glyph atlas unrealistically.
 */
const TRUECOLOR_PALETTE: readonly string[] = Array.from({ length: 32 }, (_, i) => {
  const r = (i * 53) % 256;
  const g = (i * 97 + 40) % 256;
  const b = (i * 151 + 80) % 256;
  return `${String(r)};${String(g)};${String(b)}`;
});

function sgrTrue(rng: () => number): string {
  return `${ESC}38;2;${pick(rng, TRUECOLOR_PALETTE)}m`;
}

/** One logical chunk of output (may contain several lines). Always ends with CRLF. */
export function generateBlock(rng: () => number): string {
  const r = rng();
  if (r < 0.35) {
    // Compiler / test log line with 16-color SGR.
    return `${sgr16(rng)}${words(rng, 2)}${RESET} ${words(rng, 4 + Math.floor(rng() * 10))}\r\n`;
  }
  if (r < 0.5) {
    // ls --color style listing: several colored names per line.
    const names: string[] = [];
    for (let i = 0; i < 6; i++) {
      names.push(`${sgr256(rng)}${pick(rng, WORDS).replace(/\W/g, '')}${RESET}`);
    }
    return `${names.join('  ')}\r\n`;
  }
  if (r < 0.62) {
    // Long line that wraps several times (minified JS, JSON dumps, stack traces).
    const parts: string[] = [];
    const n = 30 + Math.floor(rng() * 60);
    for (let i = 0; i < n; i++) {
      parts.push(rng() < 0.2 ? `${sgrTrue(rng)}${pick(rng, WORDS)}${RESET}` : pick(rng, WORDS));
    }
    return `${parts.join(' ')}\r\n`;
  }
  if (r < 0.77) {
    // Unicode-heavy line: wide chars, emoji (incl. ZWJ), combining marks, box drawing.
    return `${pick(rng, UNICODE)} ${words(rng, 3)} ${pick(rng, UNICODE)} ${pick(rng, UNICODE)}\r\n`;
  }
  if (r < 0.85) {
    // Progress bar redrawn in place with \r, then finished with a newline.
    let out = '';
    for (let p = 0; p <= 100; p += 20) {
      const filled = Math.floor(p / 5);
      out += `\r${ESC}32m[${'#'.repeat(filled)}${' '.repeat(20 - filled)}]${RESET} ${String(p)}%`;
    }
    return `${out}\r\n`;
  }
  if (r < 0.9) {
    // Background colors + bold/italic/underline attributes.
    return `${ESC}41;97;1m ERROR ${RESET} ${ESC}3m${words(rng, 5)}${RESET} ${ESC}4m${words(rng, 2)}${RESET}\r\n`;
  }
  // Plain text line.
  return `${words(rng, 6 + Math.floor(rng() * 12))}\r\n`;
}

/**
 * Produces UTF-8 chunks of exactly `chunkBytes` (the last one may be shorter) totalling at
 * least `totalBytes`: the shape of PTY reads forwarded by the daemon. Chunks are cut at
 * arbitrary byte offsets, so UTF-8 sequences and escape sequences get split across chunks,
 * exactly like real reads. Deterministic for a given seed.
 */
export function generateChunks(totalBytes: number, chunkBytes: number, seed = 42): Uint8Array[] {
  if (chunkBytes <= 0) {
    throw new Error('chunkBytes must be > 0');
  }
  const rng = makeRng(seed);
  const enc = new TextEncoder();
  const chunks: Uint8Array[] = [];
  let produced = 0;
  let pending = new Uint8Array(0);
  while (produced < totalBytes) {
    let text = '';
    while (text.length < 256 * 1024) {
      text += generateBlock(rng);
    }
    const bytes = enc.encode(text);
    const merged = new Uint8Array(pending.byteLength + bytes.byteLength);
    merged.set(pending, 0);
    merged.set(bytes, pending.byteLength);
    let off = 0;
    while (merged.byteLength - off >= chunkBytes && produced < totalBytes) {
      chunks.push(merged.slice(off, off + chunkBytes));
      off += chunkBytes;
      produced += chunkBytes;
    }
    pending = merged.slice(off);
  }
  return chunks;
}

export function totalLength(chunks: readonly Uint8Array[]): number {
  return chunks.reduce((acc, c) => acc + c.byteLength, 0);
}
