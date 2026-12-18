// Updating smhub-services from the UI stops the daemon that runs the update:
// the operation lives in its memory and vanishes with it, so the progress just
// stops. The page notes the version it ran before (session storage, no state
// on the hub) and, once the connection is back and the hub no longer knows
// the operation, says whether the hub now runs another version.
import { effect } from '@preact/signals';
import type { Operation } from '../api/types';
import { t } from '../text/i18n';
import { connectedAt, live } from './store';
import { toast } from './toasts';

const KEY = 'smhub-self-update';
/** After this long a note is stale (the page was left closed): it is dropped without a word. */
const STALE_MS = 30 * 60_000;

interface Note {
  /** The daemon's version when the update started. */
  from: string;
  /** When it started (this browser's clock). */
  at: number;
  /** The operation that runs it. */
  op?: string;
}

function read(): Note | undefined {
  try {
    const n = JSON.parse(sessionStorage.getItem(KEY) ?? 'null') as Note | null;
    return n && typeof n.from === 'string' && typeof n.at === 'number' ? n : undefined;
  } catch {
    return undefined;
  }
}

/** Drops the note (the update could not start). */
export function clearSelfUpdate() {
  clear();
}

function clear() {
  try {
    sessionStorage.removeItem(KEY);
  } catch {
    /* private mode: nothing kept */
  }
}

/** Whether an update of this package (or of all apps) includes smhub-services. */
export function updatesSelf(name?: string): boolean {
  // smhub-ui brings the smhub-services it needs with it
  if (name !== undefined && name !== 'smhub-ui') return name === 'smhub-services';
  return !!live('apps').peek()?.apps.some((a) => a.name === 'smhub-services' && a.update_available && a.compatible);
}

/** Call before an update that includes smhub-services; pass its operation once it has started. */
export function noteSelfUpdate(op?: Operation) {
  const from = live('system').peek()?.core_version;
  if (!from) return;
  const n: Note = op ? { ...(read() ?? { from, at: Date.now() }), op: op.id } : { from, at: Date.now() };
  try {
    sessionStorage.setItem(KEY, JSON.stringify(n));
  } catch {
    /* private mode: no message afterwards */
  }
}

// What the system and operations resources held when the connection last opened: only answers
// that arrived after it count (the old ones still say what was true before the restart).
let openedAt = 0;
let before: { sys: unknown; ops: unknown } = { sys: undefined, ops: undefined };

effect(() => {
  const n = read();
  const sysData = live('system').value;
  const opsData = live('operations').value;
  const opened = connectedAt.value;
  if (opened !== openedAt) {
    openedAt = opened;
    before = { sys: sysData, ops: opsData };
  }
  if (!n) return;
  if (Date.now() - n.at > STALE_MS) return clear();
  const ops = opsData?.operations ?? [];
  const mine = n.op ? ops.find((o) => o.id === n.op) : undefined;
  if (mine?.state === 'running') return;
  if (mine) return clear(); // it ended with the daemon still running: its own message says how
  if (!n.op || opened <= n.at) return; // not reconnected since it started
  const fresh = sysData !== undefined && opsData !== undefined && sysData !== before.sys && opsData !== before.ops;
  const sys = sysData;
  if (!fresh || !sys?.core_version) return;
  // reconnected, and the hub has no record of the operation: the daemon was restarted
  clear();
  if (sys.core_version !== n.from) toast({ text: t('apps.selfUpdated', { version: sys.core_version }), tone: 'ok' });
  else toast({ text: t('apps.selfNotUpdated', { version: sys.core_version }), tone: 'danger', timeout: 0 });
});
