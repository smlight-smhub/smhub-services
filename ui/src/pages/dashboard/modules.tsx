// The add-on modules fitted to the hub, for Home's system card and Settings → System: 4G, Z-Wave
// and PoE as the hub detects them; a UPS board as its owner marked it, in development builds only
// (as its page).
import type { System } from '../../api/types';
import { t } from '../../text/i18n';
import { list } from '../../text/format';

const UPS = import.meta.env.DEV || import.meta.env.VITE_UPS === '1';

/** The "Add-on modules" fact; no value (row hidden) on a hub without slots. */
export function modulesFact(f: System['features'] | undefined): [string, string | null] {
  if (!f) return [t('sys.modules'), null];
  const fitted = [f.lte && t('sys.module.lte'), f.zwave && t('radio.protocol.zwave'), f.poe && t('sys.module.poe'), UPS && f.ups && t('nav.ups')].filter((x): x is string => !!x);
  if (!fitted.length && !f.module_slots) return [t('sys.modules'), null];
  return [t('sys.modules'), fitted.length ? list(fitted) : t('sys.noModules')];
}
