// CPU and memory history for the sparklines, kept while metrics arrive.
// The hub pushes metrics only while they are subscribed; nothing is polled.
import { effect, signal } from '@preact/signals';
import { api } from '../api/client';
import type { Metrics } from '../api/types';
import { t } from '../text/i18n';
import { confirm } from './confirm';
import { save } from './save';
import { live } from './store';

const HISTORY = 60;
export const cpuHistory = signal<number[]>([]);
export const memoryHistory = signal<number[]>([]);
/** The processor's temperature in °C, whatever unit the page shows. */
export const temperatureHistory = signal<number[]>([]);
/** The last download and upload rates (bytes per second) per interface name. */
export const trafficHistory = signal<Record<string, { rx: number[]; tx: number[] }>>({});

let last: Metrics | undefined;
effect(() => {
  const m = live('metrics').value;
  if (!m || m === last) return;
  last = m;
  cpuHistory.value = [...cpuHistory.peek(), m.cpu_percent].slice(-HISTORY);
  if (m.soc_temperature != null) temperatureHistory.value = [...temperatureHistory.peek(), m.soc_temperature].slice(-HISTORY);
  const prev = trafficHistory.peek();
  const next: Record<string, { rx: number[]; tx: number[] }> = {};
  for (const x of m.traffic ?? []) {
    const h = prev[x.name] ?? { rx: [], tx: [] };
    next[x.name] = {
      rx: x.rx_rate === null ? h.rx : [...h.rx, x.rx_rate].slice(-HISTORY),
      tx: x.tx_rate === null ? h.tx : [...h.tx, x.tx_rate].slice(-HISTORY),
    };
  }
  trafficHistory.value = next;
  memoryHistory.value = [...memoryHistory.peek(), m.memory.total ? (m.memory.used / m.memory.total) * 100 : 0].slice(-HISTORY);
});

/**
 * Turns the live details (traffic, use by app) on or off for the whole hub: off, the hub does not
 * read them. Turning them on first says what they cost and why.
 */
export async function setLiveDetails(on: boolean) {
  if (on && !(await confirm({ title: t('live.askTitle'), body: t('live.askText'), confirm: t('hotspot.turnOn') }))) return;
  return save<Metrics>({
    target: live('metrics'),
    optimistic: (m) => (on ? { ...m, live_details: true } : { ...m, live_details: false, traffic: [], programs: [] }),
    send: () => api.patch('/metrics', { body: { live_details: on } }),
  });
}
