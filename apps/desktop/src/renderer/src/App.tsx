import { formatVersions } from './format';

export function App(): React.JSX.Element {
  return (
    <main className="flex h-full flex-col items-center justify-center gap-3 bg-neutral-950 text-neutral-100 select-none">
      <h1 className="text-4xl font-semibold tracking-tight">Forge</h1>
      <p className="font-mono text-xs text-neutral-500">{formatVersions(window.forge.versions)}</p>
    </main>
  );
}
