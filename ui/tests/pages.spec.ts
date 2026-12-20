// Every page at both UI levels, on the phone and desktop projects, with an
// accessibility check on each. Nothing here restarts the hub, changes its
// network or logs Tailscale out; preferences changed by the tests are put back.
//
// A hub in its first-run state (System.setup_needed) shows the setup instead
// of pages, so the page tests are skipped then. The setup test runs only with
// SMHUB_TEST_SETUP=1, because finishing the setup clears the hub's flag.
import { expect, test } from '@playwright/test';
import { checkA11y, getJson, open, setPrefs, type Apps, type Preferences, type System } from './helpers';

interface Route {
  path: string;
  advanced?: boolean;
  when?: (s: System) => boolean;
}

const ROUTES: Route[] = [
  { path: '/' },
  { path: '/apps' },
  { path: '/network' },
  { path: '/network/ethernet' },
  { path: '/network/wifi', when: (s) => s.features.wifi },
  { path: '/network/vpn' },
  { path: '/network/lte', when: (s) => s.features.lte },
  { path: '/radios', when: (s) => s.radios.length > 0 },
  { path: '/updates' },
  { path: '/settings' },
  { path: '/settings/general' },
  { path: '/settings/accounts' },
  { path: '/settings/appearance' },
  { path: '/settings/regional' },
  { path: '/settings/mqtt' },
  { path: '/settings/esphome', when: (s) => s.features.esphome },
  { path: '/peripherals' },
  { path: '/peripherals/buzzer', when: (s) => s.features.buzzer },
  { path: '/peripherals/audio', when: (s) => s.features.audio },
  { path: '/peripherals/lights' },
  { path: '/peripherals/infrared', when: (s) => s.features.ir },
  { path: '/peripherals/buttons' },
  { path: '/peripherals/ups', when: (s) => s.family === 'smhub' },
  { path: '/peripherals/usb', advanced: true },
  { path: '/settings/backups' },
  { path: '/settings/system' },
  { path: '/settings/ssh', advanced: true },
  { path: '/settings/serial-bridge', advanced: true },
  { path: '/tools/terminal', advanced: true },
  { path: '/tools/files', advanced: true },
  { path: '/tools/logs', advanced: true },
  { path: '/tools/services', advanced: true },
];

let original: Preferences;
let system: System;
let apps: Apps;

test.beforeAll(async ({ request }) => {
  original = await getJson<Preferences>(request, '/preferences');
  system = await getJson<System>(request, '/system');
  apps = await getJson<Apps>(request, '/apps');
});

/** Pages are only reachable once the hub's first-run setup is done. */
const needsPages = () => test.skip(system.setup_needed, 'the hub shows its first-run setup (System.setup_needed)');

test.afterAll(async ({ request }) => {
  if (original) await setPrefs(request, original);
});

for (const level of ['simple', 'advanced'] as const) {
  test.describe(`${level} level`, () => {
    test.beforeAll(async ({ request }) => {
      await setPrefs(request, { level, language: 'en', theme: 'light' });
    });
    test.beforeEach(needsPages);

    for (const r of ROUTES) {
      test(`${r.path}`, async ({ page }) => {
        test.skip(!!r.when && !r.when(system), 'this hub does not have the feature');
        await open(page, r.path);
        if (r.advanced && level === 'simple') await expect(page.getByText('This is in advanced mode')).toBeVisible();
        await checkA11y(page, `${r.path} (${level})`);
      });
    }

    test('app pages', async ({ page }) => {
      const installed = apps.apps.filter((a) => a.installed && !a.system);
      test.skip(!installed.length, 'no apps installed');
      const app = installed.find((a) => a.is_service) ?? installed[0]!;
      for (const tab of ['', '?tab=settings', '?tab=log', '?tab=changelog']) {
        await open(page, `/apps/${app.name}${tab}`);
        await checkA11y(page, `/apps/${app.name}${tab} (${level})`);
      }
    });

    test('an app inside the hub', async ({ page }) => {
      const app = apps.apps.find((a) => a.installed && a.web);
      test.skip(!app, 'no installed app has a web page');
      await open(page, `/open/${app!.name}`);
      await checkA11y(page, `/open/${app!.name} (${level})`);
    });

    test('dialogs', async ({ page }) => {
      await open(page, '/settings/accounts');
      await checkA11y(page, `accounts (${level})`);
      await open(page, '/settings/general');
      await page.getByRole('button', { name: /^Time zone/ }).click();
      await expect(page.getByRole('dialog')).toBeVisible();
      await checkA11y(page, `time zone dialog (${level})`);
    });

    test('hotspot dialog', async ({ page }) => {
      test.skip(!system.features.hotspot, 'this hub cannot run a hotspot');
      await open(page, '/network/wifi');
      await page.getByRole('button', { name: 'Change name or password' }).click();
      await expect(page.getByRole('dialog')).toBeVisible();
      await checkA11y(page, `hotspot dialog (${level})`);
    });
  });
}

test.describe('shell', () => {
  test.beforeAll(async ({ request }) => {
    await setPrefs(request, { level: 'advanced', language: 'en', theme: 'light' });
  });
  test.beforeEach(({}, info) => {
    if (info.title !== 'first-run setup') needsPages();
  });

  test('old /#/ addresses are redirected', async ({ page }) => {
    await page.goto('/#/settings/ethernet');
    await expect(page).toHaveURL(/\/network\/ethernet$/);
    await page.goto('/#/console');
    await expect(page).toHaveURL(/\/tools\/terminal$/);
  });

  test('command palette jumps to a page', async ({ page, isMobile }) => {
    test.skip(isMobile, 'keyboard shortcut');
    await open(page, '/');
    await page.keyboard.press('Control+k');
    const box = page.getByRole('combobox');
    await expect(box).toBeVisible();
    await checkA11y(page, 'command palette');
    await box.fill('ethernet');
    await page.keyboard.press('Enter');
    await expect(page).toHaveURL(/\/network\/ethernet/);
  });

  test('phone navigation and the More sheet', async ({ page, isMobile }) => {
    test.skip(!isMobile, 'phone layout');
    await open(page, '/');
    await page.getByRole('button', { name: 'More' }).click();
    await expect(page.getByRole('dialog')).toBeVisible();
    await checkA11y(page, 'more sheet');
  });

  test('a dialog keeps what is typed in the instant it opens', async ({ page, request }) => {
    test.skip(!system.features.wifi, 'this hub has no Wi-Fi');
    const wifi = await getJson<{ enabled: boolean; hotspot: { active: boolean } }>(request, '/wifi');
    test.skip(!wifi.enabled, 'Wi-Fi is switched off');
    test.skip(wifi.hotspot.active, 'the page shows no networks while the hotspot is on');
    await open(page, '/network/wifi');
    await expect(page.getByRole('button', { name: 'Hidden network' })).toBeVisible();
    // the name goes in as the dialog opens, before any later effect of the page can run: a
    // dialog that empties its fields too late shows the text and keeps its button disabled
    const state = await page.evaluate(
      () =>
        new Promise<{ shown: string; connectDisabled: boolean }>((done) => {
          const seen = new MutationObserver(() => {
            const field = document.querySelector<HTMLInputElement>('dialog[open] input[type=text]');
            if (!field) return;
            seen.disconnect();
            Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(field, 'a-network');
            field.dispatchEvent(new Event('input', { bubbles: true }));
            setTimeout(() => {
              const submit = field.closest('dialog')!.querySelector<HTMLButtonElement>('button[type=submit]')!;
              done({ shown: field.value, connectDisabled: submit.disabled });
            }, 500);
          });
          seen.observe(document.body, { childList: true, subtree: true, attributes: true });
          [...document.querySelectorAll('button')].find((b) => b.innerText.trim() === 'Hidden network')!.click();
        }),
    );
    expect(state).toEqual({ shown: 'a-network', connectDisabled: false });
  });

  test('a setting saved from the page, and undone', async ({ page, request }) => {
    await setPrefs(request, { theme: 'light' });
    await open(page, '/settings/appearance');
    const saved = page.waitForResponse((r) => r.url().endsWith('/api/v2/preferences') && r.request().method() === 'PATCH');
    await page.locator('#theme').getByText('Dark', { exact: true }).click();
    expect((await saved).status()).toBe(200);
    await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark');
    await page.getByRole('button', { name: 'Undo' }).click();
    await expect(page.locator('html')).toHaveAttribute('data-theme', 'light');
    await expect.poll(async () => (await getJson<Preferences>(request, '/preferences')).theme).toBe('light');
  });

  // The hub answers a moment later, and the bar must not go back to the old value meanwhile.
  test('a slider stays where it is let go, and takes quick key presses', async ({ page, request }) => {
    const audio = await getJson<{ available: boolean }>(request, '/audio');
    test.skip(!audio.available, 'this hub has no speaker');
    const volume = async () => (await getJson<{ audio: { volume: number } }>(request, '/settings/hardware')).audio.volume;
    const before = await volume();
    await request.patch('/api/v2/settings/hardware', { data: { audio: { volume: 20 } } });
    try {
      await page.route('**/api/v2/settings/hardware', async (r) => {
        if (r.request().method() === 'PATCH') await new Promise((done) => setTimeout(done, 150));
        await r.continue();
      });
      await open(page, '/peripherals/audio');
      const bar = page.getByLabel('Volume', { exact: true });
      await bar.scrollIntoViewIfNeeded();
      const box = (await bar.boundingBox())!;
      const y = box.y + box.height / 2;
      await page.mouse.move(box.x + box.width * 0.2, y);
      await page.mouse.down();
      await page.mouse.move(box.x + box.width * 0.8, y, { steps: 6 });
      const at = await bar.inputValue();
      await bar.evaluate((e) => {
        const seen: string[] = ((window as unknown as { seen: string[] }).seen = []);
        const look = () => {
          seen.push((e as HTMLInputElement).value);
          requestAnimationFrame(look);
        };
        look();
      });
      await page.mouse.up();
      await expect.poll(volume).toBe(Number(at));
      await page.waitForTimeout(400);
      expect([...new Set(await page.evaluate(() => (window as unknown as { seen: string[] }).seen))]).toEqual([at]);
      for (let i = 0; i < 5; i++) await page.keyboard.press('ArrowLeft');
      await expect.poll(volume).toBe(Number(at) - 5);
      await expect(bar).toHaveValue(String(Number(at) - 5));
    } finally {
      await request.patch('/api/v2/settings/hardware', { data: { audio: { volume: before } } });
    }
  });

  test('Settings → System lists the fitted add-on modules', async ({ page }) => {
    // The tests build a release UI, which leaves a UPS board out of the list.
    const f = system.features;
    const fitted = [f.lte && '4G', f.zwave && 'Z-Wave', f.poe && 'PoE'].filter((m): m is string => !!m);
    await open(page, '/settings/system');
    const row = page.locator('dl > div').filter({ has: page.getByText('Add-on modules', { exact: true }) });
    if (fitted.length) for (const m of fitted) await expect(row.locator('dd')).toContainText(m);
    else if (f.module_slots) await expect(row.locator('dd')).toHaveText('None');
    else await expect(row).toHaveCount(0);
  });

  test('the notice about an open hub stays away in every browser once it was closed', async ({ page, request, browser, baseURL }) => {
    test.skip((await (await request.get('/api/v2/session')).json()).mode !== 'open', 'this hub asks for a password');
    const { open_notice_closed: before } = await (await request.get('/api/v2/preferences')).json();
    const other = await browser.newContext({ baseURL });
    try {
      await request.patch('/api/v2/preferences', { data: { open_notice_closed: false } });
      await open(page, '/');
      const notice = page.getByText('Anyone on your network can change this hub');
      await expect(notice).toBeVisible();
      const saved = page.waitForResponse((r) => r.url().endsWith('/api/v2/preferences') && r.request().method() === 'PATCH');
      await page.locator('div', { has: notice }).getByRole('button', { name: 'Dismiss' }).last().click();
      await expect(notice).toHaveCount(0);
      expect((await saved).ok()).toBe(true);
      const second = await other.newPage();
      await open(second, '/');
      // the sidebar still says it, and the page has the hub's answers by then
      await expect(second.getByText('Hub is open').first()).toBeAttached();
      await expect(second.getByRole('heading', { name: 'Performance' })).toBeVisible();
      await expect(second.getByText('Anyone on your network can change this hub')).toHaveCount(0);
    } finally {
      await request.patch('/api/v2/preferences', { data: { open_notice_closed: before } });
      await other.close();
    }
  });

  test('the note about a restart nobody asked for is news, and goes with a click', async ({ page }) => {
    // the hub's own answers, with such a restart an hour ago; nothing is written to the hub
    let seen = false;
    const restarted = new Date(Date.now() - 3_600_000).toISOString();
    const told = <T extends { boot: object }>(x: T) => ({ ...x, boot: { ...x.boot, last_unexpected_at: restarted, unexpected_seen: seen } });
    await page.route('**/api/v2/system/restart-seen', async (r) => {
      seen = true;
      await r.fulfill({ status: 204 });
    });
    await page.routeWebSocket(/\/ws\/v2\/events/, (ws) => {
      const hub = ws.connectToServer();
      hub.onMessage((m) => {
        const msg = JSON.parse(String(m));
        ws.send(msg.resource === 'system' && msg.data ? JSON.stringify({ ...msg, data: told(msg.data) }) : m);
      });
    });
    await open(page, '/');
    const note = page.getByRole('button', { name: /^The hub started again at / });
    await expect(note).toBeVisible();
    await expect(page.locator('section', { has: page.locator('#hero-title') })).not.toContainText('unexpected');
    await checkA11y(page, '/ (with the note about a restart)');
    await note.click();
    const dialog = page.getByRole('dialog');
    await expect(dialog).toContainText('the power was off for a moment');
    await expect(dialog.getByRole('button', { name: 'Cancel' })).toHaveCount(0);
    expect(seen).toBe(true);
    await dialog.getByRole('button', { name: 'Close' }).last().click();
    await expect(dialog).toHaveCount(0);
    await expect(note).toHaveCount(0);
  });

  test('the processor temperature shows only where the hub measures it', async ({ page, request }) => {
    const { soc_temperature: celsius, live_details: before } = await (await request.get('/api/v2/metrics')).json();
    const count = celsius === null ? 0 : 1;
    const line = page.getByText(/^Temperature: -?\d+\s?°[CF]$/);
    // with the live details on it is a figure of its own, with a chart
    const figure = page.locator('section', { has: page.getByRole('heading', { name: 'Performance' }) }).getByText('Temperature', { exact: true });
    try {
      for (const live of [false, true]) {
        await request.patch('/api/v2/metrics', { data: { live_details: live } });
        await open(page, '/');
        await expect(page.getByRole('heading', { name: 'Performance' })).toBeVisible();
        await expect(line).toHaveCount(live ? 0 : count);
        await expect(figure).toHaveCount(live ? count : 0);
        if (live && count) {
          const block = figure.locator('xpath=../..');
          await expect(block.locator('svg')).toHaveCount(1);
          // a dashed line for each limit the OS has, its value below, and no more room than the others take
          const { soc_limits: limits } = await (await request.get('/api/v2/metrics')).json();
          await expect(block.locator('svg line')).toHaveCount(limits.length);
          if (limits.length) await expect(block.getByText('Limits', { exact: true }).locator('..')).toHaveText(/^Limits(\d+\s?°[CF]){1,8}$/);
          const tops = await block.locator('svg line').evaluateAll((l) => l.map((e) => e.getBoundingClientRect().top).sort((a, b) => a - b));
          for (let i = 1; i < tops.length; i++) expect(tops[i]! - tops[i - 1]!).toBeGreaterThan(6);
          expect((await block.locator('svg').boundingBox())!.height).toBe(36);
        }
      }
      await checkA11y(page, '/ (with the live details on)');
    } finally {
      await request.patch('/api/v2/metrics', { data: { live_details: before } });
    }
  });

  test('the Bluetooth proxy for Home Assistant is the mode hci', async ({ page, request }) => {
    const before = await (await request.get('/api/v2/settings/esphome')).json();
    test.skip(!before.available, 'this hub has no ESPHome');
    const choices = { 'Bluetooth proxy': 'hci', 'For apps on the hub': 'proxy', Off: 'off' };
    const sent: unknown[] = [];
    let now = { ...before, bluetooth_proxy_mode: 'off' };
    // answered here: a change restarts the hub's second core
    await page.route('**/api/v2/settings/esphome', async (route) => {
      if (route.request().method() === 'PATCH') {
        sent.push(route.request().postDataJSON());
        now = { ...now, ...route.request().postDataJSON() };
      }
      await route.fulfill({ json: now });
    });
    await open(page, '/settings/esphome');
    const group = page.getByRole('region', { name: 'Bluetooth' });
    await expect(group.getByRole('radio', { name: /^Off/ })).toBeChecked();
    for (const [label, mode] of Object.entries(choices)) {
      await group.getByText(label, { exact: true }).click();
      await expect(group.getByRole('radio', { name: new RegExp(`^${label}`) })).toBeChecked();
      expect(sent.at(-1)).toEqual({ bluetooth_proxy_mode: mode });
    }
  });

  test('restarting a radio asks first; a choice without firmware says so', async ({ page, request }) => {
    const { radios } = await (await request.get('/api/v2/radios')).json();
    test.skip(!radios.length, 'this hub has no radios');
    const radio = radios[0];
    // answered here: the real one interrupts the app that uses the radio
    let asked = 0;
    await page.route('**/api/v2/radios/*/reset', async (route) => {
      asked++;
      expect(route.request().url()).toContain(`/radios/${radio.index}/reset`);
      await route.fulfill({
        status: 202,
        json: { id: 'test', kind: 'radio_reset', target: String(radio.index), state: 'succeeded', started_at: '2026-01-01T00:00:00Z', finished_at: '2026-01-01T00:00:01Z' },
      });
    });
    // no firmware for any choice
    await page.route('**/api/v2/radios/*/firmware*', (route) => route.fulfill({ json: [] }));
    await open(page, '/radios');
    const button = page.getByRole('button', { name: 'Restart', exact: true }).first();
    const ask = page.getByRole('dialog', { name: `Restart ${radio.chip}?` });
    await button.click();
    await expect(ask).toContainText('Its firmware and your paired devices stay');
    if (radio.in_use_by) await expect(ask).toContainText('It pauses for a few seconds');
    await checkA11y(page, '/radios (restart)');
    await ask.getByRole('button', { name: 'Cancel' }).click();
    await expect(ask).toHaveCount(0);
    expect(asked).toBe(0);
    await button.click();
    await ask.getByRole('button', { name: 'Restart' }).click();
    await expect(ask).toHaveCount(0);
    expect(asked).toBe(1);
    await page.getByRole('button', { name: 'Change firmware' }).first().click();
    const flash = page.getByRole('dialog', { name: `Firmware for ${radio.chip}` });
    await expect(flash).toContainText('No firmware has been published for this choice yet');
    await expect(flash.getByRole('button', { name: 'Write firmware' })).toBeDisabled();
  });

  test('the apps and the firmware of a radio are the same at both levels', async ({ page, request }) => {
    const { apps } = await getJson<Apps>(request, '/apps');
    const { radios } = await (await request.get('/api/v2/radios')).json();
    const at = radios.findIndex((r: { protocols: string[] }) => !r.protocols.includes('zwave'));
    // answered here: what the server offers changes
    await page.route('**/api/v2/radios/*/firmware*', (route) =>
      route.fulfill({
        json: [
          { version: '9.2', notes: "For 'adapter: ember' adapter settings in Z2M!<br>SDK 9.2.0.0", dev: true },
          { version: '9.1', notes: '<b>ZEROSTACK v1.0.4, release 20261218 PRODUCTION RELEASE</b><br><a href="https://smlight.tech">Description</a>', dev: false },
          { version: '9.0', notes: '[Default] Coordinator firmware', dev: false },
        ],
      }),
    );
    for (const level of ['simple', 'advanced'] as const) {
      await setPrefs(request, { level });
      await open(page, '/apps');
      for (const [tab, installed] of [['Installed', true], ['Available', false]] as const) {
        await page.getByRole('tab', { name: new RegExp(`^${tab}`) }).click();
        const want = apps.filter((a) => a.installed === installed).map((a) => `/apps/${a.name}`);
        await expect(page.getByRole('tabpanel').locator('a[href^="/apps/"]')).toHaveCount(want.length);
        const shown = await page.getByRole('tabpanel').locator('a[href^="/apps/"]').evaluateAll((all) => all.map((a) => a.getAttribute('href')));
        expect([...shown].sort(), `${tab}, ${level}`).toEqual(want.sort());
      }
      if (at < 0) continue;
      await open(page, '/radios');
      await page.getByRole('button', { name: 'Change firmware' }).nth(at).click();
      const dialog = page.getByRole('dialog', { name: `Firmware for ${radios[at].chip}` });
      const versions = dialog.getByRole('group', { name: 'Firmware', exact: true }).getByRole('radio');
      await expect(versions, level).toHaveCount(3);
      // a test build is there, but a release is what is chosen at first
      await expect(dialog.getByRole('radio', { name: /^9\.1/ })).toBeChecked();
      await expect(dialog.getByRole('radio', { name: /^9\.2/ })).toHaveAccessibleName(/SDK 9\.2\.0\.0 · Test build/);
      await expect(dialog.getByRole('radio', { name: /^9\.1/ })).toHaveAccessibleName(/ZEROSTACK v1\.0\.4 · Newest/);
      await expect(dialog.getByRole('radio', { name: /^9\.0/ })).toHaveAccessibleName(/Coordinator firmware$/);
      await checkA11y(page, `/radios (firmware, ${level})`);
    }
  });

  test('a broker that lets nobody in says so', async ({ page, request }) => {
    const now = await (await request.get('/api/v2/settings/mqtt')).json();
    let answer = { ...now, allow_anonymous: false, users: [] as string[] };
    // answered here: a change restarts the broker
    await page.route('**/api/v2/settings/mqtt', (route) => route.fulfill({ json: answer }));
    await open(page, '/settings/mqtt');
    const note = page.getByText('Nobody can connect', { exact: true });
    await expect(note).toBeVisible();
    await expect(page.getByText('turn on “Allow without a password”')).toBeVisible();
    await checkA11y(page, '/settings/mqtt (nobody can connect)');
    await page.getByRole('button', { name: 'Add account' }).first().click();
    await expect(page.getByRole('dialog')).toBeVisible();
    for (const open_ of [{ users: ['ha'] }, { allow_anonymous: true, users: [] }]) {
      answer = { ...answer, ...open_ };
      await open(page, '/settings/mqtt');
      await expect(page.getByRole('switch', { name: /Allow without a password/ })).toBeVisible();
      await expect(note).toHaveCount(0);
    }
  });

  test('a Z-Wave module without firmware updates says where its region is set', async ({ page, request }) => {
    const { radios } = await (await request.get('/api/v2/radios')).json();
    const at = radios.findIndex((r: { protocols: string[] }) => r.protocols.includes('zwave'));
    test.skip(at < 0, 'this hub has no Z-Wave module');
    await page.route('**/api/v2/radios/*/firmware*', (route) => route.fulfill({ json: [] }));
    await open(page, '/radios');
    await page.getByRole('button', { name: 'Change firmware' }).nth(at).click();
    const dialog = page.getByRole('dialog', { name: `Firmware for ${radios[at].chip}` });
    await expect(dialog).toContainText('No firmware updates available');
    await expect(dialog).toContainText('Settings → Z-Wave → Default Radio configuration → RF Region');
    await expect(dialog.getByRole('link', { name: 'Z-Wave JS UI' })).toHaveAttribute('href', /\/apps\/zwavejsui$/);
    // nothing to choose and nothing to write
    await expect(dialog.getByRole('radio')).toHaveCount(0);
    await expect(dialog.getByRole('button', { name: 'Write firmware' })).toHaveCount(0);
    await checkA11y(page, '/radios (Z-Wave, no updates)');
  });

  test('live details are turned off and on for the whole hub', async ({ page, request }) => {
    const metrics = async () => (await request.get('/api/v2/metrics')).json();
    const before = (await metrics()).live_details;
    try {
      await request.patch('/api/v2/metrics', { data: { live_details: false } });
      await open(page, '/');
      const sw = page.getByRole('switch', { name: 'Live app and network details' });
      const byApp = page.getByRole('heading', { name: 'By app' });
      const ask = page.getByRole('dialog', { name: 'Turn on live app and network details?' });
      await expect(sw).not.toBeChecked();
      await expect(byApp).toHaveCount(0);
      // turning them on says what they cost; a change of mind leaves the switch off
      await sw.click();
      await expect(ask).toContainText('every running program');
      await checkA11y(page, '/ (the notice about live details)');
      await ask.getByRole('button', { name: 'Cancel' }).click();
      await expect(sw).not.toBeChecked();
      expect((await metrics()).live_details).toBe(false);
      await sw.click();
      await ask.getByRole('button', { name: 'Turn on' }).click();
      await expect(sw).toBeChecked();
      await expect(byApp).toBeVisible();
      // the same setting, with its explanation, in the settings
      await open(page, '/settings/general');
      await expect(sw).toBeChecked();
      await sw.click();
      await expect(sw).not.toBeChecked();
      await expect.poll(metrics).toMatchObject({ live_details: false, traffic: [], programs: [] });
      await open(page, '/');
      await expect(sw).not.toBeChecked();
      await expect(byApp).toHaveCount(0);
    } finally {
      await request.patch('/api/v2/metrics', { data: { live_details: before } });
    }
  });

  test('dark theme', async ({ page, request }) => {
    await setPrefs(request, { theme: 'dark' });
    for (const p of ['/', '/apps', '/settings/appearance']) {
      await open(page, p);
      await checkA11y(page, `${p} (dark)`);
    }
  });

  test('Ukrainian', async ({ page, request }) => {
    await setPrefs(request, { language: 'uk', theme: 'light' });
    for (const p of ['/', '/settings', '/network']) {
      await open(page, p);
      await expect(page.locator('html')).toHaveAttribute('lang', 'uk');
      await checkA11y(page, `${p} (uk)`);
    }
  });

  test('community apps: loaded with their tab, found, sorted, and asked about before an install', async ({ page, request }) => {
    await setPrefs(request, { language: 'en' });
    // answered here: the real list is on GitHub, and an install changes the hub
    const app = (name: string, more: object, community: object) => ({
      name, description: `About ${name}`, section: 'community', installed: false, installed_version: null, latest_version: '1.0.0-1', update_available: false, state: null,
      is_service: false, service: null, autostart: false, sidebar: true, web: null, icon: null, homepage: `https://github.com/someone/${name}`, size: 1000, required_os: '1.0.0',
      compatible: true, system: false, ...more,
      community: { author: 'someone', license: 'MIT', repository: `https://github.com/someone/${name}`, category: 'tools', stars: 0, forks: 0, downloads: 0, updated: '2026-12-01T00:00:00Z', needs: [], icon: null, ...community },
    });
    const apps = [
      app('test-alpha', {}, { downloads: 5, stars: 9, runs_as: 'smlight' }),
      app('test-beta', {}, { downloads: 50, stars: 1, category: 'energy', author: 'anna', runs_as: 'root' }),
      app('test-gamma', { compatible: false }, { needs: [{ kind: 'feature', value: 'ambient_light' }, { kind: 'board_newest', value: '1.01' }] }),
    ];
    let asked = 0;
    let online = false;
    await page.route('**/api/v2/community-apps?*', async (route) => {
      asked++;
      await (online ? route.fulfill({ json: { apps } }) : route.fulfill({ status: 503, json: { error: { code: 'unavailable', message: 'no internet' } } }));
    });
    const installs: string[] = [];
    await page.route('**/api/v2/apps/*/install', async (route) => {
      installs.push(route.request().url());
      await route.fulfill({ status: 409, json: { error: { code: 'conflict', message: 'a test' } } });
    });
    await open(page, '/apps');
    expect(asked, 'nothing is loaded before the tab is open').toBe(0);
    await page.getByRole('tab', { name: /^Community/ }).click();
    await expect(page.getByText('The list of community apps is on GitHub')).toBeVisible();
    await checkA11y(page, '/apps (community, offline)');
    online = true;
    await page.getByRole('button', { name: 'Try again' }).click();
    const tiles = page.locator('a[href^="/apps/test-"]');
    const names = () => tiles.evaluateAll((all) => all.map((a) => a.getAttribute('href')?.replace('/apps/test-', '')));
    await expect(tiles).toHaveCount(3);
    expect(await names()).toEqual(['beta', 'alpha', 'gamma']);
    await expect(page.getByText('Made by the community, installed at your own risk')).toBeVisible();
    await expect(page.getByRole('link', { name: 'On GitHub' })).toHaveAttribute('href', 'https://github.com/smlight-smhub/smhub-community-apps');
    await expect(page.getByText('This hub does not have: Light ring', { exact: true })).toBeVisible();
    await expect(page.getByText('Not for board revisions after 1.01', { exact: true })).toBeVisible();
    await expect(page.getByText('Runs as root')).toHaveCount(1);
    await checkA11y(page, '/apps (community)');
    await page.getByLabel('Sort by').selectOption('stars');
    expect(await names()).toEqual(['alpha', 'beta', 'gamma']);
    // the author, with the number of apps: a click shows only theirs
    await page.getByRole('button', { name: 'someone [2 apps]' }).first().click();
    expect(await names()).toEqual(['alpha', 'gamma']);
    await page.getByLabel('Author').selectOption({ label: 'anna [1 app]' });
    expect(await names()).toEqual(['beta']);
    await page.getByLabel('Author').selectOption('');
    await page.getByLabel('Category').selectOption('energy');
    expect(await names()).toEqual(['beta']);
    await page.getByRole('button', { name: 'Install' }).click();
    const ask = page.getByRole('dialog', { name: 'Install Test Beta?' });
    await expect(ask).toContainText('at your own risk');
    await expect(ask).toContainText('full rights on the hub all the time');
    await ask.getByRole('button', { name: 'Cancel' }).click();
    expect(installs).toEqual([]);
    await page.getByRole('button', { name: 'Install' }).click();
    await ask.getByRole('button', { name: 'Install' }).click();
    await expect.poll(() => installs.length).toBe(1);
    expect(installs[0]).toContain('/apps/test-beta/install');
  });

  test('an app brings its own translations', async ({ page, request }) => {
    const installed = (await getJson<Apps>(request, '/apps')).apps.find((a) => a.installed && !a.system);
    test.skip(!installed, 'this hub has no app');
    const detail = await getJson<object>(request, `/apps/${installed!.name}`);
    await page.route(`**/api/v2/apps/${installed!.name}`, (route) =>
      route.fulfill({
        json: {
          ...detail,
          description: 'An example',
          descriptions: { de: 'Ein Beispiel' },
          settings: { mode: 'fast', other: '' },
          form: [
            { key: 'mode', type: 'enum', label: 'Mode', description: 'How it runs', options: [{ value: 'fast' }, { value: 'slow', label: 'Slow' }] },
            { key: 'other', type: 'text', label: 'Not translated' },
          ],
          translations: { de: { config: { mode: { label: 'Modus', data_description: 'Wie sie läuft', options: { fast: 'Schnell' } } } } },
        },
      }),
    );
    await setPrefs(request, { language: 'de' });
    try {
      await open(page, `/apps/${installed!.name}?tab=settings`);
      for (const text of ['Modus', 'Wie sie läuft', 'Schnell', 'Slow', 'Not translated']) await expect(page.getByText(text, { exact: true }).first()).toBeVisible();
    } finally {
      await setPrefs(request, { language: 'en' });
    }
    await open(page, `/apps/${installed!.name}?tab=settings`);
    for (const text of ['Mode', 'How it runs', 'fast', 'Slow']) await expect(page.getByText(text, { exact: true }).first()).toBeVisible();
  });

  test('first-run setup', async ({ page, request }) => {
    test.skip(!process.env.SMHUB_TEST_SETUP, 'set SMHUB_TEST_SETUP=1 to test the setup; finishing it clears the hub\'s flag');
    test.skip(!system.setup_needed, 'the hub is not in its first-run state (System.setup_needed is false)');
    await setPrefs(request, { language: 'en' });
    await page.goto('/');
    await expect(page.getByRole('heading', { level: 1 })).toContainText('Welcome');
    await checkA11y(page, 'setup: welcome');
    await page.getByRole('button', { name: 'Let’s start' }).click();
    await checkA11y(page, 'setup: language');
    await page.getByRole('button', { name: 'Skip setup' }).click();
    await expect(page.locator('#hero-title')).toBeVisible();
    // Skipping tells the hub (POST /system/setup-done), so the setup does not come back.
    await expect.poll(async () => (await getJson<System>(request, '/system')).setup_needed).toBe(false);
  });
});
