// The community apps: the list is on GitHub and is loaded only when its tab is open (D65).
import { useMemo, useState } from 'preact/hooks';
import { Download, ExternalLink, PackageSearch, RefreshCw, ShieldAlert, Star, Users } from 'lucide-preact';
import type { LucideIcon } from 'lucide-preact';
import type { AppDetail, AppSummary } from '../../api/types';
import { lang, t, tx } from '../../text/i18n';
import type { Key } from '../../text/i18n';
import { compare, list as listText, num, relative } from '../../text/format';
import { confirm } from '../../state/confirm';
import { useGet } from '../../state/get';
import { useLive } from '../../state/store';
import { hubTime, useNow } from '../../state/system';
import { Button, LinkButton } from '../../kit/Button';
import { appTitle } from '../../kit/Bits';
import { Banner, EmptyState, Skeleton } from '../../kit/Feedback';
import { SelectField } from '../../kit/Field';
import { AppTile, install } from './Store';
import c from '../common.module.css';
import s from './Apps.module.css';

const LIST_PAGE = 'https://github.com/smlight-smhub/smhub-community-apps';
/** The fixed words of the list. Their names are sorted in the user's language, `tools` comes last. */
const CATEGORIES = [
  'radio', 'automation', 'energy', 'network', 'media', 'climate', 'lighting', 'security', 'monitoring', 'notifications', 'dashboards', 'bridges', 'backup', 'hardware', 'tools',
] as const;
const SORTS = ['downloads', 'stars', 'updated', 'name'] as const;
/** Tiles shown at first, and added by each "Show more". */
const STEP = 60;

type Sort = (typeof SORTS)[number];

const PARTS: Record<string, Key> = {
  ambient_light: 'esphome.light',
  audio: 'nav.audio',
  bluetooth: 'esphome.bluetooth',
  buzzer: 'nav.buzzer',
  ir: 'nav.infrared',
  lte: 'nav.lte',
  poe: 'sys.module.poe',
  wifi: 'nav.wifi',
  zwave: 'radio.protocol.zwave',
};
/** Names that are the same in every language. */
const NAMES: Record<string, string> = {
  sd_slot: 'microSD',
  silabs_radio: 'Silicon Labs',
  ti_radio: 'Texas Instruments',
  essential: 'SMHUB Essential',
  premium: 'SMHUB Premium',
  nano: 'SMHUB Nano',
  nanomr: 'SMHUB Nano MR',
};

/** Why an app cannot be installed on this hub, a line for each reason. */
export function Needs({ app: a }: { app: AppSummary }) {
  const parts = (a.community?.needs ?? []).map(({ kind, value }) => {
    switch (kind) {
      case 'os':
        return t('apps.needsOs', { version: value });
      case 'hub':
        return t('apps.needs.hub', { version: value });
      case 'board':
        return t('apps.needs.board', { version: value });
      case 'board_newest':
        return t('apps.needs.boardNewest', { version: value });
      case 'os_newest':
      case 'hub_newest':
        return t('apps.needs.newest', { version: value });
      case 'model':
        return t('apps.needs.model', { models: listText(value.split(', ').map((m) => NAMES[m] ?? m), 'disjunction') });
      case 'not_model':
        return t('apps.needs.notModel');
      case 'feature':
        return t('apps.needs.part', { part: PARTS[value] ? t(PARTS[value]) : (NAMES[value] ?? value) });
      default:
        return t('apps.needs.other');
    }
  });
  const lines = parts.length ? [...new Set(parts)] : [t('apps.needsOs', { version: a.required_os ?? '' })];
  return (
    <>
      {lines.map((l) => (
        <span key={l} class={s.need}>
          {l}
        </span>
      ))}
    </>
  );
}

/** Pointed out because it is the exception: such an app may do everything, all the time. */
function RootTag() {
  return (
    <span class={`${c.tag} ${c.tagWarn}`} title={t('apps.rootText')}>
      <ShieldAlert size={12} aria-hidden="true" />
      {t('apps.root')}
    </span>
  );
}

/** Installing a community app is asked about each time. */
export async function installCommunity(a: AppSummary) {
  const { name } = a;
  const ok = await confirm({
    title: t('apps.communityInstall', { app: appTitle(name) }),
    body: (
      <>
        <p>{t('apps.communityTitle')}</p>
        <p>{t('apps.communityNote')}</p>
        {a.community?.runs_as === 'root' && (
          <p>
            <RootTag /> {t('apps.rootText')}
          </p>
        )}
      </>
    ),
    confirm: t('apps.install'),
  });
  if (ok) await install(name);
}

/** Marks an app of the community wherever it stands among others. */
export function CommunityTag() {
  return (
    <span class={`${c.tag} ${c.tagInfo} ${s.community}`}>
      <Users size={12} aria-hidden="true" />
      {t('apps.community')}
    </span>
  );
}

/** The warning above the list, and on the page of each community app with the link to its own repository. */
export function CommunityBanner({ href = LIST_PAGE, root }: { href?: string; root?: boolean }) {
  return (
    <Banner
      tone="warn"
      title={t('apps.communityTitle')}
      action={
        <LinkButton size="sm" href={href} external icon={ExternalLink}>
          {t('apps.onGithub')}
        </LinkButton>
      }
    >
      {t('apps.communityNote')}
      {root && (
        <p class={s.root}>
          <RootTag /> {t('apps.rootText')}
        </p>
      )}
    </Banner>
  );
}

/** An app that was taken off the list for a reason its users must know. */
export function WithdrawnBanner({ app }: { app: AppDetail }) {
  const w = app.community?.withdrawn;
  if (!app.installed || !w) return null;
  return (
    <Banner tone="danger" title={t('apps.withdrawnTitle')}>
      <p>{w.reason}</p>
      {w.harmful && <p>{t('apps.withdrawnStopped')}</p>}
    </Banner>
  );
}

export function categoryText(category: string | null | undefined): string | null {
  return category ? tx(`apps.category.${category}`, category) : null;
}

/** "anna [3 apps]": the author with the number of apps in the list. */
function authorText(author: string, count: number): string {
  return `${author} [${t('apps.count', { count })}]`;
}

/** The author, and what GitHub counts, under a tile's text. The rest is on the app's page. */
function Counts({ a, now, by, onAuthor }: { a: AppSummary; now: number; by: number; onAuthor: () => void }) {
  const m = a.community;
  if (!m) return null;
  const counts: ['apps.downloads' | 'apps.stars', number, LucideIcon][] = [
    ['apps.downloads', m.downloads, Download],
    ['apps.stars', m.stars, Star],
  ];
  return (
    <div class={s.counts}>
      <button type="button" class={s.author} onClick={onAuthor}>
        {authorText(m.author, by)}
      </button>
      {m.runs_as === 'root' && <RootTag />}
      {counts.map(([key, count, I]) => (
        <span key={key} title={t(key, { count })}>
          <I size={14} aria-hidden="true" />
          <span class="num" aria-hidden="true">
            {num(count)}
          </span>
          <span class="visually-hidden">{t(key, { count })}</span>
        </span>
      ))}
      {m.updated && <span>{relative(m.updated, hubTime(now))}</span>}
    </div>
  );
}

export function CommunityTab({ q }: { q: string }) {
  const { data, error, loading, reload } = useGet('/community-apps', { query: { lang: lang.value } });
  const installed = useLive('apps')?.apps;
  const now = useNow('minute');
  const [category, setCategory] = useState('');
  const [author, setAuthor] = useState('');
  const [sort, setSort] = useState<Sort>('downloads');
  const [shown, setShown] = useState(STEP);

  const apps = useMemo(() => {
    const needle = q.trim().toLocaleLowerCase();
    const by: Record<Sort, (a: AppSummary, b: AppSummary) => number> = {
      downloads: (a, b) => (b.community?.downloads ?? 0) - (a.community?.downloads ?? 0),
      stars: (a, b) => (b.community?.stars ?? 0) - (a.community?.stars ?? 0),
      updated: (a, b) => (b.community?.updated ?? '').localeCompare(a.community?.updated ?? ''),
      name: () => 0,
    };
    return (data?.apps ?? [])
      .filter((a) => !category || a.community?.category === category)
      .filter((a) => !author || a.community?.author === author)
      .filter((a) => !needle || `${a.name} ${a.description ?? ''} ${a.community?.author ?? ''}`.toLocaleLowerCase().includes(needle))
      .map((a) => {
        // whether it is installed, and how it runs, comes from the live list
        if (!installed) return a;
        const here = installed.find((x) => x.name === a.name);
        if (here) return { ...a, ...here, description: a.description, icon: here.icon ?? a.icon, community: a.community };
        return { ...a, installed: false, installed_version: null, update_available: false, state: null, web: null };
      })
      .sort((a, b) => by[sort](a, b) || compare(a.name, b.name));
  }, [data, installed, q, category, author, sort]);

  const used = new Set((data?.apps ?? []).map((a) => a.community?.category));
  const authors = useMemo(() => {
    const n = new Map<string, number>();
    for (const { community } of data?.apps ?? []) if (community) n.set(community.author, (n.get(community.author) ?? 0) + 1);
    return n;
  }, [data]);
  return (
    <>
      <CommunityBanner />
      {error && !data ? (
        <Banner
          tone="danger"
          title={t('error.loadFailed')}
          action={
            <Button size="sm" icon={RefreshCw} busy={loading} onClick={() => void reload()}>
              {t('common.retry')}
            </Button>
          }
        >
          {t('apps.communityOffline')}
        </Banner>
      ) : !data ? (
        <Skeleton lines={6} />
      ) : !data.apps.length ? (
        <EmptyState icon={PackageSearch} title={t('apps.noneAvailable')}>
          {t('apps.communityEmpty')}
        </EmptyState>
      ) : (
        <>
          <div class={s.filters}>
            <SelectField
              label={t('apps.category')}
              value={category}
              onValue={setCategory}
              options={[
                { value: '', label: t('apps.categoryAll') },
                ...CATEGORIES.filter((x) => used.has(x))
                  .map((x) => ({ value: x as string, label: t(`apps.category.${x}`) }))
                  .sort((a, b) => Number(a.value === 'tools') - Number(b.value === 'tools') || compare(a.label, b.label)),
              ]}
            />
            <SelectField
              label={t('apps.author')}
              value={author}
              onValue={setAuthor}
              options={[{ value: '', label: t('services.all') }, ...[...authors].sort(([a], [b]) => compare(a, b)).map(([name, n]) => ({ value: name, label: authorText(name, n) }))]}
            />
            <SelectField label={t('apps.sort')} value={sort} onValue={setSort} options={SORTS.map((x) => ({ value: x, label: t(`apps.sort.${x}`) }))} />
          </div>
          {apps.length ? (
            <ul class={s.tiles}>
              {apps.slice(0, shown).map((a) => (
                <AppTile key={a.name} a={a} onInstall={() => void installCommunity(a)} extra={<Counts a={a} now={now} by={authors.get(a.community?.author ?? '') ?? 1} onAuthor={() => setAuthor(a.community?.author ?? '')} />} />
              ))}
            </ul>
          ) : (
            <EmptyState icon={PackageSearch} title={t('apps.noMatch')}>
              {t('apps.noMatchText')}
            </EmptyState>
          )}
          {apps.length > shown && (
            <div class={c.toolbar}>
              <Button onClick={() => setShown(shown + STEP)}>{t('apps.more', { count: Math.min(STEP, apps.length - shown) })}</Button>
            </div>
          )}
        </>
      )}
    </>
  );
}
