// Wi-Fi hotspot (D61): the hub's own Wi-Fi network for phones and laptops,
// on the one radio the Wi-Fi has. Shown only when System.features.hotspot.
import { useLayoutEffect, useState } from 'preact/hooks';
import { Pencil, RadioTower } from 'lucide-preact';
import { api } from '../../api/client';
import type { Hotspot, HotspotPatch, Wifi } from '../../api/types';
import { t } from '../../text/i18n';
import { confirm, type ConfirmOptions } from '../../state/confirm';
import { save, useFieldErrors } from '../../state/save';
import { live } from '../../state/store';
import { Button } from '../../kit/Button';
import { CopyValue } from '../../kit/Bits';
import { Dialog } from '../../kit/Dialog';
import { Banner } from '../../kit/Feedback';
import { Switch, TextField } from '../../kit/Field';
import { Facts, Section } from '../../kit/Page';
import { Status } from '../../kit/Status';

/** The address in the browser's address bar, without IPv6 brackets. */
const pageHost = () => location.hostname.replace(/^\[|\]$/g, '');

/** The hub's checks (api/openapi.yaml, HotspotPatch), before anything is sent. */
function checkSsid(s: string) {
  return !s.trim() || new TextEncoder().encode(s).length > 32 || s.trim() !== s || /\p{Cc}/u.test(s) ? t('hotspot.ssidRule') : undefined;
}
function checkPassword(p: string) {
  return p.length < 8 || p.length > 63 || !/^[\x20-\x7e]*$/.test(p) || p.trim() !== p ? t('hotspot.passwordRule') : undefined;
}

function HotspotDialog({ open, hs, onClose }: { open: boolean; hs: Hotspot; onClose: () => void }) {
  const [ssid, setSsid] = useState(hs.ssid);
  const [password, setPassword] = useState(hs.password ?? '');
  const [busy, setBusy] = useState(false);
  const errors = useFieldErrors();
  // before the dialog can take any input (see the connect dialog on the Wi-Fi page)
  useLayoutEffect(() => {
    if (!open) return;
    setSsid(hs.ssid);
    setPassword(hs.password ?? '');
    errors.value = {};
    // eslint-disable-next-line react-hooks/exhaustive-deps -- filled when it opens, not on every live change
  }, [open]);
  // no password yet: an empty field lets the hub make one
  const local = { ssid: checkSsid(ssid), password: password || hs.password ? checkPassword(password) : undefined };
  const bad = !!(local.ssid || local.password);
  const submit = async () => {
    if (bad) return;
    const body: HotspotPatch = {};
    if (ssid !== hs.ssid) body.ssid = ssid;
    if (password && password !== hs.password) body.password = password;
    if (!body.ssid && !body.password) return onClose();
    setBusy(true);
    const ok = await save<Wifi>({ target: live('wifi'), send: () => api.patch('/wifi', { body: { hotspot: body } }), errors, success: t('common.saved') });
    setBusy(false);
    if (ok) onClose();
  };
  return (
    <Dialog
      open={open}
      onClose={onClose}
      title={t('hotspot.changeTitle')}
      onSubmit={submit}
      footer={
        <>
          <Button onClick={onClose}>{t('common.cancel')}</Button>
          <Button type="submit" variant="primary" busy={busy} disabled={bad}>
            {t('common.save')}
          </Button>
        </>
      }
    >
      {hs.active && <Banner tone="info">{t('hotspot.rejoin')}</Banner>}
      <TextField label={t('hotspot.ssid')} value={ssid} onValue={setSsid} required error={local.ssid ?? errors.value.ssid} autoComplete="off" autoFocus />
      <TextField
        label={t('hotspot.password')}
        value={password}
        onValue={setPassword}
        mono
        maxLength={63}
        autoComplete="off"
        required={!!hs.password}
        hint={local.password ? undefined : hs.password ? t('hotspot.passwordRule') : t('hotspot.passwordNew')}
        error={local.password ?? errors.value.password}
      />
    </Dialog>
  );
}

export function HotspotSection({ w }: { w: Wifi }) {
  const hs = w.hotspot;
  const [busy, setBusy] = useState(false);
  const [editing, setEditing] = useState(false);
  // the page came over the Wi-Fi connection the hotspot would end: the hub refuses (D61)
  const overWifi = !hs.enabled && !!w.current?.addresses?.some((a) => a.split('/')[0] === pageHost());
  const overHotspot = !!hs.address && hs.address === pageHost();

  // the switch has moved under the question: a "no" draws it again from the hub's state
  const [drawn, setDrawn] = useState(0);
  const ask = async (o: ConfirmOptions) => {
    const ok = await confirm(o);
    if (!ok) setDrawn((n) => n + 1);
    return ok;
  };

  const toggle = async (enabled: boolean): Promise<void> => {
    if (enabled && w.current && !(await ask({ title: t('hotspot.onTitle'), body: t('hotspot.onBody', { ssid: w.current.ssid }), confirm: t('hotspot.turnOn') }))) return;
    if (!enabled && overHotspot && !(await ask({ title: t('hotspot.offTitle'), body: t('hotspot.offBody'), confirm: t('hotspot.turnOff'), tone: 'danger' }))) return;
    setBusy(true);
    await save<Wifi>({
      target: live('wifi'),
      optimistic: (x) => ({ ...x, hotspot: { ...x.hotspot, enabled } }),
      send: () => api.patch('/wifi', { body: { hotspot: { enabled } } }),
      success: enabled ? t('hotspot.turnedOn') : t('hotspot.turnedOff'),
      undo: () => toggle(!enabled),
    });
    setBusy(false);
  };

  const status = busy ? (
    <Status tone="busy">{t('common.working')}</Status>
  ) : hs.active ? (
    <Status tone="ok">{t('state.started')}</Status>
  ) : hs.enabled ? (
    <Status tone="warn">{t('state.inactive')}</Status>
  ) : (
    <Status tone="neutral">{t('wifi.off')}</Status>
  );

  return (
    <Section title={t('hotspot.title')} icon={RadioTower} actions={status} id="hotspot">
      <Switch
        key={drawn}
        label={t('hotspot.switch')}
        description={overWifi ? t('hotspot.overWifi') : t('hotspot.desc')}
        checked={hs.enabled}
        disabled={overWifi || busy}
        busy={busy}
        onChange={(v) => void toggle(v)}
      />
      <Facts
        items={[
          [t('hotspot.ssid'), <CopyValue value={hs.ssid} label={t('common.copy')} />],
          [t('hotspot.password'), hs.password ? <CopyValue value={hs.password} label={t('common.copy')} /> : <span class="muted">{t('hotspot.passwordLater')}</span>],
          [t('hotspot.address'), hs.address && <CopyValue value={`http://${hs.address}/`} label={t('common.copy')} />],
        ]}
      />
      <div>
        <Button icon={Pencil} onClick={() => setEditing(true)}>
          {t('hotspot.change')}
        </Button>
      </div>
      <HotspotDialog open={editing} hs={hs} onClose={() => setEditing(false)} />
    </Section>
  );
}
