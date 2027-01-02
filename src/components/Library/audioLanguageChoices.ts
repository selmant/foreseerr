export interface AudioLanguageChoice {
  name: string;
  active: boolean;
  /** What is chosen after a click on this one. */
  next: string[] | undefined;
}

/**
 * The languages to offer: the library's, and the chosen ones it has none of,
 * or they couldn't be taken away again. An address may say `tr` where the
 * server says `tur`, so all codes with the same name are one choice.
 */
export const audioLanguageChoices = (
  available: string[],
  chosen: string[],
  nameOf: (code: string) => string
): AudioLanguageChoice[] => {
  const byName = new Map<string, string[]>();
  for (const code of [...available, ...chosen]) {
    const name = nameOf(code);
    byName.set(name, [...(byName.get(name) ?? []), code]);
  }
  return [...byName].map(([name, codes]) => {
    const active = codes.some((code) => chosen.includes(code));
    const others = chosen.filter((code) => !codes.includes(code));
    const next = active ? others : [...others, ...new Set(codes)];
    return { name, active, next: next.length ? next : undefined };
  });
};
