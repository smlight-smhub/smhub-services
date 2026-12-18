// An app's own web page inside the hub's frame. The iframe points at the
// app's port on this host, so it never shares the hub's origin (D43). While
// the app starts, a friendly state is shown instead of a broken page.
import { useEffect, useRef, useState } from 'preact/hooks';
import { useParams } from 'wouter-preact';
import { ExternalLink, Info, Play, RotateCw, ScrollText } from 'lucide-preact';
import { api } from '../../api/client';
import { t } from '../../text/i18n';
import { appCommand, appWebUrl } from '../../state/apps';
import { effectivePrefs } from '../../state/prefs';
import { useLive } from '../../state/store';
import { AppIcon, appTitle } from '../../kit/Bits';
import { Button, IconButton, LinkButton } from '../../kit/Button';
import { EmptyState, Spinner } from '../../kit/Feedback';
import { useDocumentTitle, useHeadingFocus } from '../../kit/Page';
import s from './Apps.module.css';

const WAIT_MS = 120_000;
/** How often to ask whether the started app answers yet, and for how long before the frame shows anyway. */
const LISTEN_EVERY_MS = 2_000;
const LISTEN_MAX_MS = 60_000;

/**
 * Apps that follow the hub's light and dark theme: the key in their own localStorage and its two
 * values. They handle 1.x's `smhub:setLocalStorage` message; the format is 1.x's, unchanged.
 */
const APP_THEME: Record<string, { key: string; dark: string; light: string }> = {
  zigbee2mqtt: { key: 'theme', dark: JSON.stringify('forest'), light: JSON.stringify('default') },
  zwavejsui: { key: 'colorScheme', dark: 'dark', light: 'light' },
};

const DARK = '(prefers-color-scheme: dark)';

/** Whether the hub's page is dark now: the user's choice, or the system's on "automatic". */
function useDark(): boolean {
  const choice = effectivePrefs.value.theme;
  const [system, setSystem] = useState(() => matchMedia(DARK).matches);
  useEffect(() => {
    const m = matchMedia(DARK);
    const on = () => setSystem(m.matches);
    m.addEventListener('change', on);
    return () => m.removeEventListener('change', on);
  }, []);
  return choice === 'dark' || (choice !== 'light' && system);
}

export default function AppFrame() {
  const { name } = useParams<{ name: string }>();
  const apps = useLive('apps');
  const a = apps?.apps.find((x) => x.name === name);
  const title = appTitle(name);
  const [loaded, setLoaded] = useState(false);
  const [waitedOut, setWaitedOut] = useState(false);
  const [busy, setBusy] = useState(false);
  const [frameKey, setFrameKey] = useState(0);
  const h1 = useRef<HTMLHeadingElement>(null);
  const frame = useRef<HTMLIFrameElement>(null);
  const dark = useDark();
  useDocumentTitle(title);
  useHeadingFocus(h1);

  const running = !!a && (!a.is_service || a.state === 'started');
  const starting = a?.state === 'starting';
  useEffect(() => {
    setLoaded(false);
    setWaitedOut(false);
    if (running) return;
    const id = setTimeout(() => setWaitedOut(true), WAIT_MS);
    return () => clearTimeout(id);
  }, [running, name]);

  const url = a ? appWebUrl(a) : null;
  const blocked = location.protocol === 'https:' && !!a?.web && !a.web.https_port;

  // Right after a start the service is up before its web page: the browser would show "refused
  // to connect". Ask the hub every 2 s until the app's port answers; after 60 s show it anyway.
  const [answering, setAnswering] = useState(false);
  const watch = running && !!url && !blocked;
  useEffect(() => {
    setAnswering(false);
    if (!watch) return;
    let stop = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const until = Date.now() + LISTEN_MAX_MS;
    const ask = async () => {
      let ok = false;
      try {
        const d = await api.get('/apps/{name}', { path: { name } });
        ok = d.listening !== false;
      } catch {
        ok = false;
      }
      if (stop) return;
      if (ok || Date.now() >= until) setAnswering(true);
      else timer = setTimeout(() => void ask(), LISTEN_EVERY_MS);
    };
    void ask();
    return () => {
      stop = true;
      clearTimeout(timer);
    };
  }, [watch, name]);
  const ready = watch && answering;

  // Tell the app the hub's theme when its page has loaded and whenever the theme changes; only
  // to the frame's own origin.
  const postTheme = () => {
    const map = APP_THEME[name];
    const win = frame.current?.contentWindow;
    if (!map || !win || !url) return;
    try {
      win.postMessage({ type: 'smhub:setLocalStorage', key: map.key, value: dark ? map.dark : map.light }, new URL(url).origin);
    } catch {
      /* not a valid address: nothing to tell */
    }
  };
  useEffect(() => {
    if (loaded) postTheme();
  }, [dark]);

  let overlay = null;
  if (!apps) overlay = <Spinner label={t('common.loading')} />;
  else if (!a || !a.installed)
    overlay = (
      <EmptyState title={t('frame.notInstalled', { app: title })} action={<LinkButton href={`/apps/${name}`}>{t('frame.toStore')}</LinkButton>}>
        {t('frame.notInstalledText')}
      </EmptyState>
    );
  else if (!url)
    overlay = (
      <EmptyState title={t('frame.noWeb', { app: title })} action={<LinkButton href={`/apps/${name}`}>{t('frame.appPage')}</LinkButton>} />
    );
  else if (blocked)
    overlay = (
      <EmptyState
        icon={Info}
        title={t('frame.httpsTitle')}
        action={
          <LinkButton href={url} external variant="primary" icon={ExternalLink}>
            {t('frame.newTab')}
          </LinkButton>
        }
      >
        {t('frame.httpsText', { app: title })}
      </EmptyState>
    );
  else if (!running)
    overlay = (
      <div class={s.frameMessage}>
        <AppIcon name={name} src={a.icon} size={64} />
        {(starting || a.state === 'stopping') && !waitedOut ? (
          <>
            <Spinner />
            <p role="status">{starting ? t('frame.starting', { app: title }) : t('state.stoppingNamed', { name: title })}</p>
          </>
        ) : (
          <>
            <p role="status">
              <strong>{waitedOut ? t('frame.slow', { app: title }) : t('frame.stopped', { app: title })}</strong>
            </p>
            <div class={s.tileActions}>
              <Button
                variant="primary"
                icon={Play}
                busy={busy}
                onClick={async () => {
                  setBusy(true);
                  await appCommand(name, 'start');
                  setBusy(false);
                }}
              >
                {t('apps.start')}
              </Button>
              <LinkButton href={`/apps/${name}?tab=log`} icon={ScrollText}>
                {t('frame.showLog')}
              </LinkButton>
            </div>
          </>
        )}
      </div>
    );

  return (
    <div class={s.frameShell}>
      <div class={s.frameBar}>
        <h1 ref={h1} tabIndex={-1} class={s.frameTitle}>
          {title}
        </h1>
        {url && running && <IconButton icon={RotateCw} label={t('frame.reload')} size="sm" onClick={() => setFrameKey((k) => k + 1)} />}
        <LinkButton href={`/apps/${name}`} size="sm" variant="ghost" icon={Info} label={t('frame.appPage')} />
        {url && <LinkButton href={url} external size="sm" variant="ghost" icon={ExternalLink} label={t('frame.newTab')} />}
      </div>
      <div class={s.frameWrap}>
        {ready && (
          <iframe
            key={frameKey}
            ref={frame}
            class={s.frame}
            src={url}
            title={t('frame.title', { app: title })}
            referrerpolicy="no-referrer"
            allow="clipboard-read; clipboard-write; fullscreen"
            onLoad={() => {
              setLoaded(true);
              postTheme();
            }}
          />
        )}
        {(overlay || (running && !loaded)) && (
          <div class={s.frameOverlay}>
            {overlay ?? (
              <div class={s.frameMessage}>
                <AppIcon name={name} src={a?.icon} size={64} />
                <Spinner />
                <p role="status">{ready ? t('frame.opening', { app: title }) : t('frame.waiting', { app: title })}</p>
              </div>
            )}
          </div>
        )}
      </div>
    </div>
  );
}
