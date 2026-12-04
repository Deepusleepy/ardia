export type DrawnPages = {
  hosted: (id: string) => void;
  drawn: (id: string, document?: number) => void;
  wasDrawn: (id: string) => boolean;
  drewShownDocument: (id: string) => boolean;
  keepOnly: (keeps: (id: string) => boolean) => void;
};

export function drawnPages(shownDocument: (id: string) => number | undefined): DrawnPages {
  const lastDrawn = new Map<string, number | null>();
  return {
    hosted: (id) => {
      lastDrawn.delete(id);
    },
    drawn: (id, document) => {
      lastDrawn.set(id, document ?? null);
    },
    wasDrawn: (id) => lastDrawn.has(id),
    drewShownDocument: (id) => {
      if (!lastDrawn.has(id)) return false;
      const drawn = lastDrawn.get(id) ?? null;
      const shown = shownDocument(id);
      return drawn === null || shown === undefined || drawn >= shown;
    },
    keepOnly: (keeps) => {
      for (const id of [...lastDrawn.keys()]) if (!keeps(id)) lastDrawn.delete(id);
    },
  };
}
