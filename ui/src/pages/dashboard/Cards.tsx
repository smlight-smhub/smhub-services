// The dashboard's cards. Each names the live resources it shows; values
// change as the hub pushes them.
import type { ComponentChildren } from 'preact';
import { useState } from 'preact/hooks';
import { Link } from 'wouter-preact';
import type { LucideIcon } from 'lucide-preact';
import { ArrowDown, ArrowUp, Cable, Cog, ExternalLink, Globe, Network as NetworkIcon, Play, Send, Smartphone, Square, Usb, Wifi } from 'lucide-preact';
import { sendCode } from '../../state/hardware';
import { Button } from '../../kit/Button';
import type { Interface, Metrics } from '../../api/types';
import { t } from '../../text/i18n';
import { bytes, duration, mbps, num, percent, rate, temperature } from '../../text/format';
import { advanced } from '../../state/prefs';
import { appCommand, appWebUrl } from '../../state/apps';
import { cpuHistory, memoryHistory, temperatureHistory, trafficHistory } from '../../state/metrics';
import { useLive } from '../../state/store';
import { features, system, uptimeAt, useNow } from '../../state/system';
import { modulesFact } from './modules';
import { IconButton, LinkButton, Transition, transitionOf } from '../../kit/Button';
import { AppIcon, appTitle } from '../../kit/Bits';
import { EmptyState, Meter, Skeleton } from '../../kit/Feedback';
import { LimitChart, Sparkline, Tween, type SparkLimit } from '../../kit/Live';
import { Dot, ServiceStatus, Status } from '../../kit/Status';
import { Facts } from '../../kit/Page';
import s from './Dashboard.module.css';

export function PerformanceCard() {
  const m = useLive('metrics');
  if (!m) return <Skeleton lines={4} />;
  const memPct = m.memory.total ? (m.memory.used / m.memory.total) * 100 : 0;
  const swapPct = m.swap.total ? (m.swap.used / m.swap.total) * 100 : 0;
  return (
    <div class={s.perf}>
      <div class={s.metric}>
        <div class={s.metricHead}>
          <span class={s.metricLabel}>{t('dash.cpu')}</span>
          <Tween class={s.metricValue} value={m.cpu_percent} format={(v) => percent(v)} />
        </div>
        <Sparkline values={cpuHistory.value} />
        {m.soc_temperature != null && !m.live_details && <p class={s.metricNote}>{t('dash.cpuTemperature', { value: temperature(m.soc_temperature, 0) })}</p>}
      </div>
      {m.soc_temperature != null && m.live_details && (
        <div class={s.metric}>
          <div class={s.metricHead}>
            <span class={s.metricLabel}>{t('appearance.temperature')}</span>
            <Tween class={s.metricValue} value={m.soc_temperature} format={(v) => temperature(v, 0)} />
          </div>
          <TemperatureChart limits={m.soc_limits} />
        </div>
      )}
      <div class={s.metric}>
        <div class={s.metricHead}>
          <span class={s.metricLabel}>{t('dash.memory')}</span>
          <Tween class={s.metricValue} value={memPct} format={(v) => percent(v)} />
        </div>
        <Sparkline values={memoryHistory.value} tone={2} />
        <p class={s.metricNote}>{t('dash.usedOf', { used: bytes(m.memory.used), total: bytes(m.memory.total) })}</p>
      </div>
      <ByApp m={m} />
      {advanced.value && (
        <Facts
          items={[
            [t('dash.load'), <span class="num">{m.load.map((l) => num(l, 2)).join(' · ')}</span>],
            [t('dash.swap'), m.swap.total ? <span class="num">{`${percent(swapPct)} · ${bytes(m.swap.used)}`}</span> : null],
          ]}
        />
      )}
    </div>
  );
}

/**
 * The processor's temperature with the limits the OS has for it, in the size of the other charts.
 * The scale is not fitted to the values: the sensor's steps of a third of a degree would look like
 * mountains. It starts at 40 °C, below what a running hub has.
 */
function TemperatureChart({ limits }: { limits: Metrics['soc_limits'] }) {
  const values = temperatureHistory.value;
  if (!limits.length) return <Sparkline values={values} />;
  // red where the OS stops the hub, orange for the last mark before it, green for those below
  const last = limits.filter((l) => !l.critical).at(-1);
  const lines: SparkLimit[] = limits.map((l) => ({ value: l.temperature, label: temperature(l.temperature, 0), tone: l.critical ? 'danger' : l === last ? 'warn' : 'ok' }));
  const min = Math.min(40, Math.floor((Math.min(...values) - 5) / 10) * 10);
  return <LimitChart values={values} min={min} limits={lines} limitsLabel={t('dash.temperatureLimits')} />;
}

type Program = NonNullable<Metrics['programs']>[number];

/** Apps shown at the simple level before "and N more". */
const BY_APP_SIMPLE = 5;

/** One line of "By app": who, a bar of its share of all memory, memory and CPU. */
function ProgramRow({ icon, name, memory, cpu, total }: { icon: ComponentChildren; name: string; memory: number; cpu: number | null; total: number }) {
  const share = total ? (memory / total) * 100 : 0;
  return (
    <div class={s.prog}>
      {icon}
      <span class={s.progMain}>
        <span class={s.progHead}>
          <span class={s.progName}>{name}</span>
          <span class={s.progValues}>
            <Tween value={memory} format={(v) => bytes(v)} />
            {' · '}
            {cpu === null ? <span class="num">–</span> : <Tween value={cpu} format={(v) => percent(v, 1)} />}
          </span>
        </span>
        <span class={s.progBar} aria-hidden="true">
          <span class={s.progFill} style={{ inlineSize: `${Math.max(1, Math.min(100, share))}%` }} />
        </span>
      </span>
    </div>
  );
}

/** Sums of memory and CPU; CPU is unknown only when every part's is. */
function sum(list: Program[]): { memory: number; cpu: number | null } {
  let memory = 0;
  let cpu: number | null = null;
  for (const p of list) {
    memory += p.memory;
    if (p.cpu_percent !== null) cpu = (cpu ?? 0) + p.cpu_percent;
  }
  return { memory, cpu };
}

/** Memory and CPU by app under the memory sparkline: installed apps, SMHUB's own software, the rest as "Linux system". */
function ByApp({ m }: { m: Metrics }) {
  const apps = useLive('apps');
  const programs = m.programs ?? [];
  if (!apps || !programs.length) return null;
  const byService = new Map(programs.map((p) => [p.service, p]));
  const used = new Set<string>(['smhub-services']);
  const rows = apps.apps
    .filter((a) => a.installed && !a.system && a.service && byService.has(a.service))
    .map((a) => ({ app: a, program: byService.get(a.service!)! }))
    .filter((r) => {
      if (used.has(r.program.service)) return false;
      used.add(r.program.service);
      return true;
    })
    .sort((x, y) => y.program.memory - x.program.memory);
  const shown = advanced.value ? rows : rows.slice(0, BY_APP_SIMPLE);
  const own = byService.get('smhub-services');
  const ownApp = apps.apps.find((a) => a.name === 'smhub-services');
  const others = programs.filter((p) => !used.has(p.service));
  const rest = sum(others);
  const total = m.memory.total;
  const systemIcon = (
    <span class={s.progIcon} aria-hidden="true">
      <Cog size={16} />
    </span>
  );
  const systemRow = <ProgramRow icon={systemIcon} name={t('dash.bySystem')} memory={rest.memory} cpu={rest.cpu} total={total} />;
  return (
    <div class={s.byApp}>
      <h3 class={s.metricLabel}>{t('dash.byApp')}</h3>
      <ul class={s.progs}>
        {shown.map(({ app, program }) => (
          <li key={app.name}>
            <ProgramRow icon={<AppIcon name={app.name} src={app.icon} size={24} />} name={appTitle(app.name)} memory={program.memory} cpu={program.cpu_percent} total={total} />
          </li>
        ))}
        {rows.length > shown.length && <li class={s.metricNote}>{t('dash.byAppMore', { count: rows.length - shown.length })}</li>}
        {own && (
          <li>
            <ProgramRow icon={<AppIcon name="SMHUB" src={ownApp?.icon} size={24} />} name={t('dash.bySmhub')} memory={own.memory} cpu={own.cpu_percent} total={total} />
          </li>
        )}
        {others.length > 0 && (
          <li>
            {advanced.value ? (
              <details class={s.progDetails}>
                <summary>{systemRow}</summary>
                <ul class={s.progs}>
                  {others.map((p) => (
                    <li key={p.service}>
                      <ProgramRow icon={<span class={s.progIcon} aria-hidden="true" />} name={p.service} memory={p.memory} cpu={p.cpu_percent} total={total} />
                    </li>
                  ))}
                </ul>
              </details>
            ) : (
              systemRow
            )}
          </li>
        )}
      </ul>
      {advanced.value && <p class={s.metricNote}>{t('dash.byAppNote')}</p>}
    </div>
  );
}

export function StorageCard() {
  const m = useLive('metrics');
  if (!m) return <Skeleton lines={3} />;
  // A model with a slot says so when the slot is empty, instead of leaving the line out.
  const noCard = !!features.value?.sd_slot && !m.storage.some((st) => st.id === 'sdcard');
  if (!m.storage.length && !noCard) return <p class="muted">{t('dash.noStorage')}</p>;
  return (
    <ul class={s.storage}>
      {m.storage.map((st) => {
        const pct = st.total ? (st.used / st.total) * 100 : 0;
        const label = st.id === 'sdcard' ? t('dash.sdcard') : t('dash.userStorage');
        return (
          <li key={st.id}>
            <div class={s.metricHead}>
              <span class={s.metricLabel}>{label}</span>
              <span class={s.storageFree}>{t('dash.free', { free: bytes(st.total - st.used) })}</span>
            </div>
            <Meter value={pct} label={label} valueText={t('dash.usedOf', { used: bytes(st.used), total: bytes(st.total) })} />
            <p class={s.metricNote}>
              {t('dash.usedOf', { used: bytes(st.used), total: bytes(st.total) })}
              {advanced.value && <span class="mono"> · {st.path}</span>}
            </p>
          </li>
        );
      })}
      {noCard && (
        <li>
          <div class={s.metricHead}>
            <span class={s.metricLabel}>{t('dash.sdcard')}</span>
            <span class={s.storageFree}>{t('dash.sdNone')}</span>
          </div>
        </li>
      )}
    </ul>
  );
}

/** Favourite infrared codes as buttons (full-size SMHUB). */
export function RemoteCard() {
  const ir = useLive('ir');
  if (!ir) return <Skeleton lines={2} />;
  const fav = ir.codes.filter((c) => c.favourite);
  if (!fav.length) {
    return (
      <p class="muted">
        {t('dash.remoteEmpty')} <Link href="/peripherals/infrared">{t('dash.remoteSetUp')}</Link>
      </p>
    );
  }
  return (
    <div class={s.remote}>
      {fav.map((c) => (
        <Button key={c.id} size="sm" icon={Send} onClick={() => void sendCode(c)}>
          {c.device ? `${c.device} · ${c.name}` : c.name}
        </Button>
      ))}
    </div>
  );
}

const KIND_ICON: Record<Interface['kind'], LucideIcon> = { ethernet: Cable, wifi: Wifi, usb: Usb, vpn: Globe, lte: Smartphone, other: NetworkIcon };

export function NetworkCard() {
  const n = useLive('network');
  const m = useLive('metrics');
  if (!n) return <Skeleton lines={3} />;
  const up = n.interfaces.filter((i) => i.state === 'connected' && (advanced.value || i.kind !== 'other'));
  return (
    <div class={s.net}>
      <div class={s.internet}>
        {n.internet === false ? (
          <Status tone="warn">{t('net.noInternet')}</Status>
        ) : n.internet ? (
          <Status tone="ok">{t('net.internetOk')}</Status>
        ) : (
          <Status tone="neutral">{t('net.internetUnknown')}</Status>
        )}
        <span class="mono muted">{n.hostname}.local</span>
      </div>
      {up.length ? (
        <ul class={s.ifaces}>
          {up.map((i) => {
            const I = KIND_ICON[i.kind];
            return (
              <li key={i.name} class={s.iface}>
                <I size={18} aria-hidden="true" class={s.ifaceIcon} />
                <div class={s.ifaceText}>
                  <span class={s.ifaceName}>{i.connection ?? t(`net.kind.${i.kind}`)}</span>
                  <span class="mono muted">{i.addresses[0]?.split('/')[0] ?? '–'}</span>
                  <IfaceTraffic traffic={m?.traffic?.find((x) => x.name === i.name)} />
                </div>
                {i.speed_mbps ? <span class="muted num">{mbps(i.speed_mbps)}</span> : null}
              </li>
            );
          })}
        </ul>
      ) : (
        <p class="muted">{t('net.noneConnected')}</p>
      )}
    </div>
  );
}

/** Current rates of one interface and a sparkline of its download rate; nothing before the first rate. */
function IfaceTraffic({ traffic: x }: { traffic: Metrics['traffic'][number] | undefined }) {
  if (!x || (x.rx_rate === null && x.tx_rate === null)) return null;
  const rx = trafficHistory.value[x.name]?.rx ?? [];
  return (
    <>
      <span class={`${s.ifaceRates} muted`}>
        <span class={s.ifaceRate}>
          <ArrowDown size={14} aria-hidden="true" />
          <span class="visually-hidden">{t('net.received')}</span>
          <span class="num">{rate(x.rx_rate)}</span>
        </span>
        <span class={s.ifaceRate}>
          <ArrowUp size={14} aria-hidden="true" />
          <span class="visually-hidden">{t('net.sent')}</span>
          <span class="num">{rate(x.tx_rate)}</span>
        </span>
      </span>
      <div class={s.ifaceSpark}>
        <Sparkline values={rx} max={Math.max(1, ...rx)} />
      </div>
    </>
  );
}

function AppRow({ name }: { name: string }) {
  const apps = useLive('apps');
  const [busy, setBusy] = useState(false);
  const a = apps?.apps.find((x) => x.name === name);
  if (!a) return null;
  const url = a.web ? (a.sidebar ? `/open/${a.name}` : appWebUrl(a)) : null;
  const running = a.state === 'started' || a.state === 'starting';
  const run = async (action: 'start' | 'stop') => {
    setBusy(true);
    await appCommand(a.name, action);
    setBusy(false);
  };
  return (
    <li class={s.appRow}>
      <Link href={`/apps/${a.name}`} class={s.appLink}>
        <AppIcon name={a.name} src={a.icon} size={36} />
        <span class={s.appText}>
          <span class={s.appName}>{appTitle(a.name)}</span>
          {a.is_service ? <ServiceStatus state={a.state} size="sm" /> : <span class="muted">{a.installed_version}</span>}
        </span>
      </Link>
      <span class={s.appActions}>
        {url && running && (
          <LinkButton
            href={url}
            external={!a.sidebar}
            size="sm"
            variant="soft"
            icon={ExternalLink}
            label={t('apps.openNamed', { app: appTitle(a.name) })}
          />
        )}
        {a.is_service &&
          (transitionOf(a.state) ? (
            <Transition compact state={transitionOf(a.state)!} name={appTitle(a.name)} />
          ) : running ? (
            <IconButton size="sm" icon={Square} label={t('apps.stopNamed', { app: appTitle(a.name) })} busy={busy} onClick={() => void run('stop')} />
          ) : (
            <IconButton size="sm" icon={Play} label={t('apps.startNamed', { app: appTitle(a.name) })} busy={busy} onClick={() => void run('start')} />
          ))}
      </span>
    </li>
  );
}

export function AppsCard() {
  const apps = useLive('apps');
  if (!apps) return <Skeleton lines={4} />;
  const installed = apps.apps.filter((a) => a.installed && !a.system);
  if (!installed.length)
    return (
      <EmptyState title={t('dash.noApps')} action={<LinkButton href="/apps" variant="primary">{t('dash.browseApps')}</LinkButton>}>
        {t('dash.noAppsText')}
      </EmptyState>
    );
  const shown = installed.slice(0, 6);
  return (
    <>
      <ul class={s.apps}>
        {shown.map((a) => (
          <AppRow key={a.name} name={a.name} />
        ))}
      </ul>
      {installed.length > shown.length && (
        <Link href="/apps" class={s.more}>
          {t('dash.allApps', { count: installed.length })}
        </Link>
      )}
    </>
  );
}

export function RadiosCard() {
  const r = useLive('radios');
  const sys = system.value;
  if (!r) return <Skeleton lines={3} />;
  return (
    <ul class={s.radios}>
      {r.radios.map((radio) => (
        <li key={radio.index} class={s.radio}>
          <div class={s.radioHead}>
            <span class={s.radioChip}>{radio.chip}</span>
            {radio.in_use_by ? <Dot tone="ok" label={t('radio.usedBy', { app: appTitle(radio.in_use_by) })} /> : <Dot tone="neutral" label={t('radio.free')} />}
          </div>
          <p class="muted">
            {radio.firmware?.mode ? t(`radio.mode.${radio.firmware.mode}`) : t('radio.unknownFirmware')}
            {radio.firmware?.version && <span class="num"> · {radio.firmware.version}</span>}
          </p>
        </li>
      ))}
      {!r.radios.length && sys && <p class="muted">{t('radio.none')}</p>}
    </ul>
  );
}

export function SystemCard() {
  const sys = system.value;
  const now = useNow('minute');
  if (!sys) return <Skeleton lines={4} />;
  const up = uptimeAt(now);
  const boot = sys.boot;
  return (
    <Facts
      items={[
        [t('sys.model'), sys.product],
        [t('sys.hostname'), <span class="mono">{sys.hostname}</span>],
        [t('sys.os'), <span class="num">{sys.os_version}</span>],
        [t('sys.core'), advanced.value && <span class="num">{sys.core_version}</span>],
        [t('sys.uptime'), up !== undefined ? duration(up, 'long') : null],
        [
          t('sys.restarts'),
          advanced.value && boot && (
            <span class="num">
              {num(boot.restarts_30d)}
              {boot.unexpected_30d > 0 && `, ${t('sys.unexpected', { count: boot.unexpected_30d })}`}
            </span>
          ),
        ],
        [t('sys.timezone'), sys.timezone],
        [t('sys.hardware'), advanced.value && sys.hardware_revision],
        modulesFact(sys.features),
      ]}
    />
  );
}
