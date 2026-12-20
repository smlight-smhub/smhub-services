// The update server has no name for a firmware, only a version, which is often a date. What it is
// stands at the start of its notes: "ZEROSTACK v1.0.4, release 20261218 …", "SDK 9.1.2.0".

/** What a firmware is, in a few words from its notes; nothing when they say no more than the version. */
export function firmwareName(notes: string | null | undefined, version: string): string | undefined {
  const lines = (notes ?? '')
    .split(/<br\s*\/?>|<\/?(?:p|ul|ol|li|h\d)\b[^>]*>|\r?\n/i)
    .map((l) => l.replace(/<[^>]*>/g, '').replace(/&nbsp;/g, ' ').replace(/&amp;/g, '&').replace(/\s+/g, ' ').trim())
    .filter(Boolean);
  // a line with a version number says more than a hint on how to set up an app
  const numbered = lines.slice(0, 3).find((l) => /\d+\.\d+/.test(l));
  let name = (numbered ?? lines[0] ?? '').replace(/^\[(?:default|recommended)\]\s*/i, '');
  const start = name.split(',')[0]!;
  if (numbered && /\d+\.\d+/.test(start)) name = start;
  if (name.length > 60) name = `${name.slice(0, 59).trimEnd()}…`;
  return name && name !== version ? name : undefined;
}
