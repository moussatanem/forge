// Splits a command line typed by the user into argv for the `custom` harness, the way a POSIX
// shell splits words, without any expansion: no variables, globs, pipes or redirections. The
// daemon runs argv directly; for shell features the user writes `sh -c '...'`.

export type ArgvResult =
  | { readonly ok: true; readonly argv: readonly string[] }
  | { readonly ok: false; readonly error: string };

/** Characters a backslash escapes inside double quotes (POSIX); elsewhere it stays literal. */
const DQ_ESCAPABLE = new Set(['"', '\\', '$', '`', '\n']);

/**
 * Word splitting with POSIX quoting: whitespace separates words; `'...'` is literal; `"..."`
 * keeps spaces and honours `\"`, `\\`, `\$`, `` \` ``; a backslash outside quotes escapes the
 * next character; `''` and `""` make an empty argument. Unterminated quotes and a trailing
 * backslash are errors, as is an empty command.
 */
export function parseArgv(input: string): ArgvResult {
  const argv: string[] = [];
  let word = '';
  // A word has started (even if empty, e.g. `''`).
  let inWord = false;
  let i = 0;
  while (i < input.length) {
    const c = input.charAt(i);
    if (c === ' ' || c === '\t' || c === '\n' || c === '\r') {
      if (inWord) argv.push(word);
      word = '';
      inWord = false;
      i += 1;
    } else if (c === "'") {
      const end = input.indexOf("'", i + 1);
      if (end < 0) return { ok: false, error: 'Unterminated single quote' };
      word += input.slice(i + 1, end);
      inWord = true;
      i = end + 1;
    } else if (c === '"') {
      inWord = true;
      i += 1;
      let closed = false;
      while (i < input.length) {
        const d = input.charAt(i);
        if (d === '"') {
          closed = true;
          i += 1;
          break;
        }
        if (d === '\\' && i + 1 < input.length && DQ_ESCAPABLE.has(input.charAt(i + 1))) {
          // A backslash-newline is a line continuation: both disappear.
          if (input.charAt(i + 1) !== '\n') word += input.charAt(i + 1);
          i += 2;
          continue;
        }
        word += d;
        i += 1;
      }
      if (!closed) return { ok: false, error: 'Unterminated double quote' };
    } else if (c === '\\') {
      if (i + 1 >= input.length) return { ok: false, error: 'Trailing backslash' };
      const next = input.charAt(i + 1);
      if (next !== '\n') {
        word += next;
        inWord = true;
      }
      i += 2;
    } else {
      word += c;
      inWord = true;
      i += 1;
    }
  }
  if (inWord) argv.push(word);
  if (argv.length === 0) return { ok: false, error: 'Enter a command' };
  if (argv[0] === '') return { ok: false, error: 'The program name is empty' };
  return { ok: true, argv };
}

/** Display form of one argument: quoted only when needed, so the preview is unambiguous. */
export function quoteArg(arg: string): string {
  if (arg !== '' && /^[A-Za-z0-9_@%+=:,./-]+$/.test(arg)) return arg;
  return `'${arg.replaceAll("'", `'\\''`)}'`;
}
