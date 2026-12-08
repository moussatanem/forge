import { formatKeys, KEYMAP, type CommandId } from './keymap';
import { PLATFORM } from './platform';

/** Display form of a command's shortcut on this platform (`⌘⇧N`, `Ctrl+Shift+N`). */
export function keysFor(id: CommandId): string {
  const spec = KEYMAP.find((c) => c.id === id)?.keys[PLATFORM] ?? '';
  return formatKeys(spec, PLATFORM).join(PLATFORM === 'mac' ? '' : '+');
}
