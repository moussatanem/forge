import { describe, expect, it } from 'vitest';
import { parseArgv, quoteArg } from './argv';

function argv(input: string): readonly string[] {
  const r = parseArgv(input);
  if (!r.ok) throw new Error(r.error);
  return r.argv;
}

describe('parseArgv', () => {
  it('splits on runs of whitespace', () => {
    expect(argv('  aider   --model\tgpt  ')).toEqual(['aider', '--model', 'gpt']);
  });

  it('keeps single-quoted text literal', () => {
    expect(argv(`sh -c 'echo ready; read -p "Proceed? (y/n) " a; echo got $a; sleep 1'`)).toEqual([
      'sh',
      '-c',
      'echo ready; read -p "Proceed? (y/n) " a; echo got $a; sleep 1',
    ]);
    expect(argv(`echo 'a\\b'`)).toEqual(['echo', 'a\\b']);
  });

  it('honours the POSIX escapes inside double quotes only', () => {
    expect(argv(`echo "two words" "q\\"uote" "back\\\\slash" "\\n stays"`)).toEqual([
      'echo',
      'two words',
      'q"uote',
      'back\\slash',
      '\\n stays',
    ]);
  });

  it('joins adjacent quoted and bare parts into one word', () => {
    expect(argv(`--name="my agent"x 'a'"b"c`)).toEqual(['--name=my agentx', 'abc']);
  });

  it('escapes the next character outside quotes', () => {
    expect(argv('touch my\\ file \\$HOME')).toEqual(['touch', 'my file', '$HOME']);
  });

  it('keeps empty quoted arguments', () => {
    expect(argv(`prog '' ""`)).toEqual(['prog', '', '']);
  });

  it('never expands variables, globs or operators', () => {
    expect(argv('ls *.rs $HOME | wc -l')).toEqual(['ls', '*.rs', '$HOME', '|', 'wc', '-l']);
  });

  it('reports malformed input', () => {
    expect(parseArgv(`sh -c 'oops`)).toEqual({ ok: false, error: 'Unterminated single quote' });
    expect(parseArgv(`echo "oops`)).toEqual({ ok: false, error: 'Unterminated double quote' });
    expect(parseArgv('echo \\')).toEqual({ ok: false, error: 'Trailing backslash' });
    expect(parseArgv('   ')).toEqual({ ok: false, error: 'Enter a command' });
    expect(parseArgv(`'' arg`)).toEqual({ ok: false, error: 'The program name is empty' });
  });
});

describe('quoteArg', () => {
  it('quotes only when needed and round-trips through parseArgv', () => {
    expect(quoteArg('--model=x')).toBe('--model=x');
    const tricky = ['', 'two words', "it's", 'a"b', '$HOME', 'back\\slash'];
    for (const a of tricky) expect(argv(`p ${quoteArg(a)}`)).toEqual(['p', a]);
  });
});
