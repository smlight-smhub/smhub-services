// Speaker: the 3.5 mm socket of the full-size SMHUB (docs/peripherals.md). Volume, mute and a
// test sound; the hub's sounds and which events play where.
import { BellRing, Play, Speaker as SpeakerIcon, Square, Volume2 } from 'lucide-preact';
import type { Audio as AudioState, HardwareSettings } from '../../api/types';
import { t } from '../../text/i18n';
import { percent } from '../../text/format';
import { playOnSpeaker, stopSpeaker } from '../../state/hardware';
import { advanced } from '../../state/prefs';
import { useLive } from '../../state/store';
import { Button, LinkButton } from '../../kit/Button';
import { Banner, EmptyState, ErrorState, Loading } from '../../kit/Feedback';
import { Switch } from '../../kit/Field';
import { Page, Rows, Section } from '../../kit/Page';
import { Slider } from '../../kit/Slider';
import { Status } from '../../kit/Status';
import { ActivityList, EventSounds, NowPlaying, SoundButtons, useHardware, type Patch } from './hardware-parts';
import s from './Hardware.module.css';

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
          <ActivityList hw={hw} kinds={['speaker']} />
        </>
      )}
    </Page>
  );
}
