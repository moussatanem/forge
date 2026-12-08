import { UPDATE_MAX_TEXT_BYTES } from '@forge/protocol';

/**
 * Small note under content the daemon cut to `UPDATE_MAX_TEXT_BYTES` (`truncated` on a
 * transcript update or an inbox item). The full text is not available anywhere in the UI.
 */
export function TruncatedNote({ what = 'content' }: { what?: string }): React.JSX.Element {
  return (
    <p
      className="mt-1 text-[11px] text-faint italic"
      data-testid="truncated-note"
      title={`The daemon keeps at most ${String(UPDATE_MAX_TEXT_BYTES / 1024)} KiB per item`}
    >
      truncated: {what} was cut by the daemon
    </p>
  );
}
