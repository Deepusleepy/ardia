import assert from "node:assert/strict";
import { test } from "node:test";
import { drawnPages } from "./drawnPages.ts";

function pageEvents() {
  const shown = new Map<string, number>();
  const pages = drawnPages((id) => shown.get(id));
  return {
    pages,
    hosted: (id: string) => pages.hosted(id),
    state: (id: string, document: number) => shown.set(id, document),
    drawn: (id: string, document: number) => pages.drawn(id, document),
  };
}

test("a tab the mini player returns to counts as drawn when its page view takes its WebView back from the media parking lot", () => {
  const events = pageEvents();
  events.hosted("video");
  events.state("video", 1);
  events.drawn("video", 2);
  assert.equal(events.pages.drewShownDocument("video"), true);
});

test("a page view that hosts its WebView once draws the document its state named", () => {
  const events = pageEvents();
  events.hosted("a");
  events.state("a", 1);
  assert.equal(events.pages.drewShownDocument("a"), false);
  events.drawn("a", 1);
  assert.equal(events.pages.drewShownDocument("a"), true);
});

test("a draw left over from the document before a navigation does not count for the new one", () => {
  const events = pageEvents();
  events.hosted("a");
  events.state("a", 1);
  events.drawn("a", 1);
  events.state("a", 2);
  assert.equal(events.pages.drewShownDocument("a"), false);
  events.drawn("a", 2);
  assert.equal(events.pages.drewShownDocument("a"), true);
});

test("a new page view forgets the draws of the one before it", () => {
  const events = pageEvents();
  events.hosted("a");
  events.state("a", 1);
  events.drawn("a", 2);
  events.hosted("a");
  assert.equal(events.pages.wasDrawn("a"), false);
  assert.equal(events.pages.drewShownDocument("a"), false);
});

test("a draw without a document, or before any state, counts", () => {
  const events = pageEvents();
  events.pages.drawn("a");
  assert.equal(events.pages.drewShownDocument("a"), true);
  events.drawn("b", 1);
  assert.equal(events.pages.drewShownDocument("b"), true);
});

test("closed tabs are forgotten", () => {
  const events = pageEvents();
  events.drawn("a", 1);
  events.drawn("b", 1);
  events.pages.keepOnly((id) => id === "b");
  assert.deepEqual([events.pages.wasDrawn("a"), events.pages.wasDrawn("b")], [false, true]);
});
