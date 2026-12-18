## v2.2.1-1
_released on 20261219, development channel_

* No change; released together with smhub-services 2.2.1

## v2.2.0-1
_released on 20261218, development channel_

* Peripherals → Audio on SMHUB Essential and Premium, on hubs whose OS has the sound card: volume, mute and a test sound, the hub's sounds on the speaker, where each hub event sounds, and the microphone with a live level and a short test recording
* Apps and Updates say which hub version an update needs when this hub is older
* Buzzer: "Playing" no longer stays on the page after Stop
* Sliders stay where they are let go instead of jumping back for a moment, and take quick presses of the arrow keys
* Home: the temperature of the processor, in the unit the user chose, on hubs whose OS measures it; with a small chart while live app and network details are on
* Radios: a Restart button brings back a radio that an app cannot reach
* Radios: says when no firmware has been published for a choice yet, as for Z-Wave today
* Settings → ESPHome: the Bluetooth choices were the wrong way round. "Bluetooth proxy" is now the one that Home Assistant can use; if you chose it before, choose it again
* Settings → System: no "Power off" any more, because the hub cannot switch its own power off; to turn the hub off, unplug it
* Terminal: the line that says a session has ended is easier to read

## v2.1.1-1
_released on 20261218, development channel_

* No change; released together with smhub-services 2.1.1

## v2.1.0-1
_released on 20261218, development channel_

* Install as an app: the web UI has a web app manifest and icons, so a phone's home screen and a PC's app list show SMHUB with its own name and icon
* Network: each connection shows its download and upload rate live, with a small chart; the network pages add the totals and the duplex mode
* Performance: memory and CPU by app, next to the web interface itself and the Linux system
* Live app and network details: a switch on Home and in Settings → General shows the network rates and the use by app; it is off at first, and says what it costs before it turns them on
* This hub: the restarts of the last 30 days, the unexpected ones counted apart (advanced level); Home warns for a day after an unexpected restart
* Apps: "Reset app" is offered only for apps that ask for it, and its dialog says it erases the app's settings, data and paired devices
* Apps: real product names (Zigbee2MQTT, Node-RED, Z-Wave JS UI); installed community apps are marked; the changelog shows the two newest entries first; a homepage is a link only when it is a web address
* Apps: an app's page inside the hub waits until the app answers; Zigbee2MQTT and Z-Wave JS UI follow the hub's light or dark theme; after updating smhub-services the page says whether the update finished
* App settings: example values, length limits and the package's own error texts; fields that do not apply are hidden
* Backups: before a restore the page lists the folders that will be left untouched, and again afterwards
* Radios: choosing firmware of another kind warns that the app using the radio stops working and stays stopped
* Updates: "Restart to finish the update" on the Updates page, Home and the menu until the hub restarts; restarting or powering off during an update, a radio flash or a restore asks first
* Settings: three choices for root sign-in over SSH; an ESPHome key can be pasted or typed; Reset modem asks first
* Home's system card and Settings → System list the fitted add-on modules (4G, Z-Wave, PoE)
* Network → Wi-Fi: a Hotspot section on hubs whose OS can run one: the hub's own Wi-Fi network for opening the hub without a router, with its name, password and address
* Backups: before the factory backup is restored, the page shows its date, its apps and the folders that will be left untouched

## v2.0.4-1
_released on 20261218, development channel_

* SSH: the last key cannot be removed while password sign-in is off, and the page says why; the key check accepts only the hub's key types
* Accounts: disabled accounts are marked
* Radios: a flash that is still finishing after 99% says so

## v2.0.3-1
_released on 20261122_

* New web UI: Simple and Advanced levels, live data, 31 languages with local formats for numbers, units and dates, light and dark themes
* Pages for the hub's own hardware: buzzer, light ring and LEDs, night mode, infrared remote and buttons
* Small and fast: about 230 KB to open the first page, works on phones and computers
* Reloads itself when the hub has a newer version installed, even from a browser cache

## v1.0.5-1
_TL released on 20260713_

* Support multi line topics in mosquitto mqtt

## v1.0.4-1
_TL released on 20260710_

* Add settings page to configure ser2net and control service
* Check USB mode before enabling 4G modem. Switches to host mode if required
* Show reboot notification after OTA update reboot
* Keep track of OTA progress even when navigating away from updates page

## v1.0.3-1
_TL released on 20260530_

* Add settings page for ESPHome
* Add modal dialog to restart after save app settings
* Various UI style improvements and polish

## v1.0.2-1
_TL released on 20260530_

* Show direct links for apps with iframe
* add description to picoclaw app controls
* Zigbee2MQTT theme, follows smhub setting dark theme
* Various UI style improvements and polish

## v1.0.1-1
_TL released on 20260527_

* Fix and polish dark theme styling across the entire UI, which was previously broken.
* Fix rendering of app control toggles
* Use backend iframe proxy for port allocation
* Fix rendering of OS update markdown changelogs
* Fix filtering of pre-release OS updates display
* Add desciption field to settings forms

## v1.0.0-1
_TL released on 20260519_

* Rename package from smhub-web to smhub-ui
* Add some missing translations for Apps settings forms
* Add advanced mode toggle on general settings page
* Introduce schema driven Status Card and Actions
* Add frontend integration for tailscale app
* Add show-in-sidebar option for Apps with iframe

## v0.3.2-1
__TL released on 20260319_

* Dynamically show installed Apps in Sidebar menu
* Allow setting IEEE Address when flashing Zigbee firmware
* Enable flashed on Zwave radio
* Integrate file manager

## v0.3.1-1
__TL released on 20260314_

* Add Reset Config button to apps (zigbee2mqtt)
* Sort apps on apps overview page
* Add Restart button on App Controls page


## v0.3.0-1
__TL released on 20260214_

* Ensure proper handling when sorting debian style versions
* Add Backups page for user data backup/restore (requires OS 0.9.6)
* Notify reboot required after OTA in status widget

## v0.2.25-1
__TL released on 20260214_

* Support zigbee2mqtt watchdog
* Fix clock to display in set timezone
* Colour theme improvements

## v0.2.24-1
__TL released on 20260128__

* Fix bug when saving z2m settings
* Fix sidebar hamburg button

## v0.2.23-1
__TL released on 20260101__

* Increase timeout while waiting for flasher to load

## v0.2.22-1
__TL released on 20260101__

* Temporarily disable ethernet static IP setting until bug is fixed

## v0.2.21-1
__TL released on 20251225__

* Update radio page for nanomr devices

## v0.2.20-1
__TL released on 20251220__

* Fix iframe app status when app not running

## v0.2.19-1
__TL released on 20251220__

* Save radio mode and version after flashing
* Fix iFrame loading after using restart app button
* Display settings pages based on device model
* Add update status widget for available os + apps
* Adjust time estimation for smhub-services update

## v0.2.18-1
__TL released on 20251212__

* Fix mosquitto settings pages and bridge mode
* Fix saving numbers in app settings
* Improve app settings config forms

## v0.2.16-1
__TL released on 20251124__

* Update radio page to support flashing NanoMg24
* Display model in sidebar
* Update some default settings for z2m. 
* Display app status on apps settings page
* Progress bar for OS updates
* Add changelogs for OS updates

## v0.2.15-1
__TL released on 20251120__

* Enable flashing CC radio
* Improved handling of progress bar and error messages on radio flashers
* Iframe improvements and added App Logs and Restart Buttons
* App control fixes for Run/Stop buttons
* Fix for logs that were rendered in "Title Case"

## v0.2.14-1
__TL released on 20251114__

* Add suport for flashing EFR32 radio
* Add warning on apps page if OS update is available
* Block individual apps upgrade if OS metadata set

## v0.2.13-1
__TL released on 20251110__
* Fix handling of OS dev channel updates
* Fix channel field in z2m config
* Fix autostart and logs of openthread app


## v0.2.12-1
__TL released on 20251107__

* Add support for changing Timezone
* Display if zwave module is installed
* Bug fixes for status on LTE page

## v0.2.11-1
__TL released on 20251104__

* Add Ethernet page
* Add Lte page for 4g internet

## v0.2.10-1
__TL released on 20251030__

* Add Wifi Page to configure connections
* Add USB page for usb mode and list devices
* Set hostname on General Page
* Wireguard now suppors hostnames/ipv4 and ipv6

## v0.2.9-1
__TL released on 20251022__

* Add Wireguard VPN Client
* Add reboot button to sidebar

## v0.2.8-1
__TL released on 20251019__

* Remove interface setting

## v0.2.6-1
__TL released on 20251019__

* Add settings page for Mosquitto MQTT
* Load settings from database (we need this to properly handle rewriting changed settings to config file)

## v0.2.5-1
__TL released on 20251013__

* Add Web Terminal

## v0.2.4-1
__TL released on 20251012__

* Support application logs
* Refresh button to update available packages

## v0.2.0-1
__TL released on 20251011__

* Support System OS Upgrades

## v0.1.9-1
__TL released on 20251008__

* Fix firmware version in sidebar

## v0.1.7-1
__TL released on 20250925__

* Fix iframe loading
* Proxy iframe content over https

## v0.1.6-1
__TL released on 20250925__

* Allow access over https://smhub.local
* Fix access over http://<IP>
* Remove service file and use nginx instead

## v0.1.3-1
__TL released on 20250922__

* Enable autologin
* Authentication Settings Page 
* Fix websockets with autologin

## v0.1.0-9
__TL released on 20250911__

* Autologin frontend

## v0.1.0-8
__TL released on 20250911__

* Various fixes

## v0.1.0-7
__TL released on 20250707__

* Fixes for apps install, uninstall and run

## v0.1.0-5
__TL released on 20250707__

* Add schema file

## v0.1.0-4
__TL released on 20250707__

* Bundle SMHUB frontend as package
