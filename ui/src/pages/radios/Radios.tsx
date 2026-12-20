// Radios: one card per slot. Flashing is a guided flow: choose what the
// radio should do, pick firmware, confirm, and watch the progress live. A radio
// that stopped answering can be restarted with its reset line.
import { useEffect, useState } from 'preact/hooks';
import { CircleCheck, Cpu, Radio as RadioIcon, RotateCw, TriangleExclamationPoint, Zap } from 'lucide-preact';
import { api } from '../../api/client';
import type { Firmware, Radio, RadioMode } from '../../api/types';
import { t } from '../../text/i18n';
import { latestOperation, operationById, operationStep, startOperation, useStillFinishing } from '../../state/operations';
import { advanced } from '../../state/prefs';
import { errorText } from '../../state/save';
import { useLive } from '../../state/store';
import { Button, LinkButton } from '../../kit/Button';
import { appTitle } from '../../kit/Bits';
import { Card } from '../../kit/Card';
import { Dialog } from '../../kit/Dialog';
import { Banner, Loading, ProgressBar } from '../../kit/Feedback';
import { Choice, TextField } from '../../kit/Field';
import { Markdown } from '../../kit/Markdown';
import { Facts, Page } from '../../kit/Page';
import { Dot } from '../../kit/Status';
import c from '../common.module.css';
import { firmwareName } from './firmware-name';

const IEEE = /^[0-9A-Fa-f]{16}$/;

/** The app that uses the Z-Wave module, and where its region is set there: the app's own words, it is in English only. */
const ZWAVE_APP = 'zwavejsui';
const ZWAVE_REGION = ['Settings', 'Z-Wave', 'Default Radio configuration', 'RF Region'];

/** The kind of firmware a mode is (zigbee, thread, zwave), as the daemon's `RadioMode::protocol`. */
const kind = (m: RadioMode): 'zigbee' | 'thread' | 'zwave' => (m.startsWith('zigbee') ? 'zigbee' : m.startsWith('zwave') ? 'zwave' : 'thread');

function FlashDialog({ radio, onClose }: { radio: Radio | null; onClose: () => void }) {
  const [mode, setMode] = useState<RadioMode | undefined>();
  const [list, setList] = useState<Firmware[] | null>(null);
  const [listError, setListError] = useState<string>();
  const [version, setVersion] = useState<string>();
  const [ieee, setIeee] = useState('');
  const [opId, setOpId] = useState<string>();
  const [starting, setStarting] = useState(false);
  /** The app that used the radio when the flash started: the hub stops it and starts it again. */
  const [hadApp, setHadApp] = useState<string | null>(null);
  const op = operationById(opId);
  const finishing = useStillFinishing(op);

  useEffect(() => {
    setMode(radio?.firmware?.mode ?? radio?.modes[0]);
    setOpId(undefined);
    setIeee('');
  }, [radio]);
  useEffect(() => {
    if (!radio || !mode) return;
    setList(null);
    setVersion(undefined);
    setListError(undefined);
    api
      .get('/radios/{index}/firmware', { path: { index: radio.index }, query: { mode } })
      .then((l) => {
        setList(l);
        setVersion(l.find((f) => !f.dev)?.version ?? l[0]?.version);
      })
      .catch((e) => setListError(errorText(e)));
  }, [radio, mode]);

  if (!radio) return <Dialog open={false} onClose={onClose} title="" />;
  const zigbee = mode === 'zigbee_coordinator' || mode === 'zigbee_router';
  const zwave = radio.protocols.includes('zwave');
  /** Nothing to write to the Z-Wave module: no choice of region, as that is a setting of its app. */
  const zwaveNone = zwave && !!list && !list.length;
  // the sentence around the path, which is shown in bold
  const [beforePath, afterPath] = t('radio.zwaveRegion', { app: appTitle(ZWAVE_APP), path: '\n' }).split('\n');
  const ieeeError = ieee && !IEEE.test(ieee) ? t('radio.ieeeInvalid') : undefined;
  const chosen = list?.find((f) => f.version === version);
  const newest = list?.find((f) => !f.dev);
  const running = op?.state === 'running';
  const was = radio.firmware?.mode;
  /** The app that holds the radio cannot use the chosen firmware: the hub leaves it stopped. */
  const kindChange = !!radio.in_use_by && !!was && !!mode && kind(was) !== kind(mode);
  const flash = async () => {
    if (!mode || !version || ieeeError) return;
    setHadApp(radio.in_use_by ?? null);
    setStarting(true);
    const o = await startOperation(() => api.post('/radios/{index}/flash', { path: { index: radio.index }, body: { mode, version, ieee: zigbee && ieee ? ieee : null } }));
    setStarting(false);
    if (o) setOpId(o.id);
  };

  return (
    <Dialog
      open={!!radio}
      onClose={onClose}
      size="lg"
      title={t('radio.flashTitle', { chip: radio.chip })}
      footer={
        op ? (
          <Button variant={running ? 'secondary' : 'primary'} onClick={onClose}>
            {running ? t('radio.hide') : t('common.done')}
          </Button>
        ) : zwaveNone ? (
          <Button onClick={onClose}>{t('common.close')}</Button>
        ) : (
          <>
            <Button onClick={onClose}>{t('common.cancel')}</Button>
            <Button variant={kindChange ? 'danger' : 'primary'} icon={Zap} busy={starting} disabled={!version || !!ieeeError} onClick={() => void flash()}>
              {t('radio.flash')}
            </Button>
          </>
        )
      }
    >
      {op ? (
        <div class={c.form} role="status">
          {op.state === 'succeeded' && op.step === 'left_stopped' ? (
            <Banner tone="warn" title={t('radio.flashDone')}>
              {t('radio.flashDoneStopped', { app: appTitle(hadApp ?? '') })}
            </Banner>
          ) : op.state === 'succeeded' ? (
            <Banner tone="ok" icon={CircleCheck} title={t('radio.flashDone')}>
              {hadApp ? t('radio.flashDoneText') : t('radio.flashDoneFree')}
            </Banner>
          ) : op.state === 'failed' ? (
            <Banner tone="danger" title={t('radio.flashFailed')}>
              {op.error ?? ''}
            </Banner>
          ) : (
            <>
              <p>
                <strong>{t('radio.flashing', { version: version ?? '' })}</strong>
              </p>
              <ProgressBar value={op.progress} label={t('radio.flashing', { version: version ?? '' })} />
              {operationStep(op) && <p class={c.note}>{operationStep(op)}</p>}
              {finishing && <p class={c.note}>{t('radio.stillFinishing')}</p>}
              <Banner tone="warn">{t('radio.dontUnplug')}</Banner>
            </>
          )}
        </div>
      ) : zwaveNone ? (
        <div class={c.form}>
          <Banner tone="info" title={t('radio.zwaveNone')}>
            {beforePath}
            <strong dir="ltr">
              {ZWAVE_REGION.map((step, i) => (
                <>
                  {i > 0 && ' → '}
                  <span style={{ whiteSpace: 'nowrap' }}>{step}</span>
                </>
              ))}
            </strong>
            {afterPath}
          </Banner>
          <div>
            <LinkButton href={`/apps/${ZWAVE_APP}`}>{appTitle(ZWAVE_APP)}</LinkButton>
          </div>
        </div>
      ) : (
        <>
          {(!zwave || !!list) && (
            <Choice
              label={t('radio.mode')}
              variant="cards"
              value={mode}
              onValue={setMode}
              options={radio.modes.map((m) => ({ value: m, label: t(`radio.mode.${m}`), hint: t(`radio.modeHint.${m}`) }))}
            />
          )}
          {listError ? (
            <Banner tone="danger">{listError}</Banner>
          ) : !list ? (
            <Loading lines={3} />
          ) : !list.length ? (
            <Banner tone="info">{t('radio.noFirmware')}</Banner>
          ) : (
            <Choice
              label={t('radio.firmware')}
              variant="cards"
              value={version}
              onValue={setVersion}
              options={list.map((f) => ({
                value: f.version,
                label: f.version,
                hint: [firmwareName(f.notes, f.version), f.dev ? t('radio.devBuild') : f === newest && t('radio.newest')].filter(Boolean).join(' · ') || undefined,
              }))}
            />
          )}
          {chosen?.notes && (
            <details class={c.details}>
              <summary>{t('radio.notes')}</summary>
              <div class={c.detailsBody}>
                <Markdown text={chosen.notes} />
              </div>
            </details>
          )}
          {zigbee && (
            <TextField label={t('radio.ieee')} hint={t('radio.ieeeHint')} mono value={ieee} onValue={setIeee} maxLength={16} error={ieeeError} placeholder="00124B0012345678" />
          )}
          {kindChange && was && mode && radio.in_use_by ? (
            <Banner tone="danger" icon={TriangleExclamationPoint} title={t('radio.warnKindTitle', { app: appTitle(radio.in_use_by) })}>
              {t('radio.warnKind', { app: appTitle(radio.in_use_by), old: t(`radio.protocol.${kind(was)}`), new: t(`radio.protocol.${kind(mode)}`) })}
            </Banner>
          ) : (
            <Banner tone="warn" icon={TriangleExclamationPoint} title={t('radio.warnTitle')}>
              {!radio.in_use_by ? t('radio.warnFree') : was ? t('radio.warnInUse', { app: appTitle(radio.in_use_by) }) : t('radio.warnInUseUnknown', { app: appTitle(radio.in_use_by) })}
            </Banner>
          )}
        </>
      )}
    </Dialog>
  );
}

function RestartDialog({ radio, onClose }: { radio: Radio | null; onClose: () => void }) {
  const [starting, setStarting] = useState(false);
  if (!radio) return <Dialog open={false} onClose={onClose} title="" />;
  const restart = async () => {
    setStarting(true);
    await startOperation(() => api.post('/radios/{index}/reset', { path: { index: radio.index } }));
    setStarting(false);
    onClose();
  };
  return (
    <Dialog
      open={!!radio}
      onClose={onClose}
      title={t('radio.restartTitle', { chip: radio.chip })}
      footer={
        <>
          <Button onClick={onClose}>{t('common.cancel')}</Button>
          <Button variant="primary" icon={RotateCw} busy={starting} onClick={() => void restart()}>
            {t('radio.restart')}
          </Button>
        </>
      }
    >
      <p>{t('radio.restartText')}</p>
      {radio.in_use_by && <p class={c.note}>{t('radio.restartInUse', { app: appTitle(radio.in_use_by) })}</p>}
    </Dialog>
  );
}

export default function Radios() {
  const r = useLive('radios');
  const [flashing, setFlashing] = useState<Radio | null>(null);
  const [restarting, setRestarting] = useState<Radio | null>(null);
  return (
    <Page title={t('nav.radios')} subtitle={t('nav.radiosDesc')}>
      {!r ? (
        <Loading lines={6} />
      ) : (
        <div class={c.grid}>
          {r.radios.map((radio) => (
            <RadioCard key={radio.index} radio={radio} onFlash={() => setFlashing(radio)} onRestart={() => setRestarting(radio)} />
          ))}
        </div>
      )}
      <FlashDialog radio={flashing} onClose={() => setFlashing(null)} />
      <RestartDialog radio={restarting} onClose={() => setRestarting(null)} />
    </Page>
  );
}

function RadioCard({ radio, onFlash, onRestart }: { radio: Radio; onFlash: () => void; onRestart: () => void }) {
  const op = latestOperation(['radio_flash', 'radio_reset'], String(radio.index));
  const busy = op?.state === 'running';
  const finishing = useStillFinishing(op);
  return (
    <Card
      title={radio.chip}
      icon={RadioIcon}
      action={radio.in_use_by ? <Dot tone="ok" label={t('radio.usedBy', { app: appTitle(radio.in_use_by) })} /> : <Dot tone="neutral" label={t('radio.free')} />}
      footer={
        <>
          <Button variant="primary" icon={Zap} disabled={busy} onClick={onFlash}>
            {t('radio.update')}
          </Button>
          <Button icon={RotateCw} disabled={busy} onClick={onRestart}>
            {t('radio.restart')}
          </Button>
        </>
      }
    >
      <Facts
        items={[
          [t('radio.slot'), String(radio.index)],
          [t('radio.protocols'), radio.protocols.map((p) => t(`radio.protocol.${p}`)).join(', ')],
          [t('radio.currentMode'), radio.firmware?.mode ? t(`radio.mode.${radio.firmware.mode}`) : t('radio.unknownFirmware')],
          [t('radio.version'), radio.firmware?.version && <span class="num">{radio.firmware.version}</span>],
          [t('radio.ieee'), advanced.value && radio.firmware?.ieee && <span class="mono">{radio.firmware.ieee}</span>],
          [t('radio.port'), advanced.value && <span class="mono">{radio.port}</span>],
          [t('radio.vendor'), advanced.value && <span class={c.inline}><Cpu size={14} aria-hidden="true" />{radio.vendor === 'ti' ? 'Texas Instruments' : 'Silicon Labs'}</span>],
          [t('radio.key'), advanced.value && <span class="mono">{radio.key}</span>],
        ]}
      />
      {busy && op && <ProgressBar value={op.progress} label={op.kind === 'radio_reset' ? t('op.radio_reset.running') : t('radio.flashing', { version: '' })} />}
      {finishing && <p class={c.note}>{t('radio.stillFinishing')}</p>}
    </Card>
  );
}
