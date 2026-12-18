// Readable names for things that only have identifiers: package names
// ("zigbee2mqtt") and setting keys from packages ("mqtt_base_topic").

const WORDS: Record<string, string> = {
  smhub: 'SMHUB',
  mqtt: 'MQTT',
  esphome: 'ESPHome',
  ha: 'HA',
  ip: 'IP',
  id: 'ID',
  url: 'URL',
  api: 'API',
  ui: 'UI',
  usb: 'USB',
  dns: 'DNS',
  tcp: 'TCP',
  udp: 'UDP',
  ssl: 'SSL',
  tls: 'TLS',
  http: 'HTTP',
  https: 'HTTPS',
  ieee: 'IEEE',
  pan: 'PAN',
  rtos: 'RTOS',
  os: 'OS',
  abi: 'ABI',
  zha: 'ZHA',
  ble: 'BLE',
  led: 'LED',
};

function word(w: string, first: boolean): string {
  const known = WORDS[w.toLowerCase()];
  if (known) return known;
  return first ? w.charAt(0).toUpperCase() + w.slice(1) : w;
}

/** Product names of known packages, as their makers write them; never translated. */
const APPS: Record<string, string> = {
  zigbee2mqtt: 'Zigbee2MQTT',
  nodered: 'Node-RED',
  zwavejsui: 'Z-Wave JS UI',
  openthread: 'OpenThread',
  matterbridge: 'Matterbridge',
  'matterbridge-z2m': 'Matterbridge Zigbee2MQTT',
  tailscale: 'Tailscale',
  picoclaw: 'PicoClaw',
  'picoclaw-core': 'PicoClaw Gateway',
  zeesm: 'zeesm',
  mosquitto: 'Mosquitto',
  'esphome-bin': 'ESPHome',
  nodejs: 'Node.js',
  python3: 'Python 3',
  uv: 'uv',
  gcc: 'GCC',
};

/** "zigbee2mqtt" → "Zigbee2MQTT"; an unknown package as words: "smhub-broker" → "SMHUB Broker". */
export function appTitle(name: string): string {
  const known = APPS[name];
  if (known) return known;
  return name
    .split(/[-_]+/)
    .filter(Boolean)
    .map((w) => word(w, true))
    .join(' ');
}

/** A setting key from a package as words: "mqtt_base_topic" → "MQTT base topic". */
export function keyTitle(key: string): string {
  const last = key.split('.').pop() ?? key;
  const words = last
    .replace(/([a-z0-9])([A-Z])/g, '$1 $2')
    .split(/[\s_-]+/)
    .filter(Boolean);
  return words.map((w, i) => word(i === 0 ? w : w.toLowerCase(), i === 0)).join(' ') || key;
}
