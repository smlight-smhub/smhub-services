## v2.2.1-1
_released on 20261219, development channel_

* After an update the hub could treat its apps as not installed, and an app's secure (https) page could stop working, until the next restart. Fixed. Installing this version also puts a hub right that is in this state

## v2.2.0-1
_released on 20261218, development channel_

* Metrics report the temperature of the processor chip where the OS has its sensor, which OS 1.0.2 does not
* Audio on SMHUB Essential and Premium, where the OS has the sound card, which OS 1.0.2 does not: the 3.5 mm socket plays the hub's sounds and melodies, with volume and mute, under the buzzer's rules; each hub event can sound on the buzzer, the speaker or both; the microphone's gain, its level and a test recording that never leaves the hub
* Buttons: a sound can play on the buzzer, the speaker or both
* Sounds that are asked for at the same moment play in the order they came
* Apps: an update that needs a newer hub version is not counted or tried, and the answer says which version it needs
* Radios: a radio that stopped answering can be restarted through its reset line; the app that uses it is stopped and started again
* Radios: flashing or restarting a radio no longer stops the SSH server or the hub's own service when somebody's program, started over SSH or in the terminal, has the radio's port open
* Network: opening a page that shows the network reads it once instead of twice

## v2.1.1-1
_released on 20261218, development channel_

Two faults of 2.1.0 around the Wi-Fi hotspot. They could show only on a hub whose OS can run a hotspot, which no released OS can.

* Wi-Fi: on a hub with a hotspot, an open Network, Wi-Fi or VPN page no longer keeps the processor busy
* Wi-Fi: saving the hotspot's settings no longer gives it a new password when NetworkManager does not tell the one it has; the change is refused instead

## v2.1.0-1
_released on 20261218, development channel_

* Metrics report the traffic of each network interface, with the current rate, and say whether an Ethernet link is full or half duplex
* Metrics report memory and CPU per service, and each app names its service
* Live app and network details: the traffic and the use per service are read only while this setting is on; it is off until somebody turns it on
* The hub keeps a record of each boot: how soon it was ready, its longest run, and the restarts of the last 30 days, the unexpected ones (power cut, crash) counted apart
* Apps: only an app whose package asks for it (Zigbee2MQTT, Node-RED) can be reset; every other app and the hub's own packages are refused
* Backups: a restore writes only into the home folder, apps' data folders and the saved extra folders; any other folder a backup names is left untouched and reported, a backup holding files outside its folders is refused, and API tokens cannot restore
* Radio flashing: after firmware of another kind (Zigbee, Thread, Z-Wave) is written, the app that used the radio stays stopped instead of being started against firmware it cannot use
* Power: a restart or power-off is refused while an update, a radio flash or a restore runs, unless it is forced
* Updates: after a hub update is installed the hub reports "restart to finish" until it restarts and no longer offers that version; a hub whose OS does not report its version claims no update and marks no app incompatible
* Apps: only versions from configured feeds are offered, and an install or update that changed nothing is reported as failed; an app installed over SSH gets its settings and HTTPS port without a restart; a homepage is passed on only when it is a web address
* App settings: length limits are checked, and an optional number can be cleared
* File manager: a cancelled folder download stops its tar; nothing is written through a link that leads nowhere or outside its folders
* MQTT: saving changes only the first listener and bridge and keeps every other line; a broker that does not start with the new settings gets its old ones back
* SSH: root sign-in can be on, key only or off
* Serial bridge: one serial device or TCP port cannot be shared twice
* USB: the hub's own root hubs are not listed
* System: the fitted add-on modules (4G, Z-Wave, PoE) are reported
* Wi-Fi: the hub can run its own hotspot (WPA2, off by default) where the OS has what it needs, which OS 1.0.2 does not yet; devices on the hotspot reach the hub only
* Wi-Fi: the hotspot uses channel 1, 6 or 11, which phones of every region can see
* App settings: saving keeps the owner of the app's settings file. 2.0.3 gave Zigbee2MQTT's file to root, so Zigbee2MQTT could not start again; such a file is repaired when the service starts
* Apps: a reset keeps whether the app starts with the hub; a removed package that no feed lists no longer keeps its HTTPS entry
* Backups: the factory backup's restore has a dry run, and a request it cannot read is refused instead of restored
* System: a fitted add-on module (4G, Z-Wave, PoE) is no longer reported as missing for ten minutes after one failed read of its detection line

## v2.0.4-1
_released on 20261218, development channel_

* Sign-in: the hub's WebSockets (live data, terminal, logs) accept connections only from the hub's own pages, as 1.x does since 1.1.1
* SSH: only a well-formed key counts; the last key cannot be removed while password sign-in is off; sshd_config is replaced atomically and put back when sshd does not restart
* Accounts: an account disabled in 1.1.1 becomes active again when it is chosen for sign-in
* Radio flashing: a flash helper that stops answering is ended after 120 s (15 min in all) before the app is started again; a flash interrupted by a restart of the service is cleaned up and the app it stopped is started again
* MQTT: an explicit allow_anonymous false without a listener line is kept
* Nano and Nano MR: the serial-port correction also reaches the app's configuration file

## v2.0.3-1
_released on 20261122_

* New core daemon smhubd, written in Rust: starts in under a second and uses a few MiB of memory
* The hub's own hardware: buzzer, light ring and LEDs, night mode, infrared remote and buttons
* New API v2 with live updates over one event connection; API v1 is gone except the readiness check
* Same database, app settings, backups, updates and factory reset as 1.x
* Radio flashing keeps the vendor flashers in a helper that runs only while flashing
* The services that keep the hub reachable (network, SSH, web server) cannot be stopped from the services list; they and Tailscale stay up during a backup

## v1.1.0-1
_TL released on 20260713_

* Support app provided icons
* rebuilds for buildroot 2026.05.x

## v1.0.8-1
_TL released on 20260713_

* Support multi-line config options

## v1.0.7-1
_TL released on 20260713_

* Fix futher process mapping for openrc app status

## v1.0.6-1
_TL released on 20260712_

* Fix setting esphome encryption key on Nano devices
* Fix syncing app autostart status on openrc 

## v1.0.5-1
_TL released on 20260710_

* Add support for configuring ser2net service controls
* Fix openthread app running status
* Fix bug when setting timezone from the web ui


## v1.0.4-1
_TL released on 20260606_

* Fix error on saving mosquito MQTT settings
* Handle combined update channel settings, os and app channels will always remain in sync
* Sync rtos settings on startup
* Fixes for log history and log export
* Fix invalid ieee error when flashing cc2652

## v1.0.3-1
_TL released on 20260529_

* Ensure correct Risc-V uv binary installed into venv
* fix service detection when flashing devices from radio page
* Provide Openthread status data for frontend

## v1.0.2-1
_TL released on 20260527_

* Add iframe proxy for dynamic port configuration
* resolve user backup/restore missing xz module

## v1.0.1-1
_TL released on 20260520_

* Fix error syncing config source for apps


## v1.0.0-1
_TL released on 20260519_

* Rename references to smhub-web package, now smhub-ui
* Dynamic config settings now stored in schema.json files
* Update default db to latest schema
* provide tailscale integration
* List dev firmware for radio updates
* Show-in-sidebar db setting
* Fix postinst when upgrade changes python ABI

## v0.2.13-1
_TL released on 20260320_

* Add Network Manager connection events (websocket)
* Add support for setting IEEE when flashing radios
* Fix bug in EFR radio flasher
* Add backend for File Manager
* Enable flashing Zwave radio
* Improve fetching Apps status data
* Bump universal-silabs-flasher v1.0.2
* Migrate venv to Python 3.14; require `python3-abi-3.14` virtual package (provided by OS 0.9.9+) to prevent installation on incompatible OS versions
* Defer postinst migration and service restart when installed during OTA pre-reboot window (Python 3.14 binary not yet active)

## v0.2.12-1
_TL released on 20260316_

* Disable AT Echo on modem startup
* isRunning API to check openrc for service status

## v0.2.11-1
_TL released on 20260219_

* Add schema fields to enable backup of user data
* Provide support to backup and restore user data
* Support Factory reset by pressing button for 10s

## v0.2.10-1
_TL released on 20260217_

* Update default db file
* Provide full support for services in OpenRC
* Support optional watchdog setting for apps

## v0.2.9-1
_TL released on 20260204_

* Provide service file for OpenRC
* Bump smlight_cc_flasher v0.1.6 for IEEE writing
* Add backend support for App watchdog

## v0.2.8-1
_TL released on 20260122_

* Migrate autostart files to new location
* Bump system-config v0.1.16
* Support configuration for OTBR app

## v0.2.7-1
_TL released on 20260118_

* Use CC flash reset for NanoMR4 EFR
* Optimise load times by deferring some components load
* Update gpio mapping for 6.18 kernel
* Force z2m to default to info logging

## v0.2.6-1
_TL released on 20251224_

* Add support for NanoMR4
* Add support for flashing CC2674P10

## v0.2.5-1
_TL released on 20251212_

* Fix run/stop buttons for Openthread app
* Fix default port for openthread on Nano

## v0.2.4-1
_TL released on 20251211_

* Add support for SMHUB Premium radio flashing
* Remove obsolete sniffio dependency
* Add additional z2m settings

## v0.2.2-2
_TL released on 20251125_

* Fix issue with default database contents

## v0.2.2-1
_TL released on 20251125_

* Add suport for reading v1 format EEPROM
* Update radio endpoints to support flashing models based on EEPROM
* Bump pysmlight v0.2.11 for Nano flashing
* Correct some default settings for zigbee2mqtt

## v0.2.1-1
_TL released on 20251121_

* Add smlight-cc-flasher and integrate flashing support
* Fix Zigbee2MQTT default settings in web form
* Fix logs for Node-red

## v0.2.0-1
_TL released on 20251115_

* Add pysmlight
* Add universal-silabs-flasher
* Add support for flashing EFR32
* Add required-OS metadata to packages

## v0.1.20-1
_TL released on 20251112_

* Prepare for Openthread App
* Activate dev channel for OS releases

## v0.1.19-1
_TL released on 20251105_

* Add endpoint to read eeprom data
* Add api to query and set timezone
* Fix bugs related to update version comparison

## v0.1.18-1
_TL released on 20251104_

* Add support for gpio control
* Add support for modem control

## v0.1.17-1
_TL released on 20251028_

* Update Network Manager support for Wifi and Ethernet
* Add setings for device hostname
* Wireguard fixes

## v0.1.16-1
_TL released on 20251022_

* Improvements to prerm/postinst scripts
* Update smhub-backend for Network Manager/Wireguard
* Add poweroff command

## v0.1.14
_TL released on 20251020_

* system-config v0.1.2 - Run opkg in detached session and log output

## v0.1.13-1
_TL released on 20251019_

* Fix validation error on apps setting pages

## v0.1.12-1
_TL released on 20251019_

* Add backend framework for settings pages
* Run database migrations on upgrade (if required)
* Bump system-config v0.1.1
* Move binary to /opt/bin/
* Fix permissions for mosquitto password file

## v0.1.9-2
_TL released on 20251014_

* Fix occasional crash in terminal backend

## v0.1.9-2
_TL released on 20251013_

* Login to web terminal as user smlight
* Ensure colour terminal

## v0.1.8-1
_TL released on 20251013_

* Add backend for web terminal
* Fix application logs for web and zwave apps
* Fix installation of smhub-services hanging from web ui
* Fix 401 error on HEAD requests filling logs
* Add endpoint for opkg update

## v0.1.7-1
_TL released on 20251012_

* Provide backend support for application logs
* Implement Pseudo-Terminal class for web console
* Implement Websocket interface for web console

## v0.1.6-1
_TL released on 20251010_

* Add support for OS upgrades using Rauc

## v0.1.5-1
_TL released on 20251010_

* Add missing schema

## v0.1.5-1
_TL released on 20251005_

* Add api endpoint for getting OS Version
``
## v0.1.3-1
_TL released on 20250922_

* Fixes for auto-login
* Add CORS origin for https

## v0.1.0.dev35-1
_TL released on 20250914_

* Fix CORS issues

## v0.1.0.dev35-1
_TL released on 20250712_

* new API's
    * detect if app is running
    * detect if app is active on url

## v0.1.0.dev25-3
_TL released on 20250710_

* (re)start service on upgrade

## v0.1.0.dev25-2
_TL released on 20250710_

* Fix permissions installing apps

## v0.1.0.dev18-1
_TL released on 20250707_

* Fix Packages.gz error on start
* Fix error on stop

## v0.1.0.dev14-5
_TL released on 20250707_

* Initial release packaged backend