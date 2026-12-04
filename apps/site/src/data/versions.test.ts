import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { newestReleaseFirst } from "./versions.ts";

test("release notes sort by UTC publication date, then by numeric version", () => {
  const notes = [
    { version: "0.2.50-nightly.2", date: new Date("2026-11-30") },
    { version: "0.2.50-nightly.3", date: new Date("2026-12-01") },
    { version: "0.2.49", date: new Date("2026-11-26") },
    { version: "0.2.50-nightly.10", date: new Date("2026-12-01") },
    { version: "0.2.50-nightly.1", date: new Date("2026-12-01") },
  ];

  assert.deepEqual(notes.sort(newestReleaseFirst).map((note) => note.version), [
    "0.2.50-nightly.10",
    "0.2.50-nightly.3",
    "0.2.50-nightly.1",
    "0.2.50-nightly.2",
    "0.2.49",
  ]);
});

test("the first two 0.2.50 nightlies use their UTC publication dates", () => {
  const date = (version: string) => {
    const note = new URL(`../content/release-notes/${version}.md`, import.meta.url);
    return readFileSync(note, "utf8").match(/^---\ndate: (\d{4}-\d{2}-\d{2})$/m)?.[1];
  };

  assert.equal(date("0.2.50-nightly.1"), "2026-11-30");
  assert.equal(date("0.2.50-nightly.2"), "2026-12-01");
});
