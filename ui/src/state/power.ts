// Restarting and powering off the hub, and noticing when it is back.
import { effect, signal } from '@preact/signals';
import { ApiError, api } from '../api/client';
import type { Operation, OperationKind } from '../api/types';
import { t } from '../text/i18n';
import { confirm } from './confirm';
import { removeRestartNotices } from './notices';
import { operationTitle, runningOps } from './operations';
import { errorText } from './save';
import { connectedAt } from './store';
import { toast } from './toasts';

export type Power = 'on' | 'restarting' | 'off';
export const power = signal<Power>('on');
let requestedAt = 0;

/** Operations a restart or power-off would leave unfinished: the hub refuses without `force`. */
const BLOCKING: OperationKind[] = ['os_update', 'radio_flash', 'backup_restore', 'factory_restore'];
const blocking = () => runningOps.value.find((o) => BLOCKING.includes(o.kind));

/** "Still running: Updating the hub. Restarting now can leave it unfinished." */
function askAnyway(off: boolean, op: Operation | undefined): Promise<boolean> {
  const operation = op ? operationTitle(op) : t('power.someOperation');
  return confirm({
    title: off ? t('power.offAnywayTitle') : t('power.restartAnywayTitle'),
    body: off ? t('power.offBusy', { operation }) : t('power.restartBusy', { operation }),
    confirm: off ? t('power.offAnyway') : t('power.restartAnyway'),
    tone: 'danger',
  });
}

/**
 * Asks (the usual question, or "anyway" while an operation runs), then sends. When the hub
 * answers that an operation still runs, which this page had not seen yet, it asks again.
 */
async function powerAction(off: boolean, ask: boolean): Promise<boolean> {
  const path = off ? '/system/shutdown' : '/system/reboot';
  let force = false;
  const running = blocking();
  if (running) {
    if (!(await askAnyway(off, running))) return false;
    force = true;
  } else if (ask) {
    const question = off
      ? { title: t('power.offTitle'), body: t('power.offBody'), confirm: t('power.off'), tone: 'danger' as const }
      : { title: t('power.restartTitle'), body: t('power.restartBody'), confirm: t('power.restart') };
    if (!(await confirm(question))) return false;
  }
  try {
    try {
      await api.post(path, { query: { force } });
    } catch (e) {
      if (force || !(e instanceof ApiError) || e.status !== 409 || e.code !== 'busy') throw e;
      if (!(await askAnyway(off, blocking()))) return false;
      await api.post(path, { query: { force: true } });
    }
  } catch (e) {
    toast({ text: errorText(e), tone: 'danger' });
    return false;
  }
  requestedAt = Date.now();
  power.value = off ? 'off' : 'restarting';
  if (!off) removeRestartNotices('hub');
  return true;
}

export function restartHub(ask = true): Promise<boolean> {
  return powerAction(false, ask);
}

export function powerOffHub(): Promise<boolean> {
  return powerAction(true, true);
}

// A new event connection some seconds after the restart means the hub is back.
effect(() => {
  const at = connectedAt.value;
  if (power.peek() === 'restarting' && at > requestedAt + 3000) {
    power.value = 'on';
    toast({ text: t('power.back'), tone: 'ok' });
  }
});
