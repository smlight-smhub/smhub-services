# Verification

How `smhub-services` and `smhub-ui` 2 (version 2.2.2, package version
2.2.2-1~dev6) are checked, and what holds today: the checks,
their results on the development hub, what 2.0 covers of 1.x and what it does
not, known issues, what is not verified, and the state of the translations.

The results come from one hub, **the development hub**: SMHUB Essential,
hardware 1.01, OS 1.0.2, one 1 GHz RISC-V core, 488 MiB RAM, the ESPHome
firmware `esphome-bin` 2026.5.3-5 on the second core. Its 1.x packages are
`smhub-services` 1.1.0-1 and `smhub-ui` 1.0.6-1. The browser is Chromium,
over the local network or over Tailscale, as each result says.

## The checks

### On a development machine

| Check | Command | Covers |
|---|---|---|
| Rust unit tests | `packaging/cargo.sh cargo test --workspace` | tests next to the code in every crate: parsers and config writers (ser2net, Mosquitto, opkg status, NetworkManager, stunnel, app settings), the 1.x database, password hashes and the factory account (D41), app forms with read-only fields, the hardware modules (light effects, button gestures, infrared decoders and learning, RTTTL) |
| Rust lints | `packaging/cargo.sh cargo clippy --workspace --all-targets` | no warnings |
| UI types | `cd ui && npm run typecheck` | the UI and the browser tests against the types generated from `api/openapi.yaml`; a missing English text fails it |
| UI build | `cd ui && npm run build` | the build, then `scripts/size-report.mjs` (fails when the first load is over 400 KB) and `scripts/i18n-report.mjs` (missing keys and placeholders per language) |
| Translations | `cd ui && node scripts/check-locale.mjs [code ...]` | each language file has exactly English's keys, keeps every `{placeholder}`, has no empty text and has exactly the plural forms the browser's rules use for the language (D36) |
| Colour tones | `cd ui && node scripts/tones.mjs` | every colour tone of the Appearance page keeps 4.5:1 contrast for every text pair, light and dark |

### In a browser, against a hub

Each script finds the hub through `SMHUB_URL` or its first argument and puts
back what it changes.

| Script | Covers |
|---|---|
| `ui/tests/pages.spec.ts` (`npm test`, Playwright) | every page at both levels, on a phone (Pixel 7) and a desktop (1366×860), with an axe check for WCAG 2.2 A and AA on each; app pages and their tabs, an app inside the hub, dialogs; old `/#/` addresses, the command palette, the phone's More sheet, a setting saved and undone, the add-on modules on Settings → System against the hub's features, the dark theme, Ukrainian; the first-run setup with `SMHUB_TEST_SETUP=1` on a hub in its first-run state |
| `ui/tests/clickthrough.mjs` | every action the page tests leave out, with real clicks and typing in Chromium (see [Pages and actions](#pages-and-actions)); `APPS=a,b` limits its every-app step |
| `ui/tests/stale-state.mjs` | that the live state ends right when a service is stopped or started while other requests keep the hub's status busy |
| `ui/tests/load-timing.mjs` | requests and bytes before the home page is usable, time to usable with an empty and a warm cache, requests while a page stays open |
| `ui/tests/compare-load.mjs` | the same page-load measurement for whichever version a hub serves (1.x or 2.0), with a slowed CPU and a film strip |
| `ui/tests/load-trace.mjs` | when each request of a cold load finishes and each event frame arrives |
| `ui/tests/snapshot.mjs` | the accessibility tree of every page |
| `ui/tests/screenshots.mjs` | the README's pictures, with the hub's addresses replaced by example values |
| `ui/tests/probe.mjs`, `probe-phone.mjs` | ad-hoc probes of one page |

### On the hub

Run as root on the hub; each puts back what it changes.

| Script | Covers |
|---|---|
| `tests/hub/api_write_test.py` | the API's write paths through nginx (see [API write paths](#api-write-paths)) |
| `tests/hub/hardware_test.py [--sound]` | light ring, LEDs, buttons, infrared, API tokens; one short beep with `--sound` |
| `tests/hub/services_compare.sh` | smhubd's own reading of service states against `rc-status`, every service |
| `tests/hub/services_states.sh` | test services through starting, started, stopping, crashed and unsupervised, each compared with `rc-status`, then removed |
| `tests/hub/downgrade_upgrade.sh` | 2.0 → 1.x → 2.0 with data kept; run it detached, because 1.x's backup stops every app service, Tailscale included |
| `tests/hub/measure.sh` | smhubd's memory, threads, idle CPU and request times against the targets in [vision.md](vision.md#targets) |
| `tests/hub/compare.sh`, `compare_run.sh`, `boot_timing.sh` | the same measurements for 1.x and 2.0 on one hub, and restart timing from another machine ([report](report/index.html)) |
| `tests/hub/cpu_sample.py` | the hub's CPU once a second, with short-lived commands counted |

After every update on a hub, also these two, because the Apps page reads opkg
itself and looks right even when they are wrong:

- `sqlite3 /opt/smhub-services/config/backend.db "select \"key\" from apps where installed=1"`
  names the installed apps that a feed knows;
- `/opt/smhub-services/config/stunnel.conf.d` has an entry for each installed app
  with a web page.

### Not built

- The contract tests and effect tests of D46: no test checks every answer
  against `api/openapi.yaml`, and none compares the files and commands of a
  setting change with the 1.x backend.
- Continuous integration ([plan.md](plan.md#open-questions), question 5). The
  checks above are run by hand.

## Results

Two kinds of build of 2.0 are tested:

- **Release packages:** built by SMLIGHT's package builder from a commit of
  this repository, with its Buildroot toolchain (Rust 1.96.1, crates vendored,
  `--offline --locked`, the size-first profile). The daemon is linked against
  the OS image's glibc. The packages are 5.8 MB (`smhub-services`) and 0.7 MB
  (`smhub-ui`). The UI files carry the source commit's date, so each release
  gets new nginx ETags. The UPS board page is left out.
- **Builder-image builds:** `packaging/build-ipk.sh` in this repository's
  builder image, with a static musl daemon. Some of the measurements below are
  of such a build without the hub's hardware modules (buzzer, light ring, LEDs,
  infrared, buttons, tokens); the table says so.

### Test runs

| Check | Result | Build |
|---|---|---|
| `pages.spec.ts` | 146 passed, 4 skipped, 0 failed. Skipped: the first-run setup on both projects (it needs `SMHUB_TEST_SETUP=1` and a new hub; the click-through covers it), the command palette's keyboard shortcut on a phone, the phone navigation on a desktop | release packages |
| `api_write_test.py` | 116 checks, 0 failed | release packages |
| `hardware_test.py` | 31 of 31 | release packages |
| `clickthrough.mjs` | 108 passed, 0 failed, in one complete pass | builder-image build without the Peripherals section and the Regional settings page |
| `downgrade_upgrade.sh` | every check passes | builder-image build without the hardware modules |
| `services_compare.sh` | the same state as `rc-status` for all 98 services, in three runs | builder-image build |
| `services_states.sh` | every state matches `rc-status` | builder-image build |
| `stale-state.mjs` on Zigbee2MQTT | 0 of 20 stop and start rounds leave the live state stale | builder-image build |
| `check-locale.mjs` | every one of the 30 language files passes: 1,413 texts each | the current source |

### Upgrade from 1.x

| Check | Result |
|---|---|
| `opkg install` of 2.0 over 1.1.0-1 | 16 s; the old service is stopped by its own prerm and the new one started by the new postinst |
| `opkg install` of a 2.0 test build (`2.0.0~beta.1-1`) over 1.1.0-1, without `--force` | 15 s; data, apps and the time zone kept |
| `opkg install` of 2.0.0-3 over that test build, and of 2.0.3-1 over 2.0.0-3, without `--force` | 11 s and 10 s; data, apps and the time zone kept; 2.0.3-1 sorts after the feed builds 2.0.0-1 and 2.0.0-2, so no update to them is offered |
| The 1.x Python environment | removed: 145 MB freed |
| `backend.db` after the upgrade | identical except the `apps.installed` and `start_at_boot` corrections of D50 and `updated_at` on those rows |
| App HTTPS ports in stunnel | unchanged (`app-zigbee2mqtt.conf` 28080, `app-zeesm.conf` 28787) |
| The OS image's readiness check (`api-ready`) | passes |
| Restart, and stop and start repeatedly | pass; the init script removes the readiness socket that OpenRC 0.63 leaves behind (D48) |
| Reboot | smhubd ready 0.35 s after it starts, 35 s after the kernel starts; `api-ready` passes at 44 s (both by the kernel's uptime, from the boot record) |
| A browser with the 1.x UI in its cache | shows the 1.x sign-in form; its Login button reloads into the new UI (D51) |

### Going back to 1.x and forward again

`tests/hub/downgrade_upgrade.sh`, with the 1.x packages 1.1.0-1 and 1.0.6-1.

| Check | Result |
|---|---|
| `opkg install --force-downgrade` of the 1.x packages over 2.0 | 2.5 min (the 1.x package unpacks 6,800 files) |
| The 1.x backend on the database 2.0 used | answers after 46 s; its API and the 1.x UI work |
| Rows kept going back (apps, app settings, device settings, users, config sources) | 17/18/23/2/5 before and after |
| An account made by the 1.x backend (its own Argon2 hash) | signs in on 2.0 |
| A backup made by the 1.x backend | read by 2.0's restore check: the same device, its apps and data folders listed |
| Forward to 2.0 again | 19 s; answers at once; the Python environment is removed again |
| The database over the round trip | the same, apart from the test's own account (removed by the test) and the D50 `installed` values, which each side writes its own way |

### API write paths

`api_write_test.py` covers: preferences; time zone and host name; the MQTT
port and users (Mosquitto `$7$` hashes, file mode kept); SSH keys; the serial
bridge; ESPHome; USB; backup settings; accounts; sign-in on and off; signing in
with the right and a wrong password; files (folders, an upload of 1.7 MB in
pieces, read, write, move, copy, delete, refusal of paths outside the roots
and of `..`); a backup archive (metadata first, the database inside) and its
check; app settings written to the database and to `configuration.yaml` with a
byte-exact round trip; app flags; service restart; refusal to stop sshd; the
update channel's round trip through the opkg feed file; every listed log
opened and downloaded through nginx; the event connection; the terminal
(commands, resize, runs as `smlight`); following a log; installing and removing
an app (Matterbridge: 22 s and 9 s); the readiness answer and the cached 1.x
UI's sign-in call (D51). Values with `/` in them (an MQTT user `api/test`, an
SSH key whose fingerprint has `/`, a Wi-Fi profile `apitest/slash`) are
removed through query parameters, because the OS image's nginx decodes `%2F`
in a path.

### Pages and actions

`clickthrough.mjs` in Chromium, against the hub's own nginx over Tailscale.

| Area | What is clicked |
|---|---|
| Home | arrange (move a card, hide a card, done), the layout saved and reset; start and stop an app from its card; dismiss the open-hub notice; "Stop Tailscale" asks first and warns that the page comes through Tailscale (cancelled) |
| Shell | sidebar collapse and expand; simple and advanced level from the sidebar and from a page; Ctrl+K, type, Enter |
| Phone (390×844) | bottom bar, the More sheet, no sideways scrolling |
| Apps | check for updates (`opkg update`); install Matterbridge from its page, stop, start, remove; reset a test app (Node-RED, installed for it), and the refusal for an app whose package does not ask for a reset; Zigbee2MQTT: watchdog, start with the hub, a setting saved to the database and `configuration.yaml` and put back, log and changelog tabs; Zeesm's own page inside the hub |
| Network | Wi-Fi: scan, radio off and on, join a network that does not exist (a clear message, no profile left); VPN: fill in and save, import a `.conf`, remove (only a test network routed); LTE: refresh, power on, reset the modem |
| Radios | write coordinator firmware 20250325 to the CC2652P from the page (30 s) |
| Updates | check now; the test channel (asks first) and back to stable; automatic updates on and off |
| General | a new host name, then the old one back; time zone searched, changed to another zone and put back |
| Sign-in and accounts | set a password; another browser is refused and shown the sign-in page; a wrong password is refused; sign in; sign out; add an account, change its password, remove it; stop asking for a password |
| Appearance and regional settings | Ukrainian and back; dark theme; imperial units; the theme button's cycle; preferences put back |
| MQTT | add and remove a broker account; port 1884 and back; with Zigbee2MQTT running, it reconnects after each save, and turning the password requirement on asks first (cancelled) |
| ESPHome | buzzer off and on; show the key; make a new key (the factory key put back); restart ESPHome |
| Backups | make and download one (21 KB); choose that file, its details are shown, restore; apps stop and start again, the daemon reopens the database; the database is identical afterwards |
| USB | host and back to device |
| SSH | root sign-in off and on; add and remove a key whose fingerprint contains `/` |
| Serial bridge | share `/dev/ttyS2` on a TCP port the hub does not share yet, check that the port accepts connections, start, stop, remove; a bridge that was stopped is left stopped |
| System | restart asks first; restart the hub: it answers again after 93 s and the open page reconnects by itself |
| Terminal | a command typed on the page runs as `smlight` |
| Files | new folder, an upload of 1.2 MB in pieces, rename, download (same size), delete the folder |
| Logs | open a log, filter, download |
| Services | restart stunnel (asks first); no Stop for sshd and no actions for the hub's own service; start and stop an app's service |
| First-run setup | on a hub made to look new: language, units, name, time zone, the password step skipped, detail level, "Go to my hub"; not offered again |

The Peripherals pages (Buzzer, Lights, Infrared remote, Buttons, UPS) are not
in the click-through. They are covered by `hardware_test.py` through the API, by `pages.spec.ts`, and by hand in the browser
against the hub: live data, translated effect names, no console errors.

These controls are left out on purpose, because they would cut the hub off or
cannot be undone on it: Tailscale "Log out" and a confirmed "Stop Tailscale";
saving an Ethernet change; installing an OS version;
restoring, deleting or downloading a factory backup (the development hub has
none).

### Apps

| App | Result |
|---|---|
| Matterbridge | installs in 22–23 s, starts and keeps running, its web page answers on 8283 (HTTPS 28283); start and stop from its page 1.4 s each; removed |
| Matterbridge Home Assistant and Shelly plugins | install in about 2 minutes each (they pull in Matterbridge), are not services, remove cleanly |
| Matterbridge Zigbee2MQTT plugin | installs and removes |
| Zigbee2MQTT | starts and stops from the home page and from its own page; stays connected through MQTT saves (D53); Stop then Start one second apart both succeed, in order |
| Z-Wave JS UI 11.21.0-1, installed through the API | its six security keys and its `enabled` switch are read-only on the Settings tab ("Set by the app. It can’t be changed here."); a `PATCH` with any of them answers 422 `invalid_value` on that field and leaves `settings.json` unchanged; the writable `port` saves (200) |

While an app starts or stops on its own, its page, its home card and Services
show a disabled "Starting…" or "Stopping…"; the hub waits up to 30 s for the
service to settle before it acts, else answers "busy".

### Radios

| Radio | Result |
|---|---|
| 1, CC2652P, coordinator 20250325 | flashes in 24 s; both image segments verified by the flasher |
| 2, EFR32MG21, factory coordinator 7.4.1.0 | fails, as with 1.x: the radio does not answer its bootloader after the reset pattern ("Failed to probe running application type"). The 1.x backend logs the same error on this hub |
| 3, ZG23 (Z-Wave) | not run: the update server offers no firmware for this chip |

### The hub's hardware

| Check | Result |
|---|---|
| ESPHome client (`smhubd --esphome 8`, ESPHome 2026.5.3 behind `smhub-broker`) | connects in 140 ms; finds the six entities by name (API 1.14): the light ring with 7 effects, Power LED, Blue LED, User Button, Factory Reset Button, the `play_rtttl` service; a second client at the same time disconnects neither |
| `hardware_test.py --sound` | settings merge, refusals and put-back; tokens (read, 403 on token management, 401 for a wrong or revoked one); the ring's colour, Pulse and Rainbow reported back, a brightness change while off turns it on, the look put back exactly; the blue LED; an infrared code saved, sent, renamed, exported and deleted, raw timings sent; a beep played ("Playing song Beep" in ESPHome's log) and a repeat dropped |
| The ring seen by a person | the colour order and single LEDs right; the seven effects (Pulse, Strobe, Scan, Color Wipe, Random, Fireworks, Rainbow) as described; the effect back after a restart of the daemon |
| The ring driven by the hub itself (the Light ring switch off on the ESPHome page, the hub restarted) | `/dev/spidev0.0` present, the light's owner `linux`, the other devices still `esphome`; the hub reports the ring's real state |
| The Light ring switch on again, the hub restarted | no `/dev/spidev0.0`, every owner `esphome`, connected; `hardware_test.py` passes |
| Infrared learning, a TV remote using RC-6 | learned as `rc6_0`, code `0x58`, 39 pulses; afterwards the decoders are off and no helper is left. Learning waits past captures of fewer than 8 pulses; no helper is left after a cancel or after the 30 s run out; "Listen for remotes" ends its helper when switched off |
| BTN1 and BTN2, pressed by a person | a short press is "short" 0.38–0.46 s after the release; two presses 0.33–0.39 s apart are "double"; a hold of 1.4–1.7 s is "long" at the release, and the page shows the real hold time; BTN2 held 6.5 s does nothing in the hub, and `smhub-reset-daemon` sees each BTN2 press and acts only on its 10 s hold |
| A button action, short press set to "switch the light ring" | the first press turns the ring on 0.39 s after the release, the second turns it off |
| Pages served by the hub (Buzzer, Lights, Infrared remote, Buttons, Accounts with tokens, System with Find my hub, the home page's Remote card) | live data, no console errors; `pages.spec.ts` for them and for ESPHome and the home page, both levels, phone and desktop: 28 of 28 |

### The UPS board

The UPS board page is in development builds only (`VITE_UPS=1` at build time
puts it in, `ui/src/shell/routes.ts`); the `/ups` API is in every build.

| Check | Result |
|---|---|
| Marking and unmarking the board through the API, nothing wired | not marked by default; marking it: `features.ups` true, `ups-i2c2` in `uEnv.txt` at once (the OS's `dtbo-watcher`), a scan before the bus is on 409; unmarking takes the overlay out of `uEnv.txt` and `features.ups` back to false |
| The UPS overlay, offline | `ups-i2c2.dtbo` applied with `fdtoverlay` to the hub's own device tree together with its ESPHome overlays: I2C2 `okay`, alias `i2c2` set, I2C4 still disabled |

### Sign-in and the factory account

Sign-in on and off (D41), checked on the hub by comparing 12-character
fingerprints of the stored hash, never a password: for another user name, for
the factory name and for a third name, sign-in on changes the factory hash
and keeps the old one aside, and the open API answers 401; sign-in off gives
the factory hash back and keeps nothing aside. 26 of 26; afterwards the same
accounts, security settings and factory hash as before.

### SD card

On the development hub (a model with a slot, no card), `features` reports
`"sdcard": false, "sd_slot": true`; the home page's storage card says "Not
inserted" and General says "No SD card inserted.".

### Measurements

The daemon, on the hub:

| What | Result | Build and method |
|---|---|---|
| Memory | RSS 6.8 MiB, 1.2 MiB of it the daemon's own (anonymous); 2 threads | release packages |
| Memory, idle | RSS 5.2 MiB, 1.2 MiB anonymous | builder-image build without the hardware modules, `measure.sh`; the hub's kernel has no `smaps`, so private memory is read as anonymous RSS |
| Memory, one browser connected | RSS 5.4 MiB, 1.5 MiB anonymous; peak RSS 6.6 MiB | the same |
| Memory with the hardware modules, ESPHome connected | RSS 5.7–5.9 MB, 1.1–1.2 MB its own, 2 threads | builder-image build |
| Threads | 2, idle and busy | every build |
| CPU, idle, no browser | 1 tick of 10 ms in 600 s: 0.002 %; with the hardware modules 0 ticks in 60 s | builder-image builds |
| CPU while the hub drives the ring | an effect 0.7–0.8 % of a core (25 frames a second); a steady colour is written once, then 0 ticks in 20 s | builder-image build, `/proc` over 20 s |
| Ready after the process starts | 325–366 ms; 35.1–35.5 s after the kernel starts (four restarts) | builder-image build; the kernel's uptime, not log times: after a restart the hub's clock starts from a saved time and runs behind until NTP sets it, within the first minute |
| A simple GET on the hub | 3.5 ms straight to smhubd, 5.6 ms through nginx (median of 20) | `measure.sh` |
| One full read of service state | 25 ms from `/run/openrc` (`rc-status -a` takes 0.31 s of the core on an idle hub) | builder-image build |
| The whole system after boot | 103 MB used of 488 MB | builder-image build without the hardware modules |
| Stripped binary | 6,218,008 bytes, static (builder-image build of 2.0.3-1). Of it, the hardware modules: encryption for ESPHome's API (`snow`: X25519, ChaCha20-Poly1305, SHA-256) 71 KB, `smhub_api::hw` 101 KB, the ESPHome client 10 KB, its tables 10 KB, the device code 5 KB, RTTTL 4 KB, tokens 4 KB; the rest is generic code under `tokio`, `serde` and `axum` | builder-image build, by symbol name in an unstripped build |
| Installed | 24 MB with the radio flasher | builder-image build without the hardware modules |

The web UI:

| What | Result | Method |
|---|---|---|
| First load, uncompressed as nginx sends it | 280 KB in 6 files (budget 400 KB) | `npm run build` size report |
| Requests before the home page is usable | 6 and one WebSocket, 271 KB | `load-timing.mjs`, empty cache |
| Requests while a page stays open 60 s | none (live data comes over the one WebSocket) | `load-timing.mjs` |
| Home page usable, empty browser cache | 0.22–0.40 s over the local network, 0.43–0.63 s over Tailscale | `load-timing.mjs`, 3 and 4 runs |
| Home page usable, warm cache | 0.30–0.50 s over the local network, 0.34–0.63 s over Tailscale | the same |
| First visit right after smhubd starts | 3.0 s: every cache on the hub is cold | the same |
| JavaScript heap of the home page | 2.4 MB after load, 2.8 MB once the live charts hold their 60 points; DOM nodes and listeners do not grow over four minutes | Chromium, after a forced collection |
| A language other than English | one download of its own file, loaded when chosen: 66–121 KB as built (Ukrainian 100 KB, Thai 121 KB, Chinese 66 KB) | `npm run build` |
| UI files on flash | 3.2 MB with all 31 languages; 0.97 MB with English and Ukrainian | `npm run build`, release build (no UPS page) |
| Accessibility | axe finds no WCAG 2.2 A or AA problem on any page, phone and desktop | `pages.spec.ts` |

"Usable" is `load-timing.mjs`'s point: the overall status and the apps card
show real content.

### 1.x and 2.0 side by side

The same hub runs 2.0, then 1.x (`smhub-services` 1.1.0, `smhub-ui` 1.0.6),
then 2.0 again (a builder-image build without the hardware modules). Each is
restarted, timed from the local network, and measured five minutes after its
kernel starts, with the same scripts (`boot_timing.sh`, `compare_run.sh`,
`compare.sh`, `compare-load.mjs`). The page with charts in English, Ukrainian
and Chinese is [report/index.html](report/index.html).

| What | 1.x | 2.0 |
|---|---|---|
| Kernel start to the page answering with data | 93.2 s | 43.8 s |
| Restart command to the page answering with data | 122.9 s | 73.2 s |
| Backend private memory / RSS / threads, 5 min after boot | 76.6 MiB / 95.4 MiB / 8 | 1.4 MiB / 5.1 MiB / 2 |
| Backend CPU, idle 300 s, no browser | 1.44 % | 0.003 % |
| Page ready, empty cache, local network, median of 5 | 3.35 s | 0.17 s |
| The same, browser CPU slowed 4× | 3.93 s | 0.45 s |
| First visit after the restart | 4.36 s | 2.91 s (0.16 s in a second try) |
| Requests / downloaded / other hosts | 34 / 2.7 MB / Google Fonts | 6 / 232 KB / none |
| Browser script time / JS heap | 331 ms / 11.4 MB | 23 ms / 4.4 MB |
| Hub CPU for 5 visits and 60 s open: backend / whole hub | 13.9 s / 18.1 s | 2.3 s / 6.3 s |
| Routes (median of 20): health, version or system, network, metrics, updates, radios | 9.3, 10.5, 835, 17.7, 565, 14.2 ms | 3.3, 4.9, 247, 5.0, 32.4, 123 ms |
| Installed backend / UI; packages to download | 153.4 / 2.7 MiB; 35.4 MiB | 26.7 / 0.9 MiB; 7.4 MiB |

Radios is the one slower route in 2.0: its answer also names the app that
holds each radio, found by scanning open files. `compare.sh` counts the
backend's own CPU and that of the commands it runs separately.

### 2.0.4: the December 1.x fixes

Checked on the development hub with the 2.0.4-1 packages; the rest of this
page still describes 2.0.3-1 where it names a version.

| Check | Result |
|---|---|
| `opkg install` of 2.0.4-1 over 2.0.3-1, no `--force` | 17 s; the database rows, `sshd_config` and `mosquitto.conf` unchanged; Tailscale and sshd up |
| WebSockets through nginx (http) and stunnel (https): `/ws/v2/events` and `/ws/v2/terminal` | `Origin` naming the hub: 101; no `Origin`, or `http://evil.example`: 403; a Bearer token without `Origin` reaches sign-in (401 for a wrong token); plain `GET`s with a foreign `Origin` still 200; the 1.x readiness address answers |
| SSH keys on the real sshd | a valid Ed25519 key: added, signs in as the device user; `ssh-ed25519 AAAA`, a key with options in front, `ssh-dss`, a type that does not match the blob, a no-break space as separator: all 422 with the reason |
| SSH lock-out rules | with password sign-in off: a password login is refused by sshd, the key signs in, deleting the last usable key is 422, turning public keys off too is 422; password sign-in back on, `sshd -T` confirms |
| `sshd_config` after the round of changes | only the toggled line changed, turned on in place (`#PasswordAuthentication yes` → `PasswordAuthentication yes`); mode and the rest of the file kept |
| Radio 1 (CC2652P, held by an app), flash with the current firmware | 35 s: the app stopped (`radio-1.stopped` and `radio-1.fw` written), flashed, the app started again, both files removed; a third flash 25 s |
| Daemon restarted while radio 1 was being written (1 %) | the daemon waited for the flash ("waiting up to 24 s"); `rc-service restart` returned after 20 s; no operation, helper or file left; the app running |
| Daemon restarted while a flash hung in the helper's probe (radio 2) | after 24 s the helper was stopped; restart returned after 25 s; nothing left behind |
| Start-up marker | with `radio-2.stopped` naming zigbee2mqtt and a leftover `radio-2.fw`, the restarted daemon started zigbee2mqtt, removed both files and logged it |
| Radio 2 (EFR32MG21) | still fails in the helper's probe, as recorded above for 2.0.3 and 1.x; the operation ends failed with the helper's message |
| MQTT page saved without a change | `mosquitto.conf` byte-identical; mosquitto kept running; the registry's system row `allow_anonymous` is `true` |
| `/etc` on the hub | no symlinked configuration file (`mtab` and `os-release` only), so replacing a file atomically changes no link |
| The UI in a browser on 2.0.4 | the live dot says Live; from the page, `/ws/v2/terminal` answers with the device user's prompt, `/ws/v2/logs/smhub-services` streams, `/ws/v2/events` opens; no console error |
| 1.1.1-1 / 1.0.7-1 from the feed, then 2.0.4 and back (`--force-downgrade` for 1.x) | to 1.1.1 in 2.5 min, its API after 46 s; to 2.0.4 in 17 s; rows kept each way |
| The factory account disabled in 1.1.1 (sign-in on, an owner account made there), then 2.0.4 | sign-in stays required; the disabled account is refused; the owner signs in; the account list marks the factory account as disabled |
| ... sign-in turned on in 2.0.4 with the factory account chosen | the account is active again and signs in |
| ... sign-in turned off in 2.0.4, then back to 1.1.1 | the factory account is active again with its own password; 1.1.1's own sign-in on the open hub answers 200 |


### 2.2.2-1~dev6: the check before the development channel

Every commit of 1.x since July 2026 was compared with 2.x; what was missing is in
this version.

| Check | Where | Result |
|---|---|---|
| Rust tests, lints, UI types, 30 languages | computer | 268 passed; no warnings |
| Browser suite in Chromium, desktop and phone | a stand-in hub | 152 passed, 32 skipped; "live details are turned off and on" fails there, as a stand-in has no running programs |
| The same in WebKit (Safari), desktop and iPhone | a stand-in hub | 152 passed, 32 skipped; the same one fails |
| A broker as 1.x up to 1.1.0 left it (password wanted, no accounts), then the update | SMHUB Essential, OS 1.0.3.beta1 | before: every client refused; after: an app on the hub connects without a password, a computer on the network does not reach the broker; a second start changes nothing |
| The same with Mosquitto 2 in a container, and "password wanted" chosen again later | computer | the same; the later choice stays |
| A line break in a bridge address | the hub | refused, the file untouched |
| Radio 2 (EFR32MG21) to Zigbee 9.1.2.0 and radio 1 (CC2652P) to ZEROSTACK 1.0.4, through the hub | the hub | both done, in 150 s and 35 s; each radio answers with the new version |
| Zigbee2MQTT 2.14.2 with that radio and that broker | the hub | started, connected to both |
| Update from 2.2.2-1~dev5 with the Apps page open, from a package feed; from 2.0.3-1 with `opkg install` | the hub | both fine; settings, 7 apps and the HTTPS entry as before |
| `api_write_test.py`, `hardware_test.py`, `radio-flash.py --check` | the hub | 132 and 36 checks, 0 failed; ok |
| Home, Apps, Updates, Radios, Peripherals, MQTT, SSH, ESPHome and System in a browser at both levels, and the live details | the hub | 38 passed |
| A setting changed at the daemon's first answer, in the middle of a package update, three times | the hub | the buttons, the LEDs' night times and all other saved settings stay |

Not checked: Firefox, OS 1.0.2 (no such hub was on), a Zigbee network with
devices on the new radio firmware, and Thread 3.1.2.0 for EFR32MG24.

### 2.2.2-1~dev5: the check before the development channel

Only the UI changed since ~dev4: two lists are complete at both levels.

| Check | Where | Result |
|---|---|---|
| UI types | computer | no errors |
| Update from 2.2.2-1~dev4 with `opkg install`, no `--force` | SMHUB Essential, OS 1.0.3.beta1 | fine; 9 apps and 3 HTTPS entries as before |
| The Apps page lists every package the hub knows, installed and available; the firmware of a radio with a test build in it | the same, phone and desktop | the same at both levels; the newest release is chosen at first; no accessibility finding |
| Home, Apps, Radios, Updates and System in a browser at both levels, and the live details | the same | 10 passed, and the live details on phone and desktop |

Not run again: the Rust tests, as no Rust code changed, and the browser tests of the other pages.

### 2.2.2-1~dev4: the check before the development channel

Only the address of the radio firmware list changed since ~dev3.

| Check | Where | Result |
|---|---|---|
| Rust tests, lints | computer | 261 passed; no warnings |
| Update from 2.2.2-1~dev3 with `opkg install`, no `--force` | SMHUB Essential, OS 1.0.3.beta1 | fine; 9 apps and 3 HTTPS entries as before |
| The firmware offered for each radio, compared with the server's current list | the same | exactly that list for CC2652P (8 coordinator versions, with ZEROSTACK 1.0.1 to 1.0.4) and EFR32MG21 |
| Home, Apps, Updates, Radios and System in a browser at both levels, and the live details | the same | 11 passed |
| `radio-flash.py --check` | the same | ok |
| Every file the lists name for CC2652P, CC2652P7, CC2674P10, EFR32MG21 and EFR32MG24 | computer | all download |

Not checked: a flash of the newly offered files.

### 2.2.2-1~dev3: the check before the development channel

~dev2 was not published; its changes are in ~dev3, and the two last rows were
checked with its packages.

| Check | Where | Result |
|---|---|---|
| Rust tests, lints, types, 30 languages | computer | 260 passed; no warnings |
| Browser suite | stand-ins | phone 75 and desktop 75 passed, 15 and 15 skipped; "live details are turned off and on" fails there, as a stand-in has no running programs |
| Update from 2.2.2-1~dev1 with the Apps page open, from a package feed, no `--force`; from 2.0.3-1 with `opkg install` | hub, OS 1.0.2 | both fine; settings, 8 apps and 2 HTTPS entries as before |
| `api_write_test.py`, `hardware_test.py` | hub, OS 1.0.2 | 129 and 33 checks, 0 failed |
| Home, Apps, Updates, Peripherals, ESPHome and System in a browser at both levels, the live details, the Community tab, an app's own translations | hub, OS 1.0.2 | 27 passed, 2 skipped, none failed |
| Update from 2.2.1-2 in the same way, then Home, desktop and phone; the list of community apps | hub, OS 1.0.3.beta1 | fine; a line for each temperature limit; the list is there |
| A community app from its author's release: install, settings, update, removal; the tab without internet and in German | SMHUB Premium, OS 1.0.2, a test build of the same code | all fine |
| The Community tab with 1,000 made-up apps | the same | 132 kB to the browser, 1.1 s, 2 MB more memory in the daemon |
| A community app written in Node.js | Nano MR4, OS 1.0.3.beta1, the same test build | runs as its own user, 45 MB; nothing left after its removal |
| `radio-flash.py --check`, which loads every library a flash needs | both hubs | ok |
| The notice about an open hub, closed in one browser | stand-in | gone there and in a second browser |
| Both radios of a Nano MR4 0.97 after a flash of radio 1 | Nano MR4, OS 1.0.3.beta1 | both answer; another flash or restart is refused meanwhile |

Not checked on a hub: a flash of an EFR32 radio on an Essential or a Premium with
OS 1.0.3.beta1, a Z-Wave module that changes its region, the 4G page during a
mobile connection, and a withdrawn community app.

### 2.2.2-1~dev1: the check before the development channel

| Check | Where | Result |
|---|---|---|
| Rust tests, lints, types, 30 languages, colour tones | computer | 247 passed; no warnings |
| Browser suite | stand-ins | phone 67 and desktop 67 passed, 19 and 19 skipped; "live details are turned off and on" fails there, as a stand-in has no running programs |
| Home after a power cut, with the limits of a made-up sensor, desktop and phone | stand-in | a line for each limit, the note is there, no errors on the page |
| Update from 2.2.1-2 with the Apps page open, from a package feed, no `--force` | hub, OS 1.0.2 | 2.2.2-1~dev1 is offered; the page says "smhub-services updated to 2.2.2-1~dev1", then offers to load the new page; volume, mute and event sounds as before |
| Update from 2.0.3-1 with `opkg install`, no `--force` | hub, OS 1.0.2 | exit 0; 8 apps and 2 HTTPS entries as before |
| `api_write_test.py`, `hardware_test.py` | hub, OS 1.0.2 | 127 and 33 checks, 0 failed |
| Home, Apps, Updates, Peripherals, ESPHome and System in a browser at both levels, and the live details | hub, OS 1.0.2 | 25 passed, 2 skipped, none failed |
| Update from 2.2.1-2 in the same way, then Home, desktop and phone | hub, OS 1.0.3.beta1 | 56.7 °C, a line each for 95, 105 and 115 °C; the note about the last restart is there; no errors on the page |
| `opkg compare-versions` | both hubs | 2.2.1-2 < 2.2.2-1~dev1 < 2.2.2-1~dev2 < 2.2.2-1 |

Not checked: a click on the note on a hub (its request is), Nano hubs. Known: on
OS 1.0.3.beta1 an EFR32 radio cannot be flashed, as the flasher's libraries lack a
file that OS 1.0.2 brought; 2.2.2-1~dev3 has it.

### Home: the temperature's limits, and the note about a restart

Against a stand-in hub on a computer, with a made-up thermal zone as the next OS
has it (passive at 95 and 105 °C, critical at 115 °C) and a daemon that was killed
and started again in another boot.

| Check | Result |
|---|---|
| Rust tests, lints | 243 passed; no warnings |
| The limits with live details on | three dashed lines 10 px apart in a chart of the size of the others, their values below; light, dark, phone, large text, Fahrenheit |
| The limits with live details off, or on an OS without the sensor | none in the API, none on the page |
| After a power cut | "Everything is running", with the note "The hub started again at ..."; a click says what it may have been, and the note is gone in every browser, also after the daemon starts again |
| The next power cut | has a note of its own; a restart that was asked for has none |
| Browser suite, phone and desktop | 134 passed, 38 skipped; "live details are turned off and on" fails on the stand-in with and without these changes, as it has no services whose programs could be listed |

### 2.2.1: opkg's list read while opkg writes it

An update starts the daemon while opkg still runs, and opkg rewrites its list of
installed packages in place at the end. On a calm hub that is 63 to 84 ms after
the daemon is ready (80 to 548 ms with a busy processor), in the moment the
daemon reads the list. An app that is lost has no HTTPS page, no settings page
and no line on the Services page; it keeps running.

The service was started with a list that cannot be true, which was made whole
right after it had been read. 8 apps and 2 HTTPS entries are right:

| List at the start | 2.2.0, 12 s after the list is whole | 2.2.1 |
|---|---|---|
| Empty | 0 apps, 0 entries | 8 and 2, also while the list is empty |
| Cut off in the middle | 5 and 1 | 8 and 2, also while it is cut off |
| Without `smhub-services` | 7 and 2 | 8 and 2, also while it is incomplete |

2.2.0 stayed like that in 10 of 10 runs until the service was started again;
2.2.1 lost nothing in 9 of 9. When the list became whole about a second later,
after the daemon had begun to watch it, 2.2.0 put itself right within 5 s.

| Check | Result |
|---|---|
| 31 installs of 2.2.0-1 over itself, 8 of them with a busy processor | nothing lost: the moment is short |
| The same 31 installs with 2.2.1-1 | nothing lost |
| A hub left with 0 apps and 0 entries on 2.2.0-1, then updated to 2.2.1-1 | 8 apps and 2 entries again |

The fault was first seen on a second hub, after its update from 2.1.0-1 to
2.1.1-1. Not checked: other orders of the two packages in one command.

### 2.2.1-2: the check before the release

The released packages. What needs a hub ran on the development hub with OS 1.0.2,
in about 8 minutes; the rest ran on a computer, the browser tests there against
stand-in hubs.

| Check | Where | Result |
|---|---|---|
| Rust tests, lints, types, 30 languages | computer | 242 passed; no warnings |
| Browser suite | stand-ins | phone 71 and desktop 71 passed, a Nano 28, OS 1.0.2 36; "live details are turned off and on" fails there, as a stand-in has no running programs, and passes on the hub |
| `clickthrough.mjs`, the steps the change touches | stand-in | 11 checks, 0 failed, also with the page from the built package |
| Sounds of all presets and three melodies | computer | the same samples as 2.2.1-1, 25,179,840 bytes |
| Update from 2.2.1-1 and from 2.2.0-1 with the Apps page open, from a package feed, no `--force` | hub | 2.2.1-2 is offered; the page says "smhub-services updated to 2.2.1-2", then offers to load the new page |
| The same with the version shown as before | stand-in | the page says that the update did not complete, although it did |
| Volume, mute and event sounds saved by 2.2.1-1 | hub | the same after the update |
| `api_write_test.py`, all 16 steps | hub | 129 checks, 0 failed |
| `hardware_test.py` | hub | 33 checks, 0 failed |
| Home, Apps, Updates, Peripherals, ESPHome and System in a browser at both levels, and the live details | hub | 25 passed, 2 skipped, none failed |
| Settings, the apps table, the HTTPS entries and the package feeds afterwards | hub | as before |

Not checked: the Audio page on a hub with a sound card, a restart of the hub,
Nano and Nano MR hubs.

### 2.2.1: the complete check before the release

The released packages, on the development hub with OS 1.0.2.

| Check | Result |
|---|---|
| Rust tests, lints | 244 passed; no warnings |
| Types, 30 languages, colour tones | pass |
| `opkg install` of 2.2.1-1 over 2.2.0-1, no `--force` | exit 0 |
| `api_write_test.py`, all 16 steps | 126 checks, 0 failed |
| `hardware_test.py` | 34 checks, 0 failed |
| Browser tests against the hub's own UI | 158 passed, 14 skipped, none failed, 9.1 minutes |
| `clickthrough.mjs`, 18 steps with real clicks | 73 checks, 0 failed; the hub answers 93 s after "Restart" on the page |
| Back to 2.2.0-1 | exit 0; settings, services and files as before |

What 2.2.0's check leaves out was left out here too.

### 2.2.0: the complete check before the release

The released packages, on the development hub with OS 1.0.2, which has neither the
sound card nor the temperature sensor.

| Check | Result |
|---|---|
| Rust tests, lints | 240 passed; no warnings |
| Types, 30 languages, colour tones, types against the contract | pass |
| `opkg install` of 2.2.0-1 over 2.1.1-1, no `--force` | exit 0; the API answers after some seconds |
| `api_write_test.py`, all 16 steps | 124 checks, 0 failed |
| `hardware_test.py` | 34 checks, 0 failed; the speaker and the microphone are refused with a reason, and the Audio page is not listed |
| Browser tests against the hub's own UI | 158 passed, 14 skipped, none failed, 9.2 minutes |
| `clickthrough.mjs`, 18 steps with real clicks | 73 checks, 0 failed; the hub answers 91 s after "Restart" on the page |
| Back to 2.1.1-1 | exit 0; settings, services and files as before |

The click-through leaves out the steps that start Zigbee2MQTT, install every app
or flash a radio: on this hub the radio belongs to another program. Not checked
with these packages: the Audio page and the temperature on a hub that has them
(checked with earlier builds on a test build of the OS), going back to 1.x (no
format that 1.x reads has changed since 2.1.1), Nano and Nano MR.

### 2.2.0: opening a network page

On the development hub, OS 1.0.2, calm, with a client that subscribes to
`network`, `wifi` and `vpn` as the Wi-Fi page does.

| | 2.1.1 | 2.2.0 |
|---|---|---|
| `nmcli` commands at the opening, the monitor included | 13 | 7 |
| New processes and threads | 61 to 65 | 35 |
| Processor, the first 6 s | 46 to 51 % | 27 % |
| States sent to the page | 6, each resource twice | 3 |
| Processor while the page stays open | 1.5 to 3.0 %, no new process | 1.1 to 1.4 %, no new process |

The second reading was set off by the greeting of `nmcli monitor`,
"NetworkManager is running", 0.2 s after its start. Only a greeting in the first
line is passed over: when NetworkManager itself restarts, the same words come
after others, and the states are read again (seen with NetworkManager 1.52 in a
container, not on the hub, whose network must stay up).

### 2.2.0: restarting a radio

Checked on the development hub, OS 1.0.2, with a listener on the port of radio 1
(CC2652P with ZNP firmware), which reports its own start.

| Check | Result |
|---|---|
| `POST /radios/1/reset`, five times, no app on the port | each time the chip sent its start message (`SYS_RESET_IND`) and answered a ping after it, as before it |
| The same with the serial bridge holding the port | the bridge was stopped and started again; a ping through it was answered before and after |
| A program started over SSH holding the port | before the fix the hub took the SSH server for the app, stopped it and started it again; now the SSH server is left alone |
| An app that crashes in a loop, on a stand-in hub | stopped, the reset line pulsed, started; when the start fails, the operation fails and says so; a stopped app stays stopped |
| Browser tests of the Radios and ESPHome pages against the hub | pass in both sizes |

Not checked: a radio that has really stopped answering (GitHub issue 14); Silicon
Labs radios, Nano and Nano MR, whose lines are the ones the openthread package
pulses; both radios of a Nano MR5.

### 2.1.1: the hotspot

2.1.0 with four changes to the Wi-Fi hotspot. Checked on the development hub
with a test build of the OS that can run a hotspot; no released OS can. The
hotspot was on and one phone had joined it.

| Check | Result |
|---|---|
| The Wi-Fi page open for 30 s, 2.1.0 | processor 69.9 % busy, 405 new processes |
| The same, 2.1.1 | 2.1 % busy, no new process; 1.7 % with no page open; the password is on the page each time |
| `opkg install` of 2.1.1-1 | exit 0; the phone stayed joined; services as before |
| Hotspot switched off and on five times through the API | each time off and on air as asked, always with the same password |
| `api_write_test.py`, all 16 steps | 123 checks, 0 failed |
| Browser tests against the hub's own UI | 154 passed, 4 skipped; one test failed in both sizes, because it looks for the list of networks, which the page hides while the hotspot is on; with the hotspot off it passes |
| The hub after it | configuration files, services, settings and 23 API reads as before |

The published packages on the same hub with the released OS 1.0.2, which has no
hotspot:

| Check | Result |
|---|---|
| The install commands of updates.smlight.tech and GitHub, each from 2.1.0-1 | 2.1.1-1 after 16 and 17 s; run again, the first says there is nothing to do |
| The Wi-Fi page opened | about 4 s of work: 13 `nmcli` commands, half of the processor |
| The Wi-Fi page open for 2 minutes after that | 1.8 to 2.6 % of the processor, no new process; 1.7 and 1.8 % with no page open; the same right after an installation |
| `api_write_test.py`, all 16 steps | 121 checks, 0 failed |
| Browser tests against the hub's own UI | 152 passed, 8 skipped, none failed, 8.8 minutes |

Not checked: a hub with a failing NetworkManager, which is covered by tests in
the code only.

### 2.1.0: install as an app, live traffic, memory and CPU by app, the boot record

Checked on the development hub with the 2.1.0-1 packages, against 2.0.4-1 on
the same hub the same night. The daemon's CPU is read from `/proc/<pid>/stat`
(`utime` + `stime`, ticks of 10 ms); "the dashboard open" is a real Chromium
on the home page, which is what starts the 3 s metrics reading (D17).

| Check | Result |
|---|---|
| `opkg install` of 2.1.0-1 over 2.0.4-1, no `--force` | 11 s; data and configuration unchanged; Tailscale and sshd up |
| `/manifest.json` and the icons through nginx | 200, `application/json`; the 192 and 512 px icons, the maskable icon and the Apple touch icon 200, `image/png` |
| Install as an app | Chrome 159 on Windows offers "Install" and opens the UI in its own window, from the development machine's `localhost`. Not tried on a phone, and not over the hub's plain `http://` address |
| `duplex` of the wired interface | `full`, as `/sys/class/net/eth0/duplex` reads |
| Traffic totals | `rx_bytes` and `tx_bytes` of each interface equal `/proc/net/dev` at the same moment; `lo` is left out |
| Traffic rates | null in the first reading, a figure from the second; the Network card shows both directions and a sparkline per interface (wired 2 kB/s down, 1.5 kB/s up on the idle hub) |
| Memory per service | equals the resident memory of the service's processes summed by hand from `/proc`: Tailscale 74.9 MB in 2 processes, the broker 6.8 MB in 2, mosquitto 3.6 MB in 1 |
| The "By app" list | installed apps by name, `smhub-services` as "SMHUB web interface", everything else as "Linux system"; at the advanced level that row opens into its services |
| "SMHUB web interface" | 7.6 MB with no page open: the daemon 6.3 MB and OpenRC's supervisor 1 MB. 16.7 MB in 3 processes while a page is open: `nmcli monitor`, which the daemon runs only then, holds 8.9 MB |
| The rows add up to more than "Memory used" | yes, by design and said on the card: the kernel has no `smaps`, so each program's shared pages count in full in every program that maps them. On this hub the rows sum to about 300 MB with 169 MB used, most of it an app of 13 processes that share one binary |
| CPU of the daemon, no page open | 0 to 1 tick in 60 s, as 2.0.4: nothing is read while nobody looks |
| CPU of the daemon, the dashboard open | 0.34 % of the core (48 ticks in 140 s); 2.0.4: 0.10 % (6 ticks in 60 s) |
| One metrics reading | 7 ms when the process list comes from memory, about 60 ms when it is read again (at most every 10 s); 2.0.4: 5.3 ms |
| Memory of the daemon | RSS 5.7 MB idle, 6.1 MB with the dashboard open; 2.0.4: 5.9 and 6.1 MB |
| Browser tests against the hub's own UI, final packages | 146 passed, 4 skipped, none failed, in one pass of 7.9 minutes: every page at both levels, the dialogs and the shell tests, desktop and phone; no accessibility finding |

Why the process list is read at most every 10 s: on this hub opening one
`/proc/<pid>/stat` costs about 0.33 ms, and there are about 150 processes, 77
of them kernel threads. Read in every 3 s reading, that was 2.0 % of the core
(127 ms a reading). Kernel threads hold no memory of their own and are read
once a minute; the services' process ids are kept until OpenRC's records
change.

The boot record, on the same hub with the packages built from the final
code. Times "after the kernel starts" are the kernel's uptime
(`/proc/uptime`), read by the daemon at the moment named.

| Check | Result |
|---|---|
| The update itself (the daemon starts in a running boot) | one row for the running boot, without a ready time (`ready_s` is null); no restart counted |
| `rc-service smhub-services restart`, and a package update later in a boot | no new row; the log says `boot record at stop: runlevel default, planned false`; the counts do not move |
| Restart from the page (Settings → System → Restart the hub) | the boot that ended is marked planned by the API call; the new boot: ready after 35.4 s, `api-ready` at 43.7 s; "Restarts, last 30 days" one more, none unexpected |
| `reboot` over SSH | the boot that ended is marked planned from OpenRC's runlevel at the stop signal, with its uptime to the second (416.8 s); ready after 35.1 s, `api-ready` at 43.5 s |
| `reboot -f` over SSH | on this OS it still stops the services (the daemon got its stop signal 5 s later), so it is a planned restart, and is recorded as one; ready after 35.1 s |
| A restart the software does not see coming (`echo b > /proc/sysrq-trigger` after `sync`: the kernel restarts at once) | the boot that ended stays not planned; the new boot counts as unexpected: "4, 1 unexpected" on the card, and Home says "One thing needs your attention: The hub restarted unexpectedly at 4:20 AM"; ready after 35.5 s |
| The time of that restart | right (02:20:18 UTC, 13 s after the command) although the hub's clock still showed 02:17 when the daemon started: the API takes it from the clock at the time of asking |
| The hub's clock at start | after a clean restart it starts where it stopped, about 33 s behind; after the forced one 3 minutes behind (the time is saved now and then, not at a crash); NTP sets it within the first minute (the API gave the right time 62 to 66 s after the kernel started) |
| Everything else after each of the four restarts | the same OS slot, both slots good, boot counters unchanged; every service, app, radio, kernel module and the hardware report as before the first one |
| The heartbeat, 30 minutes after the daemon started | one write at an uptime of 1,835.8 s: the row's latest uptime, and the boot's start set right (02:17:22 from the saved clock became 02:20:18) |
| What one heartbeat writes to flash | 68 KiB: 50 such updates on a copy of the database on the same partition wrote 6,816 and 6,808 sectors of 512 bytes, with nothing written in the idle seconds after. 48 a day make 3.3 MiB |
| A pulled plug (power off for about 10 s; on an OS test build) | the boot that was cut stays not planned and the new one counts as unexpected: "20, 1 unexpected" on the card, and Home says "One thing needs your attention: The hub restarted unexpectedly at" the time the hub came back (06:55:11 UTC); ready after 35.7 s, `api-ready` at 44.0 s |
| The clock and the record after the pulled plug | the hub started with the time of its last clean shutdown, 2 h 22 min behind, and NTP set it between 54 and 56 s after the kernel started; the time in the warning was right all the same. The new boot got its own row by the kernel's boot id: by the clock its start was stored 32 s from the start of the boot before. `uptime_longest_s` holds the cut boot's last heartbeat, 7,229 s of about 8,500 s: a power cut is known to the last half hour |
| Everything else after the pulled plug | the same OS slot, both slots good, boot counters unchanged, services as before; the data partition recovered its last writes at mount, no file system or storage errors in the kernel log |

Where the 35 s go on this hub (kernel log and OpenRC's log of one boot): the
kernel hands over to init at 4.4 s, udev starts at 11.5 s, the Wi-Fi module
is up at 16 s, the second core's firmware at 25 s, and OpenRC starts
`smhub-services` at 34.8 s; the daemon answers 0.35 s later. The OS's
`api-ready` service starts after that and passes at once.

### 2.1.0: the packages as built for release

The packages built from the final code, installed on the development hub over
the build of the section above. They add the Wi-Fi hotspot (hidden where the
OS cannot run one), the add-on modules line and the dialog correction below;
the daemon is the one the second hub got.

| Check | Result |
|---|---|
| `opkg install --force-reinstall` | exit 0; no new boot row; services, files, tables and 23 API reads as before, plus the hotspot fields |
| The hotspot on an OS image that cannot run one | `features.hotspot` is false and the section is not shown; `PATCH /wifi` with a hotspot answers 501 `not_supported` and changes nothing |
| Add-on module detection across a restart of the daemon | the same before and after: 4G and Z-Wave fitted, PoE not |
| `api_write_test.py`, 15 of its 16 steps (not the Zigbee2MQTT settings) | 112 checks, 0 failed, with the install and removal of Matterbridge |
| Browser tests against the hub's own UI | 150 passed, 8 skipped, none failed, in one pass of 8.4 minutes; no accessibility finding |
| `clickthrough.mjs`, 17 of its steps | 69 checks, 0 failed: apps (check for updates; install, start, stop, remove), Wi-Fi, VPN, General, Appearance and regional settings, MQTT, ESPHome, serial bridge, terminal, files, logs, command palette, phone layout, sign-in and accounts, System |
| The serial bridge's file (D58) on the hub | two ports written in ser2net's own format: both accept connections after the save, and again after stop and start |
| Restart from the page | answers again after 94 s and the open page reconnects; the boot that ended is marked planned; ready after 36.0 s, `api-ready` at 44.3 s; "25, 1 unexpected" |
| To 1.1.1-1 / 1.0.7-1 from the feed and back (`--force-downgrade` for 1.x) | to 1.1.1 in about 2 min, its API after 42 s, its own sign-in on the open hub 200, its page 200; back to 2.1.0-1 in about 10 s, answering at once; the Python environment removed again |
| The database over that round trip | every table the same, apart from `updated_at` on the two app rows that every start of the daemon writes; no boot row added |
| The hub after all of it | as found, compared against a snapshot: services, network profiles, `sshd_config`, `mosquitto.conf`, Zigbee2MQTT's file, tables, preferences. One more planned restart in the boot record; the serial bridge's file rewritten by its save with the same one port |

The click-through found one defect, corrected in these packages: text entered
in the instant the hidden-network dialog opens stayed on screen but was wiped
from the dialog's state, so Connect stayed disabled; the hotspot dialog had
the same pattern and would have saved the old name. No person types that
fast. A script does, and tripped on it once in eight runs. The browser test
"a dialog keeps what is typed in the instant it opens" fails on the build
before and passes on this one.

`clickthrough.mjs` is corrected in five places, where it assumed things that
no longer hold or that a hub in use does not have: the time zone list has each
zone once (`UTC`, not `Etc/UTC`), so the step changes to another zone and
back to the hub's own; the preview shows 1.5 km in feet, not miles; Home's
heading after sign-in may be "One thing needs your attention"; the serial
bridge step takes a TCP port the hub does not share yet, and leaves a bridge
that was stopped stopped (a save restarts ser2net and so starts it); and a
failed click in the Wi-Fi step no longer ends the whole run later.

### 2.1.0: the packages with the hotspot channel set

The packages built after the hotspot got its fixed channel (D61). Compared file
by file with the build of the section above, only the daemon and the changelog
differ. Installed on the development hub, on the released OS 1.0.2.

| Check | Result |
|---|---|
| An OS update to a test build before this, whose package step updates packages from the feed | it left the 2.1.0-1 packages and their daemon in place; the six restarts around it are all recorded as planned |
| `opkg install --force-reinstall` | exit 0; the daemon is the new one; no new boot row |
| `api_write_test.py`, 15 of its 16 steps | 110 checks, 0 failed |
| The hub after it | configuration files the same byte for byte; services, tables, settings and 23 API reads as before |
| The channel itself, with the released packages on a test build of OS 1.0.3 that can run a hotspot | as computed from the name, the same in the profile and in `iw dev wlan0 info`: 6 for the hub's default name, 11 for "SMHUB", 1 for "Hub 4", 6 for "Hub 1" |

### 2.1.0: the owner of an app's settings file, and live app and network details

The last two changes before the release: saving an app's settings keeps the
file's owner (GitHub issue 17), and the network rates and the use by app are
read only while "Live app and network details" is on (D62). Checked on the
development hub, on OS 1.0.2.

| Check | Result |
|---|---|
| Issue 17 with the build before, Zigbee2MQTT stopped, its file only for its owner to read (0600) | one save of its settings: the file belongs to root, and the device user, as whom Zigbee2MQTT runs, cannot read it |
| The same file when the new build starts | given back to the owner of its folder, with a line in the log; the device user can read it |
| A save with the new build | the owner and the mode stay |
| `api_write_test.py`, all 16 steps | 125 checks, 0 failed; `configuration.yaml` and `mosquitto.conf` the same byte for byte; Zigbee2MQTT not started by any of it |
| The setting on a hub that never had it | off: no traffic, no programs |
| The daemon's CPU while the metrics are read every 3 s, as an open page makes it do | on 0.35 and 0.36 % of the core, off 0.13 and 0.15 % (21 and 22, 8 and 9 ticks of 10 ms in about 60 s); a reading answers in 12.4 ms on, 5.5 ms off |
| Browser tests against the hub's own UI, final packages | 152 passed, 8 skipped, none failed, in one pass of 8.6 minutes; they turn the setting on through its notice, cancel it once, and turn it off in the settings |
| The hub after it | configuration files the same byte for byte; services, tables, settings and 23 API reads as before |

### 2.1.0: two hubs without power for two hours

Both hubs of the sections around this one lost power at the same moment, for
just under two hours, with the packages installed: the development hub while it
ran, the second hub while it was shutting down for a restart.

| Check | Result |
|---|---|
| The development hub's data | packages, network profiles, `sshd_config`, `mosquitto.conf`, the serial bridge's file, Zigbee2MQTT's file and the 1.x tables as before the cut; both databases pass SQLite's integrity check; 23 API reads as before, apart from the boot record, an IPv6 address and the Wi-Fi networks in range |
| The daemon's start | ready after 35.6 s, `api-ready` at 44.0 s, no warning in its log |
| The boot record of the hub that was cut while running | "26, 2 unexpected"; the time it came back is right (12:19:28 UTC), although the hub's clock started more than two hours behind |
| The stored start of that boot | 10:11:12 UTC from the saved clock, corrected to 12:19:27 by the half-hour write at an uptime of 1,836 s |
| The boot record of the hub that was cut during a restart | the restart had been asked for, so the boot counts as planned: "2, none unexpected"; ready after 35.5 s |
| `api_write_test.py` afterwards, 15 of its 16 steps | 108 checks, 0 failed (two checks for each log file, and the logs are in RAM, so there are fewer right after a start) |
| Browser tests afterwards, against the hub's own UI | 150 passed, 8 skipped, none failed |
| `clickthrough.mjs` afterwards, 17 of its steps in one pass | 70 checks, 0 failed, ending with a restart from the page: it answers again after 91 s, the open page reconnects by itself, and the record counts the restart as planned ("27, 2 unexpected") |
| The development hub after all of it | configuration files the same byte for byte, every setting as before the tests |

The OS's `net-online` service gave up at this start: it waits 30 s for an
answer from the internet, and the Ethernet link was up only 43.6 s after the
kernel started. `factory-reset-online` needs it and did not run, which changes
nothing unless a factory reset is pending.

### 2.1.0 on a second hub: the update from 2.0.0-2

The 2.1.0-1 packages as they were one commit earlier (without the dialog
correction; the same daemon) on a second hub that had never run anything
newer than 2.0.0-2 from the development feed: an Essential on the 1.0.2 release,
with the stock MQTT configuration, the factory time zone, no sign-in, and an
app in daily use that is not from the feed. Nothing on it was prepared for
the test.

| Check | Result |
|---|---|
| `opkg install` of 2.1.0-1 over 2.0.0-2, no `--force` | exit 0; the daemon stopped for 7 s and answered 0.5 s after its start; no restart of the hub |
| Data and the OS after the update | every table of `backend.db` the same but one row (below); `sshd_config`, `mosquitto.conf`, the feed configuration and the network profiles byte for byte the same; every service in the state it had; the other app answered throughout |
| The one row that changed | the registry's system row `allow_anonymous` went from `false` to `true`, which is what the stock `mosquitto.conf` does (no listener line: local only, anonymous) and what the MQTT page now shows; the file itself is untouched |
| The daemon's own database | from format 2 to 3: the `boots` table with one row for the running boot, without a ready time |
| API reads, 23 of them, before and after | the same values; new are `service` per app, `duplex` per interface, `system.boot`, the `hotspot` and `module_slots` features; `root_login` is `on` where it was `true`; the USB list no longer shows the controller's own root hub |
| `api_write_test.py`, 13 of its 16 steps | 0 failed. Left out on this hub: the MQTT step and the Zigbee2MQTT settings step, which rewrite files that are still as shipped here, and the app install |
| WebSockets through nginx and stunnel | open with the page's own `Origin`, over `http` and `https`; refused with 403 without an `Origin` and from another site |
| The factory time zone | the image ships `Etc/UTC`. It is shown and kept as it is; saved again after another zone it becomes `UTC`, the same zone under the name the list has |
| Browser tests against the hub's own UI | 148 passed, 8 skipped, none failed, in one pass of 8.1 minutes; no accessibility finding. Skipped: the four of every run (first-run setup on both projects, the palette's keyboard shortcut on a phone, the phone navigation on a desktop) and the hotspot dialog at both levels on both projects, because this OS image cannot run a hotspot |
| The OS release list after the daemon's restart | empty until the first check a few minutes later, then the same six releases as before |
| The hub after the tests | as found, compared against a snapshot taken before the install: services, files, tables (test rows put back), time zone; no restart of the hub; the other app answered throughout |

The test itself had four faults that this hub showed, now corrected in
`api_write_test.py`: its WebSockets sent no `Origin` (refused since D43); it
expected a zone under an old name to come back letter for letter; it left the
theme column that 1.x reads on "dark" when the hub's theme was automatic; and
it took the feed channel from the wrong place in the answer, so a hub on the
development channel would have been left on the stable one. It now switches
to the other channel and back.

### 2.2.0: the processor's temperature

Checked on the development hub with a build of 2.2.0-1, on a test build of OS
1.0.3 that has the sensor (a thermal zone of the type `soc-thermal`).

| Check | Result |
|---|---|
| `soc_temperature` against the kernel's value, read just before and after | the same to a tenth of a degree, five times out of five, 58.1 to 59.1 °C |
| Home | the figure with its chart while "Live app and network details" is on, one line under Processor while it is off; the browser tests for both pass on the hub, phone and desktop |
| What it costs | nothing that can be measured: 9 ticks of 10 ms in 20 readings and 5.7 ms for an answer, against 8 and 9 ticks and 5.5 ms without it; one read of the sensor takes about 0.4 ms |
| An OS without the sensor | null in the API and no line on the page, in a browser against a local daemon; not run on a hub |

### 2.1.0: the 1.x issues that also apply to 2.x

Checked on the development hub with 2.1.0-1 packages built from the commit
that merged these fixes, through the API and over SSH. The hub's state was
saved first and put back afterwards. Three later changes are not checked on
the hub: a reset that keeps the "start with the hub" choice, the row of a
package removed when no feed lists it, and the preview of the factory backup.

| Check | Result |
|---|---|
| "Reset app" for Tailscale, the hub's own package and an app whose package does not ask for it | 403, nothing stopped, no folder touched; only Zigbee2MQTT reports `can_reset` |
| Zigbee2MQTT reset (it was stopped) | 200 in 3 s; its data folder holds only the package's default configuration, owned by the device user; it stayed stopped. Its setup script put the service back into the default runlevel, which is why a reset now puts that choice back |
| Dry run of a backup 1.x made on this hub | accepted: four folders, none skipped; the hub's GNU tar is 1.35 |
| Restore of a backup made by the OS's `factory-reset --backup-only` | the hub's settings, Zigbee2MQTT's data and Tailscale's state emptied and written again in 12 s; the apps, the broker and Tailscale stopped and started; the daemon restarted; the hub stayed reachable |
| Dry run of a backup that names `/etc`, a folder under `/opt/firmware`, an installed app's folder and the folder of an app that is not installed | `/etc` and the `/opt/firmware` folder skipped as system; the other two accepted |
| Dry run of a backup with a file under `/usr/bin` that its metadata does not name | 422 with the file's name; nothing changed |
| MQTT page with a second listener added by hand to `mosquitto.conf` | port 1883 to 1884: only the first listener's line changed, the second listener and its option kept, both ports listening; back to 1883: the file byte-identical again |
| MQTT page with a port that is taken | 422 `mqtt_not_started`; the previous file back and the broker running on it |
| Root sign-in over SSH: key only, off, on | `sshd -T` says `prohibit-password`, `no`, `yes`; one line changed in place each time, `sshd_config` byte-identical after the round; key only together with key sign-in off: 422 on `root_login` |
| File manager: saving through a link that leads nowhere, and through one that leads to `/etc` | 403 both; no file made, the target unchanged; a link inside the folder saves and reads |
| A folder download the client drops after 2 s (19 MB folder) | no `tar` process left |
| Serial bridge with one device twice, and one TCP port twice | 422 on the second entry's field; the settings unchanged |
| USB page | lists the external hub only; `lsusb` also shows the controller's root hub |
| A list file of a feed that is not configured | its package is not offered; with the feed configured it is; without both it is gone |
| A package that appears in opkg's status outside the UI (one a feed lists) | its settings show their defaults within seconds and a save answers 200, with no restart of the daemon; removed from the status, its row is not installed and its HTTPS entry is gone |
| Restart and power off while a radio flash runs | 409 `busy` for both; the hub did not restart |
| The restart note in `/run` (written by hand) | `/run` is a tmpfs; `restart_pending` reports the version, still after a restart of the daemon, and not once the file is gone |
| Home, "This hub" | "Add-on modules: 4G, Z-Wave, and PoE" |

Not checked on a hub: a flash to another kind of firmware (the hub's only
working radio carries a Zigbee network), an OS update for the restart note,
the embedded page waiting for its app and following the theme (no app with a
page was running), the message after updating smhub-services from the UI (no
newer version in a feed), a restore of an uploaded backup for real, and the
question before a modem reset.

## Coverage against 1.x

Every page of the 1.x UI (`frontend/src`) is compared with the 2.0 UI and API
by reading the code on both sides.

Not counted, because 1.x users never reach them or they do nothing: the
design mock-ups under `frontend/archive/**` and `Settings/UnderDev.jsx` (no
route reaches them; they read and write a mock JSON document, not the hub),
which include 1.x's infrared, audio, buzzer, button, service LED and SD card
pages; Settings entries marked `status: "dev"` (its menu filters them out);
the social links (they point to `#`); the header's module, battery and network
popovers (never drawn); Settings → Apps (no data, no save).

### Pages

| Area | 1.x | 2.0 |
|---|---|---|
| Sign-in | sign in, sign out, a hub without a password | the sign-in page; Settings → Accounts |
| Header and sidebar | update dot and popover, OS update progress, restart after an OS update | navigation badges, the hub's notices, Updates |
| | theme and language switches | the theme button beside the account; Appearance; Regional settings |
| | the hub's clock on every page | Home and Settings → System |
| | pages, embedded apps, Console, Files | sidebar (Terminal and Files at the advanced level) |
| | restart, hardware revision, OS version | Settings → System |
| Factory backup | prompt, restore, download, delete | the prompt in the first-run setup; Settings → Backups |
| Dashboard | show, hide, reorder cards | Home, arrange; the layout is saved on the hub |
| | service status | Home's apps card; Tools → Services (advanced) |
| | CPU, memory, uptime, load | Home (load at the advanced level) |
| | storage, SD card | Home |
| | add-on modules fitted (4G, Z-Wave, PoE) | Home's system card, Settings → System |
| | network interfaces (IPv4, IPv6, MAC) | Home, Network (MAC at the advanced level) |
| | USB mode and devices | Peripherals → USB (advanced); no home card |
| | model, host name, radios | Home |
| Settings | sign-in on and off, change a password | Settings → Accounts |
| | host name, time zone, advanced mode, SD card config | Settings → General; the level is per user |
| | backups: include home, extra folders, create, restore | Settings → Backups (extra folders advanced) |
| | MQTT: users, port, other devices, anonymous, bridge, log | Settings → MQTT (port, bridge and log advanced) |
| | WireGuard: status, connect, every field | Network → VPN (keepalive and preshared key advanced; the endpoint is one host:port field) |
| | Wi-Fi: status, scan, connect (hidden, security, static IP), disconnect, forget | Network → Wi-Fi (static IP advanced) |
| | Ethernet: status, addresses, DNS, MTU, autoconnect | Network → Ethernet |
| | LTE: presence, registration, signal, APN, start on boot, LED, power, reset | Network → LTE (reset advanced) |
| | ESPHome: switches, Bluetooth proxy, view, make or enter a key, restart | Settings → ESPHome |
| | serial bridge | Settings → Serial bridge (advanced) |
| | updates: channel, automatic updates, OS versions, install, restart | Updates (older versions advanced) |
| | radios: type, version, mode or region, firmware list, flash, IEEE address | Radios (port and IEEE address advanced) |
| Apps | store: search, sections, install, upgrade, check, upgrade all | Apps |
| | an app: remove, start with the hub, watchdog, sidebar, links, start, stop, restart | the app's page |
| | settings form with read-only fields locked, reset app, changelog, logs | the app's page |
| | Tailscale and OpenThread panels | the app's page |
| | an app inside the hub: wait, status, logs, start | `/open/<app>` |
| Tools | web terminal | Tools → Terminal (advanced) |
| | files: browse, upload, new folder, rename, move, delete, download, edit, view | Tools → Files (advanced) |

### Hardware

| Hardware | 1.x | 2.0 |
|---|---|---|
| Infrared receiver and transmitter | no page | Peripherals → Infrared remote: learn, send, rename, export, listen for remotes; `/ir` for Home Assistant and scripts (with a token) |
| 3.5 mm audio | no page | Peripherals → Audio: sounds and hub events on the speaker (the right side only), volume, mute; listed where the OS has the sound card, which OS 1.0.2 has not. Sounds heard on one hub with a test build of the OS |
| Buzzer | a switch on the ESPHome page (it gives PWM3 to the second core) | the same switch; Peripherals → Buzzer: event sounds, quiet hours, mute, own melodies |
| Light ring | a switch on the ESPHome page (SPI0) | the same switch; Peripherals → Lights: colour, brightness, effects, hub events, night mode |
| User I2C, ADC1, ADC2 | the I2C switch on the ESPHome page; ADC overlays kept from settings, no switch | the same |
| Service LEDs | no page; ESPHome drives them | Peripherals → Lights, through ESPHome; all off, night mode |
| Buttons | no page; holding BTN2 for 10 s resets the hub (the OS's reset program) | Peripherals → Buttons: actions on a short, double or long press; the 10 s factory reset is unchanged |
| SD card | usage on the dashboard, a Files root, "SD card config" on General | the same three; a model with a slot says when no card is inserted |
| 4G modem | power on, reset, LED switch, status | the same, on Network → LTE |
| UPS board | in the dashboard's module list (read from a line) | Peripherals → UPS, marked by the user (D57), in development builds only; not in the release |

### Callers of API v1

2.0 answers two API v1 addresses: `GET /api/v1/login/user-session`, which the
OS image's readiness check asks, and `POST /api/v1/login/cookie`, which a
cached 1.x UI calls to sign in (D51). Every other `/api/v1/` route is gone,
including the unauthenticated `/api/v1/gpio/*`. Among SMLIGHT's software with
source, only the readiness check calls API v1. `smhub-broker`'s source and
scripts on users' own machines cannot be searched
([plan.md](plan.md#open-questions), question 2).

## What 2.0 does not do that 1.x does

Checked against `ui/src`, `api/openapi.yaml` and `crates/`.

1. **No "Z-Wave module installed" on Z-Wave JS UI's page** (1.x:
   `pages/Packages/AppDetail.jsx`).
2. **Fewer Wi-Fi details.** 1.x shows the channel, the signal in dBm, the
   maximum bit rate and the BSSID column of a scan (`pages/Settings/Wifi.jsx`).
   2.0 shows signal bars and the band; the API has no fields for the rest.
3. **The ESPHome page's log link is not filtered** to the second core's lines
   (advanced level). The link passes `filter=smhub-rtos`, but the Logs page
   reads only `name`.
4. **No list of which apps' data a backup will hold before it is made**
   (1.x: `pages/Settings/Backups.jsx`). 2.0 lists the apps only for a backup
   file that is chosen for restore.
5. **The factory backup's file name and apps are not shown**
   (1.x: `components/FactoryBackupModal.jsx`). The API's `FactoryBackup` has
   the date and size only.
6. **Files: no selecting several at once** for delete, download or move
   (advanced level; 1.x: `pages/FileManager.jsx`).

## Known issues

### In 2.0

- The first visit right after smhubd starts takes 3.0 s, over the 1 s target
  in [vision.md](vision.md#targets): every cache on the hub is cold. Every
  other visit measured meets it.
- Each language file is 66–121 KB as built, over the 40 KB target per
  language.
- The hub cannot read back an infrared code it sends itself: the kernel's
  sender driver (`gpio-ir-tx`) keeps interrupts off while it sends (79 ms for
  one NEC code), so the hub's own receiver sees one late edge.
- Flashing radio 2 (EFR32MG21) fails on the development hub, as it does with
  1.x (see [Radios](#radios)).

### Going back to 1.x

- 1.x's serial bridge page reads the ser2net file 2.0 writes (D58) through a
  YAML reader that refuses repeated keys: with one port it writes its own map
  again, which the hub's ser2net refuses, as it does with 1.x alone; with two
  or more ports its save fails until the ports are removed. ser2net itself
  keeps working from 2.0's file.
- 1.x's MQTT page, saved once, writes `allow_anonymous false` into the OS
  image's broker file, and Zigbee2MQTT as installed then cannot
  connect (D53). This is 1.x's own behaviour.

### In the OS

These come from the OS image and affect hubs with 1.x and 2.0 alike.

- **A powered 4G modem without mobile data takes the hub off the internet.**
  A restart does not cut the built-in modem's (A76XX) power, so it comes up
  as a USB network (`eth1`, RNDIS). NetworkManager gives its default route
  priority 100, ahead of the Ethernet cable's 101, and without mobile data
  that route goes nowhere: the hub has no internet, and Tailscale, which needs
  its control server after a restart, shows "logged out" (its state is
  intact). Powering the modem off with the OS's own sequence (`modem-power`,
  `gpioset -t 100ms,2500ms,0 4g_power=0`) brings the route, the internet and
  Tailscale back within seconds. The modem's network should rank below
  Ethernet and Wi-Fi unless the user chooses LTE. The LTE page's power on and
  reset leave the modem powered.
- **OS 1.0.2 and older have no audio driver**, so the 3.5 mm socket cannot be
  used there.
- **nginx sends the UI files without cache headers**, so a browser can keep an
  outdated `index.html` for days after an update. 2.0 finds its way to the new
  UI by itself (D51).
- **The Nano's `nano-leds` service may drive the wrong lines.** It opens
  `gpiochip2` on OS versions after 0.8.0, while the LED lines are on
  `gpiochip3` on the development hub. This is read from the code; no Nano is
  tested.
- **The status LEDs' state at boot is not always explained.** ESPHome on the
  second core owns `led_pwr` and `led_cus` and restores their saved state at
  each start; nothing else drives them on an Essential or Premium hub. Both
  can come up on at boot where the saved state has one on (seen once on the
  development hub); the cause is not known.

## Not verified yet

What [plan.md](plan.md#before-the-stable-channel) requires before the stable
channel, and what the tests above leave out:

- **Other models:** SMHUB Premium, Nano and Nano MR, and other hardware
  revisions. Everything above is from one SMHUB Essential.
- **Other OS versions** than 1.0.2, and an OS update with 2.0 installed.
- **The oldest supported 1.x version:** upgrade and going back are tested
  from 1.1.0-1 and 1.0.6-1 only.
- **Real setups:** hubs with sign-in on, apps holding data, Wi-Fi, VPN and LTE
  configured; every row of [what must not break](vision.md#what-must-not-break)
  after the update and after going back.
- **Backups across versions:** a 1.x backup fully restored on 2.0 (2.0's
  restore check reads one), and a 2.0 backup restored on 1.x.
- **A factory reset** with 2.0 installed, and restoring a factory backup.
- **Browsers other than Chromium:** Firefox, and Safari on a real Mac and iPhone;
  the browser suite passes in its engine, WebKit, as desktop and as iPhone.
- **A complete click-through on the release packages.** Its complete pass is
  of a build without the Peripherals section and the Regional settings page.
- **Other store apps:** Node-RED, Z-Wave JS UI's full cycle, OpenThread and
  PicoClaw are not run through `clickthrough.mjs`'s every-app step.
- **Install as an app on a phone:** the manifest and icons are served and
  Chrome on a computer installs the UI; Android and iPhone, over the hub's
  plain `http://` address, are not tried.
- **Radio 3 (Z-Wave):** no firmware is offered for it.
- **The serial bridge's file format (D58) with kept entries on a hub:** two
  ports open on the hub; three ports and a hand-edited file's kept entries
  are checked with ser2net 4.3.11 (Debian 12, which refuses 1.x's file as the
  hub does) and 4.6.4 (Alpine) only.
- **Night mode and quiet hours by the hub's local time:** checked with smhubd
  in a container at `TZ=IST-5:30`, not on a hub.
- **The UPS board's I2C bus after a restart** with the overlay applied: the
  overlay is checked offline only.
- **The hardware, further:** a learned infrared code sent to the device it
  came from; the LEDs switched by the hub itself (needs a hub without the
  ESPHome firmware); the button's other actions (a sound, an infrared code, a
  call to an address); the buzzer played by the hub itself; the sounds heard
  by a person.
- **A visible response within 100 ms** of a tap or click is not measured on
  its own.
- **Saving an Ethernet change, logging Tailscale out** and **installing an
  OS version** from the UI: left out on purpose (see
  [Pages and actions](#pages-and-actions)).

## Translations

The UI has 31 languages. English is the source text. Ukrainian is the other
language of the 1.x UI. The other 29 are machine translations (D36):
Bulgarian, Chinese (simplified), Croatian, Czech, Danish, Dutch, Estonian,
Finnish, French, German, Swiss German (made from German with "ss" for "ß";
nothing else differs), Greek, Hebrew, Hungarian, Italian, Japanese, Korean,
Latvian, Lithuanian, Norwegian Bokmål, Polish, Portuguese (Portugal),
Romanian, Serbian (Latin), Slovak, Slovenian, Spanish, Swedish and Thai. No
native speaker has read them.

Every file passes `ui/scripts/check-locale.mjs`: 1,413 texts each, the same
keys and placeholders as English, exactly the plural forms the language uses.
Hebrew lays out right to left; values inside a sentence are bidi isolates and
number spans take their own direction, so "1:40 PM" and "175 MB" read
correctly. Which languages need a native review before the stable release is
an open question ([plan.md](plan.md#open-questions), question 4).

### Points to check first

The translators' doubts, across languages:

- **"hub"** is the most frequent word and its choice shapes the whole file
  (see the table). Settle it first.
- **"Factory backup"** (`backups.factory`) reads literally as "a backup made
  at the factory", while it is the copy kept from before the last factory
  reset. Most translators wrote "backup from before the reset". Saying that in
  English too, then aligning the others, would remove the doubt.
- **"Radios"** is "radio modules" or similar in most languages, because the
  plain word reads as a broadcast radio.
- **"Core version"** (`sys.core`) reads as the Linux kernel in several
  languages; the label may need other wording.
- **MQTT terms** (broker, topics, clean session, bridge) are often kept in
  English by the communities; the translators differ.
- **Product names** are kept as they are, including Ethernet, Bluetooth and
  Wi-Fi, even where the OS uses a local word (German "WLAN", Chinese
  以太网/蓝牙).
- **"Light ring"** is the term on the Lights page and on the ESPHome page's
  switch alike.
- **"Revoke"** (a token) needs its own word where "Cancel" or "Undo" already
  take the obvious one (Bulgarian, Chinese, Latvian, Lithuanian, Hebrew).
- **"Learn a button"** reads as the user learning in several languages; most
  translators wrote "memorise" or "read" a button.
- **"Colour wipe", "Chime", "Quiet hours"** and the raw infrared "timings"
  have no settled terms.
- **API "token"**: some languages keep the loanword, others use a local word
  (Estonian "tõend", Finnish "tunnus", Greek "διακριτικό", Hebrew "אסימון",
  Latvian "marķieris", Lithuanian "prieigos raktas").
- **The LEDs** are "LED", "lights" or "indicators" depending on the language;
  French and Dutch say "voyant" / "lampje" for a status LED in some texts.
- Lithuanian shortens the infrared page's name to "IR pultas" for the menu.

### Per language

| Language | File | "hub" | Points to check |
|---|---|---|---|
| Bulgarian | `bg.json` | хъб | formal address; "Версия на ядрото" (core version) may read as the kernel; "feed section" has no standard term |
| Chinese (simplified) | `zh.json` | 网关 (gateway); the IP gateway is 默认网关 | 中枢 is the alternative for hub; MQTT broker → MQTT 服务器; APN example `cmnet` |
| Croatian | `hr.json` | čvorište | "one" forms keep `{count}` (they also cover 21, 31…); firmware → firmver; USB host → domaćin |
| Czech | `cs.json` | hub (declined) | centrála is the alternative; formal "vy"; "Nahrát firmware" also means upload |
| Danish | `da.json` | hubben | "du"; Download/Upload kept as loanwords; "Emner" for MQTT topics |
| Dutch | `nl.json` | hub | "je"; hyphenated compounds ("app-lijst"); "Brug" for bridge |
| Estonian | `et.json` | keskus | MQTT broker → vahendaja; update → uuendus |
| Finnish | `fi.json` | keskitin | broker → välittäjä; upload → Lähetä, download → Lataa |
| French | `fr.json` | hub | "vous", French spacing before : ; ? !; firmware → micrologiciel; upload → Importer |
| German | `de.json` | Hub | "Sie"; radios → Funkmodule; "Wi-Fi" kept although "WLAN" is usual |
| Swiss German | `de-ch.json` | Hub | German with "ss" for "ß"; nothing else differs |
| Greek | `el.json` | κόμβος (also means "node") | κεντρική μονάδα is clearer but long; radios → Πομποδέκτες |
| Hebrew | `he.json` | רכזת | right to left; gender-neutral forms; "port" → יציאה; app names masculine |
| Hungarian | `hu.json` | hub | formal "Ön"; Advanced → Haladó; router wording differs in one place |
| Italian | `it.json` | hub | "tu"; app names feminine, services masculine; "Live" → In diretta |
| Japanese | `ja.json` | ハブ | radios → 無線モジュール; update アップデート vs refresh 更新 |
| Korean | `ko.json` | 허브 | password → 비밀번호; radios → 무선 모듈; firmware "install" wording |
| Latvian | `lv.json` | centrmezgls | firmware → aparātprogrammatūra (long); "one" forms keep `{count}` |
| Lithuanian | `lt.json` | centralė | firmware → mikroprograma; "one" forms keep `{count}` |
| Norwegian Bokmål | `nb.json` | huben | "du"; broker kept; Swap → Vekselminne |
| Polish | `pl.json` | hub (declined) | firmware → oprogramowanie; radios → Moduły radiowe; "feed section" |
| Portuguese (Portugal) | `pt.json` | hub | "a app"; download → Transferir; "Ligar" means both connect and power on |
| Romanian | `ro.json` | hub (hubul) | formal; Cancel and Undo both "Anulați"; MQTT topics → Topicuri |
| Serbian (Latin) | `sr-latn.json` | čvorište | "hab" is the loanword alternative; "one" forms keep `{count}`; Settings → Podešavanja |
| Slovak | `sk.json` | centrála (feminine) | "hub" avoided: its case forms read as "mouth/mushroom" in Slovak; logs → denníky |
| Slovenian | `sl.json` | središče | firmware → programska oprema; "one" forms keep `{count}` except `dash.allApps`; sign in → Prijava |
| Spanish | `es.json` | hub | "tú"; Agregar, Configuración; buzzer → zumbador |
| Swedish | `sv.json` | hubben | "återställ" means both restore and reset; broker kept; topics → Ämnen |
| Thai | `th.json` | ฮับ | radios → โมดูลวิทยุ; logs → ล็อก (บันทึก is Save); no "?" in questions |
