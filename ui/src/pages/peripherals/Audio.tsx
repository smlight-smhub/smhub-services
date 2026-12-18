// Speaker and microphone: the 3.5 mm socket of the full-size SMHUB (docs/peripherals.md). Volume,
// mute and a test sound; the hub's sounds and which events play where; the microphone's
// gain, its live level and a short test recording. The microphone is on only while this page asks
// for it, and what it hears never leaves the hub: the recording plays on the hub's speaker.
import { useEffect, useRef } from 'preact/hooks';
import { AudioLines, BellRing, CircleDot, Mic, MicOff, Play, Speaker as SpeakerIcon, Square, Trash, Volume2 } from 'lucide-preact';
import type { Audio as AudioState, HardwareSettings } from '../../api/types';
import { t } from '../../text/i18n';
import { decibels, percent, seconds } from '../../text/format';
import { forgetRecording, playOnSpeaker, playRecording, recordMic, setMic, stopSpeaker } from '../../state/hardware';
import { advanced } from '../../state/prefs';
import { useLive } from '../../state/store';
import { Button, IconButton, LinkButton } from '../../kit/Button';
import { Banner, EmptyState, ErrorState, Loading, Meter, ProgressBar } from '../../kit/Feedback';
import { Switch } from '../../kit/Field';
import { Actions, Page, Rows, Section } from '../../kit/Page';
import { Slider } from '../../kit/Slider';
import { Status } from '../../kit/Status';
import { ActivityList, EventSounds, NowPlaying, SoundButtons, useHardware, type Patch } from './hardware-parts';
import c from '../common.module.css';
import s from './Hardware.module.css';

/** The bar's quiet end; its other end, 0 dB, is the most the input takes. */
const QUIET_DB = -60;

function Speaker({ audio, settings, patch }: { audio: AudioState; settings: HardwareSettings; patch: Patch }) {
  const a = settings.audio;
  return (
    <Section
      id="speaker"
      title={t('audio.speaker')}
      icon={Volume2}
      description={t('audio.speakerDesc')}
      actions={
        audio.playing && (
          <Button size="sm" icon={Square} onClick={() => void stopSpeaker()}>
            {t('hw.stop')}
          </Button>
        )
      }
    >
      <p aria-live="polite">{audio.playing ? <NowPlaying playing={audio.playing} waiting={audio.queue.length} /> : <Status tone="neutral" size="sm">{t('audio.idle')}</Status>}</p>
      <Slider
        label={t('audio.volume')}
        value={a.volume}
        min={1}
        max={100}
        format={percent}
        onValue={(v) => patch({ audio: { volume: v } })}
      />
      <Rows>
        <Switch label={t('audio.mute')} description={t('audio.muteDesc')} checked={a.mute} onChange={(v) => patch({ audio: { mute: v } })} />
      </Rows>
      <div class={s.test}>
        <Button icon={Play} onClick={() => void playOnSpeaker({ sound: 'chime' })}>
          {t('audio.test')}
        </Button>
        {audio.right_only && <p class="muted">{t('audio.wiring')}</p>}
      </div>
    </Section>
  );
}

function Microphone({ audio, settings, patch }: { audio: AudioState; settings: HardwareSettings; patch: Patch }) {
  const m = audio.mic;
  const recording = m.recorded_ms !== null;
  // leaving the page turns off a microphone that this page turned on
  const mine = useRef(false);
  useEffect(
    () => () => {
      if (mine.current) void setMic(false);
    },
    [],
  );
  useEffect(() => {
    if (!m.on) mine.current = false;
  }, [m.on]);
  const turn = (on: boolean) => {
    mine.current = on;
    void setMic(on);
  };
  const record = () => {
    mine.current = true;
    void recordMic();
  };
  const level = m.level_db;
  const loud = level !== null && level >= -1;
  return (
    <Section
      id="microphone"
      title={t('audio.mic')}
      icon={Mic}
      description={t('audio.micDesc')}
      actions={
        m.on ? (
          <Status tone="warn" size="sm" icon={Mic}>
            {t('audio.micOn')}
          </Status>
        ) : (
          <Status tone="neutral" size="sm" icon={MicOff}>
            {t('audio.micOff')}
          </Status>
        )
      }
    >
      <Slider
        label={t('audio.gain')}
        value={settings.audio.mic_gain}
        min={0}
        max={48}
        step={2}
        format={(v) => decibels(v, true)}
        onValue={(v) => patch({ audio: { mic_gain: v } })}
      />
      <p class="muted">{t('audio.gainHint')}</p>
      {m.on && (
        <div class={s.level}>
          <span class={s.levelHead}>
            <span>{t('audio.level')}</span>
            <span class="num muted">{level === null ? '–' : decibels(level)}</span>
          </span>
          <Meter value={level === null ? 0 : ((level - QUIET_DB) / -QUIET_DB) * 100} label={t('audio.level')} valueText={level === null ? '–' : decibels(level)} />
          <p class="muted" role={loud ? 'alert' : undefined}>
            {loud ? t('audio.tooLoud') : recording ? t('audio.speakNow') : t('audio.offByItself')}
          </p>
        </div>
      )}
      {recording && <ProgressBar value={((m.recorded_ms ?? 0) / audio.record_ms) * 100} label={t('audio.recording')} />}
      {audio.recording && (
        <ul class={c.list}>
          <li class={c.item}>
            <div class={c.itemMain}>
              <span class={c.itemTitle}>{t('audio.recordingName')}</span>
              <span class={c.itemMeta}>{t('audio.kept')}</span>
            </div>
            <span class={c.itemActions}>
              <Button size="sm" icon={Play} variant="primary" onClick={() => void playRecording()}>
                {t('audio.playRecording')}
              </Button>
              <IconButton icon={Trash} label={t('audio.forget')} onClick={() => void forgetRecording()} />
            </span>
          </li>
        </ul>
      )}
      <Actions>
        {m.on ? (
          <Button icon={MicOff} onClick={() => turn(false)}>
            {t('audio.hideLevel')}
          </Button>
        ) : (
          <Button icon={AudioLines} onClick={() => turn(true)}>
            {t('audio.showLevel')}
          </Button>
        )}
        <Button icon={CircleDot} variant={audio.recording ? 'secondary' : 'primary'} busy={recording} onClick={record}>
          {recording ? t('audio.recording') : t('audio.record', { time: seconds(audio.record_ms / 1000) })}
        </Button>
      </Actions>
    </Section>
  );
}

export default function Audio() {
  const audio = useLive('audio');
  const { hw, set, settings, errors, patch } = useHardware();
  return (
    <Page title={t('nav.audio')} back={{ href: '/peripherals', label: t('nav.peripherals') }} subtitle={t('nav.audioDesc')} narrow>
      {set.error && !settings ? (
        <ErrorState error={set.error} retry={set.reload} />
      ) : !hw || !settings || !audio ? (
        <Loading lines={8} />
      ) : !audio.available ? (
        <EmptyState icon={SpeakerIcon} title={t('audio.noDriver')} action={<LinkButton href="/updates">{t('nav.updates')}</LinkButton>}>
          {t('audio.noDriverText')}
        </EmptyState>
      ) : (
        <>
          {audio.error && (
            <Banner tone="warn" title={t('audio.failed')}>
              {t('audio.failedText')}
              {advanced.value ? ` (${audio.error})` : ''}
            </Banner>
          )}
          {Object.values(errors.value)[0] && <Banner tone="danger">{Object.values(errors.value)[0]}</Banner>}
          <Speaker audio={audio} settings={settings} patch={patch} />
          <Section id="sounds" title={t('hw.sounds')} icon={BellRing} description={t('audio.soundsDesc')}>
            <SoundButtons hw={hw} settings={settings} play={playOnSpeaker} />
          </Section>
          <EventSounds settings={settings} patch={patch} speaker />
          <Microphone audio={audio} settings={settings} patch={patch} />
          <ActivityList hw={hw} kinds={['speaker', 'mic']} />
        </>
      )}
    </Page>
  );
}
